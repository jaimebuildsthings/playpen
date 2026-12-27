//! What `pen` asks of Podman, checked with a stand-in `podman` that only
//! writes down how it was called. No container is started, so this shows what
//! a run is given, not that Podman enforces it: `container.rs` does that.

use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const PEN: &str = env!("CARGO_BIN_EXE_pen");
const KEY: &str = "sk-or-FAKE-KEY-31337";

/// Each call leaves `<n>.args` (one argument per line), and `<n>.stdin` when
/// it was sent something. `FAIL` names the step that goes wrong.
const PODMAN: &str = r#"#!/bin/sh
shift 2 # --connection NAME
n=1
while ! mkdir "$CALLS/$n" 2>/dev/null; do n=$((n + 1)); done
printf '%s\n' "$@" > "$CALLS/$n.args"
env > "$CALLS/$n.env"
case "$1 $2" in
  "network create") [ "$FAIL" = network ] && { echo "no network" >&2; exit 1; }; exit 0 ;;
  "network inspect") echo '[{"subnets":[{"subnet":"fd00::/64"},{"subnet":"10.89.7.0/24"}]}]'; exit 0 ;;
  "ps -a" | "network ls" | "volume ls") cat "$CALLS/leftovers" 2>/dev/null; exit 0 ;;
esac
case "$1" in
  info) [ "$FAIL" = machine ] && { echo "cannot connect" >&2; exit 125; }; exit 0 ;;
  build) echo "STEP 1/2: FROM noise"; echo "noise on stderr" >&2; [ "$FAIL" = build ] && exit 1; exit 0 ;;
  image) [ "$FAIL" = build ] || [ -n "$NO_IMAGES" ] && exit 1; exit 0 ;;
  inspect) echo 10.89.7.2; exit 0 ;;
  run) ;;
  *) exit 0 ;;
esac
case "$*" in
  *" fill") cat > "$CALLS/$n.stdin"; [ "$FAIL" = fill ] && exit 1; exit 0 ;;
  *-gw\ *)
    head -n 1 > "$CALLS/$n.stdin"
    [ "$FAIL" = gateway ] && exit 1
    echo ready
    cat > /dev/null
    exit 0 ;;
esac
[ -n "$AGENT" ] && eval "$AGENT"
exit 0
"#;

struct Bench {
    base: PathBuf,
    repo: PathBuf,
    config: PathBuf,
    data: PathBuf,
    calls: PathBuf,
}

impl Bench {
    fn new(name: &str) -> Bench {
        let base = std::env::temp_dir().join(format!("playpen-launch-{}-{name}", std::process::id()));
        fs::create_dir_all(&base).unwrap();
        let base = fs::canonicalize(base).unwrap();
        let bench = Bench {
            repo: base.join("site"),
            config: base.join("config"),
            data: base.join("data"),
            calls: base.join("calls"),
            base,
        };
        for dir in [&bench.repo, &bench.config, &bench.calls, &bench.base.join("bin")] {
            fs::create_dir_all(dir).unwrap();
        }
        bench.set_config("openrouter.key = op://test/fake/key\n");
        bench.program("podman", PODMAN);
        bench.program("op", &format!("#!/bin/sh\nprintf '%s' '{KEY}'\n"));
        git_init(&bench.repo);
        bench
    }

    fn set_config(&self, extra: &str) {
        fs::write(
            self.config.join("config"),
            format!("root = {}\n{extra}", self.base.display()),
        )
        .unwrap();
    }

    fn program(&self, name: &str, text: &str) {
        let path = self.base.join("bin").join(name);
        fs::write(&path, text).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(PEN);
        let path = format!("{}:{}", self.base.join("bin").display(), std::env::var("PATH").unwrap());
        cmd.args(args)
            .current_dir(&self.repo)
            .env("PATH", path)
            .env("CALLS", &self.calls)
            .env("PLAYPEN_CONFIG_DIR", &self.config)
            .env("PLAYPEN_DATA_DIR", &self.data)
            .env_remove("REX_BLOCK")
            .stdin(Stdio::null());
        cmd
    }

    fn pen(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    /// Every call so far: its arguments, and what it read from stdin.
    fn calls(&self) -> Vec<(Vec<String>, String)> {
        (1..)
            .map(|n| self.calls.join(format!("{n}.args")))
            .take_while(|path| path.exists())
            .map(|path| {
                let args = fs::read_to_string(&path).unwrap();
                let stdin = fs::read_to_string(path.with_extension("stdin")).unwrap_or_default();
                (args.lines().map(str::to_string).collect(), stdin)
            })
            .collect()
    }

    /// The calls that start the gateway, fill the run's volume, and start the agent.
    fn started(&self) -> (Option<Call>, Option<Call>, Option<Call>) {
        let (mut gateway, mut fill, mut agent) = (None, None, None);
        for (args, stdin) in self.calls() {
            if args[0] != "run" {
                continue;
            }
            let slot = if args.last().unwrap() == "fill" {
                &mut fill
            } else if args.iter().any(|arg| arg.ends_with("-gw")) {
                &mut gateway
            } else {
                &mut agent
            };
            assert!(slot.is_none(), "started twice: {args:?}");
            *slot = Some(Call { args, stdin });
        }
        (gateway, fill, agent)
    }

    fn assert_nothing_started(&self, out: &Output, message: &str) {
        assert_eq!(out.status.code(), Some(1), "{message}: {}", stderr(out));
        assert!(stderr(out).contains(message), "{message}: {}", stderr(out));
        assert!(self.started().2.is_none(), "{message}: the agent was started");
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        let _ = Command::new("chmod").args(["-R", "u+rwx"]).arg(&self.base).status();
        let _ = fs::remove_dir_all(&self.base);
    }
}

struct Call {
    args: Vec<String>,
    stdin: String,
}

impl Call {
    fn has(&self, arg: &str) -> bool {
        self.args.iter().any(|a| a == arg)
    }

    /// The values given to an option.
    fn values(&self, option: &str) -> Vec<&str> {
        self.args
            .windows(2)
            .filter(|pair| pair[0] == option)
            .map(|pair| pair[1].as_str())
            .collect()
    }

    fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.stdin).unwrap()
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).to_string()
}

fn git_init(dir: &Path) {
    let made = Command::new("git")
        .args(["init", "-q", "--template="])
        .arg(dir)
        .status()
        .unwrap();
    assert!(made.success());
}

/// Files below `dir` that hold `text`.
fn files_with(dir: &Path, text: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.file_type().unwrap().is_dir() {
            found.extend(files_with(&entry.path(), text));
        } else if String::from_utf8_lossy(&fs::read(entry.path()).unwrap()).contains(text) {
            found.push(entry.path());
        }
    }
    found
}

#[test]
fn the_agent_container_gets_the_isolation_and_nothing_more() {
    let bench = Bench::new("isolation");
    let out = bench
        .command(&["--openrouter", "--", "--continue"])
        .env("HOST_ONLY", "host-value-5150")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let (_, _, agent) = bench.started();
    let agent = agent.unwrap();
    let run = agent.values("--name")[0];

    for flag in [
        "--cap-drop=all",
        "--cap-add=SYS_ADMIN,SETPCAP",
        "--security-opt=no-new-privileges",
        "--http-proxy=false",
        // No search domains from the host, which can name the user's network.
        "--dns-search=.",
    ] {
        assert!(agent.has(flag), "{flag} is missing: {:?}", agent.args);
    }
    assert_eq!(agent.values("--entrypoint"), ["/playpen/file-fence"]);
    assert_eq!(agent.values("--device"), ["/dev/fuse"]);
    // Its only network is the internal one.
    assert_eq!(agent.values("--network"), [format!("{run}-net")]);
    // Every option is one of these, so nothing else can be let in unnoticed.
    let end = agent.args.iter().position(|arg| arg.starts_with("localhost/")).unwrap();
    for option in agent.args[1..end].iter().filter(|arg| arg.starts_with('-')) {
        let name = option.split('=').next().unwrap();
        assert!(
            [
                "--rm",
                "-i",
                "--name",
                "--cap-drop",
                "--cap-add",
                "--device",
                "--security-opt",
                "--http-proxy",
                "--network",
                "--add-host",
                "--dns-search",
                "--workdir",
                "--mount",
                "--entrypoint",
                "--env",
            ]
            .contains(&name),
            "unexpected option {option}"
        );
    }
    // From this machine it gets the repo, where only the fence looks.
    let mounts = agent.values("--mount");
    let binds: Vec<_> = mounts.iter().filter(|mount| mount.contains("type=bind")).collect();
    assert_eq!(
        binds,
        [&format!("type=bind,src={},dst=/playpen-raw", bench.repo.display())]
    );
    // Everything else is the run's own volume, read-only, or one kept for
    // this repo: the chat history, and its Linux node_modules for the fence.
    for mount in mounts.iter().filter(|mount| mount.starts_with("type=volume")) {
        let kept = mount.contains("src=playpen-history-pi-site-")
            || (mount.contains("src=playpen-deps-site-") && mount.ends_with(",dst=/playpen-swap"));
        assert_eq!(mount.ends_with(",ro"), !kept, "{mount}");
        assert!(kept || mount.contains(&format!("src={run}-files,")), "{mount}");
    }
    assert_eq!(
        mounts
            .iter()
            .filter(|mount| mount.contains("src=playpen-deps-"))
            .count(),
        1
    );
    assert!(!agent.args.iter().any(|arg| arg.contains("host-value-5150")));
    // Without --internet or --github there is no proxy to point at.
    assert!(!agent
        .values("--env")
        .iter()
        .any(|env| env.to_lowercase().contains("proxy")));
    // Arguments after `--` go to the harness, behind the fence's own.
    let command = &agent.args[end + 1..];
    assert_eq!(command[..4], ["run", "/playpen.json", "--", "pi"]);
    assert_eq!(command.last().unwrap(), "--continue");
}

#[test]
fn the_gateway_is_the_only_bridge_and_serves_one_provider() {
    let bench = Bench::new("gateway");
    let out = bench.pen(&["--openrouter"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let (gateway, _, agent) = bench.started();
    let gateway = gateway.unwrap();
    let agent = agent.unwrap();
    let run = agent.values("--name")[0];

    for flag in [
        "--cap-drop=all",
        "--security-opt=no-new-privileges",
        "--read-only",
        "--http-proxy=false",
    ] {
        assert!(gateway.has(flag), "{flag} is missing: {:?}", gateway.args);
    }
    assert!(gateway.values("--mount").is_empty());
    assert_eq!(gateway.values("--network"), [format!("{run}-net,{run}-out")]);
    let created: Vec<Vec<String>> = bench
        .calls()
        .into_iter()
        .map(|(args, _)| args)
        .filter(|args| args.starts_with(&["network".to_string(), "create".to_string()]))
        .map(|args| args[2..].to_vec())
        .collect();
    assert_eq!(
        created,
        [
            vec![
                "--internal".to_string(),
                "--disable-dns".to_string(),
                format!("{run}-net")
            ],
            vec![format!("{run}-out")],
        ]
    );
    let config = gateway.json();
    assert_eq!(config["route"]["upstream"], "https://openrouter.ai");
    assert_eq!(config["clients"], "10.89.7.0/24");
    assert_eq!(config["internet"], false);
    assert!(config.get("hosts").is_none() && config.get("token").is_none());
    assert!(agent
        .values("--add-host")
        .iter()
        .all(|host| *host == "gateway.playpen:10.89.7.2"));
}

#[test]
fn a_provider_key_reaches_only_the_gateways_stdin() {
    let bench = Bench::new("key");
    let out = bench.pen(&["--openrouter"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let (gateway, fill, _) = bench.started();
    assert_eq!(gateway.unwrap().json()["key"], KEY);
    assert!(!fill.unwrap().stdin.contains(KEY));
    // Not on a command line, in an environment, a log or the repo.
    for file in files_with(&bench.calls, KEY) {
        assert_eq!(file.extension().unwrap(), "stdin", "{}", file.display());
    }
    assert_eq!(files_with(&bench.calls, KEY).len(), 1);
    for dir in [&bench.data, &bench.repo, &bench.config] {
        assert_eq!(files_with(dir, KEY), [] as [PathBuf; 0]);
    }
    assert!(!stderr(&out).contains(KEY) && !String::from_utf8_lossy(&out.stdout).contains(KEY));
}

#[test]
fn the_image_server_is_reachable_only_when_asked_for() {
    let bench = Bench::new("images");
    // Whether sd-server is up on this Mac or not: it only changes the summary.
    let out = bench.pen(&["--openrouter", "--sdcpp"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let (gateway, fill, agent) = bench.started();
    let config = gateway.unwrap().json();
    // Its two API paths beside the provider, with no key of its own.
    assert_eq!(
        config["service"],
        serde_json::json!({
            "name": "sdcpp",
            "upstream": "http://host.containers.internal:8368",
            "paths": ["/v1/images/generations", "/v1/images/edits"],
            "host": "localhost:8368",
        })
    );
    assert_eq!(config["route"]["upstream"], "https://openrouter.ai");
    assert!(agent
        .unwrap()
        .values("--env")
        .contains(&"PLAYPEN_IMAGES=http://gateway.playpen:8080/v1/images"));
    assert!(fill.unwrap().stdin.contains("`pen-image -o FILE PROMPT`"));

    let bench = Bench::new("no-images");
    let out = bench.pen(&["--openrouter"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let (gateway, fill, agent) = bench.started();
    assert!(gateway.unwrap().json().get("service").is_none());
    assert!(!agent
        .unwrap()
        .values("--env")
        .iter()
        .any(|env| env.starts_with("PLAYPEN_IMAGES=")));
    assert!(!fill.unwrap().stdin.contains("pen-image"));
}

#[test]
fn internet_is_on_only_when_asked_for() {
    let bench = Bench::new("internet");
    let out = bench.pen(&["--openrouter", "--internet"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(stderr(&out).contains("WARNING: --internet"));
    let (gateway, _, agent) = bench.started();
    assert_eq!(gateway.unwrap().json()["internet"], true);
    let agent = agent.unwrap();
    // Even then the agent's own network has no way out.
    assert_eq!(
        agent.values("--network"),
        [format!("{}-net", agent.values("--name")[0])]
    );
    assert!(agent
        .values("--env")
        .contains(&"HTTPS_PROXY=http://gateway.playpen:3128"));
}

#[test]
fn the_fence_is_told_what_to_hide() {
    let bench = Bench::new("fence");
    for file in [".env", "sub/server.pem", "prod.tfvars", "readme.md"] {
        let path = bench.repo.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "FAKE-SECRET").unwrap();
    }
    let hide = bench.pen(&["hide", "*.tfvars"]);
    assert!(hide.status.success(), "{}", stderr(&hide));
    let out = bench.pen(&["--openrouter"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let files = bench.started().1.unwrap().json();
    let fence: serde_json::Value = serde_json::from_str(files["fence.json"].as_str().unwrap()).unwrap();
    assert_eq!(
        fence["hidden"],
        serde_json::json!([".env", "prod.tfvars", "sub/server.pem"])
    );
    let patterns = fence["patterns"].as_str().unwrap();
    assert!(
        patterns.contains("*.tfvars\n") && patterns.contains("secrets/\n"),
        "{patterns}"
    );
    assert_eq!(fence["mount"], "/workspace/site");
    assert_eq!(fence["git_work"], false);
}

#[test]
fn scratch_is_given_nothing_from_this_machine() {
    let bench = Bench::new("scratch");
    let out = bench.pen(&["--scratch", "--openrouter"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let agent = bench.started().2.unwrap();
    assert!(
        !agent.values("--mount").iter().any(|mount| mount.contains("type=bind")),
        "{:?}",
        agent.args
    );
}

#[test]
fn podman_build_output_shows_only_on_failure_or_with_verbose() {
    let bench = Bench::new("quiet");
    let out = bench.command(&["--openrouter"]).env("NO_IMAGES", "1").output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let quiet = stderr(&out);
    assert!(quiet.contains("building the gateway image"), "{quiet}");
    assert!(!quiet.contains("STEP 1/2") && !quiet.contains("noise"), "{quiet}");
    let out = bench
        .command(&["-v", "--openrouter"])
        .env("NO_IMAGES", "1")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(stderr(&out).contains("STEP 1/2") && stderr(&out).contains("noise on stderr"));
    let out = bench.command(&["--openrouter"]).env("FAIL", "build").output().unwrap();
    let failed = stderr(&out);
    assert!(
        failed.contains("STEP 1/2") && failed.contains("noise on stderr"),
        "{failed}"
    );
    assert!(
        failed.trim_end().ends_with("Building the gateway image failed."),
        "{failed}"
    );
}

#[test]
fn warnings_come_last_before_the_agent_starts() {
    let bench = Bench::new("warnings");
    let out = bench.pen(&["--scratch", "--openrouter", "--internet"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let text = stderr(&out);
    let lost = text.find("WARNING: your work will be lost").expect(&text);
    let internet = text.find("WARNING: --internet").expect(&text);
    let last_step = text.rfind("playpen: ").expect(&text);
    assert!(lost > last_step && internet > last_step, "{text}");
}

#[test]
fn a_failed_step_never_leads_to_an_agent() {
    for (step, message) in [
        ("machine", "isn't running or can't be reached"),
        ("build", "image failed"),
        ("network", "Could not create the sandbox network"),
        ("gateway", "gateway did not start"),
        ("fill", "could not prepare the run's files"),
    ] {
        let bench = Bench::new(&format!("fail-{step}"));
        let out = bench.command(&["--openrouter"]).env("FAIL", step).output().unwrap();
        bench.assert_nothing_started(&out, message);
    }
}

#[test]
fn a_key_that_cannot_be_read_stops_the_run() {
    let bench = Bench::new("nokey");
    for op in ["#!/bin/sh\nexit 1\n", "#!/bin/sh\nexit 0\n"] {
        bench.program("op", op);
        let out = bench.pen(&["--openrouter"]);
        bench.assert_nothing_started(&out, "Could not read the openrouter key");
    }
    bench.set_config("");
    let out = bench.pen(&["--openrouter"]);
    bench.assert_nothing_started(&out, "No 1Password reference for openrouter");
    assert!(bench.started().0.is_none());
}

#[test]
fn github_is_refused_without_one_clear_owner_and_a_real_key() {
    let bench = Bench::new("github");
    let origin = |repo: &Path, url: &str| {
        let set = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["config", "remote.origin.url", url])
            .status()
            .unwrap();
        assert!(set.success());
    };
    let args = ["--openrouter", "--github"];
    bench.assert_nothing_started(&bench.pen(&args), "--github needs a GitHub App");
    let app = "openrouter.key = op://test/fake/key\ngithub.app = Iv1.test\ngithub.key = op://test/fake/app\n";
    bench.set_config(app);
    bench.assert_nothing_started(&bench.pen(&args), "`origin` is not a github.com repo");
    origin(&bench.repo, "https://github.com.evil.example/me/site");
    bench.assert_nothing_started(&bench.pen(&args), "`origin` is not a github.com repo");
    // The stand-in `op` gives a key that is not an app's: it is not shown.
    origin(&bench.repo, "git@github.com:me/site.git");
    let out = bench.pen(&args);
    bench.assert_nothing_started(&out, "is not a GitHub App private key");
    assert!(!stderr(&out).contains(KEY));
    // A token covers one owner.
    for (repo, owner) in [("api", "me"), ("web", "them")] {
        let dir = bench.base.join("org").join(repo);
        fs::create_dir_all(&dir).unwrap();
        git_init(&dir);
        origin(&dir, &format!("git@github.com:{owner}/{repo}.git"));
    }
    let out = bench.pen(&["--org", "org", "--openrouter", "--github"]);
    bench.assert_nothing_started(&out, "more than one GitHub owner");
    assert!(bench.started().0.is_none());
}

#[test]
fn unsafe_repos_are_refused_before_podman_is_asked_anything() {
    let bench = Bench::new("refuse");
    let args = ["--openrouter"];
    // A secret that can't be hidden, because .git has to stay readable.
    fs::write(bench.repo.join(".git/deploy.pem"), "FAKE-SECRET").unwrap();
    bench.assert_nothing_started(&bench.pen(&args), "is inside .git, which can't be hidden");
    fs::remove_file(bench.repo.join(".git/deploy.pem")).unwrap();

    // A part that can't be looked through.
    let locked = bench.repo.join("locked");
    fs::create_dir(&locked).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    bench.assert_nothing_started(&bench.pen(&args), "can't be checked or hidden");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();

    // Hide patterns that can't be read, or make no sense.
    let hide = bench.config.join("hide");
    fs::create_dir(&hide).unwrap();
    bench.assert_nothing_started(&bench.pen(&args), "cannot read");
    fs::remove_dir(&hide).unwrap();
    fs::write(&hide, "[oops\n").unwrap();
    bench.assert_nothing_started(&bench.pen(&args), "bad hide pattern");
    fs::remove_file(&hide).unwrap();

    // playpen's own settings inside the repo, where the agent could change them.
    for (var, what) in [("PLAYPEN_CONFIG_DIR", "config"), ("PLAYPEN_DATA_DIR", "data")] {
        let inside = bench.repo.join("mine");
        fs::create_dir_all(&inside).unwrap();
        let out = bench.command(&args).env(var, &inside).output().unwrap();
        bench.assert_nothing_started(&out, &format!("playpen's {what} folder"));
    }

    // A .git that points somewhere else.
    let moved = bench.base.join("moved-git");
    fs::rename(bench.repo.join(".git"), &moved).unwrap();
    symlink(&moved, bench.repo.join(".git")).unwrap();
    bench.assert_nothing_started(&bench.pen(&args), ".git is a symlink");
    assert!(bench.calls().is_empty(), "{:?}", bench.calls());
}

#[test]
fn persist_refuses_what_a_repo_run_would() {
    let bench = Bench::new("persist");
    let outer = bench.base.join("outer");
    let vault = outer.join("vault");
    fs::create_dir_all(vault.join("sub")).unwrap();
    bench.set_config(&format!(
        "protect = {}\nopenrouter.key = op://test/fake/key\n",
        vault.display()
    ));
    for (folder, message) in [
        (vault.clone(), "a protected repo"),
        (vault.join("sub"), "a protected repo"),
        (outer, "contains playpen's own repo or a protected repo"),
        (PathBuf::from(env!("CARGO_MANIFEST_DIR")), "playpen's own repo"),
    ] {
        let out = bench.pen(&["--scratch", "--openrouter", &format!("--persist={}", folder.display())]);
        bench.assert_nothing_started(&out, message);
    }
    assert!(bench.calls().is_empty());
}

#[test]
fn everything_a_run_made_is_removed_and_only_dead_runs_are_swept() {
    let bench = Bench::new("cleanup");
    let mut gone = Command::new("true").spawn().unwrap();
    let dead = gone.id();
    gone.wait().unwrap();
    let alive = std::process::id();
    let keep = [
        format!("playpen-{alive}-0a1b2c"),
        "playpen-history-pi-site-0123456789".to_string(),
        format!("playpen-{dead}-0a1b2c-other"),
        format!("playpen-{dead}-nothex"),
        format!("other-{dead}-0a1b2c"),
    ];
    let sweep = format!("playpen-{dead}-0a1b2c-files");
    fs::write(bench.calls.join("leftovers"), format!("{}\n{sweep}\n", keep.join("\n"))).unwrap();
    let out = bench.pen(&["--openrouter"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let run = bench.started().2.unwrap().values("--name")[0].to_string();
    let removed: Vec<String> = bench
        .calls()
        .into_iter()
        .map(|(args, _)| args.join(" "))
        .filter(|call| call.contains("rm -f"))
        .collect();
    for name in &keep {
        assert!(
            !removed.iter().any(|call| call.ends_with(&format!(" {name}"))),
            "{name} was removed"
        );
    }
    for call in [
        format!("rm -f {sweep}"),
        format!("network rm -f {sweep}"),
        format!("volume rm -f {sweep}"),
        format!("rm -f {run}"),
        format!("rm -f {run}-gw"),
        format!("network rm -f {run}-net"),
        format!("network rm -f {run}-out"),
        format!("volume rm -f {run}-files"),
    ] {
        assert!(removed.contains(&call), "`{call}` is missing: {removed:#?}");
    }
}

#[test]
fn a_git_folder_planted_during_the_run_is_reported() {
    let bench = Bench::new("planted");
    fs::create_dir_all(bench.repo.join("old/.git")).unwrap();
    let out = bench
        .command(&["--openrouter"])
        .env("AGENT", "mkdir -p sub/.git; exit 3")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    let stderr = stderr(&out);
    assert!(stderr.contains("new git folders appeared"), "{stderr}");
    assert!(
        stderr.contains("    sub/.git\n") && !stderr.contains("old/.git"),
        "{stderr}"
    );
}

#[test]
fn a_bad_hide_pattern_is_refused_and_not_stored() {
    let bench = Bench::new("hide");
    let out = bench.pen(&["hide", "--global", "*.ok", "[oops"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("bad hide pattern"), "{}", stderr(&out));
    assert!(!bench.config.join("hide").exists());
}

#[test]
fn a_config_file_that_cannot_be_read_stops_everything() {
    let bench = Bench::new("config");
    fs::remove_file(bench.config.join("config")).unwrap();
    fs::create_dir(bench.config.join("config")).unwrap();
    bench.assert_nothing_started(&bench.pen(&["--openrouter"]), "Cannot read");
    assert!(bench.calls().is_empty());
}

#[test]
fn attach_takes_only_what_pen_itself_passes() {
    let bench = Bench::new("attach");
    for args in [
        ["attach", "playpen", "some-container", "0123456789abcdef"],
        ["attach", "playpen", "playpen-1-0a1b2c", "--privileged"],
        ["attach", "playpen", "playpen-1-0a1b2c", "../../etc/passwd"],
    ] {
        let mut args = args.to_vec();
        args.insert(1, "--");
        let out = bench.pen(&args);
        assert_eq!(out.status.code(), Some(1), "{args:?}: {}", stderr(&out));
    }
    assert!(bench.calls().is_empty());
}

#[test]
fn a_tool_group_is_added_to_the_image_only_with_its_flag() {
    let bench = Bench::new("groups");
    bench.set_config(
        "openrouter.key = op://test/fake/key\ntools = jq\ntools.video = ffmpeg, pip:yt-dlp\ntools.web = curl\n",
    );
    // The base image's build arguments, and what the agent is told.
    let run = |args: &[&str]| {
        fs::remove_dir_all(&bench.calls).unwrap();
        fs::create_dir_all(&bench.calls).unwrap();
        let out = bench.pen(&[&["--openrouter", "--rebuild"], args].concat());
        assert_eq!(out.status.code(), Some(0), "{args:?}: {}", stderr(&out));
        let base = bench
            .calls()
            .into_iter()
            .find(|(call, _)| call[0] == "build" && call.iter().any(|a| a.starts_with("localhost/playpen-base:")))
            .expect("the base image is built");
        let built = Call {
            args: base.0,
            stdin: String::new(),
        };
        let built: Vec<String> = built.values("--build-arg").iter().map(|a| a.to_string()).collect();
        let fill = bench.started().1.unwrap().stdin;
        (built, stderr(&out), fill)
    };

    let (built, out, fill) = run(&[]);
    assert_eq!(built, ["TOOLS=jq"]);
    assert!(out.contains("Tools:        jq\n"), "{out}");
    assert!(!fill.contains("ffmpeg"));

    let (built, out, fill) = run(&["--video"]);
    assert_eq!(built, ["TOOLS=jq ffmpeg", "PIP_TOOLS=yt-dlp"]);
    assert!(out.contains("Tools:        jq, ffmpeg, pip:yt-dlp\n"), "{out}");
    assert!(fill.contains("jq, ffmpeg, pip:yt-dlp"), "{fill}");

    // Groups come in the config's order, whatever the order of the flags.
    let (built, _, _) = run(&["--web", "--video"]);
    assert_eq!(built, ["TOOLS=jq ffmpeg curl", "PIP_TOOLS=yt-dlp"]);
}
