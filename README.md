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
inputs.prstat.url = "github:calthejuggler/prstat";
inputs.prstat.inputs.nixpkgs.follows = "nixpkgs";
```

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

# Optional. For GitHub Enterprise; must be https. Default https://api.github.com/graphql
# api_url = "https://github.example.com/api/graphql"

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

# Optional: where your clones live, passed to hooks (see "Hooks" below).
[local]
repos = { "my-org/api" = "~/code/api" }

# Optional: commands for `a` and the card markers (see "Hooks" below).
[hooks]
attach = "prstat-tmux attach"
status = "prstat-tmux status"
```

Unknown keys are an error, so typos are caught.

### GitHub token

The token is never stored in the config. prstat uses the first of:

1. `$GH_TOKEN`
2. `$GITHUB_TOKEN`
3. the output of `gh auth token`, if the GitHub CLI is installed and logged in

A 401 error says which of these the token came from. For GitHub Enterprise
the order is `$GH_ENTERPRISE_TOKEN`, `$GITHUB_ENTERPRISE_TOKEN`, then
`gh auth token --hostname <host>`, so a github.com token is never sent
elsewhere.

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
`reviewers.ignore`. Threads from deleted accounts still count.

Without a `[bot]` table the board has four columns: drafts are Self-review,
open threads or requested changes are Fix comments, and the rest are LFR or
Ready to merge depending on human approval.

Badges on a card: `draft`; `?N` for unanswered bot questions; `stale` when
the bot's status comment has a `` Head: `sha` `` line for a different commit
than the PR's current head.

## Keys

| Key | Action |
|-----|--------|
| `h` `l` / `←` `→` | Move between columns |
| `j` `k` / `↓` `↑` | Move within a column |
| `g` `G` | Top / bottom of column |
| `enter` `o` | Open the PR in the browser |
| `a` | Attach to the PR's tmux session, starting one if needed (see [tmux sessions](#tmux-sessions)) |
| `r` | Mark ready and request the bot (asks first: Enter confirms, any other key cancels) |
| `y` | Copy the PR URL |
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

## tmux sessions

If you work each PR in its own git worktree with a tmux session, prstat can
show which PRs have one and take you there.

A card shows `●` when a tmux pane is in a checkout of the PR's branch, and `○`
when a worktree of a configured repo has the branch but no pane is in it.
prstat looks at tmux and git every 5 seconds in the background. Seeing and
jumping to sessions works for any repository: prstat matches each pane's
branch and `origin` remote to the PR.

`a` on a card:

- **Live session:** switches your tmux client to that pane.
- **Worktree, no session:** starts a tmux session in the worktree, then
  switches to it.
- **Neither:** fetches the branch, adds a worktree on it, starts a session
  there and switches to it. If your local branch is only behind `origin`, it's
  fast-forwarded first. If it has diverged, it's used as it is and the status
  line says so. Local commits are never discarded.

In a tmux popup (`display-popup -E … prstat`), prstat quits after `a` has
switched you, so the popup closes instead of covering the session. If the
switch fails, it stays open and shows the error.

Outside tmux, `a` still starts the session (detached) and the status line
shows the `tmux attach` command. prstat doesn't start sessions for PRs from
forks.

Starting needs the repository in `[local.repos]`:

```toml
[local]
# "owner/name" = path to its main clone. `~` means your home directory.
repos = { "my-org/api" = "~/code/api" }

# All optional; these are the defaults.
command = "claude"                                    # run in the new session
worktree_dir = "{repo_path}/.claude/worktrees/{name}" # where new worktrees go
session_name = "{name}"                               # the tmux session name

# Optional. Replaces the worktree and session steps with your own command,
# run with `sh -c` in the repo's main clone. It runs whenever the PR has no
# live session, so it must cope with the worktree already existing.
# start = "my-start {repo} {branch} {path} {name}"
```

Placeholders: `{repo}` (`owner/name`), `{repo_path}`, `{branch}`, `{number}`,
`{name}`, and `{path}` (the worktree path; only in `start`). In `command` and
`start` every value is shell-quoted. `~` at the start of `worktree_dir` means
your home directory. `{name}` is an existing worktree's directory name, or
else the last part of the branch (`feat/x/add-login` gives `add-login`) with
`.`, `:`, `#`, `/` and spaces turned into `-`; either way `-<number>` is added
if another worktree or session already has that name.

git runs without prompting: a fetch that needs a password or an unknown ssh
host key fails with git's message instead of asking, and any git or tmux
command still running after 60 seconds is stopped.

## Cache

After each successful refresh the board saves your PRs to
`$XDG_CACHE_HOME/prstat/cache.json` (usually `~/.cache/prstat/cache.json`),
readable only by you. Next time it opens, it shows those straight away, marked
"cached from", while the first refresh runs. Changing `repos` or `api_url`, or
adding the first bot marker, makes it ignore the old cache until the next
refresh replaces it. `prstat list` uses the cache only to size its request and
always prints fresh data. Deleting the file is always safe.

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
tests. CI runs rustfmt, clippy and the tests on Linux and macOS.

`classify.rs` holds the column rules and does no I/O. Everything that talks to
GitHub is in `github/`, and tests replay JSON from `tests/fixtures` through a
fake API instead of calling it. `tui/app.rs` is key handling with no terminal,
and `tui/view.rs` draws.

## Licence

MIT. See [LICENSE](LICENSE).
