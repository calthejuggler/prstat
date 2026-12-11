//! Running `tmux` and `git`, behind a trait so tests can fake them.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub trait Run: Send + Sync {
    /// stdout on exit 0; otherwise the first non-empty stderr line, or why
    /// the program couldn't be started.
    fn run(&self, program: &str, args: &[&str], cwd: Option<&Path>) -> Result<String, String>;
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
    fn run(&self, program: &str, args: &[&str], cwd: Option<&Path>) -> Result<String, String> {
        let mut cmd = Command::new(program);
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // The board owns the terminal: git and ssh must fail rather than
            // prompt on it for credentials or host keys.
            .env("GIT_TERMINAL_PROMPT", "0");
        if std::env::var_os("GIT_SSH_COMMAND").is_none() {
            cmd.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
        }
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        let mut child = cmd.spawn().map_err(|e| format!("{program}: {e}"))?;
        // Each pipe is drained on its own thread so a full one can't stall the child.
        let stdout = drain(child.stdout.take());
        let stderr = drain(child.stderr.take());
        let deadline = Instant::now() + self.timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Ok(None) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!(
                        "{program} timed out after {}s",
                        self.timeout.as_secs_f32()
                    ));
                }
                Err(e) => return Err(format!("{program}: {e}")),
            }
        };
        let out = stdout.join().unwrap_or_default();
        let err = stderr.join().unwrap_or_default();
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

fn drain(pipe: Option<impl Read + Send + 'static>) -> JoinHandle<String> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut p) = pipe {
            let _ = p.read_to_end(&mut buf);
        }
        String::from_utf8_lossy(&buf).into_owned()
    })
}

/// Canned results keyed by `"program arg1 arg2@cwd"` (`@-` without a cwd).
/// Unknown commands fail with `not faked`. Every call is recorded.
#[cfg(test)]
#[derive(Default)]
pub struct Fake {
    pub results: std::collections::HashMap<String, Result<String, String>>,
    pub calls: std::sync::Mutex<Vec<String>>,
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

    pub fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

#[cfg(test)]
impl Run for Fake {
    fn run(&self, program: &str, args: &[&str], cwd: Option<&Path>) -> Result<String, String> {
        let cwd = cwd.map(|p| p.display().to_string());
        let key = Fake::key(program, args, cwd.as_deref());
        self.calls.lock().unwrap().push(key.clone());
        self.results
            .get(&key)
            .cloned()
            .unwrap_or_else(|| Err("not faked".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
