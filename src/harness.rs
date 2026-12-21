//! Harnesses (harnesses/<name>/harness.toml): how to start an agent.

use crate::error::{fail, Res};
use crate::paths::self_root;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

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
    self_root().join("harnesses").join(name)
}

pub(crate) fn harness_names() -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(self_root().join("harnesses"))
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

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = "command = [\"agent\"]\nhistory = \"/root/chats\"\n";

    /// Load a harness with this `harness.toml`, from a folder outside playpen.
    fn load(case: &str, text: &str) -> Res<Harness> {
        let dir = std::env::temp_dir().join(format!("playpen-harness-{}-{case}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("harness.toml"), text).unwrap();
        let loaded = load_harness(dir.to_str().unwrap());
        fs::remove_dir_all(&dir).unwrap();
        loaded
    }

    #[test]
    fn a_harness_cannot_ask_for_anything_beyond_its_own_settings() {
        assert!(load("good", GOOD).is_ok());
        for (case, extra) in [
            ("mounts", "mounts = [\"/:/host\"]\n"),
            ("network", "network = \"host\"\n"),
            ("caps", "cap_add = [\"ALL\"]\n"),
            ("args", "podman_args = [\"--privileged\"]\n"),
            (
                "config",
                "[[config]]\npath = \"/a\"\ntemplate = \"a\"\nwritable = true\n",
            ),
        ] {
            let error = load(case, &format!("{GOOD}{extra}")).err().expect(case);
            assert!(error.0.contains("unknown field"), "{case}: {}", error.0);
        }
        assert!(load("nothing", "command = []\nhistory = \"/root/chats\"\n").is_err());
        assert!(load_harness("no-such-harness").is_err());
    }

    #[test]
    fn hermes_keeps_its_state_in_the_history_volume_and_its_install_out_of_it() {
        let hermes = load_harness("hermes").unwrap();
        let home = &hermes.env["HERMES_HOME"];
        assert_eq!(home, &hermes.history, "chats would not be kept");
        assert_eq!(hermes.instructions.as_deref(), Some(format!("{home}/SOUL.md").as_str()));
        // A profile: its install stays in the image's /root/.hermes, outside the volume.
        assert!(home.starts_with("/root/.hermes/profiles/"), "{home}");
    }

    #[test]
    fn opencode_keeps_its_state_in_the_history_volume_and_its_install_out_of_it() {
        let opencode = load_harness("opencode").unwrap();
        // opencode's data directory (XDG_DATA_HOME/opencode) holds its sessions.
        assert_eq!(opencode.history, "/root/.local/share/opencode");
        assert_eq!(
            opencode.instructions.as_deref(),
            Some("/root/.config/opencode/AGENTS.md")
        );
        // The managed system config is separate from the writable data dir, so
        // the install and the chats never share a path.
        assert_eq!(opencode.config[0].path, "/etc/opencode/opencode.json");
        assert!(
            !opencode.config[0].path.starts_with(&opencode.history),
            "{}",
            opencode.config[0].path
        );
    }

    #[test]
    fn a_harness_cannot_mount_over_the_workspace() {
        for (index, bad) in [
            "/workspace",
            "/workspace/",
            "/workspace/site/.git",
            "/root/../workspace",
            "root/chats",
            "",
        ]
        .iter()
        .enumerate()
        {
            for (kind, text) in [
                ("history", GOOD.replace("/root/chats", bad)),
                ("instructions", format!("{GOOD}instructions = \"{bad}\"\n")),
                (
                    "config",
                    format!("{GOOD}[[config]]\npath = \"{bad}\"\ntemplate = \"a\"\n"),
                ),
            ] {
                let error = load(&format!("{kind}-{index}"), &text).err().expect(bad);
                assert!(error.0.contains("bad container path"), "{kind} {bad}: {}", error.0);
            }
        }
    }
}
