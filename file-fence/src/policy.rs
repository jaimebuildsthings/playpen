//! What the agent may see and change, decided from a path inside the repo.
//! Paths are relative to the repo root, `/`-separated; the root itself is "".

use crate::rules::{find_match, parse_patterns, Rule};
use std::collections::HashSet;

pub struct Policy {
    rules: Vec<Rule>,
    /// Paths hidden for a reason other than their name (the target of a
    /// secret-named symlink, a hard link to a secret), in lower case.
    listed: HashSet<String>,
    /// Folders that hold something hidden, in lower case.
    holders: HashSet<String>,
}

impl Policy {
    /// `patterns`: every hide pattern, one per line. `hidden`: the paths
    /// found hidden when the run started.
    pub fn new(patterns: &str, hidden: &[String]) -> Result<Policy, String> {
        let listed: HashSet<String> = hidden
            .iter()
            .map(|path| path.trim_matches('/').to_lowercase())
            .collect();
        let mut holders = HashSet::new();
        for path in &listed {
            for (slash, _) in path.match_indices('/') {
                holders.insert(path[..slash].to_string());
            }
        }
        Ok(Policy {
            rules: parse_patterns(patterns)?,
            listed,
            holders,
        })
    }

    fn hit(&self, rel: &str, is_dir: bool) -> bool {
        let name = rel.rsplit('/').next().unwrap_or(rel);
        find_match(&self.rules, rel, name, is_dir).is_some() || self.listed.contains(&rel.to_lowercase())
    }

    /// True if the path, or a folder it is in, is hidden.
    pub fn is_hidden(&self, rel: &str, is_dir: bool) -> bool {
        if rel.is_empty() {
            return false;
        }
        rel.match_indices('/').any(|(slash, _)| self.hit(&rel[..slash], true)) || self.hit(rel, is_dir)
    }

    /// True if this folder had something hidden in it when the run started,
    /// so it must not be moved or removed.
    pub fn holds_hidden(&self, rel: &str) -> bool {
        self.holders.contains(&rel.to_lowercase())
    }
}

/// True for `.git` and everything in it, at any depth and in any spelling:
/// read-only, and never created.
pub fn in_git(rel: &str) -> bool {
    rel.split('/').any(|part| part.eq_ignore_ascii_case(".git"))
}

/// A single path component the fence is willing to pass on.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\0'])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::DEFAULT_PATTERNS;

    fn policy() -> Policy {
        let hidden = [
            "store/prod-values".to_string(),
            "store/vault/".to_string(),
            "hardlink.txt".to_string(),
        ];
        Policy::new(&format!("{DEFAULT_PATTERNS}*.tfvars\nprivate/\n"), &hidden).unwrap()
    }

    #[test]
    fn secret_names_are_hidden_in_any_spelling_and_at_any_depth() {
        let policy = policy();
        for rel in [
            ".env",
            ".ENV",
            ".Env.Local",
            "a/b/.env.production",
            "sub/tls/SERVER.PEM",
            "x/id.key",
            "deep/Credentials.JSON",
            "infra/prod.tfvars",
        ] {
            assert!(policy.is_hidden(rel, false), "{rel}");
        }
        for rel in ["secrets", "sub/Secrets", "private"] {
            assert!(policy.is_hidden(rel, true), "{rel}");
        }
        for rel in ["sub/secrets/token.txt", "SUB/SECRETS/a/b", "private/notes.txt"] {
            assert!(policy.is_hidden(rel, false), "{rel}");
        }
    }

    #[test]
    fn ordinary_names_are_not_hidden() {
        let policy = policy();
        for rel in [
            "",
            "readme.md",
            ".env.example",
            "src/main.rs",
            "environment",
            "keys.txt",
            "secrets",
        ] {
            assert!(!policy.is_hidden(rel, false), "{rel}");
        }
        assert!(!policy.is_hidden("src", true));
    }

    #[test]
    fn paths_hidden_at_launch_stay_hidden_in_any_spelling() {
        let policy = policy();
        for rel in [
            "store/prod-values",
            "STORE/Prod-Values",
            "hardlink.txt",
            "store/vault/a.txt",
        ] {
            assert!(policy.is_hidden(rel, false), "{rel}");
        }
        assert!(policy.is_hidden("store/vault", true));
        assert!(!policy.is_hidden("store/other", false));
        assert!(policy.holds_hidden("store") && policy.holds_hidden("Store"));
        assert!(!policy.holds_hidden("src") && !policy.holds_hidden(""));
    }

    #[test]
    fn git_folders_and_odd_names() {
        for rel in [".git", ".GIT/config", "sub/.git", "vendored/.Git/hooks/pre-commit"] {
            assert!(in_git(rel), "{rel}");
        }
        for rel in ["", ".gitignore", "sub/.github/x", "git"] {
            assert!(!in_git(rel), "{rel}");
        }
        assert!(valid_name("a.txt") && valid_name(".env"));
        for name in ["", ".", "..", "a/b", "a\0b"] {
            assert!(!valid_name(name), "{name:?}");
        }
    }

    #[test]
    fn bad_patterns_are_refused() {
        assert!(Policy::new("[bad\n", &[]).is_err());
    }
}
