//! Harnesses (harnesses/<name>/harness.toml): how to start an agent.

use crate::error::{fail, Res};
use crate::SELF_ROOT;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// What a harness may declare. Nothing here can touch mounts or the network.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Harness {
    pub(crate) command: Vec<String>,
    pub(crate) history: String,
    /// Where the agent reads standing instructions; playpen puts its
    /// description of the sandbox there.
    pub(crate) instructions: Option<String>,
    #[serde(default)]
    pub(crate) env: BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) config: Vec<ConfigFile>,
}

/// A config file the harness wants in the container, filled in from a template.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ConfigFile {
    pub(crate) path: String,
    pub(crate) template: String,
}

pub(crate) fn harness_dir(name: &str) -> PathBuf {
    Path::new(SELF_ROOT).join("harnesses").join(name)
}

pub(crate) fn harness_names() -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(Path::new(SELF_ROOT).join("harnesses"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().join("harness.toml").is_file())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    names.sort();
    names
}

pub(crate) fn load_harness(name: &str) -> Res<Harness> {
    let path = harness_dir(name).join("harness.toml");
    let text = fs::read_to_string(&path).map_err(|e| fail!("Cannot read {}: {e}", path.display()))?;
    let harness: Harness = toml::from_str(&text).map_err(|e| fail!("{}: {e}", path.display()))?;
    if harness.command.is_empty() {
        return Err(fail!("{}: `command` is empty.", path.display()));
    }
    for target in harness
        .config
        .iter()
        .map(|c| &c.path)
        .chain([&harness.history])
        .chain(&harness.instructions)
    {
        if !target.starts_with('/') || target.contains("..") || format!("{target}/").starts_with("/workspace/") {
            return Err(fail!("Harness {name} asked for a bad container path: {target}"));
        }
    }
    Ok(harness)
}
