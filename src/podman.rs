//! Podman helpers: the machine check, mount values, volumes, networks, and
//! removing what dead runs left behind.

use crate::error::{fail, Res};
use crate::repo::repo_id;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// A podman command on the given connection.
pub(crate) fn podman(conn: &str) -> Command {
    let mut cmd = Command::new("podman");
    cmd.args(["--connection", conn]);
    cmd
}

/// Run a command with no input or output. True if it succeeded.
pub(crate) fn quiet(cmd: &mut Command) -> bool {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Check that the Podman machine answers, waiting up to 30 seconds.
pub(crate) fn check_machine(conn: &str) -> Res<()> {
    let mut child = podman(conn)
        .arg("info")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| fail!("podman was not found on PATH."))?;
    let started = Instant::now();
    let detail = loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut text = String::new();
                if let Some(mut err) = child.stderr.take() {
                    // The text is only a detail for the error message.
                    let _ = std::io::Read::read_to_string(&mut err, &mut text);
                }
                if status.success() {
                    return Ok(());
                }
                break text.trim().lines().last().unwrap_or("no details").to_string();
            }
            Ok(None) if started.elapsed() > Duration::from_secs(30) => {
                // Best effort: it is reported as timed out either way.
                let _ = child.kill();
                let _ = child.wait();
                break "timed out".to_string();
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => break e.to_string(),
        }
    };
    Err(fail!(
        "The '{conn}' Podman machine isn't running or can't be reached.\n  Start it with: podman machine start {conn}\n  ({detail})"
    ))
}

fn pid_alive(pid: i32) -> bool {
    // SAFETY: kill with signal 0 sends nothing; it only checks that the
    // process exists.
    let found = unsafe { libc::kill(pid, 0) } == 0;
    found || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// The pid in a name this tool gives a run's container, network or volume:
/// `playpen-<pid>-<6 hex>` plus an optional known suffix. Nothing else is touched.
fn run_pid(name: &str) -> Option<i32> {
    let parts: Vec<&str> = name.split('-').collect();
    let ours = (parts.len() == 3
        || (parts.len() == 4 && ["net", "out", "gw", "files", "scratch", "history"].contains(&parts[3])))
        && parts[0] == "playpen"
        && parts[2].len() == 6
        && parts[2].bytes().all(|b| b.is_ascii_hexdigit());
    if ours {
        parts[1].parse().ok()
    } else {
        None
    }
}

/// Remove containers, networks and volumes left by pen processes that have died.
pub(crate) fn collect_garbage(conn: &str) {
    let stale = |args: &[&str]| -> Vec<String> {
        let out = podman(conn).args(args).stderr(Stdio::null()).output();
        let text = out
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
            .unwrap_or_default();
        text.split_whitespace()
            .filter(|name| run_pid(name).is_some_and(|pid| !pid_alive(pid)))
            .map(str::to_string)
            .collect()
    };
    for name in stale(&["ps", "-a", "--filter", "name=^playpen-", "--format", "{{.Names}}"]) {
        quiet(podman(conn).args(["rm", "-f", &name]));
    }
    for name in stale(&["network", "ls", "--filter", "name=^playpen-", "--format", "{{.Name}}"]) {
        quiet(podman(conn).args(["network", "rm", "-f", &name]));
    }
    for name in stale(&["volume", "ls", "--filter", "name=^playpen-", "--format", "{{.Name}}"]) {
        quiet(podman(conn).args(["volume", "rm", "-f", &name]));
    }
}

/// One field of a --mount value, quoted so any characters are safe.
fn mount_field(text: String) -> String {
    if text.contains([',', '"']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text
    }
}

/// A --mount value for a folder or file on the Mac.
pub(crate) fn mount(source: &Path, target: &str, read_only: bool) -> String {
    let mut fields = vec![
        "type=bind".to_string(),
        mount_field(format!("src={}", source.display())),
        mount_field(format!("dst={target}")),
    ];
    if read_only {
        fields.push("ro".to_string());
    }
    fields.join(",")
}

/// A --mount value for a Podman volume, or for one file or folder in it.
pub(crate) fn volume_mount(volume: &str, subpath: Option<&str>, target: &str, read_only: bool) -> String {
    let mut fields = vec![
        "type=volume".to_string(),
        format!("src={volume}"),
        mount_field(format!("dst={target}")),
    ];
    if let Some(subpath) = subpath {
        fields.push(format!("subpath={subpath}"));
    }
    if read_only {
        fields.push("ro".to_string());
    }
    fields.join(",")
}

/// Write a run's read-only files (harness config, fence config) into its
/// volume. The file-fence image does the writing, so no harness code is involved.
pub(crate) fn fill_run_volume(
    conn: &str,
    volume: &str,
    fence_image: &str,
    files: &BTreeMap<String, String>,
) -> Res<()> {
    let mut child = podman(conn)
        .args([
            "run",
            "--rm",
            "-i",
            "--network",
            "none",
            "--cap-drop=all",
            "--security-opt=no-new-privileges",
        ])
        .args([
            "--http-proxy=false",
            "--mount",
            &volume_mount(volume, None, "/v", false),
            fence_image,
            "fill",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| fail!("podman: {e}"))?;
    let json = serde_json::to_string(files).expect("a map of strings always serializes");
    let sent = child.stdin.take().expect("stdin was piped").write_all(json.as_bytes());
    let out = child.wait_with_output().map_err(|e| fail!("podman: {e}"))?;
    if sent.is_err() || !out.status.success() {
        return Err(fail!(
            "Refusing to start: could not prepare the run's files: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(())
}

/// A repo's id in a form a volume name can hold.
fn volume_id(root: &Path) -> String {
    repo_id(root)
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// The volume that keeps a harness's chat history for one repo.
pub(crate) fn history_volume(harness: &str, root: &Path) -> String {
    format!("playpen-history-{harness}-{}", volume_id(root))
}

/// The volume that keeps a repo's Linux `node_modules` folders.
pub(crate) fn deps_volume(root: &Path) -> String {
    format!("playpen-deps-{}", volume_id(root))
}

/// The IPv4 range of a Podman network.
pub(crate) fn network_range(conn: &str, network: &str) -> Res<String> {
    let out = podman(conn)
        .args(["network", "inspect", network])
        .output()
        .map_err(|e| fail!("podman: {e}"))?;
    let info: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
    info[0]["subnets"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|subnet| subnet["subnet"].as_str())
        .find(|range| range.contains('.'))
        .map(str::to_string)
        .ok_or_else(|| fail!("Could not find the sandbox network's address range."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn odd_names_are_quoted_for_podman() {
        assert_eq!(
            mount(Path::new("/a/b,c"), "/workspace/x", true),
            "type=bind,\"src=/a/b,c\",dst=/workspace/x,ro"
        );
        assert_eq!(
            mount(Path::new("/a"), "/w/q\"x", false),
            "type=bind,src=/a,\"dst=/w/q\"\"x\""
        );
        assert_eq!(
            volume_mount("v", Some("empty-file"), "/workspace/a,b/.env", true),
            "type=volume,src=v,\"dst=/workspace/a,b/.env\",subpath=empty-file,ro"
        );
    }

    #[test]
    fn history_volume_names_are_safe() {
        let name = history_volume("pi", Path::new("/x/my repo (v2).io"));
        assert!(name.starts_with("playpen-history-pi-my_repo__v2_.io-"), "{name}");
        assert!(name.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)));
        let deps = deps_volume(Path::new("/x/my repo (v2).io"));
        assert!(deps.starts_with("playpen-deps-my_repo__v2_.io-"), "{deps}");
        // Never taken for a dead run's leftovers.
        assert!(run_pid(&deps).is_none() && run_pid(&deps_volume(Path::new("/x/123"))).is_none());
    }
}
