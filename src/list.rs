//! Classified cards, and the plain-text and JSON output of `prstat list`.

use crate::classify::{Classification, Column, classify};
use crate::config::Config;
use crate::model::PullRequest;
use serde_json::json;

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
                c.pr.title,
                reason_strings(c).join(", ")
            ));
        }
        blocks.push(block);
    }
    blocks.join("\n\n") + "\n"
}

pub fn render_json(cards: &[Card]) -> String {
    let rows: Vec<_> = Column::ALL
        .into_iter()
        .flat_map(|col| in_column(cards, col))
        .map(|c| {
            json!({
                "repo": c.pr.repo,
                "number": c.pr.number,
                "title": c.pr.title,
                "url": c.pr.url,
                "column": c.class.column.key(),
                "reasons": reason_strings(c),
                "open_questions": c.class.open_questions,
                "stale_review": c.class.stale_review,
            })
        })
        .collect();
    serde_json::to_string_pretty(&rows).expect("JSON values always serialize")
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
