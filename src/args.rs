//! The command line. Harness, provider and tool group names come from
//! files, so the commands are built at run time.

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
    /// The image provider to run beside the model provider, if any.
    pub(crate) image_provider: Option<String>,
    /// Let the agent push to this repo and use `gh` on it.
    pub(crate) github: bool,
    /// Work on a folder of repos at once: its name under `root`, or a path.
    pub(crate) org: Option<String>,
    pub(crate) rebuild: bool,
    pub(crate) shell: bool,
    /// Work in an empty scratch space instead of a git repo.
    pub(crate) scratch: bool,
    /// With `--scratch`: the folder to work in, so the work is kept. A bare
    /// `--persist` gives `.`, the current folder.
    pub(crate) persist: Option<String>,
    pub(crate) passthrough: Vec<String>,
    /// The tool groups (`tools.<group>`) to add to the image for this run.
    pub(crate) groups: Vec<String>,
}

#[derive(Debug)]
pub(crate) enum Cli {
    Run(Opts),
    Build {
        harnesses: Vec<String>,
        groups: Vec<String>,
    },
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

/// A `--<group>` flag for each tool group.
fn group_args(groups: &[String]) -> impl Iterator<Item = Arg> + '_ {
    groups.iter().map(|name| {
        Arg::new(format!("tools.{name}"))
            .long(name)
            .action(ArgAction::SetTrue)
            .help(format!("Add the `tools.{name}` tools to the image"))
    })
}

/// The tool groups whose flags were given, in the order of `groups`.
fn chosen_groups(matches: &ArgMatches, groups: &[String]) -> Vec<String> {
    groups
        .iter()
        .filter(|name| matches.get_flag(&format!("tools.{name}")))
        .cloned()
        .collect()
}

/// A `--<name>` flag for each image provider. A run takes one at most.
fn image_args(image_providers: &[String]) -> impl Iterator<Item = Arg> + '_ {
    image_providers.iter().map(|name| {
        let others = image_providers.iter().filter(move |other| *other != name);
        Arg::new(format!("images.{name}"))
            .long(name)
            .action(ArgAction::SetTrue)
            .conflicts_with_all(others.map(|other| format!("images.{other}")))
            .help(format!(
                "Let the agent make images with {name} on this Mac, beside the model"
            ))
    })
}

/// The arguments of a run.
fn run_args(
    harnesses: &[String],
    providers: &[String],
    local: &str,
    image_providers: &[String],
    groups: &[String],
) -> Vec<Arg> {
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
    let persist = Arg::new("persist")
        .long("persist")
        .value_name("FOLDER")
        .value_parser(NonEmptyStringValueParser::new())
        .num_args(0..=1)
        .require_equals(true)
        .default_missing_value(".")
        .requires("scratch")
        .help("With --scratch: work in FOLDER (default: this folder), so files and chat history are kept");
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
            flag(
                "scratch",
                "Work in an empty scratch space, from any folder; nothing is kept",
            ),
            persist,
            org,
            passthrough,
        ])
        .chain(image_args(image_providers))
        .chain(group_args(groups))
        .collect()
}

fn command(
    harnesses: &[String],
    providers: &[String],
    local: &str,
    image_providers: &[String],
    groups: &[String],
) -> Command {
    let run = run_args(harnesses, providers, local, image_providers, groups);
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
        .version(env!("CARGO_PKG_VERSION"))
        .about("Runs a coding agent in a container on the current git repo.")
        .after_help(format!("config: {}", config_file().display()))
        .arg(verbose)
        .args(&run)
        .args_conflicts_with_subcommands(true)
        .subcommand(
            Command::new("build")
                .about("Rebuild the images (updates the harness)")
                .arg(built)
                .args(group_args(groups)),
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

/// The names `pen`'s own flags and subcommands use, which a tool group
/// can't have as well.
pub(crate) fn builtin_names() -> Vec<String> {
    let mut command = command(&[], &[], "", &[], &[]);
    command.build();
    let flags = command.get_arguments().filter_map(Arg::get_long).map(str::to_string);
    let subcommands = command.get_subcommands().map(|sub| sub.get_name().to_string());
    flags.chain(subcommands).collect()
}

fn run_opts(
    matches: &ArgMatches,
    harnesses: &[String],
    providers: &[String],
    image_providers: &[String],
    groups: &[String],
) -> Opts {
    let provider = providers
        .iter()
        .find(|name| matches.value_source(name.as_str()).is_some());
    let mut opts = Opts {
        harness: matches.get_one::<String>("harness").cloned(),
        provider: provider.cloned(),
        model: provider.and_then(|name| matches.get_one::<String>(name).cloned()),
        internet: matches.get_flag("internet"),
        image_provider: image_providers
            .iter()
            .find(|name| matches.get_flag(&format!("images.{name}")))
            .cloned(),
        github: matches.get_flag("github"),
        org: matches.get_one::<String>("org").cloned(),
        rebuild: matches.get_flag("rebuild"),
        shell: matches.get_flag("shell"),
        scratch: matches.get_flag("scratch"),
        persist: matches.get_one::<String>("persist").cloned(),
        passthrough: strings(matches, "harness_args"),
        groups: chosen_groups(matches, groups),
    };
    // `--openrouter pi`: the harness was read as the model.
    if opts.harness.is_none() && opts.model.as_ref().is_some_and(|model| harnesses.contains(model)) {
        opts.harness = opts.model.take();
    }
    opts
}

/// Parse the command line (without the program name). `harnesses`,
/// `providers` and `image_providers` are the known harness and provider
/// names, `local` the default provider, `groups` the tool groups, none of
/// which may share a name with a flag. Also says whether `-v` was given. A
/// request for help comes back as an error to print.
pub(crate) fn parse(
    argv: &[String],
    harnesses: &[String],
    providers: &[String],
    local: &str,
    image_providers: &[String],
    groups: &[String],
) -> Result<(Cli, bool), clap::Error> {
    let line = std::iter::once("pen").chain(argv.iter().map(String::as_str));
    let matches = command(harnesses, providers, local, image_providers, groups).try_get_matches_from(line)?;
    let verbose = matches.get_flag("verbose");
    let cli = match matches.subcommand() {
        Some(("build", sub)) => Cli::Build {
            harnesses: strings(sub, "harness"),
            groups: chosen_groups(sub, groups),
        },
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
        _ => Cli::Run(run_opts(&matches, harnesses, providers, image_providers, groups)),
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
            &["sdcpp".to_string(), "comfy".to_string()],
            &["video".to_string(), "web-2".to_string()],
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
    fn an_image_provider_goes_beside_a_model_provider() {
        assert!(run(&[]).image_provider.is_none());
        let opts = run(&["--openrouter", "--sdcpp", "pi"]);
        assert_eq!(opts.provider.as_deref(), Some("openrouter"));
        assert_eq!(opts.image_provider.as_deref(), Some("sdcpp"));
        assert_eq!(opts.harness.as_deref(), Some("pi"));
        assert_eq!(run(&["--sdcpp"]).image_provider.as_deref(), Some("sdcpp"));
        // One at a time, and it takes no model.
        assert!(cli(&["--sdcpp", "--comfy"]).is_err());
        assert!(cli(&["--sdcpp=m"]).is_err());
    }

    #[test]
    fn tool_group_flags() {
        assert!(run(&[]).groups.is_empty());
        assert_eq!(run(&["--web-2", "--video"]).groups, ["video", "web-2"]);
        assert_eq!(run(&["--scratch", "--video"]).groups, ["video"]);
        assert!(run(&["pi", "--", "--video"]).groups.is_empty());
        assert!(matches!(cli(&["build", "--video", "pi"]),
                         Ok(Cli::Build { harnesses, groups }) if harnesses == ["pi"] && groups == ["video"]));
    }

    #[test]
    fn builtin_names_cover_flags_and_subcommands() {
        let names = builtin_names();
        for name in [
            "internet", "shell", "org", "persist", "help", "version", "scratch", "build", "config",
        ] {
            assert!(names.iter().any(|n| n == name), "{name}: {names:?}");
        }
    }

    #[test]
    fn scratch_flag() {
        for args in [&["--scratch", "pi"][..], &["pi", "--scratch"]] {
            let opts = run(args);
            assert!(opts.scratch && opts.persist.is_none(), "{args:?}");
            assert_eq!(opts.harness.as_deref(), Some("pi"), "{args:?}");
        }
        assert!(!run(&["pi", "--", "--scratch"]).scratch);
        assert_eq!(run(&["--scratch", "--persist=/a b"]).persist.as_deref(), Some("/a b"));
        let opts = run(&["--persist=/x", "--internet", "--scratch", "--", "-c"]);
        assert!(opts.internet);
        assert_eq!(opts.persist.as_deref(), Some("/x"));
        assert_eq!(opts.passthrough, ["-c"]);
    }

    #[test]
    fn a_bare_persist_means_the_current_folder() {
        assert_eq!(run(&["--scratch", "--persist"]).persist.as_deref(), Some("."));
        // A value needs `=`, so a word after a bare --persist is the harness.
        let opts = run(&["--scratch", "--persist", "pi"]);
        assert_eq!(opts.persist.as_deref(), Some("."));
        assert_eq!(opts.harness.as_deref(), Some("pi"));
        assert!(cli(&["--scratch", "--persist", "/x"]).is_err());
    }

    #[test]
    fn verbose_goes_anywhere_before_the_harness_args() {
        let verbose = |args: &[&str]| {
            let argv: Vec<String> = args.iter().map(|a| a.to_string()).collect();
            parse(&argv, &["pi".to_string()], &["ollama".to_string()], "ollama", &[], &[]).map(|(_, verbose)| verbose)
        };
        assert!(!verbose(&[]).unwrap());
        for args in [
            &["-v"][..],
            &["--verbose", "pi"],
            &["--scratch", "-v"],
            &["build", "-v"],
        ] {
            assert!(verbose(args).unwrap(), "{args:?}");
        }
        assert!(!verbose(&["pi", "--", "-v"]).unwrap());
    }

    #[test]
    fn other_commands() {
        assert!(
            matches!(cli(&["build"]), Ok(Cli::Build { harnesses, groups }) if harnesses.is_empty() && groups.is_empty())
        );
        assert!(matches!(cli(&["build", "pi"]), Ok(Cli::Build { harnesses, .. }) if harnesses == ["pi"]));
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
            &["pi", "--persist=/x"],
            &["--persist"],
            &["pi", "--persist"],
            &["--scratch", "--persist="],
            &["scratch"],
            &["pi", "scratch"],
            &["--video=x"],
            &["--pentesting"],
            &["build", "nope"],
            &["hide"],
            &["hide", "--global"],
        ] {
            assert!(cli(args).is_err(), "{args:?}");
        }
    }
}
