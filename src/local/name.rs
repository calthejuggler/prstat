//! Names for new worktrees and tmux sessions.

/// `segment` with characters tmux rejects in session names (`.`, `:`),
/// path separators and whitespace replaced by `-`.
pub fn sanitize(segment: &str) -> String {
    segment
        .chars()
        .map(|c| {
            if matches!(c, '.' | ':' | '/') || c.is_whitespace() {
                '-'
            } else {
                c
            }
        })
        .collect()
}

/// The name for a PR's worktree and session: an existing worktree's directory
/// name, else the branch's last `/` segment, sanitised, with `-<number>`
/// added when `taken` says another worktree or session already has it.
pub fn choose(
    branch: &str,
    number: u64,
    existing_dir: Option<&str>,
    taken: impl Fn(&str) -> bool,
) -> String {
    if let Some(dir) = existing_dir {
        return dir.to_string();
    }
    let last = branch.rsplit('/').next().filter(|s| !s.is_empty());
    let name = sanitize(last.unwrap_or(branch));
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
    fn collision_adds_number() {
        assert_eq!(choose("feat/x", 42, None, |n| n == "x"), "x-42");
    }

    #[test]
    fn existing_dir_wins() {
        assert_eq!(choose("feat/x", 42, Some("my-dir"), |_| true), "my-dir");
    }

    #[test]
    fn trailing_slash_falls_back_to_whole_branch() {
        assert_eq!(choose("weird/", 3, None, |_| false), "weird-");
    }
}
