//! `--github`: a GitHub token for the run that works on this repo only.
//!
//! A GitHub App's private key (from 1Password, kept in this process) signs a
//! request for an installation token limited to the repo. The gateway hands
//! that token to the agent's `gh` and git. It is replaced before it expires
//! and revoked when the run ends.

use crate::config::Conf;
use crate::error::{fail, Fail, Res};
use crate::paths::config_file;
use crate::providers::read_key;
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The only hosts the agent can reach through the gateway's proxy.
pub(crate) const HOSTS: [&str; 2] = ["github.com", "api.github.com"];

/// Tokens last an hour; a new one is made this long after the last.
const REFRESH: Duration = Duration::from_secs(50 * 60);
const RETRY: Duration = Duration::from_secs(60);

/// What is needed to make tokens for one repo.
pub(crate) struct App {
    api: String,
    id: String,
    key: EncodingKey,
    owner: String,
    /// The repos a token is for; never empty.
    repos: Vec<String>,
}

/// `owner` and `repo` from a github.com remote URL.
fn parse_remote(url: &str) -> Option<(String, String)> {
    let rest = ["https://github.com/", "git@github.com:", "ssh://git@github.com/"]
        .iter()
        .find_map(|prefix| url.strip_prefix(prefix))?;
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    let (owner, repo) = rest.strip_suffix(".git").unwrap_or(rest).split_once('/')?;
    let plain = |name: &str| {
        !name.is_empty()
            && !name.starts_with('-')
            && name != "."
            && name != ".."
            && name.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
    };
    (plain(owner) && plain(repo)).then(|| (owner.to_string(), repo.to_string()))
}

/// One value from the repo's git config (or the user's own), if set.
fn git_config(root: &Path, name: &str) -> Option<String> {
    let out = Command::new("git")
        .arg("--git-dir")
        .arg(root.join(".git"))
        .args(["config", "--get", name])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let value = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !value.is_empty()).then_some(value)
}

/// The name and email commits are made with here, for the agent's commits.
pub(crate) fn identity(root: &Path) -> Vec<(String, String)> {
    ["user.name", "user.email"]
        .iter()
        .filter_map(|name| Some((name.to_string(), git_config(root, name)?)))
        .collect()
}

impl App {
    /// Read the settings, the `origin` of each repo in `dirs` and the app's
    /// key. With several repos, one without a GitHub `origin` is left out.
    pub(crate) fn load(conf: &Conf, dirs: &[PathBuf]) -> Res<App> {
        let Some(id) = conf.get("github.app").filter(|id| !id.is_empty()) else {
            return Err(fail!(
                "--github needs a GitHub App (see the README). Add to {}:\n  \
                 github.app = <the app's client ID>\n  github.key = op://<vault>/<item>/<its private key>",
                config_file().display()
            ));
        };
        let mut owner: Option<String> = None;
        let mut repos: Vec<String> = Vec::new();
        for dir in dirs {
            match git_config(dir, "remote.origin.url").as_deref().and_then(parse_remote) {
                Some((its_owner, repo)) => {
                    let owner = owner.get_or_insert_with(|| its_owner.clone());
                    if !owner.eq_ignore_ascii_case(&its_owner) {
                        return Err(fail!(
                            "--github: the repos here belong to more than one GitHub owner ({owner}, {its_owner}); \
                             a token covers one."
                        ));
                    }
                    if !repos.contains(&repo) {
                        repos.push(repo);
                    }
                }
                None if dirs.len() == 1 => {
                    return Err(fail!("--github: this repo's `origin` is not a github.com repo."))
                }
                None => eprintln!(
                    "playpen: {} has no github.com `origin`; the agent can't push it",
                    dir.file_name().unwrap_or_default().to_string_lossy()
                ),
            }
        }
        let owner = owner.ok_or_else(|| fail!("--github: no repo here has a github.com `origin`."))?;
        let pem = read_key("github", conf)?;
        let key = EncodingKey::from_rsa_pem(pem.as_bytes())
            .map_err(|_| fail!("--github: `github.key` is not a GitHub App private key (a .pem file's content)."))?;
        // Tests point this at a stand-in.
        let api = std::env::var("PLAYPEN_GITHUB_API").unwrap_or_else(|_| "https://api.github.com".to_string());
        Ok(App {
            api,
            id: id.clone(),
            key,
            owner,
            repos,
        })
    }

    /// What the tokens are for, in words: `owner/repo`, or `3 repos of owner`.
    pub(crate) fn repo(&self) -> String {
        match &self.repos[..] {
            [one] => format!("{}/{one}", self.owner),
            many => format!("{} repos of {}", many.len(), self.owner),
        }
    }

    /// Call the GitHub API. Returns the status and the answer.
    fn call(&self, method: &str, path: &str, bearer: &str, body: Option<Value>) -> Res<(u16, Value)> {
        let request = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(20))
            .build()
            .request(method, &format!("{}{path}", self.api))
            .set("Authorization", &format!("Bearer {bearer}"))
            .set("Accept", "application/vnd.github+json")
            .set("X-GitHub-Api-Version", "2022-11-28")
            .set("User-Agent", "playpen");
        let answer = match body {
            Some(body) => request.send_string(&body.to_string()),
            None => request.call(),
        };
        let response = match answer {
            Ok(response) | Err(ureq::Error::Status(_, response)) => response,
            Err(error) => return Err(fail!("GitHub could not be reached: {error}")),
        };
        let status = response.status();
        let text = response.into_string().unwrap_or_default();
        Ok((status, serde_json::from_str(&text).unwrap_or(Value::Null)))
    }

    /// A proof, signed with the app's key, that a request comes from the app.
    /// It lasts minutes.
    fn jwt(&self) -> Res<String> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let claims = json!({ "iat": now.saturating_sub(60), "exp": now + 540, "iss": self.id });
        jsonwebtoken::encode(&Header::new(Algorithm::RS256), &claims, &self.key)
            .map_err(|e| fail!("--github: could not sign with the app's key: {e}"))
    }

    /// The app's installation on these repos, from GitHub's answer.
    fn installation(&self, status: u16, answer: &Value) -> Res<u64> {
        match (status, answer["id"].as_u64()) {
            (200, Some(id)) => Ok(id),
            (404, _) => Err(fail!("--github: the GitHub App is not installed on {}.", self.repo())),
            (401, _) => Err(fail!(
                "--github: GitHub refused the app's key ({}). Check `github.app` and `github.key`.",
                said(answer)
            )),
            _ => Err(fail!("--github: GitHub answered {status}: {}", said(answer))),
        }
    }

    /// A new token that works on these repos only.
    fn mint(&self) -> Res<String> {
        let jwt = self.jwt()?;
        let path = format!("/repos/{}/{}/installation", self.owner, self.repos[0]);
        let (status, answer) = self.call("GET", &path, &jwt, None)?;
        let installation = self.installation(status, &answer)?;
        let path = format!("/app/installations/{installation}/access_tokens");
        let (status, answer) = self.call("POST", &path, &jwt, Some(json!({ "repositories": self.repos })))?;
        token(status, &answer)
    }

    fn revoke(&self, token: &str) -> bool {
        matches!(self.call("DELETE", "/installation/token", token, None), Ok((204, _)))
    }
}

/// GitHub's reason for an answer.
fn said(answer: &Value) -> String {
    answer["message"].as_str().unwrap_or("no reason given").to_string()
}

/// The token in GitHub's answer to a request for one.
fn token(status: u16, answer: &Value) -> Res<String> {
    match answer["token"].as_str() {
        // It goes to the gateway as one line of JSON, then into HTTP headers.
        Some(token) if status == 201 && !token.is_empty() && token.chars().all(|c| c.is_ascii_graphic()) => {
            Ok(token.to_string())
        }
        _ => Err(fail!("--github: GitHub gave no token ({status}: {}).", said(answer))),
    }
}

/// The run's tokens. Dropping it revokes them.
pub(crate) struct Access {
    app: Arc<App>,
    /// Tokens that may still work: the current one and the one before.
    live: Arc<Mutex<Vec<String>>>,
    refresher: Option<(mpsc::Sender<()>, JoinHandle<()>)>,
}

fn locked(live: &Mutex<Vec<String>>) -> std::sync::MutexGuard<'_, Vec<String>> {
    live.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Access {
    /// Make the first token.
    pub(crate) fn open(app: App) -> Res<(Access, String)> {
        let token = app.mint()?;
        let access = Access {
            app: Arc::new(app),
            live: Arc::new(Mutex::new(vec![token.clone()])),
            refresher: None,
        };
        Ok((access, token))
    }

    /// Until this is dropped, send the gateway (over its stdin) a new token
    /// before each one expires.
    pub(crate) fn keep_fresh(&mut self, mut gateway: ChildStdin) {
        let (stop, stopped) = mpsc::channel::<()>();
        let (app, live) = (Arc::clone(&self.app), Arc::clone(&self.live));
        let thread = std::thread::spawn(move || {
            // Wall-clock time, checked often: a sleeping Mac's timers stand still.
            let mut due = SystemTime::now() + REFRESH;
            while stopped.recv_timeout(Duration::from_secs(20)) == Err(mpsc::RecvTimeoutError::Timeout) {
                if SystemTime::now() < due {
                    continue;
                }
                match app.mint() {
                    Ok(token) => {
                        let line = json!({ "token": token }).to_string();
                        let sent = writeln!(gateway, "{line}").and_then(|()| gateway.flush());
                        let mut live = locked(&live);
                        live.push(token);
                        if live.len() > 2 {
                            live.remove(0); // expired by now
                        }
                        if sent.is_err() {
                            return; // the gateway is gone, and the run with it
                        }
                        due = SystemTime::now() + REFRESH;
                    }
                    Err(Fail(why)) => {
                        eprint!("\r\nplaypen: the GitHub token was not renewed, trying again in a minute. {why}\r\n");
                        due = SystemTime::now() + RETRY;
                    }
                }
            }
        });
        self.refresher = Some((stop, thread));
    }
}

impl Drop for Access {
    fn drop(&mut self) {
        if let Some((stop, thread)) = self.refresher.take() {
            drop(stop);
            // A refresher that panicked has nothing more to hand over.
            let _ = thread.join();
        }
        let tokens = std::mem::take(&mut *locked(&self.live));
        // Only the newest is sure to be still valid.
        let revoked = tokens
            .iter()
            .rev()
            .map(|token| self.app.revoke(token))
            .collect::<Vec<_>>();
        if revoked.first() == Some(&true) {
            eprintln!("playpen: GitHub token revoked");
        } else {
            eprintln!("playpen: the GitHub token could not be revoked; it stops working within the hour.");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jsonwebtoken::{DecodingKey, Validation};

    #[test]
    fn remotes_on_github_are_understood() {
        let pair = Some(("me".to_string(), "my.repo".to_string()));
        for url in [
            "git@github.com:me/my.repo.git",
            "https://github.com/me/my.repo",
            "https://github.com/me/my.repo.git",
            "https://github.com/me/my.repo/",
            "ssh://git@github.com/me/my.repo.git",
        ] {
            assert_eq!(parse_remote(url), pair, "{url}");
        }
    }

    /// An app key as `openssl` writes it, the format GitHub hands out, and
    /// the public half to check signatures with.
    fn app_key() -> (EncodingKey, DecodingKey) {
        let openssl = |args: &[&str], input: &[u8]| {
            let mut child = Command::new("openssl")
                .args(args)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(input).unwrap();
            let out = child.wait_with_output().unwrap();
            assert!(out.status.success(), "openssl {args:?}");
            out.stdout
        };
        let private = openssl(&["genrsa", "2048"], b"");
        let public = openssl(&["rsa", "-pubout"], &private);
        (
            EncodingKey::from_rsa_pem(&private).unwrap(),
            DecodingKey::from_rsa_pem(&public).unwrap(),
        )
    }

    fn app(key: EncodingKey) -> App {
        App {
            api: "http://unused".to_string(),
            id: "Iv1.test".to_string(),
            key,
            owner: "me".to_string(),
            repos: vec!["site".to_string(), "web".to_string()],
        }
    }

    #[test]
    fn requests_are_signed_as_the_app_with_its_key() {
        let (key, public) = app_key();
        let jwt = app(key).jwt().ok().unwrap();
        let mut check = Validation::new(Algorithm::RS256);
        check.set_issuer(&["Iv1.test"]);
        // The signature, the issuer, and that it has not expired.
        if let Err(error) = jsonwebtoken::decode::<Value>(&jwt, &public, &check) {
            panic!("{jwt}: {error}");
        }
    }

    #[test]
    fn a_refusal_from_github_is_an_error_naming_why() {
        let app = app(app_key().0);
        assert_eq!(app.installation(200, &json!({"id": 7})).ok(), Some(7));
        for (status, answer, message) in [
            (404, json!({}), "not installed on 2 repos of me"),
            (401, json!({"message": "bad key"}), "refused the app's key (bad key)"),
            (200, json!("not an object"), "GitHub answered 200: no reason given"),
            (500, json!({"message": "down"}), "GitHub answered 500: down"),
        ] {
            match app.installation(status, &answer) {
                Ok(id) => panic!("{message}: got {id}"),
                Err(Fail(why)) => assert!(why.contains(message), "{message}: {why}"),
            }
        }
    }

    #[test]
    fn only_a_plain_token_from_github_is_taken() {
        assert_eq!(
            token(201, &json!({"token": "ghs_FAKE1"})).ok().as_deref(),
            Some("ghs_FAKE1")
        );
        for (status, answer) in [
            (403, json!({"token": "ghs_FAKE1", "message": "no"})),
            (201, json!({})),
            (201, json!({"token": ""})),
            (201, json!({"token": "ghs_a\nb"})),
            (201, json!({"token": "ghs_a b"})),
        ] {
            match token(status, &answer) {
                Ok(token) => panic!("{answer}: got {token:?}"),
                Err(Fail(why)) => assert!(why.contains("GitHub gave no token"), "{why}"),
            }
        }
    }

    #[test]
    fn other_remotes_are_refused() {
        for url in [
            "https://gitlab.com/me/repo.git",
            "https://github.com.evil.example/me/repo",
            "https://token@github.com/me/repo",
            "git@github.com:me/repo/extra",
            "git@github.com:me/..",
            "git@github.com:/repo",
            "git@github.com:me/re po",
            "git@github.com:me/repo?x=1",
            "/srv/git/repo.git",
            "",
        ] {
            assert_eq!(parse_remote(url), None, "{url}");
        }
    }
}
