//! Which PRs have a live tmux session, or at least a worktree.

use crate::run::Run;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

/// What exists locally for one PR branch.
#[derive(Debug, Clone, PartialEq)]
pub enum Presence {
    /// A tmux pane is in a checkout of the branch. `target` is its pane id.
    Live { target: String, session: String },
    /// A worktree of a configured repo has the branch, but no pane is in it.
    Worktree { path: PathBuf },
}

/// The result of one scan.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionIndex {
    entries: BTreeMap<(String, String), Presence>,
    sessions: BTreeSet<String>,
}

impl SessionIndex {
    /// `repo` is `owner/name` in any case.
    pub fn get(&self, repo: &str, branch: &str) -> Option<&Presence> {
        self.entries.get(&(repo.to_lowercase(), branch.to_string()))
    }

    /// Every `((repo, branch), presence)`, sorted.
    pub fn entries(&self) -> impl Iterator<Item = (&(String, String), &Presence)> {
        self.entries.iter()
    }

    /// Every tmux session name seen.
    pub fn session_names(&self) -> &BTreeSet<String> {
        &self.sessions
    }

    #[cfg(test)]
    pub fn insert(&mut self, repo: &str, branch: &str, presence: Presence) {
        if let Presence::Live { session, .. } = &presence {
            self.sessions.insert(session.clone());
        }
        self.entries
            .insert((repo.to_lowercase(), branch.to_string()), presence);
    }

    #[cfg(test)]
    pub fn add_session(&mut self, name: &str) {
        self.sessions.insert(name.to_string());
    }
}

pub const PANE_FORMAT: &str = "#{pane_id}\t#{session_name}\t#{pane_active}\t#{pane_current_path}";

/// `owner/name`, lowercased, from a GitHub remote URL.
pub fn parse_remote(url: &str) -> Option<String> {
    let path = if let Some((_, rest)) = url.split_once("://") {
        rest.split_once('/')?.1
    } else {
        // scp-like `git@host:owner/name`; a local path has no `host:` part.
        let (host, rest) = url.split_once(':')?;
        if host.contains('/') {
            return None;
        }
        rest
    };
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    match path.split('/').collect::<Vec<_>>()[..] {
        [owner, name] if !owner.is_empty() && !name.is_empty() => {
            Some(format!("{owner}/{name}").to_lowercase())
        }
        _ => None,
    }
}

/// `(branch, path)` for each worktree on a branch in `git worktree list --porcelain`.
pub fn parse_worktrees(porcelain: &str) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    let mut path = None;
    for line in porcelain.lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            path = Some(PathBuf::from(p));
        } else if let Some(b) = line.strip_prefix("branch refs/heads/")
            && let Some(p) = path.take()
        {
            out.push((b.to_string(), p));
        }
    }
    out
}

/// Looks at tmux panes and the worktrees of `repos` (`owner/name`,
/// lowercased, to the main clone).
pub fn scan(run: &dyn Run, repos: &BTreeMap<String, PathBuf>) -> SessionIndex {
    let mut idx = SessionIndex::default();
    let panes = run
        .run("tmux", &["list-panes", "-a", "-F", PANE_FORMAT], None)
        .unwrap_or_default();
    let panes: Vec<[&str; 4]> = panes
        .lines()
        .filter_map(|line| line.splitn(4, '\t').collect::<Vec<_>>().try_into().ok())
        .collect();
    // Each pane path's (repo, branch), looked up once per path, all at once.
    let paths: BTreeSet<&str> = panes.iter().map(|[.., path]| *path).collect();
    let checkouts: BTreeMap<&str, Option<(String, String)>> = std::thread::scope(|s| {
        let jobs: Vec<_> = paths
            .into_iter()
            .map(|path| (path, s.spawn(move || checkout(run, path))))
            .collect();
        jobs.into_iter()
            .map(|(path, job)| (path, job.join().ok().flatten()))
            .collect()
    });
    for [id, session, active, path] in panes {
        idx.sessions.insert(session.to_string());
        let Some(key) = checkouts.get(path).cloned().flatten() else {
            continue;
        };
        let is_new = !idx.entries.contains_key(&key);
        if is_new || active == "1" {
            idx.entries.insert(
                key,
                Presence::Live {
                    target: id.to_string(),
                    session: session.to_string(),
                },
            );
        }
    }
    let lists: Vec<(&String, Option<String>)> = std::thread::scope(|s| {
        let jobs: Vec<_> = repos
            .iter()
            .map(|(repo, repo_path)| {
                let list = s.spawn(move || {
                    run.run("git", &["worktree", "list", "--porcelain"], Some(repo_path))
                        .ok()
                });
                (repo, list)
            })
            .collect();
        jobs.into_iter()
            .map(|(repo, list)| (repo, list.join().ok().flatten()))
            .collect()
    });
    for (repo, out) in lists {
        let Some(out) = out else { continue };
        for (branch, path) in parse_worktrees(&out) {
            idx.entries
                .entry((repo.clone(), branch))
                .or_insert(Presence::Worktree { path });
        }
    }
    idx
}

/// The `(repo, branch)` checked out at `path`, if it's a GitHub clone on a branch.
fn checkout(run: &dyn Run, path: &str) -> Option<(String, String)> {
    let dir = std::path::Path::new(path);
    let branch = run
        .run("git", &["rev-parse", "--abbrev-ref", "HEAD"], Some(dir))
        .ok()?
        .trim()
        .to_string();
    if branch.is_empty() || branch == "HEAD" {
        return None;
    }
    let remote = run
        .run("git", &["remote", "get-url", "origin"], Some(dir))
        .ok()?;
    Some((parse_remote(remote.trim())?, branch))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run::Fake;

    const PANES: &str =
        "tmux list-panes -a -F #{pane_id}\t#{session_name}\t#{pane_active}\t#{pane_current_path}@-";

    fn git_at(fake: Fake, path: &str, branch: &str, remote: &str) -> Fake {
        fake.ok(
            &Fake::key("git", &["rev-parse", "--abbrev-ref", "HEAD"], Some(path)),
            &format!("{branch}\n"),
        )
        .ok(
            &Fake::key("git", &["remote", "get-url", "origin"], Some(path)),
            &format!("{remote}\n"),
        )
    }

    fn live(target: &str, session: &str) -> Presence {
        Presence::Live {
            target: target.into(),
            session: session.into(),
        }
    }

    #[test]
    fn remote_shapes() {
        for url in [
            "git@github.com:O/R.git",
            "https://github.com/o/r",
            "https://github.com/o/r.git",
            "ssh://git@github.com/o/r.git",
            "https://github.com/o/r/",
        ] {
            assert_eq!(parse_remote(url), Some("o/r".into()), "{url}");
        }
        assert_eq!(parse_remote("/local/path"), None);
        assert_eq!(parse_remote("../other"), None);
    }

    #[test]
    fn porcelain() {
        let out = "worktree /r\nHEAD aaa\nbranch refs/heads/main\n\n\
                   worktree /r/wt/x\nHEAD bbb\nbranch refs/heads/feat/x\n\n\
                   worktree /r/wt/d\nHEAD ccc\ndetached\n\n\
                   worktree /bare\nbare\n";
        assert_eq!(
            parse_worktrees(out),
            vec![
                ("main".to_string(), PathBuf::from("/r")),
                ("feat/x".to_string(), PathBuf::from("/r/wt/x")),
            ]
        );
    }

    #[test]
    fn live_from_pane() {
        let fake = Fake::default().ok(PANES, "%1\tx\t1\t/w/x\n");
        let fake = git_at(fake, "/w/x", "feat/x", "git@github.com:o/r.git");
        let idx = scan(&fake, &BTreeMap::new());
        assert_eq!(idx.get("O/R", "feat/x"), Some(&live("%1", "x")));
        assert!(idx.session_names().contains("x"));
    }

    #[test]
    fn pane_in_subdir() {
        // git answers from a subdirectory too, so the pane still counts.
        let fake = Fake::default().ok(PANES, "%3\tx\t1\t/w/x/src\n");
        let fake = git_at(fake, "/w/x/src", "feat/x", "https://github.com/o/r");
        let idx = scan(&fake, &BTreeMap::new());
        assert_eq!(idx.get("o/r", "feat/x"), Some(&live("%3", "x")));
    }

    #[test]
    fn active_pane_preferred() {
        let fake = Fake::default().ok(PANES, "%1\tx\t0\t/w/x\n%2\tx\t1\t/w/x\n");
        let fake = git_at(fake, "/w/x", "feat/x", "https://github.com/o/r");
        let idx = scan(&fake, &BTreeMap::new());
        assert_eq!(idx.get("o/r", "feat/x"), Some(&live("%2", "x")));
    }

    #[test]
    fn worktree_only() {
        let mut local = BTreeMap::new();
        local.insert("o/r".to_string(), PathBuf::from("/r"));
        let fake = Fake::default().ok(PANES, "").ok(
            &Fake::key("git", &["worktree", "list", "--porcelain"], Some("/r")),
            "worktree /r/.claude/worktrees/y\nHEAD a\nbranch refs/heads/feat/y\n",
        );
        let idx = scan(&fake, &local);
        assert_eq!(
            idx.get("o/r", "feat/y"),
            Some(&Presence::Worktree {
                path: PathBuf::from("/r/.claude/worktrees/y")
            })
        );
    }

    #[test]
    fn live_beats_worktree() {
        let mut local = BTreeMap::new();
        local.insert("o/r".to_string(), PathBuf::from("/r"));
        let fake = Fake::default().ok(PANES, "%1\ty\t1\t/r/wt/y\n").ok(
            &Fake::key("git", &["worktree", "list", "--porcelain"], Some("/r")),
            "worktree /r/wt/y\nHEAD a\nbranch refs/heads/feat/y\n",
        );
        let fake = git_at(fake, "/r/wt/y", "feat/y", "https://github.com/o/r");
        let idx = scan(&fake, &local);
        assert_eq!(idx.get("o/r", "feat/y"), Some(&live("%1", "y")));
    }

    #[test]
    fn no_tmux() {
        let mut local = BTreeMap::new();
        local.insert("o/r".to_string(), PathBuf::from("/r"));
        let fake = Fake::default().err(PANES, "no server running").ok(
            &Fake::key("git", &["worktree", "list", "--porcelain"], Some("/r")),
            "worktree /r/wt/y\nHEAD a\nbranch refs/heads/feat/y\n",
        );
        let idx = scan(&fake, &local);
        assert!(idx.session_names().is_empty());
        assert!(matches!(
            idx.get("o/r", "feat/y"),
            Some(Presence::Worktree { .. })
        ));
    }

    #[test]
    fn non_repo_and_detached_panes_skipped() {
        let fake = Fake::default().ok(PANES, "%1\ta\t1\t/tmp\n%2\tb\t1\t/w/d\n");
        let fake = git_at(fake, "/w/d", "HEAD", "https://github.com/o/r");
        let idx = scan(&fake, &BTreeMap::new());
        assert_eq!(idx.get("o/r", "HEAD"), None);
        assert_eq!(idx.session_names().len(), 2);
    }
}
