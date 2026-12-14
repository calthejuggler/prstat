# prstat

A terminal board of your open pull requests across the repositories you choose,
sorted into columns by what each one needs next.

```
 Self-review (3)      Waiting for bot (1)    Fix comments (2)        LFR (1)            Ready to merge (1)
┌──────────────────┐ ┌────────────────────┐ ┌─────────────────────┐ ┌────────────────┐ ┌────────────────┐
│api #4964    draft│ │api #6190           │ │api #6134          ?1│ │api #6191       │ │infra #71       │
│add login page…   │ │retry failed upl…   │ │cache purge metri…   │ │rate limit sear…│ │Add health ch…  │
│draft · 2d        │ │reviewing · 4m      │ │2 threads · 1 quest… │ │✓ bot · 1d      │ │✓ bot · ✓ ana   │
└──────────────────┘ └────────────────────┘ └─────────────────────┘ └────────────────┘ └────────────────┘
 hjkl/arrows move  enter open  r ready for bot  y copy url  R refresh  ? help  q quit
```

It's built for teams with a bot reviewer that reviews before humans do, but
works without one too. LFR means "looking for review": waiting on a human.

## Install

### Nix (flake)

```sh
nix run github:calthejuggler/prstat
```

Or with Home Manager, which can also write the config file for you. In your
flake:

```nix
inputs.prstat.url = "github:calthejuggler/prstat/release";
```

The `release` branch always points at the latest release, so `nix flake
update` only moves you to released versions. Use `github:calthejuggler/prstat`
to track `main` instead.

and in your Home Manager configuration:

```nix
{
  imports = [ inputs.prstat.homeManagerModules.default ];

  programs.prstat = {
    enable = true;
    settings = {
      repos = [ "my-org/my-repo" "my-org/*" ];
      bot = {
        login = "my-review-bot";
        name = "bot";
        status_marker = "<!-- my-review-bot:review-status -->";
        status_submitted = "Review submitted";
        question_marker = "<!-- my-review-bot:question";
      };
      reviewers.ignore = [ "coderabbitai" "github-actions" ];
      local.repos."my-org/my-repo" = "~/code/my-repo";
    };
  };
}
```

`settings` is written as-is to `~/.config/prstat/config.toml`, so every key in
[Configuration](#configuration) works there. Leave `settings` empty and no file
is written.

The file lands in the Nix store, which every user can read, so point
`token_file` at a secret rather than putting a token in `settings`, for
example `settings.token_file = config.sops.secrets.github-token.path;`.

CI pushes every commit on `main` to the `calthejuggler` Cachix cache. Run
`cachix use calthejuggler` (or add `https://calthejuggler.cachix.org` and its key
to `nix.settings`) to download prstat instead of building it. The download only
works if prstat's own pinned nixpkgs is used, so don't set
`inputs.prstat.inputs.nixpkgs.follows`. Setting it still works, but Nix then
builds prstat locally.

### Prebuilt binaries

Each [release](https://github.com/calthejuggler/prstat/releases) has static
binaries for Linux (x86_64, aarch64) and macOS (Intel, Apple silicon), each with
a `.sha256` checksum. Unpack the archive and put `prstat` and `prstat-tmux` on
your `PATH`.

### From source

You need Rust 1.88 or newer and a C compiler (on Debian `apt install
build-essential`, on macOS `xcode-select --install`).

```sh
git clone https://github.com/calthejuggler/prstat
cd prstat
cargo install --path .
```

Run `prstat` straight away, or write `~/.config/prstat/config.toml` by hand to
narrow it down and add a bot reviewer.

## Configuration

prstat works with no config at all: it shows every open PR you authored, in
any repository, without the bot column. A config file narrows the repositories
and adds a bot reviewer.

prstat never writes the file. With `--config <path>` it reads that file;
otherwise with `$PRSTAT_CONFIG` set it reads that one. Either has to exist.
Without both, it reads the first that exists of
`$XDG_CONFIG_HOME/prstat/config.toml` and `~/.config/prstat/config.toml`, and
uses the defaults if neither does.

```toml
# Optional. "owner/name" for one repository, "owner/*" for all of an owner's.
# Left out or empty: every repository.
repos = ["my-org/api", "my-org/*"]

# Optional. Seconds between automatic refreshes; at least 30. Default 60.
refresh_seconds = 60

# Optional. How the selected card shows a title too long to fit:
# "restart" scrolls to the end, pauses, and starts over; "wrap" loops
# continuously; "off" cuts it off with "…". Default "restart".
title_scroll = "restart"

# Optional. For GitHub Enterprise; must be https. Default https://api.github.com/graphql
# api_url = "https://github.example.com/api/graphql"

# Optional: where the GitHub token comes from (see "GitHub token" below).
# Set at most one.
# token_file = "~/.config/prstat/token"
# token_command = "pass show github/prstat"

# Optional: a bot reviewer that reviews before humans do.
[bot]
login = "my-review-bot"           # its GitHub login (a user account, not an App)
name = "bot"                      # what the board calls it; defaults to login

# Optional. Text that marks the bot's status comment. prstat reads the newest
# such comment: its headline is the first **bold** text after the marker, or
# else the first non-empty line. The review counts as done when the headline
# contains `status_submitted` (ignoring case); anything else means the bot is
# still reviewing. Without a marker, the bot counts as busy only while it is
# a requested reviewer. `status_submitted` is required with `status_marker`.
status_marker = "<!-- my-review-bot:review-status -->"
status_submitted = "Review submitted"

# Optional. Text that marks the bot's question comments. A question counts as
# answered once you post a later comment that links to it.
question_marker = "<!-- my-review-bot:question"

[reviewers]
# Accounts whose reviews and threads never count. GitHub App bots (logins
# ending in [bot]) are already skipped, so this is for bots that run as
# ordinary user accounts.
ignore = ["coderabbitai", "github-actions"]
# Optional. A review thread whose latest comment is yours counts as resolved,
# until someone replies after you. Costs a little more GitHub API budget per
# refresh. Default false.
author_reply_resolves = false

# Optional: where your clones live, passed to hooks (see "Hooks" below).
[local]
repos = { "my-org/api" = "~/code/api" }

# Optional: commands for `a` and the card markers (see "Hooks" below).
[hooks]
attach = "my-attach"
status = "my-status"
```

Unknown keys are an error, so typos are caught.

### GitHub token

The token is never stored in the config. prstat uses the first of:

1. `token_file` or `token_command`, if the config sets one
2. `$GH_TOKEN`
3. `$GITHUB_TOKEN`
4. the output of `gh auth token`, if the GitHub CLI is installed and logged in

`token_file` is a file holding only the token, such as a secret from
sops-nix or agenix; `~` is expanded. prstat warns when other users can read
it. `token_command` runs with `sh -c` and its output is the token, so a
password manager can supply it. Either one is used for `api_url` whatever
its host, and if it fails prstat stops rather than trying the others.

A 401 error says which of these the token came from. Without a configured
source, for GitHub Enterprise the order is `$GH_ENTERPRISE_TOKEN`,
`$GITHUB_ENTERPRISE_TOKEN`, then `gh auth token --hostname <host>`, so a
github.com token is never sent elsewhere.

PRs in an organization whose SSO your token isn't authorized for can't be
read. The status line says how many were hidden.

## The columns

A pull request goes in the first column whose rule matches, top to bottom.
Self-review and Fix comments each appear twice, because each catches two
different situations.

| Column | When |
|--------|------|
| Self-review | It's a draft, or the bot hasn't been requested, hasn't reviewed and hasn't posted a status comment. |
| Fix comments | There's an unresolved review thread from the bot or a human, an unanswered bot question, or a human requested changes and hasn't been re-requested. |
| Waiting for bot | The bot is a requested reviewer, or (with `status_marker` set) its status comment is missing or doesn't say the review was submitted. |
| Self-review | The bot's latest approval or change request was dismissed, for example on push. Press `r` to ask again. |
| Fix comments | The bot finished its review and didn't approve. |
| LFR | The bot approved, but no human has approved, or a human you re-requested still has changes requested. |
| Ready to merge | The bot approved, and every human with a verdict approved (at least one did). |

A reviewer's verdict is their latest approve or request-changes review.
"Commented" reviews don't change it (so replying in a thread doesn't undo an
approval), and a dismissed review leaves them with no verdict.

Reviewers are everyone except you, the bot, GitHub App bots and accounts in
`reviewers.ignore`. Threads from deleted accounts still count. With
`reviewers.author_reply_resolves`, a thread you replied to last doesn't
count; a later reply from anyone else makes it count again.

Without a `[bot]` table the board has four columns: drafts are Self-review,
open threads or requested changes are Fix comments, and the rest are LFR or
Ready to merge depending on human approval.

Badges on a card: `draft`; `?N` for unanswered bot questions; `stale` when
the bot's status comment has a `` Head: `sha` `` line for a different commit
than the PR's current head.

## Keys

| Key | Action |
|-----|--------|
| `h` `l` / `←` `→` | Move between columns, staying as near the row you were on as each column allows |
| `j` `k` / `↓` `↑` | Move within a column |
| `g` `G` | Top / bottom of column |
| `enter` `o` | Open the PR in the browser |
| `a` | Run the attach hook for the PR (see [Hooks](#hooks)) |
| `r` | Mark ready and request the bot (asks first: Enter confirms, any other key cancels) |
| `y` | Copy the PR URL |
| your `[[commands]]` keys | Run that command for the PR (see [Commands](#commands)) |
| `R` | Refresh now |
| `?` | Help (any key closes it) |
| `q` `ctrl-c` | Quit |

`r` marks the PR ready if it's a draft, then requests the bot (again, if it's
already requested: the card may be out of date, and asking twice is
harmless). With no bot it only marks the PR ready. It needs write access to
the repository, and the bot has to be a user account. It costs two or three
API calls plus a refresh, and the status line says what was done.

`y` copies through your terminal (OSC 52), so it works over SSH. In tmux you
need `set -g set-clipboard on`. The status line says "copied" either way, as
prstat can't tell whether the terminal took it.

## Hooks

Two optional commands let `a` and the card markers do whatever suits your
setup. Each is run with `sh -c`, in the background, with stdin closed.

```toml
[hooks]
attach = "my-attach"   # run when you press `a`
status = "my-status"   # run every 5 seconds
```

**`attach`** gets the selected PR in environment variables:

| Variable | Value |
| --- | --- |
| `PRSTAT_REPO` | `owner/name` |
| `PRSTAT_NUMBER` | the PR number |
| `PRSTAT_BRANCH` | the PR's head branch |
| `PRSTAT_URL` | the PR's web address |
| `PRSTAT_FORK` | `true` if the PR comes from a fork, else `false` |
| `PRSTAT_REPO_PATH` | the repo's clone from `[local.repos]`, or empty |
| `PRSTAT_REPOS` | every `[local.repos]` entry, one `owner/name<TAB>path` line each |

When it exits 0, its last line of output goes on the status line. Otherwise
the status line shows the first line of its error output. It is stopped after
60 seconds, and `a` on the same PR does nothing while it runs.

**`status`** gets `PRSTAT_REPOS` and prints one line per branch that has
something going on:

```
owner/name<TAB>branch<TAB>active
owner/name<TAB>branch<TAB>idle
```

A card shows `●` for `active` and `○` for `idle`. Other lines are ignored,
and PRs from forks are never marked. If it fails, the last markers stay and
the status line says so once. It is stopped after 10 seconds.

For a ready-made setup that gives each PR a git worktree and a terminal
session, see [prstat-tmux](docs/prstat-tmux.md), which is installed with
prstat.

## Commands

A command is a key that runs a shell command for the selected PR. It can
first open a picker of named choices, each with a count.

```toml
[[commands]]
key = "v"                     # one character
name = "Checklist"            # shown in the picker title, help and status line
run = "my-script"

[[commands.choices]]
name = "lint"
count = 2                     # starting count, 1-99; default 1
description = "style and lint fixes"   # optional
# enabled = false             # optional: start switched off; default true

[[commands.choices]]
name = "docs"
description = "update the docs to match"
```

prstat won't start if:

- `key` isn't exactly one character, or clashes with a built-in key
  (`h j k l g G o y r R a ? q`) or another command's key.
- `name` or `run` is empty.
- A choice `name` is empty or repeated within its command.
- A choice `name` or `description` has a tab or newline.
- `count` is below 1 or above 99.

A command with no choices runs at once. Otherwise its key opens a picker:
`j` `k` or `↑` `↓` move, space switches a choice on or off keeping its count,
`+` `l` `→` raise its count and `-` `h` `←` lower it, Enter runs the command,
and Esc or `q` cancels. Counts and on/off start from the config each time.

The command is run with `sh -c` and gets the same variables as the attach
hook, plus:

| Variable | Value |
| --- | --- |
| `PRSTAT_COMMAND` | the command's `name` |
| `PRSTAT_CHOICES` | one `count<TAB>name<TAB>description` line per choice that is on, in config order; empty if none are |

The status line reads `name #number…` while it runs, and pressing its key on
the same PR does nothing until it finishes. Its result goes on the status line
as the attach hook's does, and it is stopped after 60 seconds.

To type text into a PR's tmux pane, see
[`prstat-tmux send`](docs/prstat-tmux.md#send).

## Cache

After each successful refresh the board saves your PRs to
`$XDG_CACHE_HOME/prstat/cache.json` (usually `~/.cache/prstat/cache.json`),
readable only by you. Next time it opens, it shows those straight away, marked
"cached from", while the first refresh runs. Changing `repos` or `api_url`, or
adding the first bot marker, makes it ignore the old cache until the next
refresh replaces it. `prstat list` uses the cache only to size its request and
always prints fresh data. Deleting the file is always safe.

The board also remembers which card was selected, in
`$XDG_STATE_HOME/prstat/state.json` (usually `~/.local/state/prstat/state.json`),
and opens on it next time. If that PR has gone, it opens at the same place in
the same column. Deleting this file is safe too.

## Rate limits

GitHub gives each token 5,000 GraphQL points an hour, shared with `gh` and
anything else using it. prstat asks for only as many PRs as it last saw, plus
one.

A refresh costs 1 point with a handful of open PRs, 2 with a dozen, and 3 or 4
for each 25. A PR with over 10 review threads, or over 100 reviews or
comments, adds a point for each extra page. At the default 60 seconds that's
roughly 60 to 240 points an hour for up to 25 PRs.

Refresh runs five times less often while the terminal isn't focused, if your
terminal reports focus (tmux needs `set -g focus-events on`).
`refresh_seconds` can't go below 30.

If GitHub rate-limits prstat, or fewer than 100 points remain, automatic
refresh pauses until the time GitHub gives (two minutes if it gives none) and
the status line says so. `R` still works. A failed refresh keeps the last board
on screen.

## Scripting

```sh
prstat list          # the same grouping as plain text
prstat list --json   # one object per PR: repo, number, title, url, column,
                     # reasons, open_questions, stale_review
```

The JSON is an array sorted by column, then most recently updated first. `column` is one of
`self_review`, `waiting_for_bot`, `fix_comments`, `lfr`, `ready_to_merge`.
`reasons` holds the same strings as the cards, plus `stale review` when it
applies. Both commands cover open PRs you authored, skipping archived repos.
If some PRs were hidden by SSO, `list` says so on stderr.

## Development

```sh
nix develop              # or any Rust 1.88+ toolchain and a C compiler
cargo test
cargo clippy --all-targets -- -D warnings
nix flake check          # builds the package and evaluates the Home Manager module
```

`nix develop` installs git hooks with [lefthook](https://lefthook.dev) (see
`lefthook.yml`). Outside the dev shell, run `lefthook install` once. Before each
commit, the pre-commit hook formats the staged Rust and Nix files and adds the
fixes to the commit. Before each push, the pre-push hook runs clippy and the
tests. CI runs rustfmt, clippy and the tests on Linux and macOS. It also runs
`nix flake check` and pushes the build to Cachix.

Releases are made by [release-plz](https://release-plz.dev), so don't bump the
version by hand. It keeps a release PR open that bumps `Cargo.toml` and
`CHANGELOG.md` from the conventional commits since the last tag. Merging that PR
tags `vX.Y.Z`, publishes a GitHub release and attaches the binaries.

`classify.rs` holds the column rules and does no I/O. Everything that talks to
GitHub is in `github/`, and tests replay JSON from `tests/fixtures` through a
fake API instead of calling it. `tui/app.rs` is key handling with no terminal,
and `tui/view.rs` draws.

## Licence

MIT. See [LICENSE](LICENSE).
