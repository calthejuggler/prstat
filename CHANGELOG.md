# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.2.11](https://github.com/calthejuggler/prstat/compare/v0.2.10...v0.2.11) - 2026-12-14

### Added

- *(tmux)* send a filled-in template to the PR's pane
- *(tui)* run custom commands for the selected PR
- *(tui)* add a picker and keys for custom commands
- *(hooks)* build the environment for custom commands
- *(config)* add [[commands]] with optional choices

### Fixed

- *(config)* reject tabs and newlines in choice names and descriptions
- *(tmux)* write the send scratch file privately and skip more shells

### Other

- *(readme)* spell out the command picker keys and choice text rules
- *(tui)* take the local config from sessions when running a command

## [0.2.10](https://github.com/calthejuggler/prstat/compare/v0.2.9...v0.2.10) - 2026-12-14

### Added

- *(config)* read the GitHub token from token_file or token_command

### Fixed

- *(nix)* bind the tmux popup to the profile's prstat

### Other

- *(run)* give the quick-commands check room on slow runners
- update todos
- fetch the new tag before moving the release branch to it

## [0.2.9](https://github.com/calthejuggler/prstat/compare/v0.2.8...v0.2.9) - 2026-12-11

### Added

- *(tui)* keep the wanted row when moving between columns
- *(config)* count a thread as resolved when the author replied last

### Other

- point a release branch at each new release tag

## [0.2.8](https://github.com/calthejuggler/prstat/compare/v0.2.7...v0.2.8) - 2026-12-11

### Added

- *(tui)* scroll the selected card's long title
- *(tui)* render scrolled title on the selected card
- *(config)* add title_scroll setting

### Fixed

- *(tui)* redraw on each scroll step so none is shown twice

### Other

- never drop a Nix run for a push to main
- *(nix)* build prstat from the cargo sources only
- drop the release_commits comment
- release only for commits that can change the binaries
- build release binaries with cargo, and allow rebuilding a tag
- move to actions/checkout v7
