//! The user's config file: loading, checking, and the settings read from it.

use crate::args::builtin_names;
use crate::error::{fail, Res};
use crate::harness::harness_names;
use crate::paths::{config_file, expand, real};
use crate::providers::Providers;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// The settings in the config file, by name.
pub(crate) type Conf = BTreeMap<String, String>;

/// A line's content and its trailing ` # comment`, if it has one.
fn split_comment(line: &str) -> (&str, &str) {
    match line.find(" #").or_else(|| line.find("\t#")) {
        Some(at) => line.split_at(at),
        None => (line, ""),
    }
}

/// A value without the quotes around it, if it has them: 1Password copies
/// secret references as `"op://..."`.
fn unquote(value: &str) -> &str {
    let value = value.trim();
    let inner = value.strip_prefix('"').and_then(|rest| rest.strip_suffix('"'));
    inner.map_or(value, str::trim)
}

/// `name = value` lines. `#` starts a comment, on its own line or after a
/// value. Anything unclear is an error, because a setting that is silently
/// ignored could leave a repo unprotected.
fn parse_config(text: &str, path: &Path) -> Res<Conf> {
    let mut values = BTreeMap::new();
    for (number, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
        let line = split_comment(line).0.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let bad = |why: &str| fail!("{}, line {}: {why}", path.display(), number + 1);
        let (key, value) = line.split_once('=').ok_or_else(|| bad("expected `name = value`"))?;
        if values
            .insert(key.trim().to_string(), unquote(value).to_string())
            .is_some()
        {
            return Err(bad("this setting is given twice"));
        }
    }
    Ok(values)
}

/// The config file's text; empty when there is no file.
fn read_config(path: &Path) -> Res<String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(fail!("Cannot read {}: {e}", path.display())),
    }
}

pub(crate) fn load_config() -> Res<Conf> {
    let path = config_file();
    parse_config(&read_config(&path)?, &path)
}

/// The config text with `key` set to `value`, or removed when there is no
/// value. Other lines and comments are kept.
fn edited(text: &str, key: &str, value: Option<&str>) -> String {
    let mut found = false;
    let mut lines: Vec<String> = Vec::new();
    for line in text.trim_start_matches('\u{feff}').lines() {
        let (content, comment) = split_comment(line);
        let content = content.trim();
        let is_key = !content.starts_with('#') && content.split_once('=').is_some_and(|(name, _)| name.trim() == key);
        match (is_key, value) {
            (false, _) => lines.push(line.to_string()),
            (true, Some(value)) if !found => lines.push(format!("{key} = {value}{comment}")),
            (true, _) => {} // removed, or a second line for the same setting
        }
        found |= is_key;
    }
    if let (false, Some(value)) = (found, value) {
        lines.push(format!("{key} = {value}"));
    }
    lines.iter().map(|line| format!("{line}\n")).collect()
}

/// Set or remove one setting in the config file. Nothing is written unless
/// the whole file is still valid afterwards.
pub(crate) fn change_config(key: &str, value: Option<&str>, providers: &Providers) -> Res<()> {
    let value = value.map(unquote);
    let path = config_file();
    let text = read_config(&path)?;
    let new = edited(&text, key, value);
    let conf = parse_config(&new, &path)?;
    if conf.get(key).map(String::as_str) != value {
        return Err(match value {
            Some(value) => fail!("`{value}` can't be stored as a config value."),
            None => fail!("`{key}` could not be removed from {}.", path.display()),
        });
    }
    check_config(&conf, providers)?;
    fs::create_dir_all(path.parent().expect("the config file is always inside a folder"))
        .and_then(|_| fs::write(&path, new))
        .map_err(|e| fail!("Cannot write {}: {e}", path.display()))
}

/// Refuse settings that would not do what they appear to.
pub(crate) fn check_config(conf: &Conf, providers: &Providers) -> Res<()> {
    let file = config_file();
    for key in conf.keys() {
        let known =
            [
                "root",
                "protect",
                "harness",
                "provider",
                "connection",
                "tools",
                "github.app",
                "github.key",
            ]
            .contains(&key.as_str())
                || key.starts_with("tools.")
                || key.split_once('.').is_some_and(|(owner, setting)| {
                    providers.providers.get(owner).is_some_and(|p| {
                        setting == "model" || setting == "context_window" || (setting == "key" && p.cloud)
                    }) || (setting == "packages" && harness_names().iter().any(|h| h == owner))
                });
        if !known {
            return Err(fail!("{}: unknown setting `{key}`.", file.display()));
        }
    }
    for harness in harness_names() {
        packages(conf, &harness)?;
    }
    for provider in providers.providers.keys() {
        context_window(conf, provider)?;
    }
    tools(conf)?;
    for group in tool_groups(conf) {
        check_group(&group, providers)?;
        tool_list(conf, &format!("tools.{group}"))?;
    }
    if let Some(name) = conf.get("provider") {
        let Some(provider) = providers.providers.get(name) else {
            return Err(fail!("{}: `provider`: there is no provider `{name}`.", file.display()));
        };
        let harness = default_harness(conf);
        if let Some(allowed) = provider
            .harnesses
            .as_ref()
            .filter(|allowed| !allowed.contains(&harness))
        {
            return Err(fail!(
                "{}: `provider = {name}` only works with: {}. Set `harness` to match first.",
                file.display(),
                allowed.join(", ")
            ));
        }
    }
    let root = conf.get("root").map(String::as_str);
    let protect = conf.get("protect").map(String::as_str).unwrap_or("");
    for folder in root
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

/// The provider to use when no provider flag is given. The `provider`
/// setting goes with the default harness, as a pair; any other harness gets
/// the built-in default, a local provider.
pub(crate) fn default_provider(conf: &Conf, providers: &Providers, harness: &str) -> String {
    conf.get("provider")
        .filter(|_| harness == default_harness(conf))
        .unwrap_or(&providers.default)
        .clone()
}

/// The context window the user says `provider` has
/// (`<provider>.context_window`), in tokens.
pub(crate) fn context_window(conf: &Conf, provider: &str) -> Res<Option<u64>> {
    let key = format!("{provider}.context_window");
    let Some(value) = conf.get(&key) else {
        return Ok(None);
    };
    match value.parse::<u64>() {
        Ok(tokens) if tokens > 0 => Ok(Some(tokens)),
        _ => Err(fail!(
            "{}: `{key}`: `{value}` is not a number of tokens, such as 65536.",
            config_file().display()
        )),
    }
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

/// Whether `name` is a package on the npm registry, `[@scope/]name[@version]`.
/// npm would also take folders, URLs and GitHub repos; those are refused.
fn npm_package(name: &str) -> bool {
    let word = |text: &str| {
        text.starts_with(|c: char| c.is_ascii_alphanumeric())
            && text.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
    };
    let (scope, rest) = match name.strip_prefix('@').map(|scoped| scoped.split_once('/')) {
        Some(Some((scope, rest))) => (Some(scope), rest),
        Some(None) => return false,
        None => (None, name),
    };
    let (package, version) = match rest.split_once('@') {
        Some((package, version)) => (package, Some(version)),
        None => (rest, None),
    };
    scope.is_none_or(word) && word(package) && version.is_none_or(word)
}

/// Whether `name` is a package on PyPI, `name[extra]==version`, where the
/// extra and the version can be left out. pip would also take folders, URLs
/// and options; those are refused.
fn pip_package(name: &str) -> bool {
    let word = |text: &str, more: &str| {
        text.starts_with(|c: char| c.is_ascii_alphanumeric())
            && text
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c) || more.contains(c))
    };
    let (package, version) = match name.split_once("==") {
        Some((package, version)) => (package, Some(version)),
        None => (name, None),
    };
    let (package, extra) = match package.strip_suffix(']').map(|open| open.split_once('[')) {
        Some(Some((package, extra))) => (package, Some(extra)),
        Some(None) => return false,
        None => (package, None),
    };
    word(package, "") && extra.is_none_or(|e| word(e, "")) && version.is_none_or(|v| word(v, "+!"))
}

/// The extra packages the user wants in every harness image, from the
/// `tools` setting: a comma-separated list of Debian packages and, marked
/// with `npm:` or `pip:`, npm and PyPI ones.
pub(crate) fn tools(conf: &Conf) -> Res<Vec<String>> {
    tool_list(conf, "tools")
}

/// The names of the tool groups: `tools.<group>` settings, each a list
/// like `tools` that is added to it when the run is given `--<group>`.
pub(crate) fn tool_groups(conf: &Conf) -> Vec<String> {
    conf.keys()
        .filter_map(|key| key.strip_prefix("tools."))
        .map(str::to_string)
        .collect()
}

/// A group name becomes a flag, so it must look like one and not be taken.
fn check_group(name: &str, providers: &Providers) -> Res<()> {
    let file = config_file();
    let plain = name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if !plain {
        return Err(fail!(
            "{}: `{name}` is not a tool group name: use lowercase letters, digits and hyphens.",
            file.display()
        ));
    }
    let taken = builtin_names()
        .into_iter()
        .chain(harness_names())
        .chain(providers.providers.keys().cloned())
        .chain(providers.image_providers.keys().cloned());
    if taken.into_iter().any(|taken| taken == name) {
        return Err(fail!(
            "{}: tools.{name}: `--{name}` is already one of pen's flags, commands, harnesses or providers; give the group another name.",
            file.display()
        ));
    }
    Ok(())
}

/// The tool groups that can be given as flags; the others are refused when
/// the config is checked.
pub(crate) fn usable_groups(conf: &Conf, providers: &Providers) -> Vec<String> {
    tool_groups(conf)
        .into_iter()
        .filter(|group| check_group(group, providers).is_ok())
        .collect()
}

/// The tools for a run: `tools`, then each chosen group's in the config's
/// order, so the image is the same whatever order the flags came in. A tool
/// in more than one list is installed once.
pub(crate) fn run_tools(conf: &Conf, groups: &[String]) -> Res<Vec<String>> {
    let mut all = tools(conf)?;
    for group in tool_groups(conf).iter().filter(|g| groups.contains(g)) {
        for tool in tool_list(conf, &format!("tools.{group}"))? {
            if !all.contains(&tool) {
                all.push(tool);
            }
        }
    }
    Ok(all)
}

/// The packages in the `setting` list (`tools` or a tool group).
fn tool_list(conf: &Conf, setting: &str) -> Res<Vec<String>> {
    let Some(list) = conf.get(setting) else {
        return Ok(Vec::new());
    };
    let names: Vec<String> = list
        .split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect();
    for name in &names {
        // They are passed to the image build as one space-separated value,
        // and from there to the package installer's command line.
        let good = match name.split_once(':') {
            Some(("npm", package)) => npm_package(package),
            Some(("pip", package)) => pip_package(package),
            _ => {
                name.starts_with(|c: char| c.is_ascii_alphanumeric())
                    && name
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "+.-".contains(c))
            }
        };
        if !good {
            return Err(fail!("{setting}: `{name}` is not a package name."));
        }
    }
    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_setting_is_changed_in_place_and_the_rest_is_kept() {
        let text = "# mine\nroot = ~/Code   # repos\nharness = pi\n";
        assert_eq!(
            edited(text, "root", Some("/srv")),
            "# mine\nroot = /srv # repos\nharness = pi\n"
        );
        assert_eq!(
            edited(text, "connection", Some("vm")),
            format!("{text}connection = vm\n")
        );
        assert_eq!(edited(text, "root", None), "# mine\nharness = pi\n");
        assert_eq!(edited("a = 1\na = 2\n", "a", Some("3")), "a = 3\n");
        assert_eq!(edited("", "a", Some("1")), "a = 1\n");
    }

    #[test]
    fn npm_tools_come_from_the_registry_only() {
        for good in ["prettier", "prettier@3.6.2", "@scope/name", "@scope/name@latest"] {
            assert!(npm_package(good), "{good}");
        }
        for bad in [
            "",
            "-g",
            "a b",
            "a;id",
            "user/repo",
            "../x",
            "/x",
            ".",
            "@scope",
            "@/x",
            "@a/b/c",
            "a@",
            "a@-g",
            "a@npm:b",
            "a@file:x",
            "https://x.example/a.tgz",
            "git+ssh://x/a",
        ] {
            assert!(!npm_package(bad), "{bad}");
        }
    }

    #[test]
    fn pip_tools_come_from_pypi_only() {
        for good in [
            "black",
            "black==25.1.0",
            "black[jupyter]",
            "black[jupyter]==25.1.0",
            "a==1!2.0+x",
        ] {
            assert!(pip_package(good), "{good}");
        }
        for bad in [
            "",
            "-r",
            "a b",
            "a;id",
            "user/repo",
            "./x",
            ".",
            "a==",
            "a==-r",
            "a[",
            "a]",
            "a[]",
            "a[*]",
            "[x]",
            "a[x]y",
            "a@file:x",
            "a>=1",
            "https://x.example/a.whl",
            "git+https://x/a",
        ] {
            assert!(!pip_package(bad), "{bad}");
        }
    }

    #[test]
    fn a_run_gets_tools_and_the_chosen_groups_in_config_order() {
        let conf: Conf = [
            ("tools", "jq, curl"),
            ("tools.video", "ffmpeg, curl"),
            ("tools.web", "curl, pip:httpie"),
            ("tools.zip", "unzip"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .into();
        let run = |groups: &[&str]| {
            let groups: Vec<String> = groups.iter().map(|g| g.to_string()).collect();
            run_tools(&conf, &groups).unwrap()
        };
        assert_eq!(run(&[]), ["jq", "curl"]);
        assert_eq!(run(&["web", "video"]), ["jq", "curl", "ffmpeg", "pip:httpie"]);
        assert_eq!(run(&["video", "web"]), ["jq", "curl", "ffmpeg", "pip:httpie"]);
    }

    #[test]
    fn quotes_around_a_value_are_dropped() {
        let conf = parse_config(
            "a.key = \"op://Personal/Claude Code/credential\"\n",
            Path::new("config"),
        )
        .unwrap();
        assert_eq!(conf["a.key"], "op://Personal/Claude Code/credential");
        assert_eq!(unquote("\"\""), "");
        assert_eq!(unquote("\""), "\"");
    }

    #[test]
    fn a_comment_marker_in_a_value_does_not_survive() {
        let conf = parse_config(&edited("", "root", Some("/a #b")), Path::new("config")).unwrap();
        assert_ne!(conf["root"], "/a #b");
    }

    #[test]
    fn a_context_window_is_set_per_provider_as_a_number_of_tokens() {
        let providers = crate::providers::load_providers().unwrap();
        let conf = |value: &str| -> Conf { [("llamacpp.context_window".to_string(), value.to_string())].into() };
        assert!(check_config(&conf("65536"), &providers).is_ok());
        assert_eq!(context_window(&conf("65536"), "llamacpp").unwrap(), Some(65536));
        assert_eq!(context_window(&Conf::new(), "llamacpp").unwrap(), None);
        for bad in ["", "0", "-1", "64k", "65,536", "1.5"] {
            assert!(check_config(&conf(bad), &providers).is_err(), "{bad:?} was taken");
        }
        let unknown: Conf = [("nope.context_window".to_string(), "1".to_string())].into();
        assert!(check_config(&unknown, &providers).is_err());
    }
}
