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
