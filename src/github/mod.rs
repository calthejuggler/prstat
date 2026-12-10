//! Talking to GitHub's GraphQL API.

pub mod client;

pub use client::{Client, GithubError, Graphql, resolve_token};
