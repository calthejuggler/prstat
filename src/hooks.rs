//! The `attach` and `status` hooks: the commands' environment, and reading
//! what they print.

use crate::config::LocalConfig;
use crate::model::PullRequest;
use crate::run::Run;
use std::collections::BTreeMap;

/// What the status hook says about a branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Marker {
    /// Something is working on it right now.
    Active,
    /// Something exists for it, but nothing is working on it.
    Idle,
}

/// Markers by `(owner/name lowercased, branch)`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Markers(BTreeMap<(String, String), Marker>);

impl Markers {
    /// Status hook output: `owner/name<TAB>branch<TAB>active|idle` lines.
    /// Other lines are ignored.
    pub fn parse(out: &str) -> Markers {
        Markers(
            out.lines()
                .filter_map(|l| {
                    let [repo, branch, state] = l.split('\t').collect::<Vec<_>>()[..] else {
                        return None;
                    };
                    let marker = match state.trim() {
                        "active" => Marker::Active,
                        "idle" => Marker::Idle,
                        _ => return None,
                    };
                    Some(((repo.to_lowercase(), branch.to_string()), marker))
                })
                .collect(),
        )
    }

    /// The PR's marker. None for a fork PR: its branch name says nothing
    /// about local branches of the same name (often `main`).
    pub fn for_pr(&self, pr: &PullRequest) -> Option<Marker> {
        if pr.is_cross_repository {
            return None;
        }
        self.0
            .get(&(pr.repo.to_lowercase(), pr.head_ref.clone()))
            .copied()
    }
}

/// `PRSTAT_REPOS`: one `owner/name<TAB>path` line per `[local.repos]` entry.
pub fn repos_env(local: &LocalConfig) -> (String, String) {
    let lines = local
        .repos
        .iter()
        .map(|(repo, path)| format!("{repo}\t{}\n", path.display()))
        .collect();
    ("PRSTAT_REPOS".into(), lines)
}

/// Everything the attach hook gets about `pr`.
pub fn attach_env(pr: &PullRequest, local: &LocalConfig) -> Vec<(String, String)> {
    let path = local
        .repo_path(&pr.repo)
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    [
        ("PRSTAT_REPO", pr.repo.clone()),
        ("PRSTAT_NUMBER", pr.number.to_string()),
        ("PRSTAT_BRANCH", pr.head_ref.clone()),
        ("PRSTAT_URL", pr.url.clone()),
        ("PRSTAT_FORK", pr.is_cross_repository.to_string()),
        ("PRSTAT_REPO_PATH", path),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .chain([repos_env(local)])
    .collect()
}

/// Runs the attach hook: its last non-empty stdout line, or why it failed.
pub fn run_attach(run: &dyn Run, cmd: &str, env: &[(String, String)]) -> Result<String, String> {
    let out = run.run_env("sh", &["-c", cmd], None, env)?;
    Ok(out
        .lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty())
        .unwrap_or("attach done")
        .to_string())
}

/// Runs the status hook.
pub fn run_status(run: &dyn Run, cmd: &str, env: &[(String, String)]) -> Result<Markers, String> {
    run.run_env("sh", &["-c", cmd], None, env)
        .map(|out| Markers::parse(&out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::testutil::pr;
    use crate::run::Fake;
    use std::path::PathBuf;

    #[test]
    fn parse_status_lines() {
        let m = Markers::parse("O/R\tfeat/x\tactive\no/r\tother\tidle\njunk\no/r\tz\tbusy\n\n");
        let p = pr();
        assert_eq!(m.for_pr(&p), Some(Marker::Active));
        let mut q = pr();
        q.head_ref = "other".into();
        assert_eq!(m.for_pr(&q), Some(Marker::Idle));
        q.head_ref = "z".into();
        assert_eq!(m.for_pr(&q), None);
    }

    #[test]
    fn fork_never_marked() {
        let m = Markers::parse("o/r\tfeat/x\tactive\n");
        let mut p = pr();
        p.is_cross_repository = true;
        assert_eq!(m.for_pr(&p), None);
    }

    fn local() -> LocalConfig {
        let mut l = LocalConfig::default();
        l.repos.insert("o/r".into(), PathBuf::from("/r"));
        l.repos.insert("a/b".into(), PathBuf::from("/b"));
        l
    }

    #[test]
    fn repos_env_lines() {
        assert_eq!(
            repos_env(&local()),
            ("PRSTAT_REPOS".to_string(), "a/b\t/b\no/r\t/r\n".to_string())
        );
    }

    #[test]
    fn attach_env_values() {
        let p = pr();
        let env: BTreeMap<String, String> = attach_env(&p, &local()).into_iter().collect();
        assert_eq!(env["PRSTAT_REPO"], "o/r");
        assert_eq!(env["PRSTAT_NUMBER"], "1");
        assert_eq!(env["PRSTAT_BRANCH"], "feat/x");
        assert_eq!(env["PRSTAT_URL"], p.url);
        assert_eq!(env["PRSTAT_FORK"], "false");
        assert_eq!(env["PRSTAT_REPO_PATH"], "/r");
        assert_eq!(env["PRSTAT_REPOS"], "a/b\t/b\no/r\t/r\n");
        let env: BTreeMap<String, String> = attach_env(&p, &LocalConfig::default())
            .into_iter()
            .collect();
        assert_eq!(env["PRSTAT_REPO_PATH"], "");
    }

    fn sh(cmd: &str) -> String {
        Fake::key("sh", &["-c", cmd], None)
    }

    #[test]
    fn attach_message_is_last_line() {
        let f = Fake::default().ok(&sh("go"), "a\nb\n\n");
        assert_eq!(run_attach(&f, "go", &[]).unwrap(), "b");
        let f = Fake::default().ok(&sh("go"), "");
        assert_eq!(run_attach(&f, "go", &[]).unwrap(), "attach done");
        let f = Fake::default().err(&sh("go"), "nope");
        assert_eq!(run_attach(&f, "go", &[]).unwrap_err(), "nope");
    }

    #[test]
    fn hooks_get_env() {
        let f = Fake::default().ok(&sh("go"), "");
        let env = vec![("K".to_string(), "v".to_string())];
        run_attach(&f, "go", &env).unwrap();
        assert_eq!(f.envs(), vec![env]);
    }

    #[test]
    fn status_parses_output() {
        let f = Fake::default().ok(&sh("st"), "o/r\tfeat/x\tidle\n");
        let m = run_status(&f, "st", &[]).unwrap();
        assert_eq!(m.for_pr(&pr()), Some(Marker::Idle));
    }
}
