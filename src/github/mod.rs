//! Talking to GitHub's GraphQL API.

pub mod actions;
pub mod client;
pub mod fetch;

pub use actions::{Done, make_ready};
pub use client::{Client, GithubError, Graphql, resolve_token, token_file_warning};
pub use fetch::{Fetched, Fetcher, RateLimit, fetch_prs, needs_comments};

#[cfg(test)]
pub mod testutil {
    use super::{GithubError, Graphql};
    use serde_json::Value;
    use std::cell::RefCell;
    use std::collections::VecDeque;

    /// Replays scripted responses in order and records every call.
    #[derive(Default)]
    pub struct FakeApi {
        pub responses: RefCell<VecDeque<Result<Value, GithubError>>>,
        pub calls: RefCell<Vec<(String, Value)>>,
    }

    impl FakeApi {
        pub fn new(responses: Vec<Result<Value, GithubError>>) -> FakeApi {
            FakeApi {
                responses: RefCell::new(responses.into()),
                calls: RefCell::default(),
            }
        }

        pub fn ok(responses: &[&str]) -> FakeApi {
            FakeApi::new(
                responses
                    .iter()
                    .map(|r| Ok(serde_json::from_str(r).unwrap()))
                    .collect(),
            )
        }

        pub fn call(&self, i: usize) -> (String, Value) {
            self.calls.borrow()[i].clone()
        }

        pub fn call_count(&self) -> usize {
            self.calls.borrow().len()
        }
    }

    impl Graphql for FakeApi {
        fn graphql(&self, query: &str, variables: Value) -> Result<Value, GithubError> {
            self.calls.borrow_mut().push((query.to_string(), variables));
            self.responses
                .borrow_mut()
                .pop_front()
                .expect("FakeApi ran out of responses")
        }
    }
}
