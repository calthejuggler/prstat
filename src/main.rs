use clap::{Parser, Subcommand};
use prstat::config::Config;
use std::path::PathBuf;
use std::process::ExitCode;

/// A board of your open pull requests, sorted by what each needs next.
#[derive(Parser)]
#[command(version, about)]
struct Cli {
    /// Path to config.toml (default: $PRSTAT_CONFIG, then $XDG_CONFIG_HOME/prstat/config.toml)
    #[arg(long, global = true, value_name = "PATH")]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Print PRs grouped by column instead of opening the board
    List {
        /// Print JSON instead of text
        #[arg(long)]
        json: bool,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let _cfg = match Config::load(cli.config.as_deref()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("prstat: {e}");
            return ExitCode::from(2);
        }
    };
    let _ = cli.command;
    ExitCode::SUCCESS
}
