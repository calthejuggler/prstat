//! Where the board's cursor was when it was last closed, so the next launch
//! opens on the same card.
//!
//! Losing it only costs starting at the top, so every failure to read or
//! write it is ignored.

use crate::classify::Column;
use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};

/// The selected card: its PR, and where it was in case the PR is gone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor {
    pub url: String,
    pub column: Column,
    pub row: usize,
}

/// `$XDG_STATE_HOME/prstat/state.json`, else `~/.local/state/prstat/state.json`.
pub fn state_path(xdg_state_home: Option<&str>, home: Option<&str>) -> Option<PathBuf> {
    xdg_state_home
        .map(PathBuf::from)
        .or_else(|| home.map(|h| Path::new(h).join(".local/state")))
        .map(|dir| dir.join("prstat/state.json"))
}

/// [`state_path`] from the environment.
pub fn default_path() -> Option<PathBuf> {
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    state_path(env("XDG_STATE_HOME").as_deref(), env("HOME").as_deref())
}

/// The saved cursor, or `None` if there is no usable one.
pub fn load(path: &Path) -> Option<Cursor> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// Writes atomically with owner-only permissions.
pub fn save(path: &Path, cursor: &Cursor) -> io::Result<()> {
    crate::cache::write_private_json(path, cursor)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_file(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir()
            .join(format!("prstat-state-test-{name}-{nanos}"))
            .join("prstat/state.json")
    }

    fn cursor() -> Cursor {
        Cursor {
            url: "https://github.com/a/b/pull/1".into(),
            column: Column::Lfr,
            row: 3,
        }
    }

    #[test]
    fn path_prefers_xdg_state_home() {
        assert_eq!(
            state_path(Some("/xdg"), Some("/home/u")),
            Some(PathBuf::from("/xdg/prstat/state.json"))
        );
        assert_eq!(
            state_path(None, Some("/home/u")),
            Some(PathBuf::from("/home/u/.local/state/prstat/state.json"))
        );
        assert_eq!(state_path(None, None), None);
    }

    #[test]
    fn round_trips() {
        let path = temp_file("round");
        save(&path, &cursor()).unwrap();
        assert_eq!(load(&path), Some(cursor()));
    }

    #[test]
    fn missing_or_corrupt_is_ignored() {
        let path = temp_file("bad");
        assert_eq!(load(&path), None);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{not json").unwrap();
        assert_eq!(load(&path), None);
    }

    #[cfg(unix)]
    #[test]
    fn file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let path = temp_file("perm");
        save(&path, &cursor()).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
