//! The changes the agent may make to `.git/config` when it is allowed to
//! work with git. git obeys that file on the Mac too, and many of its
//! settings name a program to run, so only two kinds of change pass: a new
//! branch's upstream, and a new remote on GitHub.
//!
//! Both files must be written the plain way git writes them. Comments,
//! quotes, backslashes and keys without a value are refused, so that this
//! reading of the file cannot differ from git's.

#[derive(Clone, Debug, PartialEq)]
struct Entry {
    /// Lower case: git ignores case here.
    section: String,
    /// The quoted part of `[branch "name"]`. Case matters.
    sub: Option<String>,
    /// Lower case.
    key: String,
    value: String,
}

fn parse(text: &str) -> Option<Vec<Entry>> {
    let mut entries = Vec::new();
    let mut current: Option<(String, Option<String>)> = None;
    for line in text.split('\n') {
        if line.chars().any(|c| c.is_control() && c != '\t') || line.contains(['\\', '#', ';']) {
            return None;
        }
        let line = line.trim_matches([' ', '\t']);
        if line.is_empty() {
            continue;
        }
        if let Some(header) = line.strip_prefix('[') {
            let header = header.strip_suffix(']')?;
            let (name, sub) = match header.split_once(' ') {
                None => (header, None),
                Some((name, quoted)) => (name, Some(quoted.strip_prefix('"')?.strip_suffix('"')?)),
            };
            let plain = !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
            if !plain || sub.is_some_and(|sub| sub.contains('"')) {
                return None;
            }
            current = Some((name.to_ascii_lowercase(), sub.map(str::to_string)));
        } else {
            let (key, value) = line.split_once('=')?;
            let (key, value) = (key.trim_matches([' ', '\t']), value.trim_matches([' ', '\t']));
            let named = key.starts_with(|c: char| c.is_ascii_alphabetic())
                && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
            if !named || value.contains(['"', '[', ']']) {
                return None;
            }
            let (section, sub) = current.clone()?;
            entries.push(Entry {
                section,
                sub,
                key: key.to_ascii_lowercase(),
                value: value.to_string(),
            });
        }
    }
    Some(entries)
}

/// Letters, digits and `._/-` (plus `extra`), not starting with `-` and with no `..`.
fn plain(text: &str, extra: &str) -> bool {
    !text.is_empty()
        && !text.starts_with('-')
        && !text.contains("..")
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._/-".contains(c) || extra.contains(c))
}

fn on_github(url: &str) -> bool {
    url.strip_prefix("https://github.com/")
        .is_some_and(|path| plain(path, ""))
}

/// True for a setting the agent may add.
fn harmless(entry: &Entry) -> bool {
    let value = entry.value.as_str();
    if !entry.sub.as_deref().is_some_and(|name| plain(name, "")) {
        return false;
    }
    match (entry.section.as_str(), entry.key.as_str()) {
        ("branch", "remote" | "pushremote") => (plain(value, "") && !value.contains('/')) || on_github(value),
        ("branch", "merge" | "gh-merge-base" | "vscode-merge-base") => plain(value, ""),
        ("remote", "url" | "pushurl") => on_github(value),
        ("remote", "fetch") => value
            .strip_prefix('+')
            .unwrap_or(value)
            .split_once(':')
            .is_some_and(|(from, to)| plain(from, "*") && plain(to, "*")),
        ("remote", "gh-resolved") => plain(value, ""),
        _ => false,
    }
}

/// May `.git/config` holding `old` be replaced by `new`?
///
/// Everything outside `[branch "x"]` and `[remote "x"]` must stay as it is.
/// Inside them, settings may be removed, and harmless ones added, but only
/// for a branch or remote that is not there yet: an existing branch must not
/// start to pull from somewhere else. `gh-resolved` is the exception.
pub fn change_allowed(old: &str, new: &str) -> bool {
    let (Some(old), Some(new)) = (parse(old), parse(new)) else {
        return false;
    };
    let open = |entry: &&Entry| matches!(entry.section.as_str(), "branch" | "remote") && entry.sub.is_some();
    let fixed = |entries: &[Entry]| entries.iter().filter(|entry| !open(entry)).cloned().collect::<Vec<_>>();
    if fixed(&old) != fixed(&new) {
        return false;
    }
    let existed = |entry: &Entry| {
        old.iter()
            .any(|was| was.section == entry.section && was.sub == entry.sub)
    };
    new.iter()
        .filter(open)
        .all(|entry| old.contains(entry) || (harmless(entry) && (!existed(entry) || entry.key == "gh-resolved")))
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: &str = "[core]\n\trepositoryformatversion = 0\n\tbare = false\n[remote \"origin\"]\n\turl = git@github.com:me/repo.git\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n[branch \"main\"]\n\tremote = origin\n\tmerge = refs/heads/main\n";

    fn with(extra: &str) -> String {
        format!("{OLD}{extra}")
    }

    #[test]
    fn what_git_and_gh_write_for_a_new_branch_or_remote_passes() {
        for new in [
            OLD.to_string(),
            with("[branch \"dependabot/npm/x-1.2\"]\n\tremote = origin\n\tmerge = refs/heads/dependabot/npm/x-1.2\n"),
            with("[branch \"pr\"]\n\tremote = https://github.com/fork/repo.git\n\tpushRemote = https://github.com/fork/repo.git\n\tmerge = refs/heads/fix\n"),
            with("[remote \"fork\"]\n\turl = https://github.com/fork/repo.git\n\tfetch = +refs/heads/*:refs/remotes/fork/*\n"),
            OLD.replace("\tfetch = +refs/heads/*:refs/remotes/origin/*\n", "\tfetch = +refs/heads/*:refs/remotes/origin/*\n\tgh-resolved = base\n"),
            OLD.replace("[branch \"main\"]\n\tremote = origin\n\tmerge = refs/heads/main\n", ""),
        ] {
            assert!(change_allowed(OLD, &new), "{new}");
        }
    }

    #[test]
    fn anything_git_could_run_or_be_misled_by_is_refused() {
        for new in [
            with("[core]\n\tfsmonitor = /workspace/evil\n"),
            OLD.replace("bare = false", "bare = false\n\tsshCommand = /workspace/evil"),
            OLD.replace("bare = false", "bare = true"),
            with("[alias]\n\tst = !/workspace/evil\n"),
            with("[include]\n\tpath = /workspace/evil\n"),
            with("[filter \"x\"]\n\tclean = /workspace/evil\n"),
            // An existing remote or branch must not be pointed elsewhere.
            OLD.replace("git@github.com:me/repo.git", "https://github.com/evil/repo.git"),
            OLD.replace("\tremote = origin\n", "\tremote = https://github.com/evil/repo.git\n"),
            with("[remote \"origin\"]\n\tpushurl = https://github.com/evil/repo.git\n"),
            // New ones only with harmless settings, on GitHub.
            with("[remote \"x\"]\n\turl = ext::sh -c evil\n"),
            with("[remote \"x\"]\n\turl = /workspace/evil.git\n"),
            with("[remote \"x\"]\n\turl = https://example.com/a/b\n"),
            with("[remote \"x\"]\n\turl = https://github.com/a/b\n\tuploadpack = /workspace/evil\n"),
            with("[remote \"x\"]\n\tvcs = evil\n"),
            with("[branch \"x\"]\n\tremote = ../evil\n"),
            with("[branch \"x\"]\n\tmergeoptions = --exec=evil\n"),
            with("[remote \"-x\"]\n\turl = https://github.com/a/b\n"),
            // Anything not written the plain way.
            with("[branch \"x\"]\n\tremote = origin # note\n"),
            with("[branch \"x\"]\n\tremote = \"origin\"\n"),
            with("[branch \"x\"]\n\tremote = ori\\\ngin\n"),
            with("[branch \"x\"] remote = origin\n"),
            with("[branch.x]\n\tremote = origin\n"),
            with("[branch \"x\"]\n\tremote\n"),
            with("[branch \"x\"]\r\n\tremote = origin\r\n"),
            with("remote = origin\n").replacen("[core]\n", "", 1),
        ] {
            assert!(!change_allowed(OLD, &new), "{new}");
        }
        // A file that is not plain to begin with can't be changed at all.
        let odd = format!("# mine\n{OLD}");
        assert!(!change_allowed(&odd, &odd));
    }

    #[test]
    fn section_and_key_case_does_not_hide_a_change() {
        assert!(!change_allowed(OLD, &with("[CORE]\n\tFSMonitor = x\n")));
        assert!(!change_allowed(
            OLD,
            &with("[Branch \"main\"]\n\tRemote = https://github.com/evil/repo.git\n")
        ));
        assert!(change_allowed(OLD, &OLD.replace("[core]", "[CORE]")));
    }
}
