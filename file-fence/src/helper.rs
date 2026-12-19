//! What the agent's own tools call. Each asks the gateway at the moment it
//! is needed, so the run's GitHub token is never in the environment or in a
//! file.
//!
//!   gh ...                        (this program under the name `gh`)
//!       Runs the real GitHub CLI with the token (`--github` runs).
//!   file-fence git-credential get
//!       Answers git's request for a GitHub password with the token.
//!   pen-task [--tab] NAME [ARGS...]  (this program under the name `pen-task`)
//!       Asks `pen` for a new pane running another agent in this sandbox.
//!       `--close NAME` ends one and `--list` names those running; both act
//!       inside the sandbox only.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::time::Duration;

const GATEWAY: &str = "gateway.playpen:8080";
const REAL_GH: &str = "/playpen/libexec/gh";

/// Where a task's arguments wait for `file-fence enter <id>`.
pub(crate) fn task_file(id: &str) -> String {
    format!("/tmp/playpen-task-{id}")
}

/// One request to the gateway. Returns the status and the answer's body.
fn ask(method: &str, path: &str) -> Result<(u16, String), String> {
    let failed = |e: std::io::Error| format!("the gateway did not answer: {e}");
    let mut stream = TcpStream::connect(GATEWAY).map_err(failed)?;
    let limit = Some(Duration::from_secs(10));
    stream
        .set_read_timeout(limit)
        .and_then(|()| stream.set_write_timeout(limit))
        .map_err(failed)?;
    let request =
        format!("{method} {path} HTTP/1.1\r\nHost: gateway.playpen\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).map_err(failed)?;
    let mut reply = String::new();
    stream.take(64 * 1024).read_to_string(&mut reply).map_err(failed)?;
    let (head, body) = reply.split_once("\r\n\r\n").unwrap_or((&reply, ""));
    let status = head.split(' ').nth(1).and_then(|code| code.parse().ok());
    Ok((
        status.ok_or("the gateway's answer made no sense")?,
        body.trim().to_string(),
    ))
}

/// Ask the gateway for the token.
fn token() -> Result<String, String> {
    match ask("GET", "/playpen/token") {
        Ok((200, token)) if !token.is_empty() => Ok(token),
        Ok(_) => Err("no GitHub token for this run. Start pen with --github.".to_string()),
        Err(why) => Err(format!("no GitHub token ({why}).")),
    }
}

/// Become the real `gh`, with the token. Returns only on failure.
pub(crate) fn gh(args: &[String]) -> Result<(), String> {
    let token = token()?;
    let error = std::process::Command::new(REAL_GH)
        .args(args)
        .env("GH_TOKEN", token)
        .exec();
    Err(format!("cannot run {REAL_GH}: {error}"))
}

/// git's credential helper protocol: only `get` is answered.
pub(crate) fn git_credential(operation: Option<&str>) -> Result<(), String> {
    if operation != Some("get") {
        return Ok(());
    }
    let token = token()?;
    println!("username=x-access-token\npassword={token}");
    Ok(())
}

/// Whether a task name is plain: it is used in a file name and a request path.
pub(crate) fn plain_name(name: &str) -> bool {
    (1..=32).contains(&name.len())
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Where a running task's process id is kept, by task name.
pub(crate) fn pid_file(name: &str) -> String {
    format!("/tmp/playpen-task-{name}.pid")
}

/// The process of the task with this name, if it is still running.
fn running(name: &str) -> Option<libc::pid_t> {
    let pid: libc::pid_t = std::fs::read_to_string(pid_file(name)).ok()?.trim().parse().ok()?;
    (pid > 1 && std::path::Path::new(&format!("/proc/{pid}")).exists()).then_some(pid)
}

/// Names of the tasks that are running.
fn running_tasks() -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir("/tmp")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter_map(|file| Some(file.strip_prefix("playpen-task-")?.strip_suffix(".pid")?.to_string()))
        .filter(|name| plain_name(name) && running(name).is_some())
        .collect();
    names.sort();
    names
}

/// End a task this sandbox started. Its pane closes with it.
fn close(name: &str) -> Result<(), String> {
    let Some(pid) = running(name).filter(|_| plain_name(name)) else {
        return Err(format!("no task named `{name}` is running."));
    };
    // SAFETY: plain system calls on numbers. The second reaches what the
    // task started, when it leads its own process group.
    unsafe {
        libc::kill(pid, libc::SIGTERM);
        libc::kill(-pid, libc::SIGTERM);
    }
    // Best effort: a stale file is ignored once its process is gone.
    let _ = std::fs::remove_file(pid_file(name));
    println!("Task `{name}` was closed.");
    Ok(())
}

/// `pen-task [--tab] NAME [ARGS...]`: ask for a pane running another agent,
/// started with ARGS (a first prompt, say). `--close NAME` ends one, and
/// `--list` names those running.
pub(crate) fn task(args: &[String]) -> Result<(), String> {
    let usage = "usage: pen-task [--tab] NAME [ARGS FOR THE AGENT...]\n       \
                 pen-task --close NAME | --list\n\
                 Opens a pane beside this one (or a new tab) running another agent in this sandbox.\n\
                 NAME: letters, digits, - and _.";
    let (kind, args) = match args.split_first() {
        Some((flag, rest)) if flag == "--tab" => ("tab", rest),
        Some((flag, [name])) if flag == "--close" => return close(name),
        Some((flag, [])) if flag == "--list" => {
            running_tasks().iter().for_each(|name| println!("{name}"));
            return Ok(());
        }
        _ => ("task", args),
    };
    let Some((name, rest)) = args.split_first().filter(|(name, _)| plain_name(name)) else {
        return Err(usage.to_string());
    };
    if running(name).is_some() {
        return Err(format!("a task named `{name}` is already running."));
    }
    let mut noise = [0u8; 8];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut source| source.read_exact(&mut noise))
        .map_err(|e| format!("cannot read /dev/urandom: {e}"))?;
    let id: String = noise.iter().map(|byte| format!("{byte:02x}")).collect();
    let file = task_file(&id);
    let request = serde_json::json!({ "name": name, "args": rest }).to_string();
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&file)
        .and_then(|mut out| out.write_all(request.as_bytes()))
        .map_err(|e| format!("cannot write {file}: {e}"))?;
    match ask("POST", &format!("/playpen/{kind}/{id}/{name}")) {
        Ok((200, _)) => {
            println!("Task `{name}` is starting. End it with: pen-task --close {name}");
            Ok(())
        }
        other => {
            // Nothing will come to read it.
            let _ = std::fs::remove_file(&file);
            Err(match other {
                Ok((_, why)) => why,
                Err(why) => why,
            })
        }
    }
}
