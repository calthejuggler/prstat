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

It is built for teams that have a bot reviewer which reviews before humans do,
but works without one too.

## Install

### Nix (flake)

```sh
nix run github:<owner>/prstat
```

Or with Home Manager, which also writes the config file for you:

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
[Configuration](#configuration) works there.

### Debian, macOS and others

You need a Rust toolchain and a C compiler (on Debian: `apt install build-essential`).

```sh
cargo install --path .
```

Run `prstat` straight away, or write `~/.config/prstat/config.toml` by hand to
narrow it down and add a bot reviewer.

## Configuration

prstat works with no config at all: it shows every open PR you authored, in
any repository, without the bot column. A config file narrows the repositories
and adds a bot reviewer.

prstat reads the first of these that exists, and never writes to it:

1. `--config <path>`
2. `$PRSTAT_CONFIG`
3. `$XDG_CONFIG_HOME/prstat/config.toml`
4. `~/.config/prstat/config.toml`

A file named with `--config` or `$PRSTAT_CONFIG` must exist.

```toml
# Optional. "owner/name" for one repository, "owner/*" for all of an owner's.
# Left out or empty: every repository.
repos = ["my-org/api", "my-org/*"]

# Optional. Seconds between automatic refreshes; at least 30. Default 60.
refresh_seconds = 60

# Optional. For GitHub Enterprise. Default https://api.github.com/graphql
# api_url = "https://github.example.com/api/graphql"

# Optional: a bot reviewer that reviews before humans do.
[bot]
login = "my-review-bot"           # its GitHub login
name = "bot"                      # shown in column titles; defaults to login
# Optional: the bot's status comment. Without it, the bot counts as busy
# only while it is a requested reviewer. A comment containing this marker, whose first
# bold line says what it is doing. When that line contains `status_submitted`
# the review is complete; anything else means it is still reviewing.
status_marker = "<!-- my-review-bot:review-status -->"
status_submitted = "Review submitted"
# The bot's question comments. A question counts as answered once you post a
# later comment that links to it.
question_marker = "<!-- my-review-bot:question"

[reviewers]
# Accounts whose reviews and threads never count (other bots, CI).
ignore = ["coderabbitai", "github-actions"]
```

Unknown keys are an error, so typos are caught.

### GitHub token

The token is never stored in the config. prstat uses the first of:

1. `$GH_TOKEN`
2. `$GITHUB_TOKEN`
3. the output of `gh auth token`, if the GitHub CLI is installed and logged in

## The columns

A pull request goes in the first column whose rule matches.

| Column | When |
|--------|------|
| Self-review | It is a draft, or the bot has never been requested and has never reviewed it. |
| Fix comments | There is an unresolved review thread from the bot or a human, an unanswered bot question, or a human requested changes and hasn't been re-requested. |
| Waiting for bot | The bot is a requested reviewer, or its status comment says it is still reviewing (or hasn't appeared yet). |
| Fix comments | The bot finished its review and did not approve. |
| LFR | The bot approved, and no human has approved yet. |
| Ready to merge | The bot and a human approved, and no human is requesting changes. |

Only approve and request-changes reviews count as verdicts. A later "commented"
review (for example, replying in a thread) doesn't undo an approval.

Without a `[bot]` table the board has four columns: drafts are Self-review,
open threads or requested changes are Fix comments, and the rest are LFR or
Ready to merge depending on human approval.

Badges on a card: `draft`, `?N` for unanswered bot questions, and `stale` when
the bot's last review covered an older commit than the current head.

## Keys

| Key | Action |
|-----|--------|
| `h` `l` / `←` `→` | Move between columns |
| `j` `k` / `↓` `↑` | Move within a column |
| `g` `G` | Top / bottom of column |
| `enter` `o` | Open the PR in the browser |
| `r` | Mark ready for review and request the bot (asks first) |
| `y` | Copy the PR URL (via your terminal's clipboard support) |
| `R` | Refresh now |
| `?` | Help |
| `q` `ctrl-c` | Quit |

## Cache

After each successful refresh the board saves your PRs to
`$XDG_CACHE_HOME/prstat/cache.json` (usually `~/.cache/prstat/cache.json`),
readable only by you. Next time it opens, it shows those straight away while
the first refresh runs. Changing `repos` or `api_url` makes it ignore the old
cache until the next refresh replaces it. Deleting the file is always safe.

## Rate limits

One refresh costs about 9 of GitHub's 5,000 GraphQL points per hour (more if
you have over 25 open PRs), so the default 60-second refresh uses roughly 540
points an hour. `refresh_seconds` can't go below 30. If
GitHub rate-limits prstat, or fewer than 100 points remain, automatic refresh
pauses until GitHub's reset time and the status line says so. `R` still works.

## Scripting

```sh
prstat list          # the same grouping as plain text
prstat list --json   # one object per PR: repo, number, title, url, column,
                     # reasons, open_questions, stale_review
```

`column` is one of `self_review`, `waiting_for_bot`, `fix_comments`, `lfr`,
`ready_to_merge`.
