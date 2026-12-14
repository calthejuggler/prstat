//! Plain data for one fetched pull request. No behaviour lives here.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Who wrote something. `is_bot_account` is GitHub's own notion (GraphQL
/// `__typename == "Bot"`), separate from the configured bot reviewer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Actor {
    pub login: String,
    pub is_bot_account: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReviewState {
    Approved,
    ChangesRequested,
    Commented,
    Dismissed,
    Pending,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Review {
    pub author: Option<Actor>,
    pub state: ReviewState,
    pub submitted_at: Option<DateTime<Utc>>,
}

/// A review thread. `author` is the author of its first comment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Thread {
    pub is_resolved: bool,
    pub author: Option<Actor>,
    /// The author of its latest comment. Only fetched with
    /// `reviewers.author_reply_resolves`; `None` otherwise.
    #[serde(default)]
    pub last_author: Option<Actor>,
}

/// A top-level PR conversation comment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Comment {
    pub author: Option<Actor>,
    pub body: String,
    pub url: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PullRequest {
    /// GraphQL node id.
    pub id: String,
    /// `owner/name`.
    pub repo: String,
    pub number: u64,
    pub title: String,
    pub url: String,
    /// Author login.
    pub author: String,
    pub is_draft: bool,
    /// Full head commit sha.
    pub head_oid: String,
    /// Head branch name, e.g. `feat/x`.
    pub head_ref: String,
    /// Opened from another repository (a fork).
    pub is_cross_repository: bool,
    pub updated_at: DateTime<Utc>,
    /// Requested user and bot logins. Team requests are omitted.
    pub requested_reviewers: Vec<String>,
    pub reviews: Vec<Review>,
    pub threads: Vec<Thread>,
    pub comments: Vec<Comment>,
}

#[cfg(test)]
pub mod testutil {
    use super::*;
    use chrono::TimeZone;

    pub fn at(minute: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 1, 0, minute, 0).unwrap()
    }

    pub fn actor(login: &str) -> Actor {
        Actor {
            login: login.into(),
            is_bot_account: false,
        }
    }

    pub fn pr() -> PullRequest {
        PullRequest {
            id: "PR_1".into(),
            repo: "o/r".into(),
            number: 1,
            title: "A change".into(),
            url: "https://github.com/o/r/pull/1".into(),
            author: "me".into(),
            is_draft: false,
            head_oid: "61e06b0dc672aaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
            head_ref: "feat/x".into(),
            is_cross_repository: false,
            updated_at: at(0),
            requested_reviewers: vec![],
            reviews: vec![],
            threads: vec![],
            comments: vec![],
        }
    }

    pub fn comment(login: &str, body: &str, id: u64, minute: u32) -> Comment {
        Comment {
            author: Some(actor(login)),
            body: body.into(),
            url: format!("https://github.com/o/r/pull/1#issuecomment-{id}"),
            created_at: at(minute),
        }
    }

    pub fn bot() -> crate::config::BotConfig {
        crate::config::BotConfig {
            login: "review-bot".into(),
            name: "review-bot".into(),
            status_marker: Some("<!-- review-bot:review-status -->".into()),
            status_submitted: Some("Review submitted".into()),
            question_marker: Some("<!-- review-bot:question".into()),
        }
    }

    pub fn review(login: &str, state: ReviewState, minute: u32) -> Review {
        Review {
            author: Some(actor(login)),
            state,
            submitted_at: Some(at(minute)),
        }
    }

    pub fn thread(login: Option<&str>, resolved: bool) -> Thread {
        Thread {
            is_resolved: resolved,
            author: login.map(actor),
            last_author: None,
        }
    }

    pub fn cfg() -> crate::config::Config {
        crate::config::Config {
            repos: vec![crate::config::RepoSpec::Repo {
                owner: "o".into(),
                name: "r".into(),
            }],
            refresh_seconds: 60,
            api_url: crate::config::DEFAULT_API_URL.into(),
            bot: Some(bot()),
            ignore_reviewers: vec!["coderabbitai".into()],
            author_reply_resolves: false,
            local: crate::config::LocalConfig::default(),
            hooks: crate::config::HooksConfig::default(),
            commands: Vec::new(),
            title_scroll: crate::config::TitleScroll::default(),
            token: None,
            warnings: Vec::new(),
        }
    }
}
