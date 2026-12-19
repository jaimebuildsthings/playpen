//! The `build`, `hide` and `hidden` subcommands.

use crate::config::{self, Conf};
use crate::error::{fail, Fail, Res};
use crate::images::ensure_images;
use crate::paths::config_dir;
use crate::podman::check_machine;
use crate::repo::{find_hidden, find_repo, ignored_but_visible, pattern_files, print_hidden, print_ignored};
use crate::secrets;
use std::fs;
use std::io::Write;

/// `pen build [HARNESS]...`: rebuild the images.
pub(crate) fn cmd_build(args: &[String], conf: &Conf) -> Res<i32> {
    let conn = config::connection(conf);
    check_machine(&conn)?;
    let default = [config::default_harness(conf)];
    for name in if args.is_empty() { &default[..] } else { args } {
        ensure_images(&conn, name, true, &config::packages(conf, name)?)?;
    }
    eprintln!("playpen: images rebuilt");
    Ok(0)
}

/// `pen hide [--global] PATTERN...`: add patterns to a hide file.
pub(crate) fn cmd_hide(global: bool, patterns: &[String], conf: &Conf) -> Res<i32> {
    for pattern in patterns {
        secrets::parse_patterns(pattern).map_err(Fail)?;
    }
    let path = if global {
        config_dir().join("hide")
    } else {
        pattern_files(&find_repo(conf)?)[1].clone()
    };
    let added = fs::create_dir_all(path.parent().expect("a hide file is always inside a folder"))
        .and_then(|_| fs::OpenOptions::new().create(true).append(true).open(&path))
        .and_then(|mut file| patterns.iter().try_for_each(|p| writeln!(file, "{p}")));
    added.map_err(|e| fail!("Cannot write {}: {e}", path.display()))?;
    eprintln!("playpen: added to {}", path.display());
    Ok(0)
}

/// `pen hidden`: show the patterns in use and what they hide in this repo.
pub(crate) fn cmd_hidden(conf: &Conf) -> Res<i32> {
    let root = find_repo(conf)?;
    eprintln!("built-in patterns:");
    for line in secrets::DEFAULT_PATTERNS.lines() {
        eprintln!("  {line}");
    }
    for (label, path) in ["global", "this repo"].iter().zip(pattern_files(&root)) {
        eprintln!("{label} patterns ({}):", path.display());
        let text = fs::read_to_string(&path).unwrap_or_default();
        if text.trim().is_empty() {
            eprintln!("  (none)");
        }
        for line in text.lines() {
            eprintln!("  {line}");
        }
    }
    let (hidden, notes, _) = find_hidden(&root)?;
    print_hidden(&hidden, &notes);
    print_ignored(&ignored_but_visible(&root, &hidden), usize::MAX);
    Ok(0)
}
