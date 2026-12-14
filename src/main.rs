use clap::{Parser, Subcommand};
use color_eyre::Result;
use color_eyre::eyre::WrapErr;
use prstat::cache;
use prstat::config::{Config, TokenSource};
use prstat::github::{Client, Fetcher, resolve_token, token_file_warning};
use prstat::list;
use std::path::PathBuf;

/// A board of your open pull requests, sorted by what each needs next.
#[derive(Parser)]
#[command(version, about)]
struct Cli {
    /// Path to config.toml. Without it: $PRSTAT_CONFIG if set, else the first
    /// that exists of $XDG_CONFIG_HOME/prstat/config.toml and
    /// ~/.config/prstat/config.toml. With no file, every repo is searched.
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
    for w in &cfg.warnings {
        eprintln!("prstat: {w}");
    }
    if let Some(TokenSource::File(path)) = &cfg.token
        && let Some(w) = token_file_warning(path)
    {
        eprintln!("prstat: {w}");
    }
    let client = Client::new(
        &cfg.api_url,
        resolve_token(&cfg.api_url, cfg.token.as_ref())?,
    );
    match cli.command {
        Some(Command::List { json }) => {
            // The cache only sizes the request here; the output is always fresh.
            let cache_file = cache::default_path();
            let cached = cache_file
                .as_deref()
                .and_then(|p| cache::load(p, &cache::cache_key(&cfg)));
            let mut fetcher =
                cached.map_or_else(Fetcher::default, |c| Fetcher::expecting(c.prs.len() as u64));
            let fetched = fetcher
                .fetch(&client, &cfg)
                .wrap_err("could not fetch pull requests")?;
            if let Some(path) = &cache_file {
                cache::store(path, &cfg, &fetched.prs);
            }
            if fetched.hidden > 0 {
                eprintln!(
                    "prstat: {} PR(s) hidden; your token may not be SSO-authorized for their organization",
                    fetched.hidden
                );
            }
            let cards = list::cards(fetched.prs, &cfg);
            if json {
                println!("{}", list::render_json(&cards));
            } else {
                print!("{}", list::render_text(&cards, &cfg));
            }
        }
        None => prstat::tui::run(cfg, client).wrap_err("the board stopped unexpectedly")?,
    }
    Ok(())
}
