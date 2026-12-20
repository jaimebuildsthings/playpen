//! Container images: tags that follow their source, and building them.

use crate::error::{fail, Res};
use crate::harness::harness_dir;
use crate::paths::data_dir;
use crate::paths::self_root;
use crate::podman::{podman, quiet};
use crate::{hex, ui};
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

/// An image `pen` builds: its name, source folder and build arguments.
struct Image {
    name: String,
    context: PathBuf,
    args: Vec<(&'static str, String)>,
}

impl Image {
    /// The gateway or the file fence.
    fn own(name: &str) -> Image {
        Image {
            name: name.to_string(),
            context: self_root().join(name),
            args: Vec::new(),
        }
    }

    /// What the harness images share: common tools, and the `tools` setting.
    fn base(tools: &[String]) -> Image {
        let args = tool_args(tools)
            .into_iter()
            .filter(|(_, names)| !names.is_empty())
            .map(|(arg, names)| (arg, names.join(" ")))
            .collect();
        Image {
            args,
            ..Image::own("base")
        }
    }

    /// A harness, on top of `base`.
    fn agent(harness: &str, base: &Image, packages: &[String]) -> Image {
        let mut args = vec![("BASE", base.tag())];
        if !packages.is_empty() {
            args.push(("PACKAGES", packages.join(" ")));
        }
        Image {
            name: harness.to_string(),
            context: harness_dir(harness),
            args,
        }
    }

    /// A tag that changes whenever the source files or arguments change. A
    /// harness has the tag of its base as an argument, so it follows that too.
    fn tag(&self) -> String {
        let mut files = Vec::new();
        files_under(&self.context, &mut files);
        let mut digest = Sha256::new();
        for (arg, value) in &self.args {
            digest.update(format!("{arg}={value}"));
            digest.update([0]);
        }
        for file in files {
            let rel = file
                .strip_prefix(&self.context)
                .expect("files_under only lists files below context");
            digest.update(rel.as_os_str().as_encoded_bytes());
            digest.update([0]);
            digest.update(fs::read(&file).unwrap_or_default());
            digest.update([0]);
        }
        format!("localhost/playpen-{}:{}", self.name, &hex(&digest.finalize())[..12])
    }

    fn exists(&self, conn: &str) -> bool {
        quiet(podman(conn).args(["image", "exists", &self.tag()]))
    }

    /// Build the image, from scratch if `fresh`. Podman's output is kept in
    /// a log and shown only if the build fails, or as it comes with `-v`.
    fn build(&self, conn: &str, fresh: bool) -> Res<()> {
        let name = &self.name;
        let step = ui::Step::start(format!("building the {name} image"));
        let mut cmd = podman(conn);
        cmd.arg("build");
        if fresh {
            cmd.arg("--no-cache");
            // The base of a harness is only on this machine: nothing to pull.
            if !self.args.iter().any(|(arg, _)| *arg == "BASE") {
                cmd.arg("--pull=always");
            }
        }
        for (arg, value) in &self.args {
            cmd.args(["--build-arg", &format!("{arg}={value}")]);
        }
        cmd.args([
            "-t",
            &self.tag(),
            "-t",
            &format!("localhost/playpen-{name}:latest"),
            "-f",
        ])
        .arg(self.context.join("Containerfile"))
        .arg(&self.context)
        .stdin(Stdio::null());
        let log = data_dir().join("logs").join(format!("build-{name}.log"));
        if ui::verbose() {
            cmd.stdout(std::io::stderr());
        } else {
            // One file for both, so the output keeps its order.
            let file = fs::create_dir_all(log.parent().expect("a log is always inside a folder"))
                .and_then(|_| fs::File::create(&log))
                .and_then(|file| Ok((file.try_clone()?, file)))
                .map_err(|e| fail!("Cannot write {}: {e}", log.display()))?;
            cmd.stdout(file.0).stderr(file.1);
        }
        let built = cmd.status().map(|s| s.success()).unwrap_or(false);
        if built {
            step.done();
            return Ok(());
        }
        drop(step);
        if !ui::verbose() {
            eprint!("{}", fs::read_to_string(&log).unwrap_or_default());
        }
        Err(fail!("Building the {name} image failed."))
    }

    fn ensure(&self, conn: &str) -> Res<()> {
        if self.exists(conn) {
            return Ok(());
        }
        self.build(conn, false)
    }
}

/// Rebuild the images of these harnesses, each given with its packages, and
/// once what they share.
pub(crate) fn rebuild_images(conn: &str, harnesses: &[(String, Vec<String>)], tools: &[String]) -> Res<()> {
    let base = Image::base(tools);
    for image in [&Image::own("gateway"), &Image::own("file-fence"), &base] {
        image.build(conn, true)?;
    }
    for (harness, packages) in harnesses {
        Image::agent(harness, &base, packages).build(conn, true)?;
    }
    Ok(())
}

/// The gateway, file-fence and harness images, built if missing.
pub(crate) fn ensure_images(conn: &str, harness: &str, packages: &[String], tools: &[String]) -> Res<Images> {
    let (gateway, fence) = (Image::own("gateway"), Image::own("file-fence"));
    gateway.ensure(conn)?;
    fence.ensure(conn)?;
    let base = Image::base(tools);
    let agent = Image::agent(harness, &base, packages);
    // The base is only needed to build the harness image.
    if !agent.exists(conn) {
        base.ensure(conn)?;
        agent.build(conn, false)?;
    }
    Ok(Images {
        gateway: gateway.tag(),
        fence: fence.tag(),
        agent: agent.tag(),
    })
}

#[cfg(test)]
mod tests {
    use super::{tool_args, Image};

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

    #[test]
    fn a_harness_image_follows_its_base_and_packages() {
        let (none, jq) = (Image::base(&[]), Image::base(&["jq".to_string()]));
        assert_ne!(none.tag(), jq.tag());
        let pi = |base: &Image, packages: &[String]| Image::agent("pi", base, packages).tag();
        assert_eq!(pi(&none, &[]), pi(&none, &[]));
        assert_ne!(pi(&none, &[]), pi(&jq, &[]));
        assert_ne!(pi(&none, &[]), pi(&none, &["npm:pi-example".to_string()]));
    }
}
