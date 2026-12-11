//! Starting a tmux session for a PR, making its worktree first if needed.

use super::name;
use super::scan::{Presence, SessionIndex};
use super::template::expand;
use super::{Settings, Target};
use crate::run::Run;

/// A session that now exists.
#[derive(Debug, Clone, PartialEq)]
pub struct Started {
    pub session: String,
    /// Something to tell the user alongside success.
    pub warning: Option<String>,
}

/// Makes sure `pr` has a session: creates its worktree on the PR branch if
/// there is none (fast-forwarding a local branch that is only behind), then
/// runs `settings.command` in a new detached tmux session. With
/// `settings.start` set, runs that instead. Does not switch to the session.
pub fn start(
    run: &dyn Run,
    local: &Settings,
    index: &SessionIndex,
    pr: &Target,
) -> Result<Started, String> {
    let repo_path = pr
        .repo_path
        .as_deref()
        .ok_or_else(|| format!("add \"{}\" to [local.repos] to start sessions", pr.repo))?;
    if pr.fork {
        return Err("can't start sessions for PRs from forks".into());
    }
    let branch = pr.branch.as_str();
    let existing = match index.get(&pr.repo, branch) {
        Some(Presence::Live { session, .. }) => {
            return Ok(Started {
                session: session.clone(),
                warning: None,
            });
        }
        Some(Presence::Worktree { path }) => Some(path.clone()),
        None => None,
    };
    let repo_str = repo_path.display().to_string();
    let number = pr.number.to_string();
    let vars = |name: &str| {
        [
            ("repo", pr.repo.clone()),
            ("repo_path", repo_str.clone()),
            ("branch", branch.to_string()),
            ("number", number.clone()),
            ("name", name.to_string()),
        ]
    };
    let expand_with = |template: &str, name: &str, path: Option<&str>, quote: bool| {
        let v = vars(name);
        let mut pairs: Vec<(&str, &str)> = v.iter().map(|(k, v)| (*k, v.as_str())).collect();
        if let Some(p) = path {
            pairs.push(("path", p));
        }
        expand(template, &pairs, quote)
    };
    let session_for =
        |name: &str| name::sanitize(&expand_with(&local.session_name, name, None, false));
    let existing_dir = existing
        .as_ref()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned());
    let name = name::choose(branch, pr.number, existing_dir.as_deref(), |n| {
        let dir = std::path::PathBuf::from(expand_with(&local.worktree_dir, n, None, false));
        index.session_names().contains(&session_for(n))
            || (dir.exists() && existing.as_ref() != Some(&dir))
    });
    let path = existing.as_ref().map_or_else(
        || expand_with(&local.worktree_dir, &name, None, false),
        |p| p.display().to_string(),
    );
    let session = session_for(&name);

    if let Some(script) = &local.start {
        let cmd = expand_with(script, &name, Some(&path), true);
        run.run("sh", &["-c", &cmd], Some(repo_path))?;
        return Ok(Started {
            session,
            warning: None,
        });
    }

    let mut warning = None;
    if existing.is_none() {
        let git = |args: &[&str]| run.run("git", args, Some(repo_path));
        let remote = format!("origin/{branch}");
        git(&["fetch", "origin", branch])?;
        let local_ref = format!("refs/heads/{branch}");
        if git(&["rev-parse", "--verify", "--quiet", &local_ref]).is_ok() {
            if git(&["merge-base", "--is-ancestor", branch, &remote]).is_ok() {
                git(&["branch", "-f", branch, &remote])?;
            } else if git(&["merge-base", "--is-ancestor", &remote, branch]).is_err() {
                warning = Some(format!("local {branch} has diverged from origin"));
            }
            git(&["worktree", "add", &path, branch])?;
        } else {
            git(&["worktree", "add", "--track", "-b", branch, &path, &remote])?;
        }
    }
    // tmux reads -c as a format, where `##` is a literal `#`. The command is
    // run by a shell as is, so its values are shell-quoted.
    let command = expand_with(&local.command, &name, None, true);
    run.run(
        "tmux",
        &[
            "new-session",
            "-d",
            "-s",
            &session,
            "-c",
            &path.replace('#', "##"),
            &command,
        ],
        None,
    )?;
    Ok(Started { session, warning })
}

/// Moves this tmux client to `target` (a pane id or session name).
pub fn switch(run: &dyn Run, target: &str) -> Result<(), String> {
    run.run("tmux", &["switch-client", "-t", target], None)
        .map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run::Fake;
    use crate::tmux::scan::Presence;
    use std::path::PathBuf;

    const WT: &str = "/r/.claude/worktrees/x";

    fn local() -> Settings {
        Settings::default()
    }

    fn pr() -> Target {
        Target {
            repo: "o/r".into(),
            number: 1,
            branch: "feat/x".into(),
            fork: false,
            repo_path: Some(PathBuf::from("/r")),
        }
    }

    fn git(args: &[&str]) -> String {
        Fake::key("git", args, Some("/r"))
    }

    fn new_session(name: &str, path: &str) -> String {
        Fake::key(
            "tmux",
            &["new-session", "-d", "-s", name, "-c", path, "claude"],
            None,
        )
    }

    fn fetched() -> Fake {
        Fake::default().ok(&git(&["fetch", "origin", "feat/x"]), "")
    }

    fn with_local_branch(f: Fake) -> Fake {
        f.ok(
            &git(&["rev-parse", "--verify", "--quiet", "refs/heads/feat/x"]),
            "abc\n",
        )
    }

    #[test]
    fn unconfigured_repo() {
        let f = Fake::default();
        let mut p = pr();
        p.repo_path = None;
        let e = start(&f, &local(), &SessionIndex::default(), &p).unwrap_err();
        assert_eq!(e, "add \"o/r\" to [local.repos] to start sessions");
    }

    #[test]
    fn fork_refused() {
        let f = Fake::default();
        let mut p = pr();
        p.fork = true;
        let e = start(&f, &local(), &SessionIndex::default(), &p).unwrap_err();
        assert_eq!(e, "can't start sessions for PRs from forks");
        assert!(f.calls().is_empty());
    }

    #[test]
    fn fresh_branch() {
        let f = fetched()
            .ok(
                &git(&[
                    "worktree",
                    "add",
                    "--track",
                    "-b",
                    "feat/x",
                    WT,
                    "origin/feat/x",
                ]),
                "",
            )
            .ok(&new_session("x", WT), "");
        let s = start(&f, &local(), &SessionIndex::default(), &pr()).unwrap();
        assert_eq!(
            s,
            Started {
                session: "x".into(),
                warning: None
            }
        );
        assert_eq!(f.calls().last().unwrap(), &new_session("x", WT));
    }

    #[test]
    fn fast_forward() {
        let f = with_local_branch(fetched())
            .ok(
                &git(&["merge-base", "--is-ancestor", "feat/x", "origin/feat/x"]),
                "",
            )
            .ok(&git(&["branch", "-f", "feat/x", "origin/feat/x"]), "")
            .ok(&git(&["worktree", "add", WT, "feat/x"]), "")
            .ok(&new_session("x", WT), "");
        let s = start(&f, &local(), &SessionIndex::default(), &pr()).unwrap();
        assert_eq!(s.warning, None);
        let calls = f.calls();
        let ff = calls
            .iter()
            .position(|c| c == &git(&["branch", "-f", "feat/x", "origin/feat/x"]))
            .expect("fast-forwarded");
        let add = calls
            .iter()
            .position(|c| c == &git(&["worktree", "add", WT, "feat/x"]))
            .unwrap();
        assert!(ff < add);
    }

    #[test]
    fn local_ahead_is_left_alone() {
        let f = with_local_branch(fetched())
            .ok(
                &git(&["merge-base", "--is-ancestor", "origin/feat/x", "feat/x"]),
                "",
            )
            .ok(&git(&["worktree", "add", WT, "feat/x"]), "")
            .ok(&new_session("x", WT), "");
        let s = start(&f, &local(), &SessionIndex::default(), &pr()).unwrap();
        assert_eq!(s.warning, None);
        assert!(!f.calls().iter().any(|c| c.contains("branch -f")));
    }

    #[test]
    fn diverged_warns() {
        let f = with_local_branch(fetched())
            .ok(&git(&["worktree", "add", WT, "feat/x"]), "")
            .ok(&new_session("x", WT), "");
        let s = start(&f, &local(), &SessionIndex::default(), &pr()).unwrap();
        assert_eq!(
            s.warning.as_deref(),
            Some("local feat/x has diverged from origin")
        );
        assert!(!f.calls().iter().any(|c| c.contains("branch -f")));
    }

    #[test]
    fn existing_worktree_no_fetch() {
        let mut idx = SessionIndex::default();
        idx.insert(
            "o/r",
            "feat/x",
            Presence::Worktree {
                path: PathBuf::from("/r/wt/my-dir"),
            },
        );
        let f = Fake::default().ok(&new_session("my-dir", "/r/wt/my-dir"), "");
        let s = start(&f, &local(), &idx, &pr()).unwrap();
        assert_eq!(s.session, "my-dir");
        assert_eq!(f.calls(), vec![new_session("my-dir", "/r/wt/my-dir")]);
    }

    #[test]
    fn session_name_collision_adds_number() {
        let mut idx = SessionIndex::default();
        idx.add_session("x");
        let wt = "/r/.claude/worktrees/x-1";
        let f = fetched()
            .ok(
                &git(&[
                    "worktree",
                    "add",
                    "--track",
                    "-b",
                    "feat/x",
                    wt,
                    "origin/feat/x",
                ]),
                "",
            )
            .ok(&new_session("x-1", wt), "");
        assert_eq!(start(&f, &local(), &idx, &pr()).unwrap().session, "x-1");
    }

    #[test]
    fn paths_with_spaces() {
        let l = local();
        let mut p = pr();
        p.repo_path = Some(PathBuf::from("/my repos/r"));
        let wt = "/my repos/r/.claude/worktrees/x";
        let f = Fake::default()
            .ok(
                &Fake::key("git", &["fetch", "origin", "feat/x"], Some("/my repos/r")),
                "",
            )
            .ok(
                &Fake::key(
                    "git",
                    &[
                        "worktree",
                        "add",
                        "--track",
                        "-b",
                        "feat/x",
                        wt,
                        "origin/feat/x",
                    ],
                    Some("/my repos/r"),
                ),
                "",
            )
            .ok(&new_session("x", wt), "");
        assert_eq!(
            start(&f, &l, &SessionIndex::default(), &p).unwrap().session,
            "x"
        );
    }

    #[test]
    fn custom_start_script() {
        let mut l = local();
        l.start = Some("mk {branch} {path}".into());
        let mut p = pr();
        p.branch = "a b".into();
        let script = "mk 'a b' '/r/.claude/worktrees/a-b'";
        let f = Fake::default().ok(&Fake::key("sh", &["-c", script], Some("/r")), "");
        let s = start(&f, &l, &SessionIndex::default(), &p).unwrap();
        assert_eq!(s.session, "a-b");
        assert_eq!(
            f.calls(),
            vec![Fake::key("sh", &["-c", script], Some("/r"))]
        );
    }

    #[test]
    fn git_error_surfaces() {
        let f = with_local_branch(fetched()).err(
            &git(&["worktree", "add", WT, "feat/x"]),
            "fatal: 'feat/x' is already checked out at '/elsewhere'",
        );
        let e = start(&f, &local(), &SessionIndex::default(), &pr()).unwrap_err();
        assert!(e.contains("already checked out at '/elsewhere'"), "{e}");
    }

    #[test]
    fn hash_in_existing_worktree_path_is_escaped_for_tmux() {
        let mut idx = SessionIndex::default();
        idx.insert(
            "o/r",
            "feat/x",
            Presence::Worktree {
                path: PathBuf::from("/r/wt/a#b"),
            },
        );
        let f = Fake::default().ok(&new_session("a-b", "/r/wt/a##b"), "");
        assert_eq!(start(&f, &local(), &idx, &pr()).unwrap().session, "a-b");
    }

    #[test]
    fn command_placeholders_are_expanded_and_quoted() {
        let mut l = local();
        l.command = "claude -n {name} {branch}".into();
        let mut p = pr();
        p.branch = "x;rm".into();
        let wt = "/r/.claude/worktrees/x;rm";
        let f = Fake::default()
            .ok(&git(&["fetch", "origin", "x;rm"]), "")
            .ok(
                &git(&[
                    "worktree",
                    "add",
                    "--track",
                    "-b",
                    "x;rm",
                    wt,
                    "origin/x;rm",
                ]),
                "",
            )
            .ok(
                &Fake::key(
                    "tmux",
                    &[
                        "new-session",
                        "-d",
                        "-s",
                        "x;rm",
                        "-c",
                        wt,
                        "claude -n 'x;rm' 'x;rm'",
                    ],
                    None,
                ),
                "",
            );
        start(&f, &l, &SessionIndex::default(), &p).unwrap();
    }

    #[test]
    fn existing_worktree_name_taken_by_other_session() {
        let mut idx = SessionIndex::default();
        idx.insert(
            "o/r",
            "feat/x",
            Presence::Worktree {
                path: PathBuf::from("/r/wt/my-dir"),
            },
        );
        idx.add_session("my-dir");
        let f = Fake::default().ok(&new_session("my-dir-1", "/r/wt/my-dir"), "");
        assert_eq!(
            start(&f, &local(), &idx, &pr()).unwrap().session,
            "my-dir-1"
        );
    }

    #[test]
    fn switch_targets_pane() {
        let f = Fake::default().ok(&Fake::key("tmux", &["switch-client", "-t", "%4"], None), "");
        switch(&f, "%4").unwrap();
        assert_eq!(f.calls().len(), 1);
    }
}
