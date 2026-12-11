//! prstat's library: fetching, sorting and showing your open pull requests.
//! `main.rs` is the command line on top.

pub mod bot;
pub mod cache;
pub mod classify;
pub mod config;
pub mod github;
pub mod hooks;
pub mod list;
pub mod model;
pub mod run;
pub mod state;
pub mod tmux;
pub mod tui;
