//! Command-line behaviour that needs no container.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const PEN: &str = env!("CARGO_BIN_EXE_pen");

/// A fresh folder holding a git repo and a config folder with these lines.
fn setup(name: &str, config: &str) -> (PathBuf, PathBuf) {
    let base = std::env::temp_dir().join(format!("playpen-cli-{}-{name}", std::process::id()));
    let (repo, conf) = (base.join("repo"), base.join("config"));
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&conf).unwrap();
    std::fs::write(conf.join("config"), config).unwrap();
    (repo, conf)
}

fn pen(cwd: &Path, conf: &Path, args: &[&str]) -> Output {
    Command::new(PEN)
        .args(args)
        .current_dir(cwd)
        .env("PLAYPEN_CONFIG_DIR", conf)
        .output()
        .unwrap()
}

fn git_init(dir: &Path) {
    assert!(Command::new("git")
        .args(["init", "-q", "--template="])
        .arg(dir)
        .status()
        .unwrap()
        .success());
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).to_string()
}

#[test]
fn version_is_the_one_cargo_builds() {
    // Not a literal: the release job checks that Cargo.toml matches the tag.
    let (dir, conf) = setup("version", "");
    for flag in ["--version", "-V"] {
        let out = pen(&dir, &conf, &[flag]);
        assert_eq!(out.status.code(), Some(0), "{flag}: {}", stderr(&out));
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            format!("pen {}\n", env!("CARGO_PKG_VERSION")),
            "{flag}"
        );
    }
}

#[test]
fn refuses_outside_a_git_repo() {
    let (dir, conf) = setup("plain", "root = /\n");
    let out = pen(&dir, &conf, &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("Not inside a git repo"), "{}", stderr(&out));
}

#[test]
fn refuses_a_repo_outside_the_root() {
    let (dir, conf) = setup("outside", "root = /usr   # somewhere else\n");
    git_init(&dir);
    let out = pen(&dir, &conf, &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("is not a git repo under /usr "),
        "{}",
        stderr(&out)
    );
}

#[test]
fn refuses_a_protected_repo() {
    let (dir, conf) = setup("protected", "");
    git_init(&dir);
    let real = std::fs::canonicalize(&dir).unwrap();
    let config = format!(
        "root = {}\nprotect = /usr, {}  # comment\n",
        real.parent().unwrap().display(),
        real.display()
    );
    std::fs::write(conf.join("config"), config).unwrap();
    let out = pen(&dir, &conf, &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("a protected repo"), "{}", stderr(&out));
}

#[test]
fn unclear_config_is_an_error() {
    for (name, config, expect) in [
        ("unknown", "rooot = /usr\n", "unknown setting"),
        ("twice", "protect = /usr\nprotect = /bin\n", "given twice"),
        ("missing", "protect = /no/such/folder\n", "not an existing folder"),
        ("relative", "root = Code\n", "not an existing folder"),
        ("nokey", "ollama.key = op://a/b/c\n", "unknown setting"),
        ("junk", "just some words\n", "expected `name = value`"),
        (
            "package",
            "pi.packages = npm:ok, bad name;rm\n",
            "is not a package name",
        ),
        ("noharness", "nope.packages = npm:x\n", "unknown setting"),
        ("noprovider", "provider = nope\n", "there is no provider"),
        ("pair", "provider = anthropic\n", "only works with: claude"),
        ("tool", "tools = jq, --allow-unauthenticated\n", "is not a package name"),
        ("toolshell", "tools = jq;id\n", "is not a package name"),
        ("toolnpm", "tools = npm:user/repo\n", "is not a package name"),
        ("toolpip", "tools = pip:git+https://x/a\n", "is not a package name"),
        ("toolmark", "tools = gem:rake\n", "is not a package name"),
        (
            "group",
            "tools.video = ffmpeg;id\n",
            "tools.video: `ffmpeg;id` is not a package name",
        ),
        (
            "groupname",
            "tools.Video = ffmpeg\n",
            "`Video` is not a tool group name",
        ),
        ("groupempty", "tools. = ffmpeg\n", "`` is not a tool group name"),
        ("groupflag", "tools.internet = curl\n", "`--internet` is already"),
        ("groupharness", "tools.pi = curl\n", "`--pi` is already"),
        (
            "groupprovider",
            "tools.openrouter = curl\n",
            "`--openrouter` is already",
        ),
        ("groupcommand", "tools.build = make\n", "`--build` is already"),
    ] {
        let (dir, conf) = setup(name, config);
        git_init(&dir);
        let out = pen(&dir, &conf, &[]);
        assert_eq!(out.status.code(), Some(1), "{name}");
        assert!(stderr(&out).contains(expect), "{name}: {}", stderr(&out));
    }
}

#[test]
fn a_planted_nested_git_folder_cannot_redirect_the_repo() {
    // A .git in a subfolder that points git at another folder must not
    // change which folder pen treats as the repo.
    let (dir, conf) = setup("nested", "");
    git_init(&dir);
    let sub = dir.join("sub");
    git_init(&sub);
    let victim = dir.parent().unwrap().join("victim");
    std::fs::create_dir_all(&victim).unwrap();
    let set = Command::new("git")
        .arg("-C")
        .arg(&sub)
        .args(["config", "core.worktree"])
        .arg(&victim)
        .status()
        .unwrap();
    assert!(set.success());
    let out = pen(&sub, &conf, &["hidden"]);
    let repo_name = format!("/repos/{}-", dir.file_name().unwrap().to_string_lossy());
    assert!(stderr(&out).contains(&repo_name), "{}", stderr(&out));
    assert!(!stderr(&out).contains("/repos/victim-"), "{}", stderr(&out));
}

#[test]
fn refuses_a_missing_persist_folder() {
    let (dir, conf) = setup("persist", "");
    let out = pen(&dir, &conf, &["--scratch", "--persist=/no/such/playpen-scratch"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("not an existing folder"), "{}", stderr(&out));
}

#[test]
fn hidden_lists_gitignored_files_the_agent_can_still_see() {
    let (dir, conf) = setup("ignored", "");
    git_init(&dir);
    std::fs::create_dir_all(dir.join("build")).unwrap();
    for (file, text) in [
        (".gitignore", "local.json\n.env\nbuild/\n"),
        ("local.json", "{}"),
        (".env", "A=1"),
        ("build/out", "x"),
    ] {
        std::fs::write(dir.join(file), text).unwrap();
    }
    let out = pen(&dir, &conf, &["hidden"]);
    let stderr = stderr(&out);
    let (hidden, visible) = stderr.split_once("gitignored but visible").expect(&stderr);
    assert!(hidden.contains("  .env"), "{stderr}");
    assert!(
        visible.contains("  local.json") && visible.contains("  build/"),
        "{stderr}"
    );
    assert!(!visible.contains(".env"), "{stderr}");
}

#[test]
fn committed_and_unchanged_files_are_not_hidden() {
    let (dir, conf) = setup("committed", "");
    git_init(&dir);
    let git = |args: &[&str]| {
        let done = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(done.status.success(), "git {args:?}: {}", stderr(&done));
    };
    let write = |file: &str, text: &str| {
        let path = dir.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    for (file, text) in [
        (".npmrc", "registry=https://example.test\n"),
        ("deploy/secrets/app.enc.yaml", "encrypted"),
        ("tpl/.env", "A=template"),
        ("site.pem", "a public certificate"),
    ] {
        write(file, text);
    }
    git(&["add", "-f", "."]);
    git(&["commit", "-q", "-m", "first"]);
    // Changed since the commit, never committed, and only staged: all stay hidden.
    write("tpl/.env", "A=real");
    write("deploy/secrets/real.key", "k");
    write(".env", "S=1");
    git(&["add", "-f", ".env"]);
    assert!(pen(&dir, &conf, &["hide", ".npmrc"]).status.success());

    let out = pen(&dir, &conf, &["hidden"]);
    let stderr = stderr(&out);
    let (hidden, shown) = stderr.split_once("not hidden, as they are committed").expect(&stderr);
    let (_, hidden) = hidden.split_once("hidden from the container").expect(&stderr);
    for file in ["  .env\n", "  tpl/.env\n", "  deploy/secrets/\n"] {
        assert!(hidden.contains(file), "{file}: {stderr}");
    }
    for file in ["  .npmrc\n", "  deploy/secrets/app.enc.yaml\n", "  site.pem\n"] {
        assert!(shown.contains(file) && !hidden.contains(file), "{file}: {stderr}");
    }
    assert!(!shown.contains("real.key") && !shown.contains(".env"), "{stderr}");
}

#[test]
fn the_check_for_committed_files_cannot_be_turned_against_the_user() {
    let git_in = |dir: &Path, args: &[&str]| {
        let done = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(done.status.success(), "git {args:?}: {}", stderr(&done));
        String::from_utf8_lossy(&done.stdout).trim().to_string()
    };
    let committed = |name: &str| {
        let (dir, conf) = setup(name, "");
        git_init(&dir);
        std::fs::write(dir.join("site.pem"), "a public certificate").unwrap();
        git_in(&dir, &["add", "-f", "."]);
        git_in(&dir, &["commit", "-q", "-m", "first"]);
        (dir, conf)
    };

    // A repo that keeps its history elsewhere: the agent could not read the
    // file from history, so it stays hidden.
    let (dir, conf) = committed("alternates");
    assert!(stderr(&pen(&dir, &conf, &["hidden"])).contains("not hidden, as they are committed"));
    std::fs::write(dir.join(".git/objects/info/alternates"), "/nonexistent\n").unwrap();
    let out = stderr(&pen(&dir, &conf, &["hidden"]));
    assert!(
        !out.contains("not hidden, as they are committed") && out.contains("  site.pem"),
        "{out}"
    );

    // A file too large to check stays hidden.
    let (dir, conf) = committed("large");
    std::fs::write(dir.join("big.pem"), vec![b'a'; (4 << 20) + 1]).unwrap();
    git_in(&dir, &["add", "-f", "."]);
    git_in(&dir, &["commit", "-q", "-m", "big"]);
    let out = stderr(&pen(&dir, &conf, &["hidden"]));
    let (hidden, shown) = out.split_once("not hidden, as they are committed").expect(&out);
    assert!(
        hidden.contains("  big.pem") && !shown.contains("big.pem") && shown.contains("  site.pem"),
        "{out}"
    );

    // A repo set up to fetch missing objects with a program of its choosing:
    // looking at its last commit must not run that program.
    let (dir, conf) = committed("promisor");
    let ran = dir.parent().unwrap().join("ran");
    let tree = git_in(&dir, &["rev-parse", "HEAD^{tree}"]);
    std::fs::remove_file(dir.join(".git/objects").join(&tree[..2]).join(&tree[2..])).unwrap();
    git_in(&dir, &["config", "extensions.partialClone", "origin"]);
    git_in(&dir, &["config", "remote.origin.promisor", "true"]);
    git_in(&dir, &["config", "remote.origin.url", "/nonexistent"]);
    git_in(
        &dir,
        &[
            "config",
            "remote.origin.uploadpack",
            &format!("touch {};", ran.display()),
        ],
    );
    let out = stderr(&pen(&dir, &conf, &["hidden"]));
    assert!(!ran.exists(), "the repo's program ran: {out}");
    assert!(
        !out.contains("not hidden, as they are committed") && out.contains("  site.pem"),
        "{out}"
    );
}

#[test]
fn config_shows_and_changes_settings() {
    let (dir, conf) = setup("config", "# mine\nharness = pi # default\n");
    let run = |args: &[&str]| pen(&dir, &conf, args);
    assert_eq!(String::from_utf8_lossy(&run(&["config", "harness"]).stdout), "pi\n");
    assert_eq!(run(&["config", "connection"]).status.code(), Some(1));
    assert_eq!(run(&["config", "connection", "vm"]).status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&run(&["config"]).stdout),
        "connection = vm\nharness = pi\n"
    );
    // A bad change is refused and nothing is written.
    for bad in [
        &["config", "rooot", "/usr"][..],
        &["config", "root", "/no/such/folder"],
        // An existing folder, but the ` #` would make the rest a comment.
        &["config", "root", "/usr #b"],
    ] {
        assert_eq!(run(bad).status.code(), Some(1), "{bad:?}");
    }
    assert_eq!(run(&["config", "--unset", "connection"]).status.code(), Some(0));
    assert_eq!(
        std::fs::read_to_string(conf.join("config")).unwrap(),
        "# mine\nharness = pi # default\n"
    );
    // A broken file can be repaired with it.
    std::fs::write(conf.join("config"), "rooot = /usr\n").unwrap();
    assert_eq!(run(&["config", "--unset", "rooot"]).status.code(), Some(0));
    assert_eq!(run(&[]).status.code(), Some(1)); // no repo here, but no config error either
    assert!(!stderr(&run(&[])).contains("unknown setting"));
}

#[test]
fn tool_groups_are_set_and_unset_like_other_settings() {
    let (dir, conf) = setup("groups", "tools.internet = curl\n");
    let run = |args: &[&str]| pen(&dir, &conf, args);
    // A group that clashes with a flag can still be removed.
    assert_eq!(run(&["config", "--unset", "tools.internet"]).status.code(), Some(0));
    assert_eq!(
        run(&["config", "tools.video", "ffmpeg, pip:yt-dlp"]).status.code(),
        Some(0)
    );
    assert_eq!(
        String::from_utf8_lossy(&run(&["config", "tools.video"]).stdout),
        "ffmpeg, pip:yt-dlp\n"
    );
    assert_eq!(run(&["config", "tools.web", "a;b"]).status.code(), Some(1));
    assert_eq!(run(&["config", "tools.shell", "bash"]).status.code(), Some(1));
    assert_eq!(run(&["config", "--unset", "tools.video"]).status.code(), Some(0));
    assert_eq!(std::fs::read_to_string(conf.join("config")).unwrap(), "");
    // Without a group, there is no flag for it.
    let out = run(&["--video"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
}

#[test]
fn a_subscription_provider_is_refused_for_other_harnesses() {
    let (dir, conf) = setup("subscription", "");
    git_init(&dir);
    let out = pen(&dir, &conf, &["pi", "--anthropic"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("only works with: claude"), "{}", stderr(&out));
}

#[test]
fn the_provider_setting_goes_with_the_default_harness() {
    // The connection does not exist, so every run stops before a container;
    // with no key set, an Anthropic run stops sooner, at its key.
    let config = "harness = claude\nprovider = anthropic\nconnection = playpen-test-none\n";
    let (dir, conf) = setup("pair-run", config);
    git_init(&dir);
    for (args, model) in [
        (&[][..], "reference for anthropic."),
        (&["claude"], "reference for anthropic."),
        (&["--ollama"], "Model:        ollama / "),
        (&["pi"], "Model:        ollama / "),
    ] {
        let out = pen(&dir, &conf, args);
        assert_ne!(out.status.code(), Some(0), "{args:?}");
        assert!(stderr(&out).contains(model), "{args:?}: {}", stderr(&out));
    }
}

#[test]
fn github_needs_a_repo_and_an_app() {
    let (dir, conf) = setup("github", "");
    git_init(&dir);
    let out = pen(&dir, &conf, &["--scratch", "--github"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("--github needs a git repo"), "{}", stderr(&out));
    // Settings alone are accepted; nothing is asked of GitHub by `pen config`.
    let set = pen(&dir, &conf, &["config", "github.app", "Iv1.abc"]);
    assert!(set.status.success(), "{}", stderr(&set));
}

#[test]
fn org_takes_a_folder_of_repos_and_nothing_else() {
    let (repo, conf) = setup("org", "");
    git_init(&repo);
    let base = repo.parent().unwrap();
    std::fs::write(conf.join("config"), format!("root = {}\n", base.display())).unwrap();
    std::fs::create_dir_all(base.join("empty/plain")).unwrap();
    std::fs::create_dir_all(base.join("mixed/open")).unwrap();
    std::fs::create_dir_all(base.join("mixed/shut")).unwrap();
    git_init(&base.join("mixed/shut"));
    std::fs::write(
        conf.join("config"),
        format!(
            "root = {}\nprotect = {}\n",
            base.display(),
            base.join("mixed/shut").display()
        ),
    )
    .unwrap();
    std::fs::create_dir_all(base.join("mixed/shut/sub")).unwrap();
    let shut = base.join("mixed/shut/sub").display().to_string();
    for (args, message) in [
        (&["--org", "mixed"][..], "every repo in"),
        (&["--org", &shut], "is, or is inside, a protected repo"),
        (&["--org", "nope"], "is not an existing folder"),
        (&["--org", "empty"], "no git repos directly inside"),
        (&["--org", "repo"], "is itself a git repo"),
        (&["--org", "/"], "is not a folder under"),
        (&["--scratch", "--org", "empty"], "don't go together"),
    ] {
        let out = pen(&repo, &conf, args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(stderr(&out).contains(message), "{args:?}: {}", stderr(&out));
    }
}
