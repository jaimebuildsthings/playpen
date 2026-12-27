//! playpen (`pen`): run a coding agent in a locked-down container on a git repo.
//!
//! Everything about isolation, network, secrets and provider keys is decided
//! here. Harnesses (harnesses/<name>/) only say how to start the agent.

mod args;
mod briefing;
mod commands;
mod config;
mod error;
mod gateway;
mod github;
mod harness;
mod images;
mod paths;
mod podman;
mod providers;
mod repo;
#[path = "../file-fence/src/rules.rs"]
mod rules;
mod run;
mod secrets;
mod signals;
mod tasks;
mod template;
mod ui;

use args::Cli;
use error::{Fail, Res};

const GATEWAY_HOST: &str = "gateway.playpen";
const API_PORT: u16 = 8080;
const PROXY_PORT: u16 = 3128;
/// Where the real repo is mounted; only the file fence ever sees it.
const RAW_REPO: &str = "/playpen-raw";

/// Lowercase hex.
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn dispatch(argv: &[String]) -> Res<i32> {
    let providers = providers::load_providers()?;
    // Every provider gets a `--<name> [MODEL]` flag.
    let names: Vec<String> = providers.providers.keys().cloned().collect();
    // Every tool group gets a `--<group>` flag. A config file that can't be
    // read gives none here; using it fails below, with the reason.
    let groups = config::load_config()
        .map(|conf| config::usable_groups(&conf, &providers))
        .unwrap_or_default();
    // So does every image provider.
    let image_names: Vec<String> = providers.image_providers.keys().cloned().collect();
    let cli = match args::parse(
        argv,
        &harness::harness_names(),
        &names,
        &providers.default,
        &image_names,
        &groups,
    ) {
        Ok((cli, verbose)) => {
            ui::set_verbose(verbose);
            cli
        }
        // Help, or a mistake on the command line: clap words both.
        Err(error) => {
            let _ = error.print();
            return Ok(error.exit_code());
        }
    };
    // `pen config` must work on a config file that needs fixing.
    let conf = || -> Res<config::Conf> {
        let conf = config::load_config()?;
        config::check_config(&conf, &providers)?;
        Ok(conf)
    };
    match cli {
        Cli::Run(opts) => run::run(&opts, &conf()?, &providers),
        Cli::Build { harnesses, groups } => commands::cmd_build(&harnesses, &groups, &conf()?),
        Cli::Hide { global, patterns } => commands::cmd_hide(global, &patterns, &conf()?),
        Cli::Hidden => commands::cmd_hidden(&conf()?),
        Cli::Attach { conn, run, id } => tasks::attach(&conn, &run, &id),
        Cli::Config { key, value, unset } => commands::cmd_config(key.as_deref(), value.as_deref(), unset, &providers),
    }
}

fn main() {
    if std::env::var_os("HOME").is_none_or(|home| home.is_empty()) {
        eprintln!("pen: HOME is not set.");
        std::process::exit(1);
    }
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let code = dispatch(&argv).unwrap_or_else(|Fail(message)| {
        eprintln!("pen: {message}");
        1
    });
    std::process::exit(code);
}
