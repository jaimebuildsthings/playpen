//! Task panes: more agents in a running sandbox, each in its own Rex pane.
//!
//! The agent asks with `pen-task NAME [ARGS...]`; the gateway passes that on
//! as a `task <id> <name>` line. `pen` then opens a pane in the Rex session
//! it was started from, running `pen attach`, which puts a new agent process
//! into the same container. The agent never talks to Rex: all it chooses is
//! the pane's name, and its ARGS stay inside the sandbox.

use crate::error::{fail, Res};
use crate::podman::podman;
use std::io::{BufRead, IsTerminal};
use std::process::{Command, Stdio};

/// Whether this `pen` runs in a Rex terminal, so panes can be opened.
pub(crate) fn available() -> bool {
    std::env::var_os("REX_BLOCK").is_some_and(|block| !block.is_empty())
}

fn hex(text: &str, length: usize) -> bool {
    text.len() == length && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A run name as `pen` makes them: `playpen-<pid>-<6 hex>`.
fn run_name(text: &str) -> bool {
    text.strip_prefix("playpen-")
        .and_then(|rest| rest.split_once('-'))
        .is_some_and(|(pid, noise)| !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()) && hex(noise, 6))
}

/// Whether a tab was asked for, and the id and name, from a `task <id> <name>`
/// or `tab <id> <name>` line, if it is one. They are checked here again:
/// both go on a command line on this Mac.
fn parse(line: &str) -> Option<(bool, &str, &str)> {
    let (tab, rest) = match line.strip_prefix("tab ") {
        Some(rest) => (true, rest),
        None => (false, line.strip_prefix("task ")?),
    };
    let (id, name) = rest.split_once(' ')?;
    let plain = (1..=32).contains(&name.len())
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    (hex(id, 16) && plain).then_some((tab, id, name))
}

/// Act on a line from the gateway: open a pane for the task it names.
pub(crate) fn requested(conn: &str, run: &str, line: &str) {
    let Some((tab, id, name)) = parse(line) else { return };
    // A pane goes beside the one this `pen` runs in.
    let beside = std::env::var("REX_BLOCK").ok().filter(|_| !tab);
    let place: Vec<&str> = match &beside {
        Some(block) => vec!["--split=right", "--block", block],
        None => Vec::new(),
    };
    let Ok(pen) = std::env::current_exe() else { return };
    // No shell is involved: Rex starts `pen attach` directly.
    let opened = Command::new("rex")
        .arg("run")
        .args(place)
        .args(["--shell=none", "--env", "PATH", "--focus=false", "--label", name, "--"])
        .arg(pen)
        .args(["attach", conn, run, id])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if !opened.is_ok_and(|status| status.success()) {
        eprint!("\r\nplaypen: could not open a Rex pane for task `{name}`.\r\n");
    }
}

/// `pen attach CONN RUN ID`: what a task pane runs. Starts the task's agent
/// in the run's container, through the fence's `enter`, which drops every
/// privilege first.
pub(crate) fn attach(conn: &str, run: &str, id: &str) -> Res<i32> {
    if !run_name(run) || !hex(id, 16) {
        return Err(fail!("attach is used by pen itself, for task panes."));
    }
    let terminal = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    let started = std::time::Instant::now();
    let status = podman(conn)
        .args([
            "exec",
            if terminal { "-it" } else { "-i" },
            run,
            "/playpen/file-fence",
            "enter",
            id,
        ])
        .status()
        .map_err(|e| fail!("podman: {e}"))?;
    let code = status.code().unwrap_or(130);
    // The pane closes with this process. A task that failed to start leaves
    // time to read why; one that ran and was ended (`pen-task --close`, or
    // however else) just closes.
    if code != 0 && started.elapsed() < std::time::Duration::from_secs(10) {
        eprintln!("\nplaypen: the task did not start (status {code}). Press Enter to close.");
        let _ = std::io::stdin().lock().read_line(&mut String::new());
    }
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_task_lines_are_acted_on() {
        assert_eq!(
            parse("task 0123456789abcdef fix-login"),
            Some((false, "0123456789abcdef", "fix-login"))
        );
        assert_eq!(parse("tab 0123456789abcdef x"), Some((true, "0123456789abcdef", "x")));
        for bad in [
            "ready",
            "task 0123456789abcdef",
            "task 0123456789abcdef a b",
            "task 0123456789abcdef $(id)",
            "task 0123456789abcdef --help",
            "task 0123456789abcdeg a",
            "task 0123 a",
            "task  a",
        ] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn attach_takes_only_pens_own_run_names() {
        assert!(run_name("playpen-4242-0a1b2c"));
        for bad in [
            "playpen-4242-0a1b2c-gw",
            "playpen--0a1b2c",
            "playpen-x-0a1b2c",
            "other",
            "playpen-1-0A1B2C",
        ] {
            assert!(!run_name(bad), "{bad}");
        }
    }
}
