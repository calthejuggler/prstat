//! The interactive board: terminal setup, event loop and the background worker.

pub mod app;
pub mod theme;
pub mod view;

use crate::cache;
use crate::config::Config;
use crate::config::{HooksConfig, LocalConfig};
use crate::github::{Client, Done, Fetcher, GithubError, Graphql, make_ready};
use crate::hooks::{Markers, attach_env, repos_env, run_attach, run_status};
use crate::list::{Card, cards};
use crate::model::PullRequest;
use crate::run::{Run, System};
use crate::tmux::scan::{Presence, SessionIndex, scan};
use crate::tmux::start::{Started, start, switch};
use crate::tmux::{Settings, Target};
use app::{Action, App};
use base64::Engine;
use chrono::{DateTime, Local, TimeDelta, Utc};
use crossterm::event::{
    self, DisableBracketedPaste, DisableFocusChange, EnableBracketedPaste, EnableFocusChange,
    Event as TermEvent, KeyEventKind,
};
use crossterm::execute;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

/// Below this many GraphQL points left, automatic refresh waits for the reset.
const LOW_BUDGET: u64 = 100;
/// How long to back off when GitHub rate-limits without saying until when.
const DEFAULT_BACKOFF: TimeDelta = TimeDelta::seconds(120);
/// While the terminal is unfocused, automatic refresh runs this many times
/// less often.
const UNFOCUSED_FACTOR: u32 = 5;
/// Redraw at least this often, for ages and countdowns, even when idle.
const IDLE_REDRAW: Duration = Duration::from_secs(1);

/// When to refresh automatically: after `interval` (longer while unfocused),
/// never while a request is in flight or GitHub asked us to pause.
pub struct Scheduler {
    interval: Duration,
    last_sent: Instant,
    focused: bool,
    /// Requests sent and not yet finished. Shared with the worker, which
    /// subtracts each batch once it has handled it.
    pub pending: Arc<AtomicUsize>,
}

impl Scheduler {
    pub fn new(interval: Duration, now: Instant) -> Scheduler {
        Scheduler {
            interval,
            last_sent: now,
            focused: true,
            pending: Arc::default(),
        }
    }

    /// Call when a request is handed to the worker.
    pub fn sent(&mut self, now: Instant) {
        self.pending.fetch_add(1, Ordering::SeqCst);
        self.last_sent = now;
    }

    pub fn busy(&self) -> bool {
        self.pending.load(Ordering::SeqCst) > 0
    }

    pub fn focus(&mut self, focused: bool) {
        self.focused = focused;
    }

    pub fn due(&self, now: Instant, paused: bool) -> bool {
        let wait = if self.focused {
            self.interval
        } else {
            self.interval * UNFOCUSED_FACTOR
        };
        !self.busy() && !paused && now.duration_since(self.last_sent) >= wait
    }
}

/// The status-line note after `r`, saying what actually changed.
pub fn ready_message(done: Done, bot: Option<&str>) -> String {
    match (done.marked_ready, done.requested, bot) {
        (true, true, Some(b)) => format!("marked ready, requested {b}"),
        (true, false, Some(b)) => format!("marked ready, {b} already requested"),
        (false, true, Some(b)) => format!("requested {b}"),
        (false, false, Some(b)) => format!("already ready, {b} already requested"),
        (true, _, None) => "marked ready".into(),
        (false, _, None) => "already ready for review".into(),
    }
}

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
        /// PRs GitHub withheld (SSO); 0 when the refresh failed.
        hidden: usize,
        pause_until: Option<DateTime<Utc>>,
    },
    ActionDone(Result<String, String>),
    /// A fresh scan of tmux sessions and worktrees (built-in).
    Sessions(SessionIndex),
    /// The status hook's latest markers.
    Markers(Markers),
    /// The status hook started failing.
    StatusFailed(String),
    /// A session start finished: the status-line note, or why it failed.
    Started {
        pr_id: String,
        result: Result<String, String>,
        /// tmux was switched to the new session.
        switched: bool,
    },
}

/// The status-line note after a session start.
pub fn started_message(started: &Started, in_tmux: bool) -> String {
    let s = &started.session;
    let mut msg = if in_tmux {
        format!("started {s}")
    } else {
        format!("started {s}; attach with: tmux attach -t {s}")
    };
    if let Some(w) = &started.warning {
        msg.push_str(" · ");
        msg.push_str(w);
    }
    msg
}

/// The built-in session start's settings, from `[local]`.
fn settings(local: &LocalConfig) -> Settings {
    Settings {
        command: local.command.clone(),
        worktree_dir: local.worktree_dir.clone(),
        session_name: local.session_name.clone(),
        start: local.start.clone(),
    }
}

/// What the built-in session start needs to know about `pr`.
fn target(pr: &PullRequest, local: &LocalConfig) -> Target {
    Target {
        repo: pr.repo.clone(),
        number: pr.number,
        branch: pr.head_ref.clone(),
        fork: pr.is_cross_repository,
        repo_path: local.repo_path(&pr.repo).map(Path::to_path_buf),
    }
}

/// Work for the session thread.
#[derive(Debug)]
pub enum SessionRequest {
    /// The built-in session start (no attach hook).
    Start(Box<PullRequest>),
    /// Run the attach hook for this PR.
    Hook(Box<PullRequest>),
}

/// How often the session thread looks for sessions.
const SCAN_EVERY: Duration = Duration::from_secs(5);

/// What the session thread works with.
struct SessionCtx<'a> {
    /// Runs the attach hook and the built-in tmux and git commands.
    run: &'a dyn Run,
    /// Runs the status hook, with a shorter timeout.
    status_run: &'a dyn Run,
    local: &'a LocalConfig,
    hooks: &'a HooksConfig,
    in_tmux: bool,
    every: Duration,
}

/// Keeps the board's markers current and runs `a`'s work: the hooks when
/// configured, else the built-in tmux code. Separate from the GitHub worker
/// so a slow fetch never delays it.
fn session_worker(ctx: &SessionCtx, rx: &Receiver<SessionRequest>, tx: &Sender<Event>) {
    let mut status_failing = false;
    // The built-in index, for the built-in start.
    let mut index = SessionIndex::default();
    let mut look = |index: &mut SessionIndex| -> bool {
        // The built-in `a` needs its own scan whenever there's no attach hook.
        if ctx.hooks.attach.is_none() {
            *index = scan(ctx.run, &ctx.local.repos);
            if tx.send(Event::Sessions(index.clone())).is_err() {
                return false;
            }
        }
        let Some(cmd) = &ctx.hooks.status else {
            return true;
        };
        let ev = match run_status(ctx.status_run, cmd, &[repos_env(ctx.local)]) {
            Ok(m) => {
                status_failing = false;
                Some(Event::Markers(m))
            }
            Err(e) => {
                (!std::mem::replace(&mut status_failing, true)).then_some(Event::StatusFailed(e))
            }
        };
        ev.is_none_or(|ev| tx.send(ev).is_ok())
    };
    if !look(&mut index) {
        return;
    }
    loop {
        let done = match rx.recv_timeout(ctx.every) {
            Ok(SessionRequest::Start(pr)) => {
                let result = start(
                    ctx.run,
                    &settings(ctx.local),
                    &index,
                    &target(&pr, ctx.local),
                );
                Some((pr.id.clone(), Err(result)))
            }
            Ok(SessionRequest::Hook(pr)) => {
                let result = match &ctx.hooks.attach {
                    Some(cmd) => run_attach(ctx.run, cmd, &attach_env(&pr, ctx.local)),
                    None => Err("no attach hook configured".into()),
                };
                Some((pr.id.clone(), Ok(result)))
            }
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        };
        if !look(&mut index) {
            return;
        }
        let Some((pr_id, done)) = done else { continue };
        let (result, switched) = match done {
            // The hook did any switching itself.
            Ok(hook) => (hook, false),
            Err(started) => {
                let result = started.and_then(|s| {
                    if ctx.in_tmux {
                        switch(ctx.run, &format!("={}", s.session))?;
                    }
                    Ok(started_message(&s, ctx.in_tmux))
                });
                let switched = ctx.in_tmux && result.is_ok();
                (result, switched)
            }
        };
        if tx
            .send(Event::Started {
                pr_id,
                result,
                switched,
            })
            .is_err()
        {
            return;
        }
    }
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
                cache::store(path, cfg, &f.prs);
            }
            Event::Loaded {
                pause_until: f
                    .rate_limit
                    .filter(|r| r.remaining < LOW_BUDGET)
                    .map(|r| r.reset_at),
                hidden: f.hidden,
                result: Ok(cards(f.prs, cfg)),
            }
        }
        Err(e) => Event::Loaded {
            hidden: 0,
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
/// collapsed into one, so key mashing never multiplies API calls. Each batch
/// is subtracted from `pending` once its events are sent.
pub fn worker(
    mut fetcher: Fetcher,
    api: &dyn Graphql,
    cfg: &Config,
    cache_file: Option<&Path>,
    pending: &AtomicUsize,
    rx: Receiver<Request>,
    tx: Sender<Event>,
) {
    let bot = cfg.bot.as_ref();
    while let Ok(first) = rx.recv() {
        let batch: Vec<Request> = std::iter::once(first).chain(rx.try_iter()).collect();
        let size = batch.len();
        let mut gone = false;
        let mut needs_refresh = false;
        for req in batch {
            match req {
                Request::Refresh => needs_refresh = true,
                Request::MakeReady(pr) => {
                    let result = make_ready(api, &pr, bot.map(|b| b.login.as_str()));
                    // A failure can come after the PR was marked ready, so
                    // refresh unless nothing could have changed.
                    needs_refresh |= !matches!(result, Ok(d) if d == Done::default());
                    let msg = result.map(|done| ready_message(done, bot.map(|b| b.name.as_str())));
                    // Sent now, not after the refresh, so the result shows at once.
                    gone |= tx
                        .send(Event::ActionDone(msg.map_err(|e| e.to_string())))
                        .is_err();
                }
            }
        }
        if needs_refresh && !gone {
            gone = tx
                .send(refresh(&mut fetcher, api, cfg, cache_file))
                .is_err();
        }
        pending.fetch_sub(size, Ordering::SeqCst);
        if gone {
            return;
        }
    }
}

/// Runs the board until the user quits.
pub fn run(cfg: Config, client: Client) -> std::io::Result<()> {
    let (req_tx, req_rx) = mpsc::channel();
    let (ev_tx, ev_rx) = mpsc::channel();
    let ev_tx_for_sessions = ev_tx.clone();
    let worker_cfg = cfg.clone();
    let cache_file = cache::default_path();
    let cached = cache_file
        .as_deref()
        .and_then(|p| cache::load(p, &cache::cache_key(&cfg)));
    let fetcher = cached
        .as_ref()
        .map_or_else(Fetcher::default, |c| Fetcher::expecting(c.prs.len() as u64));
    let mut app = App::new(&cfg);
    if let Some(snap) = cached {
        app.on_cached(cards(snap.prs, &cfg), snap.fetched_at.with_timezone(&Local));
    }
    let mut sched = Scheduler::new(Duration::from_secs(cfg.refresh_seconds), Instant::now());
    let pending = Arc::clone(&sched.pending);
    sched.sent(Instant::now());
    let _ = req_tx.send(Request::Refresh);
    std::thread::spawn(move || {
        worker(
            fetcher,
            &client,
            &worker_cfg,
            cache_file.as_deref(),
            &pending,
            req_rx,
            ev_tx,
        );
    });

    let (session_tx, session_rx) = mpsc::channel();
    let in_tmux = std::env::var_os("TMUX").is_some_and(|v| !v.is_empty());
    app.exit_on_attach = crate::tmux::in_popup(
        std::env::var_os("TMUX").as_deref(),
        std::env::var_os("TMUX_PANE").as_deref(),
    );
    let local = cfg.local.clone();
    let hooks = cfg.hooks.clone();
    let session_ev_tx = ev_tx_for_sessions;
    std::thread::spawn(move || {
        session_worker(
            &SessionCtx {
                run: &System::default(),
                status_run: &System {
                    timeout: Duration::from_secs(10),
                },
                local: &local,
                hooks: &hooks,
                in_tmux,
                every: SCAN_EVERY,
            },
            &session_rx,
            &session_ev_tx,
        );
    });

    let mut terminal = ratatui::init();
    // Focus events let refresh slow down in the background; bracketed paste
    // stops pasted text from being read as key presses.
    let _ = execute!(std::io::stdout(), EnableFocusChange, EnableBracketedPaste);
    let sessions = Sessions {
        tx: session_tx,
        in_tmux,
        hook: cfg.hooks.attach.is_some(),
    };
    let result = event_loop(
        &mut terminal,
        &mut app,
        &mut sched,
        &req_tx,
        &ev_rx,
        &sessions,
    );
    let _ = execute!(std::io::stdout(), DisableBracketedPaste, DisableFocusChange);
    ratatui::restore();
    result
}

/// The event loop's handle on the session thread.
struct Sessions {
    tx: Sender<SessionRequest>,
    in_tmux: bool,
    /// `a` runs the attach hook.
    hook: bool,
}

/// `a`: jump to the PR's live session, or ask the session thread to start one.
/// Returns whether tmux was switched just now.
fn attach(app: &mut App, pr: Box<PullRequest>, sessions: &Sessions) -> bool {
    if sessions.hook {
        app.message = Some(format!("attaching #{}…", pr.number));
        app.starting.insert(pr.id.clone());
        if sessions.tx.send(SessionRequest::Hook(pr)).is_err() {
            app.action_error = Some("the session thread stopped; restart prstat".into());
        }
        return false;
    }
    match app.presence(&pr) {
        Some(Presence::Live { target, .. }) if sessions.in_tmux => {
            match switch(&System::default(), target) {
                Ok(()) => return true,
                Err(e) => app.action_error = Some(e),
            }
        }
        Some(Presence::Live { session, .. }) => {
            app.message = Some(format!("attach with: tmux attach -t {session}"));
        }
        _ => {
            app.message = Some(format!("starting session for #{}…", pr.number));
            app.starting.insert(pr.id.clone());
            if sessions.tx.send(SessionRequest::Start(pr)).is_err() {
                app.action_error = Some("the session thread stopped; restart prstat".into());
            }
        }
    }
    false
}

fn event_loop(
    terminal: &mut ratatui::DefaultTerminal,
    app: &mut App,
    sched: &mut Scheduler,
    req_tx: &Sender<Request>,
    ev_rx: &Receiver<Event>,
    sessions: &Sessions,
) -> std::io::Result<()> {
    let mut dirty = true;
    let mut last_draw = Instant::now();
    loop {
        app.loading = sched.busy();
        if dirty || last_draw.elapsed() >= IDLE_REDRAW {
            terminal.draw(|f| view::render(app, f, Utc::now()))?;
            dirty = false;
            last_draw = Instant::now();
        }

        let mut request = None;
        if event::poll(Duration::from_millis(100))? {
            dirty = true;
            match event::read()? {
                TermEvent::Key(key) if key.kind == KeyEventKind::Press => match app.on_key(key) {
                    Action::None => {}
                    Action::Quit => return Ok(()),
                    Action::Open(url) => {
                        if let Err(e) = open::that_detached(&url) {
                            app.action_error = Some(format!("could not open browser: {e}"));
                        }
                    }
                    Action::Copy(url) => {
                        let mut out = std::io::stdout();
                        out.write_all(osc52(&url).as_bytes())?;
                        out.flush()?;
                    }
                    Action::Refresh => request = Some(Request::Refresh),
                    Action::MakeReady(pr) => request = Some(Request::MakeReady(pr)),
                    Action::Attach(pr) => {
                        if attach(app, pr, sessions) && app.exit_on_attach {
                            return Ok(());
                        }
                    }
                },
                TermEvent::FocusGained => sched.focus(true),
                TermEvent::FocusLost => sched.focus(false),
                _ => {}
            }
        }

        for ev in ev_rx.try_iter() {
            dirty = true;
            match ev {
                Event::Loaded {
                    result,
                    hidden,
                    pause_until,
                } => {
                    app.paused_until = pause_until.map(|t| t.with_timezone(&Local));
                    if result.is_ok() {
                        app.hidden = hidden;
                    }
                    app.on_loaded(result, Local::now());
                }
                Event::ActionDone(result) => app.on_action_done(result),
                Event::Sessions(index) => app.on_sessions(index),
                Event::Markers(m) => app.on_markers(m),
                Event::StatusFailed(e) => app.action_error = Some(format!("status hook: {e}")),
                Event::Started {
                    pr_id,
                    result,
                    switched,
                } => {
                    if app.on_started(&pr_id, result, switched) {
                        return Ok(());
                    }
                }
            }
        }

        let paused = app.paused_until.is_some_and(|t| t > Local::now());
        if request.is_none() && sched.due(Instant::now(), paused) {
            request = Some(Request::Refresh);
        }
        if let Some(req) = request {
            sched.sent(Instant::now());
            if req_tx.send(req).is_err() {
                app.error = Some("the background worker stopped; restart prstat".into());
            }
            dirty = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::Done;
    use crate::github::GithubError;
    use crate::github::testutil::FakeApi;
    use crate::model::testutil::{cfg, pr};
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    const PAGE: &str = include_str!("../../tests/fixtures/search_page.json");

    /// Runs the session thread on `fake` with `hooks`, sends `requests`,
    /// and collects events for `wait`.
    fn run_sessions(
        fake: &crate::run::Fake,
        hooks: HooksConfig,
        requests: Vec<SessionRequest>,
        wait: Duration,
    ) -> Vec<Event> {
        let (req_tx, req_rx) = mpsc::channel();
        let (ev_tx, ev_rx) = mpsc::channel();
        let local = LocalConfig::default();
        std::thread::scope(|s| {
            s.spawn(move || {
                let ctx = SessionCtx {
                    run: fake,
                    status_run: fake,
                    local: &local,
                    hooks: &hooks,
                    in_tmux: false,
                    every: Duration::from_millis(5),
                };
                session_worker(&ctx, &req_rx, &ev_tx);
            });
            for r in requests {
                req_tx.send(r).unwrap();
            }
            std::thread::sleep(wait);
            drop(req_tx);
        });
        ev_rx.try_iter().collect()
    }

    fn sh(cmd: &str) -> String {
        crate::run::Fake::key("sh", &["-c", cmd], None)
    }

    fn hooks(attach: Option<&str>, status: Option<&str>) -> HooksConfig {
        HooksConfig {
            attach: attach.map(Into::into),
            status: status.map(Into::into),
        }
    }

    #[test]
    fn a_runs_the_attach_hook() {
        let (tx, rx) = mpsc::channel();
        let sessions = Sessions {
            tx,
            in_tmux: true,
            hook: true,
        };
        let mut app = App::new(&cfg());
        assert!(!attach(&mut app, Box::new(pr()), &sessions));
        assert!(matches!(rx.try_recv(), Ok(SessionRequest::Hook(_))));
        assert_eq!(app.message.as_deref(), Some("attaching #1…"));
        assert!(app.starting.contains(&pr().id));
    }

    #[test]
    fn status_hook_sends_markers() {
        let f = crate::run::Fake::default().ok(&sh("st"), "o/r\tfeat/x\tactive\n");
        let evs = run_sessions(&f, hooks(Some("at"), Some("st")), vec![], Duration::ZERO);
        let Some(Event::Markers(m)) = evs.first() else {
            panic!("{evs:?}");
        };
        assert_eq!(m.for_pr(&pr()), Some(crate::hooks::Marker::Active));
        assert!(!f.calls().iter().any(|c| c.starts_with("tmux")));
    }

    #[test]
    fn status_hook_failure_reported_once() {
        let f = crate::run::Fake::default().err(&sh("st"), "boom");
        let evs = run_sessions(
            &f,
            hooks(Some("at"), Some("st")),
            vec![],
            Duration::from_millis(80),
        );
        let failed: Vec<_> = evs
            .iter()
            .filter(|e| matches!(e, Event::StatusFailed(_)))
            .collect();
        assert_eq!(failed.len(), 1, "{evs:?}");
        assert!(f.calls().len() > 2);
    }

    #[test]
    fn attach_hook_runs_with_env() {
        let f = crate::run::Fake::default().ok(&sh("at"), "started x\n");
        let evs = run_sessions(
            &f,
            hooks(Some("at"), None),
            vec![SessionRequest::Hook(Box::new(pr()))],
            Duration::from_millis(30),
        );
        assert!(
            evs.iter().any(|e| matches!(e,
                Event::Started { result: Ok(m), switched: false, .. } if m == "started x")),
            "{evs:?}"
        );
        let env = &f.envs()[0];
        assert!(
            env.contains(&("PRSTAT_REPO".into(), "o/r".into())),
            "{env:?}"
        );
    }

    #[test]
    fn without_hooks_the_built_in_scan_runs() {
        let f = crate::run::Fake::default();
        let evs = run_sessions(&f, HooksConfig::default(), vec![], Duration::ZERO);
        assert!(matches!(evs.first(), Some(Event::Sessions(_))), "{evs:?}");
    }

    #[test]
    fn started_message_inside_and_outside_tmux() {
        let s = Started {
            session: "x".into(),
            warning: None,
        };
        assert_eq!(started_message(&s, true), "started x");
        assert_eq!(
            started_message(&s, false),
            "started x; attach with: tmux attach -t x"
        );
        let w = Started {
            session: "x".into(),
            warning: Some("local feat/x has diverged from origin".into()),
        };
        assert_eq!(
            started_message(&w, true),
            "started x · local feat/x has diverged from origin"
        );
    }

    const EMPTY: &str = r#"{"x":{"clientMutationId":null}}"#;

    fn run_worker(api: &FakeApi, requests: Vec<Request>) -> Vec<Event> {
        let pending = AtomicUsize::new(requests.len());
        let (req_tx, req_rx) = mpsc::channel();
        let (ev_tx, ev_rx) = mpsc::channel();
        for r in requests {
            req_tx.send(r).unwrap();
        }
        drop(req_tx);
        worker(
            Fetcher::default(),
            api,
            &cfg(),
            None,
            &pending,
            req_rx,
            ev_tx,
        );
        assert_eq!(
            pending.load(Ordering::SeqCst),
            0,
            "every request accounted for"
        );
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
        worker(
            Fetcher::default(),
            &api,
            &cfg(),
            Some(&path),
            &AtomicUsize::new(1),
            req_rx,
            ev_tx,
        );
        let snap = crate::cache::load(&path, &crate::cache::cache_key(&cfg())).unwrap();
        assert_eq!(snap.prs.len(), 2);
    }

    #[test]
    fn worker_leaves_cache_alone_after_a_failed_refresh() {
        let path = cache_file("bad");
        let api = FakeApi::new(vec![Err(GithubError::Unauthorized { from: None })]);
        let (req_tx, req_rx) = mpsc::channel();
        let (ev_tx, _ev_rx) = mpsc::channel();
        req_tx.send(Request::Refresh).unwrap();
        drop(req_tx);
        worker(
            Fetcher::default(),
            &api,
            &cfg(),
            Some(&path),
            &AtomicUsize::new(1),
            req_rx,
            ev_tx,
        );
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
                ..
            } => assert_eq!(cards.len(), 2),
            e => panic!("unexpected {e:?}"),
        }
    }

    #[test]
    fn worker_refresh_error_is_string() {
        let api = FakeApi::new(vec![Err(GithubError::Unauthorized { from: None })]);
        let events = run_worker(&api, vec![Request::Refresh]);
        assert!(
            matches!(&events[0], Event::Loaded { result: Err(s), pause_until: None, .. } if s.contains("401"))
        );
    }

    #[test]
    fn worker_pauses_when_rate_limited() {
        let until = Utc::now() + chrono::TimeDelta::minutes(10);
        let api = FakeApi::new(vec![Err(GithubError::RateLimited { until: Some(until) })]);
        let events = run_worker(&api, vec![Request::Refresh]);
        assert!(
            matches!(&events[0], Event::Loaded { result: Err(s), pause_until: Some(t), .. }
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
            matches!(&events[0], Event::Loaded { result: Ok(_), pause_until: Some(t), .. }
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
    fn worker_make_ready_failure_still_refreshes() {
        // It may have failed after marking the PR ready, so the board refreshes
        // to show what actually happened.
        let api = FakeApi::new(vec![
            Ok(serde_json::from_str(EMPTY).unwrap()),
            Err(GithubError::Api("nope".into())),
            Ok(serde_json::from_str(PAGE).unwrap()),
        ]);
        let mut draft = pr();
        draft.is_draft = true;
        let events = run_worker(&api, vec![Request::MakeReady(Box::new(draft))]);
        assert_eq!(events.len(), 2);
        assert!(matches!(&events[0], Event::ActionDone(Err(m)) if m.contains("nope")));
        assert!(matches!(&events[1], Event::Loaded { result: Ok(_), .. }));
    }

    #[test]
    fn worker_requests_a_bot_the_card_shows_as_requested() {
        let mut p = pr();
        p.requested_reviewers.push("review-bot".into());
        let api = FakeApi::ok(&[r#"{"user":{"id":"U"}}"#, EMPTY, PAGE]);
        let events = run_worker(&api, vec![Request::MakeReady(Box::new(p))]);
        assert!(matches!(&events[0], Event::ActionDone(Ok(m)) if m == "requested review-bot"));
        assert!(matches!(&events[1], Event::Loaded { .. }));
    }

    /// Answers like FakeApi, but notes how many events had reached the board
    /// by the time the refresh's search query went out.
    struct Watching<'a> {
        api: FakeApi,
        events: &'a Receiver<Event>,
        seen_at_search: std::cell::Cell<Option<usize>>,
    }

    impl Graphql for Watching<'_> {
        fn graphql(
            &self,
            query: &str,
            vars: serde_json::Value,
        ) -> Result<serde_json::Value, GithubError> {
            if query.contains("search(") {
                self.seen_at_search
                    .set(Some(self.events.try_iter().count()));
            }
            self.api.graphql(query, vars)
        }
    }

    #[test]
    fn ready_result_is_sent_before_the_refresh_starts() {
        let (req_tx, req_rx) = mpsc::channel();
        let (ev_tx, ev_rx) = mpsc::channel();
        let api = Watching {
            api: FakeApi::ok(&[r#"{"user":{"id":"U"}}"#, EMPTY, PAGE]),
            events: &ev_rx,
            seen_at_search: std::cell::Cell::new(None),
        };
        req_tx.send(Request::MakeReady(Box::new(pr()))).unwrap();
        drop(req_tx);
        worker(
            Fetcher::default(),
            &api,
            &cfg(),
            None,
            &AtomicUsize::new(1),
            req_rx,
            ev_tx,
        );
        assert_eq!(api.seen_at_search.get(), Some(1));
    }

    #[test]
    fn ready_messages_say_what_happened() {
        let d = |marked_ready, requested| Done {
            marked_ready,
            requested,
        };
        assert_eq!(
            ready_message(d(true, true), Some("review-bot")),
            "marked ready, requested review-bot"
        );
        assert_eq!(
            ready_message(d(true, false), Some("review-bot")),
            "marked ready, review-bot already requested"
        );
        assert_eq!(
            ready_message(d(false, true), Some("review-bot")),
            "requested review-bot"
        );
        assert_eq!(ready_message(d(true, false), None), "marked ready");
        assert_eq!(
            ready_message(d(false, false), None),
            "already ready for review"
        );
    }

    #[test]
    fn worker_reports_hidden_prs() {
        let mut page: serde_json::Value = serde_json::from_str(PAGE).unwrap();
        page["search"]["nodes"][1] = serde_json::Value::Null;
        let api = FakeApi::new(vec![Ok(page)]);
        let events = run_worker(&api, vec![Request::Refresh]);
        assert!(matches!(&events[0], Event::Loaded { hidden: 1, .. }));
    }

    fn sched() -> (Scheduler, Instant) {
        let t0 = Instant::now();
        (Scheduler::new(Duration::from_secs(60), t0), t0)
    }

    #[test]
    fn scheduler_waits_for_the_interval_and_for_quiet() {
        let (mut s, t0) = sched();
        assert!(!s.due(t0 + Duration::from_secs(59), false));
        assert!(s.due(t0 + Duration::from_secs(60), false));
        assert!(!s.due(t0 + Duration::from_secs(60), true), "paused");
        s.sent(t0 + Duration::from_secs(60));
        assert!(s.busy());
        assert!(
            !s.due(t0 + Duration::from_secs(500), false),
            "one request at a time"
        );
    }

    #[test]
    fn scheduler_slows_down_while_unfocused() {
        let (mut s, t0) = sched();
        s.focus(false);
        assert!(!s.due(t0 + Duration::from_secs(60), false));
        assert!(s.due(t0 + Duration::from_secs(60) * UNFOCUSED_FACTOR, false));
        s.focus(true);
        assert!(
            s.due(t0 + Duration::from_secs(60), false),
            "catches up on focus"
        );
    }

    #[test]
    fn scheduler_counts_requests_until_the_worker_finishes_them() {
        let (mut s, t0) = sched();
        s.sent(t0);
        s.sent(t0);
        s.pending.fetch_sub(1, Ordering::SeqCst);
        assert!(s.busy(), "second refresh still running");
        s.pending.fetch_sub(1, Ordering::SeqCst);
        assert!(!s.busy());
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
