//! Running `tmux` and `git`, behind a trait so tests can fake them.

use std::path::Path;
use std::process::{Command, Stdio};

pub trait Run: Send + Sync {
    /// stdout on exit 0; otherwise the first non-empty stderr line, or why
    /// the program couldn't be started.
    fn run(&self, program: &str, args: &[&str], cwd: Option<&Path>) -> Result<String, String>;
}

/// Runs real processes.
pub struct System;

impl Run for System {
    fn run(&self, program: &str, args: &[&str], cwd: Option<&Path>) -> Result<String, String> {
        let mut cmd = Command::new(program);
        cmd.args(args).stdin(Stdio::null());
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        let out = cmd.output().map_err(|e| format!("{program}: {e}"))?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        } else {
            let err = String::from_utf8_lossy(&out.stderr);
            Err(err
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .map_or_else(
                    || format!("{program} failed ({})", out.status),
                    str::to_string,
                ))
        }
    }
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
