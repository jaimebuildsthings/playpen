//! The file fence: a passthrough filesystem that hides files.
//!
//!   file-fence run <config.json> -- <command...>
//!       Runs as the first process of the agent container. Serves the repo
//!       (mounted at /playpen-raw) at /workspace through the fence, takes the
//!       raw mount away, then starts <command> with no privileges at all.
//!
//!   file-fence enter <id>
//!       Started by `pen` in a running container for a task pane: drops every
//!       privilege, then becomes the agent with the task's arguments.
//!
//!   file-fence fill
//!       Writes the files given on stdin as a JSON object {name: content}
//!       into /v. Used to prepare a run's read-only config volume.
//!
//! Modules:
//!   - `rules`: the hide patterns (shared with `pen`);
//!   - `policy`: what a path may be used for;
//!   - `gitconfig`: the changes to `.git/config` that are let through;
//!   - `fence`: the filesystem that enforces the policy (Linux only);
//!   - `launch`: `run` and `enter` (Linux only);
//!   - `fill`: `fill` (Linux only);
//!   - `helper`: what the agent's `gh`, git and `pen-task` call (Linux only).

// libc's stat and statvfs field types differ between targets, so the casts in
// the fence are needed on some and unnecessary on others.
#[cfg(target_os = "linux")]
#[allow(clippy::unnecessary_cast)]
mod fence;
#[cfg(target_os = "linux")]
mod fill;
#[cfg(target_os = "linux")]
mod helper;
#[cfg(target_os = "linux")]
mod launch;
// On other systems only the policy is built, for its tests, and nothing uses it.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod gitconfig;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod policy;
mod rules;

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("file-fence runs only on Linux, inside the agent container.");
    std::process::exit(2);
}

#[cfg(target_os = "linux")]
fn main() {
    let name = std::env::args().next().unwrap_or_default();
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Under the name `gh` this program stands in front of the GitHub CLI.
    if name.rsplit('/').next() == Some("gh") {
        if let Err(message) = helper::gh(&args) {
            eprintln!("gh: {message}");
        }
        std::process::exit(1);
    }
    if name.rsplit('/').next() == Some("pen-task") {
        if let Err(message) = helper::task(&args) {
            eprintln!("pen-task: {message}");
            std::process::exit(1);
        }
        return;
    }
    let result = match args.first().map(String::as_str) {
        Some("git-credential") => helper::git_credential(args.get(1).map(String::as_str)),
        Some("fill") => fill::fill(),
        Some("enter") if args.len() == 2 => launch::enter("/playpen.json", &args[1]),
        Some("run") if args.len() >= 4 && args[2] == "--" => launch::run(&args[1], &args[3..]),
        _ => Err("usage: file-fence run <config.json> -- <command...> | file-fence fill".to_string()),
    };
    if let Err(message) = result {
        eprintln!("file-fence: {message}");
        std::process::exit(125);
    }
}
