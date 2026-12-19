//! The user's config file: loading, checking, and the settings read from it.

use crate::error::{fail, Res};
use crate::harness::harness_names;
use crate::paths::{config_file, expand, real};
use crate::providers::Providers;
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

/// The settings in the config file, by name.
pub(crate) type Conf = BTreeMap<String, String>;

/// `    let single = conf.get("root").map(String::as_str); = value` lines from the config file. `#` starts a comment, on its
/// own line or after a value. Anything unclear is an error, because a
/// setting that is silently ignored could leave a repo unprotected.
pub(crate) fn load_config() -> Res<Conf> {
    let path = config_file();
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(fail!("Cannot read {}: {e}", path.display())),
    };
    let mut values = BTreeMap::new();
    for (number, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
        let line = match line.find(" #").or_else(|| line.find("\t#")) {
            Some(comment) => &line[..comment],
            None => line,
        }
        .trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let bad = |why: &str| fail!("{}, line {}: {why}", path.display(), number + 1);
        let (key, value) = line.split_once('=').ok_or_else(|| bad("expected `name = value`"))?;
        if values
            .insert(key.trim().to_string(), value.trim().to_string())
            .is_some()
        {
            return Err(bad("this setting is given twice"));
        }
    }
    Ok(values)
}

/// Refuse settings that would not do what they appear to.
pub(crate) fn check_config(conf: &Conf, providers: &Providers) -> Res<()> {
    let file = config_file();
    for key in conf.keys() {
        let known = ["root", "protect", "harness", "connection"].contains(&key.as_str())
            || key.split_once('.').is_some_and(|(owner, setting)| {
                providers
                    .providers
                    .get(owner)
                    .is_some_and(|p| setting == "model" || (setting == "key" && p.cloud))
                    || (setting == "packages" && harness_names().iter().any(|h| h == owner))
            });
        if !known {
            return Err(fail!("{}: unknown setting `{key}`.", file.display()));
        }
    }
    for harness in harness_names() {
        packages(conf, &harness)?;
    }
    let single = ["root", "scratch"]
        .into_iter()
        .filter_map(|key| conf.get(key).map(String::as_str));
    let protect = conf.get("protect").map(String::as_str).unwrap_or("");
    for folder in single
        .into_iter()
        .chain(protect.split(','))
        .map(str::trim)
        .filter(|f| !f.is_empty())
    {
        let path = expand(folder);
        if !path.is_absolute() || !path.is_dir() {
            return Err(fail!(
                "{}: `{folder}` is not an existing folder. Use a full path or one starting with ~/.",
                file.display()
            ));
        }
    }
    Ok(())
}

/// The folder whose git repos can be opened (`root` in the config file).
/// When it is not set, any git repo can be.
pub(crate) fn code_root(conf: &Conf) -> Option<PathBuf> {
    conf.get("root")
        .filter(|root| !root.is_empty())
        .map(|root| real(&expand(root)))
}

/// The Podman connection to use (`connection`), or `playpen`.
pub(crate) fn connection(conf: &Conf) -> String {
    conf.get("connection").cloned().unwrap_or_else(|| "playpen".to_string())
}

/// The harness to use when none is named (`harness`), or `pi`.
pub(crate) fn default_harness(conf: &Conf) -> String {
    conf.get("harness").cloned().unwrap_or_else(|| "pi".to_string())
}

/// The add-on packages (plugins) the user wants in a harness's image, from
/// the `<harness>.packages` setting: a comma-separated list.
pub(crate) fn packages(conf: &Conf, harness: &str) -> Res<Vec<String>> {
    let Some(list) = conf.get(&format!("{harness}.packages")) else {
        return Ok(Vec::new());
    };
    let names: Vec<String> = list
        .split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect();
    for name in &names {
        // They are passed to the image build as one space-separated value.
        let plain = name.chars().all(|c| c.is_ascii_alphanumeric() || "@:/._-".contains(c));
        if !plain || name.starts_with('-') {
            return Err(fail!("{harness}.packages: `{name}` is not a package name."));
        }
    }
    Ok(names)
}
