//! Find the secret files in a repo that must be hidden from the container.
//! The patterns themselves are in file-fence/src/rules.rs.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub use crate::rules::{find_match, parse_patterns, Rule, DEFAULT_PATTERNS};

/// The default patterns followed by those in each existing file, in order.
pub fn rules_text(files: &[PathBuf]) -> Result<String, String> {
    let mut text = DEFAULT_PATTERNS.to_string();
    for file in files {
        match fs::read_to_string(file) {
            Ok(more) => {
                text.push_str(more.trim_start_matches('\u{feff}'));
                text.push('\n');
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("cannot read {}: {e}", file.display())),
        }
    }
    parse_patterns(&text)?;
    Ok(text)
}

#[derive(Debug, Clone)]
pub struct Hidden {
    pub rel: String,
    pub is_dir: bool,
    pub why: String,
}

struct Scan<'a> {
    root: PathBuf,
    rules: &'a [Rule],
    hidden: BTreeMap<String, Hidden>,
    notes: Vec<String>,
    problems: Vec<String>,
    /// (device, inode) -> names of files that have more than one hard link,
    /// with whether each is already inside a hidden folder.
    links: HashMap<(u64, u64), Vec<(String, bool)>>,
}

impl Scan<'_> {
    fn add(&mut self, rel: String, is_dir: bool, why: String) {
        self.hidden.entry(rel.clone()).or_insert(Hidden { rel, is_dir, why });
    }

    fn walk(&mut self, folder: &Path, rel_folder: &str, covered: bool) {
        let shown = if rel_folder.is_empty() { "." } else { rel_folder };
        let mut entries = match fs::read_dir(folder).and_then(|d| d.collect::<Result<Vec<_>, _>>()) {
            Ok(entries) => entries,
            Err(e) => return self.problems.push(format!("cannot read {shown}/ ({e})")),
        };
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                self.problems.push(format!(
                    "cannot check {shown}/{} (name is not valid UTF-8)",
                    entry.file_name().to_string_lossy()
                ));
                continue;
            };
            let rel = if rel_folder.is_empty() {
                name.clone()
            } else {
                format!("{rel_folder}/{name}")
            };
            let info = match entry.path().symlink_metadata() {
                Ok(info) => info,
                Err(e) => {
                    self.problems.push(format!("cannot inspect {rel} ({e})"));
                    continue;
                }
            };
            if info.is_dir() && SWAPPED.contains(&name.as_str()) {
                // Never given to the agent: it gets the sandbox's own instead.
                continue;
            }
            if info.file_type().is_symlink() {
                // Also inside a hidden folder: the target may be outside it.
                self.symlink(&entry.path(), &rel, &name);
            } else if info.is_dir() {
                let hit = if covered {
                    None
                } else {
                    find_match(self.rules, &rel, &name, true)
                };
                let why = hit.map(|rule| format!("matches {}", rule.text));
                let is_hit = why.is_some();
                if let Some(why) = why {
                    self.add(rel.clone(), true, why);
                }
                self.walk(&entry.path(), &rel, covered || is_hit);
            } else {
                if info.nlink() > 1 {
                    self.links
                        .entry((info.dev(), info.ino()))
                        .or_default()
                        .push((rel.clone(), covered));
                }
                if !covered {
                    if let Some(rule) = find_match(self.rules, &rel, &name, false) {
                        let why = format!("matches {}", rule.text);
                        self.add(rel, false, why);
                    }
                }
            }
        }
    }

    /// A symlink with a secret name: what it points at is the secret.
    fn symlink(&mut self, path: &Path, rel: &str, name: &str) {
        let Ok(target) = fs::canonicalize(path) else {
            return; // dangling: nothing to read
        };
        let target_is_dir = target.is_dir();
        if find_match(self.rules, rel, name, target_is_dir).is_none() {
            return;
        }
        match target.strip_prefix(&self.root) {
            Err(_) => self.notes.push(format!("{rel} -> outside the repo, not mounted")),
            Ok(inside) if inside.as_os_str().is_empty() => {
                self.problems.push(format!("{rel} is a symlink to the repo root"))
            }
            Ok(inside) => match inside.to_str() {
                Some(inside) => self.add(inside.to_string(), target_is_dir, format!("target of symlink {rel}")),
                None => self
                    .problems
                    .push(format!("cannot hide the target of {rel} (name is not valid UTF-8)")),
            },
        }
    }

    fn under_hidden_dir(&self, rel: &str) -> bool {
        rel.match_indices('/')
            .any(|(i, _)| self.hidden.get(&rel[..i]).is_some_and(|h| h.is_dir))
    }
}

/// Return (hidden, notes) for the repo at `root`, or the list of reasons why
/// part of it cannot be inspected or hidden.
///
/// hidden: paths to cover with something empty, each a real file or folder
/// inside the repo. Symlinks are resolved to what they point at, and other
/// hard links to a hidden file are included.
/// notes: matching symlinks that need no cover because their target is not
/// in the repo, so it is not mounted at all.
/// Folder names the agent never gets from the repo, at any depth: the fence
/// serves the sandbox's own Linux copy in their place.
pub const SWAPPED: [&str; 1] = ["node_modules"];

pub fn scan(root: &Path, rules: &[Rule]) -> Result<(Vec<Hidden>, Vec<String>), Vec<String>> {
    let root = fs::canonicalize(root).map_err(|e| vec![format!("cannot open the repo ({e})")])?;
    let mut scan = Scan {
        root: root.clone(),
        rules,
        hidden: BTreeMap::new(),
        notes: Vec::new(),
        problems: Vec::new(),
        links: HashMap::new(),
    };
    scan.walk(&root, "", false);

    // Other names for the same file (hard links) must be hidden too.
    let mut secret_inodes = HashSet::new();
    for (key, names) in &scan.links {
        if names
            .iter()
            .any(|(rel, covered)| *covered || scan.hidden.contains_key(rel) || scan.under_hidden_dir(rel))
        {
            secret_inodes.insert(*key);
        }
    }
    for key in secret_inodes {
        for (rel, _) in scan.links[&key].clone() {
            scan.add(rel, false, "hard link to a hidden file".to_string());
        }
    }

    let result: Vec<Hidden> = scan
        .hidden
        .values()
        .filter(|h| !scan.under_hidden_dir(&h.rel))
        .cloned()
        .collect();
    for item in &result {
        if item.rel.contains(['\n', '\r']) {
            scan.problems
                .push(format!("cannot hide {:?} (line break in its name)", item.rel));
        }
    }
    if scan.problems.is_empty() {
        Ok((result, scan.notes))
    } else {
        Err(scan.problems)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::sync::atomic::{AtomicU32, Ordering};

    fn secret(rel: &str, is_dir: bool, extra: &str) -> bool {
        let rules = parse_patterns(&format!("{DEFAULT_PATTERNS}{extra}")).unwrap();
        find_match(&rules, rel, rel.rsplit('/').next().unwrap(), is_dir).is_some()
    }

    #[test]
    fn default_patterns() {
        for rel in [
            ".env",
            ".env.local",
            ".env.production",
            "a/b/.env",
            "x/server.pem",
            "id_rsa.key",
            "deep/er/credentials.json",
            ".ENV",
            "KEY.PEM",
        ] {
            assert!(secret(rel, false, ""), "{rel}");
        }
        assert!(secret("a/secrets", true, ""));
        assert!(secret("Secrets", true, ""));
    }

    #[test]
    fn examples_and_lookalikes_stay_visible() {
        for rel in [
            ".env.example",
            ".env.sample",
            ".env.template",
            "a/.env.dist",
            ".env.local.example",
            "env",
            "environment.ts",
            "keys.txt",
            "secrets",
            "my.pem.txt",
            "credentials.json.md",
        ] {
            assert!(!secret(rel, false, ""), "{rel}");
        }
    }

    #[test]
    fn user_patterns() {
        assert!(secret("x/prod.tfvars", false, "*.tfvars\n"));
        assert!(secret("config/private", true, "config/private/\n"));
        assert!(!secret("other/private", true, "config/private/\n"));
        assert!(secret(".env.example", false, ".env.example\n"));
        assert!(!secret("a/dev.key", false, "!dev.key\n"));
        assert!(parse_patterns("[bad\n").is_err());
        assert!(secret("config/prod.yaml", false, "**/config/prod.yaml\n"));
        assert!(secret("sub/deep/config/prod.yaml", false, "**/config/prod.yaml\n"));
        assert!(!secret("sub/config/prod.yaml", false, "config/prod.yaml\n"));
        assert_eq!(parse_patterns("\u{feff}*.tfvars\n").unwrap().len(), 1);
        assert!(find_match(
            &parse_patterns("\u{feff}*.tfvars\n").unwrap(),
            "x.tfvars",
            "x.tfvars",
            false
        )
        .is_some());
    }

    struct Repo(PathBuf);

    impl Repo {
        fn new() -> Repo {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!(
                "playpen-scan-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::SeqCst)
            ));
            fs::create_dir_all(dir.join("repo")).unwrap();
            Repo(fs::canonicalize(dir).unwrap())
        }
        fn root(&self) -> PathBuf {
            self.0.join("repo")
        }
        fn make(&self, rel: &str) -> PathBuf {
            let path = self.root().join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, "FAKE-SECRET").unwrap();
            path
        }
        fn scan(&self) -> Result<(Vec<String>, Vec<String>), Vec<String>> {
            let rules = parse_patterns(DEFAULT_PATTERNS).unwrap();
            scan(&self.root(), &rules).map(|(hidden, notes)| {
                (
                    hidden
                        .iter()
                        .map(|h| format!("{}{}", h.rel, if h.is_dir { "/" } else { "" }))
                        .collect(),
                    notes,
                )
            })
        }
    }

    impl Drop for Repo {
        fn drop(&mut self) {
            let _ = std::process::Command::new("chmod")
                .arg("-R")
                .arg("u+rwx")
                .arg(&self.0)
                .status();
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn files_and_folders_at_any_depth() {
        let repo = Repo::new();
        for rel in [
            ".env",
            ".env.example",
            "a/b/c/.env.local",
            "a/tls/site.pem",
            "a/id.key",
            "credentials.json",
            "x/secrets/token",
            "x/secrets/.env",
            "readme.md",
        ] {
            repo.make(rel);
        }
        assert_eq!(
            repo.scan().unwrap().0,
            [
                ".env",
                "a/b/c/.env.local",
                "a/id.key",
                "a/tls/site.pem",
                "credentials.json",
                "x/secrets/"
            ]
        );
    }

    #[test]
    fn swapped_folders_are_not_looked_into() {
        let repo = Repo::new();
        for rel in [
            "node_modules/pkg/test/server.pem",
            "web/node_modules/pkg/.env",
            "web/.env",
        ] {
            repo.make(rel);
        }
        repo.make("store/prod-values");
        symlink("../../store/prod-values", repo.root().join("node_modules/pkg/.env")).unwrap();
        // A file named like one is looked at as any other.
        repo.make("docs/node_modules");
        assert_eq!(repo.scan().unwrap().0, ["web/.env"]);
    }

    #[test]
    fn symlink_named_like_a_secret_hides_its_target() {
        let repo = Repo::new();
        repo.make("store/prod-values");
        repo.make("store/keys/a");
        repo.make("app/x");
        symlink("../store/prod-values", repo.root().join("app/.env")).unwrap();
        symlink("store/keys", repo.root().join("secrets")).unwrap();
        assert_eq!(repo.scan().unwrap().0, ["store/keys/", "store/prod-values"]);
    }

    #[test]
    fn secret_named_symlink_inside_a_hidden_folder_still_hides_its_target() {
        let repo = Repo::new();
        repo.make("store/prod-values");
        repo.make("secrets/x");
        symlink("../store/prod-values", repo.root().join("secrets/.env")).unwrap();
        assert_eq!(repo.scan().unwrap().0, ["secrets/", "store/prod-values"]);
    }

    #[test]
    fn plain_symlink_to_a_secret_needs_only_the_target() {
        let repo = Repo::new();
        repo.make(".env");
        symlink(".env", repo.root().join("settings")).unwrap();
        assert_eq!(repo.scan().unwrap().0, [".env"]);
    }

    #[test]
    fn symlink_out_of_the_repo_is_noted_not_mounted() {
        let repo = Repo::new();
        fs::write(repo.0.join("outside.env"), "FAKE-SECRET").unwrap();
        symlink(repo.0.join("outside.env"), repo.root().join(".env")).unwrap();
        symlink("nowhere", repo.root().join("dangling.key")).unwrap();
        let (hidden, notes) = repo.scan().unwrap();
        assert!(hidden.is_empty());
        assert_eq!(notes.len(), 1);
        assert!(notes[0].starts_with(".env "));
    }

    #[test]
    fn hard_links_are_hidden_too() {
        let repo = Repo::new();
        fs::hard_link(repo.make(".env"), repo.root().join("innocent.txt")).unwrap();
        fs::hard_link(repo.make("secrets/token"), repo.root().join("copy-of-token")).unwrap();
        assert_eq!(
            repo.scan().unwrap().0,
            [".env", "copy-of-token", "innocent.txt", "secrets/"]
        );
    }

    #[test]
    fn unreadable_folder_refuses() {
        let repo = Repo::new();
        repo.make("locked/.env");
        fs::set_permissions(repo.root().join("locked"), fs::Permissions::from_mode(0o000)).unwrap();
        let problems = repo.scan().unwrap_err();
        assert!(problems[0].contains("locked"), "{problems:?}");
    }

    #[test]
    fn symlink_to_the_repo_root_refuses() {
        let repo = Repo::new();
        symlink(".", repo.root().join("secrets")).unwrap();
        assert!(repo.scan().is_err());
    }
}
