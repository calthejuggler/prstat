//! Configuration: parsing `config.toml` and finding it on disk.
//!
//! The file is only ever read. Under Nix it is a read-only store path.

use serde::Deserialize;
use std::io;
use std::path::{Path, PathBuf};

/// Lower bound on automatic refresh, to stay clear of GitHub's secondary rate limits.
pub const MIN_REFRESH_SECONDS: u64 = 30;

pub const DEFAULT_API_URL: &str = "https://api.github.com/graphql";

/// Printed alongside config errors so a first-time user has something to copy.
pub const EXAMPLE: &str = r#"Example:

    repos = ["your-org/your-repo", "your-org/*"]

    # Optional: a bot reviewer that reviews before humans do.
    [bot]
    login = "my-review-bot"
    name = "bot"
    status_marker = "<!-- my-review-bot:review-status -->"
    status_submitted = "Review submitted"
    question_marker = "<!-- my-review-bot:question"

    [reviewers]
    ignore = ["coderabbitai", "github-actions"]
"#;

/// Everything prstat reads from `config.toml`, with defaults filled in.
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    /// Where to look. Empty means every repository the user can see.
    pub repos: Vec<RepoSpec>,
    pub refresh_seconds: u64,
    pub api_url: String,
    pub bot: Option<BotConfig>,
    pub ignore_reviewers: Vec<String>,
}

impl Default for Config {
    /// What prstat uses with no config file: all your open PRs, no bot.
    fn default() -> Config {
        Config {
            repos: Vec::new(),
            refresh_seconds: 60,
            api_url: DEFAULT_API_URL.to_string(),
            bot: None,
            ignore_reviewers: Vec::new(),
        }
    }
}

/// One entry of `repos`: `owner/name`, or `owner/*` for every repo of an owner.
#[derive(Debug, Clone, PartialEq)]
pub enum RepoSpec {
    Repo { owner: String, name: String },
    Owner(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct BotConfig {
    pub login: String,
    pub name: String,
    pub status_marker: Option<String>,
    pub status_submitted: Option<String>,
    pub question_marker: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("config file not found: {}\n\n{EXAMPLE}", .tried.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", "))]
    NotFound { tried: Vec<PathBuf> },
    // The IO error is the source, which error reports print on their own line.
    #[error("could not read {}", .path.display())]
    Read { path: PathBuf, source: io::Error },
    #[error("invalid config {}: {message}\n\n{EXAMPLE}", .path.display())]
    Invalid { path: PathBuf, message: String },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    repos: Option<Vec<String>>,
    refresh_seconds: Option<u64>,
    api_url: Option<String>,
    bot: Option<RawBot>,
    reviewers: Option<RawReviewers>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawBot {
    login: String,
    name: Option<String>,
    status_marker: Option<String>,
    status_submitted: Option<String>,
    question_marker: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawReviewers {
    #[serde(default)]
    ignore: Vec<String>,
}

fn is_name(s: &str) -> bool {
    !s.is_empty() && !s.contains('/') && !s.contains('*') && !s.chars().any(char::is_whitespace)
}

fn parse_repo(s: &str) -> Result<RepoSpec, String> {
    let bad = || format!("repo {s:?} must look like \"owner/name\" or \"owner/*\"");
    let (owner, name) = s.split_once('/').ok_or_else(bad)?;
    if !is_name(owner) {
        return Err(bad());
    }
    if name == "*" {
        Ok(RepoSpec::Owner(owner.to_string()))
    } else if is_name(name) {
        Ok(RepoSpec::Repo {
            owner: owner.to_string(),
            name: name.to_string(),
        })
    } else {
        Err(bad())
    }
}

/// The token goes to this URL, so it must be https with a plain host: no
/// `user@` part, which could make the URL look like one host and reach another.
fn check_api_url(url: &str) -> Result<(), String> {
    let uri: ureq::http::Uri = url
        .parse()
        .map_err(|_| format!("`api_url` is not a valid URL: {url:?}"))?;
    let authority = uri.authority().map(|a| a.as_str()).unwrap_or_default();
    if uri.scheme_str() != Some("https") || uri.host().is_none_or(str::is_empty) {
        return Err(format!(
            "`api_url` must be an https:// URL, so the token isn't sent in the clear (got {url:?})"
        ));
    }
    if authority.contains('@') {
        return Err(format!(
            "`api_url` must not contain a user@ part (got {url:?})"
        ));
    }
    Ok(())
}

impl Config {
    /// Parses and checks a config file's contents. The error is a sentence
    /// for the user.
    pub fn from_toml(s: &str) -> Result<Config, String> {
        let raw: RawConfig = toml::from_str(s).map_err(|e| e.to_string())?;
        let repos = raw.repos.unwrap_or_default();
        let repos = repos
            .iter()
            .map(|r| parse_repo(r))
            .collect::<Result<Vec<_>, _>>()?;
        let refresh_seconds = raw.refresh_seconds.unwrap_or(60);
        if refresh_seconds < MIN_REFRESH_SECONDS {
            return Err(format!(
                "`refresh_seconds` must be at least {MIN_REFRESH_SECONDS}, to stay clear of GitHub's rate limits"
            ));
        }
        if let Some(b) = &raw.bot {
            let fields = [
                ("login", Some(&b.login)),
                ("name", b.name.as_ref()),
                ("status_marker", b.status_marker.as_ref()),
                ("status_submitted", b.status_submitted.as_ref()),
                ("question_marker", b.question_marker.as_ref()),
            ];
            // An empty marker would match every comment.
            if let Some((key, _)) = fields
                .iter()
                .find(|(_, v)| v.is_some_and(|v| v.trim().is_empty()))
            {
                return Err(format!("[bot] `{key}` is empty"));
            }
            if b.status_submitted.is_some() && b.status_marker.is_none() {
                return Err(
                    "[bot] has `status_submitted` but no `status_marker`: set the text that marks the bot's status comment"
                        .into(),
                );
            }
        }
        if let Some(b) = &raw.bot
            && b.status_marker.is_some()
            && b.status_submitted.is_none()
        {
            return Err(
                "[bot] has `status_marker` but no `status_submitted`: set the headline text that means the review is complete"
                    .into(),
            );
        }
        if let Some(url) = &raw.api_url {
            check_api_url(url)?;
        }
        let bot = raw.bot.map(|b| BotConfig {
            name: b.name.unwrap_or_else(|| b.login.clone()),
            login: b.login,
            status_marker: b.status_marker,
            status_submitted: b.status_submitted,
            question_marker: b.question_marker,
        });
        Ok(Config {
            repos,
            refresh_seconds,
            api_url: raw.api_url.unwrap_or_else(|| DEFAULT_API_URL.to_string()),
            bot,
            ignore_reviewers: raw.reviewers.map(|r| r.ignore).unwrap_or_default(),
        })
    }

    /// Load from the first existing candidate path, or use the defaults when
    /// there is no config file. Never creates a file.
    pub fn load(cli_path: Option<&Path>) -> Result<Config, ConfigError> {
        let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let explicit_env = env("PRSTAT_CONFIG");
        let tried = candidate_paths(
            cli_path,
            explicit_env.as_deref(),
            env("XDG_CONFIG_HOME").as_deref(),
            env("HOME").as_deref(),
        );
        load_from(&tried, cli_path.is_some() || explicit_env.is_some())
    }
}

/// Reads the first of `candidates` that exists. If none does, that is an
/// error only when the user named the file (`explicit`); otherwise the
/// defaults apply.
pub fn load_from(candidates: &[PathBuf], explicit: bool) -> Result<Config, ConfigError> {
    let Some(path) = candidates.iter().find(|p| p.exists()) else {
        return if explicit {
            Err(ConfigError::NotFound {
                tried: candidates.to_vec(),
            })
        } else {
            Ok(Config::default())
        };
    };
    let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
        path: path.clone(),
        source,
    })?;
    Config::from_toml(&text).map_err(|message| ConfigError::Invalid {
        path: path.clone(),
        message,
    })
}

/// Where to look for the config, in order. An explicit `--config` or
/// `$PRSTAT_CONFIG` is the only candidate when given.
pub fn candidate_paths(
    cli: Option<&Path>,
    env_prstat_config: Option<&str>,
    xdg_config_home: Option<&str>,
    home: Option<&str>,
) -> Vec<PathBuf> {
    if let Some(p) = cli {
        return vec![p.to_path_buf()];
    }
    if let Some(p) = env_prstat_config {
        return vec![PathBuf::from(p)];
    }
    let mut out = Vec::new();
    if let Some(x) = xdg_config_home {
        out.push(Path::new(x).join("prstat/config.toml"));
    }
    if let Some(h) = home {
        let p = Path::new(h).join(".config/prstat/config.toml");
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    const FULL: &str = r#"
repos = ["acme/api", "some-org/*"]
refresh_seconds = 30
[bot]
login = "review-bot"
name = "review-bot"
status_marker = "<!-- review-bot:review-status -->"
status_submitted = "Review submitted"
question_marker = "<!-- review-bot:question"
[reviewers]
ignore = ["coderabbitai"]
"#;

    #[test]
    fn read_error_names_the_file_once() {
        let e = ConfigError::Read {
            path: "/x/config.toml".into(),
            source: io::Error::other("boom"),
        };
        assert_eq!(e.to_string(), "could not read /x/config.toml");
        assert_eq!(std::error::Error::source(&e).unwrap().to_string(), "boom");
    }

    #[test]
    fn bot_strings_must_not_be_empty() {
        for (key, toml) in [
            ("login", "[bot]\nlogin = \"\""),
            (
                "question_marker",
                "[bot]\nlogin = \"b\"\nquestion_marker = \"\"",
            ),
            (
                "status_marker",
                "[bot]\nlogin = \"b\"\nstatus_marker = \"  \"\nstatus_submitted = \"x\"",
            ),
            (
                "status_submitted",
                "[bot]\nlogin = \"b\"\nstatus_marker = \"m\"\nstatus_submitted = \"\"",
            ),
        ] {
            let e = Config::from_toml(toml).unwrap_err();
            assert!(e.contains(key), "{key}: {e}");
        }
    }

    #[test]
    fn status_submitted_needs_status_marker() {
        let e = Config::from_toml("[bot]\nlogin = \"b\"\nstatus_submitted = \"x\"").unwrap_err();
        assert!(e.contains("status_marker"), "{e}");
    }

    #[test]
    fn api_url_rejects_userinfo_and_garbage() {
        for url in [
            "https://api.github.com:443@evil.example/graphql",
            "https://user@ghe.example.com/api/graphql",
            "https://",
        ] {
            let toml = format!("api_url = {url:?}");
            assert!(Config::from_toml(&toml).is_err(), "{url} accepted");
        }
    }

    #[test]
    fn api_url_must_be_https() {
        let e = Config::from_toml(r#"api_url = "http://ghe.example.com/api/graphql""#).unwrap_err();
        assert!(e.contains("https"), "{e}");
        assert!(Config::from_toml(r#"api_url = "https://ghe.example.com/api/graphql""#).is_ok());
    }

    #[test]
    fn parses_full() {
        let c = Config::from_toml(FULL).unwrap();
        assert_eq!(
            c.repos,
            vec![
                RepoSpec::Repo {
                    owner: "acme".into(),
                    name: "api".into()
                },
                RepoSpec::Owner("some-org".into())
            ]
        );
        assert_eq!(c.refresh_seconds, 30);
        assert_eq!(c.bot.as_ref().unwrap().name, "review-bot");
        assert_eq!(c.ignore_reviewers, vec!["coderabbitai"]);
    }

    #[test]
    fn defaults() {
        let c = Config::from_toml(r#"repos = ["a/b"]"#).unwrap();
        assert_eq!(c.refresh_seconds, 60);
        assert_eq!(c.api_url, "https://api.github.com/graphql");
        assert!(c.bot.is_none());
    }

    #[test]
    fn bot_name_defaults_to_login() {
        let c = Config::from_toml("repos=[\"a/b\"]\n[bot]\nlogin=\"x\"").unwrap();
        assert_eq!(c.bot.unwrap().name, "x");
    }

    #[test]
    fn rejects_unknown_keys() {
        assert!(Config::from_toml("repos=[\"a/b\"]\nrepo=1").is_err());
    }

    #[test]
    fn rejects_unknown_bot_keys() {
        assert!(Config::from_toml("repos=[\"a/b\"]\n[bot]\nlogin=\"x\"\nnmae=\"y\"").is_err());
    }

    #[test]
    fn missing_or_empty_repos_means_everywhere() {
        assert_eq!(Config::from_toml("").unwrap().repos, vec![]);
        assert_eq!(Config::from_toml("repos=[]").unwrap().repos, vec![]);
        assert_eq!(Config::from_toml("").unwrap(), Config::default());
    }

    #[test]
    fn defaults_without_a_file() {
        let c = Config::default();
        assert!(c.repos.is_empty());
        assert!(c.bot.is_none());
        assert_eq!(c.refresh_seconds, 60);
        assert_eq!(c.api_url, DEFAULT_API_URL);
    }

    #[test]
    fn no_file_at_default_paths_uses_defaults() {
        let missing = vec![PathBuf::from("/nonexistent/prstat/config.toml")];
        assert_eq!(load_from(&missing, false).unwrap(), Config::default());
    }

    #[test]
    fn missing_explicit_path_is_an_error() {
        let missing = vec![PathBuf::from("/nonexistent/prstat/config.toml")];
        assert!(matches!(
            load_from(&missing, true),
            Err(ConfigError::NotFound { .. })
        ));
    }

    #[test]
    fn rejects_malformed_repo() {
        for bad in ["api", "a/b/c", "/b", "a/", "*/*"] {
            assert!(
                Config::from_toml(&format!("repos=[\"{bad}\"]")).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn rejects_refresh_below_30() {
        assert!(Config::from_toml("repos=[\"a/b\"]\nrefresh_seconds=0").is_err());
        assert!(Config::from_toml("repos=[\"a/b\"]\nrefresh_seconds=29").is_err());
        assert_eq!(
            Config::from_toml("repos=[\"a/b\"]\nrefresh_seconds=30")
                .unwrap()
                .refresh_seconds,
            30
        );
    }

    #[test]
    fn status_marker_requires_status_submitted() {
        let e =
            Config::from_toml("repos=[\"a/b\"]\n[bot]\nlogin=\"x\"\nstatus_marker=\"<!-- m -->\"")
                .unwrap_err();
        assert!(e.contains("status_submitted"), "{e}");
        assert!(Config::from_toml("repos=[\"a/b\"]\n[bot]\nlogin=\"x\"").is_ok());
    }

    #[test]
    fn path_order() {
        let p = candidate_paths(
            Some(Path::new("/x.toml")),
            Some("/env.toml"),
            Some("/xdg"),
            Some("/home/u"),
        );
        assert_eq!(p, vec![PathBuf::from("/x.toml")]);
        let p = candidate_paths(None, Some("/env.toml"), Some("/xdg"), Some("/home/u"));
        assert_eq!(p, vec![PathBuf::from("/env.toml")]);
        let p = candidate_paths(None, None, Some("/xdg"), Some("/home/u"));
        assert_eq!(
            p,
            vec![
                PathBuf::from("/xdg/prstat/config.toml"),
                PathBuf::from("/home/u/.config/prstat/config.toml")
            ]
        );
    }
}
