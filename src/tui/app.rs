//! Board state and key handling. Pure: no terminal, no network.

use crate::classify::Column;
use crate::config::{ChoiceConfig, CommandConfig, Config, TitleScroll};
use crate::hooks::{Marker, Markers};
use crate::list::{Card, visible_columns};
use crate::model::PullRequest;
use crate::state::Cursor;
use chrono::{DateTime, Local};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::collections::BTreeSet;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq)]
pub enum Mode {
    Normal,
    /// Asking whether to make this PR ready. It is a copy taken when `r` was
    /// pressed, so a refresh meanwhile can't change which PR is acted on.
    ConfirmReady(Box<PullRequest>),
    Help,
    Pick {
        cmd: usize,
        pr: Box<PullRequest>,
        choices: Vec<ChoiceConfig>,
        row: usize,
    },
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
    /// Run the attach hook for this PR.
    Attach(Box<PullRequest>),
    RunCommand {
        cmd: usize,
        pr: Box<PullRequest>,
        choices: Vec<ChoiceConfig>,
    },
}

pub struct App {
    /// Visible columns; Waiting is omitted when no bot is configured.
    pub columns: Vec<Column>,
    /// Cards per visible column, parallel to `columns`.
    pub cards: Vec<Vec<Card>>,
    pub col: usize,
    /// Selected row in each column.
    pub rows: Vec<usize>,
    /// The row moving up and down last chose. Moving sideways goes as close
    /// to it as the next column allows, without changing it, like vim's
    /// remembered column.
    want_row: usize,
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
    /// PR ids whose session is being started.
    pub starting: BTreeSet<String>,
    /// Card markers from the status hook.
    pub markers: Markers,
    pub commands: Vec<CommandConfig>,
    pub running: BTreeSet<(usize, String)>,
    /// How the selected card shows a title too long to fit.
    pub title_scroll: TitleScroll,
    /// How long the selected card has been selected, for scrolling its title.
    pub scroll_elapsed: Duration,
    /// The selected PR's URL and when it became selected.
    selection: Option<(String, Instant)>,
    /// Where the cursor was last time, until cards arrive to put it back on.
    restore: Option<Cursor>,
}

impl App {
    pub fn new(cfg: &Config) -> App {
        let columns = visible_columns(cfg);
        App {
            cards: vec![Vec::new(); columns.len()],
            rows: vec![0; columns.len()],
            want_row: 0,
            columns,
            col: 0,
            mode: Mode::Normal,
            loading: true,
            last_refresh: None,
            error: None,
            action_error: None,
            // Until the first key press.
            message: (!cfg.warnings.is_empty()).then(|| cfg.warnings.join(" · ")),
            hidden: 0,
            cached: false,
            bot_name: cfg.bot.as_ref().map(|b| b.name.clone()),
            paused_until: None,
            starting: BTreeSet::new(),
            markers: Markers::default(),
            commands: cfg.commands.clone(),
            running: BTreeSet::new(),
            title_scroll: cfg.title_scroll,
            scroll_elapsed: Duration::ZERO,
            selection: None,
            restore: None,
        }
    }

    /// Updates `scroll_elapsed`, starting the clock over whenever a different
    /// PR is selected, however the selection got there.
    pub fn tick(&mut self, now: Instant) {
        let id = self.selected().map(|c| c.pr.url.clone());
        if self.selection.as_ref().map(|(i, _)| i) != id.as_ref() {
            self.selection = id.map(|i| (i, now));
        }
        self.scroll_elapsed = self
            .selection
            .as_ref()
            .map_or(Duration::ZERO, |(_, since)| {
                now.saturating_duration_since(*since)
            });
    }

    /// Puts the cursor back where `saved` says once cards arrive. Moving the
    /// cursor first cancels it.
    pub fn restore(&mut self, saved: Cursor) {
        self.restore = Some(saved);
    }

    /// The cursor to remember: `None` while a restore is still pending, so it
    /// isn't overwritten before it has had its chance, or with nothing selected.
    pub fn cursor(&self) -> Option<Cursor> {
        if self.restore.is_some() {
            return None;
        }
        let card = self.selected()?;
        Some(Cursor {
            url: card.pr.url.clone(),
            column: self.columns[self.col],
            row: self.row(),
        })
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
            self.want_row = *r;
        }
    }

    /// Moves to column `col`, on the wanted row or its last card.
    fn set_col(&mut self, col: usize) {
        self.col = col.min(self.columns.len().saturating_sub(1));
        let last = self.column_len().saturating_sub(1);
        if let Some(r) = self.rows.get_mut(self.col) {
            *r = self.want_row.min(last);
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
            Mode::Pick {
                cmd,
                pr,
                choices,
                row,
            } => self.pick_key(key, cmd, pr, choices, row),
            Mode::Normal => {
                self.message = None;
                self.action_error = None;
                self.normal_key(key)
            }
        }
    }

    fn normal_key(&mut self, key: KeyEvent) -> Action {
        // Moving means the saved cursor no longer matters; `?` or a key
        // that only dismisses a message shouldn't lose it.
        if matches!(
            key.code,
            KeyCode::Char('h' | 'j' | 'k' | 'l' | 'g' | 'G')
                | KeyCode::Left
                | KeyCode::Right
                | KeyCode::Up
                | KeyCode::Down
        ) {
            self.restore = None;
        }
        match key.code {
            KeyCode::Char('h') | KeyCode::Left => self.set_col(self.col.saturating_sub(1)),
            KeyCode::Char('l') | KeyCode::Right => self.set_col(self.col + 1),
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
            KeyCode::Char(c) => return self.command_key(c),
            _ => {}
        }
        Action::None
    }

    fn command_key(&mut self, c: char) -> Action {
        let Some(cmd) = self.commands.iter().position(|k| k.key == c) else {
            return Action::None;
        };
        let Some(card) = self.selected() else {
            return Action::None;
        };
        if self.running.contains(&(cmd, card.pr.id.clone())) {
            return Action::None;
        }
        let pr = Box::new(card.pr.clone());
        let choices = self.commands[cmd].choices.clone();
        if choices.is_empty() {
            return Action::RunCommand { cmd, pr, choices };
        }
        self.mode = Mode::Pick {
            cmd,
            pr,
            choices,
            row: 0,
        };
        Action::None
    }

    fn pick_key(
        &mut self,
        key: KeyEvent,
        cmd: usize,
        pr: Box<PullRequest>,
        mut choices: Vec<ChoiceConfig>,
        mut row: usize,
    ) -> Action {
        match key.code {
            KeyCode::Enter => return Action::RunCommand { cmd, pr, choices },
            KeyCode::Esc | KeyCode::Char('q') => return Action::None,
            KeyCode::Char('j') | KeyCode::Down => {
                row = (row + 1).min(choices.len().saturating_sub(1));
            }
            KeyCode::Char('k') | KeyCode::Up => row = row.saturating_sub(1),
            KeyCode::Char(' ') => {
                if let Some(c) = choices.get_mut(row) {
                    c.enabled = !c.enabled;
                }
            }
            KeyCode::Char('+' | 'l') | KeyCode::Right => {
                if let Some(c) = choices.get_mut(row) {
                    c.count = c.count.saturating_add(1).min(99);
                }
            }
            KeyCode::Char('-' | 'h') | KeyCode::Left => {
                if let Some(c) = choices.get_mut(row) {
                    c.count = c.count.saturating_sub(1).max(1);
                }
            }
            _ => {}
        }
        self.mode = Mode::Pick {
            cmd,
            pr,
            choices,
            row,
        };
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
        self.place(cards, now, false);
    }

    /// Shows `cards`, keeping the cursor on the same PR, or on the restored
    /// one while a restore is pending. A restore whose PR isn't there yet is
    /// kept for the first fetch when `from_cache`.
    fn place(&mut self, cards: Vec<Card>, now: DateTime<Local>, from_cache: bool) {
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
        let restore = self.restore.take();
        let previous = restore.as_ref().map(|r| r.url.clone()).or(previous);
        let found = previous.and_then(|url| {
            self.cards
                .iter()
                .enumerate()
                .find_map(|(ci, col)| col.iter().position(|c| c.pr.url == url).map(|ri| (ci, ri)))
        });
        let placed = found.is_some() || restore.is_some();
        if let Some((ci, ri)) = found {
            self.col = ci;
            self.rows[ci] = ri;
        } else if let Some(saved) = restore {
            self.col = self
                .columns
                .iter()
                .position(|c| *c == saved.column)
                .unwrap_or(0);
            self.rows[self.col] = saved.row;
            if from_cache {
                self.restore = Some(saved);
            }
        }
        for ci in 0..self.cards.len() {
            self.rows[ci] = self.rows[ci].min(self.cards[ci].len().saturating_sub(1));
        }
        // The cursor followed its PR, or went back where it was: aim for
        // that row from here on.
        if placed {
            self.want_row = self.row();
        }
    }

    /// Shows PRs from the on-disk cache while the first refresh is still running.
    pub fn on_cached(&mut self, cards: Vec<Card>, fetched_at: DateTime<Local>) {
        self.place(cards, fetched_at, true);
        self.loading = true;
        self.cached = true;
    }

    pub fn on_markers(&mut self, markers: Markers) {
        self.markers = markers;
    }

    /// The card marker for `pr`.
    pub fn marker(&self, pr: &PullRequest) -> Option<Marker> {
        self.markers.for_pr(pr)
    }

    /// The attach hook for `pr_id` finished.
    pub fn on_started(&mut self, pr_id: &str, result: Result<String, String>) {
        self.starting.remove(pr_id);
        self.on_action_done(result);
    }

    pub fn on_command_done(&mut self, cmd: usize, pr_id: &str, result: Result<String, String>) {
        self.running.remove(&(cmd, pr_id.to_string()));
        self.on_action_done(result);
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

    /// Columns of 3, 1, 0 and 4 cards, the last column empty.
    fn uneven() -> App {
        let mut app = App::new(&cfg());
        let mut cards = Vec::new();
        for (n, column) in [
            (1, Column::SelfReview),
            (2, Column::SelfReview),
            (3, Column::SelfReview),
            (4, Column::WaitingForBot),
            (5, Column::Lfr),
            (6, Column::Lfr),
            (7, Column::Lfr),
            (8, Column::Lfr),
        ] {
            cards.push(card(n, "x", column, vec![]));
        }
        app.on_loaded(Ok(cards), now());
        app
    }

    #[test]
    fn sideways_moves_keep_the_wanted_row_like_vim() {
        let mut app = uneven();
        app.on_key(key('G'));
        assert_eq!(selected(&app), 3);
        // Waiting has one card: snap up to it.
        app.on_key(key('l'));
        assert_eq!(selected(&app), 4);
        // Fix comments is empty; the wanted row survives it.
        app.on_key(key('l'));
        assert!(app.selected().is_none());
        // LFR has four: back down to the third.
        app.on_key(key('l'));
        assert_eq!(selected(&app), 7);
        app.on_key(key('h'));
        app.on_key(key('h'));
        app.on_key(key('h'));
        assert_eq!(selected(&app), 3);
    }

    #[test]
    fn vertical_moves_set_the_wanted_row() {
        let mut app = uneven();
        app.on_key(key('G'));
        app.on_key(key('l'));
        // Moving up in a short column lowers the wanted row.
        app.on_key(key('k'));
        app.on_key(key('l'));
        app.on_key(key('l'));
        assert_eq!(selected(&app), 5);
        app.on_key(key('G'));
        app.on_key(key('h'));
        app.on_key(key('h'));
        app.on_key(key('h'));
        assert_eq!(selected(&app), 3);
    }

    #[test]
    fn a_refresh_that_moves_the_selected_pr_moves_the_wanted_row() {
        let mut app = uneven();
        app.on_key(key('G'));
        let mut cards: Vec<Card> = app.cards.concat();
        cards.retain(|c| c.pr.number != 1);
        app.on_loaded(Ok(cards), now());
        assert_eq!(app.rows[0], 1);
        app.on_key(key('l'));
        app.on_key(key('l'));
        app.on_key(key('l'));
        assert_eq!(selected(&app), 6);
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
    fn config_warnings_show_at_start() {
        let mut c = cfg();
        c.warnings = vec!["one".into(), "two".into()];
        assert_eq!(App::new(&c).message.as_deref(), Some("one · two"));
        assert_eq!(App::new(&cfg()).message, None);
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
        app.on_started("PR_1", Ok("started x".into()));
        assert_eq!(app.message.as_deref(), Some("started x"));
        assert!(!app.starting.contains("PR_1"));
        app.on_started("PR_2", Err("boom".into()));
        assert_eq!(app.action_error.as_deref(), Some("boom"));
        assert!(app.starting.is_empty());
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

    fn saved(number: u64, column: Column, row: usize) -> Cursor {
        Cursor {
            url: format!("https://github.com/o/r/pull/{number}"),
            column,
            row,
        }
    }

    #[test]
    fn restore_selects_saved_url() {
        let mut app = App::new(&cfg());
        app.restore(saved(4, Column::FixComments, 0));
        app.on_cached(
            vec![
                card(1, "One", Column::SelfReview, vec![]),
                card(3, "Three", Column::FixComments, vec![]),
                card(4, "Four", Column::FixComments, vec![]),
            ],
            now(),
        );
        assert_eq!(selected(&app), 4);
        assert_eq!(app.cursor(), Some(saved(4, Column::FixComments, 1)));
    }

    #[test]
    fn restore_falls_back_to_column_and_row() {
        let mut app = App::new(&cfg());
        app.restore(saved(9, Column::Lfr, 5));
        app.on_loaded(
            Ok(vec![
                card(1, "One", Column::SelfReview, vec![]),
                card(2, "Two", Column::Lfr, vec![]),
                card(3, "Three", Column::Lfr, vec![]),
            ]),
            now(),
        );
        assert_eq!(app.columns[app.col], Column::Lfr);
        assert_eq!(selected(&app), 3);
    }

    #[test]
    fn restore_with_hidden_column_uses_first() {
        let mut c = cfg();
        c.bot = None;
        let mut app = App::new(&c);
        app.restore(saved(9, Column::WaitingForBot, 1));
        app.on_loaded(
            Ok(vec![
                card(1, "One", Column::SelfReview, vec![]),
                card(2, "Two", Column::SelfReview, vec![]),
                card(3, "Three", Column::SelfReview, vec![]),
            ]),
            now(),
        );
        assert_eq!(app.col, 0);
        assert_eq!(selected(&app), 2);
    }

    #[test]
    fn restore_waits_for_fetch_when_not_cached() {
        let mut app = App::new(&cfg());
        app.restore(saved(4, Column::Lfr, 0));
        app.on_cached(vec![card(1, "One", Column::SelfReview, vec![])], now());
        app.on_loaded(
            Ok(vec![
                card(1, "One", Column::SelfReview, vec![]),
                card(4, "Four", Column::Lfr, vec![]),
            ]),
            now(),
        );
        assert_eq!(selected(&app), 4);
    }

    #[test]
    fn key_cancels_restore() {
        let mut app = App::new(&cfg());
        app.restore(saved(4, Column::Lfr, 0));
        app.on_cached(
            vec![
                card(3, "Three", Column::Lfr, vec![]),
                card(5, "Five", Column::Lfr, vec![]),
            ],
            now(),
        );
        assert_eq!(selected(&app), 3);
        app.on_key(key('j'));
        app.on_loaded(
            Ok(vec![
                card(3, "Three", Column::Lfr, vec![]),
                card(4, "Four", Column::Lfr, vec![]),
                card(5, "Five", Column::Lfr, vec![]),
            ]),
            now(),
        );
        assert_eq!(selected(&app), 5);
    }

    #[test]
    fn only_moving_cancels_restore() {
        let mut app = App::new(&cfg());
        app.restore(saved(4, Column::Lfr, 0));
        app.on_key(key('?'));
        app.on_key(key('x'));
        app.on_loaded(
            Ok(vec![
                card(1, "One", Column::SelfReview, vec![]),
                card(4, "Four", Column::Lfr, vec![]),
            ]),
            now(),
        );
        assert_eq!(selected(&app), 4);
    }

    #[test]
    fn no_cursor_while_restore_pending_or_empty() {
        let mut app = App::new(&cfg());
        assert_eq!(app.cursor(), None);
        app.restore(saved(4, Column::Lfr, 0));
        app.on_cached(vec![card(1, "One", Column::SelfReview, vec![])], now());
        assert_eq!(app.cursor(), None);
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
    fn secs(n: u64) -> std::time::Duration {
        std::time::Duration::from_secs(n)
    }

    #[test]
    fn tick_measures_time_since_selection() {
        let mut app = loaded();
        let t0 = std::time::Instant::now();
        app.tick(t0);
        app.tick(t0 + secs(2));
        assert_eq!(app.scroll_elapsed, secs(2));
    }

    #[test]
    fn tick_resets_when_selection_moves() {
        let mut app = loaded();
        let t0 = std::time::Instant::now();
        app.tick(t0);
        app.on_key(key('j'));
        app.tick(t0 + secs(3));
        assert_eq!(app.scroll_elapsed, secs(0));
        app.tick(t0 + secs(4));
        assert_eq!(app.scroll_elapsed, secs(1));
    }

    #[test]
    fn tick_keeps_time_when_same_pr_after_reload() {
        let mut app = loaded();
        let t0 = std::time::Instant::now();
        app.tick(t0);
        app.on_loaded(
            Ok(vec![
                card(1, "One", Column::SelfReview, vec![]),
                card(2, "Two", Column::SelfReview, vec![]),
            ]),
            now(),
        );
        app.tick(t0 + secs(2));
        assert_eq!(selected(&app), 1);
        assert_eq!(app.scroll_elapsed, secs(2));
    }

    #[test]
    fn tick_resets_when_reload_drops_selected_pr() {
        let mut app = loaded();
        let t0 = std::time::Instant::now();
        app.tick(t0);
        app.on_loaded(Ok(vec![card(2, "Two", Column::SelfReview, vec![])]), now());
        app.tick(t0 + secs(2));
        assert_eq!(selected(&app), 2);
        assert_eq!(app.scroll_elapsed, secs(0));
    }

    #[test]
    fn tick_with_nothing_selected_is_zero() {
        let mut app = App::new(&cfg());
        let t0 = std::time::Instant::now();
        app.tick(t0);
        app.tick(t0 + secs(5));
        assert_eq!(app.scroll_elapsed, secs(0));
    }

    fn choice(name: &str, count: u8, enabled: bool) -> crate::config::ChoiceConfig {
        crate::config::ChoiceConfig {
            name: name.into(),
            count,
            description: None,
            enabled,
        }
    }

    fn with_commands(mut app: App) -> App {
        app.commands = vec![
            crate::config::CommandConfig {
                key: 'v',
                name: "Loop".into(),
                run: "true".into(),
                choices: vec![choice("code", 2, true), choice("perf", 1, false)],
            },
            crate::config::CommandConfig {
                key: 'e',
                name: "Edit".into(),
                run: "true".into(),
                choices: Vec::new(),
            },
        ];
        app
    }

    #[test]
    fn command_without_choices_runs_at_once() {
        let mut app = with_commands(loaded());
        assert!(matches!(
            app.on_key(key('e')),
            Action::RunCommand { cmd: 1, pr, choices } if pr.number == 1 && choices.is_empty()
        ));
        assert_eq!(app.mode, Mode::Normal);
    }

    #[test]
    fn command_with_choices_opens_picker() {
        let mut app = with_commands(loaded());
        assert_eq!(app.on_key(key('v')), Action::None);
        let expected = app.commands[0].choices.clone();
        assert!(matches!(
            &app.mode,
            Mode::Pick { cmd: 0, row: 0, pr, choices } if pr.number == 1 && *choices == expected
        ));
    }

    fn pick_choices(app: &App) -> Vec<crate::config::ChoiceConfig> {
        match &app.mode {
            Mode::Pick { choices, .. } => choices.clone(),
            m => panic!("not picking: {m:?}"),
        }
    }

    fn pick_row(app: &App) -> usize {
        match &app.mode {
            Mode::Pick { row, .. } => *row,
            m => panic!("not picking: {m:?}"),
        }
    }

    #[test]
    fn picker_keys() {
        let mut app = with_commands(loaded());
        app.on_key(key('v'));
        for c in ['+', '+', 'j', ' ', '-'] {
            assert_eq!(app.on_key(key(c)), Action::None);
        }
        assert!(matches!(
            app.on_key(code(KeyCode::Enter)),
            Action::RunCommand { cmd: 0, pr, choices }
                if pr.number == 1
                    && choices == vec![choice("code", 4, true), choice("perf", 1, true)]
        ));
        assert_eq!(app.mode, Mode::Normal);

        app.on_key(key('v'));
        app.on_key(key('k'));
        assert_eq!(pick_row(&app), 0);
        app.on_key(code(KeyCode::Down));
        app.on_key(key('j'));
        assert_eq!(pick_row(&app), 1);
        app.on_key(code(KeyCode::Up));
        assert_eq!(pick_row(&app), 0);
        app.on_key(key('j'));
        app.on_key(key('-'));
        app.on_key(key('h'));
        app.on_key(code(KeyCode::Left));
        assert_eq!(pick_choices(&app)[1].count, 1);
        for _ in 0..120 {
            app.on_key(key('+'));
        }
        assert_eq!(pick_choices(&app)[1].count, 99);
        app.on_key(key('l'));
        app.on_key(code(KeyCode::Right));
        assert_eq!(pick_choices(&app)[1].count, 99);
        app.on_key(key('x'));
        assert!(matches!(app.mode, Mode::Pick { .. }));
    }

    #[test]
    fn picker_cancel() {
        let mut app = with_commands(loaded());
        for k in [code(KeyCode::Esc), key('q')] {
            app.on_key(key('v'));
            assert_eq!(app.on_key(k), Action::None);
            assert_eq!(app.mode, Mode::Normal);
        }
    }

    #[test]
    fn picker_reopens_from_config() {
        let mut app = with_commands(loaded());
        app.on_key(key('v'));
        app.on_key(key('+'));
        app.on_key(code(KeyCode::Esc));
        app.on_key(key('v'));
        assert_eq!(pick_choices(&app), app.commands[0].choices);
    }

    #[test]
    fn picker_keeps_its_pr_across_reload() {
        let mut app = with_commands(loaded());
        app.on_key(key('v'));
        app.on_loaded(
            Ok(vec![
                card(2, "Two", Column::Lfr, vec![]),
                card(3, "Three", Column::SelfReview, vec![]),
            ]),
            now(),
        );
        assert!(matches!(
            app.on_key(code(KeyCode::Enter)),
            Action::RunCommand { pr, .. } if pr.number == 1
        ));
    }

    #[test]
    fn command_ignored_while_running() {
        let mut app = with_commands(loaded());
        let id = app.selected().unwrap().pr.id.clone();
        app.running.insert((1, id.clone()));
        assert_eq!(app.on_key(key('e')), Action::None);
        app.on_command_done(1, &id, Ok("x".into()));
        assert!(app.running.is_empty());
        assert_eq!(app.message.as_deref(), Some("x"));
        assert!(matches!(app.on_key(key('e')), Action::RunCommand { .. }));
    }

    #[test]
    fn command_keys_need_a_card() {
        let mut app = with_commands(App::new(&cfg()));
        for c in ['v', 'e'] {
            assert_eq!(app.on_key(key(c)), Action::None);
            assert_eq!(app.mode, Mode::Normal);
        }
    }
}
