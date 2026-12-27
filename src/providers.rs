//! Model providers (providers.toml): loading, the health check, and keys.

use crate::config::Conf;
use crate::error::{fail, Fail, Res};
use crate::paths::{config_file, self_root};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::net::{TcpStream, ToSocketAddrs};
use std::process::{Command, Stdio};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Providers {
    pub(crate) default: String,
    pub(crate) providers: BTreeMap<String, Provider>,
    /// Servers that make images, each with a flag that adds it to a run
    /// beside the model provider.
    #[serde(default)]
    pub(crate) image_providers: BTreeMap<String, ImageProvider>,
    #[serde(default)]
    pub(crate) models: Vec<ModelRule>,
}

/// A server on this Mac that makes images, reached through the gateway with
/// no key.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ImageProvider {
    pub(crate) upstream: String,
    /// What to send as the Host header, if not the upstream's.
    pub(crate) host: Option<String>,
    pub(crate) paths: Vec<String>,
    pub(crate) health: String,
    pub(crate) health_hint: Option<String>,
}

impl ImageProvider {
    /// Whether it answers now, and if not, what to tell the user.
    pub(crate) fn down(&self) -> Option<String> {
        if answers(&self.health) {
            return None;
        }
        Some(match &self.health_hint {
            Some(hint) => hint.trim().to_string(),
            None => format!("Nothing answered on {}.", self.health),
        })
    }
}

/// What is special about the models whose name contains `match`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ModelRule {
    #[serde(rename = "match")]
    pub(crate) pattern: String,
    /// The only thinking levels these models take.
    pub(crate) thinking_levels: Vec<ThinkingLevel>,
}

/// From least to most thinking, in Pi's naming.
#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ThinkingLevel {
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
}

impl Providers {
    /// The level to send for each one the user can pick: itself, or else the
    /// next one down that the model takes, or none. Empty when no rule
    /// matches the model.
    pub(crate) fn thinking_levels(&self, model: &str) -> BTreeMap<ThinkingLevel, Option<ThinkingLevel>> {
        use ThinkingLevel::*;
        let model = model.to_lowercase();
        let Some(rule) = self
            .models
            .iter()
            .find(|rule| model.contains(&rule.pattern.to_lowercase()))
        else {
            return BTreeMap::new();
        };
        [Minimal, Low, Medium, High, Xhigh]
            .into_iter()
            .map(|picked| {
                let taken = rule.thinking_levels.iter().copied();
                (picked, taken.filter(|level| *level <= picked).max())
            })
            .collect()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Provider {
    #[serde(default)]
    pub(crate) cloud: bool,
    /// The only harnesses that may use this provider; any when not given.
    pub(crate) harnesses: Option<Vec<String>>,
    pub(crate) upstream: String,
    pub(crate) paths: Vec<String>,
    pub(crate) base_path: String,
    pub(crate) api: String,
    pub(crate) thinking: String,
    /// The model the server has loaded, or lists first, when not given.
    pub(crate) default_model: Option<String>,
    /// Where to ask, from this Mac, which models there are.
    pub(crate) models_url: Option<String>,
    /// Where to ask, from this Mac, for the model to be loaded into memory.
    pub(crate) warmup_url: Option<String>,
    /// Where to ask, from this Mac, for the context window the server runs
    /// with: llama-server's `/props`.
    pub(crate) props_url: Option<String>,
    /// The same, from Ollama's list of loaded models, `/api/ps`.
    pub(crate) ps_url: Option<String>,
    /// Names the harness takes that the model list leaves out: not checked.
    #[serde(default)]
    pub(crate) aliases: Vec<String>,
    /// Only for a cloud provider: a local server's depends on how it runs.
    pub(crate) context_window: Option<u64>,
    #[serde(default = "default_input")]
    pub(crate) input: Vec<String>,
    pub(crate) auth_header: Option<String>,
    pub(crate) auth_format: Option<String>,
    /// Values the gateway adds to comma-separated request headers.
    #[serde(default)]
    pub(crate) append: BTreeMap<String, String>,
    pub(crate) health: Option<String>,
    pub(crate) health_hint: Option<String>,
}

fn default_input() -> Vec<String> {
    vec!["text".to_string()]
}

pub(crate) fn load_providers() -> Res<Providers> {
    let path = self_root().join("providers.toml");
    let text = fs::read_to_string(&path).map_err(|e| fail!("Cannot read {}: {e}", path.display()))?;
    parse_providers(&text).map_err(|why| fail!("{}: {why}", path.display()))
}

/// The providers in the text of a providers.toml, if they can be used.
fn parse_providers(text: &str) -> Result<Providers, String> {
    let providers: Providers = toml::from_str(text).map_err(|e| e.to_string())?;
    if let Some(name) = providers
        .image_providers
        .keys()
        .find(|name| providers.providers.contains_key(*name))
    {
        return Err(format!(
            "`{name}` is both a provider and an image provider; each needs a flag of its own."
        ));
    }
    match providers.providers.get(&providers.default) {
        Some(p) if !p.cloud => Ok(providers),
        _ => Err("`default` must name a non-cloud provider.".to_string()),
    }
}

/// Whether something on this Mac takes a connection at `address`.
fn answers(address: &str) -> bool {
    address
        .to_socket_addrs()
        .ok()
        .and_then(|mut addrs| addrs.next())
        .is_some_and(|addr| TcpStream::connect_timeout(&addr, Duration::from_secs(5)).is_ok())
}

/// Check from this Mac that a local provider is up.
pub(crate) fn check_health(provider: &Provider) -> Res<()> {
    let Some(address) = &provider.health else {
        return Ok(());
    };
    if answers(address) {
        return Ok(());
    }
    Err(Fail(match &provider.health_hint {
        Some(hint) => hint.trim().to_string(),
        None => format!("Nothing answered on {address}."),
    }))
}

/// The most models offered to a harness, and the largest list read.
const MAX_MODELS: usize = 200;
const MAX_MODEL_LIST: u64 = 4 * 1024 * 1024;

/// The model IDs in an OpenAI-style model list, any that is loaded first.
/// Empty when the list says it has more pages: a part can't be checked.
fn model_ids(list: &serde_json::Value) -> Vec<String> {
    if list["has_more"] == true {
        return Vec::new();
    }
    let mut models: Vec<_> = list["data"].as_array().into_iter().flatten().collect();
    models.sort_by_key(|model| model["status"]["value"] != "loaded");
    models
        .iter()
        .filter_map(|model| model["id"].as_str())
        // "{{" would look like a placeholder in the harness's config.
        .filter(|id| !id.is_empty() && !id.contains("{{") && !id.contains(char::is_control))
        .map(str::to_string)
        .collect()
}

/// The headers to ask for the model list with: the key, as the gateway
/// sends it, and any values the gateway appends.
fn list_headers(provider: &Provider, key: Option<&str>) -> Vec<(String, String)> {
    let mut headers = Vec::new();
    if let (Some(key), Some(header)) = (key, &provider.auth_header) {
        let format = provider.auth_format.as_deref().unwrap_or("{}");
        headers.push((header.clone(), format.replace("{}", key)));
    }
    headers.extend(
        provider
            .append
            .iter()
            .map(|(name, value)| (name.clone(), value.clone())),
    );
    headers
}

/// Ask a provider which models it has, with its key if it takes one. Empty
/// when it can't say (down, or the key refused): nothing is checked then, and
/// a server that is down is reported by `check_health`.
pub(crate) fn list_models(provider: &Provider, key: Option<&str>) -> Vec<String> {
    let Some(url) = &provider.models_url else {
        return Vec::new();
    };
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(5))
        .redirects(0)
        .build();
    let mut request = agent.get(url);
    for (name, value) in list_headers(provider, key) {
        request = request.set(&name, &value);
    }
    let Ok(response) = request.call() else {
        return Vec::new();
    };
    serde_json::from_reader(response.into_reader().take(MAX_MODEL_LIST))
        .map(|list| model_ids(&list))
        .unwrap_or_default()
}

/// The most listed models named when one asked for is not there.
const MAX_MODELS_NAMED: usize = 10;

/// The listed model that `asked` names, in the server's spelling: the same
/// name in any case, or, without a tag, the one tagged `:latest` (Ollama).
fn find_listed(asked: &str, listed: &[String]) -> Option<String> {
    let latest = format!("{asked}:latest");
    let untagged = !asked.contains(':');
    listed
        .iter()
        .find(|id| id.eq_ignore_ascii_case(asked))
        .or_else(|| listed.iter().find(|id| untagged && id.eq_ignore_ascii_case(&latest)))
        .cloned()
}

/// The model to start with, and all that the harness can offer, that one
/// first. When the server lists models, the model must be one of them or an
/// alias. A cloud provider offers only that one: its list is too long.
pub(crate) fn choose_model(
    name: &str,
    provider: &Provider,
    asked: Option<String>,
    listed: Vec<String>,
) -> Res<(String, Vec<String>)> {
    let Some(model) = asked
        .or_else(|| provider.default_model.clone())
        .or_else(|| listed.first().cloned())
    else {
        return Err(fail!(
            "{name} lists no models. Name one with `--{name}=MODEL`, or check the server."
        ));
    };
    let alias = provider.aliases.iter().any(|alias| alias.eq_ignore_ascii_case(&model));
    let model = if listed.is_empty() || alias {
        model
    } else if let Some(id) = find_listed(&model, &listed) {
        id
    } else {
        let mut has = listed[..listed.len().min(MAX_MODELS_NAMED)].join(", ");
        if listed.len() > MAX_MODELS_NAMED {
            has += &format!(", and {} more", listed.len() - MAX_MODELS_NAMED);
        }
        return Err(fail!("{name} has no model \"{model}\". It has: {has}."));
    };
    let mut models = vec![model.clone()];
    if !provider.cloud {
        for id in listed {
            if models.len() == MAX_MODELS {
                break;
            }
            if !models.contains(&id) {
                models.push(id);
            }
        }
    }
    Ok((model, models))
}

/// The request that has a local server load `model`: where to POST, and
/// what. None when the provider has nothing to load or is in the cloud.
fn warm_up_request(provider: &Provider, model: &str) -> Option<(String, serde_json::Value)> {
    if provider.cloud {
        return None;
    }
    let url = provider.warmup_url.clone()?;
    Some((url, serde_json::json!({ "model": model })))
}

/// The longest a model may take to load. Nothing waits for it.
const WARM_UP_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// Start loading the model into memory, in the background, so that the first
/// prompt doesn't wait for it. Never blocks or fails the run: the receiver
/// gets how long the load took, or why it didn't happen.
/// Whether a refused load says the model is in memory already, as
/// llama-server's router answers for a running model.
fn already_loaded(body: &str) -> bool {
    let body = body.to_ascii_lowercase();
    body.contains("already running") || body.contains("already loaded")
}

/// What a warm-up came to: how long the load took, `None` if the model was
/// in memory already, or why it failed.
pub(crate) type WarmUp = Result<Option<Duration>, String>;

pub(crate) fn start_warm_up(provider: &Provider, model: &str) -> Option<Receiver<WarmUp>> {
    let (url, body) = warm_up_request(provider, model)?;
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(5))
            .timeout(WARM_UP_TIMEOUT)
            .redirects(0)
            .build();
        let started = Instant::now();
        let outcome = match agent
            .post(&url)
            .set("Content-Type", "application/json")
            .send_string(&body.to_string())
        {
            Ok(_) => Ok(Some(started.elapsed())),
            Err(ureq::Error::Status(code, response)) => {
                let text = response.into_string().unwrap_or_default();
                if already_loaded(&text) {
                    Ok(None)
                } else {
                    Err(format!("{url}: status code {code} {}", text.trim()))
                }
            }
            Err(e) => Err(e.to_string()),
        };
        // Nobody may be listening any more: the run went on without it.
        let _ = send.send(outcome);
    });
    Some(receive)
}

/// Where a run's context window came from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ContextSource {
    /// What the running server said it runs with.
    Server,
    /// `<provider>.context_window` in the config file.
    Config,
    /// The provider's `context_window` in providers.toml.
    Default,
}

/// The context window the harness is told about, and where it came from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ContextWindow {
    pub(crate) tokens: u64,
    pub(crate) source: ContextSource,
    /// What the server runs with, when the config says otherwise.
    pub(crate) server_differs: Option<u64>,
}

/// The config's value over the server's, and the server's over the
/// provider's default.
/// None when nothing says.
pub(crate) fn context_window(server: Option<u64>, config: Option<u64>, default: Option<u64>) -> Option<ContextWindow> {
    Some(match (config, server) {
        (Some(tokens), server) => ContextWindow {
            tokens,
            source: ContextSource::Config,
            server_differs: server.filter(|server| *server != tokens),
        },
        (None, Some(tokens)) => ContextWindow {
            tokens,
            source: ContextSource::Server,
            server_differs: None,
        },
        (None, None) => ContextWindow {
            tokens: default?,
            source: ContextSource::Default,
            server_differs: None,
        },
    })
}

/// The context window in a llama-server `/props` reply: what each request
/// can use. None when it doesn't say, or says 0, as the router does for a
/// model that is not loaded.
fn n_ctx_from_props(body: &str) -> Option<u64> {
    let props: serde_json::Value = serde_json::from_str(body).ok()?;
    props["default_generation_settings"]["n_ctx"]
        .as_u64()
        .filter(|n| *n > 0)
}

/// The context length Ollama runs `model` with, from its `/api/ps` list of
/// loaded models. None when the model is not loaded.
fn context_length_from_ps(body: &str, model: &str) -> Option<u64> {
    let ps: serde_json::Value = serde_json::from_str(body).ok()?;
    let is_model = |name: &serde_json::Value| name.as_str().is_some_and(|name| name.eq_ignore_ascii_case(model));
    ps["models"]
        .as_array()?
        .iter()
        .find(|loaded| is_model(&loaded["model"]) || is_model(&loaded["name"]))?["context_length"]
        .as_u64()
        .filter(|n| *n > 0)
}

/// The largest `/props` or `/api/ps` reply read. `/props` holds the chat
/// template.
const MAX_PROPS: u64 = 4 * 1024 * 1024;

/// Ask a local server for the context window it runs `model` with. None
/// when it can't say quickly: down, an old version, or the model not loaded.
/// llama-server's router is told not to load the model for this; the warm-up
/// does that.
pub(crate) fn server_context_window(provider: &Provider, model: &str) -> Option<u64> {
    if provider.cloud {
        return None;
    }
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(2))
        .redirects(0)
        .build();
    let read = |request: ureq::Request| {
        let mut body = String::new();
        let response = request.call().ok()?;
        response.into_reader().take(MAX_PROPS).read_to_string(&mut body).ok()?;
        Some(body)
    };
    if let Some(url) = &provider.props_url {
        let request = agent.get(url).query("model", model).query("autoload", "false");
        return n_ctx_from_props(&read(request)?);
    }
    let url = provider.ps_url.as_ref()?;
    context_length_from_ps(&read(agent.get(url))?, model)
}

/// Fetch the provider key from 1Password. It only ever lives in memory.
pub(crate) fn read_key(name: &str, conf: &Conf) -> Res<String> {
    let Some(reference) = conf.get(&format!("{name}.key")) else {
        return Err(fail!(
            "No 1Password reference for {name}. Add this line to {}:\n  {name}.key = op://<vault>/<item>/<field>",
            config_file().display()
        ));
    };
    let mut op = Command::new("op");
    // macOS can stop `op` reading the 1Password app's settings, and it then
    // reports the app integration as off. Saying it is on skips that read.
    if std::env::var_os("OP_BIOMETRIC_UNLOCK_ENABLED").is_none() {
        op.env("OP_BIOMETRIC_UNLOCK_ENABLED", "true");
    }
    let out = op
        .args(["read", "--no-newline", reference])
        .stderr(Stdio::inherit())
        .output()
        .map_err(|_| fail!("The 1Password CLI (`op`) was not found on PATH."))?;
    let key = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() || key.is_empty() {
        return Err(fail!("Could not read the {name} key from 1Password ({reference})."));
    }
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn providers_file_is_valid() {
        let providers = load_providers().unwrap();
        // Every provider has a model to start with, or can be asked for one.
        assert!(providers
            .providers
            .values()
            .all(|p| p.default_model.is_some() || p.models_url.is_some()));
    }

    #[test]
    fn an_image_provider_cannot_share_a_providers_name() {
        let text = |image: &str| {
            format!(
                "default = \"local\"\n\
                 [providers.local]\nupstream = \"http://h:1\"\npaths = [\"/v1/\"]\n\
                 base_path = \"/v1\"\napi = \"a\"\nthinking = \"t\"\n\
                 [image_providers.{image}]\nupstream = \"http://h:2\"\n\
                 paths = [\"/v1/images/generations\"]\nhealth = \"127.0.0.1:2\"\n"
            )
        };
        assert!(parse_providers(&text("sdcpp")).is_ok());
        let Err(why) = parse_providers(&text("local")) else {
            panic!("an image provider named like a provider was accepted");
        };
        assert!(
            why.contains("`local` is both a provider and an image provider"),
            "{why}"
        );
    }

    #[test]
    fn a_local_provider_that_is_down_is_reported_with_how_to_start_it() {
        let mut providers = load_providers().unwrap().providers;
        let ollama = providers.get_mut("ollama").unwrap();
        // Nothing listens on port 1.
        ollama.health = Some("127.0.0.1:1".to_string());
        let Err(Fail(why)) = check_health(ollama) else {
            panic!("a server that is down was taken as up");
        };
        assert!(
            why.starts_with("Ollama isn't running") && why.contains("ollama serve"),
            "{why}"
        );
        ollama.health_hint = None;
        let Err(Fail(why)) = check_health(ollama) else {
            panic!("a server that is down was taken as up");
        };
        assert_eq!(why, "Nothing answered on 127.0.0.1:1.");
        // A cloud provider has nothing to check.
        assert!(check_health(&providers["openrouter"]).is_ok());
    }

    #[test]
    fn a_loaded_model_comes_first_and_odd_names_are_dropped() {
        let list = serde_json::json!({"data": [
            {"id": "a", "status": {"value": "unloaded"}},
            {"id": "b{{model}}"}, {"id": ""}, {"id": "x\ny"}, {"name": "no id"},
            {"id": "c", "status": {"value": "loaded"}},
            {"id": "d"},
        ]});
        assert_eq!(model_ids(&list), ["c", "a", "d"]);
        assert!(model_ids(&serde_json::json!({"error": "no"})).is_empty());
        assert!(model_ids(&serde_json::json!([])).is_empty());
    }

    #[test]
    fn the_model_is_the_one_asked_for_then_the_default_then_the_first_listed() {
        let providers = load_providers().unwrap().providers;
        let listed = || vec!["a".to_string(), "b".to_string()];
        let choose = |name: &str, asked: Option<&str>, listed| {
            choose_model(name, &providers[name], asked.map(str::to_string), listed).ok()
        };
        let (model, models) = choose("llamacpp", Some("b"), listed()).unwrap();
        assert_eq!((model.as_str(), models), ("b", vec!["b".to_string(), "a".to_string()]));
        assert_eq!(choose("llamacpp", None, listed()).unwrap().0, "a");
        assert!(choose("llamacpp", None, vec![]).is_none());
        let listed = vec!["a".to_string(), "qwen3.8:27b".to_string()];
        let (model, models) = choose("ollama", None, listed).unwrap();
        assert_eq!((model.as_str(), models.len()), ("qwen3.8:27b", 2));
    }

    #[test]
    fn a_model_the_server_does_not_list_is_refused_naming_what_it_has() {
        let providers = load_providers().unwrap().providers;
        let listed: Vec<String> = (1..=12).map(|i| format!("m{i}")).collect();
        let Err(Fail(why)) = choose_model("llamacpp", &providers["llamacpp"], Some("nope".to_string()), listed) else {
            panic!("a model the server does not have was accepted");
        };
        assert_eq!(
            why,
            "llamacpp has no model \"nope\". It has: m1, m2, m3, m4, m5, m6, m7, m8, m9, m10, and 2 more."
        );
        // The provider's own default is checked too.
        let listed = vec!["a".to_string()];
        assert!(choose_model("ollama", &providers["ollama"], None, listed).is_err());
    }

    #[test]
    fn a_model_name_matches_in_any_case_and_takes_the_servers_spelling() {
        let providers = load_providers().unwrap().providers;
        let listed = vec!["a".to_string(), "Org/Model-GGUF:Q4_K_M".to_string()];
        let asked = Some("org/model-gguf:q4_k_m".to_string());
        let (model, models) = choose_model("llamacpp", &providers["llamacpp"], asked, listed).unwrap();
        assert_eq!(model, "Org/Model-GGUF:Q4_K_M");
        assert_eq!(models, ["Org/Model-GGUF:Q4_K_M", "a"]);
    }

    #[test]
    fn an_ollama_name_without_a_tag_matches_the_latest_tag() {
        let providers = load_providers().unwrap().providers;
        let listed = vec!["llama3:8b".to_string(), "llama3:latest".to_string()];
        let asked = Some("llama3".to_string());
        let (model, _) = choose_model("ollama", &providers["ollama"], asked, listed).unwrap();
        assert_eq!(model, "llama3:latest");
    }

    #[test]
    fn a_model_list_asked_for_with_a_key_sends_it_as_the_gateway_does() {
        let providers = load_providers().unwrap().providers;
        assert_eq!(
            list_headers(&providers["anthropic"], Some("sk-test")),
            [
                ("Authorization".to_string(), "Bearer sk-test".to_string()),
                ("anthropic-beta".to_string(), "oauth-2025-04-20".to_string()),
            ]
        );
        assert!(list_headers(&providers["ollama"], None).is_empty());
    }

    #[test]
    fn a_long_list_is_read_whole() {
        let data: Vec<_> = (1..=500).map(|i| serde_json::json!({"id": format!("m{i}")})).collect();
        let ids = model_ids(&serde_json::json!({ "data": data }));
        assert_eq!((ids.len(), ids[499].as_str()), (500, "m500"));
    }

    #[test]
    fn a_list_with_more_pages_is_taken_as_unknown() {
        let list = serde_json::json!({"data": [{"id": "a"}], "has_more": true, "last_id": "a"});
        assert!(model_ids(&list).is_empty());
        let list = serde_json::json!({"data": [{"id": "a"}], "has_more": false});
        assert_eq!(model_ids(&list), ["a"]);
    }

    #[test]
    fn an_alias_is_taken_without_a_check() {
        let providers = load_providers().unwrap().providers;
        let listed = vec!["claude-sonnet-9".to_string()];
        let (model, models) =
            choose_model("anthropic", &providers["anthropic"], Some("Opus".to_string()), listed).unwrap();
        assert_eq!((model.as_str(), models), ("Opus", vec!["Opus".to_string()]));
    }

    #[test]
    fn a_long_cloud_list_is_checked_in_full_and_not_offered() {
        let providers = load_providers().unwrap().providers;
        let listed: Vec<String> = (1..=500).map(|i| format!("vendor/m{i}")).collect();
        let asked = Some("vendor/m450".to_string());
        let (model, models) = choose_model("openrouter", &providers["openrouter"], asked, listed).unwrap();
        assert_eq!(
            (model.as_str(), models),
            ("vendor/m450", vec!["vendor/m450".to_string()])
        );
    }

    #[test]
    fn a_local_server_offers_at_most_200_models() {
        let providers = load_providers().unwrap().providers;
        let listed: Vec<String> = (1..=500).map(|i| format!("m{i}")).collect();
        let asked = Some("m450".to_string());
        let (_, models) = choose_model("llamacpp", &providers["llamacpp"], asked, listed).unwrap();
        assert_eq!(
            (models.len(), models[0].as_str(), models[1].as_str()),
            (200, "m450", "m1")
        );
    }

    #[test]
    fn any_model_is_taken_when_the_server_lists_none() {
        let providers = load_providers().unwrap().providers;
        let asked = Some("anything".to_string());
        let (model, _) = choose_model("llamacpp", &providers["llamacpp"], asked, vec![]).unwrap();
        assert_eq!(model, "anything");
    }

    #[test]
    fn a_thinking_level_the_model_refuses_is_sent_as_the_next_one_down() {
        let providers = load_providers().unwrap();
        assert_eq!(
            serde_json::json!(providers.thinking_levels("x/Qwen4-35B-GGUF:Q2_K_XL")),
            serde_json::json!({"minimal": null, "low": "low", "medium": "low", "high": "high", "xhigh": "xhigh"})
        );
        assert!(providers.thinking_levels("x/Inkling-2-Mini-GGUF").is_empty());
    }

    #[test]
    fn only_a_local_server_with_a_warmup_url_is_asked_to_load_the_model() {
        let mut providers = load_providers().unwrap().providers;
        assert_eq!(
            warm_up_request(&providers["ollama"], "qwen3.8:27b"),
            Some((
                "http://127.0.0.1:11434/api/generate".to_string(),
                serde_json::json!({"model": "qwen3.8:27b"})
            ))
        );
        assert_eq!(
            warm_up_request(&providers["llamacpp"], "org/model-GGUF:Q4_K_M"),
            Some((
                "http://127.0.0.1:8080/models/load".to_string(),
                serde_json::json!({"model": "org/model-GGUF:Q4_K_M"})
            ))
        );
        // A cloud provider is never asked, even with a URL to ask.
        let openrouter = providers.get_mut("openrouter").unwrap();
        assert_eq!(warm_up_request(openrouter, "vendor/m"), None);
        openrouter.warmup_url = Some("http://127.0.0.1:1/load".to_string());
        assert_eq!(warm_up_request(openrouter, "vendor/m"), None);
    }

    #[test]
    fn a_server_that_cannot_load_the_model_only_says_why() {
        let mut provider = load_providers().unwrap().providers.remove("llamacpp").unwrap();
        // Nothing listens on port 1.
        provider.warmup_url = Some("http://127.0.0.1:1/models/load".to_string());
        let warming = start_warm_up(&provider, "m").expect("a local server was not asked");
        let outcome = warming.recv_timeout(Duration::from_secs(10)).unwrap();
        let Err(why) = outcome else {
            panic!("a server that is down was taken as having loaded the model");
        };
        assert!(why.contains("127.0.0.1:1"), "{why}");
    }

    #[test]
    fn a_model_already_in_memory_is_not_a_failure() {
        assert!(already_loaded(
            r#"{"error":{"code":400,"message":"model is already running","type":"invalid_request_error"}}"#
        ));
        assert!(already_loaded("Model already loaded"));
        assert!(!already_loaded(r#"{"error":{"message":"model not found"}}"#));
    }

    #[test]
    fn the_context_window_is_read_from_llama_servers_props() {
        // Cut down from llama-server's /props.
        let props = r#"{"default_generation_settings": {"id": 0, "n_ctx": 65536, "params": {"n_predict": -1}},
            "total_slots": 1, "model_path": "m.gguf", "chat_template": "{{ messages }}"}"#;
        assert_eq!(n_ctx_from_props(props), Some(65536));
    }

    #[test]
    fn a_props_reply_without_a_context_window_is_taken_as_unknown() {
        // The router reports 0 for a model that is not loaded.
        assert_eq!(
            n_ctx_from_props(r#"{"default_generation_settings": {"n_ctx": 0}}"#),
            None
        );
        assert_eq!(n_ctx_from_props(r#"{"n_ctx": 65536}"#), None);
        assert_eq!(
            n_ctx_from_props(r#"{"default_generation_settings": {"n_ctx": "65536"}}"#),
            None
        );
        assert_eq!(
            n_ctx_from_props(r#"{"error": {"code": 400, "message": "model is not loaded"}}"#),
            None
        );
        assert_eq!(n_ctx_from_props("<html>Not Found</html>"), None);
    }

    #[test]
    fn ollamas_context_window_is_that_of_the_loaded_model() {
        // Cut down from Ollama's /api/ps.
        let ps = r#"{"models": [
            {"name": "llama3:latest", "model": "llama3:latest", "context_length": 8192},
            {"name": "qwen3.8:27b", "model": "qwen3.8:27b", "size_vram": 1, "context_length": 65536}
        ]}"#;
        assert_eq!(context_length_from_ps(ps, "Qwen3.8:27b"), Some(65536));
        // Not loaded: unknown, not another model's.
        assert_eq!(context_length_from_ps(ps, "mistral:latest"), None);
        assert_eq!(context_length_from_ps(r#"{"models": []}"#, "llama3:latest"), None);
        // An older Ollama doesn't say.
        let old = r#"{"models": [{"name": "llama3:latest", "model": "llama3:latest"}]}"#;
        assert_eq!(context_length_from_ps(old, "llama3:latest"), None);
        assert_eq!(context_length_from_ps("not json", "llama3:latest"), None);
    }

    #[test]
    fn the_config_beats_the_server_and_the_server_beats_the_default() {
        let window = |tokens, source, server_differs| ContextWindow {
            tokens,
            source,
            server_differs,
        };
        use ContextSource::*;
        assert_eq!(
            context_window(Some(65536), None, None),
            Some(window(65536, Server, None))
        );
        assert_eq!(
            context_window(None, Some(16384), None),
            Some(window(16384, Config, None))
        );
        assert_eq!(
            context_window(Some(16384), Some(16384), None),
            Some(window(16384, Config, None))
        );
        assert_eq!(
            context_window(Some(65536), Some(16384), None),
            Some(window(16384, Config, Some(65536)))
        );
        // Only a cloud provider has one in providers.toml.
        assert_eq!(
            context_window(None, None, Some(200000)),
            Some(window(200000, Default, None))
        );
        assert_eq!(
            context_window(Some(65536), None, Some(200000)),
            Some(window(65536, Server, None))
        );
        assert_eq!(context_window(None, None, None), None);
    }
}
