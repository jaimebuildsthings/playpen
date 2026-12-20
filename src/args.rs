//! The command line. Harness and provider names come from files, so
//! the commands are built at run time.

use crate::paths::config_file;
use clap::builder::{NonEmptyStringValueParser, PossibleValuesParser};
use clap::{Arg, ArgAction, ArgMatches, Command};

/// What a run was asked to do.
#[derive(Debug, Default)]
pub(crate) struct Opts {
    pub(crate) harness: Option<String>,
    pub(crate) provider: Option<String>,
    pub(crate) model: Option<String>,
    pub(crate) internet: bool,
    /// Let the agent push to this repo and use `gh` on it.
    pub(crate) github: bool,
    /// Work on a folder of repos at once: its name under `root`, or a path.
    pub(crate) org: Option<String>,
    pub(crate) rebuild: bool,
    pub(crate) shell: bool,
    /// Work in an empty scratch space instead of a git repo.
    pub(crate) scratch: bool,
    /// With `scratch`: the folder to work in, so the work is kept.
    pub(crate) persist: Option<String>,
    pub(crate) passthrough: Vec<String>,
}

#[derive(Debug)]
pub(crate) enum Cli {
    Run(Opts),
    Build(Vec<String>),
    Hide {
        global: bool,
        patterns: Vec<String>,
    },
    Hidden,
    /// What a task pane runs; not for people.
    Attach {
        conn: String,
        run: String,
        id: String,
    },
    Config {
        key: Option<String>,
        value: Option<String>,
        unset: bool,
    },
}

/// The arguments `pen` and `pen scratch` share.
fn run_args(harnesses: &[String], providers: &[String], local: &str) -> Vec<Arg> {
    let flag = |name: &'static str, help: &'static str| Arg::new(name).long(name).action(ArgAction::SetTrue).help(help);
    let flags = providers.iter().map(|name| {
        Arg::new(name)
            .long(name)
            .value_name("MODEL")
            .num_args(0..=1)
            .value_parser(NonEmptyStringValueParser::new())
            .conflicts_with_all(providers.iter().filter(|other| *other != name))
            .help(if name == local {
                format!("Use local {local} (the default), to name a model")
            } else {
                format!("Use {name} instead of local {local}")
            })
    });
    let harness = Arg::new("harness")
        .value_name("HARNESS")
        .value_parser(PossibleValuesParser::new(harnesses))
        .help("Defaults to the `harness` config value, or pi");
    let org = Arg::new("org")
        .long("org")
        .value_name("FOLDER")
        .value_parser(NonEmptyStringValueParser::new())
        .help("Work on every repo in FOLDER (a name under `root`, or a path) at once");
    let passthrough = Arg::new("harness_args")
        .value_name("HARNESS ARGS")
        .num_args(0..)
        .last(true)
        .allow_hyphen_values(true)
        .help("Passed to the harness as they are");
    std::iter::once(harness)
        .chain(flags)
        .chain([
            flag("internet", "Allow public internet access for this run"),
            flag("github", "Let the agent commit, push and use `gh` on this repo"),
            flag("rebuild", "Rebuild the images first"),
            flag("shell", "Start bash in the same sandbox instead of the harness"),
            org,
            passthrough,
        ])
        .collect()
}

fn command(harnesses: &[String], providers: &[String], local: &str) -> Command {
    let run = run_args(harnesses, providers, local);
    let persist = Arg::new("persist")
        .long("persist")
        .value_name("FOLDER")
        .value_parser(NonEmptyStringValueParser::new())
        .help("Work in FOLDER, so files and chat history are kept");
    let built = Arg::new("harness")
        .value_name("HARNESS")
        .num_args(0..)
        .value_parser(PossibleValuesParser::new(harnesses));
    let global = Arg::new("global")
        .long("global")
        .action(ArgAction::SetTrue)
        .help("Everywhere, not only in this repo");
    let pattern = Arg::new("pattern").value_name("PATTERN").num_args(1..).required(true);
    let key = Arg::new("key")
        .value_name("KEY")
        .help("The setting to show, or to change");
    let value = Arg::new("value").value_name("VALUE").help("Its new value");
    let unset = Arg::new("unset")
        .long("unset")
        .action(ArgAction::SetTrue)
        .requires("key")
        .conflicts_with("value")
        .help("Remove KEY from the config file");
    let verbose = Arg::new("verbose")
        .short('v')
        .long("verbose")
        .global(true)
        .action(ArgAction::SetTrue)
        .help("Show Podman's own output as it comes");
    Command::new("pen")
        .about("Runs a coding agent in a container on the current git repo.")
        .after_help(format!("config: {}", config_file().display()))
        .arg(verbose)
        .args(&run)
        .args_conflicts_with_subcommands(true)
        .subcommand(
            Command::new("scratch")
                .about("The same in an empty scratch space, from any folder; nothing is kept")
                .args(&run)
                .arg(persist),
        )
        .subcommand(
            Command::new("build")
                .about("Rebuild the images (updates the harness)")
                .arg(built),
        )
        .subcommand(
            Command::new("hide")
                .about("Always hide files matching PATTERN")
                .args([global, pattern]),
        )
        .subcommand(Command::new("hidden").about("Show what would be hidden in this repo"))
        .subcommand(
            Command::new("attach")
                .hide(true)
                .args(["conn", "run", "id"].map(|name| Arg::new(name).required(true))),
        )
        .subcommand(
            Command::new("config")
                .about("Show the settings, or show or change one")
                .args([key, value, unset]),
        )
}

fn strings(matches: &ArgMatches, name: &str) -> Vec<String> {
    matches
        .get_many::<String>(name)
        .into_iter()
        .flatten()
        .cloned()
        .collect()
}

fn run_opts(matches: &ArgMatches, harnesses: &[String], providers: &[String]) -> Opts {
    let provider = providers
        .iter()
        .find(|name| matches.value_source(name.as_str()).is_some());
    let mut opts = Opts {
        harness: matches.get_one::<String>("harness").cloned(),
        provider: provider.cloned(),
        model: provider.and_then(|name| matches.get_one::<String>(name).cloned()),
        internet: matches.get_flag("internet"),
        github: matches.get_flag("github"),
        org: matches.get_one::<String>("org").cloned(),
        rebuild: matches.get_flag("rebuild"),
        shell: matches.get_flag("shell"),
        passthrough: strings(matches, "harness_args"),
        ..Opts::default()
    };
    // `--openrouter pi`: the harness was read as the model.
    if opts.harness.is_none() && opts.model.as_ref().is_some_and(|model| harnesses.contains(model)) {
        opts.harness = opts.model.take();
    }
    opts
}

/// Parse the command line (without the program name). `harnesses` and
/// `providers` are the known harness and provider names, `local` the
/// default provider. Also says whether `-v` was given. A request for help
/// comes back as an error to print.
pub(crate) fn parse(
    argv: &[String],
    harnesses: &[String],
    providers: &[String],
    local: &str,
) -> Result<(Cli, bool), clap::Error> {
    let line = std::iter::once("pen").chain(argv.iter().map(String::as_str));
    let matches = command(harnesses, providers, local).try_get_matches_from(line)?;
    let verbose = matches.get_flag("verbose");
    let cli = match matches.subcommand() {
        Some(("build", sub)) => Cli::Build(strings(sub, "harness")),
        Some(("hide", sub)) => Cli::Hide {
            global: sub.get_flag("global"),
            patterns: strings(sub, "pattern"),
        },
        Some(("hidden", _)) => Cli::Hidden,
        Some(("attach", sub)) => {
            let value = |name: &str| sub.get_one::<String>(name).cloned().unwrap_or_default();
            Cli::Attach {
                conn: value("conn"),
                run: value("run"),
                id: value("id"),
            }
        }
        Some(("config", sub)) => Cli::Config {
            key: sub.get_one::<String>("key").cloned(),
            value: sub.get_one::<String>("value").cloned(),
            unset: sub.get_flag("unset"),
        },
        Some(("scratch", sub)) => Cli::Run(Opts {
            scratch: true,
            persist: sub.get_one::<String>("persist").cloned(),
            ..run_opts(sub, harnesses, providers)
        }),
        _ => Cli::Run(run_opts(&matches, harnesses, providers)),
    };
    Ok((cli, verbose))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cli(args: &[&str]) -> Result<Cli, clap::Error> {
        let argv: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        parse(
            &argv,
            &["pi".to_string()],
            &["ollama".to_string(), "openrouter".to_string()],
            "ollama",
        )
        .map(|(cli, _)| cli)
    }

    fn run(args: &[&str]) -> Opts {
        match cli(args) {
            Ok(Cli::Run(opts)) => opts,
            other => panic!("{args:?}: {other:?}"),
        }
    }

    #[test]
    fn default_arguments() {
        let opts = run(&[]);
        assert!(opts.harness.is_none() && opts.provider.is_none() && !opts.internet && !opts.scratch);
    }

    #[test]
    fn passthrough_is_not_interpreted() {
        let opts = run(&["pi", "--", "--internet", "-p", "hi"]);
        assert_eq!(opts.harness.as_deref(), Some("pi"));
        assert!(!opts.internet);
        assert_eq!(opts.passthrough, ["--internet", "-p", "hi"]);
    }

    #[test]
    fn cloud_provider_flag() {
        assert_eq!(run(&["--openrouter"]).provider.as_deref(), Some("openrouter"));
        assert!(run(&["--openrouter", "--internet"]).model.is_none());
        assert_eq!(run(&["--openrouter", "a/b", "pi"]).model.as_deref(), Some("a/b"));
        assert_eq!(run(&["--openrouter=a/b"]).model.as_deref(), Some("a/b"));
        let opts = run(&["--openrouter", "pi"]);
        assert!(opts.model.is_none());
        assert_eq!(opts.provider.as_deref(), Some("openrouter"));
        assert_eq!(opts.harness.as_deref(), Some("pi"));
    }

    #[test]
    fn the_local_provider_takes_a_model_too() {
        let opts = run(&["--ollama", "qwen3:14b", "pi"]);
        assert_eq!(opts.provider.as_deref(), Some("ollama"));
        assert_eq!(opts.model.as_deref(), Some("qwen3:14b"));
        assert_eq!(opts.harness.as_deref(), Some("pi"));
    }

    #[test]
    fn scratch_command() {
        let opts = run(&["scratch", "pi"]);
        assert!(opts.scratch && opts.persist.is_none());
        assert_eq!(opts.harness.as_deref(), Some("pi"));
        assert!(!run(&["pi", "--", "scratch"]).scratch);
        assert_eq!(run(&["scratch", "--persist=/a b"]).persist.as_deref(), Some("/a b"));
        let opts = run(&["scratch", "--internet", "--persist", "/x", "--", "-c"]);
        assert!(opts.internet);
        assert_eq!(opts.persist.as_deref(), Some("/x"));
        assert_eq!(opts.passthrough, ["-c"]);
    }

    #[test]
    fn verbose_goes_anywhere_before_the_harness_args() {
        let verbose = |args: &[&str]| {
            let argv: Vec<String> = args.iter().map(|a| a.to_string()).collect();
            parse(&argv, &["pi".to_string()], &["ollama".to_string()], "ollama").map(|(_, verbose)| verbose)
        };
        assert!(!verbose(&[]).unwrap());
        for args in [&["-v"][..], &["--verbose", "pi"], &["scratch", "-v"], &["build", "-v"]] {
            assert!(verbose(args).unwrap(), "{args:?}");
        }
        assert!(!verbose(&["pi", "--", "-v"]).unwrap());
    }

    #[test]
    fn other_commands() {
        assert!(matches!(cli(&["build"]), Ok(Cli::Build(names)) if names.is_empty()));
        assert!(matches!(cli(&["build", "pi"]), Ok(Cli::Build(names)) if names == ["pi"]));
        assert!(matches!(cli(&["hidden"]), Ok(Cli::Hidden)));
        assert!(matches!(
            cli(&["config"]),
            Ok(Cli::Config {
                key: None,
                value: None,
                unset: false
            })
        ));
        assert!(matches!(
            cli(&["config", "root", "~/Code"]),
            Ok(Cli::Config {
                key: Some(_),
                value: Some(_),
                ..
            })
        ));
        assert!(matches!(
            cli(&["config", "--unset", "root"]),
            Ok(Cli::Config { unset: true, .. })
        ));
        assert!(cli(&["config", "--unset"]).is_err() && cli(&["config", "--unset", "root", "x"]).is_err());
        assert!(matches!(cli(&["hide", "--global", "*.tfvars", "private/"]),
                         Ok(Cli::Hide { global: true, patterns }) if patterns == ["*.tfvars", "private/"]));
    }

    #[test]
    fn unknown_arguments_are_rejected() {
        for args in [
            &["--no-sandbox"][..],
            &["nope"],
            &["pi", "extra"],
            &["--ollama", "--openrouter"],
            &["--gemini"],
            &["--openrouter", "--openrouter"],
            &["--openrouter="],
            &["--persist=/x"],
            &["scratch", "--persist"],
            &["scratch", "--persist="],
            &["pi", "scratch"],
            &["--scratch"],
            &["build", "nope"],
            &["hide"],
            &["hide", "--global"],
        ] {
            assert!(cli(args).is_err(), "{args:?}");
        }
    }
}
