//! playpen gateway: the only thing the agent container can talk to.
//!
//! It runs in its own container, attached to the agent's internal network and
//! to an outbound network. It offers:
//!
//! * port 8080: a reverse proxy to ONE model provider. Only GET, HEAD and
//!   POST on the provider's allowed API paths are forwarded, one request per
//!   connection. If the provider needs a key, the gateway adds it here, so
//!   the key never enters the agent container. A run can add one service
//!   beside it, such as an image server: its own paths go to it, with no key.
//! * port 3128: a forward proxy that refuses every destination that is not
//!   a public IPv4 address. With --internet it serves all of those;
//!   otherwise only HTTPS to the hosts the run was given (GitHub's, for
//!   --github), and with none it is not started.
//! * `GET /playpen/token` on port 8080: the run's short-lived token, when
//!   it has one.
//! * `POST /playpen/task/<id>/<name>` on port 8080: when the run allows it,
//!   asks the launcher for a task pane, with a `task <id> <name>` line on
//!   stdout.
//!
//! The configuration (including the key) arrives as one JSON line on stdin
//! and is kept in memory only. The gateway exits when stdin closes.
//!
//! Modules: `config` (what arrives on stdin and its checks), `http` (strict
//! request heads), `api` (port 8080), `proxy` (port 3128), `server`
//! (listeners).

mod api;
mod config;
mod http;
mod proxy;
mod server;

use config::Config;
use std::time::Duration;

const API_PORT: u16 = 8080;
const PROXY_PORT: u16 = 3128;
/// Limit for connecting to an upstream and for sending an error reply.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Report a startup failure and stop.
fn fail(message: impl std::fmt::Display) -> ! {
    eprintln!("playpen gateway: {message}");
    std::process::exit(2);
}

fn main() {
    let mut line = String::new();
    if !matches!(std::io::stdin().read_line(&mut line), Ok(length) if length > 0) {
        fail("no config on stdin");
    }
    // Only where the config is wrong is reported, never its text: it holds the key.
    let config: Config = serde_json::from_str(&line).unwrap_or_else(|error| {
        fail(format!(
            "bad config ({:?} at column {})",
            error.classify(),
            error.column()
        ))
    });
    drop(line);
    let runtime = tokio::runtime::Runtime::new().unwrap_or_else(|error| fail(format!("cannot start: {error}")));
    if let Err(error) = runtime.block_on(server::serve(config, "0.0.0.0", API_PORT, PROXY_PORT)) {
        fail(error);
    }
    println!("ready");
    // Run until the launcher closes our stdin. Until then, each line it
    // sends is a fresh token to hand out.
    for line in std::io::stdin().lines() {
        let Ok(line) = line else { break };
        match serde_json::from_str::<config::TokenUpdate>(&line) {
            Ok(update) if !update.token.is_empty() && update.token.bytes().all(|b| (0x21..0x7f).contains(&b)) => {
                api::set_token(Some(update.token));
            }
            _ => eprintln!("FAIL token update ignored"),
        }
    }
    std::process::exit(0);
}
