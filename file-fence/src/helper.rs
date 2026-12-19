//! Helpers the agent's own tools call on `--github` runs. Each asks the
//! gateway for the run's short-lived token at the moment it is needed, so
//! the token is never in the environment or in a file.
//!
//!   gh ...                        (this program under the name `gh`)
//!       Runs the real GitHub CLI with the token.
//!   file-fence git-credential get
//!       Answers git's request for a GitHub password with the token.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::unix::process::CommandExt;
use std::time::Duration;

const GATEWAY: &str = "gateway.playpen:8080";
const REAL_GH: &str = "/playpen/libexec/gh";

/// Ask the gateway for the token.
fn token() -> Result<String, String> {
    let no_token = |why: &dyn std::fmt::Display| format!("no GitHub token ({why}). Start pen with --github.");
    let mut stream = TcpStream::connect(GATEWAY).map_err(|e| no_token(&e))?;
    let limit = Some(Duration::from_secs(10));
    stream
        .set_read_timeout(limit)
        .and_then(|()| stream.set_write_timeout(limit))
        .map_err(|e| no_token(&e))?;
    stream
        .write_all(b"GET /playpen/token HTTP/1.1\r\nHost: gateway.playpen\r\nConnection: close\r\n\r\n")
        .map_err(|e| no_token(&e))?;
    let mut reply = String::new();
    stream
        .take(64 * 1024)
        .read_to_string(&mut reply)
        .map_err(|e| no_token(&e))?;
    match reply.split_once("\r\n\r\n") {
        Some((head, body)) if head.starts_with("HTTP/1.1 200 ") && !body.trim().is_empty() => {
            Ok(body.trim().to_string())
        }
        _ => Err(no_token(&"the gateway has none for this run")),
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
