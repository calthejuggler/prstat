//! Board state and key handling. Pure: no terminal, no network.

use crate::classify::Column;
use crate::config::Config;
use crate::hooks::{Marker, Markers};
use crate::list::{Card, visible_columns};
use crate::model::PullRequest;
use crate::tmux::scan::SessionIndex;
use chrono::{DateTime, Local};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::collections::BTreeSet;

#[derive(Debug, Clone, PartialEq)]
pub enum Mode {
    Normal,
    /// Asking whether to make this PR ready. It is a copy taken when `r` was
    /// pressed, so a refresh meanwhile can't change which PR is acted on.
    ConfirmReady(Box<PullRequest>),
    Help,
}

/// What the event loop should do after a key press.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    None,
    Quit,
    Open(String),
    Copy(String),
    Refresh,
    MakeReady(Box<PullRequest>),
    /// Jump to the PR's tmux session, starting one if needed.
    Attach(Box<PullRequest>),
}

pub struct App {
    /// Visible columns; Waiting is omitted when no bot is configured.
    pub columns: Vec<Column>,
    /// Cards per visible column, parallel to `columns`.
    pub cards: Vec<Vec<Card>>,
    pub col: usize,
    /// Selected row in each column.
    pub rows: Vec<usize>,
    pub mode: Mode,
    pub loading: bool,
    pub last_refresh: Option<DateTime<Local>>,
    /// Why the last refresh failed; cleared by the next good one.
    pub error: Option<String>,
    /// Why the last `r` failed; cleared by the next key, not by a refresh.
    pub action_error: Option<String>,
    /// Transient note, cleared by the next key.
    pub message: Option<String>,
    /// PRs the last refresh couldn't see (SSO).
    pub hidden: usize,
    /// The cards come from the on-disk cache, not a refresh yet.
    pub cached: bool,
    pub bot_name: Option<String>,
    /// Automatic refresh is held off until then (rate limiting).
    pub paused_until: Option<DateTime<Local>>,
    /// The latest scan of tmux sessions and worktrees.
    pub sessions: SessionIndex,
    /// PR ids whose session is being started.
    pub starting: BTreeSet<String>,
    /// Quit once `a` has switched tmux away: set when running in a popup,
    /// which would otherwise stay open over the session.
    pub exit_on_attach: bool,
    /// Card markers: from the status hook, else from `sessions`.
    pub markers: Markers,
    /// Markers come from the status hook.
    status_hook: bool,
}

impl App {
    pub fn new(cfg: &Config) -> App {
        let columns = visible_columns(cfg);
        App {
            cards: vec![Vec::new(); columns.len()],
            rows: vec![0; columns.len()],
            columns,
            col: 0,
            mode: Mode::Normal,
            loading: true,
            last_refresh: None,
            error: None,
            action_error: None,
            message: None,
            hidden: 0,
            cached: false,
            bot_name: cfg.bot.as_ref().map(|b| b.name.clone()),
            paused_until: None,
            sessions: SessionIndex::default(),
            starting: BTreeSet::new(),
            exit_on_attach: false,
            markers: Markers::default(),
            status_hook: cfg.hooks.status.is_some(),
        }
    }

    pub fn selected(&self) -> Option<&Card> {
        self.cards.get(self.col)?.get(*self.rows.get(self.col)?)
    }

    fn column_len(&self) -> usize {
        self.cards.get(self.col).map_or(0, Vec::len)
    }

    fn set_row(&mut self, row: usize) {
        let last = self.column_len().saturating_sub(1);
        if let Some(r) = self.rows.get_mut(self.col) {
            *r = row.min(last);
        }
    }

    fn row(&self) -> usize {
        self.rows.get(self.col).copied().unwrap_or(0)
    }

    /// The selected PR's URL, if it is https: it comes from the API or the
    /// cache file, and is handed to the browser or the clipboard.
    fn selected_url(&self) -> Option<String> {
        self.selected()
            .map(|c| c.pr.url.clone())
            .filter(|u| u.starts_with("https://"))
    }

    pub fn on_key(&mut self, key: KeyEvent) -> Action {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return Action::Quit;
        }
        // Ctrl and Alt combinations aren't bindings; Shift is how R arrives.
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return Action::None;
        }
        match std::mem::replace(&mut self.mode, Mode::Normal) {
            Mode::Help => Action::None,
            // Enter, not y: y copies, so r then y out of habit must not
            // notify anyone.
            Mode::ConfirmReady(pr) if key.code == KeyCode::Enter => {
                self.loading = true;
                Action::MakeReady(pr)
            }
            Mode::ConfirmReady(_) => Action::None,
            Mode::Normal => {
                self.message = None;
                self.action_error = None;
                self.normal_key(key)
            }
        }
    }

    fn normal_key(&mut self, key: KeyEvent) -> Action {
        match key.code {
            KeyCode::Char('h') | KeyCode::Left => self.col = self.col.saturating_sub(1),
            KeyCode::Char('l') | KeyCode::Right => {
                self.col = (self.col + 1).min(self.columns.len().saturating_sub(1));
            }
            KeyCode::Char('j') | KeyCode::Down => self.set_row(self.row() + 1),
            KeyCode::Char('k') | KeyCode::Up => self.set_row(self.row().saturating_sub(1)),
            KeyCode::Char('g') => self.set_row(0),
            KeyCode::Char('G') => self.set_row(usize::MAX),
            KeyCode::Enter | KeyCode::Char('o') => {
                return self.selected_url().map_or(Action::None, Action::Open);
            }
            KeyCode::Char('y') => {
                return match self.selected_url() {
                    Some(url) => {
                        self.message = Some("copied".into());
                        Action::Copy(url)
                    }
                    None => Action::None,
                };
            }
            KeyCode::Char('r') => {
                if let Some(card) = self.selected() {
                    self.mode = Mode::ConfirmReady(Box::new(card.pr.clone()));
                }
            }
            // A refresh already running will show the latest; another would
            // only spend more of the rate limit.
            KeyCode::Char('R') if !self.loading => {
                self.loading = true;
                return Action::Refresh;
            }
            KeyCode::Char('a') => {
                if let Some(card) = self.selected()
                    && !self.starting.contains(&card.pr.id)
                {
                    return Action::Attach(Box::new(card.pr.clone()));
                }
            }
            KeyCode::Char('?') => self.mode = Mode::Help,
            KeyCode::Char('q') => return Action::Quit,
            _ => {}
        }
        Action::None
    }

    pub fn on_loaded(&mut self, result: Result<Vec<Card>, String>, now: DateTime<Local>) {
        self.loading = false;
        let cards = match result {
            Ok(c) => c,
            Err(e) => {
                self.error = Some(e);
                return;
            }
        };
        self.error = None;
        self.cached = false;
        self.last_refresh = Some(now);
        let previous = self.selected_url();
        let mut grouped = vec![Vec::new(); self.columns.len()];
        for card in cards {
            if let Some(i) = self.columns.iter().position(|c| *c == card.class.column) {
                grouped[i].push(card);
            }
        }
        self.cards = grouped;
        let found = previous.and_then(|url| {
            self.cards
                .iter()
                .enumerate()
                .find_map(|(ci, col)| col.iter().position(|c| c.pr.url == url).map(|ri| (ci, ri)))
        });
        if let Some((ci, ri)) = found {
            self.col = ci;
            self.rows[ci] = ri;
        }
        for ci in 0..self.cards.len() {
            self.rows[ci] = self.rows[ci].min(self.cards[ci].len().saturating_sub(1));
        }
    }

    /// Shows PRs from the on-disk cache while the first refresh is still running.
    pub fn on_cached(&mut self, cards: Vec<Card>, fetched_at: DateTime<Local>) {
        self.on_loaded(Ok(cards), fetched_at);
        self.loading = true;
        self.cached = true;
    }

    /// The PR's session or worktree. None for a fork PR: its branch name
    /// says nothing about local branches of the same name (often `main`).
    pub fn presence(&self, pr: &PullRequest) -> Option<&crate::tmux::scan::Presence> {
        if pr.is_cross_repository {
            return None;
        }
        self.sessions.get(&pr.repo, &pr.head_ref)
    }

    pub fn on_sessions(&mut self, index: SessionIndex) {
        if !self.status_hook {
            self.markers = Markers::parse(&crate::tmux::status_lines(&index));
        }
        self.sessions = index;
    }

    pub fn on_markers(&mut self, markers: Markers) {
        self.markers = markers;
    }

    /// The card marker for `pr`.
    pub fn marker(&self, pr: &PullRequest) -> Option<Marker> {
        self.markers.for_pr(pr)
    }

    /// A session start for `pr_id` finished; `switched` says tmux moved to
    /// it. Returns whether the board should quit.
    pub fn on_started(
        &mut self,
        pr_id: &str,
        result: Result<String, String>,
        switched: bool,
    ) -> bool {
        self.starting.remove(pr_id);
        let ok = result.is_ok();
        self.on_action_done(result);
        ok && switched && self.exit_on_attach
    }

    pub fn on_action_done(&mut self, result: Result<String, String>) {
        match result {
            Ok(m) => self.message = Some(m),
            Err(e) => self.action_error = Some(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classify::{Column, Reason};
    use crate::list::testutil::card;
    use crate::model::testutil::cfg;
    use chrono::TimeZone;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
    }

    fn code(k: KeyCode) -> KeyEvent {
        KeyEvent::new(k, KeyModifiers::NONE)
    }

    fn ctrl_c() -> KeyEvent {
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)
    }

    fn now() -> DateTime<Local> {
        Local.with_ymd_and_hms(2026, 12, 10, 12, 0, 0).unwrap()
    }

    /// Three cards in Self-review (#1-#3) and one in Fix comments (#4).
    fn loaded() -> App {
        let mut app = App::new(&cfg());
        app.on_loaded(
            Ok(vec![
                card(1, "One", Column::SelfReview, vec![Reason::Draft]),
                card(2, "Two", Column::SelfReview, vec![]),
                card(3, "Three", Column::SelfReview, vec![]),
                card(4, "Four", Column::FixComments, vec![]),
            ]),
            now(),
        );
        app
    }

    fn selected(app: &App) -> u64 {
        app.selected().unwrap().pr.number
    }

    #[test]
    fn starts_loading_with_all_columns() {
        let app = App::new(&cfg());
        assert!(app.loading);
        assert_eq!(app.columns, Column::ALL.to_vec());
        assert_eq!(app.cards.len(), 5);
        assert!(app.selected().is_none());
    }

    #[test]
    fn hides_waiting_column_without_bot() {
        let mut c = cfg();
        c.bot = None;
        let app = App::new(&c);
        assert_eq!(app.columns.len(), 4);
        assert!(!app.columns.contains(&Column::WaitingForBot));
    }

    #[test]
    fn vim_and_arrow_movement() {
        let mut app = loaded();
        assert_eq!(selected(&app), 1);
        app.on_key(key('l'));
        app.on_key(key('l'));
        assert_eq!(app.col, 2);
        assert_eq!(selected(&app), 4);
        for _ in 0..9 {
            app.on_key(code(KeyCode::Right));
        }
        assert_eq!(app.col, 4);
        app.on_key(key('h'));
        assert_eq!(app.col, 3);
        for _ in 0..9 {
            app.on_key(code(KeyCode::Left));
        }
        assert_eq!(app.col, 0);
        for _ in 0..3 {
            app.on_key(key('j'));
        }
        assert_eq!(app.rows[0], 2);
        app.on_key(key('k'));
        assert_eq!(app.rows[0], 1);
        app.on_key(key('g'));
        assert_eq!(app.rows[0], 0);
        app.on_key(key('G'));
        assert_eq!(app.rows[0], 2);
        app.on_key(code(KeyCode::Up));
        assert_eq!(app.rows[0], 1);
        app.on_key(code(KeyCode::Down));
        assert_eq!(app.rows[0], 2);
        app.on_key(code(KeyCode::Up));
        app.on_key(code(KeyCode::Up));
        app.on_key(code(KeyCode::Up));
        assert_eq!(app.rows[0], 0);
    }

    #[test]
    fn rows_are_per_column() {
        let mut app = loaded();
        app.on_key(key('j'));
        app.on_key(key('j'));
        app.on_key(key('l'));
        app.on_key(key('h'));
        assert_eq!(app.rows[0], 2);
        assert_eq!(selected(&app), 3);
    }

    #[test]
    fn enter_and_o_open() {
        let mut app = loaded();
        let url = app.selected().unwrap().pr.url.clone();
        assert_eq!(app.on_key(code(KeyCode::Enter)), Action::Open(url.clone()));
        assert_eq!(app.on_key(key('o')), Action::Open(url));
    }

    #[test]
    fn a_attaches_selected() {
        let mut app = loaded();
        assert!(matches!(app.on_key(key('a')), Action::Attach(p) if p.number == 1));
    }

    #[test]
    fn a_does_nothing_in_help() {
        let mut app = loaded();
        app.on_key(key('?'));
        assert_eq!(app.on_key(key('a')), Action::None);
    }

    #[test]
    fn a_ignored_while_starting() {
        let mut app = loaded();
        let id = app.selected().unwrap().pr.id.clone();
        app.starting.insert(id);
        assert_eq!(app.on_key(key('a')), Action::None);
    }

    #[test]
    fn on_started_clears_and_reports() {
        let mut app = loaded();
        app.starting.insert("PR_1".into());
        app.starting.insert("PR_2".into());
        app.on_started("PR_1", Ok("started x".into()), false);
        assert_eq!(app.message.as_deref(), Some("started x"));
        assert!(!app.starting.contains("PR_1"));
        app.on_started("PR_2", Err("boom".into()), false);
        assert_eq!(app.action_error.as_deref(), Some("boom"));
        assert!(app.starting.is_empty());
    }

    #[test]
    fn exits_after_switch_only_when_configured() {
        let mut app = loaded();
        assert!(!app.on_started("PR_1", Ok("started x".into()), true));
        app.exit_on_attach = true;
        assert!(app.on_started("PR_1", Ok("started x".into()), true));
        assert!(!app.on_started("PR_1", Ok("started x".into()), false));
        assert!(!app.on_started("PR_1", Err("boom".into()), false));
    }

    #[test]
    fn fork_prs_have_no_presence() {
        use crate::tmux::scan::Presence;
        let live = Presence::Live {
            target: "%1".into(),
            session: "x".into(),
        };
        let mut app = loaded();
        let mut idx = SessionIndex::default();
        idx.insert("o/r", "feat/x", live.clone());
        app.on_sessions(idx);
        let mut p = crate::model::testutil::pr();
        assert_eq!(app.presence(&p), Some(&live));
        p.is_cross_repository = true;
        assert_eq!(app.presence(&p), None);
    }

    #[test]
    fn markers_follow_sessions_without_a_status_hook() {
        use crate::hooks::Marker;
        use crate::tmux::scan::Presence;
        let worktree = Presence::Worktree { path: "/w".into() };
        let mut idx = SessionIndex::default();
        idx.insert("o/r", "feat/x", worktree);
        let p = crate::model::testutil::pr();

        let mut app = loaded();
        app.on_sessions(idx.clone());
        assert_eq!(app.marker(&p), Some(Marker::Idle));

        let mut c = cfg();
        c.hooks.status = Some("st".into());
        let mut app = App::new(&c);
        app.on_sessions(idx);
        assert_eq!(app.marker(&p), None);
        app.on_markers(crate::hooks::Markers::parse("o/r\tfeat/x\tactive\n"));
        assert_eq!(app.marker(&p), Some(Marker::Active));
    }

    #[test]
    fn on_sessions_replaces_index() {
        let mut app = loaded();
        let mut idx = crate::tmux::scan::SessionIndex::default();
        idx.add_session("x");
        app.on_sessions(idx.clone());
        assert_eq!(app.sessions, idx);
    }

    #[test]
    fn y_copies() {
        let mut app = loaded();
        let url = app.selected().unwrap().pr.url.clone();
        assert_eq!(app.on_key(key('y')), Action::Copy(url));
        assert_eq!(app.message.as_deref(), Some("copied"));
        app.on_key(key('j'));
        assert_eq!(app.message, None);
    }

    #[test]
    fn ready_requires_confirmation() {
        let mut app = loaded();
        assert_eq!(app.on_key(key('r')), Action::None);
        assert!(matches!(&app.mode, Mode::ConfirmReady(p) if p.number == 1));
        assert_eq!(app.on_key(key('n')), Action::None);
        assert_eq!(app.mode, Mode::Normal);
        assert!(!app.loading);
        app.on_key(key('r'));
        assert!(matches!(app.on_key(code(KeyCode::Enter)), Action::MakeReady(p) if p.number == 1));
        assert_eq!(app.mode, Mode::Normal);
        assert!(app.loading);
    }

    #[test]
    fn confirm_acts_on_pr_it_showed_even_after_reload() {
        let mut app = loaded();
        app.on_key(key('G'));
        assert_eq!(selected(&app), 3);
        app.on_key(key('r'));
        app.on_loaded(Ok(vec![card(1, "One", Column::SelfReview, vec![])]), now());
        assert!(matches!(&app.mode, Mode::ConfirmReady(p) if p.number == 3));
        assert!(matches!(app.on_key(code(KeyCode::Enter)), Action::MakeReady(p) if p.number == 3));
        assert_eq!(app.mode, Mode::Normal);
    }

    #[test]
    fn refresh_and_quit() {
        let mut app = loaded();
        assert_eq!(app.on_key(key('R')), Action::Refresh);
        assert!(app.loading);
        assert_eq!(app.on_key(key('q')), Action::Quit);
        assert_eq!(app.on_key(ctrl_c()), Action::Quit);
        app.on_key(key('?'));
        assert_eq!(app.on_key(ctrl_c()), Action::Quit);
        let mut app = loaded();
        app.on_key(key('r'));
        assert_eq!(app.on_key(ctrl_c()), Action::Quit);
    }

    #[test]
    fn help_toggles() {
        let mut app = loaded();
        assert_eq!(app.on_key(key('?')), Action::None);
        assert_eq!(app.mode, Mode::Help);
        assert_eq!(app.on_key(key('q')), Action::None);
        assert_eq!(app.mode, Mode::Normal);
    }

    #[test]
    fn keys_on_empty_board() {
        let mut app = App::new(&cfg());
        for c in "hjklgGoyrR?".chars() {
            let _ = app.on_key(key(c));
            if app.mode != Mode::Normal {
                app.on_key(key('x'));
            }
        }
        assert_eq!(app.on_key(code(KeyCode::Enter)), Action::None);
        assert_eq!(app.on_key(key('y')), Action::None);
        assert_eq!(app.on_key(key('r')), Action::None);
        assert_eq!(app.mode, Mode::Normal);
        assert!(app.selected().is_none());
    }

    #[test]
    fn selection_follows_pr_across_reload() {
        let mut app = loaded();
        app.on_key(key('j'));
        assert_eq!(selected(&app), 2);
        app.on_loaded(
            Ok(vec![
                card(1, "One", Column::SelfReview, vec![]),
                card(2, "Two", Column::Lfr, vec![]),
            ]),
            now(),
        );
        assert_eq!(app.columns[app.col], Column::Lfr);
        assert_eq!(selected(&app), 2);
    }

    #[test]
    fn selection_clamps_when_pr_gone() {
        let mut app = loaded();
        app.on_key(key('G'));
        app.on_loaded(Ok(vec![card(1, "One", Column::SelfReview, vec![])]), now());
        assert_eq!(app.col, 0);
        assert_eq!(app.rows[0], 0);
        assert_eq!(selected(&app), 1);
    }

    #[test]
    fn failed_refresh_keeps_cards() {
        let mut app = loaded();
        app.on_key(key('R'));
        app.on_loaded(Err("network error: down".into()), now());
        assert_eq!(app.cards.iter().map(Vec::len).sum::<usize>(), 4);
        assert_eq!(app.error.as_deref(), Some("network error: down"));
        assert!(!app.loading);
        app.on_loaded(Ok(vec![card(9, "Nine", Column::Lfr, vec![])]), now());
        assert!(app.error.is_none());
        assert_eq!(app.last_refresh, Some(now()));
    }

    #[test]
    fn cached_cards_show_while_still_loading() {
        let mut app = App::new(&cfg());
        let then = Local.with_ymd_and_hms(2026, 12, 9, 17, 30, 0).unwrap();
        app.on_cached(vec![card(1, "One", Column::Lfr, vec![])], then);
        assert!(app.loading);
        assert_eq!(app.last_refresh, Some(then));
        assert_eq!(app.cards.iter().map(Vec::len).sum::<usize>(), 1);
        assert_eq!(app.columns[app.col], Column::SelfReview);
    }

    #[test]
    fn action_results() {
        let mut app = loaded();
        app.on_action_done(Ok("requested review-bot".into()));
        assert_eq!(app.message.as_deref(), Some("requested review-bot"));
        app.on_action_done(Err("GitHub API error: nope".into()));
        assert_eq!(app.action_error.as_deref(), Some("GitHub API error: nope"));
    }

    #[test]
    fn action_error_survives_the_refresh_after_it() {
        let mut app = loaded();
        app.on_action_done(Err("GitHub API error: nope".into()));
        app.on_loaded(Ok(vec![card(9, "Nine", Column::Lfr, vec![])]), now());
        assert_eq!(app.action_error.as_deref(), Some("GitHub API error: nope"));
        app.on_key(key('j'));
        assert!(app.action_error.is_none(), "cleared by the next key");
    }

    #[test]
    fn modified_keys_do_nothing() {
        let mut app = loaded();
        for m in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
            for c in "qrRy".chars() {
                assert_eq!(
                    app.on_key(KeyEvent::new(KeyCode::Char(c), m)),
                    Action::None,
                    "{m:?}+{c}"
                );
                assert_eq!(app.mode, Mode::Normal);
            }
        }
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(app.on_key(ctrl_c), Action::Quit);
    }

    #[test]
    fn shifted_keys_still_work() {
        let mut app = loaded();
        let shift_r = KeyEvent::new(KeyCode::Char('R'), KeyModifiers::SHIFT);
        assert_eq!(app.on_key(shift_r), Action::Refresh);
    }

    #[test]
    fn refresh_key_is_ignored_while_one_is_running() {
        let mut app = loaded();
        app.loading = true;
        assert_eq!(app.on_key(key('R')), Action::None);
    }

    #[test]
    fn only_https_urls_are_opened_or_copied() {
        let mut app = App::new(&cfg());
        let mut c = card(1, "One", Column::SelfReview, vec![]);
        c.pr.url = "file:///etc/passwd".into();
        app.on_loaded(Ok(vec![c]), now());
        assert_eq!(app.on_key(code(KeyCode::Enter)), Action::None);
        assert_eq!(app.on_key(key('y')), Action::None);
    }

    #[test]
    fn confirm_needs_enter_not_y() {
        // y is the copy key, so r then y out of habit must not notify anyone.
        let mut app = loaded();
        app.on_key(key('r'));
        assert_eq!(app.on_key(key('y')), Action::None);
        assert_eq!(app.mode, Mode::Normal);
        app.on_key(key('r'));
        assert!(matches!(
            app.on_key(code(KeyCode::Enter)),
            Action::MakeReady(_)
        ));
    }
}
