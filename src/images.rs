//! Container images: tags that follow their source, and building them.

use crate::error::{fail, Res};
use crate::harness::harness_dir;
use crate::podman::{podman, quiet};
use crate::{hex, SELF_ROOT};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;

/// The tags of the three images a run uses.
pub(crate) struct Images {
    pub(crate) gateway: String,
    pub(crate) fence: String,
    pub(crate) agent: String,
}

/// The files of an image's source, in a fixed order.
fn files_under(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = fs::read_dir(dir).into_iter().flatten().flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name();
        if name == "target" || name == ".git" || name == "README.md" {
            continue;
        }
        let path = entry.path();
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            files_under(&path, out);
        } else {
            out.push(path);
        }
    }
}

/// A tag that changes whenever the image's source files change.
fn image_tag(name: &str, context: &Path, packages: &[String], tools: &[String]) -> String {
    let mut files = Vec::new();
    files_under(context, &mut files);
    let mut digest = Sha256::new();
    if !packages.is_empty() {
        digest.update(packages.join(" "));
        digest.update([0]);
    }
    if !tools.is_empty() {
        digest.update(format!("TOOLS={}", tools.join(" ")));
        digest.update([0]);
    }
    for file in files {
        let rel = file
            .strip_prefix(context)
            .expect("files_under only lists files below context");
        digest.update(rel.as_os_str().as_encoded_bytes());
        digest.update([0]);
        digest.update(fs::read(&file).unwrap_or_default());
        digest.update([0]);
    }
    format!("localhost/playpen-{name}:{}", &hex(&digest.finalize())[..12])
}

/// The build arguments for `tools`: the system packages, and the `npm:` and
/// `pip:` ones without that mark.
fn tool_args(tools: &[String]) -> [(&'static str, Vec<&str>); 3] {
    let marked = |mark: &str| tools.iter().filter_map(|tool| tool.strip_prefix(mark)).collect();
    let system = tools.iter().map(String::as_str).filter(|tool| !tool.contains(':'));
    [
        ("TOOLS", system.collect()),
        ("NPM_TOOLS", marked("npm:")),
        ("PIP_TOOLS", marked("pip:")),
    ]
}

/// Build the image if it is missing (or if forced). Return its tag.
/// `packages` and `tools` are handed to the build as the `PACKAGES` and
/// `TOOLS` arguments, with the `npm:` and `pip:` tools apart as
/// `NPM_TOOLS` and `PIP_TOOLS`.
fn ensure_image(
    conn: &str,
    name: &str,
    context: &Path,
    force: bool,
    packages: &[String],
    tools: &[String],
) -> Res<String> {
    let tag = image_tag(name, context, packages, tools);
    if !force && quiet(podman(conn).args(["image", "exists", &tag])) {
        return Ok(tag);
    }
    eprintln!("playpen: building the {name} image...");
    let mut cmd = podman(conn);
    cmd.arg("build");
    if force {
        cmd.args(["--no-cache", "--pull=always"]);
    }
    if !packages.is_empty() {
        cmd.args(["--build-arg", &format!("PACKAGES={}", packages.join(" "))]);
    }
    for (arg, names) in tool_args(tools) {
        if !names.is_empty() {
            cmd.args(["--build-arg", &format!("{arg}={}", names.join(" "))]);
        }
    }
    let built = cmd
        .args(["-t", &tag, "-t", &format!("localhost/playpen-{name}:latest"), "-f"])
        .arg(context.join("Containerfile"))
        .arg(context)
        .stdin(Stdio::null())
        .stdout(std::io::stderr())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if built {
        Ok(tag)
    } else {
        Err(fail!("Building the {name} image failed."))
    }
}

/// The gateway, file-fence and harness images.
pub(crate) fn ensure_images(
    conn: &str,
    harness: &str,
    force: bool,
    packages: &[String],
    tools: &[String],
) -> Res<Images> {
    let gateway = ensure_image(conn, "gateway", &Path::new(SELF_ROOT).join("gateway"), force, &[], &[])?;
    let fence = ensure_image(
        conn,
        "file-fence",
        &Path::new(SELF_ROOT).join("file-fence"),
        force,
        &[],
        &[],
    )?;
    let agent = ensure_image(conn, harness, &harness_dir(harness), force, packages, tools)?;
    Ok(Images { gateway, fence, agent })
}

#[cfg(test)]
mod tests {
    use super::tool_args;

    #[test]
    fn npm_and_pip_tools_are_kept_apart_from_system_ones() {
        let tools = ["jq", "npm:prettier@3.6.2", "pip:black==25.1.0", "imagemagick"].map(str::to_string);
        assert_eq!(
            tool_args(&tools),
            [
                ("TOOLS", vec!["jq", "imagemagick"]),
                ("NPM_TOOLS", vec!["prettier@3.6.2"]),
                ("PIP_TOOLS", vec!["black==25.1.0"]),
            ]
        );
    }
}
