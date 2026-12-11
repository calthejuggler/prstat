//! Which column a pull request belongs in, and why. Pure: no I/O.
//!
//! The first matching rule wins:
//!
//! 1. Self-review: a draft, or a bot is configured but hasn't been requested,
//!    hasn't reviewed and hasn't posted a status comment.
//! 2. Fix comments: an open thread from a human, or from the bot when it
//!    isn't busy (see rule 3); an unanswered bot question; or a human whose
//!    verdict is "changes requested" and who hasn't been re-requested. With
//!    `reviewers.author_reply_resolves`, a thread the author replied to last
//!    isn't open.
//! 3. Waiting for bot: the bot is requested, or its status comment is missing
//!    or doesn't say the review was submitted.
//! 4. Self-review: the bot's latest verdict was dismissed (say, on push), so
//!    it needs requesting again.
//! 5. Fix comments: the bot finished without approving.
//! 6. LFR: no human has approved, or some human's verdict isn't an approval.
//! 7. Ready to merge: every human with a verdict approved, and at least one did.
//!
//! "Human" means anyone but the PR author, the bot, accounts in
//! `reviewers.ignore` and GitHub App bots.

use crate::bot;
use crate::config::Config;
use crate::model::{Actor, PullRequest, Review, ReviewState, Thread};
use std::collections::BTreeMap;
use std::fmt;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub enum Column {
    SelfReview,
    WaitingForBot,
    FixComments,
    Lfr,
    ReadyToMerge,
}

impl Column {
    pub const ALL: [Column; 5] = [
        Column::SelfReview,
        Column::WaitingForBot,
        Column::FixComments,
        Column::Lfr,
        Column::ReadyToMerge,
    ];

    /// Stable machine name, used in JSON output.
    pub fn key(self) -> &'static str {
        match self {
            Column::SelfReview => "self_review",
            Column::WaitingForBot => "waiting_for_bot",
            Column::FixComments => "fix_comments",
            Column::Lfr => "lfr",
            Column::ReadyToMerge => "ready_to_merge",
        }
    }

    /// Header text; the Waiting column names the bot.
    pub fn title(self, bot_name: Option<&str>) -> String {
        match self {
            Column::SelfReview => "Self-review".into(),
            Column::WaitingForBot => format!("Waiting for {}", bot_name.unwrap_or("bot")),
            Column::FixComments => "Fix comments".into(),
            Column::Lfr => "LFR".into(),
            Column::ReadyToMerge => "Ready to merge".into(),
        }
    }
}

/// One fact explaining a card's column. Declaration order is display order.
#[derive(Debug, Clone, PartialEq)]
pub enum Reason {
    Draft,
    BotNotRequested,
    OpenThreads(usize),
    OpenQuestions(usize),
    ChangesRequestedBy(String),
    BotRequested,
    /// The bot's status headline; empty means no status comment yet.
    BotStatus(String),
    BotChangesRequested,
    BotNotApproved,
    /// The bot's latest verdict was dismissed (say, on push): re-request it.
    BotReviewDismissed,
    ApprovedBy(String),
}

fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        format!("1 {word}")
    } else {
        format!("{n} {word}s")
    }
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Reason::Draft => f.write_str("draft"),
            Reason::BotNotRequested => f.write_str("bot not requested"),
            Reason::OpenThreads(n) => f.write_str(&plural(*n, "thread")),
            Reason::OpenQuestions(n) => f.write_str(&plural(*n, "question")),
            Reason::ChangesRequestedBy(l) => write!(f, "✗ {l}"),
            Reason::BotRequested => f.write_str("requested"),
            Reason::BotStatus(h) if h.is_empty() => f.write_str("reviewing"),
            Reason::BotStatus(h) => f.write_str(h),
            Reason::BotChangesRequested => f.write_str("bot requested changes"),
            Reason::BotNotApproved => f.write_str("bot has not approved"),
            Reason::BotReviewDismissed => f.write_str("bot review dismissed"),
            Reason::ApprovedBy(l) => write!(f, "✓ {l}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Classification {
    pub column: Column,
    pub reasons: Vec<Reason>,
    pub open_questions: usize,
    /// The bot's last review covered an older head commit.
    pub stale_review: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Verdict {
    Approved,
    ChangesRequested,
}

/// Each reviewer's current verdict: their latest approve, request-changes or
/// dismissed review. A dismissed one means no verdict, as on GitHub, rather
/// than falling back to the review before it. Commented and pending reviews
/// don't change a verdict.
fn verdicts<'a>(reviews: impl Iterator<Item = &'a Review>) -> BTreeMap<String, Verdict> {
    let mut latest: BTreeMap<String, (&Review, Option<Verdict>)> = BTreeMap::new();
    for r in reviews {
        let v = match r.state {
            ReviewState::Approved => Some(Verdict::Approved),
            ReviewState::ChangesRequested => Some(Verdict::ChangesRequested),
            ReviewState::Dismissed => None,
            _ => continue,
        };
        let Some(a) = &r.author else { continue };
        let newer = latest
            .get(&a.login)
            .is_none_or(|(prev, _)| r.submitted_at >= prev.submitted_at);
        if newer {
            latest.insert(a.login.clone(), (r, v));
        }
    }
    latest
        .into_iter()
        .filter_map(|(k, (_, v))| Some((k, v?)))
        .collect()
}

/// Puts `pr` in a column, with the reasons shown on its card.
pub fn classify(pr: &PullRequest, cfg: &Config) -> Classification {
    let bot_cfg = cfg.bot.as_ref();
    let is_bot = |login: &str| bot_cfg.is_some_and(|b| b.login.eq_ignore_ascii_case(login));
    let is_human = |a: &Actor| {
        !a.login.eq_ignore_ascii_case(&pr.author)
            && !is_bot(&a.login)
            && !a.is_bot_account
            && !cfg
                .ignore_reviewers
                .iter()
                .any(|i| i.eq_ignore_ascii_case(&a.login))
    };
    let requested = |login: &str| {
        pr.requested_reviewers
            .iter()
            .any(|r| r.eq_ignore_ascii_case(login))
    };

    // Facts.
    let open_questions = bot_cfg.map_or(0, |b| bot::open_questions(pr, b));
    let status = bot_cfg.and_then(|b| bot::status(pr, b));
    let bot_requested = bot_cfg.is_some_and(|b| requested(&b.login));
    // Without a status marker there is no status comment to read, so the bot
    // counts as busy only while it is a requested reviewer.
    let has_status_marker = bot_cfg.is_some_and(|b| b.status_marker.is_some());
    let bot_busy = bot_cfg.is_some()
        && (bot_requested || (has_status_marker && status.as_ref().is_none_or(|s| !s.submitted)));
    // The bot never resolves its own threads; the author does, often only
    // after the bot's next review. While that review runs, the bot's threads
    // are waiting on the bot, not on the author.
    // With `author_reply_resolves`, the author answering a thread settles it
    // until someone replies after them.
    let author_replied = |t: &&Thread| {
        cfg.author_reply_resolves
            && t.last_author
                .as_ref()
                .is_some_and(|a| a.login.eq_ignore_ascii_case(&pr.author))
    };
    let open_threads = pr
        .threads
        .iter()
        .filter(|t| !t.is_resolved)
        .filter(|t| !author_replied(t))
        .filter(|t| {
            t.author
                .as_ref()
                .is_none_or(|a| (is_bot(&a.login) && !bot_busy) || is_human(a))
        })
        .count();
    let human = verdicts(
        pr.reviews
            .iter()
            .filter(|r| r.author.as_ref().is_some_and(is_human)),
    );
    let bot_verdict = verdicts(
        pr.reviews
            .iter()
            .filter(|r| r.author.as_ref().is_some_and(|a| is_bot(&a.login))),
    )
    .into_values()
    .next();
    let approvers: Vec<String> = human
        .iter()
        .filter(|(_, v)| **v == Verdict::Approved)
        .map(|(k, _)| k.clone())
        .collect();
    let blocking_humans: Vec<String> = human
        .iter()
        .filter(|(k, v)| **v == Verdict::ChangesRequested && !requested(k))
        .map(|(k, _)| k.clone())
        .collect();
    let human_approved = !approvers.is_empty() && human.values().all(|v| *v == Verdict::Approved);
    let bot_dismissed = pr
        .reviews
        .iter()
        .filter(|r| r.author.as_ref().is_some_and(|a| is_bot(&a.login)))
        .filter(|r| {
            matches!(
                r.state,
                ReviewState::Approved | ReviewState::ChangesRequested | ReviewState::Dismissed
            )
        })
        .max_by_key(|r| r.submitted_at)
        .is_some_and(|r| r.state == ReviewState::Dismissed);
    let bot_engaged = bot_requested
        || status.is_some()
        || pr
            .reviews
            .iter()
            .any(|r| r.author.as_ref().is_some_and(|a| is_bot(&a.login)));
    let stale_review = status
        .as_ref()
        .and_then(|s| s.head.as_deref())
        .is_some_and(|h| !pr.head_oid.starts_with(h));

    let approved_by = |with_bot: bool| {
        let mut v = Vec::new();
        if with_bot && let Some(b) = bot_cfg {
            v.push(Reason::ApprovedBy(b.name.clone()));
        }
        v.extend(approvers.iter().cloned().map(Reason::ApprovedBy));
        v
    };

    let mut reasons = Vec::new();
    let column = if pr.is_draft || (bot_cfg.is_some() && !bot_engaged) {
        // Rule 1.
        if pr.is_draft {
            reasons.push(Reason::Draft);
        }
        if bot_cfg.is_some() && !bot_engaged {
            reasons.push(Reason::BotNotRequested);
        }
        Column::SelfReview
    } else if open_threads > 0 || open_questions > 0 || !blocking_humans.is_empty() {
        // Rule 2.
        if open_threads > 0 {
            reasons.push(Reason::OpenThreads(open_threads));
        }
        if open_questions > 0 {
            reasons.push(Reason::OpenQuestions(open_questions));
        }
        reasons.extend(blocking_humans.into_iter().map(Reason::ChangesRequestedBy));
        if !bot_busy && bot_verdict == Some(Verdict::ChangesRequested) {
            reasons.push(Reason::BotChangesRequested);
        }
        reasons.extend(approved_by(false));
        Column::FixComments
    } else if bot_busy {
        // Rule 3.
        if bot_requested {
            reasons.push(Reason::BotRequested);
        }
        match &status {
            Some(s) if !s.submitted => reasons.push(Reason::BotStatus(s.headline.clone())),
            None if !bot_requested => reasons.push(Reason::BotStatus(String::new())),
            _ => {}
        }
        reasons.extend(approved_by(false));
        Column::WaitingForBot
    } else if bot_dismissed {
        // Rule 4: nothing to fix; the bot needs asking again.
        reasons.push(Reason::BotReviewDismissed);
        reasons.extend(approved_by(false));
        Column::SelfReview
    } else if bot_cfg.is_some() && bot_verdict != Some(Verdict::Approved) {
        // Rule 5.
        reasons.push(if bot_verdict == Some(Verdict::ChangesRequested) {
            Reason::BotChangesRequested
        } else {
            Reason::BotNotApproved
        });
        reasons.extend(approved_by(false));
        Column::FixComments
    } else if !human_approved {
        // Rule 6.
        reasons.extend(approved_by(true));
        Column::Lfr
    } else {
        // Rule 7.
        reasons.extend(approved_by(true));
        Column::ReadyToMerge
    };

    Classification {
        column,
        reasons,
        open_questions,
        stale_review,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::testutil::*;
    use crate::model::{Actor, ReviewState::*};

    const BOT: &str = "review-bot";
    const SUBMITTED: &str = "<!-- review-bot:review-status -->\n**Review submitted**\n\nThe automated review has been submitted.\n\nHead: `61e06b0dc672` | Updated: 2026-12-09 15:55 UTC";
    const REVIEWING: &str = "<!-- review-bot:review-status -->\n**Review in progress**";
    const Q: &str =
        "<!-- review-bot:question id=abc data=xyz -->\n\n**Question Q1 — Can it stay?**";

    fn col(p: &PullRequest) -> Column {
        classify(p, &cfg()).column
    }

    fn submitted(p: &mut PullRequest) {
        p.comments.push(comment(BOT, SUBMITTED, 1, 0));
    }

    /// Bot approved, review complete, nothing open, no humans.
    fn lfr_pr() -> PullRequest {
        let mut p = pr();
        p.reviews.push(review(BOT, Approved, 10));
        submitted(&mut p);
        p
    }

    fn no_bot() -> Config {
        let mut c = cfg();
        c.bot = None;
        c
    }

    #[test]
    fn draft() {
        let mut p = lfr_pr();
        p.is_draft = true;
        let c = classify(&p, &cfg());
        assert_eq!(c.column, Column::SelfReview);
        assert_eq!(c.reasons, vec![Reason::Draft]);
    }

    #[test]
    fn bot_never_engaged() {
        let c = classify(&pr(), &cfg());
        assert_eq!(c.column, Column::SelfReview);
        assert_eq!(c.reasons, vec![Reason::BotNotRequested]);
    }

    #[test]
    fn bot_requested_no_status() {
        let mut p = pr();
        p.requested_reviewers.push(BOT.into());
        assert_eq!(col(&p), Column::WaitingForBot);
    }

    #[test]
    fn bot_reviewing() {
        let mut p = pr();
        p.comments.push(comment(BOT, REVIEWING, 1, 0));
        p.reviews.push(review(BOT, Commented, 1));
        let c = classify(&p, &cfg());
        assert_eq!(c.column, Column::WaitingForBot);
        assert!(
            c.reasons
                .contains(&Reason::BotStatus("Review in progress".into()))
        );
    }

    #[test]
    fn real_6134() {
        let mut p = pr();
        p.reviews.push(review(BOT, Dismissed, 1));
        p.reviews.push(review(BOT, Dismissed, 2));
        p.reviews.push(review(BOT, ChangesRequested, 9));
        p.reviews.push(review("sam", ChangesRequested, 5));
        p.reviews.push(review("sam", Approved, 8));
        p.threads.push(thread(Some(BOT), false));
        p.threads.push(thread(Some("sam"), false));
        submitted(&mut p);
        let c = classify(&p, &cfg());
        assert_eq!(c.column, Column::FixComments);
        assert!(c.reasons.contains(&Reason::OpenThreads(2)));
    }

    #[test]
    fn open_question() {
        let mut p = pr();
        p.reviews.push(review(BOT, Commented, 3));
        submitted(&mut p);
        p.comments.push(comment(BOT, Q, 50, 2));
        let c = classify(&p, &cfg());
        assert_eq!(c.column, Column::FixComments);
        assert_eq!(c.open_questions, 1);
    }

    #[test]
    fn answered_question_bot_not_approved() {
        let mut p = pr();
        p.reviews.push(review(BOT, Commented, 3));
        submitted(&mut p);
        p.comments.push(comment(BOT, Q, 50, 2));
        p.comments.push(comment(
            "me",
            "Q1 (https://github.com/o/r/pull/1#issuecomment-50): no",
            51,
            4,
        ));
        let c = classify(&p, &cfg());
        assert_eq!(c.column, Column::FixComments);
        assert_eq!(c.reasons, vec![Reason::BotNotApproved]);
        assert_eq!(c.open_questions, 0);
    }

    #[test]
    fn stale_changes_requested_while_rerequested() {
        let mut p = pr();
        p.reviews.push(review(BOT, ChangesRequested, 3));
        submitted(&mut p);
        p.requested_reviewers.push(BOT.into());
        assert_eq!(col(&p), Column::WaitingForBot);
    }

    #[test]
    fn bot_changes_requested_done() {
        let mut p = pr();
        p.reviews.push(review(BOT, ChangesRequested, 3));
        submitted(&mut p);
        let c = classify(&p, &cfg());
        assert_eq!(c.column, Column::FixComments);
        assert_eq!(c.reasons, vec![Reason::BotChangesRequested]);
    }

    #[test]
    fn bot_threads_wait_while_bot_reviews() {
        // Like #6181: the fix is pushed and the bot is re-reviewing, but its
        // thread stays open until the author resolves it.
        let mut p = pr();
        p.reviews.push(review(BOT, ChangesRequested, 1));
        p.comments.push(comment(BOT, REVIEWING, 1, 0));
        p.threads.push(thread(Some(BOT), false));
        let c = classify(&p, &cfg());
        assert_eq!(c.column, Column::WaitingForBot);
        assert!(
            !c.reasons
                .iter()
                .any(|r| matches!(r, Reason::OpenThreads(_)))
        );
    }

    #[test]
    fn bot_threads_wait_while_bot_requested() {
        let mut p = pr();
        p.reviews.push(review(BOT, ChangesRequested, 1));
        submitted(&mut p);
        p.requested_reviewers.push(BOT.into());
        p.threads.push(thread(Some(BOT), false));
        assert_eq!(col(&p), Column::WaitingForBot);
    }

    #[test]
    fn human_thread_beats_waiting() {
        let mut p = pr();
        p.comments.push(comment(BOT, REVIEWING, 1, 0));
        p.threads.push(thread(Some(BOT), false));
        p.threads.push(thread(Some("sam"), false));
        let c = classify(&p, &cfg());
        assert_eq!(c.column, Column::FixComments);
        assert!(c.reasons.contains(&Reason::OpenThreads(1)));
    }

    #[test]
    fn ghost_thread_beats_waiting() {
        // A deleted account could have been anyone, so it still counts.
        let mut p = pr();
        p.comments.push(comment(BOT, REVIEWING, 1, 0));
        p.threads.push(thread(None, false));
        assert_eq!(col(&p), Column::FixComments);
    }

    #[test]
    fn comment_reviews_do_not_supersede() {
        let mut p = pr();
        p.reviews.push(review(BOT, Approved, 1));
        p.reviews.push(review(BOT, Commented, 2));
        p.reviews.push(review("sam", Approved, 3));
        p.reviews.push(review("sam", Commented, 4));
        submitted(&mut p);
        assert_eq!(col(&p), Column::ReadyToMerge);
    }

    #[test]
    fn human_changes_requested() {
        let mut p = lfr_pr();
        p.reviews.push(review("sam", ChangesRequested, 11));
        let c = classify(&p, &cfg());
        assert_eq!(c.column, Column::FixComments);
        assert!(
            c.reasons
                .contains(&Reason::ChangesRequestedBy("sam".into()))
        );
    }

    #[test]
    fn dismissed_approval_leaves_no_verdict() {
        // ana asked for changes, approved, then the approval was dismissed:
        // GitHub shows ana as having no verdict, not as blocking.
        let mut p = lfr_pr();
        p.reviews.push(review("ana", ChangesRequested, 11));
        p.reviews.push(review("ana", Dismissed, 12));
        let c = classify(&p, &cfg());
        assert_eq!(c.column, Column::Lfr);
        assert!(
            c.reasons
                .iter()
                .all(|r| !matches!(r, Reason::ChangesRequestedBy(_)))
        );
    }

    #[test]
    fn dismissed_bot_review_means_re_request_the_bot() {
        // Approvals dismissed on push: nothing to fix, the next step is r.
        let mut p = pr();
        p.reviews.push(review(BOT, Approved, 10));
        p.reviews.push(review(BOT, Dismissed, 11));
        submitted(&mut p);
        let c = classify(&p, &cfg());
        assert_eq!(c.column, Column::SelfReview);
        assert_eq!(c.reasons, vec![Reason::BotReviewDismissed]);
        assert_eq!(
            Reason::BotReviewDismissed.to_string(),
            "bot review dismissed"
        );
    }

    #[test]
    fn dismissed_bot_review_with_open_threads_is_still_fix_comments() {
        let mut p = pr();
        p.reviews.push(review(BOT, Dismissed, 11));
        p.threads.push(thread(Some(BOT), false));
        submitted(&mut p);
        assert_eq!(col(&p), Column::FixComments);
    }

    #[test]
    fn re_requested_bot_after_dismissal_is_waiting() {
        let mut p = pr();
        p.reviews.push(review(BOT, Dismissed, 11));
        p.requested_reviewers.push(BOT.into());
        submitted(&mut p);
        assert_eq!(col(&p), Column::WaitingForBot);
    }

    #[test]
    fn human_rerequested() {
        let mut p = lfr_pr();
        p.reviews.push(review("sam", ChangesRequested, 11));
        p.requested_reviewers.push("sam".into());
        assert_eq!(col(&p), Column::Lfr);
    }

    #[test]
    fn lfr() {
        let c = classify(&lfr_pr(), &cfg());
        assert_eq!(c.column, Column::Lfr);
        assert_eq!(c.reasons, vec![Reason::ApprovedBy("review-bot".into())]);
    }

    #[test]
    fn ready_to_merge_lists_approvers() {
        let mut p = lfr_pr();
        p.reviews.push(review("sam", Approved, 11));
        let c = classify(&p, &cfg());
        assert_eq!(c.column, Column::ReadyToMerge);
        assert_eq!(
            c.reasons,
            vec![
                Reason::ApprovedBy("review-bot".into()),
                Reason::ApprovedBy("sam".into())
            ]
        );
    }

    #[test]
    fn ignored_bot_thread() {
        let mut p = lfr_pr();
        p.threads.push(thread(Some("coderabbitai"), false));
        p.threads.push(crate::model::Thread {
            is_resolved: false,
            author: Some(Actor {
                login: "some-app".into(),
                is_bot_account: true,
            }),
            last_author: None,
        });
        assert_eq!(col(&p), Column::Lfr);
    }

    fn replied(first: &str, last: &str) -> crate::model::Thread {
        let mut t = thread(Some(first), false);
        t.last_author = Some(Actor {
            login: last.into(),
            is_bot_account: false,
        });
        t
    }

    fn replies_resolve() -> Config {
        let mut c = cfg();
        c.author_reply_resolves = true;
        c
    }

    #[test]
    fn author_reply_resolves_thread_when_enabled() {
        let mut p = lfr_pr();
        p.threads.push(replied("sam", &p.author.to_uppercase()));
        assert_eq!(classify(&p, &replies_resolve()).column, Column::Lfr);
    }

    #[test]
    fn author_reply_leaves_thread_open_when_disabled() {
        let mut p = lfr_pr();
        p.threads.push(replied("sam", &p.author.clone()));
        assert_eq!(col(&p), Column::FixComments);
    }

    #[test]
    fn a_later_reply_from_someone_else_reopens_the_thread() {
        let mut p = lfr_pr();
        p.threads.push(replied("sam", "sam"));
        let c = classify(&p, &replies_resolve());
        assert_eq!(c.column, Column::FixComments);
        assert!(c.reasons.contains(&Reason::OpenThreads(1)));
    }

    #[test]
    fn ignored_reviewer_approval_does_not_count() {
        let mut p = lfr_pr();
        p.reviews.push(review("CodeRabbitAI", Approved, 11));
        assert_eq!(col(&p), Column::Lfr);
    }

    #[test]
    fn ghost_thread_counts() {
        let mut p = lfr_pr();
        p.threads.push(thread(None, false));
        assert_eq!(col(&p), Column::FixComments);
    }

    #[test]
    fn resolved_threads_do_not_count() {
        let mut p = lfr_pr();
        p.threads.push(thread(Some("sam"), true));
        assert_eq!(col(&p), Column::Lfr);
    }

    #[test]
    fn own_review_ignored() {
        let mut p = lfr_pr();
        p.reviews.push(review("me", Approved, 11));
        assert_eq!(col(&p), Column::Lfr);
    }

    #[test]
    fn one_approves_one_blocks() {
        let mut p = lfr_pr();
        p.reviews.push(review("sam", Approved, 11));
        p.reviews.push(review("ana", ChangesRequested, 12));
        p.requested_reviewers.push("ana".into());
        assert_eq!(col(&p), Column::Lfr);
    }

    #[test]
    fn stale_badge() {
        let mut p = lfr_pr();
        p.head_oid = "ffffffffffffffffffffffffffffffffffffffff".into();
        let c = classify(&p, &cfg());
        assert!(c.stale_review);
        assert_eq!(c.column, Column::Lfr);
        assert!(!classify(&lfr_pr(), &cfg()).stale_review);
    }

    fn login_only_bot() -> Config {
        let mut c = cfg();
        let b = c.bot.as_mut().unwrap();
        b.status_marker = None;
        b.status_submitted = None;
        b.question_marker = None;
        c
    }

    #[test]
    fn bot_without_status_marker_reaches_lfr_after_approval() {
        let mut p = pr();
        p.reviews.push(review(BOT, Approved, 1));
        assert_eq!(classify(&p, &login_only_bot()).column, Column::Lfr);
    }

    #[test]
    fn bot_without_status_marker_waits_only_while_requested() {
        let mut p = pr();
        p.requested_reviewers.push(BOT.into());
        assert_eq!(
            classify(&p, &login_only_bot()).column,
            Column::WaitingForBot
        );
        let mut p = pr();
        p.reviews.push(review(BOT, ChangesRequested, 1));
        assert_eq!(classify(&p, &login_only_bot()).column, Column::FixComments);
    }

    #[test]
    fn no_bot_draft() {
        let mut p = pr();
        p.is_draft = true;
        assert_eq!(classify(&p, &no_bot()).column, Column::SelfReview);
    }

    #[test]
    fn no_bot_lfr() {
        assert_eq!(classify(&pr(), &no_bot()).column, Column::Lfr);
    }

    #[test]
    fn no_bot_ready() {
        let mut p = pr();
        p.reviews.push(review("sam", Approved, 1));
        assert_eq!(classify(&p, &no_bot()).column, Column::ReadyToMerge);
    }

    #[test]
    fn no_bot_fix() {
        let mut p = pr();
        p.threads.push(thread(Some("sam"), false));
        assert_eq!(classify(&p, &no_bot()).column, Column::FixComments);
    }

    #[test]
    fn column_titles() {
        assert_eq!(
            Column::WaitingForBot.title(Some("review-bot")),
            "Waiting for review-bot"
        );
        assert_eq!(Column::WaitingForBot.title(None), "Waiting for bot");
        assert_eq!(Column::Lfr.title(None), "LFR");
        assert_eq!(Column::Lfr.key(), "lfr");
        assert_eq!(Column::ALL.len(), 5);
    }

    #[test]
    fn reason_display() {
        assert_eq!(Reason::OpenThreads(1).to_string(), "1 thread");
        assert_eq!(Reason::OpenThreads(2).to_string(), "2 threads");
        assert_eq!(Reason::OpenQuestions(1).to_string(), "1 question");
        assert_eq!(Reason::ApprovedBy("sam".into()).to_string(), "✓ sam");
        assert_eq!(
            Reason::ChangesRequestedBy("ana".into()).to_string(),
            "✗ ana"
        );
        assert_eq!(Reason::BotStatus(String::new()).to_string(), "reviewing");
    }
}
