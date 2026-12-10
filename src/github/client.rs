//! The GraphQL transport and token lookup.

use chrono::{DateTime, Local, TimeDelta, Utc};
use serde_json::{Value, json};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

#[derive(Debug, thiserror::Error)]
pub enum GithubError {
    #[error("no GitHub token: set GH_TOKEN or GITHUB_TOKEN, or log in with `gh auth login`")]
    NoToken,
    #[error("GitHub rejected the token (HTTP 401)")]
    Unauthorized,
    #[error("rate limited by GitHub{}", until_text(.until))]
    RateLimited { until: Option<DateTime<Utc>> },
    #[error("network error: {0}")]
    Network(String),
    #[error("GitHub API error: {0}")]
    Api(String),
    #[error("unexpected response: {0}")]
    Decode(String),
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

/// The first non-empty token from `GH_TOKEN`, `GITHUB_TOKEN`, then `gh auth token`.
pub fn token_from(
    gh_token: Option<String>,
    github_token: Option<String>,
    gh_cli: impl FnOnce() -> Option<String>,
) -> Result<String, GithubError> {
    let clean = |t: Option<String>| t.map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
    clean(gh_token)
        .or_else(|| clean(github_token))
        .or_else(|| clean(gh_cli()))
        .ok_or(GithubError::NoToken)
}

pub fn resolve_token() -> Result<String, GithubError> {
    token_from(
        std::env::var("GH_TOKEN").ok(),
        std::env::var("GITHUB_TOKEN").ok(),
        || {
            let out = Command::new("gh")
                .args(["auth", "token"])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
                .ok()?;
            out.status
                .success()
                .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
        },
    )
}

/// Something that can run a GraphQL query. A trait so fetch and actions can
/// be tested against scripted responses.
pub trait Graphql {
    /// Runs `query` and returns the response's `data` object.
    fn graphql(&self, query: &str, variables: Value) -> Result<Value, GithubError>;
}

pub struct Client {
    api_url: String,
    token: String,
    agent: ureq::Agent,
}

impl Client {
    pub fn new(api_url: &str, token: String) -> Client {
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
            .header("Authorization", &format!("bearer {}", self.token))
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
            .read_to_string()
            .map_err(|e| GithubError::Network(e.to_string()))?;
        data_from_response(status, &headers, &body, Utc::now())
    }
}

/// [`data_from_response`] at the current time.
pub fn data_from_body(
    status: u16,
    headers: &RateHeaders,
    body: &str,
) -> Result<Value, GithubError> {
    data_from_response(status, headers, body, Utc::now())
}

/// Turns an HTTP response into the `data` object or an error.
pub fn data_from_response(
    status: u16,
    headers: &RateHeaders,
    body: &str,
    now: DateTime<Utc>,
) -> Result<Value, GithubError> {
    if status == 401 {
        return Err(GithubError::Unauthorized);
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
    if let Some(errors) = v
        .get("errors")
        .and_then(Value::as_array)
        .filter(|e| !e.is_empty())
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

    #[test]
    fn token_precedence() {
        assert_eq!(
            token_from(Some("a".into()), Some("b".into()), || Some("c".into())).unwrap(),
            "a"
        );
        assert_eq!(
            token_from(None, Some("b".into()), || Some("c".into())).unwrap(),
            "b"
        );
        assert_eq!(token_from(None, None, || Some("c\n".into())).unwrap(), "c");
        assert_eq!(
            token_from(Some("".into()), None, || Some("c".into())).unwrap(),
            "c"
        );
        assert!(matches!(
            token_from(None, None, || None),
            Err(GithubError::NoToken)
        ));
        assert!(matches!(
            token_from(None, None, || Some("  \n".into())),
            Err(GithubError::NoToken)
        ));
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
            Err(GithubError::Unauthorized)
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
