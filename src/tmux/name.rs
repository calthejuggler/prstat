//! Names for new worktrees and tmux sessions.

/// `segment` with characters tmux rejects in session names (`.`, `:`) or
/// reads as a format (`#`), path separators and whitespace replaced by `-`.
pub fn sanitize(segment: &str) -> String {
    segment
        .chars()
        .map(|c| {
            if matches!(c, '.' | ':' | '/' | '#') || c.is_whitespace() {
                '-'
            } else {
                c
            }
        })
        .collect()
}

/// The name for a PR's worktree and session: an existing worktree's directory
/// name, else the branch's last `/` segment, sanitised; either way with
/// `-<number>` added when `taken` says another worktree or session has it.
pub fn choose(
    branch: &str,
    number: u64,
    existing_dir: Option<&str>,
    taken: impl Fn(&str) -> bool,
) -> String {
    let name = match existing_dir {
        Some(dir) => dir.to_string(),
        None => {
            let last = branch.rsplit('/').next().filter(|s| !s.is_empty());
            sanitize(last.unwrap_or(branch))
        }
    };
    if taken(&name) {
        format!("{name}-{number}")
    } else {
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_segment() {
        assert_eq!(
            choose("feat/FT-2205/holdout-perms", 6181, None, |_| false),
            "holdout-perms"
        );
    }

    #[test]
    fn unsafe_chars() {
        assert_eq!(choose("fix/v1.2:hotfix", 1, None, |_| false), "v1-2-hotfix");
        assert_eq!(sanitize("a b\tc"), "a-b-c");
    }

    #[test]
    fn hash_is_replaced() {
        // tmux reads `#` in -s/-c as the start of a format.
        assert_eq!(choose("bug/fix#Sorting", 1, None, |_| false), "fix-Sorting");
    }

    #[test]
    fn collision_adds_number() {
        assert_eq!(choose("feat/x", 42, None, |n| n == "x"), "x-42");
    }

    #[test]
    fn existing_dir_wins() {
        assert_eq!(choose("feat/x", 42, Some("my-dir"), |_| false), "my-dir");
        assert_eq!(
            choose("feat/x", 42, Some("my-dir"), |n| n == "my-dir"),
            "my-dir-42"
        );
    }

    #[test]
    fn trailing_slash_falls_back_to_whole_branch() {
        assert_eq!(choose("weird/", 3, None, |_| false), "weird-");
    }
}
