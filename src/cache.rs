//! The last fetched PRs, kept on disk so the board isn't empty while the
//! first refresh runs.
//!
//! The raw PRs are stored, not the columns, so most bot setting changes apply
//! as soon as the board opens. The cache is keyed on where prstat looks
//! (`repos` and `api_url`), on whether comments were fetched, which only
//! happens with a bot marker set, and on whether threads' last comments were
//! (`reviewers.author_reply_resolves`); after changing those it is ignored until
//! the next fetch replaces it. It holds PR titles and comment text, so it is
//! written readable by the user only.

use crate::config::{Config, RepoSpec};
use crate::model::PullRequest;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};

/// Bumped whenever the stored shape changes; older files are ignored.
pub const VERSION: u32 = 2;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub version: u32,
    pub key: String,
    pub fetched_at: DateTime<Utc>,
    pub prs: Vec<PullRequest>,
}

impl Snapshot {
    pub fn new(key: String, fetched_at: DateTime<Utc>, prs: Vec<PullRequest>) -> Snapshot {
        Snapshot {
            version: VERSION,
            key,
            fetched_at,
            prs,
        }
    }
}

/// `$XDG_CACHE_HOME/prstat/cache.json`, else `~/.cache/prstat/cache.json`.
pub fn cache_path(xdg_cache_home: Option<&str>, home: Option<&str>) -> Option<PathBuf> {
    xdg_cache_home
        .map(PathBuf::from)
        .or_else(|| home.map(|h| Path::new(h).join(".cache")))
        .map(|dir| dir.join("prstat/cache.json"))
}

/// [`cache_path`] from the environment.
pub fn default_path() -> Option<PathBuf> {
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    cache_path(env("XDG_CACHE_HOME").as_deref(), env("HOME").as_deref())
}

/// Identifies which PRs a cache holds: the search scope, not the bot settings.
pub fn cache_key(cfg: &Config) -> String {
    let repos: Vec<String> = cfg
        .repos
        .iter()
        .map(|r| match r {
            RepoSpec::Repo { owner, name } => format!("{owner}/{name}"),
            RepoSpec::Owner(o) => format!("{o}/*"),
        })
        .collect();
    let comments = if crate::github::needs_comments(cfg) {
        " +comments"
    } else {
        ""
    };
    let replies = if cfg.author_reply_resolves {
        " +replies"
    } else {
        ""
    };
    format!("{} {}{comments}{replies}", cfg.api_url, repos.join(","))
}

/// The cached snapshot for `key`, or `None` if there is no usable one.
pub fn load(path: &Path, key: &str) -> Option<Snapshot> {
    let text = std::fs::read_to_string(path).ok()?;
    let snap: Snapshot = serde_json::from_str(&text).ok()?;
    (snap.version == VERSION && snap.key == key).then_some(snap)
}

/// Saves `prs` for `cfg`'s cache key. Losing the cache only costs a slower
/// next start, so a failed write is ignored.
pub fn store(path: &Path, cfg: &Config, prs: &[PullRequest]) {
    let _ = save(
        path,
        &Snapshot::new(cache_key(cfg), Utc::now(), prs.to_vec()),
    );
}

/// Writes atomically (temp file, then rename) with owner-only permissions.
pub fn save(path: &Path, snap: &Snapshot) -> io::Result<()> {
    write_private_json(path, snap)
}

/// Writes `value` as JSON atomically (temp file, then rename) with
/// owner-only permissions.
pub fn write_private_json<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let tmp = path.with_extension("json.tmp");
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts.open(&tmp)?;
    let mut w = io::BufWriter::new(file);
    serde_json::to_writer(&mut w, value)?;
    io::Write::flush(&mut w)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    #[test]
    fn version_bumped_for_head_ref() {
        assert_eq!(VERSION, 2);
    }

    use super::*;
    use crate::config::Config;
    use crate::model::testutil::{at, pr};
    use std::path::PathBuf;

    fn temp_file(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir()
            .join(format!("prstat-cache-test-{name}-{nanos}"))
            .join("prstat/cache.json")
    }

    fn snapshot(key: &str) -> Snapshot {
        Snapshot::new(key.into(), at(5), vec![pr()])
    }

    #[test]
    fn path_prefers_xdg_cache_home() {
        assert_eq!(
            cache_path(Some("/xdg"), Some("/home/u")),
            Some(PathBuf::from("/xdg/prstat/cache.json"))
        );
        assert_eq!(
            cache_path(None, Some("/home/u")),
            Some(PathBuf::from("/home/u/.cache/prstat/cache.json"))
        );
        assert_eq!(cache_path(None, None), None);
    }

    #[test]
    fn round_trips() {
        let path = temp_file("round");
        save(&path, &snapshot("k")).unwrap();
        let loaded = load(&path, "k").unwrap();
        assert_eq!(loaded.prs, vec![pr()]);
        assert_eq!(loaded.fetched_at, at(5));
    }

    #[test]
    fn other_key_is_ignored() {
        let path = temp_file("key");
        save(&path, &snapshot("k")).unwrap();
        assert!(load(&path, "other").is_none());
    }

    #[test]
    fn missing_corrupt_or_old_files_are_ignored() {
        let path = temp_file("bad");
        assert!(load(&path, "k").is_none());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{not json").unwrap();
        assert!(load(&path, "k").is_none());
        let mut old = snapshot("k");
        old.version = VERSION + 1;
        std::fs::write(&path, serde_json::to_string(&old).unwrap()).unwrap();
        assert!(load(&path, "k").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let path = temp_file("perm");
        save(&path, &snapshot("k")).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn key_depends_on_where_we_look_not_the_bot() {
        let a = Config::from_toml(r#"repos = ["a/b"]"#).unwrap();
        let b = Config::from_toml("repos = [\"a/b\"]\n[bot]\nlogin = \"x\"").unwrap();
        let c = Config::from_toml(r#"repos = ["a/c"]"#).unwrap();
        assert_eq!(cache_key(&a), cache_key(&b));
        assert_ne!(cache_key(&a), cache_key(&c));
        assert_ne!(cache_key(&a), cache_key(&Config::default()));
    }

    #[test]
    fn key_changes_when_comments_start_being_fetched() {
        // A cache saved without comments can't show bot status or questions.
        let plain = Config::from_toml("[bot]\nlogin = \"x\"").unwrap();
        let marked = Config::from_toml("[bot]\nlogin = \"x\"\nquestion_marker = \"q\"").unwrap();
        assert_ne!(cache_key(&plain), cache_key(&marked));
    }

    #[test]
    fn key_changes_when_last_replies_start_being_fetched() {
        // A cache saved without them would show answered threads as open.
        let plain = Config::default();
        let replies = Config::from_toml("[reviewers]\nauthor_reply_resolves = true").unwrap();
        assert_ne!(cache_key(&plain), cache_key(&replies));
    }
}
