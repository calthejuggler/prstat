//! Reading the bot reviewer's status comment and its question comments.

use crate::config::BotConfig;
use crate::model::{Comment, PullRequest};

/// The bot's status comment, as the board needs it.
#[derive(Debug, Clone, PartialEq)]
pub struct BotStatus {
    /// First bold span after the marker, else the first non-empty line, else "".
    pub headline: String,
    /// Whether the headline says the review is complete.
    pub submitted: bool,
    /// The short head sha the review covered, from "Head: `<sha>`".
    pub head: Option<String>,
}

fn by(c: &Comment, login: &str) -> bool {
    c.author
        .as_ref()
        .is_some_and(|a| a.login.eq_ignore_ascii_case(login))
}

/// The newest status comment by the bot, if the bot has a status marker configured.
pub fn status(pr: &PullRequest, bot: &BotConfig) -> Option<BotStatus> {
    let marker = bot.status_marker.as_deref()?;
    let c = pr
        .comments
        .iter()
        .filter(|c| by(c, &bot.login) && c.body.contains(marker))
        .max_by_key(|c| c.created_at)?;
    let after = &c.body[c.body.find(marker)? + marker.len()..];
    let headline = bold_span(after)
        .or_else(|| after.lines().map(str::trim).find(|l| !l.is_empty()))
        .unwrap_or("")
        .to_string();
    let submitted = bot
        .status_submitted
        .as_deref()
        .is_some_and(|s| headline.to_lowercase().contains(&s.to_lowercase()));
    Some(BotStatus {
        submitted,
        head: head_sha(after),
        headline,
    })
}

fn bold_span(s: &str) -> Option<&str> {
    let start = s.find("**")? + 2;
    let len = s[start..].find("**")?;
    Some(s[start..start + len].trim())
}

fn head_sha(s: &str) -> Option<String> {
    let rest = &s[s.find("Head:")? + "Head:".len()..];
    let start = rest.find('`')? + 1;
    let len = rest[start..].find('`')?;
    Some(rest[start..start + len].to_string())
}

/// Bot questions with no later reply from the PR author that links to them.
pub fn open_questions(pr: &PullRequest, bot: &BotConfig) -> usize {
    let Some(marker) = bot.question_marker.as_deref() else {
        return 0;
    };
    pr.comments
        .iter()
        .filter(|q| by(q, &bot.login) && q.body.contains(marker))
        .filter(|q| {
            let Some((_, fragment)) = q.url.split_once('#') else {
                return true;
            };
            !pr.comments.iter().any(|r| {
                r.created_at > q.created_at && by(r, &pr.author) && links_to(&r.body, fragment)
            })
        })
        .count()
}

/// Whether `body` contains `fragment` not followed by another digit, so
/// `issuecomment-739` does not match `issuecomment-7391`.
fn links_to(body: &str, fragment: &str) -> bool {
    body.match_indices(fragment)
        .any(|(i, m)| !body[i + m.len()..].starts_with(|c: char| c.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::testutil::{bot, comment, pr};

    const STATUS: &str = "<!-- review-bot:review-status -->\n**Review submitted**\n\nThe automated review has been submitted.\n\nHead: `61e06b0dc672` | Updated: 2026-12-09 15:55 UTC";
    const Q: &str =
        "<!-- review-bot:question id=abc data=xyz -->\n\n**Question Q1 — Can it stay?**";
    const BOT: &str = "review-bot";

    #[test]
    fn parses_submitted_status() {
        let mut p = pr();
        p.comments.push(comment(BOT, STATUS, 1, 0));
        let s = status(&p, &bot()).unwrap();
        assert_eq!(s.headline, "Review submitted");
        assert!(s.submitted);
        assert_eq!(s.head.as_deref(), Some("61e06b0dc672"));
    }

    #[test]
    fn other_headline_is_not_submitted() {
        let mut p = pr();
        p.comments.push(comment(
            BOT,
            "<!-- review-bot:review-status -->\n**Review in progress**",
            1,
            0,
        ));
        let s = status(&p, &bot()).unwrap();
        assert_eq!(s.headline, "Review in progress");
        assert!(!s.submitted);
        assert_eq!(s.head, None);
    }

    #[test]
    fn submitted_match_is_case_insensitive() {
        let mut p = pr();
        p.comments.push(comment(
            BOT,
            "<!-- review-bot:review-status -->\n**REVIEW SUBMITTED**",
            1,
            0,
        ));
        assert!(status(&p, &bot()).unwrap().submitted);
    }

    #[test]
    fn status_without_bold_headline() {
        let mut p = pr();
        p.comments.push(comment(
            BOT,
            "<!-- review-bot:review-status -->\n\nQueued\n",
            1,
            0,
        ));
        assert_eq!(status(&p, &bot()).unwrap().headline, "Queued");
        let mut p = pr();
        p.comments
            .push(comment(BOT, "<!-- review-bot:review-status -->", 1, 0));
        assert_eq!(status(&p, &bot()).unwrap().headline, "");
    }

    #[test]
    fn newest_status_comment_wins() {
        let mut p = pr();
        p.comments.push(comment(BOT, STATUS, 1, 0));
        p.comments.push(comment(
            BOT,
            "<!-- review-bot:review-status -->\n**Review in progress**",
            2,
            9,
        ));
        assert_eq!(status(&p, &bot()).unwrap().headline, "Review in progress");
    }

    #[test]
    fn status_ignores_other_authors_and_missing_marker() {
        let mut p = pr();
        p.comments.push(comment("someone", STATUS, 1, 0));
        assert!(status(&p, &bot()).is_none());
        let mut b = bot();
        b.status_marker = None;
        let mut p = pr();
        p.comments.push(comment(BOT, STATUS, 1, 0));
        assert!(status(&p, &b).is_none());
    }

    #[test]
    fn unanswered_question_is_open() {
        let mut p = pr();
        p.comments.push(comment(BOT, Q, 7397113588, 0));
        assert_eq!(open_questions(&p, &bot()), 1);
    }

    #[test]
    fn author_reply_linking_to_question_answers_it() {
        let mut p = pr();
        p.comments.push(comment(BOT, Q, 7397113588, 0));
        p.comments.push(comment(
            "me",
            "Q1 (https://github.com/o/r/pull/1#issuecomment-7397113588): only manual.",
            9,
            5,
        ));
        assert_eq!(open_questions(&p, &bot()), 0);
    }

    #[test]
    fn reply_must_be_later_by_author_and_exact_id() {
        let mut p = pr();
        p.comments.push(comment(BOT, Q, 739, 10));
        p.comments
            .push(comment("me", "see #issuecomment-739", 1, 5));
        p.comments
            .push(comment("other", "see #issuecomment-739", 2, 20));
        p.comments
            .push(comment("me", "see #issuecomment-7391", 3, 30));
        assert_eq!(open_questions(&p, &bot()), 1);
    }

    #[test]
    fn two_questions_one_answered() {
        let mut p = pr();
        p.comments.push(comment(BOT, Q, 10, 0));
        p.comments.push(comment(BOT, Q, 20, 1));
        p.comments.push(comment(
            "me",
            "re https://github.com/o/r/pull/1#issuecomment-20 yes",
            30,
            2,
        ));
        assert_eq!(open_questions(&p, &bot()), 1);
    }

    #[test]
    fn no_question_marker_means_no_questions() {
        let mut b = bot();
        b.question_marker = None;
        let mut p = pr();
        p.comments.push(comment(BOT, Q, 10, 0));
        assert_eq!(open_questions(&p, &b), 0);
    }
}
