# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.2.7](https://github.com/calthejuggler/prstat/releases/tag/v0.2.7) - 2026-12-11

### Added

- reopen the board where you left the cursor
- [**breaking**] sessions only through hooks; retire the built-in tmux code
- Home Manager tmux option; document hooks and prstat-tmux
- attach and status hooks
- prstat-tmux, a companion binary for tmux sessions per PR
- quit after a when running in a tmux popup
- show tmux sessions on cards; document [local]
- a attaches to or starts a PR's tmux session
- start a worktree and tmux session for a PR
- find tmux sessions and worktrees for PRs
- name sessions after the branch
- [local] config for tmux sessions
- fetch each PR's head branch and fork flag
- a dismissed bot review goes to Self-review, not Fix comments
- show cached PRs while the first refresh runs
- per-column colours with checked contrast
- run without a config file
- nix package, home-manager module, readme
- interactive board
- board rendering
- board state and key handling
- prstat list
- ready-for-bot action
- respect GitHub rate limits
- fetch open PRs over GraphQL
- GitHub GraphQL client and token resolution
- column classifier
- PR model and bot comment parsing
- crate layout and config loading

### Fixed

- only moving the cursor cancels the restore
- *(nix)* quote tmux.popupKey and require programs.tmux.enable for it
- keep prstat's variables out of a tmux server prstat-tmux starts
- prstat-tmux switches and closes the popup of its own client
- hook timeouts cover what the hook leaves running
- harden session start after review
- bot threads don't block while the bot is reviewing
- reject empty [bot] strings; strip controls in list --json
- r always re-requests the bot and reports at once; guard R and URLs
- key the cache on whether comments were fetched; list uses it
- only call a search error 'hidden' when it nulled one result
- read api_url's host like the HTTP client does
- tolerate SSO-hidden PRs, safer tokens, clearer board actions
- strip terminal controls from list output; derive JSON rows
- a dismissed review means no verdict
- address final review

### Other

- release with release-plz and attach prebuilt binaries
- build the flake and push it to Cachix
- the board can be given a cursor to restore
- ignore docs/superpowers
- add a state file for the board's cursor
- add TODO.md
- attach for an unconfigured repo runs nothing
- `a` no longer waits behind the status hook
- prstat-tmux looks at panes and repos in parallel
- commands return as soon as they exit
- keep tmux out of the board's doc comment and config example
- drop comments from flake.nix
- add lefthook pre-commit and pre-push hooks
- run fmt, clippy and tests on GitHub Actions
- apply cargo fmt
- shared process runner that can pass env
- MIT licence and repository links
- near-black background and neutral greys
- accurate lookup, costs and keys; help and hints fit the setup
- flake check builds the package and evaluates the HM module
- cheaper pages; cap search pagination
- precise column rules, token sources, r and y details, rate limits
- tolerate new review states; crate metadata and release profile
- size search pages to the PR count; skip unneeded data
- report errors with color-eyre
- initial scaffold
