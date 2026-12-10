//! Changing a pull request: making it ready for the bot reviewer.

use crate::github::{GithubError, Graphql};
use crate::model::PullRequest;
use serde_json::{Value, json};

const MARK_READY: &str = "mutation($id:ID!){x:markPullRequestReadyForReview(input:{pullRequestId:$id}){clientMutationId}}";
const USER_ID: &str = "query($login:String!){user(login:$login){id}}";
const REQUEST: &str = "mutation($id:ID!,$users:[ID!]!){x:requestReviews(input:{pullRequestId:$id,userIds:$users,union:true}){clientMutationId}}";

/// What [`make_ready`] changed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Done {
    pub marked_ready: bool,
    pub requested: bool,
}

/// Marks `pr` ready for review if it is a draft, then requests `bot_login`
/// as a reviewer. Stops at the first error, which can come after the PR was
/// marked ready.
pub fn make_ready(
    api: &dyn Graphql,
    pr: &PullRequest,
    bot_login: Option<&str>,
) -> Result<Done, GithubError> {
    let mut done = Done::default();
    if pr.is_draft {
        api.graphql(MARK_READY, json!({ "id": pr.id }))?;
        done.marked_ready = true;
    }
    let Some(login) = bot_login else {
        return Ok(done);
    };
    // Requested even if `pr` says it already is: `pr` can be minutes old,
    // and asking again with union:true changes nothing if it still is.
    let data = api.graphql(USER_ID, json!({ "login": login }))?;
    let Some(user_id) = data["user"]["id"].as_str().map(str::to_string) else {
        return Err(GithubError::Api(format!("unknown user: {login}")));
    };
    api.graphql(
        REQUEST,
        json!({ "id": pr.id, "users": [Value::String(user_id)] }),
    )?;
    done.requested = true;
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::testutil::FakeApi;
    use crate::model::testutil::pr;
    use serde_json::json;

    const BOT: &str = "review-bot";
    const EMPTY: &str = r#"{"x":{"clientMutationId":null}}"#;
    const USER: &str = r#"{"user":{"id":"U_bot"}}"#;

    fn draft() -> PullRequest {
        let mut p = pr();
        p.is_draft = true;
        p
    }

    #[test]
    fn draft_with_bot_marks_ready_then_requests() {
        let api = FakeApi::ok(&[EMPTY, USER, EMPTY]);
        let done = make_ready(&api, &draft(), Some(BOT)).unwrap();
        assert_eq!(
            done,
            Done {
                marked_ready: true,
                requested: true
            }
        );
        assert_eq!(api.call_count(), 3);
        assert!(api.call(0).0.contains("markPullRequestReadyForReview"));
        assert_eq!(api.call(0).1, json!({"id": "PR_1"}));
        assert!(api.call(1).0.contains("user(login:$login)"));
        assert_eq!(api.call(1).1, json!({"login": BOT}));
        assert!(api.call(2).0.contains("requestReviews"));
        assert!(api.call(2).0.contains("union:true"));
        assert_eq!(api.call(2).1, json!({"id": "PR_1", "users": ["U_bot"]}));
    }

    #[test]
    fn non_draft_skips_mark_ready() {
        let api = FakeApi::ok(&[USER, EMPTY]);
        make_ready(&api, &pr(), Some(BOT)).unwrap();
        assert_eq!(api.call_count(), 2);
        assert!(api.call(1).0.contains("requestReviews"));
    }

    #[test]
    fn already_requested_bot_is_requested_again() {
        // The card can be minutes old: the bot may have finished and dropped
        // off since. requestReviews with union:true is harmless to repeat.
        let mut p = draft();
        p.requested_reviewers.push(BOT.into());
        let api = FakeApi::ok(&[EMPTY, USER, EMPTY]);
        let done = make_ready(&api, &p, Some(BOT)).unwrap();
        assert_eq!(
            done,
            Done {
                marked_ready: true,
                requested: true
            }
        );
        assert_eq!(api.call_count(), 3);
    }

    #[test]
    fn no_bot_only_marks_ready() {
        let api = FakeApi::ok(&[EMPTY]);
        make_ready(&api, &draft(), None).unwrap();
        assert_eq!(api.call_count(), 1);
        let api = FakeApi::ok(&[]);
        let done = make_ready(&api, &pr(), None).unwrap();
        assert_eq!(done, Done::default());
        assert_eq!(api.call_count(), 0);
    }

    #[test]
    fn unknown_bot_user_is_error() {
        let api = FakeApi::ok(&[r#"{"user":null}"#]);
        let e = make_ready(&api, &pr(), Some(BOT)).unwrap_err();
        assert!(matches!(e, GithubError::Api(m) if m.contains(BOT)));
        assert_eq!(api.call_count(), 1);
    }

    #[test]
    fn first_error_stops() {
        let api = FakeApi::new(vec![Err(GithubError::Unauthorized { from: None })]);
        assert!(make_ready(&api, &draft(), Some(BOT)).is_err());
        assert_eq!(api.call_count(), 1);
    }
}
