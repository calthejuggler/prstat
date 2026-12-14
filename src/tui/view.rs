//! Drawing the board.

use crate::config::{ChoiceConfig, TitleScroll};
use crate::hooks::Marker;
use crate::list::Card;
use crate::model::PullRequest;
use crate::tui::app::{App, Mode};
use crate::tui::theme::{
    self, BASE_BG, ERROR_FG, HINT_FG, INVERSE_FG, MUTED_FG, QUESTION_BG, SELECTED_BG, STALE_FG,
    TEXT_FG,
};
use chrono::{DateTime, Local, Utc};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};
use std::time::Duration;

const MIN_COL_WIDTH: u16 = 24;
const CARD_HEIGHT: u16 = 5;
const MIN_WIDTH: u16 = 24;
const MIN_HEIGHT: u16 = 6;

/// How long a selected title sits still before it scrolls, and again after
/// each restart.
const SCROLL_DELAY: Duration = Duration::from_millis(1000);
/// Time per character of scrolling.
const SCROLL_STEP: Duration = Duration::from_millis(150);
/// How long `restart` holds the end of the title in view.
const SCROLL_END_HOLD: Duration = Duration::from_millis(1500);
const WRAP_GAP: &str = "   ";

const HELP: &[(&str, &str)] = &[
    ("h l / ← →", "Move between columns"),
    ("j k / ↓ ↑", "Move within a column"),
    ("g G", "Top / bottom of column"),
    ("enter o", "Open the PR in the browser"),
    (
        "a",
        "Run the attach hook for the PR (see [hooks] in the README)",
    ),
    ("r", ""), // filled in with the bot's name
    ("y", "Copy the PR URL"),
    ("R", "Refresh now"),
    ("?", "Help"),
    ("q ctrl-c", "Quit"),
];

/// Short age: `<1m`, `5m`, `3h`, `2d`.
pub fn age(since: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let mins = (now - since).num_minutes();
    match mins {
        ..1 => "<1m".into(),
        1..60 => format!("{mins}m"),
        60..1440 => format!("{}h", mins / 60),
        _ => format!("{}d", mins / 1440),
    }
}

fn truncate(s: &str, width: usize) -> String {
    if s.chars().count() <= width {
        s.to_string()
    } else if width == 0 {
        String::new()
    } else {
        let mut t: String = s.chars().take(width - 1).collect();
        t.push('…');
        t
    }
}

/// Where a title of `len` chars is in its scroll: time since the current
/// cycle began (restart starts over each cycle; wrap never does). `None` when
/// it doesn't scroll: it fits, or the mode is off.
fn scroll_phase(
    len: usize,
    width: usize,
    mode: TitleScroll,
    elapsed: Duration,
) -> Option<Duration> {
    let overflow = len.checked_sub(width).filter(|o| *o > 0)?;
    match mode {
        TitleScroll::Off => None,
        TitleScroll::Wrap => Some(elapsed),
        TitleScroll::Restart => {
            let cycle = SCROLL_DELAY
                + SCROLL_STEP * u32::try_from(overflow).unwrap_or(u32::MAX)
                + SCROLL_END_HOLD;
            Some(Duration::from_nanos(
                u64::try_from(elapsed.as_nanos() % cycle.as_nanos()).unwrap_or(0),
            ))
        }
    }
}

/// How long until the title next moves, or `None` if it doesn't scroll.
/// Redrawing then shows each step exactly once. The end hold is a whole number
/// of steps, so restart's cycles stay on the same grid.
fn scroll_wait(
    title: &str,
    width: usize,
    mode: TitleScroll,
    elapsed: Duration,
) -> Option<Duration> {
    let t = scroll_phase(title.chars().count(), width, mode, elapsed)?;
    Some(match t.checked_sub(SCROLL_DELAY) {
        None => SCROLL_DELAY - t,
        Some(d) => {
            let step = SCROLL_STEP.as_nanos();
            Duration::from_nanos(u64::try_from(step - d.as_nanos() % step).unwrap_or(0))
        }
    })
}

/// The title as it should look `elapsed` after its card was selected.
fn scroll_title(title: &str, width: usize, mode: TitleScroll, elapsed: Duration) -> String {
    let chars: Vec<char> = title.chars().collect();
    let Some(t) = scroll_phase(chars.len(), width, mode, elapsed) else {
        return truncate(title, width);
    };
    let overflow = chars.len() - width;
    let steps = |d: Duration| {
        usize::try_from(d.as_millis() / SCROLL_STEP.as_millis()).unwrap_or(usize::MAX)
    };
    match mode {
        TitleScroll::Off => truncate(title, width),
        TitleScroll::Restart => {
            let offset = t
                .checked_sub(SCROLL_DELAY)
                .map_or(0, |d| steps(d).min(overflow));
            if offset == 0 {
                truncate(title, width)
            } else {
                chars[offset..offset + width].iter().collect()
            }
        }
        TitleScroll::Wrap => match t.checked_sub(SCROLL_DELAY) {
            None => truncate(title, width),
            Some(d) => {
                let looped: Vec<char> = chars.iter().copied().chain(WRAP_GAP.chars()).collect();
                let start = steps(d) % looped.len();
                looped.iter().cycle().skip(start).take(width).collect()
            }
        },
    }
}

/// The window of column indices to show: as many as fit, always including the selected one.
fn window(app: &App, width: u16) -> (usize, usize) {
    let n = app.columns.len().max(1);
    let visible = usize::from((width / MIN_COL_WIDTH).max(1)).min(n);
    let start = if app.col < visible {
        0
    } else {
        app.col + 1 - visible
    };
    (start, visible)
}

/// Draws the board. Returns how long until the selected card's title next
/// moves, if it is scrolling, so the caller knows when to redraw.
pub fn render(app: &App, frame: &mut Frame, now: DateTime<Utc>) -> Option<Duration> {
    let area = frame.area();
    frame.render_widget(
        Block::new().style(Style::new().bg(BASE_BG).fg(TEXT_FG)),
        area,
    );
    if area.width < MIN_WIDTH || area.height < MIN_HEIGHT {
        if area.width > 0 && area.height > 0 {
            frame.render_widget(Paragraph::new("terminal too small"), area);
        }
        return None;
    }
    let [board, status, hint] = Layout::vertical([
        Constraint::Min(0),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(area);

    let (start, visible) = window(app, board.width);
    let cols = Layout::horizontal(vec![Constraint::Ratio(1, visible as u32); visible]).split(board);
    let mut wait = None;
    for (slot, rect) in cols.iter().enumerate() {
        let ci = start + slot;
        if ci < app.columns.len() {
            wait = wait.or(render_column(app, ci, *rect, frame, now));
        }
    }

    render_status(app, frame, status, start, visible, now);
    let bot = app.bot_name.as_deref().unwrap_or("review");
    frame.render_widget(
        Paragraph::new(format!(
            "hjkl/arrows move  enter open  a attach  r ready for {bot}  y copy url  R refresh  ? help  q quit"
        ))
        .style(Style::new().fg(HINT_FG)),
        hint,
    );

    match &app.mode {
        Mode::ConfirmReady(pr) => render_confirm(app, pr, frame, area),
        Mode::Help => render_help(app, frame, area),
        Mode::Pick {
            cmd,
            pr,
            choices,
            row,
        } => render_pick(app, *cmd, pr, choices, *row, frame, area),
        Mode::Normal => {}
    }
    wait
}

/// Returns how long until the selected card's title next moves, if the card
/// is in this column and its title is scrolling.
fn render_column(
    app: &App,
    ci: usize,
    rect: Rect,
    frame: &mut Frame,
    now: DateTime<Utc>,
) -> Option<Duration> {
    let cards = &app.cards[ci];
    let active = ci == app.col;
    let title = format!(
        "{} ({})",
        app.columns[ci].title(app.bot_name.as_deref()),
        cards.len()
    );
    let color = theme::column_color(app.columns[ci]);
    let header_style = if active {
        Style::new()
            .fg(INVERSE_FG)
            .bg(color)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::new().fg(color).add_modifier(Modifier::BOLD)
    };
    let [header, body] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(rect);
    frame.render_widget(
        Paragraph::new(truncate(&title, usize::from(header.width))).style(header_style),
        header,
    );

    let fit = usize::from(body.height / CARD_HEIGHT);
    if fit == 0 {
        return None;
    }
    let mut wait = None;
    let row = app.rows[ci];
    let offset = if row >= fit { row + 1 - fit } else { 0 };
    for (i, card) in cards.iter().enumerate().skip(offset).take(fit) {
        let y = body.y + CARD_HEIGHT * u16::try_from(i - offset).unwrap_or(0);
        let r = Rect {
            x: body.x,
            y,
            width: body.width,
            height: CARD_HEIGHT,
        };
        let marker = app.marker(&card.pr);
        let scroll = (active && i == row).then_some((app.title_scroll, app.scroll_elapsed));
        wait = wait.or(render_card(card, marker, scroll, r, frame, now));
    }
    wait
}

/// `scroll` is set for the selected card: its title mode and how long it has
/// been selected. Returns how long until its title next moves, if it scrolls.
fn render_card(
    card: &Card,
    marker: Option<Marker>,
    scroll: Option<(TitleScroll, Duration)>,
    r: Rect,
    frame: &mut Frame,
    now: DateTime<Utc>,
) -> Option<Duration> {
    let selected = scroll.is_some();
    let color = theme::column_color(card.class.column);
    let block = if selected {
        Block::bordered()
            .border_type(BorderType::Thick)
            .border_style(Style::new().fg(color).add_modifier(Modifier::BOLD))
            .style(Style::new().bg(SELECTED_BG))
    } else {
        Block::bordered().border_style(Style::new().fg(color))
    };
    let inner = usize::from(block.inner(r).width);

    let name = card.pr.repo.rsplit('/').next().unwrap_or(&card.pr.repo);
    let left = format!("{name} #{}", card.pr.number);
    let mut badges: Vec<Span> = Vec::new();
    match marker {
        Some(Marker::Active) => badges.push(Span::styled(
            "●",
            Style::new().fg(color).add_modifier(Modifier::BOLD),
        )),
        Some(Marker::Idle) => {
            badges.push(Span::styled("○", Style::new().fg(MUTED_FG)));
        }
        None => {}
    }
    if card.pr.is_draft {
        badges.push(Span::styled("draft", Style::new().fg(MUTED_FG)));
    }
    if card.class.open_questions > 0 {
        badges.push(Span::styled(
            format!("?{}", card.class.open_questions),
            Style::new()
                .fg(INVERSE_FG)
                .bg(QUESTION_BG)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if card.class.stale_review {
        badges.push(Span::styled("stale", Style::new().fg(STALE_FG)));
    }
    let badge_width: usize = badges
        .iter()
        .map(|b| b.content.chars().count())
        .sum::<usize>()
        + badges.len().saturating_sub(1);
    let left = truncate(&left, inner.saturating_sub(badge_width + 1).max(1));
    let pad = inner.saturating_sub(left.chars().count() + badge_width);
    let mut first = vec![
        Span::styled(left, Style::new().add_modifier(Modifier::BOLD)),
        Span::raw(" ".repeat(pad)),
    ];
    for (i, b) in badges.into_iter().enumerate() {
        if i > 0 {
            first.push(Span::raw(" "));
        }
        first.push(b);
    }

    let mut facts: Vec<String> = card.class.reasons.iter().map(ToString::to_string).collect();
    facts.push(age(card.pr.updated_at, now));
    let (mode, elapsed) = scroll.unwrap_or((TitleScroll::Off, Duration::ZERO));
    let wait = scroll_wait(&card.pr.title, inner, mode, elapsed);
    let lines = vec![
        Line::from(first),
        Line::from(scroll_title(&card.pr.title, inner, mode, elapsed)),
        Line::styled(
            truncate(&facts.join(" · "), inner),
            Style::new().fg(MUTED_FG),
        ),
    ];
    frame.render_widget(Paragraph::new(lines).block(block), r);
    wait
}

fn render_status(
    app: &App,
    frame: &mut Frame,
    rect: Rect,
    start: usize,
    visible: usize,
    now: DateTime<Utc>,
) {
    let mut parts = Vec::new();
    if app.loading {
        parts.push("refreshing…".to_string());
    }
    if let Some(t) = app.last_refresh {
        parts.push(if !app.cached {
            format!("updated {}", t.format("%H:%M:%S"))
        } else if t.date_naive() == now.with_timezone(&Local).date_naive() {
            format!("cached from {}", t.format("%H:%M"))
        } else {
            format!("cached from {}", t.format("%-d %b %H:%M"))
        });
    }
    if let Some(t) = app.paused_until {
        parts.push(format!("auto-refresh paused until {}", t.format("%H:%M")));
    }
    match app.hidden {
        0 => {}
        1 => parts.push("1 PR hidden (no access, check SSO)".into()),
        n => parts.push(format!("{n} PRs hidden (no access, check SSO)")),
    }
    if let Some(m) = &app.message {
        parts.push(m.clone());
    }
    let mut spans = Vec::new();
    for e in [&app.action_error, &app.error].into_iter().flatten() {
        spans.push(Span::styled(e.clone(), Style::new().fg(ERROR_FG)));
        spans.push(Span::raw(" · "));
    }
    if parts.is_empty() {
        spans.pop();
    }
    spans.push(Span::raw(parts.join(" · ")));

    let left_more = start;
    let right_more = app.columns.len().saturating_sub(start + visible);
    let mut more = Vec::new();
    if left_more > 0 {
        more.push(format!("‹ {left_more} more"));
    }
    if right_more > 0 {
        more.push(format!("{right_more} more ›"));
    }
    let [l, r] = Layout::horizontal([Constraint::Min(0), Constraint::Length(20)]).areas(rect);
    frame.render_widget(Paragraph::new(Line::from(spans)), l);
    frame.render_widget(Paragraph::new(more.join("  ")).right_aligned(), r);
}

fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let w = width.min(area.width);
    let h = height.min(area.height);
    Rect {
        x: area.x + (area.width - w) / 2,
        y: area.y + (area.height - h) / 2,
        width: w,
        height: h,
    }
}

fn render_confirm(app: &App, pr: &PullRequest, frame: &mut Frame, area: Rect) {
    let target = format!("{}#{}", pr.repo, pr.number);
    let text = match &app.bot_name {
        Some(bot) => format!("Mark {target} ready and request {bot}? Enter: yes, Esc: no"),
        None => format!("Mark {target} ready for review? Enter: yes, Esc: no"),
    };
    let width = u16::try_from(text.chars().count() + 4).unwrap_or(u16::MAX);
    let r = centered(area, width, 3);
    frame.render_widget(Clear, r);
    frame.render_widget(
        Paragraph::new(text).block(
            Block::bordered()
                .title(" Confirm ")
                .style(Style::new().bg(SELECTED_BG).fg(TEXT_FG)),
        ),
        r,
    );
}

fn render_help(app: &App, frame: &mut Frame, area: Rect) {
    let ready = match &app.bot_name {
        Some(bot) => format!("Mark ready and request {bot} (asks first)"),
        None => "Mark ready for review (asks first)".to_string(),
    };
    let rows = HELP
        .iter()
        .map(|(k, d)| {
            let d = if *k == "r" {
                ready.clone()
            } else {
                (*d).to_string()
            };
            ((*k).to_string(), d)
        })
        .chain(
            app.commands
                .iter()
                .map(|c| (c.key.to_string(), c.name.clone())),
        );
    let lines: Vec<Line> = rows
        .map(|(k, d)| {
            Line::from(vec![
                Span::styled(
                    format!("{k:<12}"),
                    Style::new().add_modifier(Modifier::BOLD),
                ),
                Span::raw(d),
            ])
        })
        .collect();
    let height = u16::try_from(lines.len() + 2).unwrap_or(u16::MAX);
    let width = lines.iter().map(Line::width).max().unwrap_or(0) + 2;
    let r = centered(area, u16::try_from(width).unwrap_or(u16::MAX), height);
    frame.render_widget(Clear, r);
    frame.render_widget(
        Paragraph::new(lines).block(
            Block::bordered()
                .title(" Keys ")
                .style(Style::new().bg(SELECTED_BG).fg(TEXT_FG)),
        ),
        r,
    );
}

fn render_pick(
    app: &App,
    cmd: usize,
    pr: &PullRequest,
    choices: &[ChoiceConfig],
    row: usize,
    frame: &mut Frame,
    area: Rect,
) {
    let name = app.commands.get(cmd).map_or("", |c| c.name.as_str());
    let title = format!(" {name} · {}#{} ", pr.repo, pr.number);
    let mut lines: Vec<Line> = choices
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let mark = if c.enabled { "x" } else { " " };
            let text = format!(
                "[{mark}] {:>2}  {}  {}",
                c.count,
                c.name,
                c.description.as_deref().unwrap_or("")
            );
            let mut style = Style::new();
            if !c.enabled {
                style = style.fg(HINT_FG);
            }
            if i == row {
                style = style.bg(SELECTED_BG).add_modifier(Modifier::BOLD);
            }
            Line::styled(text.trim_end().to_string(), style)
        })
        .collect();
    lines.push(Line::styled(
        "j/k move  space on/off  +/- count  enter run  esc cancel",
        Style::new().fg(HINT_FG),
    ));
    let width = lines
        .iter()
        .map(Line::width)
        .chain([title.chars().count()])
        .max()
        .unwrap_or(0)
        + 2;
    let height = u16::try_from(lines.len() + 2).unwrap_or(u16::MAX);
    let r = centered(area, u16::try_from(width).unwrap_or(u16::MAX), height);
    frame.render_widget(Clear, r);
    frame.render_widget(
        Paragraph::new(lines).block(
            Block::bordered()
                .title(title)
                .style(Style::new().bg(BASE_BG).fg(TEXT_FG)),
        ),
        r,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classify::{Column, Reason};
    use crate::list::testutil::card;
    use crate::model::testutil::cfg;
    use crate::tui::app::{App, Mode};
    use crate::tui::theme;
    use chrono::{Local, TimeDelta, TimeZone};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 10, 12, 0, 0).unwrap()
    }

    fn draw(app: &App, w: u16, h: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| {
            render(app, f, now());
        })
        .unwrap();
        let buf = t.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    fn app_with(cards: Vec<crate::list::Card>) -> App {
        let mut app = App::new(&cfg());
        app.on_loaded(
            Ok(cards),
            Local.with_ymd_and_hms(2026, 12, 10, 12, 0, 0).unwrap(),
        );
        app
    }

    fn sample() -> App {
        let a = card(1, "Alpha", Column::SelfReview, vec![Reason::Draft]);
        let mut b = card(
            6134,
            "cache purge metrics",
            Column::FixComments,
            vec![Reason::OpenThreads(2), Reason::ApprovedBy("sam".into())],
        );
        b.pr.repo = "acme/api".into();
        b.pr.updated_at = now() - TimeDelta::hours(3);
        b.class.open_questions = 1;
        app_with(vec![a, b])
    }

    #[test]
    fn shows_all_column_headers_wide() {
        let s = draw(&sample(), 140, 20);
        for t in [
            "Self-review (1)",
            "Waiting for review-bot (0)",
            "Fix comments (1)",
            "LFR (0)",
            "Ready to merge (0)",
        ] {
            assert!(s.contains(t), "{t}\n{s}");
        }
    }

    #[test]
    fn card_shows_repo_number_title_reasons_badges() {
        let s = draw(&sample(), 140, 20);
        assert!(s.contains("api #6134"), "{s}");
        assert!(!s.contains("acme/api #6134"));
        assert!(s.contains("?1"));
        assert!(s.contains("cache purge"));
        assert!(s.contains("2 threads · ✓ sam · 3h"), "{s}");
        assert!(s.contains("draft"));
    }

    const T: &str = "abcdefghij";

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    const MODES: [TitleScroll; 3] = [TitleScroll::Restart, TitleScroll::Wrap, TitleScroll::Off];

    #[test]
    fn scroll_restart_timeline() {
        let r = |n| scroll_title(T, 6, TitleScroll::Restart, ms(n));
        assert_eq!(r(0), "abcde…");
        assert_eq!(r(999), "abcde…");
        assert_eq!(r(1000), "abcde…");
        assert_eq!(r(1150), "bcdefg");
        assert_eq!(r(1600), "efghij");
        assert_eq!(r(3099), "efghij");
        assert_eq!(r(3100), "abcde…");
        assert_eq!(r(4250), "bcdefg");
    }

    #[test]
    fn scroll_wrap_timeline() {
        let w = |n| scroll_title(T, 6, TitleScroll::Wrap, ms(n));
        assert_eq!(w(999), "abcde…");
        assert_eq!(w(1000), "abcdef");
        assert_eq!(w(1150), "bcdefg");
        assert_eq!(w(2350), "j   ab");
        assert_eq!(w(2950), "abcdef");
    }

    #[test]
    fn scroll_off_and_fitting_titles_unchanged() {
        assert_eq!(scroll_title(T, 6, TitleScroll::Off, ms(5000)), "abcde…");
        for m in MODES {
            assert_eq!(scroll_title("abc", 6, m, ms(5000)), "abc");
        }
    }

    #[test]
    fn scroll_handles_multibyte() {
        assert_eq!(
            scroll_title("éàüöñçß", 4, TitleScroll::Restart, ms(1150)),
            "àüöñ"
        );
    }

    #[test]
    fn scroll_tiny_widths() {
        for m in MODES {
            for t in [0, 1000, 1150, 9999] {
                assert_eq!(scroll_title(T, 0, m, ms(t)), "");
                assert_eq!(scroll_title(T, 1, m, ms(t)).chars().count(), 1);
            }
        }
    }

    #[test]
    fn restart_wait_lands_on_each_step() {
        let w = |n| scroll_wait(T, 6, TitleScroll::Restart, ms(n));
        assert_eq!(w(0), Some(ms(1000)));
        assert_eq!(w(999), Some(ms(1)));
        assert_eq!(w(1000), Some(ms(150)));
        assert_eq!(w(1151), Some(ms(149)));
        assert_eq!(w(3099), Some(ms(1)));
        assert_eq!(w(3100), Some(ms(1000)));
        assert_eq!(w(4100), Some(ms(150)));
    }

    #[test]
    fn wrap_wait_lands_on_each_step() {
        let w = |n| scroll_wait(T, 6, TitleScroll::Wrap, ms(n));
        assert_eq!(w(999), Some(ms(1)));
        assert_eq!(w(5000), Some(ms(50)));
    }

    #[test]
    fn no_wait_when_not_scrolling() {
        assert_eq!(scroll_wait(T, 6, TitleScroll::Off, ms(1150)), None);
        for m in MODES {
            assert_eq!(scroll_wait("abc", 6, m, ms(1150)), None);
        }
    }

    const LONG_A: &str = "abcdefghijklmnopqrstuvwxyz0123456789";
    const LONG_Z: &str = "ZYXWVUTSRQPONMLKJIHGFEDCBA9876543210";

    fn two_long() -> App {
        app_with(vec![
            card(1, LONG_A, Column::SelfReview, vec![]),
            card(2, LONG_Z, Column::SelfReview, vec![]),
        ])
    }

    fn draw_animating(app: &App) -> bool {
        let mut t = Terminal::new(TestBackend::new(140, 20)).unwrap();
        let mut wait = None;
        t.draw(|f| wait = render(app, f, now())).unwrap();
        wait.is_some()
    }

    #[test]
    fn selected_card_title_scrolls_others_do_not() {
        let mut app = two_long();
        assert_eq!(app.selected().unwrap().pr.number, 1);
        app.scroll_elapsed = ms(1150);
        let s = draw(&app, 140, 20);
        assert!(s.contains("bcdefghijklmnop"), "{s}");
        assert!(!s.contains("abcdefg"), "{s}");
        let z = s.lines().find(|l| l.contains("ZYXW")).unwrap();
        assert!(z.contains('…'), "{z}");
    }

    #[test]
    fn render_reports_animating() {
        let mut app = two_long();
        assert!(draw_animating(&app));
        app.title_scroll = TitleScroll::Wrap;
        assert!(draw_animating(&app));
        app.title_scroll = TitleScroll::Off;
        assert!(!draw_animating(&app));
        let short = app_with(vec![card(1, "short", Column::SelfReview, vec![])]);
        assert!(!draw_animating(&short));
        assert!(!draw_animating(&App::new(&cfg())));
    }

    #[test]
    fn long_title_is_truncated() {
        let app = app_with(vec![card(1, &"x".repeat(200), Column::SelfReview, vec![])]);
        let s = draw(&app, 140, 20);
        assert!(s.contains('…'), "{s}");
        assert_eq!(s.lines().count(), 20);
    }

    #[test]
    fn narrow_shows_window_with_selected_column() {
        let mut app = sample();
        app.col = app.columns.iter().position(|c| *c == Column::Lfr).unwrap();
        let s = draw(&app, 50, 20);
        assert!(s.contains("LFR"), "{s}");
        assert!(!s.contains("Self-review"), "{s}");
        assert!(s.contains("more"), "{s}");
    }

    #[test]
    fn column_scrolls_to_selection() {
        let cards = (0..20)
            .map(|i| {
                let mut c = card(100 + i, "T", Column::SelfReview, vec![]);
                c.pr.updated_at = now() - TimeDelta::minutes(i as i64);
                c
            })
            .collect();
        let mut app = app_with(cards);
        app.rows[0] = 19;
        let s = draw(&app, 140, 20);
        assert!(s.contains("#119"), "{s}");
        assert!(!s.contains("#100 "), "{s}");
    }

    #[test]
    fn status_line_states() {
        let mut app = App::new(&cfg());
        assert!(draw(&app, 140, 20).contains("refreshing…"));
        app.loading = false;
        app.last_refresh = Some(Local.with_ymd_and_hms(2026, 12, 10, 9, 8, 7).unwrap());
        assert!(draw(&app, 140, 20).contains("updated 09:08:07"));
        app.message = Some("copied".into());
        assert!(draw(&app, 140, 20).contains("copied"));
        app.paused_until = Some(Local.with_ymd_and_hms(2026, 12, 10, 14, 32, 0).unwrap());
        assert!(draw(&app, 140, 20).contains("auto-refresh paused until 14:32"));
        app.error = Some("network error: down".into());
        assert!(draw(&app, 140, 20).contains("network error: down"));
    }

    #[test]
    fn error_keeps_age_and_pause_visible() {
        let mut app = sample();
        app.last_refresh = Some(Local.with_ymd_and_hms(2026, 12, 10, 9, 8, 7).unwrap());
        app.paused_until = Some(Local.with_ymd_and_hms(2026, 12, 10, 14, 32, 0).unwrap());
        app.error = Some("rate limited by GitHub".into());
        let s = draw(&app, 140, 20);
        assert!(s.contains("rate limited by GitHub"), "{s}");
        assert!(s.contains("updated 09:08:07"), "{s}");
        assert!(s.contains("auto-refresh paused until 14:32"), "{s}");
    }

    fn with_marker(state: &str) -> App {
        let mut app = sample();
        app.on_markers(crate::hooks::Markers::parse(&format!(
            "o/r\tfeat/x\t{state}\n"
        )));
        app
    }

    fn line_with<'a>(s: &'a str, needle: &str) -> &'a str {
        s.lines().find(|l| l.contains(needle)).unwrap_or("")
    }

    #[test]
    fn live_marker() {
        let app = with_marker("active");
        let s = draw(&app, 140, 20);
        assert!(line_with(&s, "r #1").contains('●'), "{s}");
        // Both cards share a screen row; only the second card's part counts.
        let second = line_with(&s, "api #6134")
            .split("api #6134")
            .nth(1)
            .unwrap();
        assert!(!second.contains('●'), "{s}");
    }

    #[test]
    fn worktree_marker() {
        let app = with_marker("idle");
        let s = draw(&app, 140, 20);
        assert!(line_with(&s, "r #1").contains('○'), "{s}");
    }

    #[test]
    fn no_marker_without_session() {
        let s = draw(&sample(), 140, 20);
        assert!(!s.contains('●') && !s.contains('○'), "{s}");
    }

    #[test]
    fn hint_lists_attach() {
        assert!(draw(&sample(), 140, 20).contains("a attach"));
    }

    #[test]
    fn help_lists_attach() {
        let mut app = sample();
        app.mode = Mode::Help;
        let s = draw(&app, 140, 30);
        assert!(s.contains("Run the attach hook"), "{s}");
    }

    #[test]
    fn key_hint_names_bot() {
        assert!(draw(&sample(), 140, 20).contains("r ready for review-bot"));
        let mut c = cfg();
        c.bot = None;
        assert!(draw(&App::new(&c), 140, 20).contains("r ready for review"));
    }

    #[test]
    fn confirm_popup() {
        let mut app = sample();
        app.on_key(crossterm::event::KeyEvent::from(
            crossterm::event::KeyCode::Char('r'),
        ));
        assert!(matches!(app.mode, Mode::ConfirmReady(_)));
        let s = draw(&app, 140, 20);
        assert!(
            s.contains("Mark o/r#1 ready and request review-bot? Enter: yes, Esc: no"),
            "{s}"
        );
    }

    #[test]
    fn status_shows_hidden_prs_and_action_errors() {
        let mut app = sample();
        app.hidden = 2;
        app.action_error = Some("GitHub API error: nope".into());
        let s = draw(&app, 140, 20);
        assert!(s.contains("GitHub API error: nope"), "{s}");
        assert!(s.contains("2 PRs hidden (no access, check SSO)"), "{s}");
        app.hidden = 1;
        assert!(draw(&app, 140, 20).contains("1 PR hidden (no access, check SSO)"));
    }

    #[test]
    fn help_popup() {
        let mut app = sample();
        app.mode = Mode::Help;
        assert!(draw(&app, 140, 30).contains("Refresh now"));
    }

    #[test]
    fn tiny_terminal_does_not_panic() {
        for (w, h) in [
            (0, 0),
            (1, 1),
            (10, 3),
            (23, 5),
            (24, 6),
            (200, 2),
            (30, 40),
        ] {
            let _ = draw(&sample(), w, h);
            let _ = draw(&App::new(&cfg()), w, h);
            let mut help = sample();
            help.mode = Mode::Help;
            let _ = draw(&help, w, h);
            let mut confirm = sample();
            confirm.mode = Mode::ConfirmReady(Box::new(crate::model::testutil::pr()));
            let _ = draw(&confirm, w, h);
        }
        assert!(draw(&sample(), 20, 5).contains("terminal too small"));
    }

    fn buffer(app: &App, w: u16, h: u16) -> ratatui::buffer::Buffer {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| {
            render(app, f, now());
        })
        .unwrap();
        t.backend().buffer().clone()
    }

    /// Position of the first cell whose symbol starts `text`.
    fn find(buf: &ratatui::buffer::Buffer, text: &str) -> (u16, u16) {
        let first = text.chars().next().unwrap().to_string();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                if buf[(x, y)].symbol() == first {
                    let rest: String = (0..text.chars().count() as u16)
                        .take_while(|i| x + i < buf.area.width)
                        .map(|i| buf[(x + i, y)].symbol().to_string())
                        .collect();
                    if rest == text {
                        return (x, y);
                    }
                }
            }
        }
        panic!("{text:?} not on screen");
    }

    #[test]
    fn paints_its_own_background() {
        let buf = buffer(&sample(), 140, 20);
        assert_eq!(buf[(139, 19)].bg, theme::BASE_BG);
        assert_eq!(buf[(70, 10)].bg, theme::BASE_BG);
    }

    #[test]
    fn headers_use_column_colours_and_invert_when_selected() {
        let app = sample();
        let buf = buffer(&app, 140, 20);
        let sel = find(&buf, "Self-review");
        assert_eq!(buf[sel].bg, theme::column_color(Column::SelfReview));
        assert_eq!(buf[sel].fg, theme::INVERSE_FG);
        let fix = find(&buf, "Fix comments");
        assert_eq!(buf[fix].fg, theme::column_color(Column::FixComments));
        assert_eq!(buf[fix].bg, theme::BASE_BG);
    }

    #[test]
    fn cards_use_column_colour_and_selection_is_not_colour_only() {
        let buf = buffer(&sample(), 140, 20);
        let (x, y) = find(&buf, "api #6134");
        let corner = (x - 1, y - 1);
        assert_eq!(buf[corner].symbol(), "┌");
        assert_eq!(buf[corner].fg, theme::column_color(Column::FixComments));
        let (sx, sy) = find(&buf, "r #1");
        assert_eq!(
            buf[(sx - 1, sy - 1)].symbol(),
            "┏",
            "selected card has a thick border"
        );
        assert_eq!(buf[(sx, sy)].bg, theme::SELECTED_BG);
    }

    #[test]
    fn reasons_line_is_visible() {
        let buf = buffer(&sample(), 140, 20);
        let pos = find(&buf, "2 threads");
        assert_eq!(buf[pos].fg, theme::MUTED_FG);
    }

    #[test]
    fn status_shows_refreshing_and_age_together() {
        let mut app = sample();
        app.loading = true;
        app.last_refresh = Some(Local.with_ymd_and_hms(2026, 12, 10, 9, 8, 7).unwrap());
        let s = draw(&app, 140, 20);
        assert!(s.contains("refreshing… · updated 09:08:07"), "{s}");
    }

    #[test]
    fn cached_board_says_so_and_gives_the_day_when_not_today() {
        let mut app = sample();
        app.on_cached(
            vec![],
            Local.with_ymd_and_hms(2026, 12, 9, 17, 30, 0).unwrap(),
        );
        let s = draw(&app, 140, 20);
        assert!(s.contains("cached from 9 Dec 17:30"), "{s}");
        let today = Local.with_ymd_and_hms(2026, 12, 10, 11, 0, 0).unwrap();
        app.on_cached(vec![], today);
        assert!(draw(&app, 140, 20).contains("cached from 11:00"));
        app.on_loaded(Ok(vec![]), today);
        assert!(draw(&app, 140, 20).contains("updated 11:00:00"));
    }

    #[test]
    fn help_names_the_bot_only_when_there_is_one() {
        let mut app = sample();
        app.mode = Mode::Help;
        assert!(draw(&app, 140, 30).contains("Mark ready and request review-bot"));
        app.bot_name = None;
        let s = draw(&app, 140, 30);
        assert!(s.contains("Mark ready for review (asks first)"), "{s}");
    }

    #[test]
    fn popups_use_theme_colours() {
        let mut app = sample();
        app.mode = Mode::Help;
        let buf = buffer(&app, 140, 30);
        let pos = find(&buf, "Refresh now");
        assert_eq!(buf[pos].bg, theme::SELECTED_BG);
        assert_eq!(buf[pos].fg, theme::TEXT_FG);
    }

    #[test]
    fn age_formats() {
        assert_eq!(age(now() - TimeDelta::seconds(30), now()), "<1m");
        assert_eq!(age(now() - TimeDelta::minutes(5), now()), "5m");
        assert_eq!(age(now() - TimeDelta::hours(3), now()), "3h");
        assert_eq!(age(now() - TimeDelta::hours(50), now()), "2d");
        assert_eq!(age(now() + TimeDelta::minutes(5), now()), "<1m");
    }

    fn with_commands(mut app: App) -> App {
        let choice = |name: &str, count, enabled| crate::config::ChoiceConfig {
            name: name.into(),
            count,
            description: Some(format!("{name} pass")),
            enabled,
        };
        app.commands = vec![crate::config::CommandConfig {
            key: 'v',
            name: "Loop".into(),
            run: "true".into(),
            choices: vec![choice("code", 2, true), choice("perf", 1, false)],
        }];
        app
    }

    #[test]
    fn picker_renders_rows() {
        let mut app = with_commands(sample());
        app.on_key(crossterm::event::KeyEvent::from(
            crossterm::event::KeyCode::Char('v'),
        ));
        assert!(matches!(app.mode, Mode::Pick { .. }));
        let s = draw(&app, 100, 20);
        assert!(s.contains("Loop · o/r#1"), "{s}");
        assert!(line_with(&s, "[x]  2  code").contains("code pass"), "{s}");
        assert!(s.contains("[ ]  1  perf"), "{s}");
        assert!(
            s.contains("j/k move  space on/off  +/- count  enter run  esc cancel"),
            "{s}"
        );
        let buf = buffer(&app, 100, 20);
        assert_eq!(buf[find(&buf, "perf")].fg, theme::HINT_FG);
        assert_ne!(buf[find(&buf, "code")].bg, buf[find(&buf, "perf")].bg);
    }

    #[test]
    fn help_lists_commands() {
        let mut app = with_commands(sample());
        app.mode = Mode::Help;
        let s = draw(&app, 140, 30);
        assert!(line_with(&s, "Loop").contains('v'), "{s}");
    }

    #[test]
    fn tiny_terminal_with_picker_does_not_panic() {
        let mut app = with_commands(sample());
        app.on_key(crossterm::event::KeyEvent::from(
            crossterm::event::KeyCode::Char('v'),
        ));
        for (w, h) in [(24, 6), (30, 8), (200, 7)] {
            let _ = draw(&app, w, h);
        }
    }
}
