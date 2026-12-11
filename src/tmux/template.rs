//! `{placeholder}` templates for worktree paths, session names and commands.

/// Every placeholder a template may use. `{path}` is only for `start`.
pub const KEYS: &[&str] = &["repo", "repo_path", "branch", "number", "name", "path"];

/// Checks that `template` uses only `allowed` placeholders.
pub fn check(template: &str, allowed: &[&str]) -> Result<(), String> {
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else { break };
        let key = &after[..close];
        if !allowed.contains(&key) {
            return Err(format!(
                "unknown placeholder {{{key}}}; use one of: {}",
                allowed
                    .iter()
                    .map(|k| format!("{{{k}}}"))
                    .collect::<Vec<_>>()
                    .join(" ")
            ));
        }
        rest = &after[close + 1..];
    }
    Ok(())
}

/// Replaces each `{key}` with its value, shell-quoted when `quote`.
pub fn expand(template: &str, vars: &[(&str, &str)], quote: bool) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let value = after
            .find('}')
            .and_then(|close| Some((close, vars.iter().find(|(k, _)| *k == &after[..close])?.1)));
        match value {
            Some((close, v)) => {
                out.push_str(&if quote { shell_quote(v) } else { v.to_string() });
                rest = &after[close + 1..];
            }
            None => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// `s` as one POSIX shell word.
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expand_substitutes() {
        assert_eq!(
            expand(
                "{repo_path}/.claude/worktrees/{name}",
                &[("repo_path", "/p"), ("name", "x")],
                false
            ),
            "/p/.claude/worktrees/x"
        );
    }

    #[test]
    fn expand_quotes() {
        assert_eq!(
            expand("go {branch}", &[("branch", "a b'c")], true),
            "go 'a b'\\''c'"
        );
    }

    #[test]
    fn check_rejects_unknown() {
        assert!(check("{nmae}", KEYS).unwrap_err().contains("{nmae}"));
        assert!(check("{repo_path}/{name}", KEYS).is_ok());
        assert!(check("{path}", &["name"]).unwrap_err().contains("{path}"));
    }
}
