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
    /// Files shown although a rule or a hidden folder covers them, in lower
    /// case: what they hold is in the repo's history already.
    shown: HashSet<String>,
    /// The folders that lead to those files, in lower case.
    shown_dirs: HashSet<String>,
    /// Folder names served from the sandbox's own storage instead of the
    /// repo, at any depth: what is in them never comes from the Mac.
    swapped: Vec<String>,
    /// True when the agent may work with git: see `locked`.
    git_work: bool,
    /// The repos whose own `.git` that applies to, as folders relative to
    /// the root; "" is the root itself.
    git_roots: Vec<String>,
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
            shown: HashSet::new(),
            shown_dirs: HashSet::new(),
            swapped: Vec::new(),
            git_work: false,
            git_roots: vec![String::new()],
        })
    }

    /// Show these files, and the folders on the way to them, whatever the
    /// rules say. Nothing else in such a folder becomes visible, and a folder
    /// opened up this way can be neither moved nor removed.
    pub fn with_shown(mut self, shown: &[String]) -> Policy {
        for path in shown {
            let path = path.trim_matches('/').to_lowercase();
            let folders: Vec<String> = path
                .match_indices('/')
                .map(|(slash, _)| path[..slash].to_string())
                .collect();
            if folders.iter().any(|folder| self.hit(folder, true)) {
                self.holders.extend(folders.iter().cloned());
            }
            self.shown_dirs.extend(folders);
            self.shown.insert(path);
        }
        self
    }

    /// Serve folders with these names from the sandbox's own storage.
    pub fn with_swapped(mut self, names: &[String]) -> Policy {
        self.swapped = names.to_vec();
        self
    }

    /// If the path is a swapped folder or inside one: where in `rel` the
    /// first such folder's name starts. Names match exactly: on the Mac
    /// another spelling is another folder name, served from the repo.
    pub fn swap_at(&self, rel: &str) -> Option<usize> {
        let mut start = 0;
        for part in rel.split('/') {
            if self.swapped.iter().any(|name| name == part) {
                return Some(start);
            }
            start += part.len() + 1;
        }
        None
    }

    /// Let the agent change the repo's own `.git`, except what git would run.
    pub fn with_git_work(mut self, git_work: bool) -> Policy {
        self.git_work = git_work;
        self
    }

    /// The same for several repos, each a folder under the root, in place of
    /// one repo at the root. None given leaves it as it is.
    pub fn with_git_roots(mut self, roots: &[String]) -> Policy {
        if !roots.is_empty() {
            self.git_roots = roots.iter().map(|root| root.trim_matches('/').to_string()).collect();
        }
        self
    }

    /// If `rel` is the own `.git` of a repo the agent may work in, or inside
    /// it: the path from that repo's folder, which starts with `.git`.
    pub fn own_git<'a>(&self, rel: &'a str) -> Option<&'a str> {
        if !self.git_work {
            return None;
        }
        self.git_roots.iter().find_map(|root| {
            let inner = if root.is_empty() {
                rel
            } else {
                let head = rel.get(..root.len())?;
                if !head.eq_ignore_ascii_case(root) {
                    return None;
                }
                rel[root.len()..].strip_prefix('/')?
            };
            let first = inner.split('/').next()?;
            first.eq_ignore_ascii_case(".git").then_some(inner)
        })
    }

    /// True for what the agent may never change or create because of git.
    ///
    /// Normally that is every `.git` and all it holds. With git work on, the
    /// own `.git` of each repo in `git_roots` opens up, apart from the folder itself and the names
    /// in `GIT_LOCKED` where git reads them. A `.git` anywhere else stays shut.
    pub fn locked(&self, rel: &str) -> bool {
        let Some(inner) = self.own_git(rel) else {
            return in_git(rel);
        };
        let inside: Vec<&str> = inner.split('/').skip(1).collect();
        let named = |part: &&str, names: &[&str]| names.iter().any(|name| part.eq_ignore_ascii_case(name));
        match inside.split_first() {
            None => true,
            Some((first, _)) if named(first, &GIT_LOCKED) => true,
            // The git folders of submodules and of other worktrees: a name is
            // locked at any depth, since these nest.
            Some((first, rest)) if named(first, &["modules", "worktrees"]) => {
                rest.iter().any(|part| named(part, &GIT_LOCKED))
            }
            Some((_, rest)) => rest.iter().any(|part| part.eq_ignore_ascii_case(".git")),
        }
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
        if let Some(start) = self.swap_at(rel) {
            // The sandbox's own files: no name is secret there, since none
            // came from the Mac. Only the folder it sits in can hide it.
            let outside = rel[..start].trim_end_matches('/');
            return !outside.is_empty() && self.is_hidden(outside, true);
        }
        let lower = rel.to_lowercase();
        if (is_dir && self.shown_dirs.contains(&lower)) || (!is_dir && self.shown.contains(&lower)) {
            return false;
        }
        self.covered(rel, is_dir)
    }

    /// True if a rule or the launch list covers the path or a folder it is in.
    fn covered(&self, rel: &str, is_dir: bool) -> bool {
        rel.match_indices('/').any(|(slash, _)| self.hit(&rel[..slash], true)) || self.hit(rel, is_dir)
    }

    /// True if the path is visible only as a shown file, or as a folder
    /// opened up for one. Its name alone is not enough: the fence shows it
    /// only while it is the very file or folder checked at the start, and
    /// never lets the agent change it.
    pub fn shown_only(&self, rel: &str, is_dir: bool) -> bool {
        if self.swap_at(rel).is_some() {
            return false;
        }
        let lower = rel.to_lowercase();
        if is_dir {
            self.shown_dirs.contains(&lower) && self.covered(rel, true)
        } else {
            self.shown.contains(&lower)
        }
    }

    /// True if this folder had something hidden in it when the run started,
    /// so it must not be moved or removed.
    pub fn holds_hidden(&self, rel: &str) -> bool {
        self.holders.contains(&rel.to_lowercase())
    }
}

/// Names in `.git` through which git runs programs or finds its settings:
/// hooks, the config files (the fence lets a checked change to the main one
/// through), and the pointer to another folder to take both from.
const GIT_LOCKED: [&str; 4] = ["hooks", "config", "config.worktree", "commondir"];

/// True for `.git` and everything in it, at any depth and in any spelling:
/// read-only, and never created.
pub fn in_git(rel: &str) -> bool {
    rel.split('/').any(|part| part.eq_ignore_ascii_case(".git"))
}

/// A single path component the fence is willing to pass on.
/// Names the fence makes for its own temporary files are not for the agent.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['/', '\0'])
        && !name.to_lowercase().starts_with(".file-fence-")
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
    fn git_work_opens_the_repos_own_git_folder_except_what_git_runs() {
        let shut = policy();
        let open = policy().with_git_work(true);
        for rel in [
            ".git/HEAD",
            ".git/index",
            ".git/refs/heads/config",
            ".git/objects/ab/cd",
            ".git/config.lock",
            ".git/info/exclude",
        ] {
            assert!(shut.locked(rel), "{rel}");
            assert!(!open.locked(rel), "{rel}");
        }
        for rel in [
            ".git",
            ".GIT",
            ".git/config",
            ".git/CONFIG",
            ".git/config.worktree",
            ".git/hooks",
            ".git/Hooks/pre-commit",
            ".git/commondir",
            ".git/modules/a/config",
            ".git/modules/a/modules/b/hooks/x",
            ".git/worktrees/w/commondir",
            ".git/x/.git/HEAD",
            "sub/.git",
            "sub/.git/HEAD",
            "sub/.Git/objects/x",
        ] {
            assert!(open.locked(rel), "{rel}");
        }
        for rel in ["readme.md", "src/config", "hooks/x", ".github/workflows/ci.yml"] {
            assert!(!open.locked(rel) && !shut.locked(rel), "{rel}");
        }
        assert!(!valid_name(".file-fence-config-1-2") && !valid_name(".FILE-FENCE-x") && valid_name(".file-fences"));
    }

    #[test]
    fn git_work_can_cover_several_repos_in_folders() {
        let roots = ["api".to_string(), "web".to_string()];
        let open = policy().with_git_work(true).with_git_roots(&roots);
        for rel in [
            "api/.git/HEAD",
            "web/.git/objects/ab/cd",
            "API/.git/index",
            "web/.git/config.lock",
        ] {
            assert!(!open.locked(rel), "{rel}");
        }
        assert_eq!(open.own_git("api/.git/config"), Some(".git/config"));
        assert_eq!(open.own_git("api/src/.git/config"), None);
        for rel in [
            ".git",
            ".git/HEAD",
            "api/.git",
            "api/.git/config",
            "web/.git/hooks/pre-push",
            "api/.git/modules/x/config",
            "other/.git/HEAD",
            "api/vendor/.git/HEAD",
            "apix/.git/HEAD",
            "ap/.git/HEAD",
        ] {
            assert!(open.locked(rel), "{rel}");
        }
        assert!(!open.locked("api/src/main.rs") && !open.locked("notes.md"));
        // Without git work, naming repos opens nothing.
        assert!(policy().with_git_roots(&roots).locked("api/.git/HEAD"));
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
    fn shown_files_are_visible_and_nothing_else_in_their_folders_is() {
        let shown = [
            ".npmrc".to_string(),
            "infra/Secrets/app.enc.yaml".to_string(),
            "store/vault/public.txt".to_string(),
        ];
        let policy = Policy::new(&format!("{DEFAULT_PATTERNS}.npmrc\n"), &["store/vault/".to_string()])
            .unwrap()
            .with_shown(&shown);
        for rel in [
            ".npmrc",
            ".NPMRC",
            "infra/secrets/app.enc.yaml",
            "store/vault/public.txt",
        ] {
            assert!(!policy.is_hidden(rel, false), "{rel}");
        }
        for rel in ["infra", "infra/secrets", "INFRA/SECRETS", "store/vault"] {
            assert!(!policy.is_hidden(rel, true), "{rel}");
        }
        for rel in [
            "sub/.npmrc",
            "infra/secrets/real.key",
            "infra/secrets/other.yaml",
            "store/vault/private.txt",
            "other/secrets/app.enc.yaml",
        ] {
            assert!(policy.is_hidden(rel, false), "{rel}");
        }
        // A folder in place of a shown file, or a file in place of an opened folder, is not shown.
        assert!(policy.is_hidden("infra/secrets/app.enc.yaml", true));
        assert!(policy.is_hidden("infra/secrets/sub", true));
        for rel in ["infra", "infra/secrets", "store", "store/vault"] {
            assert!(policy.holds_hidden(rel), "{rel}");
        }
        assert!(!policy.holds_hidden("src"));
        // What is visible only by exception is known as such, in any spelling.
        for rel in [".npmrc", ".NPMRC", "infra/secrets/app.enc.yaml"] {
            assert!(policy.shown_only(rel, false), "{rel}");
        }
        for rel in ["infra/secrets", "Infra/Secrets", "store/vault"] {
            assert!(policy.shown_only(rel, true), "{rel}");
        }
        assert!(!policy.shown_only("infra", true) && !policy.shown_only("store", true));
        assert!(!policy.shown_only("readme.md", false) && !policy.shown_only("infra/secrets/real.key", false));
    }

    #[test]
    fn swapped_folders_hide_nothing_of_their_own() {
        let policy = policy().with_swapped(&["node_modules".to_string()]);
        assert_eq!(policy.swap_at("node_modules"), Some(0));
        assert_eq!(policy.swap_at("web/node_modules/a/node_modules/b"), Some(4));
        for rel in ["", "web", "web/node_modules2", "Node_Modules/x", "web/xnode_modules"] {
            assert_eq!(policy.swap_at(rel), None, "{rel}");
        }
        // Packages ship files with secret-looking names; they are not the user's.
        for rel in [
            "node_modules/pkg/test/server.pem",
            "web/node_modules/pkg/.env",
            "node_modules/a/secrets/x",
        ] {
            assert!(!policy.is_hidden(rel, false), "{rel}");
        }
        assert!(!policy.is_hidden("node_modules", true) && !policy.is_hidden("node_modules/pkg/secrets", true));
        // Inside a hidden folder it stays hidden, and other names are judged as ever.
        assert!(policy.is_hidden("secrets/node_modules/pkg/index.js", false));
        assert!(policy.is_hidden("private/node_modules", true));
        assert!(policy.is_hidden("Node_Modules/pkg/server.pem", false));
        assert!(policy.is_hidden("web/.env", false));
        // A `.git` in there is as shut as anywhere.
        assert!(policy.locked("node_modules/pkg/.git/config"));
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
