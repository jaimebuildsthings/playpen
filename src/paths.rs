//! Where playpen keeps its own files, and small path helpers.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub(crate) fn home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").expect("HOME is not set"))
}

fn env_dir(var: &str, default: &str) -> PathBuf {
    match std::env::var_os(var) {
        Some(value) if !value.is_empty() => PathBuf::from(value),
        _ => home().join(default),
    }
}

pub(crate) fn config_dir() -> PathBuf {
    env_dir("PLAYPEN_CONFIG_DIR", ".config/playpen")
}

/// The user's config file.
pub(crate) fn config_file() -> PathBuf {
    config_dir().join("config")
}

pub(crate) fn data_dir() -> PathBuf {
    env_dir("PLAYPEN_DATA_DIR", ".local/share/playpen")
}

/// A config path, with a leading `~/` meaning the home folder.
pub(crate) fn expand(path: &str) -> PathBuf {
    match path.trim() {
        "~" => home(),
        path => match path.strip_prefix("~/") {
            Some(rest) => home().join(rest),
            None => PathBuf::from(path),
        },
    }
}

/// The real path if it exists, otherwise the path as given.
pub(crate) fn real(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Where playpen's own files are: providers.toml, harnesses/, base/, the
/// gateway and file fence sources. `PLAYPEN_SHARE_DIR` if set; otherwise
/// `<exe>/../share/playpen` when it holds them (an install, such as
/// Homebrew's); otherwise the source folder `pen` was built from.
pub(crate) fn self_root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let exe = std::env::current_exe().ok().map(|exe| real(&exe));
        pick_self_root(
            std::env::var_os("PLAYPEN_SHARE_DIR").map(PathBuf::from),
            exe.as_deref(),
            Path::new(env!("CARGO_MANIFEST_DIR")),
            |dir| dir.join("providers.toml").is_file(),
        )
    })
}

/// The lookup order of [`self_root`]. A set override wins even if it is
/// wrong, so that a mistake in it is reported, not hidden.
fn pick_self_root(
    env: Option<PathBuf>,
    exe: Option<&Path>,
    built: &Path,
    holds_files: impl Fn(&Path) -> bool,
) -> PathBuf {
    if let Some(dir) = env.filter(|dir| !dir.as_os_str().is_empty()) {
        return dir;
    }
    exe.and_then(Path::parent)
        .and_then(Path::parent)
        .map(|prefix| prefix.join("share/playpen"))
        .filter(|dir| holds_files(dir))
        .unwrap_or_else(|| built.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXE: &str = "/opt/homebrew/Cellar/pen/0.1.0/bin/pen";
    const SHARE: &str = "/opt/homebrew/Cellar/pen/0.1.0/share/playpen";
    const BUILT: &str = "/src/playpen";

    fn pick(env: Option<&str>, exe: Option<&str>, present: &[&str]) -> PathBuf {
        pick_self_root(env.map(PathBuf::from), exe.map(Path::new), Path::new(BUILT), |dir| {
            present.iter().any(|p| dir == Path::new(p))
        })
    }

    #[test]
    fn the_override_wins_even_over_an_install() {
        assert_eq!(
            pick(Some("/elsewhere"), Some(EXE), &[SHARE]),
            PathBuf::from("/elsewhere")
        );
    }

    #[test]
    fn an_empty_override_is_ignored() {
        assert_eq!(pick(Some(""), Some(EXE), &[SHARE]), PathBuf::from(SHARE));
    }

    #[test]
    fn an_install_next_to_the_binary_comes_before_the_source_folder() {
        assert_eq!(pick(None, Some(EXE), &[SHARE, BUILT]), PathBuf::from(SHARE));
    }

    #[test]
    fn without_an_install_the_source_folder_is_used() {
        let dev = "/src/playpen/target/release/pen";
        assert_eq!(pick(None, Some(dev), &[BUILT]), PathBuf::from(BUILT));
        assert_eq!(pick(None, None, &[]), PathBuf::from(BUILT));
        assert_eq!(pick(None, Some("/pen"), &[]), PathBuf::from(BUILT));
    }
}
