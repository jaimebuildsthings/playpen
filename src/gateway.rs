//! Starting the gateway container, the agent's only way to the network.

use crate::error::{fail, Res};
use crate::podman::podman;
use crate::run::Cleanup;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::process::Stdio;
use std::sync::mpsc;
use std::time::Duration;

/// Start the gateway and hand it its config (and key) over stdin. With
/// `tasks`, its later requests for task panes are carried out.
/// Returns its address on the agent's network.
pub(crate) fn start_gateway(cleanup: &mut Cleanup, image: &str, config: String, tasks: bool) -> Res<String> {
    let run_name = cleanup.run_name.clone();
    let log =
        fs::File::create(&cleanup.log_path).map_err(|e| fail!("Cannot write {}: {e}", cleanup.log_path.display()))?;
    let mut child = podman(&cleanup.conn)
        .args(["run", "--rm", "-i", "--name", &format!("{run_name}-gw")])
        .args([
            "--cap-drop=all",
            "--security-opt=no-new-privileges",
            "--read-only",
            "--http-proxy=false",
        ])
        .args(["--network", &format!("{run_name}-net,{run_name}-out"), image])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(log)
        .spawn()
        .map_err(|e| fail!("Could not start the playpen gateway: {e}"))?;
    let stdout = child.stdout.take().expect("stdout was piped");
    let sent = writeln!(child.stdin.as_mut().expect("stdin was piped"), "{config}");
    cleanup.gateway = Some(child);
    let not_started = || fail!("The playpen gateway did not start. See {}", cleanup.log_path.display());
    sent.map_err(|_| not_started())?;

    let (tx, rx) = mpsc::channel();
    let panes = tasks.then(|| (cleanup.conn.clone(), run_name.clone()));
    std::thread::spawn(move || {
        // A failed read or send shows up below as the gateway not being ready.
        let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
        let _ = tx.send(lines.next().unwrap_or_default());
        // After that, each line asks for a task pane.
        for line in lines {
            if let Some((conn, run)) = &panes {
                crate::tasks::requested(conn, run, &line);
            }
        }
    });
    if rx
        .recv_timeout(Duration::from_secs(60))
        .map(|line| line.trim() == "ready")
        != Ok(true)
    {
        return Err(not_started());
    }
    let format = format!("{{{{(index .NetworkSettings.Networks \"{run_name}-net\").IPAddress}}}}");
    let out = podman(&cleanup.conn)
        .args(["inspect", "--format", &format, &format!("{run_name}-gw")])
        .output()
        .map_err(|e| fail!("podman: {e}"))?;
    let ip = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() || ip.is_empty() {
        return Err(fail!("Could not find the playpen gateway's address."));
    }
    Ok(ip)
}
