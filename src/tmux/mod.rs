//! prstat-tmux: a tmux session and git worktree per PR, driven by prstat's
//! hooks. The board itself doesn't use this.

pub mod name;
pub mod scan;
pub mod send;
pub mod start;
pub mod template;

use crate::run::Run;
use scan::{Presence, SessionIndex, scan};
use start::{start, switch};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::PathBuf;

/// How sessions are started.
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    /// Run in the new session; placeholders are shell-quoted.
    pub command: String,
    pub worktree_dir: String,
    pub session_name: String,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            command: "claude".into(),
            worktree_dir: "{repo_path}/.claude/worktrees/{name}".into(),
            session_name: "{name}".into(),
        }
    }
}

/// The PR a session is for.
#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    /// `owner/name`, any case.
    pub repo: String,
    pub number: u64,
    pub branch: String,
    /// The PR comes from a fork.
    pub fork: bool,
    /// The repo's main clone, if configured.
    pub repo_path: Option<PathBuf>,
}

impl Target {
    /// From the variables prstat's attach hook sets; `get` reads one.
    pub fn from_env(get: impl Fn(&str) -> Option<String>) -> Result<Target, String> {
        let need = |k: &str| {
            get(k)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| format!("{k} is not set; run prstat-tmux from prstat's attach hook"))
        };
        let repo = need("PRSTAT_REPO")?;
        let number = need("PRSTAT_NUMBER")?;
        let number = number
            .parse()
            .map_err(|_| format!("PRSTAT_NUMBER {number:?} is not a number"))?;
        Ok(Target {
            repo,
            number,
            branch: need("PRSTAT_BRANCH")?,
            fork: get("PRSTAT_FORK").as_deref() == Some("true"),
            repo_path: get("PRSTAT_REPO_PATH")
                .filter(|p| !p.is_empty())
                .map(PathBuf::from),
        })
    }
}

/// `PRSTAT_REPOS` (`owner/name<TAB>path` lines) as `owner/name`, lowercased,
/// to the path. Malformed lines are skipped.
pub fn repos_from_env(value: &str) -> BTreeMap<String, PathBuf> {
    value
        .lines()
        .filter_map(|l| {
            let (repo, path) = l.split_once('\t')?;
            (repo.contains('/') && !path.is_empty())
                .then(|| (repo.to_lowercase(), PathBuf::from(path)))
        })
        .collect()
}

/// The status hook's output: `owner/name<TAB>branch<TAB>active|idle` lines.
pub fn status_lines(index: &SessionIndex) -> String {
    index
        .entries()
        .map(|((repo, branch), p)| {
            let state = match p {
                Presence::Live { .. } => "active",
                Presence::Worktree { .. } => "idle",
            };
            format!("{repo}\t{branch}\t{state}\n")
        })
        .collect()
}

/// Running in a tmux popup: tmux sets `TMUX` there but not `TMUX_PANE`.
pub fn in_popup(tmux: Option<&OsStr>, pane: Option<&OsStr>) -> bool {
    tmux.is_some_and(|v| !v.is_empty()) && pane.is_none_or(|v| v.is_empty())
}

/// What `attach` did.
#[derive(Debug, Clone, PartialEq)]
pub struct Attached {
    /// One line for prstat's status line.
    pub message: String,
    /// The tmux client that was switched to the session, if any.
    pub client: Option<String>,
}

/// Jumps to the PR's session, starting it (and its worktree) if needed.
/// Outside tmux nothing is switched and the message says how to attach.
pub fn attach(
    run: &dyn Run,
    settings: &Settings,
    target: &Target,
    in_tmux: bool,
) -> Result<Attached, String> {
    if target.fork {
        return Err("can't start sessions for PRs from forks".into());
    }
    let repo_path = target
        .repo_path
        .as_ref()
        .ok_or_else(|| format!("add \"{}\" to [local.repos] to start sessions", target.repo))?;
    let repos = BTreeMap::from([(target.repo.to_lowercase(), repo_path.clone())]);
    let index = scan(run, &repos);
    if let Some(Presence::Live {
        target: pane,
        session,
    }) = index.get(&target.repo, &target.branch)
    {
        if !in_tmux {
            return Ok(Attached {
                message: format!("attach with: tmux attach -t ={session}"),
                client: None,
            });
        }
        let client = this_client(run);
        switch(run, client.as_deref(), pane)?;
        return Ok(Attached {
            message: format!("switched to {session}"),
            client,
        });
    }
    let s = start(run, settings, &index, target)?;
    let mut client = None;
    let mut message = if in_tmux {
        client = this_client(run);
        switch(run, client.as_deref(), &format!("={}", s.session))?;
        format!("started {}", s.session)
    } else {
        format!("started {0}; attach with: tmux attach -t ={0}", s.session)
    };
    if let Some(w) = &s.warning {
        message.push_str(" · ");
        message.push_str(w);
    }
    Ok(Attached { message, client })
}

/// The tmux client this runs under, named before switching so that later
/// commands (closing its popup) still reach it after it changes session.
fn this_client(run: &dyn Run) -> Option<String> {
    run.run("tmux", &["display-message", "-p", "#{client_name}"], None)
        .ok()
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run::Fake;
    use crate::tmux::scan::PANE_FORMAT;
    use std::collections::HashMap;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let m: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k| m.get(k).cloned()
    }

    const FULL: &[(&str, &str)] = &[
        ("PRSTAT_REPO", "O/R"),
        ("PRSTAT_NUMBER", "7"),
        ("PRSTAT_BRANCH", "feat/x"),
        ("PRSTAT_FORK", "false"),
        ("PRSTAT_REPO_PATH", "/r"),
    ];

    #[test]
    fn target_from_env() {
        let t = Target::from_env(env(FULL)).unwrap();
        assert_eq!(
            t,
            Target {
                repo: "O/R".into(),
                number: 7,
                branch: "feat/x".into(),
                fork: false,
                repo_path: Some(PathBuf::from("/r")),
            }
        );
    }

    #[test]
    fn target_from_env_empty_path_and_fork() {
        let mut pairs = FULL.to_vec();
        pairs.retain(|(k, _)| !matches!(*k, "PRSTAT_REPO_PATH" | "PRSTAT_FORK"));
        pairs.push(("PRSTAT_REPO_PATH", ""));
        pairs.push(("PRSTAT_FORK", "true"));
        let t = Target::from_env(env(&pairs)).unwrap();
        assert_eq!(t.repo_path, None);
        assert!(t.fork);
    }

    #[test]
    fn target_from_env_needs_repo() {
        let e = Target::from_env(env(&[])).unwrap_err();
        assert!(e.contains("PRSTAT_REPO"), "{e}");
        assert!(e.contains("attach hook"), "{e}");
    }

    #[test]
    fn repos_env_parses() {
        let r = repos_from_env("O/R\t/r\njunk\na/b\t/my path\n\n");
        assert_eq!(r.len(), 2);
        assert_eq!(r["o/r"], PathBuf::from("/r"));
        assert_eq!(r["a/b"], PathBuf::from("/my path"));
    }

    #[test]
    fn status_lines_format() {
        let mut idx = SessionIndex::default();
        idx.insert(
            "o/r",
            "b",
            scan::Presence::Worktree {
                path: PathBuf::from("/w"),
            },
        );
        idx.insert(
            "o/r",
            "a",
            scan::Presence::Live {
                target: "%1".into(),
                session: "s".into(),
            },
        );
        assert_eq!(status_lines(&idx), "o/r\ta\tactive\no/r\tb\tidle\n");
    }

    #[test]
    fn popup_is_tmux_without_a_pane() {
        use std::ffi::OsStr;
        let sock = Some(OsStr::new("/tmp/tmux-1000/default,1,0"));
        assert!(in_popup(sock, None));
        assert!(in_popup(sock, Some(OsStr::new(""))));
        assert!(!in_popup(sock, Some(OsStr::new("%3"))));
        assert!(!in_popup(None, None));
        assert!(!in_popup(Some(OsStr::new("")), None));
    }

    fn target() -> Target {
        Target::from_env(env(FULL)).unwrap()
    }

    const PANES: &str = "tmux list-panes -a -F ";

    /// A fake where pane %1 of session `s` is in a checkout of o/r feat/x.
    fn live_fake() -> Fake {
        Fake::default()
            .ok(&format!("{PANES}{PANE_FORMAT}@-"), "%1\ts\t1\t/w\n")
            .ok(
                &Fake::key("git", &["rev-parse", "--abbrev-ref", "HEAD"], Some("/w")),
                "feat/x\n",
            )
            .ok(
                &Fake::key("git", &["remote", "get-url", "origin"], Some("/w")),
                "git@github.com:o/r.git\n",
            )
            .ok(
                &Fake::key("git", &["worktree", "list", "--porcelain"], Some("/r")),
                "",
            )
    }

    const CLIENT: &str = "tmux display-message -p #{client_name}@-";

    #[test]
    fn attach_live_switches_this_client() {
        let f = live_fake().ok(CLIENT, "/dev/pts/3\n").ok(
            &Fake::key(
                "tmux",
                &["switch-client", "-c", "/dev/pts/3", "-t", "%1"],
                None,
            ),
            "",
        );
        let o = attach(&f, &Settings::default(), &target(), true).unwrap();
        assert_eq!(
            o,
            Attached {
                message: "switched to s".into(),
                client: Some("/dev/pts/3".into()),
            }
        );
    }

    #[test]
    fn attach_without_a_client_name_still_switches() {
        let f = live_fake().ok(&Fake::key("tmux", &["switch-client", "-t", "%1"], None), "");
        let o = attach(&f, &Settings::default(), &target(), true).unwrap();
        assert_eq!(o.message, "switched to s");
        assert_eq!(o.client, None);
    }

    #[test]
    fn attach_live_outside_tmux_hint_has_equals() {
        let f = live_fake();
        let o = attach(&f, &Settings::default(), &target(), false).unwrap();
        assert_eq!(o.message, "attach with: tmux attach -t =s");
        assert_eq!(o.client, None);
        assert!(!f.calls().iter().any(|c| c.contains("switch-client")));
    }

    #[test]
    fn attach_starts_and_switches() {
        let wt = "/r/.claude/worktrees/x";
        let git = |a: &[&str]| Fake::key("git", a, Some("/r"));
        let f = Fake::default()
            .ok(&git(&["worktree", "list", "--porcelain"]), "")
            .ok(&git(&["fetch", "origin", "feat/x"]), "")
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
            .ok(
                &Fake::key(
                    "tmux",
                    &["new-session", "-d", "-s", "x", "-c", wt, "claude"],
                    None,
                ),
                "",
            )
            .ok(CLIENT, "c1\n")
            .ok(
                &Fake::key("tmux", &["switch-client", "-c", "c1", "-t", "=x"], None),
                "",
            );
        let o = attach(&f, &Settings::default(), &target(), true).unwrap();
        assert_eq!(o.message, "started x");
        assert_eq!(o.client.as_deref(), Some("c1"));
    }

    #[test]
    fn attach_refuses_unconfigured_repo_without_running_anything() {
        let mut t = target();
        t.repo_path = None;
        let f = Fake::default();
        let e = attach(&f, &Settings::default(), &t, true).unwrap_err();
        assert_eq!(e, "add \"O/R\" to [local.repos] to start sessions");
        assert!(f.calls().is_empty());
    }

    #[test]
    fn attach_refuses_fork_without_running_anything() {
        let mut t = target();
        t.fork = true;
        let f = Fake::default();
        assert!(attach(&f, &Settings::default(), &t, true).is_err());
        assert!(f.calls().is_empty());
    }
}
