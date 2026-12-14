//! Configuration: parsing `config.toml` and finding it on disk.
//!
//! The file is only ever read. Under Nix it is a read-only store path.

use serde::Deserialize;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

/// Lower bound on automatic refresh, to stay clear of GitHub's secondary rate limits.
pub const MIN_REFRESH_SECONDS: u64 = 30;

pub const DEFAULT_API_URL: &str = "https://api.github.com/graphql";

/// Printed alongside config errors so a first-time user has something to copy.
pub const EXAMPLE: &str = r#"Example:

    repos = ["my-org/my-repo", "my-org/*"]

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
    /// A thread whose latest comment is the PR author's counts as resolved.
    pub author_reply_resolves: bool,
    pub local: LocalConfig,
    pub hooks: HooksConfig,
    pub commands: Vec<CommandConfig>,
    /// How the selected card shows a title too long to fit.
    pub title_scroll: TitleScroll,
    pub token: Option<TokenSource>,
    /// Things in the file that still work but should change.
    pub warnings: Vec<String>,
}

/// `title_scroll`: how the selected card shows a title too long to fit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TitleScroll {
    /// Scroll to the end, pause, and start over.
    #[default]
    Restart,
    /// Loop continuously.
    Wrap,
    /// Cut it off with `…`.
    Off,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TokenSource {
    File(PathBuf),
    Command(String),
}

/// `[hooks]`: commands run with `sh -c` for a PR.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HooksConfig {
    /// Run on `a`.
    pub attach: Option<String>,
    /// Run every few seconds; prints markers for the cards.
    pub status: Option<String>,
}

pub const BUILTIN_KEYS: &[char] = &[
    'h', 'j', 'k', 'l', 'g', 'G', 'o', 'y', 'r', 'R', 'a', '?', 'q',
];

#[derive(Debug, Clone, PartialEq)]
pub struct CommandConfig {
    pub key: char,
    pub name: String,
    pub run: String,
    pub choices: Vec<ChoiceConfig>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChoiceConfig {
    pub name: String,
    pub count: u8,
    pub description: Option<String>,
    pub enabled: bool,
}

/// `[local]`: where your clones live, for hooks.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LocalConfig {
    /// `owner/name` (lowercased) to the main clone's path, `~` expanded.
    pub repos: BTreeMap<String, PathBuf>,
}

impl LocalConfig {
    /// The main clone of `repo` (`owner/name`, any case), if configured.
    pub fn repo_path(&self, repo: &str) -> Option<&Path> {
        self.repos.get(&repo.to_lowercase()).map(PathBuf::as_path)
    }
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
            author_reply_resolves: false,
            local: LocalConfig::default(),
            hooks: HooksConfig::default(),
            commands: Vec::new(),
            title_scroll: TitleScroll::default(),
            token: None,
            warnings: Vec::new(),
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
    local: Option<RawLocal>,
    hooks: Option<RawHooks>,
    commands: Option<Vec<RawCommand>>,
    title_scroll: Option<TitleScroll>,
    token_file: Option<String>,
    token_command: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawHooks {
    attach: Option<String>,
    status: Option<String>,
}

fn parse_hooks(raw: Option<RawHooks>) -> Result<HooksConfig, String> {
    let Some(raw) = raw else {
        return Ok(HooksConfig::default());
    };
    for (key, value) in [("attach", &raw.attach), ("status", &raw.status)] {
        if value.as_ref().is_some_and(|v| v.trim().is_empty()) {
            return Err(format!("[hooks] `{key}` is empty"));
        }
    }
    Ok(HooksConfig {
        attach: raw.attach,
        status: raw.status,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCommand {
    key: String,
    name: String,
    run: String,
    #[serde(default)]
    choices: Vec<RawChoice>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawChoice {
    name: String,
    count: Option<i64>,
    description: Option<String>,
    enabled: Option<bool>,
}

fn parse_choices(command: &str, raw: Vec<RawChoice>) -> Result<Vec<ChoiceConfig>, String> {
    let mut choices: Vec<ChoiceConfig> = Vec::new();
    for c in raw {
        if c.name.trim().is_empty() {
            return Err(format!(
                "[[commands]] {command:?}: a choice's name is empty"
            ));
        }
        let broken = |t: &str| t.contains(['\t', '\n', '\r']);
        if broken(&c.name) {
            return Err(format!(
                "[[commands]] {command:?}: choice {:?} name has a tab or newline",
                c.name
            ));
        }
        if c.description.as_deref().is_some_and(broken) {
            return Err(format!(
                "[[commands]] {command:?}: choice {:?} description has a tab or newline",
                c.name
            ));
        }
        if choices.iter().any(|seen| seen.name == c.name) {
            return Err(format!(
                "[[commands]] {command:?}: choice {:?} appears twice",
                c.name
            ));
        }
        let count = match c.count {
            None => 1,
            Some(n) => u8::try_from(n)
                .ok()
                .filter(|n| (1..=99).contains(n))
                .ok_or_else(|| {
                    format!(
                        "[[commands]] {command:?}: choice {:?} count must be 1-99",
                        c.name
                    )
                })?,
        };
        choices.push(ChoiceConfig {
            name: c.name,
            count,
            description: c.description,
            enabled: c.enabled.unwrap_or(true),
        });
    }
    Ok(choices)
}

fn parse_commands(raw: Option<Vec<RawCommand>>) -> Result<Vec<CommandConfig>, String> {
    let mut commands: Vec<CommandConfig> = Vec::new();
    for c in raw.unwrap_or_default() {
        if c.name.trim().is_empty() {
            return Err("[[commands]] name is empty".into());
        }
        let mut chars = c.key.chars();
        let key = match (chars.next(), chars.next()) {
            (Some(k), None) => k,
            _ => {
                return Err(format!(
                    "[[commands]] {:?}: key must be one character",
                    c.name
                ));
            }
        };
        if BUILTIN_KEYS.contains(&key) {
            return Err(format!(
                "[[commands]] {:?}: key {:?} is a built-in key",
                c.name, c.key
            ));
        }
        if let Some(other) = commands.iter().find(|o| o.key == key) {
            return Err(format!(
                "[[commands]] {:?}: key {:?} is already used by {:?}",
                c.name, c.key, other.name
            ));
        }
        if c.run.trim().is_empty() {
            return Err(format!("[[commands]] {:?}: run is empty", c.name));
        }
        let choices = parse_choices(&c.name, c.choices)?;
        commands.push(CommandConfig {
            key,
            name: c.name,
            run: c.run,
            choices,
        });
    }
    Ok(commands)
}

fn parse_token(
    file: Option<String>,
    command: Option<String>,
    home: Option<&str>,
) -> Result<Option<TokenSource>, String> {
    for (key, value) in [("token_file", &file), ("token_command", &command)] {
        if value.as_ref().is_some_and(|v| v.trim().is_empty()) {
            return Err(format!("`{key}` is empty"));
        }
    }
    match (file, command) {
        (Some(_), Some(_)) => Err("set only one of `token_file` and `token_command`".into()),
        (Some(f), None) => Ok(Some(TokenSource::File(expand_home(&f, home)))),
        (None, Some(c)) => Ok(Some(TokenSource::Command(c))),
        (None, None) => Ok(None),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLocal {
    #[serde(default)]
    repos: BTreeMap<String, String>,
    command: Option<String>,
    worktree_dir: Option<String>,
    session_name: Option<String>,
    start: Option<String>,
}

fn expand_home(path: &str, home: Option<&str>) -> PathBuf {
    match (path.strip_prefix('~'), home) {
        (Some(rest), Some(h)) if rest.is_empty() || rest.starts_with('/') => {
            PathBuf::from(format!("{h}{rest}"))
        }
        _ => PathBuf::from(path),
    }
}

/// `[local]`, and a warning for each retired key it still sets.
fn parse_local(
    raw: Option<RawLocal>,
    home: Option<&str>,
) -> Result<(LocalConfig, Vec<String>), String> {
    let Some(raw) = raw else {
        return Ok((LocalConfig::default(), Vec::new()));
    };
    let mut repos = BTreeMap::new();
    for (repo, path) in raw.repos {
        match parse_repo(&repo) {
            Ok(RepoSpec::Repo { .. }) => {}
            _ => {
                return Err(format!(
                    "[local.repos] key {repo:?} must look like \"owner/name\""
                ));
            }
        }
        repos.insert(repo.to_lowercase(), expand_home(&path, home));
    }
    // Retired in 0.2.0, when sessions moved to hooks and prstat-tmux. Still
    // accepted so an older config keeps loading.
    let mut warnings = Vec::new();
    for (key, set, flag) in [
        ("command", raw.command.is_some(), "--command"),
        ("worktree_dir", raw.worktree_dir.is_some(), "--worktree-dir"),
        ("session_name", raw.session_name.is_some(), "--session-name"),
    ] {
        if set {
            warnings.push(format!(
                "[local] `{key}` is no longer used; pass it to prstat-tmux as {flag}"
            ));
        }
    }
    if raw.start.is_some() {
        warnings.push("[local] `start` is no longer used; set [hooks] attach instead".into());
    }
    Ok((LocalConfig { repos }, warnings))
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
    #[serde(default)]
    author_reply_resolves: bool,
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
        let home = std::env::var("HOME").ok().filter(|h| !h.is_empty());
        Config::from_toml_with_home(s, home.as_deref())
    }

    /// [`Config::from_toml`] with `~` in paths meaning `home`.
    pub fn from_toml_with_home(s: &str, home: Option<&str>) -> Result<Config, String> {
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
        let (local, warnings) = parse_local(raw.local, home)?;
        let hooks = parse_hooks(raw.hooks)?;
        let commands = parse_commands(raw.commands)?;
        let token = parse_token(raw.token_file, raw.token_command, home)?;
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
            author_reply_resolves: raw
                .reviewers
                .as_ref()
                .is_some_and(|r| r.author_reply_resolves),
            ignore_reviewers: raw.reviewers.map(|r| r.ignore).unwrap_or_default(),
            local,
            hooks,
            commands,
            title_scroll: raw.title_scroll.unwrap_or_default(),
            token,
            warnings,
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

    #[test]
    fn retired_local_keys_load_with_a_warning() {
        let c = Config::from_toml(
            "[local]\ncommand = \"x\"\nworktree_dir = \"y\"\nsession_name = \"z\"\nstart = \"s\"",
        )
        .unwrap();
        assert_eq!(
            c.warnings,
            vec![
                "[local] `command` is no longer used; pass it to prstat-tmux as --command",
                "[local] `worktree_dir` is no longer used; pass it to prstat-tmux as --worktree-dir",
                "[local] `session_name` is no longer used; pass it to prstat-tmux as --session-name",
                "[local] `start` is no longer used; set [hooks] attach instead",
            ]
        );
        assert!(Config::from_toml("").unwrap().warnings.is_empty());
    }

    #[test]
    fn hooks_parse() {
        let c = Config::from_toml("[hooks]\nattach = \"a\"\nstatus = \"s\"").unwrap();
        assert_eq!(c.hooks.attach.as_deref(), Some("a"));
        assert_eq!(c.hooks.status.as_deref(), Some("s"));
        assert_eq!(Config::from_toml("").unwrap().hooks, HooksConfig::default());
    }

    #[test]
    fn commands_parse() {
        let c = Config::from_toml(
            "[[commands]]\nkey = \"v\"\nname = \"Checklist\"\nrun = \"x\"\n\
             [[commands.choices]]\nname = \"code\"\ncount = 2\ndescription = \"Lint\"\n\
             [[commands.choices]]\nname = \"perf\"\nenabled = false\n",
        )
        .unwrap();
        assert_eq!(
            c.commands,
            vec![CommandConfig {
                key: 'v',
                name: "Checklist".into(),
                run: "x".into(),
                choices: vec![
                    ChoiceConfig {
                        name: "code".into(),
                        count: 2,
                        description: Some("Lint".into()),
                        enabled: true,
                    },
                    ChoiceConfig {
                        name: "perf".into(),
                        count: 1,
                        description: None,
                        enabled: false,
                    },
                ],
            }]
        );
        assert!(Config::from_toml("").unwrap().commands.is_empty());
    }

    fn command_err(body: &str) -> String {
        Config::from_toml(body).unwrap_err()
    }

    #[test]
    fn command_key_rules() {
        let with =
            |key: &str| format!("[[commands]]\nkey = \"{key}\"\nname = \"Loop\"\nrun = \"x\"");
        assert!(Config::from_toml(&with("A")).is_ok());
        assert!(Config::from_toml(&with("é")).is_ok());
        assert_eq!(
            command_err(&with("a")),
            "[[commands]] \"Loop\": key \"a\" is a built-in key"
        );
        assert_eq!(
            command_err(&with("ab")),
            "[[commands]] \"Loop\": key must be one character"
        );
        assert_eq!(
            command_err(&with("")),
            "[[commands]] \"Loop\": key must be one character"
        );
        let dup = format!(
            "{}\n[[commands]]\nkey = \"v\"\nname = \"Other\"\nrun = \"y\"",
            with("v")
        );
        assert_eq!(
            command_err(&dup),
            "[[commands]] \"Other\": key \"v\" is already used by \"Loop\""
        );
    }

    #[test]
    fn command_field_rules() {
        let head = "[[commands]]\nkey = \"v\"\n";
        assert_eq!(
            command_err(&format!("{head}name = \" \"\nrun = \"x\"")),
            "[[commands]] name is empty"
        );
        assert_eq!(
            command_err(&format!("{head}name = \"N\"\nrun = \" \"")),
            "[[commands]] \"N\": run is empty"
        );
        let base = format!("{head}name = \"N\"\nrun = \"x\"\n");
        assert_eq!(
            command_err(&format!("{base}[[commands.choices]]\nname = \"\"")),
            "[[commands]] \"N\": a choice's name is empty"
        );
        assert_eq!(
            command_err(&format!(
                "{base}[[commands.choices]]\nname = \"c\"\n[[commands.choices]]\nname = \"c\""
            )),
            "[[commands]] \"N\": choice \"c\" appears twice"
        );
        for count in ["0", "100", "-1"] {
            assert_eq!(
                command_err(&format!(
                    "{base}[[commands.choices]]\nname = \"c\"\ncount = {count}"
                )),
                "[[commands]] \"N\": choice \"c\" count must be 1-99"
            );
        }
        for bad in ["a\\tb", "a\\nb", "a\\rb"] {
            assert_eq!(
                command_err(&format!("{base}[[commands.choices]]\nname = \"{bad}\"")),
                format!(
                    "[[commands]] \"N\": choice {:?} name has a tab or newline",
                    bad.replace("\\t", "\t")
                        .replace("\\n", "\n")
                        .replace("\\r", "\r")
                )
            );
            assert_eq!(
                command_err(&format!(
                    "{base}[[commands.choices]]\nname = \"c\"\ndescription = \"{bad}\""
                )),
                "[[commands]] \"N\": choice \"c\" description has a tab or newline"
            );
        }
        assert!(Config::from_toml(&format!("{base}extra = 1")).is_err());
        assert!(
            Config::from_toml(&format!(
                "{base}[[commands.choices]]\nname = \"c\"\nextra = 1"
            ))
            .is_err()
        );
    }

    #[test]
    fn empty_hook_rejected() {
        let e = Config::from_toml("[hooks]\nattach = \" \"").unwrap_err();
        assert_eq!(e, "[hooks] `attach` is empty");
        assert!(Config::from_toml("[hooks]\natach = \"x\"").is_err());
    }

    #[test]
    fn local_defaults() {
        let l = Config::from_toml("").unwrap().local;
        assert!(l.repos.is_empty());
    }

    #[test]
    fn local_repos_expand_home() {
        let c = Config::from_toml_with_home("[local.repos]\n\"Abs/ABS\" = \"~/p/abs\"", Some("/h"))
            .unwrap();
        assert_eq!(c.local.repo_path("abs/abs"), Some(Path::new("/h/p/abs")));
        assert_eq!(c.local.repo_path("other/x"), None);
    }

    #[test]
    fn local_unknown_key_rejected() {
        assert!(Config::from_toml("[local]\ncomand = \"x\"").is_err());
    }

    #[test]
    fn local_repo_key_must_be_owner_name() {
        assert!(Config::from_toml("[local.repos]\n\"abs\" = \"/p\"").is_err());
    }
    #[test]
    fn author_reply_resolves_defaults_off() {
        assert!(!Config::from_toml("").unwrap().author_reply_resolves);
        assert!(!Config::default().author_reply_resolves);
        assert!(
            !Config::from_toml("[reviewers]\nignore = []")
                .unwrap()
                .author_reply_resolves
        );
    }

    #[test]
    fn author_reply_resolves_parses() {
        let c = Config::from_toml("[reviewers]\nauthor_reply_resolves = true").unwrap();
        assert!(c.author_reply_resolves);
    }

    #[test]
    fn title_scroll_defaults_to_restart() {
        assert_eq!(
            Config::from_toml("").unwrap().title_scroll,
            TitleScroll::Restart
        );
        assert_eq!(Config::default().title_scroll, TitleScroll::Restart);
    }

    #[test]
    fn title_scroll_parses_each_mode() {
        for (s, m) in [
            ("restart", TitleScroll::Restart),
            ("wrap", TitleScroll::Wrap),
            ("off", TitleScroll::Off),
        ] {
            let c = Config::from_toml(&format!("title_scroll = \"{s}\"")).unwrap();
            assert_eq!(c.title_scroll, m);
        }
    }

    #[test]
    fn title_scroll_rejects_unknown_and_names_choices() {
        let e = Config::from_toml("title_scroll = \"bounce\"").unwrap_err();
        for want in ["restart", "wrap", "off"] {
            assert!(e.contains(want), "{e}");
        }
    }

    #[test]
    fn token_defaults_to_none() {
        assert_eq!(Config::from_toml("").unwrap().token, None);
        assert_eq!(Config::default().token, None);
    }

    #[test]
    fn token_file_expands_home() {
        let c = Config::from_toml_with_home("token_file = \"~/secrets/gh\"", Some("/h")).unwrap();
        assert_eq!(c.token, Some(TokenSource::File("/h/secrets/gh".into())));
    }

    #[test]
    fn token_command_is_kept_as_written() {
        let c = Config::from_toml("token_command = \"pass show github/prstat\"").unwrap();
        assert_eq!(
            c.token,
            Some(TokenSource::Command("pass show github/prstat".into()))
        );
    }

    #[test]
    fn token_keys_must_not_be_empty() {
        for key in ["token_file", "token_command"] {
            let e = Config::from_toml(&format!("{key} = \" \"")).unwrap_err();
            assert_eq!(e, format!("`{key}` is empty"));
        }
    }

    #[test]
    fn token_file_and_command_are_exclusive() {
        let e = Config::from_toml("token_file = \"/t\"\ntoken_command = \"cat /t\"").unwrap_err();
        assert_eq!(e, "set only one of `token_file` and `token_command`");
    }
}
