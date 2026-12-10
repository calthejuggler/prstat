//! The interactive board: terminal setup, event loop and the background worker.

pub mod app;
pub mod theme;
pub mod view;

use crate::cache;
use crate::config::Config;
use crate::github::{Client, Fetcher, GithubError, Graphql, make_ready};
use crate::list::{Card, cards};
use crate::model::PullRequest;
use app::{Action, App};
use base64::Engine;
use chrono::{DateTime, Local, TimeDelta, Utc};
use crossterm::event::{self, Event as TermEvent, KeyEventKind};
use std::io::Write;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

/// Below this many GraphQL points left, automatic refresh waits for the reset.
const LOW_BUDGET: u64 = 100;
/// How long to back off when GitHub rate-limits without saying until when.
const DEFAULT_BACKOFF: TimeDelta = TimeDelta::seconds(120);

/// Work for the background thread.
#[derive(Debug)]
pub enum Request {
    Refresh,
    MakeReady(Box<PullRequest>),
}

/// Results from the background thread.
#[derive(Debug)]
pub enum Event {
    /// A refresh finished. `pause_until` asks the board to hold off
    /// automatic refreshes because of GitHub's rate limits.
    Loaded {
        result: Result<Vec<Card>, String>,
        pause_until: Option<DateTime<Utc>>,
    },
    ActionDone(Result<String, String>),
}

/// The OSC 52 escape that asks the terminal to put `text` on the clipboard.
pub fn osc52(text: &str) -> String {
    format!(
        "\x1b]52;c;{}\x07",
        base64::engine::general_purpose::STANDARD.encode(text)
    )
}

fn refresh(
    fetcher: &mut Fetcher,
    api: &dyn Graphql,
    cfg: &Config,
    cache_file: Option<&Path>,
) -> Event {
    match fetcher.fetch(api, cfg) {
        Ok(f) => {
            if let Some(path) = cache_file {
                // Losing the cache only costs a slower next start, so a failed write is ignored.
                let snap = cache::Snapshot::new(cache::cache_key(cfg), Utc::now(), f.prs.clone());
                let _ = cache::save(path, &snap);
            }
            Event::Loaded {
                pause_until: f
                    .rate_limit
                    .filter(|r| r.remaining < LOW_BUDGET)
                    .map(|r| r.reset_at),
                result: Ok(cards(f.prs, cfg)),
            }
        }
        Err(e) => Event::Loaded {
            pause_until: match &e {
                GithubError::RateLimited { until } => {
                    Some(until.unwrap_or_else(|| Utc::now() + DEFAULT_BACKOFF))
                }
                _ => None,
            },
            result: Err(e.to_string()),
        },
    }
}

/// Serves requests until the sending side closes. Queued refreshes are
/// collapsed into one, so key mashing never multiplies API calls.
pub fn worker(
    mut fetcher: Fetcher,
    api: &dyn Graphql,
    cfg: &Config,
    cache_file: Option<&Path>,
    rx: Receiver<Request>,
    tx: Sender<Event>,
) {
    let bot = cfg.bot.as_ref();
    while let Ok(first) = rx.recv() {
        let batch: Vec<Request> = std::iter::once(first).chain(rx.try_iter()).collect();
        let mut needs_refresh = false;
        for req in batch {
            match req {
                Request::Refresh => needs_refresh = true,
                Request::MakeReady(pr) => {
                    let result = make_ready(api, &pr, bot.map(|b| b.login.as_str()));
                    let ok = result.is_ok();
                    let msg = result.map(|()| match bot {
                        Some(b) => format!("requested {}", b.name),
                        None => "marked ready".to_string(),
                    });
                    if tx
                        .send(Event::ActionDone(msg.map_err(|e| e.to_string())))
                        .is_err()
                    {
                        return;
                    }
                    needs_refresh |= ok;
                }
            }
        }
        if needs_refresh
            && tx
                .send(refresh(&mut fetcher, api, cfg, cache_file))
                .is_err()
        {
            return;
        }
    }
}

/// Runs the board until the user quits.
pub fn run(cfg: Config, client: Client) -> std::io::Result<()> {
    let (req_tx, req_rx) = mpsc::channel();
    let (ev_tx, ev_rx) = mpsc::channel();
    let worker_cfg = cfg.clone();
    let cache_file = cache::default_path();
    let cached = cache_file
        .as_deref()
        .and_then(|p| cache::load(p, &cache::cache_key(&cfg)));
    let fetcher = cached
        .as_ref()
        .map_or_else(Fetcher::default, |c| Fetcher::expecting(c.prs.len() as u64));
    std::thread::spawn(move || {
        worker(
            fetcher,
            &client,
            &worker_cfg,
            cache_file.as_deref(),
            req_rx,
            ev_tx,
        )
    });

    let mut app = App::new(&cfg);
    if let Some(snap) = cached {
        app.on_cached(cards(snap.prs, &cfg), snap.fetched_at.with_timezone(&Local));
    }
    let interval = Duration::from_secs(cfg.refresh_seconds);
    let mut in_flight = true;
    let mut last_sent = Instant::now();
    let _ = req_tx.send(Request::Refresh);

    let mut terminal = ratatui::init();
    let result = (|| -> std::io::Result<()> {
        loop {
            terminal.draw(|f| view::render(&app, f, Utc::now()))?;

            if event::poll(Duration::from_millis(100))?
                && let TermEvent::Key(key) = event::read()?
                && key.kind == KeyEventKind::Press
            {
                match app.on_key(key) {
                    Action::None => {}
                    Action::Quit => return Ok(()),
                    Action::Open(url) => {
                        if let Err(e) = open::that_detached(&url) {
                            app.error = Some(format!("could not open browser: {e}"));
                        }
                    }
                    Action::Copy(url) => {
                        let mut out = std::io::stdout();
                        out.write_all(osc52(&url).as_bytes())?;
                        out.flush()?;
                    }
                    Action::Refresh => {
                        in_flight = true;
                        last_sent = Instant::now();
                        let _ = req_tx.send(Request::Refresh);
                    }
                    Action::MakeReady(pr) => {
                        in_flight = true;
                        last_sent = Instant::now();
                        let _ = req_tx.send(Request::MakeReady(pr));
                    }
                }
            }

            for ev in ev_rx.try_iter() {
                match ev {
                    Event::Loaded {
                        result,
                        pause_until,
                    } => {
                        in_flight = false;
                        app.paused_until = pause_until.map(|t| t.with_timezone(&Local));
                        app.on_loaded(result, Local::now());
                    }
                    Event::ActionDone(result) => {
                        if result.is_err() {
                            in_flight = false;
                        }
                        app.on_action_done(result);
                    }
                }
            }

            let paused = app.paused_until.is_some_and(|t| t > Local::now());
            if !in_flight && !paused && last_sent.elapsed() >= interval {
                in_flight = true;
                last_sent = Instant::now();
                app.loading = true;
                let _ = req_tx.send(Request::Refresh);
            }
        }
    })();
    ratatui::restore();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::GithubError;
    use crate::github::testutil::FakeApi;
    use crate::model::testutil::{cfg, pr};
    use serde_json::json;
    use std::sync::mpsc;

    const PAGE: &str = include_str!("../../tests/fixtures/search_page.json");
    const EMPTY: &str = r#"{"x":{"clientMutationId":null}}"#;

    fn run_worker(api: &FakeApi, requests: Vec<Request>) -> Vec<Event> {
        let (req_tx, req_rx) = mpsc::channel();
        let (ev_tx, ev_rx) = mpsc::channel();
        for r in requests {
            req_tx.send(r).unwrap();
        }
        drop(req_tx);
        worker(Fetcher::default(), api, &cfg(), None, req_rx, ev_tx);
        ev_rx.try_iter().collect()
    }

    fn loaded_count(events: &[Event]) -> usize {
        events
            .iter()
            .filter(|e| matches!(e, Event::Loaded { .. }))
            .count()
    }

    fn cache_file(name: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("prstat-worker-{name}-{nanos}/cache.json"))
    }

    #[test]
    fn worker_saves_cache_after_a_good_refresh() {
        let path = cache_file("good");
        let api = FakeApi::ok(&[PAGE]);
        let (req_tx, req_rx) = mpsc::channel();
        let (ev_tx, _ev_rx) = mpsc::channel();
        req_tx.send(Request::Refresh).unwrap();
        drop(req_tx);
        worker(Fetcher::default(), &api, &cfg(), Some(&path), req_rx, ev_tx);
        let snap = crate::cache::load(&path, &crate::cache::cache_key(&cfg())).unwrap();
        assert_eq!(snap.prs.len(), 2);
    }

    #[test]
    fn worker_leaves_cache_alone_after_a_failed_refresh() {
        let path = cache_file("bad");
        let api = FakeApi::new(vec![Err(GithubError::Unauthorized)]);
        let (req_tx, req_rx) = mpsc::channel();
        let (ev_tx, _ev_rx) = mpsc::channel();
        req_tx.send(Request::Refresh).unwrap();
        drop(req_tx);
        worker(Fetcher::default(), &api, &cfg(), Some(&path), req_rx, ev_tx);
        assert!(!path.exists());
    }

    #[test]
    fn osc52_encodes() {
        assert_eq!(osc52("hi"), "\x1b]52;c;aGk=\x07");
    }

    #[test]
    fn worker_refresh_sends_loaded() {
        let api = FakeApi::ok(&[PAGE]);
        let events = run_worker(&api, vec![Request::Refresh]);
        assert_eq!(events.len(), 1);
        match &events[0] {
            Event::Loaded {
                result: Ok(cards),
                pause_until: None,
            } => assert_eq!(cards.len(), 2),
            e => panic!("unexpected {e:?}"),
        }
    }

    #[test]
    fn worker_refresh_error_is_string() {
        let api = FakeApi::new(vec![Err(GithubError::Unauthorized)]);
        let events = run_worker(&api, vec![Request::Refresh]);
        assert!(
            matches!(&events[0], Event::Loaded { result: Err(s), pause_until: None } if s.contains("401"))
        );
    }

    #[test]
    fn worker_pauses_when_rate_limited() {
        let until = Utc::now() + chrono::TimeDelta::minutes(10);
        let api = FakeApi::new(vec![Err(GithubError::RateLimited { until: Some(until) })]);
        let events = run_worker(&api, vec![Request::Refresh]);
        assert!(
            matches!(&events[0], Event::Loaded { result: Err(s), pause_until: Some(t) }
            if s.contains("rate limited") && *t == until)
        );
    }

    #[test]
    fn worker_pauses_unknown_rate_limit_for_a_while() {
        let api = FakeApi::new(vec![Err(GithubError::RateLimited { until: None })]);
        let before = Utc::now();
        let events = run_worker(&api, vec![Request::Refresh]);
        assert!(
            matches!(&events[0], Event::Loaded { pause_until: Some(t), .. }
            if *t >= before + chrono::TimeDelta::seconds(60))
        );
    }

    #[test]
    fn worker_pauses_when_budget_low() {
        let mut page: serde_json::Value = serde_json::from_str(PAGE).unwrap();
        page["rateLimit"] = json!({"cost": 1, "remaining": 42, "resetAt": "2030-01-01T00:00:00Z"});
        let api = FakeApi::new(vec![Ok(page)]);
        let events = run_worker(&api, vec![Request::Refresh]);
        assert!(
            matches!(&events[0], Event::Loaded { result: Ok(_), pause_until: Some(t) }
            if t.to_rfc3339() == "2030-01-01T00:00:00+00:00")
        );
    }

    #[test]
    fn worker_does_not_pause_with_healthy_budget() {
        let mut page: serde_json::Value = serde_json::from_str(PAGE).unwrap();
        page["rateLimit"] =
            json!({"cost": 1, "remaining": 4000, "resetAt": "2030-01-01T00:00:00Z"});
        let api = FakeApi::new(vec![Ok(page)]);
        let events = run_worker(&api, vec![Request::Refresh]);
        assert!(matches!(
            &events[0],
            Event::Loaded {
                pause_until: None,
                ..
            }
        ));
    }

    #[test]
    fn worker_make_ready_then_refreshes() {
        let api = FakeApi::ok(&[r#"{"user":{"id":"U"}}"#, EMPTY, PAGE]);
        let events = run_worker(&api, vec![Request::MakeReady(Box::new(pr()))]);
        assert_eq!(events.len(), 2);
        assert!(matches!(&events[0], Event::ActionDone(Ok(m)) if m == "requested review-bot"));
        assert!(matches!(&events[1], Event::Loaded { result: Ok(_), .. }));
    }

    #[test]
    fn worker_make_ready_failure() {
        let api = FakeApi::new(vec![Err(GithubError::Api("nope".into()))]);
        let events = run_worker(&api, vec![Request::MakeReady(Box::new(pr()))]);
        assert_eq!(events.len(), 1);
        assert!(matches!(&events[0], Event::ActionDone(Err(m)) if m.contains("nope")));
    }

    #[test]
    fn worker_collapses_queued_refreshes() {
        let api = FakeApi::ok(&[PAGE]);
        let events = run_worker(
            &api,
            vec![Request::Refresh, Request::Refresh, Request::Refresh],
        );
        assert_eq!(loaded_count(&events), 1);
        assert_eq!(api.call_count(), 1);
    }
}
