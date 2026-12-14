//! prstat-tmux: plugs tmux sessions and git worktrees into prstat's hooks.
//!
//! ```toml
//! [hooks]
//! attach = "prstat-tmux attach"
//! status = "prstat-tmux status"
//! ```

use clap::{Parser, Subcommand};
use prstat::run::{Run, System};
use prstat::tmux::scan::scan;
use prstat::tmux::send::{parse_choices, render, send};
use prstat::tmux::template::{KEYS, check};
use prstat::tmux::{Settings, Target, attach, in_popup, repos_from_env, status_lines};
use std::io::Write;
use std::process::ExitCode;

/// A tmux session and git worktree per pull request, for prstat's hooks.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Print `owner/name<TAB>branch<TAB>active|idle` for each branch with a
    /// tmux pane in it (active) or a worktree of a PRSTAT_REPOS repo (idle)
    Status,
    /// Switch to the PR's tmux session, first making its worktree and
    /// session if needed. Reads PRSTAT_REPO, PRSTAT_NUMBER, PRSTAT_BRANCH,
    /// PRSTAT_FORK and PRSTAT_REPO_PATH. In a tmux popup, closes it after.
    Attach {
        /// Run in a new session. Placeholders: {repo} {repo_path} {branch}
        /// {number} {name}, each shell-quoted
        #[arg(long, default_value = "claude")]
        command: String,
        /// Where a new worktree goes
        #[arg(long, default_value = "{repo_path}/.claude/worktrees/{name}")]
        worktree_dir: String,
        /// A new session's name
        #[arg(long, default_value = "{name}")]
        session_name: String,
    },
    #[command(
        about = "Type a filled-in template into the PR's live tmux pane, then press Enter. Placeholders: {repo} {number} {branch} {url} {choices}"
    )]
    Send {
        #[arg(
            long,
            conflicts_with = "text",
            required_unless_present = "text",
            help = "Read the template from this file"
        )]
        file: Option<String>,
        #[arg(long, help = "The template itself")]
        text: Option<String>,
        #[arg(long, help = "Paste without pressing Enter")]
        no_submit: bool,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli.command, &System::default()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn run(command: Command, sys: &dyn Run) -> Result<(), String> {
    let mut out = std::io::stdout();
    match command {
        Command::Status => {
            let repos = repos_from_env(&std::env::var("PRSTAT_REPOS").unwrap_or_default());
            let lines = status_lines(&scan(sys, &repos));
            out.write_all(lines.as_bytes()).map_err(|e| e.to_string())?;
        }
        Command::Attach {
            command,
            worktree_dir,
            session_name,
        } => {
            let template = |t: String| expand_home(&t);
            let settings = Settings {
                command,
                worktree_dir: template(worktree_dir),
                session_name,
            };
            for (flag, t) in [
                ("--command", &settings.command),
                ("--worktree-dir", &settings.worktree_dir),
                ("--session-name", &settings.session_name),
            ] {
                check(t, KEYS).map_err(|e| format!("{flag}: {e}"))?;
            }
            let target = Target::from_env(|k| std::env::var(k).ok())?;
            let tmux = std::env::var_os("TMUX");
            let in_tmux = tmux.as_deref().is_some_and(|v| !v.is_empty());
            let done = attach(sys, &settings, &target, in_tmux)?;
            // The message must reach prstat before the popup (and prstat
            // with it) goes away.
            writeln!(out, "{}", done.message).map_err(|e| e.to_string())?;
            out.flush().map_err(|e| e.to_string())?;
            let pane = std::env::var_os("TMUX_PANE");
            // The switch worked; a popup that won't close is not worth an error.
            if let Some(client) = &done.client
                && in_popup(tmux.as_deref(), pane.as_deref())
            {
                let _ = sys.run("tmux", &["display-popup", "-C", "-c", client], None);
            }
        }
        Command::Send {
            file,
            text,
            no_submit,
        } => {
            let template = match (file, text) {
                (Some(path), _) => {
                    let path = expand_home(&path);
                    std::fs::read_to_string(&path).map_err(|e| format!("can't read {path}: {e}"))?
                }
                (None, Some(text)) => text,
                (None, None) => return Err("give --file or --text".into()),
            };
            let target = Target::from_env(|k| std::env::var(k).ok())?;
            let var = |k: &str| std::env::var(k).unwrap_or_default();
            let repos = repos_from_env(&var("PRSTAT_REPOS"));
            let choices = parse_choices(&var("PRSTAT_CHOICES"));
            let text = render(&template, &target, &var("PRSTAT_URL"), &choices);
            let scratch =
                std::env::temp_dir().join(format!("prstat-send-{}.txt", std::process::id()));
            let message = send(sys, &target, &repos, &text, !no_submit, &scratch)?;
            writeln!(out, "{message}").map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// `~` at the start of a template means the home directory.
fn expand_home(t: &str) -> String {
    match (t.strip_prefix('~'), std::env::var("HOME")) {
        (Some(rest), Ok(home)) if rest.is_empty() || rest.starts_with('/') => {
            format!("{home}{rest}")
        }
        _ => t.to_string(),
    }
}
