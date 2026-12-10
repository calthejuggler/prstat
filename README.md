# prstat

A terminal board of your open pull requests across the repositories you choose,
sorted into columns by what each one needs next.

```
 Self-review (3)      Waiting for bot (1)    Fix comments (2)        LFR (1)            Ready to merge (1)
┌──────────────────┐ ┌────────────────────┐ ┌─────────────────────┐ ┌────────────────┐ ┌────────────────┐
│api #4964    draft│ │api #6190           │ │api #6134          ?1│ │api #6191       │ │infra #71       │
│add login page…   │ │retry failed upl…   │ │cache purge metri…   │ │rate limit sear…│ │Add health ch…  │
│draft · 2d        │ │reviewing · 4m      │ │2 threads · ✓ sam    │ │✓ bot · 1d      │ │✓ bot · ✓ ana   │
└──────────────────┘ └────────────────────┘ └─────────────────────┘ └────────────────┘ └────────────────┘
 hjkl/arrows move  enter open  r ready for bot  y copy url  R refresh  ? help  q quit
```

It's built for teams with a bot reviewer that reviews before humans do, but
works without one too.

## Install

### Nix (flake)

```sh
nix run github:<owner>/prstat
```

Or with Home Manager, which can also write the config file for you:

```nix
{
  inputs.prstat.url = "github:<owner>/prstat";

  # in your Home Manager configuration:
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
    };
  };
}
```

`settings` is written as-is to `~/.config/prstat/config.toml`, so every key in
[Configuration](#configuration) works there. Leave `settings` empty and no file
is written.

### Debian, macOS and others

You need Rust 1.88 or newer and a C compiler (on Debian `apt install
build-essential`, on macOS `xcode-select --install`).

```sh
git clone <this repository> prstat
cd prstat
cargo install --path .
```

Run `prstat` straight away, or write `~/.config/prstat/config.toml` by hand to
narrow it down and add a bot reviewer.

## Configuration

prstat works with no config at all: it shows every open PR you authored, in
any repository, without the bot column. A config file narrows the repositories
and adds a bot reviewer.

prstat never writes the file. It looks in one place:

- `--config <path>` if given, otherwise
- `$PRSTAT_CONFIG` if set, otherwise
- `$XDG_CONFIG_HOME/prstat/config.toml`, or `~/.config/prstat/config.toml` when
  `XDG_CONFIG_HOME` isn't set.

A file named with `--config` or `$PRSTAT_CONFIG` has to exist. The default one
doesn't.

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
name = "bot"                      # shown in column titles; defaults to login

# Optional. Text that marks the bot's status comment. prstat reads the newest
# such comment: its headline is the first **bold** text after the marker, or
# else the first non-empty line. The review counts as done when the headline
# contains `status_submitted` (ignoring case); anything else means the bot is
# still reviewing. Without a marker, the bot counts as busy only while it is
# a requested reviewer.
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
```

Unknown keys are an error, so typos are caught.

### GitHub token

The token is never stored in the config. prstat uses the first of:

1. `$GH_TOKEN`
2. `$GITHUB_TOKEN`
3. the output of `gh auth token`, if the GitHub CLI is installed and logged in

If a 401 error names `GH_TOKEN` and `gh` works for you, the variable is
probably stale: unset it. For GitHub Enterprise the order is
`$GH_ENTERPRISE_TOKEN`, `$GITHUB_ENTERPRISE_TOKEN`, then
`gh auth token --hostname <host>`, so a github.com token is never sent
elsewhere.

PRs in an organization whose SSO your token isn't authorized for can't be
read. The status line says how many were hidden.

## The columns

A pull request goes in the first column whose rule matches, top to bottom.
Fix comments appears twice because it catches two different things: comments
to address, and a finished bot review that didn't approve.

| Column | When |
|--------|------|
| Self-review | It's a draft, or the bot hasn't been requested, hasn't reviewed and hasn't posted a status comment. |
| Fix comments | There's an unresolved review thread from the bot or a human, an unanswered bot question, or a human requested changes and hasn't been re-requested. |
| Waiting for bot | The bot is a requested reviewer, or its status comment is missing or doesn't say the review was submitted. |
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
the bot's status comment has a `` Head: `sha` `` line for an older commit than
the PR's current head.

## Keys

| Key | Action |
|-----|--------|
| `h` `l` / `←` `→` | Move between columns |
| `j` `k` / `↓` `↑` | Move within a column |
| `g` `G` | Top / bottom of column |
| `enter` `o` | Open the PR in the browser |
| `r` | Mark ready and request the bot (asks first; Enter confirms) |
| `y` | Copy the PR URL |
| `R` | Refresh now |
| `?` | Help |
| `q` `ctrl-c` | Quit |

`r` marks the PR ready if it's a draft, then requests the bot unless it's
already requested; with no bot it only marks the PR ready. It needs write
access to the repository, and the bot has to be a user account. The status
line says what was done.

`y` copies through your terminal (OSC 52), so it works over SSH. In tmux you
need `set -g set-clipboard on`.

## Cache

After each successful refresh the board saves your PRs to
`$XDG_CACHE_HOME/prstat/cache.json` (usually `~/.cache/prstat/cache.json`),
readable only by you. Next time it opens, it shows those straight away while
the first refresh runs. Changing `repos` or `api_url` makes it ignore the old
cache until the next refresh replaces it. Deleting the file is always safe.

## Rate limits

GitHub gives each token 5,000 GraphQL points an hour, shared with `gh` and
anything else using it. prstat asks for only as many PRs as it last saw, so a
refresh costs about 2 points with a handful of open PRs and 9 with 25 or more.
Each extra page, for a PR with over 30 threads or over 100 reviews or
comments, costs another point. At the default 60 seconds that's roughly 120
to 540 points an hour, and refresh runs five times less often while the
terminal isn't focused. `refresh_seconds` can't go below 30.

If GitHub rate-limits prstat, or fewer than 100 points remain, automatic
refresh pauses until GitHub's reset time (two minutes if GitHub doesn't say)
and the status line says so. `R` still works. A failed refresh keeps the last
board on screen.

## Scripting

```sh
prstat list          # the same grouping as plain text
prstat list --json   # one object per PR: repo, number, title, url, column,
                     # reasons, open_questions, stale_review
```

The JSON is an array sorted by column, then newest first. `column` is one of
`self_review`, `waiting_for_bot`, `fix_comments`, `lfr`, `ready_to_merge`.
`reasons` holds the same strings as the cards, plus `stale review` when it
applies. Both commands cover open PRs you authored, skipping archived repos.

## Development

```sh
nix develop              # or any Rust 1.88+ toolchain and a C compiler
cargo test
cargo clippy --all-targets -- -D warnings
nix flake check          # also builds the package and checks the Home Manager module
```
