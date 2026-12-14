//! The GraphQL transport and token lookup.

use crate::config::TokenSource;
use crate::run::{Run, System};
use chrono::{DateTime, Local, TimeDelta, Utc};
use serde_json::{Value, json};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

#[derive(Debug, thiserror::Error)]
pub enum GithubError {
    /// No token anywhere; the text says where to put one.
    #[error("no GitHub token: {0}")]
    NoToken(String),
    /// `from` names where the token came from, once known.
    #[error("GitHub rejected the token{} (HTTP 401){}", from_text(.from), fix_text(.from))]
    Unauthorized { from: Option<String> },
    #[error("rate limited by GitHub{}", until_text(.until))]
    RateLimited { until: Option<DateTime<Utc>> },
    #[error("network error: {0}")]
    Network(String),
    #[error("GitHub API error: {0}")]
    Api(String),
    #[error("unexpected response: {0}")]
    Decode(String),
}

fn from_text(from: &Option<String>) -> String {
    from.as_ref()
        .map(|f| format!(" from {f}"))
        .unwrap_or_default()
}

fn fix_text(from: &Option<String>) -> String {
    match from.as_deref() {
        None => String::new(),
        // `gh auth token ...` -> try `gh auth login ...`, keeping any --hostname.
        Some(f) if f.starts_with('`') => format!("; try {}", f.replace("auth token", "auth login")),
        Some(f) if f.starts_with("token_file ") => "; put a valid token in it".into(),
        Some("token_command") => "; make it print a valid token".into(),
        Some(_) => "; unset it to use `gh auth token` instead".into(),
    }
}

fn until_text(until: &Option<DateTime<Utc>>) -> String {
    until
        .map(|t| format!(" until {}", t.with_timezone(&Local).format("%H:%M")))
        .unwrap_or_default()
}

/// The rate-limit headers GitHub sends, already parsed.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RateHeaders {
    /// `retry-after`, in seconds.
    pub retry_after: Option<u64>,
    /// `x-ratelimit-remaining`.
    pub remaining: Option<u64>,
    /// `x-ratelimit-reset`, unix seconds.
    pub reset: Option<i64>,
}

impl RateHeaders {
    fn until(&self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        self.retry_after
            .and_then(|s| i64::try_from(s).ok())
            .map(|s| now + TimeDelta::seconds(s))
            .or_else(|| self.reset.and_then(|r| DateTime::from_timestamp(r, 0)))
    }
}

/// A token and where it came from, for error messages.
#[derive(Clone, PartialEq)]
pub struct Token {
    pub value: String,
    pub source: String,
}

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Token")
            .field("value", &"<hidden>")
            .field("source", &self.source)
            .finish()
    }
}

/// The first non-empty token from the given environment variables, in order,
/// then from the `gh` CLI.
pub fn token_from(
    env: Vec<(&'static str, Option<String>)>,
    gh_cli: impl FnOnce() -> Option<String>,
) -> Result<Token, GithubError> {
    let clean = |t: Option<String>| t.map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
    let names: Vec<&str> = env.iter().map(|(n, _)| *n).collect();
    env.into_iter()
        .find_map(|(name, v)| {
            clean(v).map(|value| Token {
                value,
                source: name.into(),
            })
        })
        .or_else(|| {
            clean(gh_cli()).map(|value| Token {
                value,
                source: "`gh auth token`".into(),
            })
        })
        .ok_or_else(|| {
            GithubError::NoToken(format!(
                "set {}, or log in with `gh auth login`",
                names.join(" or ")
            ))
        })
}

/// The host to get a token for, or `None` for github.com. Parsed the same way
/// the HTTP client parses it, so userinfo can't disguise the real host.
pub fn token_host(api_url: &str) -> Option<String> {
    let host = api_url
        .parse::<ureq::http::Uri>()
        .ok()
        .and_then(|u| u.host().map(str::to_ascii_lowercase))
        .unwrap_or_default();
    (host != "api.github.com" && host != "github.com").then_some(host)
}

/// Where to look for a token for `host`: environment variables, then the
/// arguments for `gh`. A github.com token is never sent to another host.
pub fn token_sources(host: Option<&str>) -> (Vec<&'static str>, Vec<String>) {
    match host {
        None => (
            vec!["GH_TOKEN", "GITHUB_TOKEN"],
            vec![
                "auth".into(),
                "token".into(),
                "--hostname".into(),
                "github.com".into(),
            ],
        ),
        Some(h) => (
            vec!["GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN"],
            vec!["auth".into(), "token".into(), "--hostname".into(), h.into()],
        ),
    }
}

/// A token for the GraphQL endpoint at `api_url`, from the environment or `gh`.
/// Names the Enterprise host in a token from `gh`, so error hints point at
/// the right `gh auth login`.
fn enterprise_source(host: &str, mut token: Token) -> Token {
    if token.source.starts_with('`') {
        token.source = format!("`gh auth token --hostname {host}`");
    }
    token
}

pub fn configured_token(source: &TokenSource, run: &dyn Run) -> Result<Token, GithubError> {
    match source {
        TokenSource::File(path) => {
            let name = format!("token_file {}", path.display());
            let text = std::fs::read_to_string(path)
                .map_err(|e| GithubError::NoToken(format!("could not read {name}: {e}")))?;
            let value = text.trim();
            if value.is_empty() {
                return Err(GithubError::NoToken(format!("{name} is empty")));
            }
            Ok(Token {
                value: value.into(),
                source: name,
            })
        }
        TokenSource::Command(command) => {
            let out = run
                .run("sh", &["-c", command], None)
                .map_err(|e| GithubError::NoToken(format!("token_command failed: {e}")))?;
            let value = out.trim();
            if value.is_empty() {
                return Err(GithubError::NoToken("token_command printed nothing".into()));
            }
            Ok(Token {
                value: value.into(),
                source: "token_command".into(),
            })
        }
    }
}

#[cfg(unix)]
pub fn token_file_warning(path: &Path) -> Option<String> {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(path).ok()?.permissions().mode();
    (mode & 0o077 != 0).then(|| {
        format!(
            "token_file {} can be read by other users; run `chmod 600` on it",
            path.display()
        )
    })
}

#[cfg(not(unix))]
pub fn token_file_warning(_path: &Path) -> Option<String> {
    None
}

pub fn resolve_token(
    api_url: &str,
    configured: Option<&TokenSource>,
) -> Result<Token, GithubError> {
    if let Some(source) = configured {
        return configured_token(source, &System::default());
    }
    let host = token_host(api_url);
    let (vars, args) = token_sources(host.as_deref());
    let token = token_from(
        vars.into_iter()
            .map(|v| (v, std::env::var(v).ok()))
            .collect(),
        || {
            let out = Command::new("gh")
                .args(&args)
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
                .ok()?;
            out.status
                .success()
                .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
        },
    );
    match (host, token) {
        (Some(h), Ok(t)) => Ok(enterprise_source(&h, t)),
        (Some(h), Err(GithubError::NoToken(_))) => Err(GithubError::NoToken(format!(
            "set GH_ENTERPRISE_TOKEN or GITHUB_ENTERPRISE_TOKEN, or log in with `gh auth login --hostname {h}`"
        ))),
        (_, t) => t,
    }
}

/// Something that can run a GraphQL query. A trait so fetch and actions can
/// be tested against scripted responses.
pub trait Graphql {
    /// Runs `query` and returns the response's `data` object.
    fn graphql(&self, query: &str, variables: Value) -> Result<Value, GithubError>;
}

/// The real GitHub endpoint.
pub struct Client {
    api_url: String,
    token: Token,
    agent: ureq::Agent,
}

/// Response bodies are read up to this size. ureq's default is 10 MB; a full
/// page of PRs with long comment threads can come close.
const MAX_BODY: u64 = 64 * 1024 * 1024;

impl Client {
    /// An HTTPS client for `api_url` with a 30-second timeout.
    pub fn new(api_url: &str, token: Token) -> Client {
        let tls = TlsConfig::builder()
            .provider(TlsProvider::Rustls)
            .root_certs(RootCerts::WebPki)
            .unversioned_rustls_crypto_provider(Arc::new(
                rustls::crypto::aws_lc_rs::default_provider(),
            ))
            .build();
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(30)))
            .tls_config(tls)
            .build()
            .new_agent();
        Client {
            api_url: api_url.to_string(),
            token,
            agent,
        }
    }
}

impl Graphql for Client {
    fn graphql(&self, query: &str, variables: Value) -> Result<Value, GithubError> {
        let mut resp = self
            .agent
            .post(&self.api_url)
            .header("Authorization", &format!("bearer {}", self.token.value))
            .header("User-Agent", "prstat")
            .send_json(json!({ "query": query, "variables": variables }))
            .map_err(|e| GithubError::Network(e.to_string()))?;
        let status = resp.status().as_u16();
        let header = |name: &str| {
            resp.headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse().ok())
        };
        let headers = RateHeaders {
            retry_after: header("retry-after"),
            remaining: header("x-ratelimit-remaining"),
            reset: header("x-ratelimit-reset").and_then(|v: u64| i64::try_from(v).ok()),
        };
        let body = resp
            .body_mut()
            .with_config()
            .limit(MAX_BODY)
            .read_to_string()
            .map_err(|e| GithubError::Network(e.to_string()))?;
        data_from_response(status, &headers, &body, Utc::now()).map_err(|e| match e {
            GithubError::Unauthorized { from: None } => GithubError::Unauthorized {
                from: Some(self.token.source.clone()),
            },
            e => e,
        })
    }
}

/// Whether `error` only withheld one search result: its path is exactly
/// `search.nodes[i]` and that node came back null.
fn hides_one_result(error: &Value, data: &Value) -> bool {
    let path = error["path"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    match path {
        [search, nodes, Value::Number(i)] if search == "search" && nodes == "nodes" => i
            .as_u64()
            .and_then(|i| usize::try_from(i).ok())
            .is_some_and(|i| data["search"]["nodes"].get(i).is_some_and(Value::is_null)),
        _ => false,
    }
}

/// Turns an HTTP response into the `data` object or an error.
pub fn data_from_response(
    status: u16,
    headers: &RateHeaders,
    body: &str,
    now: DateTime<Utc>,
) -> Result<Value, GithubError> {
    if status == 401 {
        return Err(GithubError::Unauthorized { from: None });
    }
    let parsed: Result<Value, _> = serde_json::from_str(body);
    if !(200..300).contains(&status) {
        let message = parsed
            .ok()
            .and_then(|v| v.get("message").and_then(Value::as_str).map(str::to_string))
            .unwrap_or_else(|| "no message".into());
        let limited = status == 429
            || (status == 403
                && (headers.retry_after.is_some()
                    || headers.remaining == Some(0)
                    || message.to_lowercase().contains("rate limit")));
        if limited {
            return Err(GithubError::RateLimited {
                until: headers.until(now),
            });
        }
        return Err(GithubError::Api(format!("HTTP {status}: {message}")));
    }
    let mut v = parsed.map_err(|e| GithubError::Decode(e.to_string()))?;
    let data = &v["data"];
    if let Some(errors) = v
        .get("errors")
        .and_then(Value::as_array)
        .filter(|e| !e.is_empty())
        // Errors that only withheld single search results (PRs in an org whose
        // SSO the token isn't authorized for) leave the rest usable.
        .filter(|e| !e.iter().all(|e| hides_one_result(e, data)))
    {
        if errors
            .iter()
            .any(|e| e.get("type").and_then(Value::as_str) == Some("RATE_LIMITED"))
        {
            return Err(GithubError::RateLimited {
                until: headers.until(now),
            });
        }
        let msg = errors
            .iter()
            .map(|e| {
                e.get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown error")
            })
            .collect::<Vec<_>>()
            .join("; ");
        return Err(GithubError::Api(msg));
    }
    match v.get_mut("data") {
        Some(d) if !d.is_null() => Ok(d.take()),
        _ => Err(GithubError::Decode("response has no data".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::DEFAULT_API_URL;
    use crate::run::Fake;

    fn data_from_body(
        status: u16,
        headers: &RateHeaders,
        body: &str,
    ) -> Result<Value, GithubError> {
        data_from_response(status, headers, body, now())
    }

    fn env(gh: Option<&str>, github: Option<&str>) -> Vec<(&'static str, Option<String>)> {
        vec![
            ("GH_TOKEN", gh.map(String::from)),
            ("GITHUB_TOKEN", github.map(String::from)),
        ]
    }

    fn value(t: Result<Token, GithubError>) -> String {
        t.unwrap().value
    }

    #[test]
    fn token_precedence() {
        assert_eq!(
            value(token_from(env(Some("a"), Some("b")), || Some("c".into()))),
            "a"
        );
        assert_eq!(
            value(token_from(env(None, Some("b")), || Some("c".into()))),
            "b"
        );
        assert_eq!(
            value(token_from(env(None, None), || Some("c\n".into()))),
            "c"
        );
        assert_eq!(
            value(token_from(env(Some(""), None), || Some("c".into()))),
            "c"
        );
        assert!(matches!(
            token_from(env(None, None), || None),
            Err(GithubError::NoToken(_))
        ));
        assert!(matches!(
            token_from(env(None, None), || Some("  \n".into())),
            Err(GithubError::NoToken(_))
        ));
    }

    #[test]
    fn token_remembers_where_it_came_from() {
        assert_eq!(
            token_from(env(None, Some("b")), || None).unwrap().source,
            "GITHUB_TOKEN"
        );
        assert_eq!(
            token_from(env(None, None), || Some("c".into()))
                .unwrap()
                .source,
            "`gh auth token`"
        );
    }

    #[test]
    fn rejected_env_token_says_where_it_came_from_and_what_to_do() {
        let e = GithubError::Unauthorized {
            from: Some("GH_TOKEN".into()),
        };
        assert_eq!(
            e.to_string(),
            "GitHub rejected the token from GH_TOKEN (HTTP 401); unset it to use `gh auth token` instead"
        );
        let e = GithubError::Unauthorized {
            from: Some("`gh auth token`".into()),
        };
        assert_eq!(
            e.to_string(),
            "GitHub rejected the token from `gh auth token` (HTTP 401); try `gh auth login`"
        );
    }

    fn token_file(name: &str, contents: &str, mode: u32) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("prstat-token-{name}-{}", std::process::id()));
        std::fs::write(&path, contents).unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(mode))
            .unwrap();
        path
    }

    fn no_token_text(r: Result<Token, GithubError>) -> String {
        match r {
            Err(GithubError::NoToken(t)) => t,
            other => panic!("expected NoToken, got {other:?}"),
        }
    }

    #[test]
    fn token_file_is_read_and_trimmed() {
        let path = token_file("read", "ghp_file\n", 0o600);
        let t = configured_token(&TokenSource::File(path.clone()), &Fake::default()).unwrap();
        assert_eq!(t.value, "ghp_file");
        assert_eq!(t.source, format!("token_file {}", path.display()));
    }

    #[test]
    fn missing_token_file_says_which() {
        let path = std::path::PathBuf::from("/nonexistent/prstat-token");
        let text = no_token_text(configured_token(&TokenSource::File(path), &Fake::default()));
        assert!(
            text.starts_with("could not read token_file /nonexistent/prstat-token: "),
            "{text}"
        );
    }

    #[test]
    fn empty_token_file_is_an_error() {
        let path = token_file("empty", " \n", 0o600);
        let text = no_token_text(configured_token(
            &TokenSource::File(path.clone()),
            &Fake::default(),
        ));
        assert_eq!(text, format!("token_file {} is empty", path.display()));
    }

    #[cfg(unix)]
    #[test]
    fn token_file_readable_by_others_warns() {
        let open = token_file("open", "t", 0o644);
        let warning = token_file_warning(&open).unwrap();
        assert_eq!(
            warning,
            format!(
                "token_file {} can be read by other users; run `chmod 600` on it",
                open.display()
            )
        );
        assert_eq!(token_file_warning(&token_file("private", "t", 0o600)), None);
        assert_eq!(
            token_file_warning(&token_file("readonly", "t", 0o400)),
            None
        );
    }

    #[test]
    fn token_command_runs_in_sh() {
        let key = Fake::key("sh", &["-c", "pass show github/prstat"], None);
        let run = Fake::default().ok(&key, "ghp_cmd\n");
        let t = configured_token(
            &TokenSource::Command("pass show github/prstat".into()),
            &run,
        )
        .unwrap();
        assert_eq!(t.value, "ghp_cmd");
        assert_eq!(t.source, "token_command");
        assert_eq!(run.calls(), vec![key]);
    }

    #[test]
    fn failing_token_command_says_why() {
        let key = Fake::key("sh", &["-c", "false"], None);
        let run = Fake::default().err(&key, "no such secret");
        let text = no_token_text(configured_token(
            &TokenSource::Command("false".into()),
            &run,
        ));
        assert_eq!(text, "token_command failed: no such secret");
    }

    #[test]
    fn silent_token_command_is_an_error() {
        let key = Fake::key("sh", &["-c", "true"], None);
        let run = Fake::default().ok(&key, "\n");
        let text = no_token_text(configured_token(&TokenSource::Command("true".into()), &run));
        assert_eq!(text, "token_command printed nothing");
    }

    #[test]
    fn configured_token_wins_over_env_and_gh() {
        let path = token_file("wins", "from_file", 0o600);
        let t = resolve_token(DEFAULT_API_URL, Some(&TokenSource::File(path))).unwrap();
        assert_eq!(t.value, "from_file");
    }

    #[test]
    fn rejected_configured_token_says_what_to_do() {
        let e = GithubError::Unauthorized {
            from: Some("token_file /run/secrets/gh".into()),
        };
        assert_eq!(
            e.to_string(),
            "GitHub rejected the token from token_file /run/secrets/gh (HTTP 401); put a valid token in it"
        );
        let e = GithubError::Unauthorized {
            from: Some("token_command".into()),
        };
        assert_eq!(
            e.to_string(),
            "GitHub rejected the token from token_command (HTTP 401); make it print a valid token"
        );
    }

    #[test]
    fn token_debug_hides_the_secret() {
        let t = Token {
            value: "ghp_secret".into(),
            source: "GH_TOKEN".into(),
        };
        let shown = format!("{t:?}");
        assert!(!shown.contains("ghp_secret"), "{shown}");
        assert!(shown.contains("GH_TOKEN"));
    }

    #[test]
    fn enterprise_hints_name_the_host() {
        let t = enterprise_source(
            "ghe.example.com",
            Token {
                value: "v".into(),
                source: "`gh auth token`".into(),
            },
        );
        assert_eq!(t.source, "`gh auth token --hostname ghe.example.com`");
        let e = GithubError::Unauthorized {
            from: Some(t.source),
        };
        assert!(
            e.to_string()
                .ends_with("try `gh auth login --hostname ghe.example.com`"),
            "{e}"
        );
    }

    #[test]
    fn host_is_read_like_the_http_client_reads_it() {
        // Text before '@' is userinfo; the connection goes to the host after it.
        assert_eq!(
            token_host("https://api.github.com:443@evil.example/graphql").as_deref(),
            Some("evil.example")
        );
        assert_eq!(token_host("https://API.GitHub.com/graphql"), None);
    }

    #[test]
    fn enterprise_hosts_never_get_a_github_com_token() {
        assert_eq!(token_host("https://api.github.com/graphql"), None);
        assert_eq!(
            token_host("https://ghe.example.com/api/graphql").as_deref(),
            Some("ghe.example.com")
        );
        let (vars, args) = token_sources(Some("ghe.example.com"));
        assert_eq!(vars, ["GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN"]);
        assert_eq!(args, ["auth", "token", "--hostname", "ghe.example.com"]);
        let (vars, args) = token_sources(None);
        assert_eq!(vars, ["GH_TOKEN", "GITHUB_TOKEN"]);
        // Explicit, so GH_HOST can't make gh hand over another host's token.
        assert_eq!(args, ["auth", "token", "--hostname", "github.com"]);
    }

    #[test]
    fn errors_on_some_search_results_keep_the_rest() {
        // A PR in an org whose SSO the token isn't authorized for comes back
        // as null with an error pointing at it; the other PRs still count.
        let body = r#"{"data":{"search":{"nodes":[{"id":"a"},null]}},
            "errors":[{"type":"FORBIDDEN","path":["search","nodes",1],"message":"SAML"}]}"#;
        let d = data_from_body(200, &RateHeaders::default(), body).unwrap();
        assert_eq!(d["search"]["nodes"][0]["id"], "a");
    }

    #[test]
    fn a_failed_search_keeps_githubs_message() {
        let body = r#"{"data":{"rateLimit":{"remaining":1,"resetAt":"2030-01-01T00:00:00Z"},"search":null},
            "errors":[{"path":["search"],"message":"Something went wrong: timeout"}]}"#;
        let e = data_from_body(200, &RateHeaders::default(), body).unwrap_err();
        assert!(matches!(e, GithubError::Api(m) if m.contains("timeout")));
    }

    #[test]
    fn an_error_inside_a_returned_pr_is_not_called_hidden() {
        let body = r#"{"data":{"search":{"nodes":[{"id":"a","reviewThreads":null}]}},
            "errors":[{"path":["search","nodes",0,"reviewThreads"],"message":"boom"}]}"#;
        let e = data_from_body(200, &RateHeaders::default(), body).unwrap_err();
        assert!(matches!(e, GithubError::Api(m) if m == "boom"));
    }

    #[test]
    fn errors_elsewhere_still_fail() {
        let body = r#"{"data":{"markPullRequestReadyForReview":null},
            "errors":[{"path":["markPullRequestReadyForReview"],"message":"nope"}]}"#;
        let e = data_from_body(200, &RateHeaders::default(), body).unwrap_err();
        assert!(matches!(e, GithubError::Api(m) if m == "nope"));
    }

    #[test]
    fn body_ok() {
        assert_eq!(
            data_from_body(200, &RateHeaders::default(), r#"{"data":{"x":1}}"#).unwrap()["x"],
            1
        );
    }

    #[test]
    fn body_graphql_errors() {
        let e = data_from_body(
            200,
            &RateHeaders::default(),
            r#"{"errors":[{"message":"a"},{"message":"b"}]}"#,
        )
        .unwrap_err();
        assert!(matches!(e, GithubError::Api(m) if m == "a; b"));
    }

    #[test]
    fn body_401() {
        assert!(matches!(
            data_from_body(401, &RateHeaders::default(), "{}"),
            Err(GithubError::Unauthorized { from: None })
        ));
    }

    #[test]
    fn body_403_rate_limit_message_is_rate_limited() {
        let e = data_from_body(
            403,
            &RateHeaders::default(),
            r#"{"message":"API rate limit exceeded"}"#,
        )
        .unwrap_err();
        assert!(matches!(e, GithubError::RateLimited { until: None }));
    }

    #[test]
    fn body_403_includes_message() {
        let e = data_from_body(
            403,
            &RateHeaders::default(),
            r#"{"message":"Must have admin rights"}"#,
        )
        .unwrap_err();
        assert!(matches!(e, GithubError::Api(m) if m == "HTTP 403: Must have admin rights"));
    }

    #[test]
    fn body_garbage() {
        assert!(matches!(
            data_from_body(200, &RateHeaders::default(), "<html>"),
            Err(GithubError::Decode(_))
        ));
    }

    fn now() -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000, 0).unwrap()
    }

    #[test]
    fn graphql_rate_limited_error() {
        let h = RateHeaders {
            reset: Some(1_800_000_600),
            ..Default::default()
        };
        let body = r#"{"errors":[{"type":"RATE_LIMITED","message":"API rate limit exceeded"}]}"#;
        let e = data_from_response(200, &h, body, now()).unwrap_err();
        assert!(
            matches!(e, GithubError::RateLimited { until: Some(t) } if t.timestamp() == 1_800_000_600)
        );
    }

    #[test]
    fn secondary_limit_uses_retry_after() {
        let h = RateHeaders {
            retry_after: Some(60),
            ..Default::default()
        };
        let body = r#"{"message":"You have exceeded a secondary rate limit"}"#;
        let e = data_from_response(403, &h, body, now()).unwrap_err();
        assert!(
            matches!(e, GithubError::RateLimited { until: Some(t) } if t.timestamp() == 1_800_000_060)
        );
    }

    #[test]
    fn exhausted_primary_limit_uses_reset() {
        let h = RateHeaders {
            remaining: Some(0),
            reset: Some(1_800_000_900),
            ..Default::default()
        };
        let e = data_from_response(403, &h, "{}", now()).unwrap_err();
        assert!(
            matches!(e, GithubError::RateLimited { until: Some(t) } if t.timestamp() == 1_800_000_900)
        );
    }

    #[test]
    fn status_429_is_rate_limited_even_without_headers() {
        let e = data_from_response(429, &RateHeaders::default(), "{}", now()).unwrap_err();
        assert!(matches!(e, GithubError::RateLimited { until: None }));
    }

    #[test]
    fn plain_403_is_not_rate_limited() {
        let body = r#"{"message":"Resource not accessible by integration"}"#;
        let e = data_from_response(403, &RateHeaders::default(), body, now()).unwrap_err();
        assert!(matches!(e, GithubError::Api(_)));
    }

    #[test]
    fn body_500_non_json() {
        assert!(
            matches!(data_from_body(502, &RateHeaders::default(), "<html>bad gateway"), Err(GithubError::Api(m)) if m.contains("502"))
        );
    }
}
