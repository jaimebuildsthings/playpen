//! The repo a run works on: finding it, refusing unsafe ones, and what is
//! hidden in it.

use crate::config::{code_root, Conf};
use crate::error::{fail, Res};
use crate::paths::{config_dir, config_file, data_dir, expand, home, real};
use crate::{hex, secrets, SELF_ROOT};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The repo the current folder belongs to: the outermost folder holding a
/// `.git`, looking no higher than `root` (or the home folder). git itself is
/// not asked, because a `.git` planted in a subfolder can point it anywhere.
pub(crate) fn find_repo(conf: &Conf) -> Res<PathBuf> {
    let cwd = real(&std::env::current_dir().map_err(|e| fail!("Cannot find the current folder: {e}"))?);
    let stop = [code_root(conf), Some(real(&home()))]
        .into_iter()
        .flatten()
        .find(|top| cwd.starts_with(top));
    let mut found = None;
    for dir in cwd.ancestors() {
        if stop.as_deref() == Some(dir) {
            break;
        }
        if dir.join(".git").symlink_metadata().is_ok() {
            found = Some(dir.to_path_buf());
        }
    }
    let root = found.ok_or_else(|| fail!("Not inside a git repo."))?;
    if root
        .join(".git")
        .symlink_metadata()
        .is_ok_and(|m| m.file_type().is_symlink())
    {
        return Err(fail!("Refusing to run: {}/.git is a symlink.", root.display()));
    }
    Ok(root)
}

/// `.git` entries below the repo root (submodules, nested repos), as paths
/// relative to the root. git commands run in those folders on the Mac obey
/// their config, so the agent must not be able to write them.
pub(crate) fn nested_git(root: &Path) -> BTreeSet<String> {
    fn walk(dir: &Path, rel: &str, top: bool, out: &mut BTreeSet<String>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            let child = if rel.is_empty() {
                name.clone()
            } else {
                format!("{rel}/{name}")
            };
            if name == ".git" {
                if !top {
                    out.insert(child);
                }
            } else if entry.file_type().is_ok_and(|t| t.is_dir()) {
                walk(&entry.path(), &child, false, out);
            }
        }
    }
    let mut out = BTreeSet::new();
    walk(root, "", true, &mut out);
    out
}

/// Refuse repos the agent must not be given.
pub(crate) fn check_repo(root: &Path, conf: &Conf) -> Res<()> {
    if let Some(code) = code_root(conf) {
        if root == code || !root.starts_with(&code) {
            return Err(fail!(
                "Refusing to run: {} is not a git repo under {} (`root` in {}).",
                root.display(),
                code.display(),
                config_file().display()
            ));
        }
    }
    check_guarded(root, conf)
}

/// Refuse a folder that is, or holds, something the agent must never be
/// given: playpen itself, a protected repo, or playpen's own files.
pub(crate) fn check_guarded(root: &Path, conf: &Conf) -> Res<()> {
    if let Some(inside) = guarded_inside(root, conf)?.first() {
        return Err(fail!(
            "Refusing to run: {} contains playpen's own repo or a protected repo ({inside}).",
            root.display()
        ));
    }
    Ok(())
}

/// Refuse to persist in the home folder itself or in `/`: the agent would
/// be able to write to all of it. `folder` and `home` are resolved paths.
pub(crate) fn check_persist_folder(folder: &Path, home: &Path) -> Res<()> {
    let what = if folder == home {
        "your home folder"
    } else if folder.parent().is_none() {
        "the filesystem root"
    } else {
        return Ok(());
    };
    Err(fail!(
        "--persist: refusing to work in {what} ({}): the agent could write to all of it. \
         Use a subfolder, such as --persist=~/notes.",
        folder.display()
    ))
}

/// playpen's own repo and the protected ones.
fn guarded(conf: &Conf) -> Vec<(&'static str, PathBuf)> {
    let mut guarded = vec![("playpen's own repo", PathBuf::from(SELF_ROOT))];
    let protect = conf.get("protect").map_or("", String::as_str);
    guarded.extend(
        protect
            .split(',')
            .filter(|p| !p.trim().is_empty())
            .map(|p| ("a protected repo", expand(p))),
    );
    guarded
}

/// The guarded repos inside `root`, as paths relative to it. Refuses a
/// `root` that is one, is inside one, or holds playpen's own files.
pub(crate) fn guarded_inside(root: &Path, conf: &Conf) -> Res<Vec<String>> {
    let mut inside = Vec::new();
    for (label, path) in guarded(conf) {
        let path = real(&path);
        if root.starts_with(&path) {
            return Err(fail!(
                "Refusing to run: {} is, or is inside, {label} ({}).",
                root.display(),
                path.display()
            ));
        }
        if let Ok(rel) = path.strip_prefix(root) {
            // A name that is not text can't be named to the fence, so the
            // whole folder is refused.
            let rel = rel.to_str().ok_or_else(|| {
                fail!(
                    "Refusing to run: {} contains {label} ({}).",
                    root.display(),
                    path.display()
                )
            })?;
            inside.push(rel.to_string());
        }
    }
    for (label, path) in [("config", config_dir()), ("data", data_dir())] {
        let path = real(&path);
        if path.starts_with(root) {
            return Err(fail!(
                "Refusing to run: playpen's {label} folder ({}) is inside this repo, where the agent could change it.",
                path.display()
            ));
        }
    }
    Ok(inside)
}

/// A name for the repo that is unique to its path.
pub(crate) fn repo_id(root: &Path) -> String {
    let digest = hex(&Sha256::digest(root.as_os_str().as_encoded_bytes()));
    format!(
        "{}-{}",
        root.file_name().unwrap_or_default().to_string_lossy(),
        &digest[..10]
    )
}

/// The folder `--org NAME` names: NAME under `root`, or a path. Also the
/// guarded repos inside it, relative to it, which the agent must not get.
pub(crate) fn find_org(name: &str, conf: &Conf, cwd: &Path) -> Res<(PathBuf, Vec<String>)> {
    let path_like = name.contains('/') || name.starts_with('~') || name.starts_with('.');
    let folder = match (path_like, code_root(conf)) {
        (true, _) => real(&cwd.join(expand(name))),
        (false, Some(code)) => real(&code.join(name)),
        (false, None) => {
            return Err(fail!(
                "--org {name}: give a path, or set `root` in {} to the folder that holds {name}.",
                config_file().display()
            ))
        }
    };
    if !folder.is_dir() {
        return Err(fail!("--org: {} is not an existing folder.", folder.display()));
    }
    if folder.join(".git").symlink_metadata().is_ok() {
        return Err(fail!(
            "--org: {} is itself a git repo; run pen there instead.",
            folder.display()
        ));
    }
    if let Some(code) = code_root(conf) {
        if folder == code || !folder.starts_with(&code) {
            return Err(fail!(
                "Refusing to run: {} is not a folder under {} (`root` in {}).",
                folder.display(),
                code.display(),
                config_file().display()
            ));
        }
    }
    let kept_out = guarded_inside(&folder, conf)?;
    Ok((folder, kept_out))
}

/// The git repos directly inside an `--org` folder, by folder name. Links
/// are not followed, and a `.git` that is not a real folder does not count.
pub(crate) fn org_repos(folder: &Path) -> Res<Vec<String>> {
    let entries = std::fs::read_dir(folder).map_err(|e| fail!("Cannot read {}: {e}", folder.display()))?;
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter(|entry| {
            entry
                .path()
                .join(".git")
                .symlink_metadata()
                .is_ok_and(|git| git.is_dir())
        })
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    names.sort();
    if names.is_empty() {
        return Err(fail!(
            "--org: there are no git repos directly inside {}.",
            folder.display()
        ));
    }
    Ok(names)
}

/// Every pattern file that applies in an `--org` folder: the global one,
/// the folder's own, and that of each repo in it.
pub(crate) fn org_pattern_files(folder: &Path, repos: &[String]) -> Vec<PathBuf> {
    let [global, own] = pattern_files(folder);
    let of_repos = repos.iter().map(|name| {
        let [_, repo] = pattern_files(&folder.join(name));
        repo
    });
    [global, own].into_iter().chain(of_repos).collect()
}

/// The user's pattern files: the global one, then this repo's.
pub(crate) fn pattern_files(root: &Path) -> [PathBuf; 2] {
    [
        config_dir().join("hide"),
        config_dir().join("repos").join(repo_id(root)).join("hide"),
    ]
}

/// What is hidden in a repo: (hidden paths, notes, every pattern in use).
pub(crate) fn find_hidden(root: &Path) -> Res<(Vec<secrets::Hidden>, Vec<String>, String)> {
    find_hidden_with(root, &pattern_files(root))
}

/// The same, with the pattern files given.
pub(crate) fn find_hidden_with(root: &Path, files: &[PathBuf]) -> Res<(Vec<secrets::Hidden>, Vec<String>, String)> {
    let patterns = secrets::rules_text(files).map_err(|e| fail!("Refusing to start: {e}"))?;
    let rules = secrets::parse_patterns(&patterns).map_err(|e| fail!("Refusing to start: {e}"))?;
    let (hidden, notes) = secrets::scan(root, &rules).map_err(|problems| {
        fail!(
            "Refusing to start: some of the repo can't be checked or hidden:\n{}",
            problems.iter().map(|p| format!("  {p}")).collect::<Vec<_>>().join("\n")
        )
    })?;
    Ok((hidden, notes, patterns))
}

/// git in the repo at `repo`, set up so that the repo cannot start a program.
fn repo_git(repo: &Path) -> Command {
    let mut git = Command::new("git");
    git.arg("--git-dir")
        .arg(repo.join(".git"))
        .arg("--work-tree")
        .arg(repo)
        // The repo's own config must not get to start a program on the Mac:
        // no file watcher, and no fetch of a missing object, which would run
        // whatever the config names as the remote's program.
        .args(["-c", "core.fsmonitor=false", "-c", "protocol.allow=never"])
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .current_dir(repo)
        .stderr(Stdio::null());
    git
}

/// The regular files at or below `path`, as paths relative to `root`.
fn files_below(root: &Path, rel: &str, out: &mut Vec<String>) {
    let path = root.join(rel);
    let Ok(info) = path.symlink_metadata() else { return };
    if info.is_file() {
        out.push(rel.to_string());
    } else if info.is_dir() {
        for entry in std::fs::read_dir(&path).into_iter().flatten().flatten() {
            if let Ok(name) = entry.file_name().into_string() {
                files_below(root, &format!("{rel}/{name}"), out);
            }
        }
    }
}

/// A hidden file that is shown, with the SHA-256 of what it held when it was
/// checked. The fence checks that again before it shows the file.
pub(crate) struct Shown {
    pub(crate) rel: String,
    pub(crate) sha256: String,
}

/// A file larger than this stays hidden: it is read whole to be checked.
const SHOWN_LIMIT: u64 = 4 << 20;

/// What a regular file holds, if it is exactly `size` bytes. Never follows a link.
fn read_exactly(path: &Path, size: u64) -> Option<Vec<u8>> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let info = file.metadata().ok()?;
    if !info.is_file() || info.len() != size {
        return None;
    }
    let mut content = Vec::new();
    file.take(size + 1).read_to_end(&mut content).ok()?;
    (content.len() as u64 == size).then_some(content)
}

/// The hash git gives this content, taken as it is: no line-ending or filter
/// conversion, so a file that git would change on the way in counts as changed.
fn blob_hash(repo: &Path, content: &[u8]) -> Option<String> {
    use std::io::Write;
    let mut child = repo_git(repo)
        .args(["hash-object", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    let written = child.stdin.take().expect("stdin was piped").write_all(content);
    let output = child.wait_with_output().ok()?;
    if written.is_err() || !output.status.success() {
        return None;
    }
    Some(String::from_utf8(output.stdout).ok()?.trim().to_string())
}

/// Of `files` (relative to the repo), those whose content is exactly what
/// the repo's last commit holds for that path, each with the SHA-256 of that
/// content. Empty when git can't say.
fn as_committed(repo: &Path, files: &[String]) -> Vec<(String, String)> {
    // "It is in the history anyway" only holds if the history is in this
    // repo's own folder, which is what the agent gets.
    if repo.join(".git/objects/info/alternates").symlink_metadata().is_ok() {
        return Vec::new();
    }
    let Ok(tree) = repo_git(repo).args(["ls-tree", "-r", "-l", "-z", "HEAD"]).output() else {
        return Vec::new();
    };
    if !tree.status.success() {
        return Vec::new();
    }
    // Lines are `<mode> blob <hash> <size>\t<path>`. Links and submodules are left out.
    let committed: HashMap<&str, (&str, u64)> = std::str::from_utf8(&tree.stdout)
        .unwrap_or("")
        .split('\0')
        .filter_map(|line| line.split_once('\t'))
        .filter_map(|(head, path)| {
            let mut parts = head.split_ascii_whitespace();
            let (mode, _, hash, size) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
            mode.starts_with("100").then_some((path, (hash, size.parse().ok()?)))
        })
        .collect();
    let mut same = Vec::new();
    for file in files {
        let Some(&(hash, size)) = committed.get(file.as_str()) else {
            continue;
        };
        // Read once, and only if the size matches: both hashes are of the
        // same bytes, and a file blown up to hang the launch is never read.
        if size > SHOWN_LIMIT {
            continue;
        }
        let Some(content) = read_exactly(&repo.join(file), size) else {
            continue;
        };
        if blob_hash(repo, &content).as_deref() == Some(hash) {
            same.push((file.clone(), hex(&Sha256::digest(&content))));
        }
    }
    same
}

/// Hidden files that are committed and unchanged. The agent can read their
/// content from the repo's history anyway, so hiding them only makes them
/// look deleted. They are taken out of `hidden`; a hidden folder that holds
/// some stays in it, and the fence shows those files and nothing else there.
///
/// `repos`: the repos under `root` by folder, "" for `root` itself. A file
/// the agent got git to list cannot pass: its content must match too.
/// `kept_out`: folders the agent is not given; nothing in them is shown.
pub(crate) fn shown_as_committed(
    root: &Path,
    repos: &[String],
    kept_out: &[String],
    hidden: &mut Vec<secrets::Hidden>,
) -> Vec<Shown> {
    let mut candidates = Vec::new();
    for item in hidden.iter() {
        files_below(root, &item.rel, &mut candidates);
    }
    candidates.retain(|rel| {
        !kept_out
            .iter()
            .any(|out| rel == out || rel.strip_prefix(out.as_str()).is_some_and(|rest| rest.starts_with('/')))
    });
    let mut shown = Vec::new();
    for repo in repos {
        let prefix = if repo.is_empty() {
            String::new()
        } else {
            format!("{repo}/")
        };
        let inside: Vec<String> = candidates
            .iter()
            .filter_map(|rel| rel.strip_prefix(&prefix))
            .map(str::to_string)
            .collect();
        if inside.is_empty() || !root.join(repo).join(".git").is_dir() {
            continue;
        }
        shown.extend(
            as_committed(&root.join(repo), &inside)
                .into_iter()
                .map(|(rel, sha256)| Shown {
                    rel: format!("{prefix}{rel}"),
                    sha256,
                }),
        );
    }
    shown.sort_by(|a, b| a.rel.cmp(&b.rel));
    hidden.retain(|item| item.is_dir || !shown.iter().any(|file| file.rel == item.rel));
    shown
}

pub(crate) fn print_shown(shown: &[Shown], limit: usize) {
    if shown.is_empty() {
        return;
    }
    eprintln!(
        "playpen: read-only, not hidden, as they are committed and unchanged ({}):",
        shown.len()
    );
    for file in shown.iter().take(limit) {
        eprintln!("  {}", file.rel);
    }
    if shown.len() > limit {
        eprintln!("  ... and {} more: see `pen hidden`", shown.len() - limit);
    }
}

pub(crate) fn print_hidden(hidden: &[secrets::Hidden], notes: &[String]) {
    if hidden.is_empty() && notes.is_empty() {
        eprintln!("playpen: no secret files found to hide");
        return;
    }
    eprintln!("playpen: hidden from the container ({}):", hidden.len());
    for item in hidden {
        let slash = if item.is_dir { "/" } else { "" };
        if item.why.starts_with("matches") {
            eprintln!("  {}{slash}", item.rel);
        } else {
            eprintln!("  {}{slash}  ({})", item.rel, item.why);
        }
    }
    for note in notes {
        eprintln!("  {note}");
    }
}

/// Gitignored files and folders the agent can still see. Mostly build output,
/// but a secret that no pattern names shows up here too. Only a hint: empty
/// when git can't say.
pub(crate) fn ignored_but_visible(root: &Path, hidden: &[secrets::Hidden]) -> Vec<String> {
    if !root.join(".git").exists() {
        return Vec::new();
    }
    let listed = Command::new("git")
        .arg("--git-dir")
        .arg(root.join(".git"))
        .arg("--work-tree")
        .arg(root)
        // The repo's own config must not get to start a program on the Mac.
        .args(["-c", "core.fsmonitor=false"])
        .args([
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
            "-z",
        ])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .current_dir(root)
        .stderr(Stdio::null())
        .output();
    let Ok(listed) = listed else { return Vec::new() };
    let is_hidden = |path: &str| {
        hidden
            .iter()
            .any(|h| path == h.rel || path.starts_with(&format!("{}/", h.rel)))
    };
    let mut visible: Vec<String> = String::from_utf8_lossy(&listed.stdout)
        .split('\0')
        .filter(|entry| !entry.is_empty() && !entry.ends_with(".DS_Store"))
        .filter(|entry| !is_hidden(entry.trim_end_matches('/')))
        // Not visible either: the sandbox has its own.
        .filter(|entry| !entry.split('/').any(|part| secrets::SWAPPED.contains(&part)))
        .map(str::to_string)
        .collect();
    visible.sort_by_key(|entry| entry.ends_with('/')); // files first
    visible
}

/// Print up to `limit` of them.
pub(crate) fn print_ignored(visible: &[String], limit: usize) {
    if visible.is_empty() {
        return;
    }
    eprintln!(
        "playpen: gitignored but visible to the agent ({}); if any holds secrets, hide it with `pen hide`:",
        visible.len()
    );
    for entry in visible.iter().take(limit) {
        eprintln!("  {entry}");
    }
    if visible.len() > limit {
        eprintln!("  ... and {} more: see `pen hidden`", visible.len() - limit);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conf(pairs: &[(&str, &str)]) -> Conf {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn persist_refuses_the_home_folder_and_the_filesystem_root() {
        let home = Path::new("/Users/me");
        check_persist_folder(Path::new("/Users/me/notes"), home).unwrap();
        check_persist_folder(Path::new("/srv/notes"), home).unwrap();
        for bad in ["/Users/me", "/Users/me/", "/"] {
            let err = check_persist_folder(Path::new(bad), home).unwrap_err();
            assert!(err.0.contains("subfolder"), "{bad}: {}", err.0);
        }
    }

    #[test]
    fn without_a_root_any_repo_is_allowed_except_protected_ones() {
        let conf = conf(&[("protect", "/srv/work/a")]);
        check_repo(Path::new("/srv/work/project"), &conf).unwrap();
        check_repo(Path::new("/elsewhere/project"), &conf).unwrap();
        assert!(check_repo(Path::new("/srv/work/a"), &conf).is_err());
        assert!(check_repo(Path::new(SELF_ROOT), &conf).is_err());
        // A repo that holds playpen's own config (such as the home folder) is refused.
        assert!(check_repo(&real(&home()), &conf).is_err());
    }

    #[test]
    fn root_and_protected_repos_come_from_the_config() {
        let conf = conf(&[("root", "/srv/work"), ("protect", "/srv/work/a, ~/b,")]);
        check_repo(Path::new("/srv/work/project"), &conf).unwrap();
        check_repo(Path::new("/srv/work/group/project"), &conf).unwrap();
        for bad in [
            "/srv/work",
            "/srv",
            "/srv/other/project",
            "/srv/work/a",
            "/srv/work/a/sub",
            "/tmp/x",
        ] {
            assert!(check_repo(Path::new(bad), &conf).is_err(), "{bad}");
        }
        let conf = self::conf(&[("root", "~"), ("protect", "~/b")]);
        check_repo(&home().join("c"), &conf).unwrap();
        assert!(check_repo(&home().join("b"), &conf).is_err());
    }

    #[test]
    fn own_repo_is_always_refused() {
        let me = PathBuf::from(SELF_ROOT);
        let parent = me.parent().unwrap();
        let conf = conf(&[("root", parent.parent().unwrap().to_str().unwrap())]);
        check_repo(&parent.join("some-other-project"), &conf).unwrap();
        for bad in [me.clone(), me.join("sub"), parent.to_path_buf()] {
            assert!(check_repo(&bad, &conf).is_err(), "{}", bad.display());
        }
    }
}
