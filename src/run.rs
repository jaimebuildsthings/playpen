//! One run: set up the sandbox, start the agent in it, and clean up after.

use crate::args::Opts;
use crate::briefing;
use crate::config::{self, Conf};
use crate::error::{fail, Res};
use crate::gateway::start_gateway;
use crate::github;
use crate::harness::{harness_names, load_harness};
use crate::images::{ensure_images, rebuild_images};
use crate::paths::{data_dir, expand, home, real};
use crate::podman::{
    check_machine, collect_garbage, deps_volume, fill_run_volume, history_volume, mount, network_range, podman, quiet,
    volume_mount,
};
use crate::providers::{
    check_health, choose_model, context_window, list_models, read_key, server_context_window, start_warm_up,
    ContextSource, ContextWindow, Providers,
};
use crate::repo::{
    check_guarded, check_persist_folder, check_repo, find_hidden, find_hidden_with, find_org, find_repo,
    ignored_but_visible, nested_git, org_pattern_files, pattern_files, shown_as_committed,
};
use crate::secrets;
use crate::signals::{self, check_interrupted};
use crate::tasks;
use crate::template::{fill_text, model_vars, render};
use crate::ui;
use crate::{hex, API_PORT, GATEWAY_HOST, PROXY_PORT, RAW_REPO};
use std::collections::BTreeMap;
use std::fs;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::{Child, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// Removes everything a run created, however the run ends.
pub(crate) struct Cleanup {
    pub(crate) conn: String,
    pub(crate) run_name: String,
    pub(crate) log_path: PathBuf,
    pub(crate) gateway: Option<Child>,
    pub(crate) github: Option<github::Access>,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        // First: this also lets go of the gateway's stdin.
        drop(self.github.take());
        if let Some(mut gateway) = self.gateway.take() {
            drop(gateway.stdin.take()); // the gateway exits when its stdin closes
            let started = Instant::now();
            while matches!(gateway.try_wait(), Ok(None)) && started.elapsed() < Duration::from_secs(10) {
                std::thread::sleep(Duration::from_millis(50));
            }
            // Best effort: its container is removed by name just below.
            let _ = gateway.kill();
            let _ = gateway.wait();
        }
        for name in [self.run_name.clone(), format!("{}-gw", self.run_name)] {
            quiet(podman(&self.conn).args(["rm", "-f", &name]));
        }
        for suffix in ["net", "out"] {
            quiet(podman(&self.conn).args(["network", "rm", "-f", &format!("{}-{suffix}", self.run_name)]));
        }
        // The last two exist only for `--scratch` without --persist.
        for suffix in ["files", "scratch", "history"] {
            quiet(podman(&self.conn).args(["volume", "rm", "-f", &format!("{}-{suffix}", self.run_name)]));
        }
        let log = fs::read_to_string(&self.log_path).unwrap_or_default();
        let denied = log.lines().filter(|line| line.starts_with("DENY ")).count();
        if denied > 0 {
            eprintln!(
                "playpen: the gateway refused {denied} request(s); see {}",
                self.log_path.display()
            );
        }
    }
}

/// Where the agent works.
enum Workspace<'a> {
    /// An empty volume, removed when the run ends.
    Scratch,
    /// A --persist folder.
    Folder(&'a Path),
    Repo(&'a Path),
    /// An --org folder, and the repos in it the agent gets.
    Org(&'a Path, &'a [String]),
}

/// What the summary at the start of a run says.
struct Summary<'a> {
    what: &'a str,
    provider: &'a str,
    model: &'a str,
    /// What the harness is told the context window is, if anything.
    context: Option<ContextWindow>,
    workspace: Workspace<'a>,
    cloud: bool,
    internet: bool,
    github: Option<&'a str>,
    /// With `--images`: the image server's name, and why it is not up, if it
    /// is not.
    images: Option<(&'a str, Option<&'a str>)>,
    packages: &'a [String],
    tools: &'a [String],
    hidden: &'a [secrets::Hidden],
    notes: &'a [String],
    /// Secret-looking files shown read-only, as they are committed.
    shown: usize,
    /// Gitignored files and folders the agent can still see.
    visible: usize,
}

/// Up to four names, and how many more there are.
fn some_of(names: &[String]) -> String {
    let mut text = names.iter().take(4).cloned().collect::<Vec<_>>().join(", ");
    if names.len() > 4 {
        text.push_str(&format!(" and {} more", names.len() - 4));
    }
    text
}

/// A number with commas between thousands: 65,536.
fn thousands(number: u64) -> String {
    let digits = number.to_string();
    let mut text = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

/// The context window and where it came from. Risky when the config
/// overrides a server that says otherwise, or when nothing says what a local
/// server's is: the harness's own guess may be more than it has.
fn context_row(provider: &str, context: Option<ContextWindow>, cloud: bool) -> ui::Row {
    let Some(context) = context else {
        let set = format!("set it with `pen config {provider}.context_window <tokens>`");
        return match cloud {
            true => ui::Row::new("Context", format!("the harness's default; {set}")),
            false => ui::Row::risky("Context", format!("unknown, so the harness's default; {set}")),
        };
    };
    let tokens = thousands(context.tokens);
    let from = match context.source {
        ContextSource::Server => format!("the {provider} server"),
        ContextSource::Config => format!("config: {provider}.context_window"),
        ContextSource::Default => "providers.toml".to_string(),
    };
    match context.server_differs {
        Some(server) => ui::Row::risky(
            "Context",
            format!(
                "{tokens} tokens (from {from}; the server runs with {})",
                thousands(server)
            ),
        ),
        None => ui::Row::new("Context", format!("{tokens} tokens (from {from})")),
    }
}

/// A run's settings, a line each. The risky ones are the ones [`warnings`]
/// warns about.
fn summary_rows(run: &Summary) -> Vec<ui::Row> {
    use ui::Row;
    let mut rows = vec![
        Row::new("Harness", run.what),
        Row::new("Model", format!("{} / {}", run.provider, run.model)),
        context_row(run.provider, run.context, run.cloud),
    ];
    rows.extend(match run.workspace {
        Workspace::Scratch => [
            Row::new("Workspace", "empty scratch space"),
            Row::risky("Persistence", "NONE: the work is lost when the run ends"),
        ],
        Workspace::Folder(folder) => [
            Row::new("Workspace", folder.display().to_string()),
            Row::safe("Persistence", "kept, in that folder"),
        ],
        Workspace::Repo(root) => [
            Row::new("Workspace", root.display().to_string()),
            Row::safe("Persistence", "kept, in the repo"),
        ],
        Workspace::Org(root, repos) => [
            Row::new("Workspace", format!("{} (repos: {})", root.display(), repos.join(", "))),
            Row::safe("Persistence", "kept, in the repos"),
        ],
    });
    let image_server = run.images.map(|(name, _)| name);
    rows.push(match (run.internet, run.cloud, image_server) {
        (true, _, None) => Row::risky("Network", "INTERNET: the public internet"),
        (true, _, Some(images)) => Row::risky(
            "Network",
            format!("INTERNET: the public internet, and {images} on this Mac"),
        ),
        (false, true, None) => Row::safe("Network", format!("the {} API only", run.provider)),
        (false, true, Some(images)) => Row::safe(
            "Network",
            format!("the {} API and {images} on this Mac only", run.provider),
        ),
        (false, false, None) => Row::safe("Network", format!("OFFLINE: {} on this Mac only", run.provider)),
        (false, false, Some(images)) => Row::safe(
            "Network",
            format!("OFFLINE: {} and {images} on this Mac only", run.provider),
        ),
    });
    rows.push(match run.github {
        Some(repo) => Row::risky("GitHub", format!("ON: can push to {repo}")),
        None => Row::safe("GitHub", "off"),
    });
    match run.images {
        Some((name, None)) => rows.push(Row::new("Images", format!("{name} on this Mac, with `pen-image`"))),
        Some((_, Some(down))) => {
            let lines: Vec<&str> = down.lines().map(str::trim).collect();
            rows.push(Row::risky("Images", lines.join("\n")));
        }
        None => {}
    }
    if !run.packages.is_empty() {
        rows.push(Row::new("Packages", run.packages.join(", ")));
    }
    if !run.tools.is_empty() {
        rows.push(Row::new("Tools", run.tools.join(", ")));
    }
    let mut hidden = if run.hidden.is_empty() {
        "no secret files found".to_string()
    } else {
        let names: Vec<String> = run
            .hidden
            .iter()
            .map(|h| format!("{}{}", h.rel, if h.is_dir { "/" } else { "" }))
            .collect();
        format!("{}: {} (see `pen hidden`)", names.len(), some_of(&names))
    };
    for note in run.notes {
        hidden.push_str(&format!("\n{note}"));
    }
    rows.push(Row::new("Hidden", hidden));
    if run.shown > 0 {
        rows.push(Row::new(
            "Read-only",
            format!("{} committed, unchanged secret files (see `pen hidden`)", run.shown),
        ));
    }
    if run.visible > 0 {
        rows.push(Row::new(
            "Gitignored",
            format!(
                "{} still visible to the agent; hide secrets with `pen hide` (see `pen hidden`)",
                run.visible
            ),
        ));
    }
    rows
}

/// What the user must not miss about this run, shown last before the agent
/// starts. `scratch_only` is a run whose files live only in a volume removed
/// when it ends; `github` the repo a --github token is for.
fn warnings(scratch_only: bool, internet: bool, github: Option<&str>) -> Vec<String> {
    let mut warnings = Vec::new();
    if scratch_only {
        warnings.push(
            "your work will be lost when this session ends.\n\
             The scratch space is removed with the sandbox; use --persist (this folder)\n\
             or --persist=FOLDER to keep it."
                .to_string(),
        );
    }
    if internet {
        warnings.push(
            "--internet is on for this run.\n\
             The agent can reach the public internet, so anything it can read in\n\
             this repo can be sent out, and anything it downloads can run here.\n\
             Your local network, Tailscale devices and this Mac's other ports\n\
             stay blocked."
                .to_string(),
        );
    }
    if let Some(repo) = github {
        warnings.push(format!(
            "--github is on for this run.\n\
             The agent can commit here and, with a token for {repo} only, push and do\n\
             whatever the GitHub App may: merge pull requests, change branches, and so on.\n\
             It can reach github.com, so anything it can read in this repo can be sent\n\
             there, and it can read anything public there."
        ));
    }
    warnings
}

/// Whether a rebase is under way in the repo.
fn rebasing(root: &Path) -> bool {
    ["rebase-merge", "rebase-apply"]
        .iter()
        .any(|name| root.join(".git").join(name).symlink_metadata().is_ok())
}

/// git settings for a --github run, given through the environment: use the
/// run's token for github.com over HTTPS, whatever form the remote has, and
/// commit as the user, unsigned (there is no signing key in the sandbox).
fn git_env(identity: &[(String, String)]) -> BTreeMap<String, String> {
    let mut settings = vec![
        (
            "credential.https://github.com.helper",
            "/playpen/file-fence git-credential",
        ),
        ("url.https://github.com/.insteadOf", "git@github.com:"),
        ("url.https://github.com/.insteadOf", "ssh://git@github.com/"),
        ("commit.gpgsign", "false"),
        ("tag.gpgsign", "false"),
    ];
    settings.extend(identity.iter().map(|(name, value)| (name.as_str(), value.as_str())));
    let mut env = BTreeMap::from([("GIT_CONFIG_COUNT".to_string(), settings.len().to_string())]);
    for (index, (name, value)) in settings.iter().enumerate() {
        env.insert(format!("GIT_CONFIG_KEY_{index}"), name.to_string());
        env.insert(format!("GIT_CONFIG_VALUE_{index}"), value.to_string());
    }
    env
}

/// A name for this run's containers, networks and volume: `playpen-<pid>-<6 hex>`.
fn new_run_name() -> Res<String> {
    let mut noise = [0u8; 3];
    fs::File::open("/dev/urandom")
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut noise))
        .map_err(|e| fail!("Cannot read /dev/urandom: {e}"))?;
    Ok(format!("playpen-{}-{}", std::process::id(), hex(&noise)))
}

/// Keep only the 20 newest gateway logs.
fn prune_logs(logs: &Path) {
    let mut old_logs: Vec<_> = fs::read_dir(logs)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    old_logs.sort();
    for (_, path) in old_logs.iter().rev().skip(20) {
        // A log that cannot be removed is tried again next run.
        let _ = fs::remove_file(path);
    }
}

/// The agent's environment: the harness's own, the terminal type, and the
/// proxy settings when the gateway's proxy is on.
fn agent_env(harness_env: &BTreeMap<String, String>, proxied: bool) -> BTreeMap<String, String> {
    let mut env = harness_env.clone();
    for name in ["TERM", "COLORTERM"] {
        if let Some(value) = std::env::var(name).ok().filter(|v| !v.is_empty()) {
            env.insert(name.to_string(), value);
        }
    }
    if proxied {
        let proxy = format!("http://{GATEWAY_HOST}:{PROXY_PORT}");
        for name in ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"] {
            env.insert(name.to_string(), proxy.clone());
        }
        for name in ["NO_PROXY", "no_proxy"] {
            env.insert(name.to_string(), GATEWAY_HOST.to_string());
        }
        env.insert("NODE_USE_ENV_PROXY".to_string(), "1".to_string());
    }
    env
}

/// Create the run's two networks. The agent's only network (`net`) has no
/// route out; the gateway bridges it to `out`.
fn create_networks(conn: &str, net: &str, out: &str) -> Res<()> {
    for args in [vec!["--internal", "--disable-dns", net], vec![out]] {
        let made = podman(conn)
            .args(["network", "create"])
            .args(&args)
            .stdout(Stdio::null())
            .output()
            .map_err(|e| fail!("podman: {e}"))?;
        if !made.status.success() {
            return Err(fail!(
                "Could not create the sandbox network: {}",
                String::from_utf8_lossy(&made.stderr).trim()
            ));
        }
    }
    Ok(())
}

/// Wait for the agent to exit. On a signal, stop the container: the program
/// in it may ignore signals.
fn wait_for_agent(agent: &mut Child, conn: &str, run_name: &str) -> Option<ExitStatus> {
    let mut stopping = false;
    loop {
        match agent.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) => {}
            Err(_) => return None,
        }
        if !stopping && signals::received() {
            stopping = true;
            quiet(podman(conn).args(["stop", "-t", "5", run_name]));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// With `-v`: how loading the model went, as far as it has got by the time
/// the agent starts. Nothing is said after: the agent has the screen then.
fn warm_up_text(model: &str, outcome: Option<crate::providers::WarmUp>) -> String {
    match outcome {
        None => format!("{model} is still loading."),
        Some(Ok(Some(took))) => format!("{model} is loaded ({}s).", took.as_secs()),
        Some(Ok(None)) => format!("{model} was loaded already."),
        Some(Err(why)) => format!("{model} could not be loaded ahead: {why}"),
    }
}

/// Warn about `.git` folders that appeared during the run.
fn warn_planted(planted: &[String]) {
    if planted.is_empty() {
        return;
    }
    ui::warn(&[format!(
        "new git folders appeared inside this repo during the run:\n{}\n\
         git obeys the config in such a folder, so running git there (even a shell\n\
         prompt that shows git status) can run commands on this Mac. Check or delete\n\
         them before going into those folders.",
        planted
            .iter()
            .map(|p| format!("    {p}"))
            .collect::<Vec<_>>()
            .join("\n")
    )]);
}

/// Run the harness (or a shell) in the sandbox. Returns its exit code.
pub(crate) fn run(opts: &Opts, conf: &Conf, providers: &Providers) -> Res<i32> {
    let harness_name = opts.harness.clone().unwrap_or_else(|| config::default_harness(conf));
    if !harness_names().contains(&harness_name) {
        return Err(fail!("Unknown harness '{harness_name}'."));
    }
    let provider_name = opts
        .provider
        .clone()
        .unwrap_or_else(|| config::default_provider(conf, providers, &harness_name));
    let provider = &providers.providers[&provider_name];
    if let Some(allowed) = provider
        .harnesses
        .as_ref()
        .filter(|allowed| !allowed.contains(&harness_name))
    {
        return Err(fail!("--{provider_name} only works with: {}.", allowed.join(", ")));
    }
    let conn = config::connection(conf);

    let cwd = real(&std::env::current_dir().map_err(|e| fail!("Cannot find the current folder: {e}"))?);
    // What the agent works on: a git repo, or with `--scratch` either the
    // --persist folder or a volume that is removed when the run ends.
    let on_volume = opts.scratch && opts.persist.is_none();
    if opts.org.is_some() && opts.scratch {
        return Err(fail!("--org and --scratch don't go together."));
    }
    // With --org: a folder of repos, all of them given to the agent at once.
    // Protected repos in it are kept out: hidden like secrets.
    let (org_folder, kept_out) = match &opts.org {
        Some(name) => {
            let (folder, kept_out) = find_org(name, conf, &cwd)?;
            (Some(folder), kept_out)
        }
        None => (None, Vec::new()),
    };
    let org_repos: Vec<String> = match &org_folder {
        Some(folder) => {
            let all = crate::repo::org_repos(folder)?;
            let kept: Vec<String> = all.into_iter().filter(|name| !kept_out.contains(name)).collect();
            if kept.is_empty() {
                return Err(fail!("--org: every repo in {} is protected.", folder.display()));
            }
            kept
        }
        None => Vec::new(),
    };
    let root = match &opts.persist {
        Some(folder) => {
            let folder = real(&cwd.join(expand(folder)));
            if !folder.is_dir() {
                return Err(fail!("--persist: {} is not an existing folder.", folder.display()));
            }
            check_persist_folder(&folder, &real(&home()))?;
            check_guarded(&folder, conf)?;
            folder
        }
        // Only a name here, for the hide patterns.
        None if opts.scratch => PathBuf::from("/playpen-scratch"),
        None => match org_folder {
            Some(folder) => folder,
            None => {
                let root = find_repo(conf)?;
                check_repo(&root, conf)?;
                root
            }
        },
    };
    // The repos git works in: the one at the root, or those of --org.
    let git_dirs: Vec<PathBuf> = if org_repos.is_empty() {
        vec![root.clone()]
    } else {
        org_repos.iter().map(|name| root.join(name)).collect()
    };
    if opts.github && opts.scratch {
        return Err(fail!("--github needs a git repo; --scratch has none."));
    }
    let harness = load_harness(&harness_name)?;
    // A volume can't be looked through from here; the fence still hides by name.
    let (mut hidden, notes, patterns) = if on_volume {
        let patterns = secrets::rules_text(&pattern_files(&root)).map_err(|e| fail!("Refusing to start: {e}"))?;
        (Vec::new(), Vec::new(), patterns)
    } else if org_repos.is_empty() {
        find_hidden(&root)?
    } else {
        find_hidden_with(&root, &org_pattern_files(&root, &org_repos))?
    };
    // Hidden files that git already holds as they are stay visible.
    let shown = if opts.scratch {
        Vec::new()
    } else if org_repos.is_empty() {
        shown_as_committed(&root, &[String::new()], &kept_out, &mut hidden)
    } else {
        shown_as_committed(&root, &org_repos, &kept_out, &mut hidden)
    };
    for rel in &kept_out {
        hidden.retain(|h| h.rel != *rel && !h.rel.starts_with(&format!("{rel}/")));
        hidden.push(secrets::Hidden {
            rel: rel.clone(),
            is_dir: true,
            why: "protected: not given to the agent".to_string(),
        });
    }
    let own_git = |rel: &str| {
        let inner = org_repos
            .iter()
            .find_map(|name| rel.strip_prefix(name.as_str())?.strip_prefix('/'))
            .unwrap_or(rel);
        inner == ".git" || inner.starts_with(".git/")
    };
    if let Some(bad) = hidden.iter().find(|h| own_git(&h.rel)) {
        return Err(fail!(
            "Refusing to start: {} ({}) is inside .git, which can't be hidden.",
            bad.rel,
            bad.why
        ));
    }
    let nested_before = if on_volume {
        Default::default()
    } else {
        nested_git(&root)
    };

    let packages = config::packages(conf, &harness_name)?;
    let tools = config::run_tools(conf, &opts.groups)?;
    let asked = opts
        .model
        .clone()
        .or_else(|| conf.get(&format!("{provider_name}.model")).cloned());
    // Read now to ask for the model list with; it only lives in memory.
    let key = if provider.cloud {
        Some(read_key(&provider_name, conf)?)
    } else {
        None
    };
    let (model, models) = if opts.shell {
        // No harness to choose a model for, so the server need not be up.
        let model = asked
            .or_else(|| provider.default_model.clone())
            .unwrap_or_else(|| "any".to_string());
        (model.clone(), vec![model])
    } else {
        let listed = list_models(provider, key.as_deref());
        if listed.is_empty() && asked.is_none() && provider.default_model.is_none() {
            check_health(provider)?;
        }
        choose_model(&provider_name, provider, asked, listed)?
    };
    // Asked before the warm-up starts, so the server is not busy loading.
    let server_window = if opts.shell {
        None
    } else {
        server_context_window(provider, &model)
    };
    let context = context_window(
        server_window,
        config::context_window(conf, &provider_name)?,
        provider.context_window,
    );
    // Loads while the images, the gateway and the container get ready.
    let warming = if opts.shell {
        None
    } else {
        start_warm_up(provider, &model)
    };
    let what = if opts.shell { "shell" } else { harness_name.as_str() };
    // Before the summary, so it can say which repo a token is for.
    let github_app = if opts.github {
        Some(github::App::load(conf, &git_dirs)?)
    } else {
        None
    };
    let github_repo = github_app.as_ref().map(github::App::repo);
    let image_server = if opts.images {
        let server = providers.images.as_ref();
        Some(server.ok_or_else(|| fail!("--images: providers.toml has no [images] table."))?)
    } else {
        None
    };
    // Not a reason to stop: the agent can work without it, and the user can
    // start it later.
    let image_server_down = image_server.and_then(|server| server.down());
    let mut visible = Vec::new();
    if !on_volume {
        for dir in &git_dirs {
            // Paths as that repo sees them, then back to paths from the root.
            let prefix = dir.strip_prefix(&root).ok().and_then(Path::to_str).unwrap_or("");
            let within = |rel: &str| match prefix {
                "" => Some(rel.to_string()),
                _ => Some(rel.strip_prefix(prefix)?.strip_prefix('/')?.to_string()),
            };
            let inside: Vec<secrets::Hidden> = hidden
                .iter()
                .filter_map(|h| {
                    Some(secrets::Hidden {
                        rel: within(&h.rel)?,
                        ..h.clone()
                    })
                })
                .collect();
            visible.extend(ignored_but_visible(dir, &inside).into_iter().map(|entry| match prefix {
                "" => entry,
                _ => format!("{prefix}/{entry}"),
            }));
        }
    }
    let workspace = if on_volume {
        Workspace::Scratch
    } else if opts.scratch {
        Workspace::Folder(&root)
    } else if org_repos.is_empty() {
        Workspace::Repo(&root)
    } else {
        Workspace::Org(&root, &org_repos)
    };
    let mut rows = summary_rows(&Summary {
        what: if opts.shell { "shell (bash)" } else { what },
        provider: &provider_name,
        model: &model,
        context,
        workspace,
        cloud: provider.cloud,
        internet: opts.internet,
        github: github_repo.as_deref(),
        images: image_server.map(|server| (server.name.as_str(), image_server_down.as_deref())),
        packages: &packages,
        tools: &tools,
        hidden: &hidden,
        notes: &notes,
        shown: shown.len(),
        visible: visible.len(),
    });
    if ui::verbose() {
        if !opts.scratch {
            rows.push(ui::Row::new(
                "node_modules",
                format!("the sandbox's own, kept in the volume {}", deps_volume(&root)),
            ));
        }
        if tasks::available() {
            rows.push(ui::Row::new(
                "Tasks",
                "the agent can open more agents in Rex panes with `pen-task NAME [PROMPT]`",
            ));
        }
    }
    ui::summary(&format!("{what} · {provider_name} / {model}"), &rows);
    let rebasing_before = git_dirs.iter().any(|dir| rebasing(dir));

    let step = ui::Step::start("checking the Podman machine");
    check_machine(&conn)?;
    step.done();
    if !opts.shell {
        check_health(provider)?;
    }
    if opts.rebuild {
        rebuild_images(&conn, &[(harness_name.clone(), packages.clone())], &tools)?;
    }
    let images = ensure_images(&conn, &harness_name, &packages, &tools)?;

    let run_name = new_run_name()?;
    let logs = data_dir().join("logs");
    fs::create_dir_all(&logs).map_err(|e| fail!("Cannot create {}: {e}", logs.display()))?;
    prune_logs(&logs);
    let mut cleanup = Cleanup {
        conn: conn.clone(),
        run_name: run_name.clone(),
        log_path: logs.join(format!("{run_name}.log")),
        gateway: None,
        github: None,
    };

    // Harness config: written by the tool, mounted read-only.
    let vars = model_vars(
        &provider_name,
        providers,
        &model,
        &models,
        context.map(|c| c.tokens),
        &packages,
    );
    let command: Vec<String> = if opts.shell {
        vec!["bash".to_string()]
    } else {
        harness.command.iter().map(|arg| fill_text(arg, &vars)).collect()
    };
    if let Some(arg) = command.iter().find(|arg| arg.contains("{{")) {
        return Err(fail!("Harness {harness_name}: unknown placeholder in `command`: {arg}"));
    }
    let configs: Vec<String> = harness
        .config
        .iter()
        .map(|file| render(&harness_name, file, &provider_name, &vars))
        .collect::<Res<_>>()?;

    let mut env = agent_env(&harness.env, opts.internet || opts.github);
    if opts.github {
        env.extend(git_env(&github::identity(&git_dirs[0])));
    }
    if image_server.is_some() {
        // Where `pen-image` asks.
        env.insert(
            "PLAYPEN_IMAGES".to_string(),
            format!("http://{GATEWAY_HOST}:{API_PORT}/v1/images"),
        );
    }

    let mut gateway_config = serde_json::json!({
        "route": {
            "name": provider_name,
            "upstream": provider.upstream,
            "paths": provider.paths,
            "auth_header": provider.auth_header,
            "auth_format": provider.auth_format,
            "append": provider.append,
        },
        "key": key,
        "internet": opts.internet,
        "tasks": tasks::available(),
    });
    if let Some(server) = image_server {
        gateway_config["service"] = serde_json::json!({
            "name": server.name,
            "upstream": server.upstream,
            "paths": server.paths,
        });
    }
    drop(key);

    signals::watch();
    let step = ui::Step::start("starting the gateway");
    collect_garbage(&conn);
    check_interrupted()?;
    // From here a signal no longer ends this process, so the token made now
    // is always revoked.
    if let Some(app) = github_app {
        let (access, token) = github::Access::open(app)?;
        cleanup.github = Some(access);
        gateway_config["token"] = token.into();
        gateway_config["hosts"] = github::HOSTS.as_slice().into();
    }

    let net = format!("{run_name}-net");
    let out = format!("{run_name}-out");
    create_networks(&conn, &net, &out)?;
    // The gateway serves the agent's network only, not the outbound one.
    gateway_config["clients"] = network_range(&conn, &net)?.into();
    check_interrupted()?;
    let gateway_ip = start_gateway(
        &mut cleanup,
        &images.gateway,
        gateway_config.to_string(),
        tasks::available(),
    )?;
    drop(gateway_config);
    if let Some(access) = cleanup.github.as_mut() {
        let stdin = cleanup.gateway.as_mut().and_then(|gateway| gateway.stdin.take());
        access.keep_fresh(stdin.expect("the gateway was just started with its stdin piped"));
    }
    check_interrupted()?;
    step.done();

    // The agent container. All isolation is decided here.
    let files = format!("{run_name}-files");
    let start_in = if opts.scratch || opts.org.is_some() {
        ""
    } else {
        cwd.strip_prefix(&root).ok().and_then(Path::to_str).unwrap_or("")
    };
    // The repo is mounted under its own name, so the agent's path says which
    // project it is in.
    let folder = match root.file_name().and_then(|name| name.to_str()) {
        Some(name) if !opts.scratch && !name.chars().any(char::is_control) => format!("/workspace/{name}"),
        _ => "/workspace".to_string(),
    };
    let workspace_mount = if on_volume {
        volume_mount(&format!("{run_name}-scratch"), None, RAW_REPO, false)
    } else {
        mount(&root, RAW_REPO, false)
    };
    let fence_config = serde_json::json!({
        "patterns": patterns,
        "hidden": hidden.iter().map(|h| h.rel.as_str()).collect::<Vec<_>>(),
        "shown": shown.iter().map(|file| serde_json::json!({"path": file.rel, "sha256": file.sha256})).collect::<Vec<_>>(),
        "mount": folder,
        "swap": if opts.scratch { &[][..] } else { &secrets::SWAPPED[..] },
        "cwd": start_in,
        "git_work": opts.github,
        "git_roots": org_repos,
        "task_command": command,
    });
    let mut run_files = BTreeMap::from([("fence.json".to_string(), fence_config.to_string())]);
    for (index, content) in configs.iter().enumerate() {
        run_files.insert(format!("config-{index}"), content.clone());
    }
    if harness.instructions.is_some() {
        let facts = briefing::Facts {
            repo: (!opts.scratch).then(|| root.file_name().and_then(|name| name.to_str()).unwrap_or("")),
            persisted: (opts.scratch && opts.persist.is_some())
                .then(|| root.file_name().and_then(|name| name.to_str()).unwrap_or("")),
            repos: &org_repos,
            folder: &folder,
            internet: opts.internet,
            github: github_repo.as_deref(),
            images: image_server.is_some(),
            tasks: tasks::available(),
            tools: &tools,
        };
        run_files.insert("instructions".to_string(), briefing::text(&facts));
    }
    let step = ui::Step::start(format!("preparing the {what} container"));
    fill_run_volume(&conn, &files, &images.fence, &run_files)?;
    check_interrupted()?;
    step.done();
    let mut cmd = podman(&conn);
    cmd.args(["run", "--rm", "-i"]);
    if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
        cmd.arg("-t");
    }
    cmd.args(["--name", &run_name])
        // The file fence is the container's first process. It needs these two
        // capabilities to mount itself under /workspace, and starts the harness
        // with none, for good. Hiding files and keeping .git read-only is its job.
        .args(["--cap-drop=all", "--cap-add=SYS_ADMIN,SETPCAP", "--device", "/dev/fuse"])
        .args(["--security-opt=no-new-privileges", "--http-proxy=false"])
        .args(["--network", &net])
        // No search domains copied from the host: they can name the user's network.
        .arg("--dns-search=.")
        .args(["--add-host", &format!("{GATEWAY_HOST}:{gateway_ip}")])
        .args(["--workdir", "/"])
        .args(["--mount", &format!("type=image,src={},dst=/playpen", images.fence)])
        .args([
            "--mount",
            &volume_mount(&files, Some("fence.json"), "/playpen.json", true),
        ])
        .args(["--mount", &workspace_mount])
        .args(["--entrypoint", "/playpen/file-fence"]);
    if !opts.scratch {
        // The repo's Linux node_modules, kept between runs: see the fence's `swap`.
        cmd.args([
            "--mount",
            &volume_mount(&deps_volume(&root), None, "/playpen-swap", false),
        ]);
    }
    let history = if on_volume {
        format!("{run_name}-history")
    } else {
        history_volume(&harness_name, &root)
    };
    cmd.args(["--mount", &volume_mount(&history, None, &harness.history, false)]);
    for (index, file) in harness.config.iter().enumerate() {
        cmd.args([
            "--mount",
            &volume_mount(&files, Some(&format!("config-{index}")), &file.path, true),
        ]);
    }
    if let Some(path) = &harness.instructions {
        cmd.args(["--mount", &volume_mount(&files, Some("instructions"), path, true)]);
    }
    for (name, value) in &env {
        cmd.args(["--env", &format!("{name}={value}")]);
    }
    cmd.arg(&images.agent).args(["run", "/playpen.json", "--"]);
    cmd.args(&command).args(&opts.passthrough);

    if ui::verbose() {
        if let Some(warming) = &warming {
            eprintln!("playpen: {}", warm_up_text(&model, warming.try_recv().ok()));
        }
    }
    // Last, so nothing else pushes them off the screen.
    ui::warn(&warnings(on_volume, opts.internet, github_repo.as_deref()));
    let mut agent = cmd.spawn().map_err(|e| fail!("Could not start the container: {e}"))?;
    let status = wait_for_agent(&mut agent, &conn, &run_name);
    drop(cleanup);
    let after = if on_volume {
        Default::default()
    } else {
        nested_git(&root)
    };
    let planted: Vec<String> = after.difference(&nested_before).cloned().collect();
    warn_planted(&planted);
    if opts.github && !rebasing_before && git_dirs.iter().any(|dir| rebasing(dir)) {
        ui::warn(&["the agent left a rebase unfinished in this repo.\n\
             A rebase can hold commands that `git rebase --continue` would run on this\n\
             Mac. Use `git rebase --abort` unless you have read its todo list."
            .to_string()]);
    }
    let code = status.and_then(|s| s.code()).unwrap_or(130);
    // An agent that dies leaves no message of its own.
    match code {
        0 | 130 => {}
        137 => eprintln!(
            "playpen: the agent was killed (exit 137). This is usually the Podman machine running out of memory; \
             give it more with `podman machine set --memory <MiB> {conn}` while it is stopped."
        ),
        code => eprintln!("playpen: the agent exited with status {code}."),
    }
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::{summary_rows, warnings, Summary, Workspace};
    use crate::providers::{ContextSource, ContextWindow};
    use crate::secrets::Hidden;
    use crate::ui::Tone;
    use std::path::Path;

    fn summary(workspace: Workspace) -> Summary {
        Summary {
            what: "pi",
            provider: "llamacpp",
            model: "m",
            context: Some(ContextWindow {
                tokens: 32768,
                source: ContextSource::Default,
                server_differs: None,
            }),
            workspace,
            cloud: false,
            internet: false,
            github: None,
            images: None,
            packages: &[],
            tools: &[],
            hidden: &[],
            notes: &[],
            shown: 0,
            visible: 0,
        }
    }

    /// Each row as `label: value`, with `+` after the label of a safe one
    /// and `!` after a risky one.
    fn lines(run: &Summary) -> Vec<String> {
        summary_rows(run)
            .iter()
            .map(|row| {
                let mark = match row.tone {
                    Tone::Plain => "",
                    Tone::Safe => "+",
                    Tone::Risky => "!",
                };
                format!("{}{mark}: {}", row.label, row.value)
            })
            .collect()
    }

    #[test]
    fn the_summary_marks_what_the_warnings_are_about() {
        let repo = lines(&summary(Workspace::Repo(Path::new("/r"))));
        assert_eq!(
            repo,
            [
                "Harness: pi",
                "Model: llamacpp / m",
                "Context: 32,768 tokens (from providers.toml)",
                "Workspace: /r",
                "Persistence+: kept, in the repo",
                "Network+: OFFLINE: llamacpp on this Mac only",
                "GitHub+: off",
                "Hidden: no secret files found",
            ]
        );
        let scratch = lines(&summary(Workspace::Scratch));
        assert!(scratch.contains(&"Persistence!: NONE: the work is lost when the run ends".to_string()));
        assert!(lines(&summary(Workspace::Folder(Path::new("/n"))))
            .contains(&"Persistence+: kept, in that folder".to_string()));
        let risky = lines(&Summary {
            internet: true,
            github: Some("o/r"),
            ..summary(Workspace::Repo(Path::new("/r")))
        });
        assert!(
            risky.contains(&"Network!: INTERNET: the public internet".to_string()),
            "{risky:?}"
        );
        assert!(risky.contains(&"GitHub!: ON: can push to o/r".to_string()), "{risky:?}");
        let cloud = lines(&Summary {
            cloud: true,
            ..summary(Workspace::Org(Path::new("/o"), &["a".to_string(), "b".to_string()]))
        });
        assert!(cloud.contains(&"Workspace: /o (repos: a, b)".to_string()), "{cloud:?}");
        assert!(
            cloud.contains(&"Network+: the llamacpp API only".to_string()),
            "{cloud:?}"
        );
    }

    #[test]
    fn the_summary_says_where_the_context_window_came_from() {
        let context = |tokens, source, server_differs| {
            lines(&Summary {
                context: Some(ContextWindow {
                    tokens,
                    source,
                    server_differs,
                }),
                ..summary(Workspace::Repo(Path::new("/r")))
            })[2]
                .clone()
        };
        assert_eq!(
            context(65536, ContextSource::Server, None),
            "Context: 65,536 tokens (from the llamacpp server)"
        );
        assert_eq!(
            context(1_048_576, ContextSource::Config, None),
            "Context: 1,048,576 tokens (from config: llamacpp.context_window)"
        );
        // The harness would be told about more, or less, than the server has.
        assert_eq!(
            context(16384, ContextSource::Config, Some(65536)),
            "Context!: 16,384 tokens (from config: llamacpp.context_window; the server runs with 65,536)"
        );
    }

    #[test]
    fn the_summary_names_the_image_server_and_says_when_it_is_down() {
        let with = |images, cloud, internet| {
            lines(&Summary {
                images: Some(images),
                cloud,
                internet,
                ..summary(Workspace::Repo(Path::new("/r")))
            })
        };
        let up = with(("sd-server", None), false, false);
        assert!(
            up.contains(&"Network+: OFFLINE: llamacpp and sd-server on this Mac only".to_string()),
            "{up:?}"
        );
        assert!(
            up.contains(&"Images: sd-server on this Mac, with `pen-image`".to_string()),
            "{up:?}"
        );
        let down = with(
            ("sd-server", Some("sd-server isn't running.\n  Start it.")),
            true,
            false,
        );
        assert!(
            down.contains(&"Network+: the llamacpp API and sd-server on this Mac only".to_string()),
            "{down:?}"
        );
        assert!(
            down.contains(&"Images!: sd-server isn't running.\nStart it.".to_string()),
            "{down:?}"
        );
        let internet = with(("sd-server", None), false, true);
        assert!(
            internet.contains(&"Network!: INTERNET: the public internet, and sd-server on this Mac".to_string()),
            "{internet:?}"
        );
        let none = lines(&summary(Workspace::Repo(Path::new("/r"))));
        assert!(!none.iter().any(|row| row.contains("sd-server")), "{none:?}");
    }

    #[test]
    fn an_unknown_context_window_says_how_to_set_it() {
        let unknown = |cloud| {
            lines(&Summary {
                context: None,
                cloud,
                ..summary(Workspace::Repo(Path::new("/r")))
            })[2]
                .clone()
        };
        // A local server's window is set by how it was started: the
        // harness's own guess may be more than it has.
        assert_eq!(
            unknown(false),
            "Context!: unknown, so the harness's default; set it with `pen config llamacpp.context_window <tokens>`"
        );
        assert_eq!(
            unknown(true),
            "Context: the harness's default; set it with `pen config llamacpp.context_window <tokens>`"
        );
    }

    #[test]
    fn the_summary_names_a_few_hidden_files_and_counts_the_rest() {
        let hidden: Vec<Hidden> = ["a", "b", "c", "d", "e"]
            .map(|rel| Hidden {
                rel: rel.to_string(),
                is_dir: rel == "e",
                why: String::new(),
            })
            .to_vec();
        let notes = ["x -> outside the repo, not mounted".to_string()];
        let rows = lines(&Summary {
            hidden: &hidden,
            notes: &notes,
            shown: 2,
            visible: 3,
            ..summary(Workspace::Repo(Path::new("/r")))
        });
        assert!(
            rows.contains(
                &"Hidden: 5: a, b, c, d and 1 more (see `pen hidden`)\nx -> outside the repo, not mounted".to_string()
            ),
            "{rows:?}"
        );
        assert!(rows.iter().any(|row| row.starts_with("Read-only: 2 ")), "{rows:?}");
        assert!(
            rows.iter().any(|row| row.starts_with("Gitignored: 3 still visible")),
            "{rows:?}"
        );
    }

    #[test]
    fn only_a_scratch_space_that_is_not_kept_warns_of_lost_work() {
        let lost = |all: Vec<String>| {
            all.iter()
                .any(|w| w.contains("will be lost") && w.contains("--persist=FOLDER"))
        };
        assert!(lost(warnings(true, false, None)));
        // A repo, or a --persist folder: the files are on this Mac.
        assert!(warnings(false, false, None).is_empty());
        let both = warnings(true, true, Some("o/r"));
        assert_eq!(both.len(), 3);
        assert!(both[1].starts_with("--internet") && both[2].contains("token for o/r only"));
    }
}
