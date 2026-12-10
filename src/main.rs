use clap::{Parser, Subcommand};
use color_eyre::Result;
use prstat::config::Config;
use std::path::PathBuf;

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

fn main() -> Result<()> {
    color_eyre::config::HookBuilder::default()
        .display_location_section(false)
        .display_env_section(false)
        .install()?;
    let cli = Cli::parse();
    let _cfg = Config::load(cli.config.as_deref())?;
    let _ = cli.command;
    Ok(())
}
