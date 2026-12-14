use super::Target;
use super::scan::{Presence, scan};
use crate::run::Run;
use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    pub count: String,
    pub name: String,
    pub description: String,
}

pub fn parse_choices(env: &str) -> Vec<Choice> {
    env.lines()
        .filter_map(|l| {
            let mut parts = l.splitn(3, '\t');
            let count = parts.next()?;
            let name = parts.next()?;
            let description = parts.next()?;
            (!count.is_empty() && !name.is_empty()).then(|| Choice {
                count: count.into(),
                name: name.into(),
                description: description.into(),
            })
        })
        .collect()
}

pub fn render(template: &str, target: &Target, url: &str, choices: &[Choice]) -> String {
    let choices = choices
        .iter()
        .map(|c| {
            if c.description.is_empty() {
                format!("- {} × {}", c.count, c.name)
            } else {
                format!("- {} × {}: {}", c.count, c.name, c.description)
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let number = target.number.to_string();
    let values: [(&str, &str); 5] = [
        ("{repo}", &target.repo),
        ("{number}", &number),
        ("{branch}", &target.branch),
        ("{url}", url),
        ("{choices}", &choices),
    ];
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        match values.iter().find(|(k, _)| rest.starts_with(k)) {
            Some((k, v)) => {
                out.push_str(v);
                rest = &rest[k.len()..];
            }
            None => {
                out.push('{');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

pub const SHELLS: &[&str] = &[
    "sh",
    "bash",
    "zsh",
    "fish",
    "dash",
    "nu",
    "ksh",
    "mksh",
    "tcsh",
    "csh",
    "elvish",
    "xonsh",
    "pwsh",
    "ion",
    "ssh",
    "mosh-client",
];

pub const SUBMIT_DELAY: Duration = Duration::from_millis(300);

fn buffer() -> String {
    format!("prstat-send-{}", std::process::id())
}

pub fn scratch_path(runtime_dir: Option<String>) -> PathBuf {
    let dir = runtime_dir
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    dir.join(format!("prstat-send-{}-{nanos}.txt", std::process::id()))
}

pub fn pick_pane(panes: &str, preferred: &str) -> Result<String, String> {
    let panes: Vec<(&str, &str)> = panes.lines().filter_map(|l| l.split_once('\t')).collect();
    let is_shell = |cmd: &str| SHELLS.contains(&cmd);
    if panes
        .iter()
        .any(|(id, cmd)| *id == preferred && !is_shell(cmd))
    {
        return Ok(preferred.to_string());
    }
    let others: Vec<&str> = panes
        .iter()
        .filter(|(_, cmd)| !is_shell(cmd))
        .map(|(id, _)| *id)
        .collect();
    match others[..] {
        [] => Err("only shell panes in this session; not sending".into()),
        [one] => Ok(one.to_string()),
        _ => Err("several panes in this session; focus the one to send to".into()),
    }
}

pub fn send(
    run: &dyn Run,
    target: &Target,
    repos: &BTreeMap<String, PathBuf>,
    text: &str,
    submit: bool,
    scratch: &Path,
) -> Result<String, String> {
    if target.fork {
        return Err("can't send to PRs from forks".into());
    }
    let Some(Presence::Live {
        target: preferred,
        session,
    }) = scan(run, repos).get(&target.repo, &target.branch).cloned()
    else {
        return Err(format!(
            "no tmux pane for {}#{}; press a first",
            target.repo, target.number
        ));
    };
    let panes = run.run(
        "tmux",
        &[
            "list-panes",
            "-s",
            "-t",
            &preferred,
            "-F",
            "#{pane_id}\t#{pane_current_command}",
        ],
        None,
    )?;
    let pane = pick_pane(&panes, &preferred)?;
    let buffer = buffer();
    write_scratch(scratch, text)?;
    let path = scratch.display().to_string();
    let loaded = run.run("tmux", &["load-buffer", "-b", &buffer, &path], None);
    let _ = std::fs::remove_file(scratch);
    loaded?;
    run.run(
        "tmux",
        &["paste-buffer", "-p", "-d", "-b", &buffer, "-t", &pane],
        None,
    )?;
    if submit {
        std::thread::sleep(SUBMIT_DELAY);
        run.run("tmux", &["send-keys", "-t", &pane, "Enter"], None)?;
    }
    Ok(format!("sent to {session}"))
}

fn write_scratch(scratch: &Path, text: &str) -> Result<(), String> {
    let fail = |e: std::io::Error| format!("can't write {}: {e}", scratch.display());
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(scratch)
        .map_err(fail)?;
    let written = file.write_all(text.as_bytes()).map_err(fail);
    if written.is_err() {
        let _ = std::fs::remove_file(scratch);
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run::Fake;
    use crate::tmux::scan::PANE_FORMAT;

    fn target() -> Target {
        Target {
            repo: "O/R".into(),
            number: 7,
            branch: "feat/x".into(),
            fork: false,
            repo_path: Some(PathBuf::from("/r")),
        }
    }

    fn choices() -> Vec<Choice> {
        parse_choices("2\tcode\td\n1\ttest\t\njunk\n")
    }

    #[test]
    fn parse_choices_lines() {
        assert_eq!(
            choices(),
            vec![
                Choice {
                    count: "2".into(),
                    name: "code".into(),
                    description: "d".into(),
                },
                Choice {
                    count: "1".into(),
                    name: "test".into(),
                    description: "".into(),
                },
            ]
        );
    }

    #[test]
    fn render_fills_placeholders() {
        let out = render(
            "{repo}#{number} {branch} {url}\n{choices}",
            &target(),
            "U",
            &choices(),
        );
        assert_eq!(out, "O/R#7 feat/x U\n- 2 × code: d\n- 1 × test");
    }

    #[test]
    fn render_leaves_other_braces() {
        let t = "{\"a\": {x}} {}";
        assert_eq!(render(t, &target(), "U", &choices()), t);
    }

    #[test]
    fn render_does_not_expand_values() {
        let mut t = target();
        t.branch = "{url}".into();
        assert_eq!(render("{branch} {url}", &t, "U", &[]), "{url} U");
    }

    #[test]
    fn render_empty_choices() {
        assert_eq!(render("a{choices}b", &target(), "U", &[]), "ab");
    }

    #[test]
    fn prefers_non_shell_pane() {
        assert_eq!(pick_pane("%1\tzsh\n%2\tclaude\n", "%1"), Ok("%2".into()));
        assert_eq!(pick_pane("%1\tnode\n%2\tzsh\n", "%1"), Ok("%1".into()));
    }

    #[test]
    fn refuses_shell_only_session() {
        assert_eq!(
            pick_pane("%1\tzsh\n%2\tbash\n", "%1"),
            Err("only shell panes in this session; not sending".into())
        );
    }

    #[test]
    fn refuses_ssh_and_other_programs_that_run_enter() {
        assert_eq!(
            pick_pane("%1\tssh\n%2\tmosh-client\n%3\tpwsh\n", "%1"),
            Err("only shell panes in this session; not sending".into())
        );
        assert_eq!(pick_pane("%1\tssh\n%2\tvim\n", "%1"), Ok("%2".into()));
    }

    #[test]
    fn refuses_ambiguous() {
        assert_eq!(
            pick_pane("%1\tzsh\n%2\tclaude\n%3\tvim\n", "%1"),
            Err("several panes in this session; focus the one to send to".into())
        );
    }

    const LIST: &str = "tmux list-panes -s -t %1 -F #{pane_id}\t#{pane_current_command}@-";

    fn live_fake() -> Fake {
        Fake::default()
            .ok(
                &format!("tmux list-panes -a -F {PANE_FORMAT}@-"),
                "%1\ts\t1\t/w\n",
            )
            .ok(
                &Fake::key("git", &["rev-parse", "--abbrev-ref", "HEAD"], Some("/w")),
                "feat/x\n",
            )
            .ok(
                &Fake::key("git", &["remote", "get-url", "origin"], Some("/w")),
                "git@github.com:o/r.git\n",
            )
            .ok(LIST, "%1\tclaude\n")
    }

    fn scratch(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "prstat-send-test-{}-{name}.txt",
            std::process::id()
        ))
    }

    fn with_delivery(f: Fake, scratch: &Path) -> Fake {
        let path = scratch.display().to_string();
        let buffer = format!("prstat-send-{}", std::process::id());
        let load = Fake::key("tmux", &["load-buffer", "-b", &buffer, &path], None);
        f.ok(&load, "")
            .ok(
                &Fake::key(
                    "tmux",
                    &["paste-buffer", "-p", "-d", "-b", &buffer, "-t", "%1"],
                    None,
                ),
                "",
            )
            .ok(
                &Fake::key("tmux", &["send-keys", "-t", "%1", "Enter"], None),
                "",
            )
    }

    #[test]
    fn send_pastes_then_submits() {
        let path = scratch("submit");
        let f = with_delivery(live_fake(), &path);
        let out = send(&f, &target(), &BTreeMap::new(), "hello", true, &path);
        assert_eq!(out, Ok("sent to s".into()));
        let calls = f.calls();
        let last: Vec<&str> = calls[calls.len() - 3..]
            .iter()
            .map(|c| c.split(' ').nth(1).unwrap())
            .collect();
        assert_eq!(last, vec!["load-buffer", "paste-buffer", "send-keys"]);
        assert!(calls.iter().any(|c| c == LIST));
        assert!(!path.exists());
    }

    #[test]
    fn send_no_submit() {
        let path = scratch("nosubmit");
        let f = with_delivery(live_fake(), &path);
        let out = send(&f, &target(), &BTreeMap::new(), "hello", false, &path);
        assert_eq!(out, Ok("sent to s".into()));
        let calls = f.calls();
        assert!(calls.last().unwrap().contains("paste-buffer"));
        assert!(!calls.iter().any(|c| c.contains("send-keys")));
        assert!(!path.exists());
    }

    #[test]
    fn send_refuses_existing_scratch() {
        let path = scratch("exists");
        std::fs::write(&path, "mine").unwrap();
        let f = with_delivery(live_fake(), &path);
        let out = send(&f, &target(), &BTreeMap::new(), "hello", true, &path);
        let kept = std::fs::read_to_string(&path);
        let _ = std::fs::remove_file(&path);
        assert!(out.is_err());
        assert_eq!(kept.unwrap(), "mine");
        assert!(!f.calls().iter().any(|c| c.contains("-buffer")));
    }

    #[test]
    fn scratch_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let path = scratch("private");
        write_scratch(&path, "hello").unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        let text = std::fs::read_to_string(&path);
        let _ = std::fs::remove_file(&path);
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(text.unwrap(), "hello");
    }

    #[test]
    fn scratch_path_prefers_runtime_dir() {
        let p = scratch_path(Some("/run/user/1".into()));
        assert_eq!(p.parent(), Some(Path::new("/run/user/1")));
        let name = p.file_name().unwrap().to_str().unwrap();
        let prefix = format!("prstat-send-{}-", std::process::id());
        assert!(
            name.starts_with(&prefix) && name.ends_with(".txt"),
            "{name}"
        );
        assert_ne!(name, format!("{prefix}.txt"));
        assert_eq!(
            scratch_path(Some(String::new())).parent(),
            Some(std::env::temp_dir().as_path())
        );
        assert_eq!(
            scratch_path(None).parent(),
            Some(std::env::temp_dir().as_path())
        );
    }

    #[test]
    fn send_removes_scratch_on_failure() {
        let path = scratch("fail");
        let f = live_fake();
        let out = send(&f, &target(), &BTreeMap::new(), "hello", true, &path);
        assert!(out.is_err());
        assert!(!path.exists());
    }

    #[test]
    fn send_needs_live_pane() {
        let path = scratch("nolive");
        let f = Fake::default();
        let e = send(&f, &target(), &BTreeMap::new(), "hello", true, &path).unwrap_err();
        assert_eq!(e, "no tmux pane for O/R#7; press a first");
        assert!(!path.exists());
    }

    #[test]
    fn send_refuses_fork() {
        let mut t = target();
        t.fork = true;
        let f = live_fake();
        let e = send(&f, &t, &BTreeMap::new(), "hello", true, &scratch("fork")).unwrap_err();
        assert_eq!(e, "can't send to PRs from forks");
        assert!(f.calls().is_empty());
    }
}
