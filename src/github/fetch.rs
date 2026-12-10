//! Fetching the user's open pull requests.

use crate::config::{Config, RepoSpec};
use crate::github::{GithubError, Graphql};
use crate::model::{Actor, Comment, PullRequest, Review, ReviewState, Thread};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::collections::HashMap;

const OWNER_QUERY: &str = "query($login:String!){repositoryOwner(login:$login){__typename}}";

const REVIEW_FIELDS: &str = "state submittedAt author{__typename login}";
const THREAD_FIELDS: &str =
    "isResolved isOutdated comments(first:1){nodes{author{__typename login}}}";
const COMMENT_FIELDS: &str = "url body createdAt author{__typename login}";

fn search_query() -> String {
    format!(
        "query($q:String!,$after:String){{rateLimit{{cost remaining resetAt}} search(query:$q,type:ISSUE,first:25,after:$after){{\
         pageInfo{{hasNextPage endCursor}} \
         nodes{{... on PullRequest{{\
         id number title url isDraft updatedAt headRefOid \
         author{{login}} repository{{nameWithOwner}} \
         reviewRequests(first:50){{nodes{{requestedReviewer{{__typename ... on User{{login}} ... on Bot{{login}}}}}}}} \
         reviews(first:100){{pageInfo{{hasNextPage endCursor}} nodes{{{REVIEW_FIELDS}}}}} \
         reviewThreads(first:30){{pageInfo{{hasNextPage endCursor}} nodes{{{THREAD_FIELDS}}}}} \
         comments(first:100){{pageInfo{{hasNextPage endCursor}} nodes{{{COMMENT_FIELDS}}}}}\
         }}}}}}}}"
    )
}

fn more_query(connection: &str, fields: &str) -> String {
    format!(
        "query($id:ID!,$after:String){{node(id:$id){{... on PullRequest{{\
         {connection}(first:100,after:$after){{pageInfo{{hasNextPage endCursor}} nodes{{{fields}}}}}\
         }}}}}}"
    )
}

/// The GitHub search string for the configured repos.
pub fn search_string(cfg: &Config, owner_is_org: &dyn Fn(&str) -> bool) -> String {
    let mut parts = vec!["is:pr is:open archived:false author:@me".to_string()];
    for r in &cfg.repos {
        parts.push(match r {
            RepoSpec::Repo { owner, name } => format!("repo:{owner}/{name}"),
            RepoSpec::Owner(o) if owner_is_org(o) => format!("org:{o}"),
            RepoSpec::Owner(o) => format!("user:{o}"),
        });
    }
    parts.join(" ")
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    has_next_page: bool,
    end_cursor: Option<String>,
}

#[derive(Deserialize)]
struct Connection<T> {
    #[serde(rename = "pageInfo")]
    page_info: Option<PageInfo>,
    nodes: Vec<T>,
}

#[derive(Deserialize)]
struct RawActor {
    #[serde(rename = "__typename")]
    typename: Option<String>,
    login: Option<String>,
}

impl RawActor {
    fn into_actor(self) -> Option<Actor> {
        Some(Actor {
            is_bot_account: self.typename.as_deref() == Some("Bot"),
            login: self.login?,
        })
    }
}

fn actor(a: Option<RawActor>) -> Option<Actor> {
    a.and_then(RawActor::into_actor)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawReview {
    state: String,
    submitted_at: Option<DateTime<Utc>>,
    author: Option<RawActor>,
}

#[derive(Deserialize)]
struct RawThreadComment {
    author: Option<RawActor>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawThread {
    is_resolved: bool,
    is_outdated: bool,
    comments: Connection<RawThreadComment>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawComment {
    url: String,
    body: String,
    created_at: DateTime<Utc>,
    author: Option<RawActor>,
}

#[derive(Deserialize)]
struct RawRequest {
    #[serde(rename = "requestedReviewer")]
    requested_reviewer: Option<RawActor>,
}

#[derive(Deserialize)]
struct Login {
    login: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NameWithOwner {
    name_with_owner: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPr {
    id: String,
    number: u64,
    title: String,
    url: String,
    is_draft: bool,
    updated_at: DateTime<Utc>,
    head_ref_oid: String,
    author: Option<Login>,
    repository: NameWithOwner,
    review_requests: Connection<RawRequest>,
    reviews: Connection<RawReview>,
    review_threads: Connection<RawThread>,
    comments: Connection<RawComment>,
}

fn decode<T: DeserializeOwned>(v: Value) -> Result<T, GithubError> {
    serde_json::from_value(v).map_err(|e| GithubError::Decode(e.to_string()))
}

fn review_state(s: &str) -> Result<ReviewState, GithubError> {
    Ok(match s {
        "APPROVED" => ReviewState::Approved,
        "CHANGES_REQUESTED" => ReviewState::ChangesRequested,
        "COMMENTED" => ReviewState::Commented,
        "DISMISSED" => ReviewState::Dismissed,
        "PENDING" => ReviewState::Pending,
        other => {
            return Err(GithubError::Decode(format!(
                "unknown review state {other:?}"
            )));
        }
    })
}

/// Pulls the remaining pages of one connection on one PR.
fn rest<T: DeserializeOwned>(
    api: &dyn Graphql,
    pr_id: &str,
    connection: &str,
    fields: &str,
    first: Connection<T>,
) -> Result<Vec<T>, GithubError> {
    let mut nodes = first.nodes;
    let mut page = first.page_info;
    while let Some(PageInfo {
        has_next_page: true,
        end_cursor,
    }) = page
    {
        let data = api.graphql(
            &more_query(connection, fields),
            json!({"id": pr_id, "after": end_cursor}),
        )?;
        let conn: Connection<T> = decode(data["node"][connection].clone())?;
        nodes.extend(conn.nodes);
        page = conn.page_info;
    }
    Ok(nodes)
}

fn into_model(api: &dyn Graphql, raw: RawPr) -> Result<PullRequest, GithubError> {
    let id = raw.id;
    let reviews = rest(api, &id, "reviews", REVIEW_FIELDS, raw.reviews)?
        .into_iter()
        .map(|r| {
            Ok(Review {
                state: review_state(&r.state)?,
                submitted_at: r.submitted_at,
                author: actor(r.author),
            })
        })
        .collect::<Result<Vec<_>, GithubError>>()?;
    let threads = rest(api, &id, "reviewThreads", THREAD_FIELDS, raw.review_threads)?
        .into_iter()
        .map(|t| Thread {
            is_resolved: t.is_resolved,
            is_outdated: t.is_outdated,
            author: t
                .comments
                .nodes
                .into_iter()
                .next()
                .and_then(|c| actor(c.author)),
        })
        .collect();
    let comments = rest(api, &id, "comments", COMMENT_FIELDS, raw.comments)?
        .into_iter()
        .map(|c| Comment {
            author: actor(c.author),
            body: c.body,
            url: c.url,
            created_at: c.created_at,
        })
        .collect();
    let requested_reviewers = raw
        .review_requests
        .nodes
        .into_iter()
        .filter_map(|r| r.requested_reviewer?.login)
        .collect();
    Ok(PullRequest {
        id,
        repo: raw.repository.name_with_owner,
        number: raw.number,
        title: raw.title,
        url: raw.url,
        author: raw.author.map(|a| a.login).unwrap_or_default(),
        is_draft: raw.is_draft,
        head_oid: raw.head_ref_oid,
        updated_at: raw.updated_at,
        requested_reviewers,
        reviews,
        threads,
        comments,
    })
}

/// GitHub's GraphQL budget after a fetch.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RateLimit {
    pub remaining: u64,
    pub reset_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Fetched {
    pub prs: Vec<PullRequest>,
    /// From the last search page; `None` if GitHub did not report it.
    pub rate_limit: Option<RateLimit>,
}

fn owner_is_org(api: &dyn Graphql, login: &str) -> Result<bool, GithubError> {
    let data = api.graphql(OWNER_QUERY, json!({ "login": login }))?;
    match data["repositoryOwner"]["__typename"].as_str() {
        Some(t) => Ok(t == "Organization"),
        None => Err(GithubError::Api(format!("unknown owner: {login}"))),
    }
}

/// Fetches repeatedly, remembering what never changes between refreshes
/// (whether each `owner/*` is an organization) to save API calls.
#[derive(Debug, Default)]
pub struct Fetcher {
    owner_is_org: HashMap<String, bool>,
}

impl Fetcher {
    /// Every open PR the token's user authored in the configured repos.
    pub fn fetch(&mut self, api: &dyn Graphql, cfg: &Config) -> Result<Fetched, GithubError> {
        for r in &cfg.repos {
            if let RepoSpec::Owner(o) = r
                && !self.owner_is_org.contains_key(o)
            {
                let is_org = owner_is_org(api, o)?;
                self.owner_is_org.insert(o.clone(), is_org);
            }
        }
        let q = search_string(cfg, &|o| self.owner_is_org.get(o).copied().unwrap_or(false));
        let query = search_query();
        let mut prs = Vec::new();
        let mut rate_limit = None;
        let mut after: Option<String> = None;
        loop {
            let data = api.graphql(&query, json!({ "q": q, "after": after }))?;
            if let Some(rl) = data.get("rateLimit").filter(|v| !v.is_null()) {
                rate_limit = Some(decode(rl.clone())?);
            }
            let search: Connection<Value> = decode(data["search"].clone())?;
            for node in search.nodes {
                if node.as_object().is_none_or(|o| o.is_empty()) {
                    continue;
                }
                prs.push(into_model(api, decode(node)?)?);
            }
            match search.page_info {
                Some(PageInfo {
                    has_next_page: true,
                    end_cursor: Some(c),
                }) => after = Some(c),
                _ => break,
            }
        }
        Ok(Fetched { prs, rate_limit })
    }
}

/// One-off fetch with a fresh [`Fetcher`].
pub fn fetch_prs(api: &dyn Graphql, cfg: &Config) -> Result<Fetched, GithubError> {
    Fetcher::default().fetch(api, cfg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::testutil::FakeApi;
    use crate::model::ReviewState;
    use serde_json::json;

    const PAGE: &str = include_str!("../../tests/fixtures/search_page.json");
    const OWNER_ORG: &str = include_str!("../../tests/fixtures/owner_org.json");
    const MORE_COMMENTS: &str = include_str!("../../tests/fixtures/more_comments.json");

    fn cfg(repos: &str) -> Config {
        Config::from_toml(&format!("repos = {repos}")).unwrap()
    }

    #[test]
    fn search_string_without_repos_searches_everywhere() {
        let c = Config::from_toml("").unwrap();
        assert_eq!(
            search_string(&c, &|_| false),
            "is:pr is:open archived:false author:@me"
        );
    }

    #[test]
    fn search_string_mixes_repo_org_user() {
        let c = cfg(r#"["a/b","acme/*","cal/*"]"#);
        assert_eq!(
            search_string(&c, &|o| o == "acme"),
            "is:pr is:open archived:false author:@me repo:a/b org:acme user:cal"
        );
    }

    #[test]
    fn parses_page() {
        let api = FakeApi::ok(&[PAGE]);
        let prs = fetch_prs(&api, &cfg(r#"["acme/api"]"#)).unwrap().prs;
        assert_eq!(prs.len(), 2);
        let p = &prs[0];
        assert_eq!(p.id, "PR_6134");
        assert_eq!(p.repo, "acme/api");
        assert_eq!(p.number, 6134);
        assert_eq!(p.author, "calthejuggler");
        assert!(!p.is_draft);
        assert_eq!(p.head_oid, "83d0c8664cb4aaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        assert_eq!(p.reviews.len(), 5);
        assert_eq!(p.reviews[2].state, ReviewState::ChangesRequested);
        assert_eq!(p.threads.len(), 3);
        assert!(p.threads[0].is_outdated && !p.threads[0].is_resolved);
        assert_eq!(p.comments.len(), 2);
        assert!(prs[1].is_draft);
        assert_eq!(
            api.call(0).1["q"],
            "is:pr is:open archived:false author:@me repo:acme/api"
        );
    }

    #[test]
    fn parses_ghost_and_team() {
        let api = FakeApi::ok(&[PAGE]);
        let prs = fetch_prs(&api, &cfg(r#"["acme/api"]"#)).unwrap().prs;
        let p = &prs[0];
        assert_eq!(p.requested_reviewers, vec!["sam-dev"]);
        assert!(p.reviews[4].author.is_none());
        assert!(p.reviews[4].submitted_at.is_none());
        assert!(p.threads[1].author.is_none());
        assert!(p.threads[2].author.as_ref().unwrap().is_bot_account);
        assert!(!p.threads[0].author.as_ref().unwrap().is_bot_account);
        assert!(p.comments[1].author.is_none());
    }

    #[test]
    fn follows_search_pagination() {
        let mut page1: serde_json::Value = serde_json::from_str(PAGE).unwrap();
        page1["search"]["pageInfo"] = json!({"hasNextPage": true, "endCursor": "c1"});
        let mut page2: serde_json::Value = serde_json::from_str(PAGE).unwrap();
        page2["search"]["nodes"] = json!([page2["search"]["nodes"][2].clone()]);
        let api = FakeApi::new(vec![Ok(page1), Ok(page2)]);
        let prs = fetch_prs(&api, &cfg(r#"["acme/api"]"#)).unwrap().prs;
        assert_eq!(prs.len(), 3);
        assert_eq!(api.call(0).1["after"], serde_json::Value::Null);
        assert_eq!(api.call(1).1["after"], "c1");
    }

    #[test]
    fn follows_nested_pagination() {
        let mut page: serde_json::Value = serde_json::from_str(PAGE).unwrap();
        page["search"]["nodes"][0]["comments"]["pageInfo"] =
            json!({"hasNextPage": true, "endCursor": "x"});
        let api = FakeApi::new(vec![
            Ok(page),
            Ok(serde_json::from_str(MORE_COMMENTS).unwrap()),
        ]);
        let prs = fetch_prs(&api, &cfg(r#"["acme/api"]"#)).unwrap().prs;
        assert_eq!(prs[0].comments.len(), 3);
        assert_eq!(prs[0].comments[2].body, "later");
        assert_eq!(api.call(1).1, json!({"id": "PR_6134", "after": "x"}));
        assert!(api.call(1).0.contains("comments(first:100,after:$after)"));
        assert_eq!(api.call_count(), 2);
    }

    #[test]
    fn resolves_owner_kind_once() {
        let api = FakeApi::ok(&[OWNER_ORG, PAGE]);
        fetch_prs(&api, &cfg(r#"["acme/*"]"#)).unwrap();
        assert!(api.call(0).0.contains("repositoryOwner"));
        assert_eq!(api.call(0).1["login"], "acme");
        assert!(api.call(1).1["q"].as_str().unwrap().ends_with("org:acme"));
        assert_eq!(api.call_count(), 2);
    }

    #[test]
    fn search_query_stays_cheap() {
        // 30 threads per page keeps one search page at about 9 GraphQL points
        // (measured with rateLimit(dryRun:true)); 100 cost 26.
        let q = search_query();
        assert!(q.contains("search(query:$q,type:ISSUE,first:25"));
        assert!(q.contains("reviewThreads(first:30)"));
    }

    #[test]
    fn reads_rate_limit() {
        let mut page: serde_json::Value = serde_json::from_str(PAGE).unwrap();
        page["rateLimit"] =
            json!({"cost": 1, "remaining": 4321, "resetAt": "2026-12-04T20:00:00Z"});
        let api = FakeApi::new(vec![Ok(page)]);
        let f = fetch_prs(&api, &cfg(r#"["a/b"]"#)).unwrap();
        let rl = f.rate_limit.unwrap();
        assert_eq!(rl.remaining, 4321);
        assert_eq!(rl.reset_at.to_rfc3339(), "2026-12-04T20:00:00+00:00");
        assert!(api.call(0).0.contains("rateLimit{cost remaining resetAt}"));
    }

    #[test]
    fn missing_rate_limit_is_none() {
        let api = FakeApi::ok(&[PAGE]);
        assert!(
            fetch_prs(&api, &cfg(r#"["a/b"]"#))
                .unwrap()
                .rate_limit
                .is_none()
        );
    }

    #[test]
    fn fetcher_caches_owner_kind_across_refreshes() {
        let api = FakeApi::ok(&[OWNER_ORG, PAGE, PAGE]);
        let mut f = Fetcher::default();
        let c = cfg(r#"["acme/*"]"#);
        f.fetch(&api, &c).unwrap();
        f.fetch(&api, &c).unwrap();
        assert_eq!(api.call_count(), 3);
        assert!(api.call(2).1["q"].as_str().unwrap().ends_with("org:acme"));
    }

    #[test]
    fn user_owner_uses_user_qualifier() {
        let api = FakeApi::ok(&[r#"{"repositoryOwner":{"__typename":"User"}}"#, PAGE]);
        fetch_prs(&api, &cfg(r#"["cal/*"]"#)).unwrap();
        assert!(api.call(1).1["q"].as_str().unwrap().ends_with("user:cal"));
    }

    #[test]
    fn unknown_owner_is_error() {
        let api = FakeApi::ok(&[r#"{"repositoryOwner":null}"#]);
        let e = fetch_prs(&api, &cfg(r#"["acme/*"]"#)).unwrap_err();
        assert!(matches!(e, GithubError::Api(m) if m.contains("acme")));
    }

    #[test]
    fn api_error_propagates() {
        let api = FakeApi::new(vec![Err(GithubError::Unauthorized)]);
        assert!(matches!(
            fetch_prs(&api, &cfg(r#"["a/b"]"#)),
            Err(GithubError::Unauthorized)
        ));
    }

    #[test]
    fn unknown_review_state_is_decode_error() {
        let mut page: serde_json::Value = serde_json::from_str(PAGE).unwrap();
        page["search"]["nodes"][0]["reviews"]["nodes"][0]["state"] = json!("WEIRD");
        let api = FakeApi::new(vec![Ok(page)]);
        assert!(matches!(
            fetch_prs(&api, &cfg(r#"["a/b"]"#)),
            Err(GithubError::Decode(_))
        ));
    }
}
