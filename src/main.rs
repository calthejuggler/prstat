use clap::{Parser, Subcommand};
use color_eyre::Result;
use color_eyre::eyre::WrapErr;
use prstat::config::Config;
use prstat::github::{Client, fetch_prs, resolve_token};
use prstat::list;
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
    let cfg = Config::load(cli.config.as_deref())?;
    let client = Client::new(&cfg.api_url, resolve_token()?);
    match cli.command {
        Some(Command::List { json }) => {
            let fetched = fetch_prs(&client, &cfg).wrap_err("could not fetch pull requests")?;
            let cards = list::cards(fetched.prs, &cfg);
            if json {
                println!("{}", list::render_json(&cards));
            } else {
                print!("{}", list::render_text(&cards, &cfg));
            }
        }
        None => {
            // The board arrives in Task 10.
            print!(
                "{}",
                list::render_text(&list::cards(fetch_prs(&client, &cfg)?.prs, &cfg), &cfg)
            );
        }
    }
    Ok(())
}
