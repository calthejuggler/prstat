//! Fetching the user's open pull requests.

use crate::config::{Config, RepoSpec};
use crate::github::{GithubError, Graphql};
use crate::model::{Actor, Comment, PullRequest, Review, ReviewState, Thread};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::collections::HashSet;

/// The most PRs asked for in one search page.
const FULL_PAGE: u64 = 25;
/// Room for a PR opened since the last refresh when sizing the first page.
/// More than that costs one extra request, once.
pub const PAGE_SLACK: u64 = 1;
/// Search pages followed per refresh. GitHub stops search at 1000 results
/// (40 pages), so more only happens with a broken or hostile endpoint.
pub const MAX_SEARCH_PAGES: usize = 40;
/// Follow-up pages fetched per connection per PR. A PR past this many
/// (100 reviews or comments, 10 threads each) is shown with what was fetched.
pub const MAX_EXTRA_PAGES: usize = 10;

const REVIEW_FIELDS: &str = "state submittedAt author{__typename login}";
const THREAD_FIELDS: &str = "isResolved comments(first:1){nodes{author{__typename login}}}";
/// A thread's latest comment, asked for only when it can resolve the thread:
/// it doubles the per-thread cost.
const LAST_COMMENT: &str = " last:comments(last:1){nodes{author{__typename login}}}";
const COMMENT_FIELDS: &str = "url body createdAt author{__typename login}";

/// One page of search results. GitHub charges by the page size asked for, so
/// `$first` is sized to the PRs expected. Threads are most of the cost: 10
/// per PR keeps a full page at 4 points (30 cost 9), and a PR with more
/// fetches the rest a page at a time. Comments are only fetched when a bot
/// marker needs them.
fn search_query(thread_fields: &str) -> String {
    format!(
        "query($q:String!,$first:Int!,$after:String,$comments:Boolean!){{rateLimit{{remaining resetAt}} \
         search(query:$q,type:ISSUE,first:$first,after:$after){{\
         issueCount pageInfo{{hasNextPage endCursor}} \
         nodes{{... on PullRequest{{\
         id number title url isDraft updatedAt headRefOid headRefName isCrossRepository \
         author{{login}} repository{{nameWithOwner}} \
         reviewRequests(first:50){{nodes{{requestedReviewer{{__typename ... on User{{login}} ... on Bot{{login}}}}}}}} \
         reviews(first:100){{pageInfo{{hasNextPage endCursor}} nodes{{{REVIEW_FIELDS}}}}} \
         reviewThreads(first:10){{pageInfo{{hasNextPage endCursor}} nodes{{{thread_fields}}}}} \
         comments(first:100) @include(if:$comments){{pageInfo{{hasNextPage endCursor}} nodes{{{COMMENT_FIELDS}}}}}\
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

/// The GitHub search string for the configured repos. `user:` matches
/// organizations too, so `owner/*` needs no lookup.
pub fn search_string(cfg: &Config) -> String {
    let mut parts = vec!["is:pr is:open archived:false author:@me".to_string()];
    for r in &cfg.repos {
        parts.push(match r {
            RepoSpec::Repo { owner, name } => format!("repo:{owner}/{name}"),
            RepoSpec::Owner(o) => format!("user:{o}"),
        });
    }
    parts.join(" ")
}

/// What to fetch for each review thread.
fn thread_fields(cfg: &Config) -> String {
    if cfg.author_reply_resolves {
        format!("{THREAD_FIELDS}{LAST_COMMENT}")
    } else {
        THREAD_FIELDS.to_string()
    }
}

/// Whether a bot marker needs PR comments, which are only fetched then.
pub fn needs_comments(cfg: &Config) -> bool {
    cfg.bot
        .as_ref()
        .is_some_and(|b| b.status_marker.is_some() || b.question_marker.is_some())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    has_next_page: bool,
    end_cursor: Option<String>,
}

#[derive(Deserialize)]
struct Search {
    #[serde(rename = "issueCount")]
    issue_count: Option<u64>,
    #[serde(rename = "pageInfo")]
    page_info: Option<PageInfo>,
    nodes: Vec<Value>,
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
    state: RawState,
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
    comments: Connection<RawThreadComment>,
    last: Option<Connection<RawThreadComment>>,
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
    head_ref_name: String,
    is_cross_repository: bool,
    author: Option<Login>,
    repository: NameWithOwner,
    review_requests: Connection<RawRequest>,
    reviews: Connection<RawReview>,
    review_threads: Connection<RawThread>,
    comments: Option<Connection<RawComment>>,
}

fn decode<T: DeserializeOwned>(v: Value) -> Result<T, GithubError> {
    serde_json::from_value(v).map_err(|e| GithubError::Decode(e.to_string()))
}

/// GitHub's review states. Anything newer reads as a comment, which never
/// changes a verdict, rather than failing the whole refresh.
#[derive(Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum RawState {
    Approved,
    ChangesRequested,
    Commented,
    Dismissed,
    Pending,
    #[serde(other)]
    Other,
}

impl From<RawState> for ReviewState {
    fn from(s: RawState) -> ReviewState {
        match s {
            RawState::Approved => ReviewState::Approved,
            RawState::ChangesRequested => ReviewState::ChangesRequested,
            RawState::Commented | RawState::Other => ReviewState::Commented,
            RawState::Dismissed => ReviewState::Dismissed,
            RawState::Pending => ReviewState::Pending,
        }
    }
}

/// Pulls the remaining pages of one connection on one PR, up to
/// [`MAX_EXTRA_PAGES`].
fn rest<T: DeserializeOwned>(
    api: &dyn Graphql,
    pr_id: &str,
    connection: &str,
    fields: &str,
    first: Connection<T>,
) -> Result<Vec<T>, GithubError> {
    let mut nodes = first.nodes;
    let mut page = first.page_info;
    for _ in 0..MAX_EXTRA_PAGES {
        let Some(PageInfo {
            has_next_page: true,
            end_cursor: Some(cursor),
        }) = page
        else {
            break;
        };
        let data = api.graphql(
            &more_query(connection, fields),
            json!({"id": pr_id, "after": cursor}),
        )?;
        let mut data = data;
        let conn: Connection<T> = decode(data["node"][connection].take())?;
        nodes.extend(conn.nodes);
        page = conn.page_info;
    }
    Ok(nodes)
}

fn into_model(
    api: &dyn Graphql,
    raw: RawPr,
    thread_fields: &str,
) -> Result<PullRequest, GithubError> {
    let id = raw.id;
    let reviews = rest(api, &id, "reviews", REVIEW_FIELDS, raw.reviews)?
        .into_iter()
        .map(|r| Review {
            state: r.state.into(),
            submitted_at: r.submitted_at,
            author: actor(r.author),
        })
        .collect();
    let threads = rest(api, &id, "reviewThreads", thread_fields, raw.review_threads)?
        .into_iter()
        .map(|t| Thread {
            is_resolved: t.is_resolved,
            author: t
                .comments
                .nodes
                .into_iter()
                .next()
                .and_then(|c| actor(c.author)),
            last_author: t
                .last
                .and_then(|c| c.nodes.into_iter().next())
                .and_then(|c| actor(c.author)),
        })
        .collect();
    let comments = match raw.comments {
        Some(c) => rest(api, &id, "comments", COMMENT_FIELDS, c)?,
        None => Vec::new(),
    };
    let comments = comments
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
        head_ref: raw.head_ref_name,
        is_cross_repository: raw.is_cross_repository,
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
    /// Results GitHub withheld, usually PRs in an organization whose SSO the
    /// token isn't authorized for.
    pub hidden: usize,
}

/// Fetches repeatedly, remembering how many PRs the last fetch found so the
/// next one asks for a page that size rather than a full one.
#[derive(Debug, Default)]
pub struct Fetcher {
    expected: Option<u64>,
}

impl Fetcher {
    /// A fetcher whose first page is sized for about `count` PRs, such as the
    /// number in the on-disk cache.
    pub fn expecting(count: u64) -> Fetcher {
        Fetcher {
            expected: Some(count),
        }
    }

    /// Every open PR the token's user authored in the configured repos.
    pub fn fetch(&mut self, api: &dyn Graphql, cfg: &Config) -> Result<Fetched, GithubError> {
        let q = search_string(cfg);
        let threads = thread_fields(cfg);
        let query = search_query(&threads);
        let comments = needs_comments(cfg);
        let mut first = self
            .expected
            .map_or(FULL_PAGE, |n| (n + PAGE_SLACK).min(FULL_PAGE));
        let mut prs = Vec::new();
        let mut seen = HashSet::new();
        let mut rate_limit = None;
        let mut hidden = 0;
        // Every result GitHub sent, readable or not: that's what issueCount
        // and the next page size are about.
        let mut returned: u64 = 0;
        let mut after: Option<String> = None;
        for _ in 0..MAX_SEARCH_PAGES {
            let vars = json!({ "q": q, "first": first, "after": after, "comments": comments });
            let mut data = api.graphql(&query, vars)?;
            if let Some(rl) = data.get("rateLimit").filter(|v| !v.is_null()) {
                rate_limit = Some(decode(rl.clone())?);
            }
            let search: Search = decode(data["search"].take())?;
            let before = returned;
            for node in search.nodes {
                returned += 1;
                // Items we can't read (another org's SSO, say) come back null.
                if node.is_null() {
                    hidden += 1;
                    continue;
                }
                if node.as_object().is_none_or(|o| o.is_empty()) {
                    continue;
                }
                let raw: RawPr = decode(node)?;
                // Results can shift between pages; keep the first copy.
                if seen.insert(raw.id.clone()) {
                    prs.push(into_model(api, raw, &threads)?);
                }
            }
            match search.page_info {
                Some(PageInfo {
                    has_next_page: true,
                    end_cursor: Some(c),
                }) if returned > before => after = Some(c),
                _ => break,
            }
            // A count that lags behind (PRs opened mid-refresh) would leave
            // nothing; ask for a full page rather than one at a time.
            first = match search.issue_count.map(|n| n.saturating_sub(returned)) {
                Some(left) if left > 0 => left.min(FULL_PAGE),
                _ => FULL_PAGE,
            };
        }
        self.expected = Some(returned);
        Ok(Fetched {
            prs,
            rate_limit,
            hidden,
        })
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
    const MORE_COMMENTS: &str = include_str!("../../tests/fixtures/more_comments.json");

    fn cfg(repos: &str) -> Config {
        Config::from_toml(&format!("repos = {repos}")).unwrap()
    }

    fn page_with(nodes: serde_json::Value, count: u64, next: Option<&str>) -> String {
        let mut page: serde_json::Value = serde_json::from_str(PAGE).unwrap();
        page["search"]["nodes"] = nodes;
        page["search"]["issueCount"] = json!(count);
        page["search"]["pageInfo"] = json!({"hasNextPage": next.is_some(), "endCursor": next});
        page.to_string()
    }

    fn marker_cfg() -> Config {
        Config::from_toml("[bot]\nlogin = \"b\"\nquestion_marker = \"q\"").unwrap()
    }

    #[test]
    fn parses_head_ref_and_fork_flag() {
        let api = FakeApi::ok(&[PAGE]);
        let prs = fetch_prs(&api, &cfg(r#"["a/b"]"#)).unwrap().prs;
        assert_eq!(prs[0].head_ref, "worktree-cloudflare-purging-race");
        assert!(!prs[0].is_cross_repository);
        assert_eq!(prs[1].head_ref, "feat/other");
        assert!(prs[1].is_cross_repository);
        assert!(search_query(THREAD_FIELDS).contains("headRefName isCrossRepository"));
    }

    #[test]
    fn search_string_without_repos_searches_everywhere() {
        assert_eq!(
            search_string(&Config::default()),
            "is:pr is:open archived:false author:@me"
        );
    }

    #[test]
    fn owners_use_user_qualifier_which_also_matches_orgs() {
        let c = cfg(r#"["a/b","acme/*"]"#);
        assert_eq!(
            search_string(&c),
            "is:pr is:open archived:false author:@me repo:a/b user:acme"
        );
        let api = FakeApi::ok(&[PAGE]);
        fetch_prs(&api, &c).unwrap();
        assert_eq!(api.call_count(), 1, "no owner lookup");
    }

    #[test]
    fn first_fetch_asks_for_a_full_page_then_sizes_to_what_it_found() {
        // GitHub charges for the page size asked for, not the PRs returned:
        // 25 costs 9 points, 5 costs 2 (rateLimit(dryRun:true)).
        let api = FakeApi::ok(&[PAGE, PAGE]);
        let mut f = Fetcher::default();
        let c = cfg(r#"["a/b"]"#);
        f.fetch(&api, &c).unwrap();
        f.fetch(&api, &c).unwrap();
        assert_eq!(api.call(0).1["first"], 25);
        // PAGE holds 3 results (2 PRs and an empty node); all take a slot.
        assert_eq!(api.call(1).1["first"], 3 + PAGE_SLACK);
    }

    #[test]
    fn expected_count_seeds_the_first_page() {
        let api = FakeApi::ok(&[PAGE]);
        Fetcher::expecting(40)
            .fetch(&api, &cfg(r#"["a/b"]"#))
            .unwrap();
        assert_eq!(api.call(0).1["first"], 25);
        let api = FakeApi::ok(&[PAGE]);
        Fetcher::expecting(0)
            .fetch(&api, &cfg(r#"["a/b"]"#))
            .unwrap();
        assert_eq!(api.call(0).1["first"], PAGE_SLACK);
    }

    #[test]
    fn later_pages_ask_only_for_what_is_left() {
        let nodes: serde_json::Value = serde_json::from_str(PAGE).unwrap();
        let one = json!([nodes["search"]["nodes"][0].clone()]);
        let two = json!([nodes["search"]["nodes"][2].clone()]);
        let api = FakeApi::ok(&[&page_with(one, 2, Some("c1")), &page_with(two, 2, None)]);
        let prs = Fetcher::expecting(0)
            .fetch(&api, &cfg(r#"["a/b"]"#))
            .unwrap()
            .prs;
        assert_eq!(prs.len(), 2);
        assert_eq!(api.call(1).1["first"], 1);
    }

    #[test]
    fn duplicate_prs_across_pages_are_dropped() {
        let nodes: serde_json::Value = serde_json::from_str(PAGE).unwrap();
        let one = json!([nodes["search"]["nodes"][0].clone()]);
        let api = FakeApi::ok(&[
            &page_with(one.clone(), 2, Some("c1")),
            &page_with(one, 2, None),
        ]);
        let prs = fetch_prs(&api, &cfg(r#"["a/b"]"#)).unwrap().prs;
        assert_eq!(prs.len(), 1);
    }

    #[test]
    fn comments_are_only_fetched_when_a_bot_marker_needs_them() {
        let api = FakeApi::ok(&[PAGE, PAGE]);
        fetch_prs(&api, &cfg(r#"["a/b"]"#)).unwrap();
        fetch_prs(&api, &marker_cfg()).unwrap();
        assert!(
            api.call(0)
                .0
                .contains("comments(first:100) @include(if:$comments)")
        );
        assert_eq!(api.call(0).1["comments"], false);
        assert_eq!(api.call(1).1["comments"], true);
    }

    fn replies_cfg() -> Config {
        Config::from_toml("[reviewers]\nauthor_reply_resolves = true").unwrap()
    }

    #[test]
    fn last_thread_comment_is_only_fetched_when_replies_resolve() {
        let api = FakeApi::ok(&[PAGE, PAGE]);
        fetch_prs(&api, &cfg(r#"["a/b"]"#)).unwrap();
        let replies = fetch_prs(&api, &replies_cfg()).unwrap().prs;
        assert!(!api.call(0).0.contains("comments(last:1)"));
        assert!(api.call(1).0.contains("last:comments(last:1)"));
        assert_eq!(
            replies[0].threads[0].last_author.as_ref().unwrap().login,
            "calthejuggler"
        );
        assert!(replies[0].threads[1].last_author.is_none());
    }

    #[test]
    fn later_thread_pages_also_fetch_the_last_comment() {
        let mut page: serde_json::Value = serde_json::from_str(PAGE).unwrap();
        page["search"]["nodes"][0]["reviewThreads"]["pageInfo"] =
            json!({"hasNextPage": true, "endCursor": "t1"});
        let more = json!({"node": {"reviewThreads": {
            "pageInfo": {"hasNextPage": false, "endCursor": null},
            "nodes": [{"isResolved": false,
                "comments": {"nodes": [{"author": {"__typename": "User", "login": "sam"}}]},
                "last": {"nodes": [{"author": {"__typename": "User", "login": "calthejuggler"}}]}}]
        }}});
        let api = FakeApi::ok(&[&page.to_string(), &more.to_string()]);
        let prs = fetch_prs(&api, &replies_cfg()).unwrap().prs;
        assert!(api.call(1).0.contains("last:comments(last:1)"));
        let t = prs[0].threads.last().unwrap();
        assert_eq!(t.last_author.as_ref().unwrap().login, "calthejuggler");
    }

    #[test]
    fn search_query_keeps_threads_cheap() {
        // Threads are most of the cost: a full page costs 9 points with 30
        // per PR and 4 with 10 (rateLimit(dryRun:true)). More cost a point
        // a page.
        assert!(search_query(THREAD_FIELDS).contains("reviewThreads(first:10)"));
        assert_eq!(PAGE_SLACK, 1);
    }

    #[test]
    fn an_understated_count_does_not_shrink_pages_to_one() {
        let nodes: serde_json::Value = serde_json::from_str(PAGE).unwrap();
        let one = json!([nodes["search"]["nodes"][0].clone()]);
        let two = json!([nodes["search"]["nodes"][2].clone()]);
        let api = FakeApi::ok(&[&page_with(one, 1, Some("c1")), &page_with(two, 1, None)]);
        Fetcher::expecting(0)
            .fetch(&api, &cfg(r#"["a/b"]"#))
            .unwrap();
        assert_eq!(api.call(1).1["first"], FULL_PAGE);
    }

    #[test]
    fn hidden_prs_count_towards_the_next_page_size() {
        let nodes: serde_json::Value = serde_json::from_str(PAGE).unwrap();
        let mut list = vec![nodes["search"]["nodes"][0].clone()];
        list.extend(std::iter::repeat_n(serde_json::Value::Null, 4));
        let api = FakeApi::ok(&[&page_with(json!(list), 5, None), PAGE]);
        let mut f = Fetcher::default();
        let c = cfg(r#"["a/b"]"#);
        assert_eq!(f.fetch(&api, &c).unwrap().hidden, 4);
        f.fetch(&api, &c).unwrap();
        assert_eq!(api.call(1).1["first"], 5 + PAGE_SLACK);
    }

    #[test]
    fn search_pagination_is_capped() {
        let nodes: serde_json::Value = serde_json::from_str(PAGE).unwrap();
        let pages: Vec<String> = (0..MAX_SEARCH_PAGES + 5)
            .map(|i| {
                let mut n = nodes["search"]["nodes"][0].clone();
                n["id"] = json!(format!("PR_{i}"));
                page_with(json!([n]), 1000, Some("next"))
            })
            .collect();
        let refs: Vec<&str> = pages.iter().map(String::as_str).collect();
        let api = FakeApi::ok(&refs);
        let prs = fetch_prs(&api, &cfg(r#"["a/b"]"#)).unwrap().prs;
        assert_eq!(api.call_count(), MAX_SEARCH_PAGES);
        assert_eq!(prs.len(), MAX_SEARCH_PAGES);
    }

    #[test]
    fn nested_pagination_stops_on_a_missing_cursor() {
        let mut page: serde_json::Value = serde_json::from_str(PAGE).unwrap();
        page["search"]["nodes"][0]["reviews"]["pageInfo"] =
            json!({"hasNextPage": true, "endCursor": null});
        let api = FakeApi::new(vec![Ok(page)]);
        fetch_prs(&api, &cfg(r#"["a/b"]"#)).unwrap();
        assert_eq!(api.call_count(), 1);
    }

    #[test]
    fn nested_pagination_is_capped() {
        let mut page: serde_json::Value = serde_json::from_str(PAGE).unwrap();
        page["search"]["nodes"][0]["reviews"]["pageInfo"] =
            json!({"hasNextPage": true, "endCursor": "x"});
        let more = json!({"node": {"reviews": {"pageInfo": {"hasNextPage": true, "endCursor": "y"}, "nodes": []}}});
        let mut responses = vec![Ok(page)];
        responses.extend((0..MAX_EXTRA_PAGES + 5).map(|_| Ok(more.clone())));
        let api = FakeApi::new(responses);
        fetch_prs(&api, &cfg(r#"["a/b"]"#)).unwrap();
        assert_eq!(api.call_count(), 1 + MAX_EXTRA_PAGES);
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
        assert!(!p.threads[0].is_resolved);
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
        let mut other = page2["search"]["nodes"][2].clone();
        other["id"] = json!("PR_OTHER");
        page2["search"]["nodes"] = json!([other]);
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
    fn reads_rate_limit() {
        let mut page: serde_json::Value = serde_json::from_str(PAGE).unwrap();
        page["rateLimit"] =
            json!({"cost": 1, "remaining": 4321, "resetAt": "2026-12-04T20:00:00Z"});
        let api = FakeApi::new(vec![Ok(page)]);
        let f = fetch_prs(&api, &cfg(r#"["a/b"]"#)).unwrap();
        let rl = f.rate_limit.unwrap();
        assert_eq!(rl.remaining, 4321);
        assert_eq!(rl.reset_at.to_rfc3339(), "2026-12-04T20:00:00+00:00");
        assert!(api.call(0).0.contains("rateLimit{remaining resetAt}"));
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
    fn api_error_propagates() {
        let api = FakeApi::new(vec![Err(GithubError::Unauthorized { from: None })]);
        assert!(matches!(
            fetch_prs(&api, &cfg(r#"["a/b"]"#)),
            Err(GithubError::Unauthorized { from: None })
        ));
    }

    #[test]
    fn unknown_review_state_does_not_break_the_board() {
        // A state GitHub adds later reads as a comment: it never changes a verdict.
        let mut page: serde_json::Value = serde_json::from_str(PAGE).unwrap();
        page["search"]["nodes"][0]["reviews"]["nodes"][0]["state"] = json!("WEIRD");
        let api = FakeApi::new(vec![Ok(page)]);
        let prs = fetch_prs(&api, &cfg(r#"["a/b"]"#)).unwrap().prs;
        assert_eq!(prs[0].reviews[0].state, ReviewState::Commented);
    }
}
