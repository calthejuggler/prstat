//! The interactive board: terminal setup, event loop and the background worker.

pub mod app;
pub mod theme;
pub mod view;

use crate::cache;
use crate::config::Config;
use crate::config::{ChoiceConfig, HooksConfig, LocalConfig};
use crate::github::{Client, Done, Fetcher, GithubError, Graphql, make_ready};
use crate::hooks::{
    Markers, attach_env, command_env, repos_env, run_attach, run_command, run_status,
};
use crate::list::{Card, cards};
use crate::model::PullRequest;
use crate::run::{Run, System};
use crate::state::{self, Cursor};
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
    /// The status hook's latest markers.
    Markers(Markers),
    /// The status hook started failing.
    StatusFailed(String),
    /// The attach hook finished: the status-line note, or why it failed.
    Started {
        pr_id: String,
        result: Result<String, String>,
    },
    CommandDone {
        cmd: usize,
        pr_id: String,
        result: Result<String, String>,
    },
}

/// Work for the session thread.
#[derive(Debug)]
pub enum SessionRequest {
    /// Run the attach hook for this PR.
    Hook(Box<PullRequest>),
    Command {
        cmd: usize,
        pr_id: String,
        run: String,
        env: Vec<(String, String)>,
    },
}

/// How often the status hook runs.
const SCAN_EVERY: Duration = Duration::from_secs(5);

/// What the session thread works with.
struct SessionCtx<'a> {
    /// Runs the attach hook.
    run: &'a dyn Run,
    /// Runs the status hook, with a shorter timeout.
    status_run: &'a dyn Run,
    local: &'a LocalConfig,
    hooks: &'a HooksConfig,
    every: Duration,
}

/// Runs the status hook (on its own thread, every `ctx.every` and right
/// after each attach) and the attach hook (on this one), so neither waits
/// for the other. Separate from the GitHub worker so a slow fetch never
/// delays them. Returns when `rx` closes.
fn session_worker(ctx: &SessionCtx, rx: &Receiver<SessionRequest>, tx: &Sender<Event>) {
    let (kick, kicked) = mpsc::channel::<()>();
    std::thread::scope(|s| {
        if let Some(cmd) = &ctx.hooks.status {
            let tx = tx.clone();
            s.spawn(move || status_loop(ctx, cmd, &kicked, &tx));
        }
        while let Ok(req) = rx.recv() {
            match req {
                SessionRequest::Hook(pr) => {
                    let result = match &ctx.hooks.attach {
                        Some(cmd) => run_attach(ctx.run, cmd, &attach_env(&pr, ctx.local)),
                        None => Err("no attach hook configured".into()),
                    };
                    if tx
                        .send(Event::Started {
                            pr_id: pr.id.clone(),
                            result,
                        })
                        .is_err()
                    {
                        break;
                    }
                    let _ = kick.send(());
                }
                SessionRequest::Command {
                    cmd,
                    pr_id,
                    run,
                    env,
                } => {
                    let result = run_command(ctx.run, &run, &env);
                    if tx.send(Event::CommandDone { cmd, pr_id, result }).is_err() {
                        break;
                    }
                }
            }
        }
        // Dropping `kick` ends the status loop.
        drop(kick);
    });
}

/// Runs the status hook now, then whenever kicked or `ctx.every` passes,
/// until `kicked` closes or the board goes away.
fn status_loop(ctx: &SessionCtx, cmd: &str, kicked: &Receiver<()>, tx: &Sender<Event>) {
    let mut failing = false;
    loop {
        let ev = match run_status(ctx.status_run, cmd, &[repos_env(ctx.local)]) {
            Ok(m) => {
                failing = false;
                Some(Event::Markers(m))
            }
            Err(e) => (!std::mem::replace(&mut failing, true)).then_some(Event::StatusFailed(e)),
        };
        if ev.is_some_and(|ev| tx.send(ev).is_err()) {
            return;
        }
        match kicked.recv_timeout(ctx.every) {
            Ok(()) => while kicked.try_recv().is_ok() {},
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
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
    let state_file = state::default_path();
    if let Some(saved) = state_file.as_deref().and_then(state::load) {
        app.restore(saved);
    }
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
        hook: cfg.hooks.attach.is_some(),
        local: cfg.local.clone(),
    };
    let result = event_loop(
        &mut terminal,
        &mut app,
        &mut sched,
        &req_tx,
        &ev_rx,
        &sessions,
        state_file.as_deref(),
    );
    let _ = execute!(std::io::stdout(), DisableBracketedPaste, DisableFocusChange);
    ratatui::restore();
    result
}

/// Saves the board's cursor to `path` when it differs from `written`, the
/// last one saved.
fn remember(app: &App, path: Option<&Path>, written: &mut Option<Cursor>) {
    let (Some(path), Some(cursor)) = (path, app.cursor()) else {
        return;
    };
    if written.as_ref() != Some(&cursor) {
        let _ = state::save(path, &cursor);
        *written = Some(cursor);
    }
}

/// The event loop's handle on the session thread.
struct Sessions {
    tx: Sender<SessionRequest>,
    /// There is an attach hook.
    hook: bool,
    local: LocalConfig,
}

/// `a`: ask the session thread to run the attach hook for `pr`.
fn attach(app: &mut App, pr: Box<PullRequest>, sessions: &Sessions) {
    if !sessions.hook {
        app.message = Some("no attach hook configured (see docs/prstat-tmux.md)".into());
        return;
    }
    app.message = Some(format!("attaching #{}…", pr.number));
    app.starting.insert(pr.id.clone());
    if sessions.tx.send(SessionRequest::Hook(pr)).is_err() {
        app.action_error = Some("the session thread stopped; restart prstat".into());
    }
}

fn run_command_request(
    app: &mut App,
    cmd: usize,
    pr: Box<PullRequest>,
    choices: Vec<ChoiceConfig>,
    local: &LocalConfig,
    sessions: &Sessions,
) {
    let command = &app.commands[cmd];
    let req = SessionRequest::Command {
        cmd,
        pr_id: pr.id.clone(),
        run: command.run.clone(),
        env: command_env(&pr, local, &command.name, &choices),
    };
    app.message = Some(format!("{} #{}…", command.name, pr.number));
    app.running.insert((cmd, pr.id.clone()));
    if sessions.tx.send(req).is_err() {
        app.action_error = Some("the session thread stopped; restart prstat".into());
    }
}

fn event_loop(
    terminal: &mut ratatui::DefaultTerminal,
    app: &mut App,
    sched: &mut Scheduler,
    req_tx: &Sender<Request>,
    ev_rx: &Receiver<Event>,
    sessions: &Sessions,
    state_file: Option<&Path>,
) -> std::io::Result<()> {
    let mut dirty = true;
    let mut written = None;
    let mut next_draw = Instant::now();
    loop {
        let now = Instant::now();
        app.loading = sched.busy();
        app.tick(now);
        if dirty {
            remember(app, state_file, &mut written);
        }
        if dirty || now >= next_draw {
            let mut wait = None;
            terminal.draw(|f| wait = view::render(app, f, Utc::now()))?;
            dirty = false;
            // While scrolling, wake just as the title next moves rather than a
            // fixed interval after this draw, so no step is shown twice.
            next_draw = now + wait.unwrap_or(IDLE_REDRAW);
        }

        let mut request = None;
        let until_redraw = next_draw.saturating_duration_since(Instant::now());
        if event::poll(until_redraw.min(Duration::from_millis(100)))? {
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
                    Action::Attach(pr) => attach(app, pr, sessions),
                    Action::RunCommand { cmd, pr, choices } => {
                        run_command_request(app, cmd, pr, choices, &sessions.local, sessions)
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
                Event::Markers(m) => app.on_markers(m),
                Event::StatusFailed(e) => app.action_error = Some(format!("status hook: {e}")),
                Event::Started { pr_id, result } => app.on_started(&pr_id, result),
                Event::CommandDone { cmd, pr_id, result } => {
                    app.on_command_done(cmd, &pr_id, result)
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

    #[test]
    fn remember_saves_the_cursor_only_when_it_changes() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir()
            .join(format!("prstat-remember-test-{nanos}"))
            .join("state.json");
        let mut app = App::new(&cfg());
        let mut written = None;
        remember(&app, Some(&path), &mut written);
        assert!(!path.exists(), "nothing selected, nothing written");
        app.on_loaded(
            Ok(vec![crate::list::testutil::card(
                1,
                "One",
                crate::classify::Column::SelfReview,
                vec![],
            )]),
            Local::now(),
        );
        remember(&app, Some(&path), &mut written);
        assert!(app.cursor().is_some());
        assert_eq!(state::load(&path), app.cursor());
        assert_eq!(written, app.cursor());
        std::fs::remove_file(&path).unwrap();
        remember(&app, Some(&path), &mut written);
        assert!(!path.exists(), "unchanged cursor isn't written again");
    }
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
        run_sessions_every(fake, hooks, requests, wait, Duration::from_millis(5))
    }

    fn run_sessions_every(
        fake: &crate::run::Fake,
        hooks: HooksConfig,
        requests: Vec<SessionRequest>,
        wait: Duration,
        every: Duration,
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
                    every,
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
            hook: true,
            local: LocalConfig::default(),
        };
        let mut app = App::new(&cfg());
        attach(&mut app, Box::new(pr()), &sessions);
        assert!(matches!(rx.try_recv(), Ok(SessionRequest::Hook(_))));
        assert_eq!(app.message.as_deref(), Some("attaching #1…"));
        assert!(app.starting.contains(&pr().id));
    }

    #[test]
    fn session_thread_runs_commands() {
        let f = crate::run::Fake::default().ok(&sh("go"), "ok\n");
        let evs = run_sessions(
            &f,
            HooksConfig::default(),
            vec![SessionRequest::Command {
                cmd: 2,
                pr_id: "id".into(),
                run: "go".into(),
                env: vec![("K".into(), "V".into())],
            }],
            Duration::from_millis(30),
        );
        assert!(
            evs.iter().any(|e| matches!(e,
                Event::CommandDone { cmd: 2, pr_id, result: Ok(m) } if pr_id == "id" && m == "ok")),
            "{evs:?}"
        );
        assert!(f.envs()[0].contains(&("K".into(), "V".into())));
    }

    #[test]
    fn command_request_marks_running() {
        let (tx, rx) = mpsc::channel();
        let sessions = Sessions {
            tx,
            hook: false,
            local: LocalConfig::default(),
        };
        let mut app = App::new(&cfg());
        app.commands = vec![crate::config::CommandConfig {
            key: 'v',
            name: "Loop".into(),
            run: "my-script".into(),
            choices: Vec::new(),
        }];
        run_command_request(
            &mut app,
            0,
            Box::new(pr()),
            Vec::new(),
            &LocalConfig::default(),
            &sessions,
        );
        assert!(app.running.contains(&(0, pr().id)));
        assert_eq!(app.message.as_deref(), Some("Loop #1…"));
        let Ok(SessionRequest::Command {
            cmd,
            pr_id,
            run,
            env,
        }) = rx.try_recv()
        else {
            panic!("no command request");
        };
        assert_eq!((cmd, pr_id, run.as_str()), (0, pr().id, "my-script"));
        assert!(env.contains(&("PRSTAT_COMMAND".into(), "Loop".into())));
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
                Event::Started { result: Ok(m), .. } if m == "started x")),
            "{evs:?}"
        );
        let env = &f.envs()[0];
        assert!(
            env.contains(&("PRSTAT_REPO".into(), "o/r".into())),
            "{env:?}"
        );
    }

    #[test]
    fn attach_does_not_wait_for_a_slow_status_hook() {
        let f = crate::run::Fake::default()
            .ok(&sh("st"), "")
            .slow(&sh("st"), Duration::from_millis(400))
            .ok(&sh("at"), "done\n");
        let (req_tx, req_rx) = mpsc::channel();
        let (ev_tx, ev_rx) = mpsc::channel();
        let local = LocalConfig::default();
        let hooks = hooks(Some("at"), Some("st"));
        let (f, local, hooks) = (&f, &local, &hooks);
        std::thread::scope(|s| {
            s.spawn(move || {
                let ctx = SessionCtx {
                    run: f,
                    status_run: f,
                    local,
                    hooks,
                    every: Duration::from_secs(60),
                };
                session_worker(&ctx, &req_rx, &ev_tx);
            });
            // Let the first status run start.
            std::thread::sleep(Duration::from_millis(50));
            let t = Instant::now();
            req_tx.send(SessionRequest::Hook(Box::new(pr()))).unwrap();
            loop {
                match ev_rx.recv_timeout(Duration::from_secs(2)).unwrap() {
                    Event::Started { result, .. } => {
                        assert_eq!(result.as_deref(), Ok("done"));
                        break;
                    }
                    _ => continue,
                }
            }
            assert!(
                t.elapsed() < Duration::from_millis(200),
                "{:?}",
                t.elapsed()
            );
            drop(req_tx);
        });
    }

    #[test]
    fn status_runs_again_right_after_an_attach() {
        let f = crate::run::Fake::default()
            .ok(&sh("st"), "")
            .ok(&sh("at"), "done\n");
        let evs = run_sessions_every(
            &f,
            hooks(Some("at"), Some("st")),
            vec![SessionRequest::Hook(Box::new(pr()))],
            Duration::from_millis(100),
            Duration::from_secs(60),
        );
        let markers = evs
            .iter()
            .filter(|e| matches!(e, Event::Markers(_)))
            .count();
        assert_eq!(markers, 2, "{evs:?}");
    }

    #[test]
    fn without_hooks_nothing_runs() {
        let f = crate::run::Fake::default();
        let evs = run_sessions(
            &f,
            HooksConfig::default(),
            vec![],
            Duration::from_millis(20),
        );
        assert!(evs.is_empty(), "{evs:?}");
        assert!(f.calls().is_empty());
    }

    #[test]
    fn a_without_an_attach_hook_says_so() {
        let (tx, rx) = mpsc::channel();
        let sessions = Sessions {
            tx,
            hook: false,
            local: LocalConfig::default(),
        };
        let mut app = App::new(&cfg());
        attach(&mut app, Box::new(pr()), &sessions);
        assert!(rx.try_recv().is_err());
        assert_eq!(
            app.message.as_deref(),
            Some("no attach hook configured (see docs/prstat-tmux.md)")
        );
        assert!(app.starting.is_empty());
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
