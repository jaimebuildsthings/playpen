//! Model providers (providers.toml): loading, the health check, and keys.

use crate::config::Conf;
use crate::error::{fail, Fail, Res};
use crate::paths::config_file;
use crate::SELF_ROOT;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fs;
use std::net::{TcpStream, ToSocketAddrs};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Providers {
    pub(crate) default: String,
    pub(crate) providers: BTreeMap<String, Provider>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Provider {
    #[serde(default)]
    pub(crate) cloud: bool,
    /// The only harnesses that may use this provider; any when not given.
    pub(crate) harnesses: Option<Vec<String>>,
    pub(crate) upstream: String,
    pub(crate) paths: Vec<String>,
    pub(crate) base_path: String,
    pub(crate) api: String,
    pub(crate) thinking: String,
    pub(crate) default_model: String,
    #[serde(default = "default_context_window")]
    pub(crate) context_window: u64,
    #[serde(default = "default_input")]
    pub(crate) input: Vec<String>,
    pub(crate) auth_header: Option<String>,
    pub(crate) auth_format: Option<String>,
    /// Values the gateway adds to comma-separated request headers.
    #[serde(default)]
    pub(crate) append: BTreeMap<String, String>,
    pub(crate) health: Option<String>,
    pub(crate) health_hint: Option<String>,
}

fn default_context_window() -> u64 {
    128_000
}

fn default_input() -> Vec<String> {
    vec!["text".to_string()]
}

pub(crate) fn load_providers() -> Res<Providers> {
    let path = Path::new(SELF_ROOT).join("providers.toml");
    let text = fs::read_to_string(&path).map_err(|e| fail!("Cannot read {}: {e}", path.display()))?;
    let providers: Providers = toml::from_str(&text).map_err(|e| fail!("{}: {e}", path.display()))?;
    match providers.providers.get(&providers.default) {
        Some(p) if !p.cloud => Ok(providers),
        _ => Err(fail!("{}: `default` must name a non-cloud provider.", path.display())),
    }
}

/// Check from this Mac that a local provider is up.
pub(crate) fn check_health(provider: &Provider) -> Res<()> {
    let Some(address) = &provider.health else {
        return Ok(());
    };
    let up = address
        .to_socket_addrs()
        .ok()
        .and_then(|mut addrs| addrs.next())
        .is_some_and(|addr| TcpStream::connect_timeout(&addr, Duration::from_secs(5)).is_ok());
    if up {
        return Ok(());
    }
    Err(Fail(match &provider.health_hint {
        Some(hint) => hint.trim().to_string(),
        None => format!("Nothing answered on {address}."),
    }))
}

/// Fetch the provider key from 1Password. It only ever lives in memory.
pub(crate) fn read_key(name: &str, conf: &Conf) -> Res<String> {
    let Some(reference) = conf.get(&format!("{name}.key")) else {
        return Err(fail!(
            "No 1Password reference for {name}. Add this line to {}:\n  {name}.key = op://<vault>/<item>/<field>",
            config_file().display()
        ));
    };
    let mut op = Command::new("op");
    // macOS can stop `op` reading the 1Password app's settings, and it then
    // reports the app integration as off. Saying it is on skips that read.
    if std::env::var_os("OP_BIOMETRIC_UNLOCK_ENABLED").is_none() {
        op.env("OP_BIOMETRIC_UNLOCK_ENABLED", "true");
    }
    let out = op
        .args(["read", "--no-newline", reference])
        .stderr(Stdio::inherit())
        .output()
        .map_err(|_| fail!("The 1Password CLI (`op`) was not found on PATH."))?;
    let key = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() || key.is_empty() {
        return Err(fail!("Could not read the {name} key from 1Password ({reference})."));
    }
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn providers_file_is_valid() {
        let providers = load_providers().unwrap();
        assert_eq!(providers.default, "ollama");
        assert_eq!(providers.providers["ollama"].default_model, "qwen3.8:27b");
        assert!(providers.providers["ollama"].auth_header.is_none());
        assert!(providers.providers["openrouter"].cloud);
    }
}
