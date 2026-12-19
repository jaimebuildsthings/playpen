//! Where playpen keeps its own files, and small path helpers.

use std::fs;
use std::path::{Path, PathBuf};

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
