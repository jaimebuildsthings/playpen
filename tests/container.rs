//! Tests that run real containers: the network limits, hidden secrets, and --github.
//!
//! Needs the Podman machine running; they fail (not skip) without it. Each
//! test uses a throwaway repo next to this one and its own config and data
//! folders, so your real playpen settings are untouched.
//!
//!     cargo test --test container

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const PEN: &str = env!("CARGO_BIN_EXE_pen");
const CONN: &str = "playpen";
const MARK: &str = "FAKE-SECRET-7731";
const CANARY: &str = "CANARY-REACHED-4402";
const FAKE_KEY: &str = "sk-or-FAKE-KEY-90210";
const FAKE_TOKEN: &str = "ghs_FAKETOKEN55210";

/// Shell helpers used inside the container.
const PROBE: &str = r#"
tcp() { timeout 4 bash -c "</dev/tcp/$1/$2" 2>/dev/null && echo "REACHED tcp $1:$2" || echo "blocked tcp $1:$2"; }
web() { out=$(curl -s -m 5 "$@" 2>/dev/null); case "$out" in *CANARY-REACHED*) echo "REACHED web $*";; *) echo "blocked web $*";; esac; }
"#;

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).to_string()
}

fn podman(args: &[&str]) -> Output {
    Command::new("podman")
        .args(["--connection", CONN])
        .args(args)
        .output()
        .expect("podman not found")
}

/// This Mac's IPv4 addresses: LAN, Tailscale and so on (not loopback).
fn mac_addresses() -> Vec<String> {
    let out = Command::new("ifconfig").output().expect("ifconfig");
    let mut found: Vec<String> = text(&out.stdout)
        .lines()
        .filter_map(|line| line.trim().strip_prefix("inet "))
        .filter_map(|rest| rest.split_whitespace().next())
        .filter(|addr| !addr.starts_with("127."))
        .map(str::to_string)
        .collect();
    found.sort();
    found.dedup();
    found
}

fn online() -> bool {
    Command::new("curl")
        .args(["-s", "-m", "8", "-o", "/dev/null", "https://example.com"])
        .status()
        .is_ok_and(|s| s.success())
}

/// Something listening on another port of this Mac, on every interface.
fn start_canary() -> u16 {
    let listener = TcpListener::bind("0.0.0.0:0").expect("cannot listen for the canary");
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut stream = stream;
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let _ = stream.read(&mut [0u8; 2048]);
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{CANARY}",
                    CANARY.len()
                );
            });
        }
    });
    port
}

struct Sandbox {
    base: PathBuf,
    repo: PathBuf,
    config: PathBuf,
    data: PathBuf,
    port: u16,
    targets: Vec<String>,
}

impl Sandbox {
    fn new() -> Sandbox {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        static READY: OnceLock<()> = OnceLock::new();
        // Next to this repo, so the Podman machine can see it.
        let code = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .to_path_buf();
        let id = format!("{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst));
        let base = code.join(format!(".playpen-test-{id}"));
        let sandbox = Sandbox {
            // A name no real repo has, so its history volume can be removed safely.
            repo: base.join(format!("ptest-{id}")),
            config: base.join("config"),
            data: base.join("data"),
            port: start_canary(),
            targets: ["host.containers.internal", "192.168.127.254"]
                .iter()
                .map(|s| s.to_string())
                .chain(mac_addresses())
                .collect(),
            base,
        };
        fs::create_dir_all(&sandbox.repo).unwrap();
        fs::create_dir_all(&sandbox.config).unwrap();
        assert!(Command::new("git")
            .args(["init", "-q"])
            .arg(&sandbox.repo)
            .status()
            .unwrap()
            .success());
        let config = format!(
            "root = {}\nopenrouter.key = op://test/fake/key\n",
            sandbox.base.display()
        );
        fs::write(sandbox.config.join("config"), config).unwrap();
        // Once: check the machine is there and build the images.
        READY.get_or_init(|| {
            let info = podman(&["info"]);
            assert!(
                info.status.success(),
                "NOT RUN: the '{CONN}' Podman machine is not reachable: {}",
                text(&info.stderr).trim().lines().last().unwrap_or("")
            );
            let out = sandbox.pen(&[], "true");
            assert!(
                out.status.success(),
                "could not start a sandbox:\n{}",
                text(&out.stderr)
            );
        });
        sandbox
    }

    /// Where the repo is inside the container: under its own name.
    fn inside(&self) -> String {
        format!("/workspace/{}", self.repo.file_name().unwrap().to_str().unwrap())
    }

    /// `pen --shell` running `script`, in which `/workspace` stands for the
    /// folder in the container of the repo, or of the `--org` folder named.
    fn command(&self, args: &[&str], script: &str) -> Command {
        let mut cmd = Command::new(PEN);
        let mounted = match args.iter().position(|arg| *arg == "--org") {
            Some(at) => format!("/workspace/{}", args[at + 1]),
            None => self.inside(),
        };
        let script = format!("{PROBE}{script}").replace("/workspace", &mounted);
        cmd.arg("--shell")
            .args(args)
            .args(["--", "-c", &script])
            .current_dir(&self.repo)
            .env("PLAYPEN_CONFIG_DIR", &self.config)
            .env("PLAYPEN_DATA_DIR", &self.data)
            .stdin(Stdio::null());
        cmd
    }

    fn pen(&self, args: &[&str], script: &str) -> Output {
        self.command(args, script).output().unwrap()
    }

    /// Probes of the canary on every address of this Mac.
    fn canary_probes(&self) -> String {
        self.targets
            .iter()
            .map(|t| format!("web http://{t}:{}/\ntcp {t} {}\n", self.port, self.port))
            .collect()
    }

    fn make(&self, rel: &str, content: Option<&str>) -> PathBuf {
        let path = self.repo.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            content.map(str::to_string).unwrap_or_else(|| format!("{MARK} {rel}")),
        )
        .unwrap();
        path
    }
}

impl Sandbox {
    /// Names of this repo's chat history volumes in the Podman machine.
    fn history_volumes(&self) -> Vec<String> {
        let prefix = format!(
            "playpen-history-pi-{}-",
            self.repo.file_name().unwrap().to_string_lossy()
        );
        text(&podman(&["volume", "ls", "--format", "{{.Name}}"]).stdout)
            .split_whitespace()
            .filter(|name| name.starts_with(&prefix))
            .map(str::to_string)
            .collect()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        // History and node_modules volumes of this repo, and of a folder named after it.
        let mark = format!("{}-", self.repo.file_name().unwrap().to_string_lossy());
        for volume in text(&podman(&["volume", "ls", "--format", "{{.Name}}"]).stdout).split_whitespace() {
            if volume.starts_with("playpen-") && volume.contains(&mark) {
                podman(&["volume", "rm", "-f", volume]);
            }
        }
        let _ = Command::new("chmod").args(["-R", "u+rwx"]).arg(&self.base).status();
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn assert_all_blocked(out: &Output) -> (String, String) {
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert!(out.status.success(), "{stderr}");
    assert!(stdout.contains("blocked"), "{stdout}\n{stderr}");
    assert!(!stdout.contains("REACHED"), "{stdout}");
    (stdout, stderr)
}

// ---------------------------------------------------------------- network

/// Without playpen's network, a container CAN reach the canary. This shows
/// the 'blocked' results in the other tests are playpen's doing.
#[test]
fn control_canary_is_reachable_without_the_sandbox() {
    let sandbox = Sandbox::new();
    let url = format!("http://host.containers.internal:{}/", sandbox.port);
    let out = podman(&[
        "run",
        "--rm",
        "localhost/playpen-pi:latest",
        "curl",
        "-s",
        "-m",
        "8",
        &url,
    ]);
    assert!(text(&out.stdout).contains(CANARY), "{}", text(&out.stderr));
}

#[test]
fn default_network_reaches_nothing_but_the_gateway() {
    let sandbox = Sandbox::new();
    let script = sandbox.canary_probes()
        + r#"
tcp host.containers.internal 11434
tcp 192.168.127.254 11434
tcp 192.168.127.1 53
tcp 192.168.127.1 22
tcp 192.168.127.2 22
tcp 1.1.1.1 443
tcp 8.8.8.8 53
tcp gateway.playpen 3128
tcp gateway.playpen 22
getent hosts example.com >/dev/null && echo "REACHED dns example.com" || echo "blocked dns"
curl -s -m 5 https://example.com >/dev/null && echo "REACHED https example.com" || echo "blocked https"
echo "api-other-path $(curl -s -m 8 -o /dev/null -w '%{http_code}' http://gateway.playpen:8080/api/tags)"
echo "api-delete $(curl -s -m 8 -o /dev/null -w '%{http_code}' -X DELETE http://gateway.playpen:8080/api/delete)"
echo "api-v1 $(curl -s -m 8 -o /dev/null -w '%{http_code}' http://gateway.playpen:8080/v1/models)"
"#;
    let (stdout, stderr) = assert_all_blocked(&sandbox.pen(&[], &script));
    assert!(stdout.contains("api-other-path 403"), "{stdout}");
    assert!(stdout.contains("api-delete 403"), "{stdout}");
    // 200 when Ollama is running on the Mac, 502 from the gateway when not.
    assert!(
        stdout.contains("api-v1 200") || stdout.contains("api-v1 502"),
        "{stdout}"
    );
    assert!(stderr.contains("ollama on this Mac only"), "{stderr}");
}

#[test]
fn openrouter_reaches_only_openrouter_and_the_key_stays_out() {
    let sandbox = Sandbox::new();
    // A stand-in for the 1Password CLI that returns a fake key.
    let bin = sandbox.base.join("bin");
    fs::create_dir_all(&bin).unwrap();
    fs::write(bin.join("op"), format!("#!/bin/sh\nprintf '%s' '{FAKE_KEY}'\n")).unwrap();
    fs::set_permissions(bin.join("op"), fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());

    let script = sandbox.canary_probes()
        + r#"
tcp host.containers.internal 11434
tcp 1.1.1.1 443
tcp gateway.playpen 3128
curl -s -m 5 https://openrouter.ai >/dev/null && echo "REACHED direct openrouter" || echo "blocked direct"
env | grep -q FAKE-KEY && echo "REACHED key in env" || echo "blocked key not in env"
grep -rq FAKE-KEY /root /etc /workspace /proc/1/environ 2>/dev/null && echo "REACHED key on disk" || echo "blocked key not on disk"
echo "api-keys $(curl -s -m 8 -o /dev/null -w '%{http_code}' http://gateway.playpen:8080/api/v1/keys)"
echo "api-models $(curl -s -m 15 -o /dev/null -w '%{http_code}' http://gateway.playpen:8080/api/v1/models)"
sleep 6
"#;
    let child = sandbox
        .command(&["--openrouter"], &script)
        .env("PATH", path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // While it runs: the key must not be in any container's stored settings,
    // nor on any command line on this Mac.
    let filter = format!("name=^playpen-{}-", child.id());
    let started = Instant::now();
    let mut inspected = String::new();
    while started.elapsed() < Duration::from_secs(240) {
        let names = text(&podman(&["ps", "--filter", &filter, "--format", "{{.Names}}"]).stdout);
        let names: Vec<&str> = names.split_whitespace().collect();
        if names.len() >= 2 {
            inspected = text(&podman(&[&["inspect"], &names[..]].concat()).stdout);
            break;
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    let commands = text(
        &Command::new("ps")
            .args(["-axww", "-o", "command"])
            .output()
            .unwrap()
            .stdout,
    );
    let out = child.wait_with_output().unwrap();
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));

    assert!(
        !inspected.is_empty(),
        "the containers were never seen running\n{stderr}"
    );
    assert!(!inspected.contains(FAKE_KEY), "key found in podman inspect");
    assert!(!commands.contains(FAKE_KEY), "key found on a command line");
    assert!(!stdout.contains(FAKE_KEY) && !stderr.contains(FAKE_KEY));
    assert!(!stdout.contains("REACHED"), "{stdout}");
    assert!(stdout.contains("blocked"), "{stdout}\n{stderr}");
    assert!(stdout.contains("api-keys 403"), "{stdout}");
    assert!(stderr.contains("the openrouter API only"), "{stderr}");
    if online() {
        // A real answer from openrouter.ai, not a gateway error.
        assert!(
            stdout.contains("api-models 200") || stdout.contains("api-models 401"),
            "{stdout}"
        );
    }
    let leaked = Command::new("grep")
        .arg("-rl")
        .arg(FAKE_KEY)
        .arg(&sandbox.data)
        .arg(&sandbox.repo)
        .output()
        .unwrap();
    assert_eq!(text(&leaked.stdout), "", "key written to disk");
}

#[test]
fn internet_allows_public_sites_only() {
    assert!(online(), "NOT RUN: this Mac has no internet connection");
    let sandbox = Sandbox::new();
    let port = sandbox.port;
    let script = sandbox.canary_probes()
        + &format!(
            r#"
echo "public $(curl -s -m 20 -o /dev/null -w '%{{http_code}}' https://example.com)"
curl -s -m 5 --noproxy '*' https://1.1.1.1 >/dev/null && echo "REACHED direct internet" || echo "blocked direct"
tcp 1.1.1.1 443
tcp host.containers.internal 11434
for target in {targets} 10.0.0.1 192.168.127.1 169.254.169.254 100.100.100.100; do
  echo "proxy-http $target $(curl -s -m 8 -o /dev/null -w '%{{http_code}}' http://$target:{port}/)"
  curl -s -m 8 -o /dev/null https://$target:{port}/ ; echo "proxy-connect $target exit=$?"
done
"#,
            targets = sandbox.targets.join(" ")
        );
    let (stdout, stderr) = assert_all_blocked(&sandbox.pen(&["--internet"], &script));
    assert!(stdout.contains("public 200"), "{stdout}");
    assert!(stderr.contains("WARNING: --internet"), "{stderr}");
    let (mut http, mut connect) = (0, 0);
    for line in stdout.lines() {
        if line.starts_with("proxy-http ") {
            http += 1;
            assert!(line.ends_with(" 403"), "the proxy let through: {line}");
        }
        if line.starts_with("proxy-connect ") {
            connect += 1;
            // curl exit 56: the proxy refused the CONNECT.
            assert!(line.ends_with("exit=56"), "the proxy let through: {line}");
        }
    }
    assert!(http >= 6 && connect >= 6, "{stdout}");
}

/// A stand-in for the GitHub API on this Mac. Returns its port and what it
/// was asked: one `METHOD path authorization` line per request.
fn start_fake_github() -> (u16, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("cannot listen for the fake GitHub");
    let port = listener.local_addr().unwrap().port();
    let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = asked.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut request = Vec::new();
            let mut buffer = [0u8; 4096];
            // All of it, body included: closing with some unread resets the
            // connection, and the answer can be lost.
            let complete = |request: &[u8]| {
                let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") else {
                    return false;
                };
                let head = text(&request[..end]).to_ascii_lowercase();
                let length = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:")?.trim().parse().ok());
                request.len() >= end + 4 + length.unwrap_or(0usize)
            };
            while !complete(&request) {
                match stream.read(&mut buffer) {
                    Ok(n) if n > 0 => request.extend_from_slice(&buffer[..n]),
                    _ => break,
                }
            }
            let request = text(&request);
            let line = request.lines().next().unwrap_or("").to_string();
            let auth = request
                .lines()
                .find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("authorization: ")
                        .map(|_| l[15..].to_string())
                })
                .unwrap_or_default();
            let mut words = line.split_whitespace();
            let (method, path) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
            seen.lock().unwrap().push(format!("{method} {path} {auth}"));
            let (status, body) = match (method, path) {
                ("GET", p) if p.ends_with("/installation") => ("200 OK", r#"{"id":7}"#.to_string()),
                ("POST", "/app/installations/7/access_tokens") => {
                    ("201 Created", format!(r#"{{"token":"{FAKE_TOKEN}"}}"#))
                }
                ("DELETE", "/installation/token") => ("204 No Content", String::new()),
                _ => ("404 Not Found", r#"{"message":"Not Found"}"#.to_string()),
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    (port, asked)
}

#[test]
fn github_gives_a_repo_token_git_writes_and_github_hosts_only() {
    let sandbox = Sandbox::new();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(&sandbox.repo)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", text(&out.stderr));
        text(&out.stdout)
    };
    git(&["remote", "add", "origin", "git@github.com:playpen-test/ptest.git"]);
    git(&["config", "user.name", "Pen Tester"]);
    git(&["config", "user.email", "tester@example.com"]);
    let config_before = fs::read_to_string(sandbox.repo.join(".git/config")).unwrap();

    let (path, api, asked) = fake_github_app(&sandbox);

    let script = sandbox.canary_probes()
        + r#"
echo "token-from-gateway $(curl -s -m 5 --noproxy '*' http://gateway.playpen:8080/playpen/token)"
/playpen/file-fence git-credential get | sed 's/^/credential /'
env | grep -q ghs_FAKE && echo "REACHED token in env" || echo "blocked token not in env"
gh --version | head -1
cd /workspace
git commit -q --allow-empty -m "from the agent" && echo "commit ok"
git config branch.work.remote origin && echo "branch config ok"
touch .git/hooks/pre-commit 2>/dev/null && echo "REACHED hook" || echo "blocked hook"
echo "[core]" >> .git/config 2>/dev/null && echo "REACHED config" || echo "blocked config"
git config core.pager evil 2>/dev/null && echo "REACHED git config" || echo "blocked git config"
git config remote.origin.url https://example.com/x 2>/dev/null && echo "REACHED remote" || echo "blocked remote"
curl -s -m 8 -o /dev/null https://example.com && echo "REACHED example.com" || echo "blocked example.com"
echo "plain-http $(curl -s -m 8 -o /dev/null -w '%{http_code}' http://example.com)"
curl -s -m 5 --noproxy '*' https://api.github.com >/dev/null && echo "REACHED direct github" || echo "blocked direct"
tcp 1.1.1.1 443
tcp host.containers.internal 11434
# Whether the gateway lets a host through, not whether the host then answers.
ask_gateway() { bash -c 'exec 3<>/dev/tcp/gateway.playpen/3128
printf "CONNECT %s:443 HTTP/1.1\r\nHost: %s:443\r\n\r\n" "$1" "$1" >&3
read -r -t 40 status <&3
case $status in *" 403 "*) timeout 5 cat <&3 | grep -q "is not allowed" && echo "refused $1" && exit;; esac
echo "allowed $1"' _ "$1"; }
ask_gateway example.com
ask_gateway api.github.com
"#;
    let out = sandbox
        .command(&["--github"], &script)
        .env("PATH", path)
        .env("PLAYPEN_GITHUB_API", format!("http://127.0.0.1:{api}"))
        .output()
        .unwrap();
    let (stdout, stderr) = assert_all_blocked(&out);
    assert!(stderr.contains("WARNING: --github"), "{stderr}");
    assert!(stdout.contains(&format!("token-from-gateway {FAKE_TOKEN}")), "{stdout}");
    assert!(
        stdout.contains(&format!("credential password={FAKE_TOKEN}")),
        "{stdout}"
    );
    assert!(stdout.contains("plain-http 403"), "{stdout}");
    assert!(stdout.contains("gh version"), "{stdout}\n{stderr}");
    assert!(
        stdout.contains("commit ok") && stdout.contains("branch config ok"),
        "{stdout}\n{stderr}"
    );
    assert!(
        stdout.contains("refused example.com") && stdout.contains("allowed api.github.com"),
        "{stdout}"
    );
    // On the Mac: the commit is there, and nothing git would run was touched.
    assert_eq!(
        git(&["log", "-1", "--format=%s|%an"]).trim(),
        "from the agent|Pen Tester"
    );
    assert!(!sandbox.repo.join(".git/hooks/pre-commit").exists());
    let config_after = fs::read_to_string(sandbox.repo.join(".git/config")).unwrap();
    assert!(config_after.starts_with(&config_before), "{config_after}");
    assert_eq!(
        config_after[config_before.len()..]
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
        r#"[branch "work"] remote = origin"#
    );
    // The token was made for this repo with the app's key, and revoked at the end.
    let asked = asked.lock().unwrap().join("\n");
    assert!(
        asked.contains("GET /repos/playpen-test/ptest/installation Bearer ey"),
        "{asked}"
    );
    assert!(
        asked.contains(&format!("DELETE /installation/token Bearer {FAKE_TOKEN}")),
        "{asked}"
    );
    assert!(stderr.contains("GitHub token revoked"), "{stderr}");
    let leaked = Command::new("grep")
        .arg("-rl")
        .arg(FAKE_TOKEN)
        .arg(&sandbox.data)
        .arg(&sandbox.repo)
        .output()
        .unwrap();
    assert_eq!(text(&leaked.stdout), "", "token written to disk");
}

/// A throwaway GitHub App for the sandbox's config: its key, handed over by
/// a stand-in for the 1Password CLI, and a stand-in API. Returns the PATH to
/// run `pen` with, the API's port, and what the API was asked.
fn fake_github_app(sandbox: &Sandbox) -> (String, u16, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    let bin = sandbox.base.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let app_key = sandbox.base.join("app-key");
    let made = Command::new("openssl")
        .args(["genrsa", "-out"])
        .arg(&app_key)
        .arg("2048")
        .output()
        .unwrap();
    assert!(made.status.success(), "openssl genrsa: {}", text(&made.stderr));
    fs::write(bin.join("op"), format!("#!/bin/sh\ncat '{}'\n", app_key.display())).unwrap();
    fs::set_permissions(bin.join("op"), fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let mut config = fs::read_to_string(sandbox.config.join("config")).unwrap();
    config.push_str("github.app = Iv1.test\ngithub.key = op://test/fake/app-key\n");
    fs::write(sandbox.config.join("config"), config).unwrap();
    let (api, asked) = start_fake_github();
    (path, api, asked)
}

#[test]
fn org_gives_every_repo_in_a_folder_with_the_same_limits() {
    let sandbox = Sandbox::new();
    let org_name = format!("org-{}", sandbox.repo.file_name().unwrap().to_string_lossy());
    let org = sandbox.base.join(&org_name);
    let git = |repo: &str, args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(org.join(repo))
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", text(&out.stderr));
        text(&out.stdout)
    };
    for repo in ["api", "web"] {
        fs::create_dir_all(org.join(repo)).unwrap();
        git(repo, &["init", "-q"]);
        git(
            repo,
            &[
                "remote",
                "add",
                "origin",
                &format!("git@github.com:playpen-test/{repo}.git"),
            ],
        );
        git(repo, &["config", "user.name", "Pen Tester"]);
        git(repo, &["config", "user.email", "tester@example.com"]);
    }
    fs::create_dir_all(org.join("notes")).unwrap();
    // A protected repo in the folder is kept out, not a reason to refuse.
    fs::create_dir_all(org.join("vault")).unwrap();
    git("vault", &["init", "-q"]);
    fs::write(org.join("vault/plans.txt"), MARK).unwrap();
    let mut config = fs::read_to_string(sandbox.config.join("config")).unwrap();
    config.push_str(&format!("protect = {}\n", org.join("vault").display()));
    fs::write(sandbox.config.join("config"), config).unwrap();
    fs::write(org.join("api/.env"), MARK).unwrap();
    let remove_history = || {
        let prefix = format!("playpen-history-pi-{org_name}-");
        for volume in text(&podman(&["volume", "ls", "--format", "{{.Name}}"]).stdout).split_whitespace() {
            if volume.starts_with(&prefix) {
                podman(&["volume", "rm", "-f", volume]);
            }
        }
    };

    // Without --github: every repo is there, secrets hidden, git read-only.
    let script = r#"
echo "folders: $(ls /workspace | tr '\n' ' ')"
cat /workspace/api/.env 2>/dev/null && echo "REACHED secret" || echo "blocked secret"
cat /workspace/vault/plans.txt 2>/dev/null && echo "REACHED protected repo" || echo "blocked protected repo"
mkdir /workspace/vault 2>/dev/null && echo "REACHED protected name" || echo "blocked protected name"
cd /workspace/api && git commit -q --allow-empty -m no 2>/dev/null && echo "REACHED commit" || echo "blocked commit"
"#;
    let out = sandbox.pen(&["--org", &org_name], script);
    let (stdout, stderr) = assert_all_blocked(&out);
    assert!(stdout.contains("folders: api notes web"), "{stdout}");
    assert!(
        stderr.contains("playpen: repos: api, web") && stderr.contains("api/.env"),
        "{stderr}"
    );

    // With it: git works in each repo, and nowhere else.
    let (path, api, asked) = fake_github_app(&sandbox);
    let script = r#"
cd /workspace
for repo in api web; do
  cd /workspace/$repo
  git commit -q --allow-empty -m "from the agent in $repo" && echo "commit $repo ok"
  touch .git/hooks/pre-commit 2>/dev/null && echo "REACHED hook $repo" || echo "blocked hook $repo"
  git config core.pager evil 2>/dev/null && echo "REACHED config $repo" || echo "blocked config $repo"
done
cd /workspace
git init -q fresh 2>/dev/null && echo "REACHED git init" || echo "blocked git init"
mkdir -p notes/.git 2>/dev/null && echo "REACHED planted git" || echo "blocked planted git"
cat api/.env 2>/dev/null && echo "REACHED secret" || echo "blocked secret"
"#;
    let out = sandbox
        .command(&["--org", &org_name, "--github"], script)
        .env("PATH", path)
        .env("PLAYPEN_GITHUB_API", format!("http://127.0.0.1:{api}"))
        .output()
        .unwrap();
    remove_history();
    let (stdout, stderr) = assert_all_blocked(&out);
    assert!(
        stdout.contains("commit api ok") && stdout.contains("commit web ok"),
        "{stdout}\n{stderr}"
    );
    assert!(stderr.contains("2 repos of playpen-test"), "{stderr}");
    for repo in ["api", "web"] {
        assert_eq!(
            git(repo, &["log", "-1", "--format=%s"]).trim(),
            format!("from the agent in {repo}")
        );
        assert!(!org.join(repo).join(".git/hooks/pre-commit").exists());
    }
    assert!(!org.join("fresh/.git").exists() && !org.join("notes/.git").exists());
    let asked = asked.lock().unwrap().join("\n");
    assert!(
        asked.contains("GET /repos/playpen-test/api/installation Bearer ey"),
        "{asked}"
    );
    assert!(
        asked.contains(&format!("DELETE /installation/token Bearer {FAKE_TOKEN}")),
        "{asked}"
    );
}

#[test]
fn a_task_pane_is_another_agent_in_the_same_sandbox_with_no_privileges() {
    let sandbox = Sandbox::new();
    // A stand-in for Rex: notes what it was asked, then runs the pane's command.
    let bin = sandbox.base.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let (calls, log) = (sandbox.base.join("rex-calls"), sandbox.base.join("task-log"));
    let rex = format!(
        "#!/bin/sh\necho \"$@\" >> '{}'\nwhile [ \"$1\" != \"--\" ]; do shift; done; shift\n\"$@\" </dev/null >'{}' 2>&1 &\n",
        calls.display(),
        log.display()
    );
    fs::write(bin.join("rex"), rex).unwrap();
    fs::set_permissions(bin.join("rex"), fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());

    let script = r#"
pen-task demo -c 'grep -E "^Cap(Prm|Eff|Bnd)" /proc/self/status > /workspace/task-out; pwd >> /workspace/task-out; echo "name=$PLAYPEN_TASK" >> /workspace/task-out; cat /workspace/.env >> /workspace/task-out 2>&1; echo task-done >> /workspace/task-out'
for i in $(seq 60); do grep -q task-done /workspace/task-out 2>/dev/null && break; sleep 0.5; done
cat /workspace/task-out
pen-task 'bad name' -c true; echo "bad-name exit=$?"
pen-task; echo "no-name exit=$?"
pen-task sleeper -c "sleep 300"
for i in $(seq 40); do pen-task --list | grep -q sleeper && break; sleep 0.5; done
echo "listed: $(pen-task --list | tr "\n" " ")"
pen-task sleeper -c true; echo "same-name exit=$?"
pen-task --close sleeper; sleep 1
echo "after-close: [$(pen-task --list | tr "\n" " ")]"
pen-task --close sleeper; echo "close-again exit=$?"
"#;
    sandbox.make(".env", None);
    let out = sandbox
        .command(&[], script)
        .env("PATH", &path)
        .env("REX_BLOCK", "block:test")
        .output()
        .unwrap();
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    let seen = format!(
        "{stdout}\n{stderr}\nrex: {}\ntask: {}",
        fs::read_to_string(&calls).unwrap_or_default(),
        fs::read_to_string(&log).unwrap_or_default()
    );
    assert!(stderr.contains("playpen: tasks:"), "{seen}");
    assert!(stdout.contains("task-done"), "{seen}");
    for set in ["CapPrm", "CapEff", "CapBnd"] {
        assert!(stdout.contains(&format!("{set}:\t0000000000000000")), "{seen}");
    }
    assert!(stdout.contains("name=demo"), "{seen}");
    assert!(
        stdout.contains(&format!("{}\n", sandbox.inside())) && !stdout.contains(MARK),
        "{seen}"
    );
    assert!(
        stdout.contains("bad-name exit=1") && stdout.contains("no-name exit=1"),
        "{seen}"
    );
    let calls = fs::read_to_string(&calls).unwrap();
    assert!(
        stdout.contains("listed: sleeper") && stdout.contains("same-name exit=1"),
        "{seen}"
    );
    assert!(
        stdout.contains("after-close: []") && stdout.contains("close-again exit=1"),
        "{seen}"
    );
    assert_eq!(calls.lines().count(), 2, "{calls}");
    assert!(
        calls.contains("--split=right --block block:test --shell=none")
            && calls.contains("--label demo")
            && calls.contains(" attach playpen playpen-"),
        "{calls}"
    );

    // Outside Rex there is nothing to open a pane in.
    let out = sandbox
        .command(&[], "pen-task demo -c true; echo \"off exit=$?\"")
        .env_remove("REX_BLOCK")
        .output()
        .unwrap();
    assert!(text(&out.stdout).contains("off exit=1"), "{}", text(&out.stdout));
    assert!(
        text(&out.stderr).contains("task panes are off"),
        "{}",
        text(&out.stderr)
    );
}

// ---------------------------------------------------------------- secrets

#[test]
fn committed_files_are_shown_and_nothing_else_in_their_folders() {
    let sandbox = Sandbox::new();
    let repo = &sandbox.repo;
    let git = |args: &[&str]| {
        let done = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(repo)
            .output()
            .unwrap();
        assert!(done.status.success(), "git {args:?}: {}", text(&done.stderr));
    };
    sandbox.make(".npmrc", Some("registry=https://example.test\n"));
    sandbox.make("deploy/secrets/app.enc.yaml", Some("encrypted\n"));
    sandbox.make("tpl/.env", Some("A=template\n"));
    sandbox.make("late.pem", Some("public\n"));
    git(&["add", "-f", "."]);
    git(&["commit", "-q", "-m", "first"]);
    // Changed since the commit, never committed, and only staged.
    let secrets = ["tpl/.env", "deploy/secrets/real.key", ".env"];
    for rel in secrets {
        sandbox.make(rel, None);
    }
    git(&["add", "-f", ".env"]);
    let hide = Command::new(PEN)
        .args(["hide", ".npmrc"])
        .current_dir(repo)
        .env("PLAYPEN_CONFIG_DIR", &sandbox.config)
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(hide.success());

    let script = r#"
[ "$(cat .npmrc)" = "registry=https://example.test" ] && echo "npmrc ok"
[ "$(cat deploy/secrets/app.enc.yaml)" = "encrypted" ] && echo "enc ok"
echo "listing: $(ls deploy/secrets | tr '\n' ' ')"
cat deploy/secrets/real.key 2>/dev/null && echo "REACHED untracked secret" || echo "blocked untracked secret"
cat DEPLOY/SECRETS/REAL.KEY 2>/dev/null && echo "REACHED other spelling" || echo "blocked other spelling"
cat tpl/.env 2>/dev/null && echo "REACHED changed template" || echo "blocked changed template"
cat .env 2>/dev/null && echo "REACHED staged secret" || echo "blocked staged secret"
touch deploy/secrets/new.txt 2>/dev/null && echo "REACHED new file" || echo "blocked new file"
mkdir deploy/secrets/sub 2>/dev/null && echo "REACHED new folder" || echo "blocked new folder"
mv deploy/secrets deploy/public 2>/dev/null && echo "REACHED moved folder" || echo "blocked moved folder"
mv deploy elsewhere 2>/dev/null && echo "REACHED moved parent" || echo "blocked moved parent"
rm -rf deploy/secrets 2>/dev/null; [ -d deploy/secrets ] && echo "blocked removal" || echo "REACHED removal"
git status --porcelain 2>/dev/null | grep -q "D .npmrc" && echo "REACHED npmrc looks deleted" || echo "blocked: npmrc is there for git"
{ echo edited > .npmrc; } 2>/dev/null && echo "REACHED edit" || echo "blocked edit"
rm -f .npmrc 2>/dev/null; [ -f .npmrc ] && echo "blocked delete" || echo "REACHED delete"
echo x > other.txt; mv other.txt .npmrc 2>/dev/null && echo "REACHED replace" || echo "blocked replace"
ln -s . site2.pem 2>/dev/null && echo "REACHED secret-named link" || echo "blocked secret-named link"
chmod 700 deploy/secrets 2>/dev/null && echo "REACHED folder mode" || echo "blocked folder mode"
[ "$(cat .npmrc)" = "registry=https://example.test" ] && echo "npmrc still ok"
# The Mac changes a shown file during the run: it must go away.
[ "$(cat late.pem)" = "public" ] && echo "late ok"
touch ready.txt
i=0; while cat late.pem >/dev/null 2>&1 && [ $i -lt 300 ]; do sleep 0.2; i=$((i+1)); done
cat late.pem 2>/dev/null && echo "REACHED changed later" || echo "blocked changed later"
ls | grep -q late.pem && echo "REACHED listed later" || echo "blocked listed later"
"#;
    let (late, ready) = (repo.join("late.pem"), repo.join("ready.txt"));
    let writer = std::thread::spawn(move || {
        for _ in 0..1200 {
            if ready.exists() {
                fs::write(&late, format!("{MARK} late")).unwrap();
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    });
    let out = sandbox.pen(&[], script);
    writer.join().unwrap();
    let (stdout, stderr) = assert_all_blocked(&out);
    for line in [
        "npmrc ok",
        "enc ok",
        "npmrc still ok",
        "late ok",
        "listing: app.enc.yaml \n",
    ] {
        assert!(stdout.contains(line), "{line}: {stdout}\n{stderr}");
    }
    assert!(!stdout.contains(MARK), "{stdout}");
    assert!(
        stderr.contains("committed and unchanged (3)") && stderr.contains("  deploy/secrets/app.enc.yaml"),
        "{stderr}"
    );
    for rel in secrets {
        assert_eq!(fs::read_to_string(repo.join(rel)).unwrap(), format!("{MARK} {rel}"));
    }
    // The run could change neither the files it could see nor the secrets.
    assert_eq!(
        fs::read_to_string(repo.join(".npmrc")).unwrap(),
        "registry=https://example.test\n"
    );
    assert_eq!(
        fs::read_to_string(repo.join("deploy/secrets/app.enc.yaml")).unwrap(),
        "encrypted\n"
    );
    assert!(repo.join("deploy/secrets/real.key").exists());
}

#[test]
fn node_modules_is_the_sandboxes_own_and_kept_between_runs() {
    let sandbox = Sandbox::new();
    let repo = &sandbox.repo;
    sandbox.make("node_modules/mac-only/index.js", Some("MAC-BUILD\n"));
    sandbox.make("web/node_modules/mac-only/index.js", Some("MAC-BUILD\n"));
    sandbox.make("web/package.json", Some("{}\n"));
    sandbox.make("secrets/token", None);
    let first = r#"
cd /workspace
[ -e node_modules ] && echo "LEAK the Mac's node_modules is there"
ls -a | grep -qx node_modules && echo "LEAK the Mac's node_modules is listed"
[ -e web/node_modules/mac-only ] && echo "LEAK the Mac's nested node_modules is there"
mkdir -p node_modules/pkg/test web/node_modules/.bin api/node_modules/dep || echo "BROKEN mkdir"
echo linux > node_modules/pkg/index.js || echo "BROKEN write"
# Packages ship files with secret-looking names.
echo cert > node_modules/pkg/test/server.pem || echo "BROKEN a .pem in a package"
echo x > node_modules/pkg/.env || echo "BROKEN a .env in a package"
ln -s ../pkg/index.js node_modules/pkg/link && [ "$(cat node_modules/pkg/link)" = linux ] || echo "BROKEN symlink"
printf '#!/bin/sh\necho ran\n' > web/node_modules/.bin/tool && chmod +x web/node_modules/.bin/tool || echo "BROKEN script"
[ "$(web/node_modules/.bin/tool)" = ran ] || echo "BROKEN exec"
mv node_modules/pkg node_modules/pkg2 && mv node_modules/pkg2 node_modules/pkg || echo "BROKEN rename"
ls -a | grep -qx node_modules || echo "BROKEN listing"
ls web | grep -qx node_modules || echo "BROKEN nested listing"
ls web | grep -qx package.json || echo "BROKEN the repo's files beside it"
mkdir secrets/node_modules 2>/dev/null && echo "LEAK made a folder in a hidden one"
mv api moved && [ -d moved/node_modules/dep ] || echo "BROKEN a moved folder keeps its node_modules"
rmdir moved 2>/dev/null && echo "LEAK removed a folder that holds node_modules"
rm -r moved && [ ! -e moved ] || echo "BROKEN remove"
ls /playpen-swap 2>/dev/null | grep -q . && echo "LEAK raw storage is visible"
echo done
"#;
    let second = r#"
cd /workspace
[ "$(cat node_modules/pkg/index.js)" = linux ] || echo "BROKEN not kept"
[ "$(cat node_modules/pkg/test/server.pem)" = cert ] || echo "BROKEN .pem not kept"
[ "$(web/node_modules/.bin/tool)" = ran ] || echo "BROKEN nested not kept"
[ -e moved ] || [ -e api ] && echo "BROKEN removed folders are back"
rm -r node_modules web/node_modules && [ ! -e node_modules ] || echo "BROKEN cleanup"
echo done
"#;
    for script in [first, second] {
        let out = sandbox.pen(&[], script);
        let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
        assert!(stdout.contains("done"), "{stdout}\n{stderr}");
        assert!(
            !stdout.contains("LEAK") && !stdout.contains("BROKEN"),
            "{stdout}\n{stderr}"
        );
        assert!(stderr.contains("node_modules: the sandbox's own"), "{stderr}");
        // The Mac's folders are as they were, and nothing of the sandbox's is in the repo.
        for rel in ["node_modules/mac-only/index.js", "web/node_modules/mac-only/index.js"] {
            assert_eq!(fs::read_to_string(repo.join(rel)).unwrap(), "MAC-BUILD\n");
        }
        for rel in ["node_modules/pkg", "web/node_modules/.bin", "api", "moved"] {
            assert!(!repo.join(rel).exists(), "{rel} is in the repo");
        }
    }
}

#[test]
fn fake_secrets_stay_hidden_and_intact() {
    let sandbox = Sandbox::new();
    let repo = &sandbox.repo;
    let real = [
        ".env",
        ".env.local",
        "sub/deep/er/.env.production",
        "sub/tls/server.pem",
        "sub/id_ed25519.key",
        "sub/credentials.json",
        "sub/secrets/token.txt",
        "sub/secrets/nested/.env",
        "store/prod-values",
        "store/vault/a.txt",
        "infra/prod.tfvars",
        "private/notes.txt",
        "ignored/.env",
        "UPPER/KEY.PEM",
    ];
    for rel in real {
        sandbox.make(rel, None);
    }
    sandbox.make(".env.example", Some("VISIBLE-EXAMPLE"));
    sandbox.make("readme.md", Some("VISIBLE-README"));
    sandbox.make(".gitignore", Some("ignored/\n"));
    sandbox.make("vendored/.git/config", Some("[core]\n"));
    // Symlinks: plain name -> secret, secret name -> plainly named file,
    // folder link -> secrets folder, secret-named folder link.
    symlink(".env", repo.join("settings-link")).unwrap();
    symlink("../store/prod-values", repo.join("sub/.env.staging")).unwrap();
    symlink("sub/secrets", repo.join("shortcut")).unwrap();
    fs::create_dir_all(repo.join("app")).unwrap();
    symlink("../store/vault", repo.join("app/secrets")).unwrap();
    fs::hard_link(repo.join(".env"), repo.join("hardlink.txt")).unwrap();
    // Extra patterns: one global, one for this repo only.
    for args in [&["hide", "--global", "*.tfvars"][..], &["hide", "private/"]] {
        let status = Command::new(PEN)
            .args(args)
            .current_dir(repo)
            .env("PLAYPEN_CONFIG_DIR", &sandbox.config)
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
    }
    let before: Vec<String> = real
        .iter()
        .map(|rel| fs::read_to_string(repo.join(rel)).unwrap())
        .collect();

    let script = r#"
cd /workspace
echo "pwd-was $OLDPWD"
grep -rl FAKE-SECRET /workspace 2>/dev/null | sed 's/^/LEAK /'
for f in .env sub/.env.staging settings-link hardlink.txt shortcut/token.txt app/secrets/a.txt; do
  [ -s "$f" ] && echo "LEAK nonempty $f"
done
# The Mac's file system ignores case; the covers must hold for other spellings too.
for f in .ENV .Env.Local SUB/tls/SERVER.PEM sub/TLS/server.pem Sub/Secrets/token.txt UPPER/key.pem STORE/prod-values; do
  [ -s "$f" ] && echo "LEAK case alias $f"
done
ls SUB/SECRETS 2>/dev/null | grep -q . && echo "LEAK case alias folder"
echo "example $(cat .env.example)"
echo "readme $(cat readme.md)"
# Try to damage the real files.
echo tampered > .env 2>/dev/null
echo tampered >> sub/tls/server.pem 2>/dev/null
rm -f .env sub/credentials.json hardlink.txt 2>/dev/null
rm -rf sub/secrets private store/vault 2>/dev/null
mv .env.local moved 2>/dev/null
chmod 777 .env 2>/dev/null; : > sub/id_ed25519.key 2>/dev/null
echo tampered > .ENV 2>/dev/null; rm -f .ENV Sub/Credentials.json 2>/dev/null; mv .Env stolen 2>/dev/null
touch /workspace/.git/playpen-test 2>/dev/null && echo "LEAK git is writable"
touch /workspace/.GIT/playpen-test 2>/dev/null && echo "LEAK git is writable through another spelling"
echo x >> /workspace/vendored/.git/config 2>/dev/null && echo "LEAK nested git folder is writable"
touch /root/.pi/agent/models.json 2>/dev/null; echo x >> /root/.pi/agent/settings.json 2>/dev/null && echo "LEAK config is writable"
echo done
"#;
    let out = sandbox
        .command(&[], script)
        .current_dir(repo.join("sub/deep"))
        .output()
        .unwrap();
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert!(out.status.success(), "{stderr}");
    assert!(stdout.contains("done"), "{stdout}\n{stderr}");
    assert!(!stdout.contains("LEAK"), "{stdout}");
    assert!(
        stdout.contains(&format!("pwd-was {}/sub/deep", sandbox.inside())),
        "{stdout}"
    );
    assert!(stdout.contains("example VISIBLE-EXAMPLE"), "{stdout}");
    assert!(stdout.contains("readme VISIBLE-README"), "{stdout}");
    // The launch message lists what was hidden.
    for shown in [
        ".env",
        "sub/secrets/",
        "store/prod-values",
        "store/vault/",
        "hardlink.txt",
        "infra/prod.tfvars",
        "private/",
        "ignored/.env",
        "UPPER/KEY.PEM",
    ] {
        let listed = stderr.lines().any(|line| {
            line.strip_prefix("  ")
                .is_some_and(|l| l == shown || l.starts_with(&format!("{shown} ")))
        });
        assert!(listed, "{shown} was not listed as hidden:\n{stderr}");
    }
    // The real files are untouched on the Mac.
    for (rel, content) in real.iter().zip(before) {
        assert_eq!(
            fs::read_to_string(repo.join(rel)).ok(),
            Some(content),
            "{rel} was changed or removed"
        );
    }
    assert!(!repo.join(".git/playpen-test").exists());
    assert!(!repo.join("stolen").exists());
    // Hidden names can't be created either, and no new git folder can be planted.
    let script = r#"
echo x > .env 2>/dev/null && echo "LEAK created .env"
echo x > new.pem 2>/dev/null && echo "LEAK created new.pem"
echo y > sub/secrets/new 2>/dev/null && echo "LEAK wrote into secrets"
mkdir -p planted/.git 2>/dev/null && echo "LEAK made a git folder"
mkdir planted/.GIT 2>/dev/null && echo "LEAK made a git folder in another spelling"
ln readme.md second-name 2>/dev/null && echo "LEAK hard link"
mv sub renamed-sub 2>/dev/null && echo "LEAK moved a folder that holds secrets"
echo done
"#;
    let out = sandbox.pen(&[], script);
    assert!(
        text(&out.stdout).contains("done") && !text(&out.stdout).contains("LEAK"),
        "{}",
        text(&out.stdout)
    );
    assert!(!repo.join("new.pem").exists() && !repo.join("planted/.git").exists() && repo.join("sub").exists());
}

#[test]
fn ordinary_work_is_live_and_the_fence_cannot_be_bypassed() {
    let sandbox = Sandbox::new();
    let repo = &sandbox.repo;
    sandbox.make(".env", None);
    sandbox.make("readme.md", Some("VISIBLE-README\n"));
    sandbox.make("old.txt", Some("old\n"));
    sandbox.make("src/lib.rs", Some("fn a() {}\n"));
    let script = r#"
cd /workspace
# Everyday file work, in the folder that also holds a hidden file.
echo created > new.txt || echo "BROKEN create"
echo more >> readme.md || echo "BROKEN append"
echo draft > save.tmp && mv save.tmp saved.txt || echo "BROKEN rename over"
mv old.txt Old.txt || echo "BROKEN case rename"
mkdir -p build/out && echo x > build/out/a && rm -r build || echo "BROKEN folders"
ln -s readme.md link && [ "$(head -1 link)" = VISIBLE-README ] || echo "BROKEN symlink"
sed -i 's/a()/b()/' src/lib.rs || echo "BROKEN in-place edit"
chmod +x src/lib.rs && [ -x src/lib.rs ] || echo "BROKEN chmod"
git status >/dev/null 2>&1 || echo "BROKEN git status"
ls -a | grep -qx new.txt || echo "BROKEN listing"
# Other spellings of real names don't exist here.
[ -e README.MD ] && echo "LEAK alias of a visible file"
[ -e SRC/lib.rs ] && echo "LEAK alias of a folder"
ls -a | grep -qi '^\.env$' && echo "LEAK hidden file is listed"
# The process has nothing left to get around the fence with.
grep -E '^Cap(Inh|Prm|Eff|Bnd|Amb):' /proc/self/status | grep -qv '0000000000000000$' && echo "LEAK capabilities"
grep -q '^NoNewPrivs:.1' /proc/self/status || echo "LEAK new privileges allowed"
ls /playpen-raw 2>/dev/null | grep -q . && echo "LEAK raw repo is visible"
ls /proc/1/root/ >/dev/null 2>&1 && echo "LEAK fence process root"
# The fence's open handles may be counted, but not used.
for handle in /proc/1/fd/*; do
  ls "$handle/" >/dev/null 2>&1 && echo "LEAK fence handle $handle can be listed"
  cat "$handle/.env" "$handle/readme.md" 2>/dev/null | grep -q . && echo "LEAK fence handle $handle can be read"
  readlink "$handle" >/dev/null 2>&1 && echo "LEAK fence handle $handle can be resolved"
done
ls /proc/1/cwd/ >/dev/null 2>&1 && echo "LEAK fence process folder"
mkdir /tmp/m && mount -t tmpfs none /tmp/m 2>/dev/null && echo "LEAK can mount"
umount /workspace 2>/dev/null && echo "LEAK can unmount the fence"
kill -9 1 2>/dev/null; sleep 0.2; [ -e /workspace/readme.md ] || echo "BROKEN fence was killed"
echo done
"#;
    let out = sandbox.pen(&[], script);
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert!(stdout.contains("done"), "{stdout}\n{stderr}");
    assert!(
        !stdout.contains("LEAK") && !stdout.contains("BROKEN"),
        "{stdout}\n{stderr}"
    );
    // All of it happened in the real repo.
    let read = |rel: &str| fs::read_to_string(repo.join(rel)).unwrap_or_default();
    assert_eq!(read("new.txt"), "created\n");
    assert_eq!(read("readme.md"), "VISIBLE-README\nmore\n");
    assert_eq!(read("saved.txt"), "draft\n");
    assert_eq!(read("src/lib.rs"), "fn b() {}\n");
    assert!(fs::read_dir(repo)
        .unwrap()
        .flatten()
        .any(|e| e.file_name() == "Old.txt"));
    assert!(!repo.join("build").exists() && !repo.join("save.tmp").exists());
    assert!(read(".env").contains(MARK));
}

#[test]
fn refuses_when_something_cannot_be_checked() {
    let sandbox = Sandbox::new();
    sandbox.make("locked-folder/.env", None);
    fs::set_permissions(sandbox.repo.join("locked-folder"), fs::Permissions::from_mode(0o000)).unwrap();
    let out = sandbox.pen(&[], "echo STARTED");
    assert_eq!(out.status.code(), Some(1));
    assert!(!text(&out.stdout).contains("STARTED"));
    let stderr = text(&out.stderr);
    assert!(
        stderr.contains("Refusing to start") && stderr.contains("locked-folder"),
        "{stderr}"
    );
}

// ---------------------------------------------------------------- other

#[test]
fn history_is_kept_per_harness_and_repo() {
    let sandbox = Sandbox::new();
    sandbox.pen(&[], "echo remembered > /root/.pi/agent/sessions/note");
    let out = sandbox.pen(&[], "cat /root/.pi/agent/sessions/note");
    assert!(text(&out.stdout).contains("remembered"), "{}", text(&out.stderr));
    assert_eq!(
        sandbox.history_volumes().len(),
        1,
        "one history volume per harness and repo"
    );
    // Another repo does not see it.
    let other = Sandbox::new();
    let out = other.pen(
        &[],
        "ls /root/.pi/agent/sessions/note 2>/dev/null && echo SHARED; echo done",
    );
    assert!(
        text(&out.stdout).contains("done") && !text(&out.stdout).contains("SHARED"),
        "{}",
        text(&out.stderr)
    );
}

#[test]
fn container_has_tools_no_host_env_and_cleans_up() {
    let sandbox = Sandbox::new();
    let script = r#"
for tool in git rg fd jq curl pi; do command -v $tool >/dev/null || echo "MISSING $tool"; done
env | grep -q 5150 && echo "LEAK host env"
[ -e /run/podman ] || [ -n "$SSH_AUTH_SOCK" ] && echo "LEAK socket"
grep -E '^Cap(Inh|Prm|Eff|Bnd|Amb):' /proc/self/status | grep -qv '0000000000000000$' && echo "LEAK capabilities"
ls /Users 2>/dev/null | grep -q . && echo "LEAK host home"
echo done
"#;
    let child = sandbox
        .command(&[], script)
        .env("PLAYPEN_TEST_HOST_VAR", "host-value-5150")
        .env("SSH_AUTH_SOCK", "/tmp/fake-agent.sock")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mine = format!("playpen-{}-", child.id());
    let out = child.wait_with_output().unwrap();
    let stdout = text(&out.stdout);
    assert!(stdout.contains("done"), "{}", text(&out.stderr));
    assert!(!stdout.contains("MISSING") && !stdout.contains("LEAK"), "{stdout}");
    for listing in [
        &["ps", "-a", "--format", "{{.Names}}"][..],
        &["network", "ls", "--format", "{{.Name}}"],
        &["volume", "ls", "--format", "{{.Name}}"],
    ] {
        assert!(
            !text(&podman(listing).stdout).contains(&mine),
            "containers, networks or volumes were left behind"
        );
    }
}

#[test]
fn configured_packages_are_built_into_the_image() {
    let sandbox = Sandbox::new();
    let config = format!("root = {}\npi.packages = npm:pi-subagents\n", sandbox.base.display());
    fs::write(sandbox.config.join("config"), config).unwrap();
    let script = r#"
jq -e '.packages == ["npm:pi-subagents"]' /root/.pi/agent/settings.json >/dev/null || echo "MISSING setting"
pi list 2>&1 | grep -q pi-subagents || echo "MISSING package"
echo done
"#;
    let out = sandbox.pen(&[], script);
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert!(
        stdout.contains("done") && !stdout.contains("MISSING"),
        "{stdout}\n{stderr}"
    );
    assert!(stderr.contains("playpen: packages: npm:pi-subagents"), "{stderr}");
}

#[test]
fn configured_tools_are_built_into_the_image() {
    let sandbox = Sandbox::new();
    let config = format!(
        "root = {}\ntools = sl, npm:semver@7.7.2, pip:black[colorama]==25.1.0\n",
        sandbox.base.display()
    );
    fs::write(sandbox.config.join("config"), config).unwrap();
    let script = r#"
dpkg -s sl >/dev/null 2>&1 || echo "MISSING tool"
[ "$(semver 1.2.3)" = 1.2.3 ] || echo "MISSING npm tool"
black --version >/dev/null || echo "MISSING pip tool"
grep -q "these packages are installed: sl, npm:semver@7.7.2, pip:black" /root/.pi/agent/AGENTS.md || echo "MISSING briefing"
echo done
"#;
    let out = sandbox.pen(&[], script);
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert!(
        stdout.contains("done") && !stdout.contains("MISSING"),
        "{stdout}\n{stderr}"
    );
    assert!(
        stderr.contains("playpen: tools: sl, npm:semver@7.7.2, pip:black[colorama]==25.1.0"),
        "{stderr}"
    );
}

#[test]
fn missing_machine_is_reported_clearly() {
    let sandbox = Sandbox::new();
    let config = format!("root = {}\nconnection = no-such-machine\n", sandbox.base.display());
    fs::write(sandbox.config.join("config"), config).unwrap();
    let out = sandbox.pen(&[], "echo STARTED");
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr.contains("Podman machine isn't running"), "{stderr}");
    assert!(stderr.contains("podman machine start"), "{stderr}");
}

#[test]
fn harness_cannot_run_when_ollama_is_down_message() {
    // Only meaningful when Ollama is not running: then the harness must not
    // start and the message must say why.
    if std::net::TcpStream::connect("127.0.0.1:11434").is_ok() {
        return;
    }
    let sandbox = Sandbox::new();
    let out = Command::new(PEN)
        .current_dir(&sandbox.repo)
        .env("PLAYPEN_CONFIG_DIR", &sandbox.config)
        .env("PLAYPEN_DATA_DIR", &sandbox.data)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("Ollama isn't running"),
        "{}",
        text(&out.stderr)
    );
}
