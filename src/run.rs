//! Running other programs, behind a trait so tests can fake them.

use std::ffi::OsString;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub trait Run: Send + Sync {
    /// stdout on exit 0; otherwise the first non-empty stderr line, or why
    /// the program couldn't be started. `env` is added to the inherited
    /// environment.
    fn run_env(
        &self,
        program: &str,
        args: &[&str],
        cwd: Option<&Path>,
        env: &[(String, String)],
    ) -> Result<String, String>;

    fn run(&self, program: &str, args: &[&str], cwd: Option<&Path>) -> Result<String, String> {
        self.run_env(program, args, cwd, &[])
    }
}

/// Runs real processes.
pub struct System {
    /// A command still running after this is killed, so a hung `git fetch`
    /// can't stall the session thread.
    pub timeout: Duration,
}

impl Default for System {
    fn default() -> System {
        System {
            timeout: Duration::from_secs(60),
        }
    }
}

impl Run for System {
    fn run_env(
        &self,
        program: &str,
        args: &[&str],
        cwd: Option<&Path>,
        env: &[(String, String)],
    ) -> Result<String, String> {
        let mut cmd = Command::new(program);
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let changes = env_changes(program, std::env::vars_os());
        for k in &changes.remove {
            cmd.env_remove(k);
        }
        cmd.envs(changes.set);
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        cmd.envs(env.iter().map(|(k, v)| (k, v)));
        // Its own process group, so a timeout can stop everything it started.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
        let mut child = cmd.spawn().map_err(|e| format!("{program}: {e}"))?;
        // Each pipe is drained on its own thread so a full one can't stall the child.
        let stdout = drain(child.stdout.take());
        let stderr = drain(child.stderr.take());
        // Waited for on its own thread, so a quick command returns at once.
        let pid = child.id();
        let (done_tx, done) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = done_tx.send(child.wait());
        });
        let status = match done.recv_timeout(self.timeout) {
            Ok(Ok(status)) => status,
            Ok(Err(e)) => return Err(format!("{program}: {e}")),
            Err(_) => {
                kill_group(pid);
                let _ = done.recv();
                return Err(format!(
                    "{program} timed out after {}s",
                    self.timeout.as_secs_f32()
                ));
            }
        };
        // Something it left running in the background may still hold the
        // pipes open; take what's there rather than waiting for it to exit.
        let grace = Instant::now() + PIPE_GRACE;
        let out = stdout.take(grace);
        let err = stderr.take(grace);
        if status.success() {
            Ok(out)
        } else {
            Err(err
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .map_or_else(|| format!("{program} failed ({status})"), str::to_string))
        }
    }
}

/// Values that make git and ssh fail rather than prompt.
const NO_PROMPT: [(&str, &str); 2] = [
    ("GIT_TERMINAL_PROMPT", "0"),
    ("GIT_SSH_COMMAND", "ssh -o BatchMode=yes"),
];

/// How a command's environment differs from ours.
#[derive(Debug, PartialEq)]
struct EnvChanges {
    set: Vec<(&'static str, &'static str)>,
    remove: Vec<OsString>,
}

/// `PRSTAT_*` is for the hook prstat runs, never for what that runs in turn.
/// git gets `NO_PROMPT`: the board owns the terminal, so git and ssh must
/// fail rather than prompt on it. tmux gets none of it, as a server it
/// starts would hand it to every shell inside.
fn env_changes(
    program: &str,
    inherited: impl IntoIterator<Item = (OsString, OsString)>,
) -> EnvChanges {
    let inherited: Vec<_> = inherited.into_iter().collect();
    let has = |k: &str| inherited.iter().find(|(key, _)| key == k).map(|(_, v)| v);
    let mut remove = Vec::new();
    let mut set = Vec::new();
    if program == "tmux" {
        for (k, v) in NO_PROMPT {
            if has(k).is_some_and(|got| got == v) {
                remove.push(k.into());
            }
        }
    } else {
        set.push(NO_PROMPT[0]);
        if has(NO_PROMPT[1].0).is_none() {
            set.push(NO_PROMPT[1]);
        }
    }
    remove.extend(
        inherited
            .iter()
            .filter(|(k, _)| k.to_string_lossy().starts_with("PRSTAT_"))
            .map(|(k, _)| k.clone()),
    );
    EnvChanges { set, remove }
}

/// How long to keep reading output after the program itself has exited.
const PIPE_GRACE: Duration = Duration::from_millis(250);

/// Kills the process group led by `pid`.
fn kill_group(pid: u32) {
    let _ = Command::new("kill")
        .args(["-KILL", "--", &format!("-{pid}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// A pipe being read on its own thread, so a full one can't stall the child.
struct Drain {
    buf: Arc<Mutex<Vec<u8>>>,
    done: Receiver<()>,
}

impl Drain {
    /// What has been read, once the pipe closes or at `deadline`.
    fn take(self, deadline: Instant) -> String {
        let _ = self
            .done
            .recv_timeout(deadline.saturating_duration_since(Instant::now()));
        let buf = self.buf.lock().map(|b| b.clone()).unwrap_or_default();
        String::from_utf8_lossy(&buf).into_owned()
    }
}

fn drain(pipe: Option<impl Read + Send + 'static>) -> Drain {
    let buf = Arc::new(Mutex::new(Vec::new()));
    let (tx, done) = mpsc::channel();
    let shared = Arc::clone(&buf);
    std::thread::spawn(move || {
        if let Some(mut p) = pipe {
            let mut chunk = [0u8; 8192];
            loop {
                match p.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => match shared.lock() {
                        Ok(mut b) => b.extend_from_slice(&chunk[..n]),
                        Err(_) => break,
                    },
                }
            }
        }
        let _ = tx.send(());
    });
    Drain { buf, done }
}

/// Canned results keyed by `"program arg1 arg2@cwd"` (`@-` without a cwd).
/// Unknown commands fail with `not faked`. Every call is recorded.
#[cfg(test)]
#[derive(Default)]
pub struct Fake {
    pub results: std::collections::HashMap<String, Result<String, String>>,
    pub calls: std::sync::Mutex<Vec<String>>,
    pub envs: std::sync::Mutex<Vec<Vec<(String, String)>>>,
    pub delays: std::collections::HashMap<String, Duration>,
}

#[cfg(test)]
impl Fake {
    pub fn key(program: &str, args: &[&str], cwd: Option<&str>) -> String {
        format!("{program} {}@{}", args.join(" "), cwd.unwrap_or("-"))
    }

    pub fn ok(mut self, key: &str, out: &str) -> Fake {
        self.results.insert(key.into(), Ok(out.into()));
        self
    }

    pub fn err(mut self, key: &str, msg: &str) -> Fake {
        self.results.insert(key.into(), Err(msg.into()));
        self
    }

    /// Makes `key` take `d` before answering.
    pub fn slow(mut self, key: &str, d: Duration) -> Fake {
        self.delays.insert(key.into(), d);
        self
    }

    pub fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    /// The env of each call, in order.
    pub fn envs(&self) -> Vec<Vec<(String, String)>> {
        self.envs.lock().unwrap().clone()
    }
}

#[cfg(test)]
impl Run for Fake {
    fn run_env(
        &self,
        program: &str,
        args: &[&str],
        cwd: Option<&Path>,
        env: &[(String, String)],
    ) -> Result<String, String> {
        let cwd = cwd.map(|p| p.display().to_string());
        let key = Fake::key(program, args, cwd.as_deref());
        self.calls.lock().unwrap().push(key.clone());
        self.envs.lock().unwrap().push(env.to_vec());
        if let Some(d) = self.delays.get(&key) {
            std::thread::sleep(*d);
        }
        self.results
            .get(&key)
            .cloned()
            .unwrap_or_else(|| Err("not faked".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(pairs: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect()
    }

    #[test]
    fn prstat_vars_never_pass_on() {
        let c = env_changes("git", vars(&[("PRSTAT_REPO", "o/r"), ("HOME", "/h")]));
        assert_eq!(c.remove, vec![OsString::from("PRSTAT_REPO")]);
    }

    #[test]
    fn git_gets_no_prompt_settings() {
        let c = env_changes("git", vars(&[]));
        assert_eq!(
            c.set,
            vec![
                ("GIT_TERMINAL_PROMPT", "0"),
                ("GIT_SSH_COMMAND", "ssh -o BatchMode=yes")
            ]
        );
        let c = env_changes("git", vars(&[("GIT_SSH_COMMAND", "mine")]));
        assert_eq!(c.set, vec![("GIT_TERMINAL_PROMPT", "0")]);
    }

    #[test]
    fn tmux_gets_none_of_ours() {
        let c = env_changes(
            "tmux",
            vars(&[
                ("GIT_TERMINAL_PROMPT", "0"),
                ("GIT_SSH_COMMAND", "ssh -o BatchMode=yes"),
                ("PRSTAT_BRANCH", "b"),
            ]),
        );
        assert!(c.set.is_empty());
        assert_eq!(
            c.remove,
            vec![
                OsString::from("GIT_TERMINAL_PROMPT"),
                OsString::from("GIT_SSH_COMMAND"),
                OsString::from("PRSTAT_BRANCH"),
            ]
        );
        let c = env_changes("tmux", vars(&[("GIT_SSH_COMMAND", "mine")]));
        assert!(c.remove.is_empty());
    }

    #[test]
    fn system_passes_env() {
        let out = System::default()
            .run_env(
                "sh",
                &["-c", "printf %s \"$X\""],
                None,
                &[("X".into(), "hi".into())],
            )
            .unwrap();
        assert_eq!(out, "hi");
    }

    #[test]
    fn fake_records_env() {
        let f = Fake::default().ok(&Fake::key("p", &[], None), "");
        f.run_env("p", &[], None, &[("A".into(), "1".into())])
            .unwrap();
        assert_eq!(f.envs(), vec![vec![("A".to_string(), "1".to_string())]]);
    }

    #[test]
    fn git_never_prompts() {
        let out = System::default()
            .run("sh", &["-c", "echo $GIT_TERMINAL_PROMPT"], None)
            .unwrap();
        assert_eq!(out.trim(), "0");
    }

    #[test]
    fn hung_command_times_out() {
        let r = System {
            timeout: Duration::from_millis(200),
        };
        let t = std::time::Instant::now();
        let e = r.run("sleep", &["5"], None).unwrap_err();
        assert!(e.contains("timed out"), "{e}");
        assert!(t.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn background_child_holding_stdout_does_not_block() {
        let t = std::time::Instant::now();
        let out = System::default()
            .run("sh", &["-c", "echo hi; sleep 5 &"], None)
            .unwrap();
        assert_eq!(out, "hi\n");
        assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
    }

    #[test]
    fn timeout_kills_the_whole_process_group() {
        let dir = std::env::temp_dir().join(format!("prstat-run-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pidfile = dir.join("pid");
        let script = format!("sleep 30 & echo $! > '{}'; wait", pidfile.display());
        let r = System {
            timeout: Duration::from_millis(300),
        };
        assert!(r.run("sh", &["-c", &script], None).is_err());
        let pid = std::fs::read_to_string(&pidfile).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        let alive = std::process::Command::new("kill")
            .args(["-0", pid.trim()])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(!alive, "background child {pid} survived the timeout");
    }

    #[test]
    fn quick_commands_return_quickly() {
        let r = System::default();
        let t = std::time::Instant::now();
        for _ in 0..20 {
            r.run("true", &[], None).unwrap();
        }
        assert!(
            t.elapsed() < Duration::from_millis(250),
            "{:?}",
            t.elapsed()
        );
    }

    #[test]
    fn stderr_first_line_is_the_error() {
        let e = System::default()
            .run(
                "sh",
                &["-c", "echo >&2; echo 'fatal: nope' >&2; exit 1"],
                None,
            )
            .unwrap_err();
        assert_eq!(e, "fatal: nope");
    }
}
