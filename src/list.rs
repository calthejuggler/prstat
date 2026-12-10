//! Classified cards, and the plain-text and JSON output of `prstat list`.

use crate::classify::{Classification, Column, classify};
use crate::config::Config;
use crate::model::PullRequest;
use serde::Serialize;

/// A pull request together with its column and reasons.
#[derive(Debug, Clone, PartialEq)]
pub struct Card {
    pub pr: PullRequest,
    pub class: Classification,
}

/// Classifies every PR, newest update first.
pub fn cards(prs: Vec<PullRequest>, cfg: &Config) -> Vec<Card> {
    let mut out: Vec<Card> = prs
        .into_iter()
        .map(|pr| Card {
            class: classify(&pr, cfg),
            pr,
        })
        .collect();
    out.sort_by_key(|c| std::cmp::Reverse(c.pr.updated_at));
    out
}

/// The columns shown for this config: Waiting is hidden without a bot.
pub fn visible_columns(cfg: &Config) -> Vec<Column> {
    Column::ALL
        .into_iter()
        .filter(|c| cfg.bot.is_some() || *c != Column::WaitingForBot)
        .collect()
}

fn in_column(cards: &[Card], col: Column) -> impl Iterator<Item = &Card> {
    cards.iter().filter(move |c| c.class.column == col)
}

/// Reason strings for a card, with "stale review" last when it applies.
pub fn reason_strings(card: &Card) -> Vec<String> {
    let mut r: Vec<String> = card.class.reasons.iter().map(ToString::to_string).collect();
    if card.class.stale_review {
        r.push("stale review".into());
    }
    r
}

/// Drops characters a terminal would act on rather than print: control
/// characters (escape sequences start with one) and bidi overrides, which can
/// make text read differently from what it is. Titles and comment text are
/// written by other people, so they pass through this before reaching stdout.
fn printable(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control() && !matches!(c, '\u{200e}' | '\u{200f}' | '\u{061c}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .collect()
}

/// Plain-text board for `prstat list`: one block per column.
pub fn render_text(cards: &[Card], cfg: &Config) -> String {
    let bot_name = cfg.bot.as_ref().map(|b| b.name.as_str());
    let mut blocks = Vec::new();
    for col in visible_columns(cfg) {
        let items: Vec<&Card> = in_column(cards, col).collect();
        let mut block = format!("{} ({})", col.title(bot_name), items.len());
        for c in items {
            let q = match c.class.open_questions {
                0 => String::new(),
                n => format!(" ?{n}"),
            };
            block.push_str(&format!(
                "\n  {}#{}{q}  {}  [{}]",
                c.pr.repo,
                c.pr.number,
                printable(&c.pr.title),
                printable(&reason_strings(c).join(", "))
            ));
        }
        blocks.push(block);
    }
    blocks.join("\n\n") + "\n"
}

/// One row of `prstat list --json`.
#[derive(Serialize)]
struct JsonRow<'a> {
    repo: &'a str,
    number: u64,
    title: String,
    url: &'a str,
    column: &'static str,
    reasons: Vec<String>,
    open_questions: usize,
    stale_review: bool,
}

/// JSON array of every card, with the same characters stripped from text as
/// [`render_text`] (serde_json only escapes C0 controls), in column order and newest first within a column.
pub fn render_json(cards: &[Card]) -> String {
    let rows: Vec<JsonRow> = Column::ALL
        .into_iter()
        .flat_map(|col| in_column(cards, col))
        .map(|c| JsonRow {
            repo: &c.pr.repo,
            number: c.pr.number,
            title: printable(&c.pr.title),
            url: &c.pr.url,
            column: c.class.column.key(),
            reasons: reason_strings(c).iter().map(|r| printable(r)).collect(),
            open_questions: c.class.open_questions,
            stale_review: c.class.stale_review,
        })
        .collect();
    serde_json::to_string_pretty(&rows).expect("rows always serialize")
}

#[cfg(test)]
pub mod testutil {
    use super::Card;
    use crate::classify::{Classification, Column, Reason};
    use crate::model::testutil::{at, pr};

    /// A card in `column` with the given reasons, numbered and titled.
    pub fn card(number: u64, title: &str, column: Column, reasons: Vec<Reason>) -> Card {
        let mut p = pr();
        p.number = number;
        p.title = title.into();
        p.url = format!("https://github.com/o/r/pull/{number}");
        p.updated_at = at(number as u32 % 60);
        Card {
            pr: p,
            class: Classification {
                column,
                reasons,
                open_questions: 0,
                stale_review: false,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testutil::card;
    use super::*;
    use crate::classify::{Column, Reason};
    use crate::model::testutil::{at, cfg, pr};

    fn sample() -> Vec<Card> {
        let a = card(1, "Alpha", Column::SelfReview, vec![Reason::Draft]);
        let mut b = card(
            2,
            "Beta",
            Column::FixComments,
            vec![Reason::OpenThreads(2), Reason::OpenQuestions(1)],
        );
        b.class.open_questions = 1;
        vec![a, b]
    }

    #[test]
    fn json_strips_controls_serde_leaves_raw() {
        // serde_json escapes C0 controls but writes C1 controls, DEL and
        // bidi overrides as-is, and terminals act on some of them.
        let mut c = card(1, "x", Column::Lfr, vec![]);
        c.pr.title = "a\u{9b}2J\u{7f}\u{202e}b".into();
        let out = render_json(&[c]);
        assert!(out.contains("\"title\": \"a2Jb\""), "{out}");
    }

    #[test]
    fn text_strips_terminal_controls_from_titles() {
        let mut c = card(1, "x", Column::Lfr, vec![]);
        c.pr.title = "evil\x1b]52;c;aGk=\x07 \u{202e}title\r".into();
        let out = render_text(&[c], &cfg());
        assert!(out.contains("evil]52;c;aGk= title"), "{out:?}");
        assert!(!out.contains(['\x1b', '\x07', '\u{202e}', '\r']));
    }

    #[test]
    fn text_groups_by_column() {
        let out = render_text(&sample(), &cfg());
        assert!(
            out.contains("Self-review (1)\n  o/r#1  Alpha  [draft]"),
            "{out}"
        );
        assert!(out.contains("Waiting for review-bot (0)"));
        assert!(
            out.contains("Fix comments (1)\n  o/r#2 ?1  Beta  [2 threads, 1 question]"),
            "{out}"
        );
        assert!(out.contains("Ready to merge (0)"));
        assert!(out.find("Self-review").unwrap() < out.find("Fix comments").unwrap());
    }

    #[test]
    fn text_marks_stale_review() {
        let mut c = card(
            3,
            "Gamma",
            Column::Lfr,
            vec![Reason::ApprovedBy("review-bot".into())],
        );
        c.class.stale_review = true;
        let out = render_text(&[c], &cfg());
        assert!(
            out.contains("  o/r#3  Gamma  [✓ review-bot, stale review]"),
            "{out}"
        );
    }

    #[test]
    fn text_hides_waiting_without_bot() {
        let mut c = cfg();
        c.bot = None;
        assert!(!render_text(&sample(), &c).contains("Waiting"));
    }

    #[test]
    fn json_shape() {
        let cs = sample();
        let v: serde_json::Value = serde_json::from_str(&render_json(&cs)).unwrap();
        assert_eq!(v[0]["repo"], "o/r");
        assert_eq!(v[0]["number"], 1);
        assert_eq!(v[0]["column"], "self_review");
        assert_eq!(v[0]["stale_review"], false);
        assert_eq!(v[1]["open_questions"], 1);
        assert_eq!(v[1]["reasons"][0], "2 threads");
        assert_eq!(v[1]["url"], cs[1].pr.url);
        assert_eq!(v[1]["title"], "Beta");
    }

    #[test]
    fn json_follows_column_order() {
        let cs = vec![
            card(1, "Late", Column::ReadyToMerge, vec![]),
            card(2, "Early", Column::SelfReview, vec![]),
        ];
        let v: serde_json::Value = serde_json::from_str(&render_json(&cs)).unwrap();
        assert_eq!(v[0]["title"], "Early");
    }

    #[test]
    fn cards_classifies_and_sorts_newest_first() {
        let mut a = pr();
        a.number = 1;
        a.updated_at = at(1);
        let mut b = pr();
        b.number = 9;
        b.updated_at = at(9);
        let cs = cards(vec![a, b], &cfg());
        assert_eq!(
            cs.iter().map(|c| c.pr.number).collect::<Vec<_>>(),
            vec![9, 1]
        );
        assert_eq!(cs[0].class.column, Column::SelfReview);
    }

    #[test]
    fn empty_is_valid() {
        assert_eq!(render_json(&[]).trim(), "[]");
        assert!(render_text(&[], &cfg()).contains("LFR (0)"));
    }
}
