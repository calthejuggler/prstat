# prstat-tmux

A companion to prstat, installed alongside it, that plugs into its
[hooks](../README.md#hooks): `a` on a card switches you to a tmux session for
that PR, making a git worktree on the PR's branch and a session in it first if
needed. Cards show `●` when a tmux pane is in a checkout of the PR's branch and
`○` when only a worktree exists.

## Setup

```toml
[local]
# "owner/name" = the main clone. `~` means your home directory.
repos = { "my-org/api" = "~/code/api" }

[hooks]
attach = "prstat-tmux attach"
status = "prstat-tmux status"

# Optional: a key that types a prompt into the PR's pane (see "send" below).
[[commands]]
key = "v"
name = "Review loop"
run = "prstat-tmux send --file ~/.config/prstat/review-loop.md"
```

With Home Manager:

```nix
programs.prstat = {
  enable = true;
  settings.local.repos."my-org/api" = "~/code/api";
  tmux = {
    enable = true;      # sets both hooks; your own settings.hooks win
    command = "claude"; # what a new session runs (the default)
    popupKey = "P";     # optional: prefix + P opens the board in a popup
  };
};
```

## What `attach` does

- **A pane is in the branch's checkout:** switches your tmux client to it.
- **A worktree exists, no pane:** starts a session in it and switches to it.
- **Neither:** fetches the branch, adds a worktree on it, starts a session
  there and switches to it. A local branch that is only behind `origin` is
  fast-forwarded first. One that has diverged is used as it is, and the status
  line says so. Local commits are never discarded.

Run from a tmux popup (`display-popup -E`), it closes the popup once it has
switched. Outside tmux it starts the session detached and the status line
shows the `tmux attach` command. It doesn't start sessions for PRs from forks,
or for repos missing from `[local.repos]`.

## Options

```
prstat-tmux attach [--command CMD] [--worktree-dir DIR] [--session-name NAME]
```

| Flag | Default | |
| --- | --- | --- |
| `--command` | `claude` | run in a new session |
| `--worktree-dir` | `{repo_path}/.claude/worktrees/{name}` | where a new worktree goes; `~` means your home directory |
| `--session-name` | `{name}` | a new session's name |

Placeholders: `{repo}` (`owner/name`), `{repo_path}`, `{branch}`, `{number}`
and `{name}`. In `--command` every value is shell-quoted. `{name}` is an
existing worktree's directory name, or else the last part of the branch
(`feat/x/add-login` gives `add-login`) with `.`, `:`, `#`, `/` and spaces
turned into `-`; either way `-<number>` is added if another worktree or
session already has that name.

git runs without prompting: a fetch that needs a password or an unknown ssh
host key fails with git's message instead of asking, and any git or tmux
command still running after 60 seconds is stopped.

## send

```
prstat-tmux send (--file PATH | --text TEXT) [--no-submit]
```

Types a filled-in template into the PR's live tmux pane and presses Enter, for
use as a [command](../README.md#commands). `~` at the start of `--file` means
your home directory. `--no-submit` pastes the text without pressing Enter.

```toml
[[commands]]
key = "v"                     # one character
name = "Review loop"          # shown in the picker title, help and status line
run = "prstat-tmux send --file ~/.config/prstat/review-loop.md"

[[commands.choices]]
name = "code-review"
count = 2                     # starting count, 1-99; default 1
description = "general correctness review"   # optional
# enabled = false             # optional: start switched off; default true

[[commands.choices]]
name = "test-review"
description = "are tests comprehensive and not vacuous (no 1 == 1, no testing that dependencies work)"
```

| Placeholder | Value |
| --- | --- |
| `{repo}` | `owner/name` |
| `{number}` | the PR number |
| `{branch}` | the PR's branch |
| `{url}` | the PR's URL |
| `{choices}` | the choices switched on in the picker, one per line |

Values are not quoted. Any other `{…}`, such as JSON or code in the template,
is left as it is. `{choices}` gives one line per choice, in config order:

```
- 2 × code-review: general correctness review
- 1 × test-review
```

A choice without a description has no `: …` part, and with every choice
switched off `{choices}` is empty.

Which pane it types into:

- It finds the PR's pane the same way `attach` does. With no pane in a
  checkout of the branch it fails with `no tmux pane for owner/name#7; press
  a first`: it never starts a session. It doesn't send to PRs from forks.
- It never types into a shell or a remote login (`sh`, `bash`, `zsh`, `fish`,
  `dash`, `nu`, `ksh`, `mksh`, `tcsh`, `csh`, `elvish`, `xonsh`, `pwsh`, `ion`,
  `ssh`, `mosh-client`), so Enter can't run the text as commands. If that pane
  is one of these, it uses the one other pane in the session that isn't. It fails if every pane is a
  shell, or if more than one isn't and it can't tell which you mean; focus the
  pane to send to and try again.

The text goes in as one bracketed paste, so its newlines don't submit it
early. Enter follows a short pause so that the program in the pane has taken
the paste in. On success the status line shows `sent to <session>`; your tmux
client stays where it is.
