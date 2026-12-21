//! Harness config templates: `{{name}}` placeholders in text or JSON.

use crate::error::{fail, Res};
use crate::harness::{harness_dir, ConfigFile};
use crate::providers::Providers;
use crate::{API_PORT, GATEWAY_HOST, PROXY_PORT};
use std::fs;
use std::path::Path;

/// Placeholder names and their values.
pub(crate) type Vars = [(&'static str, serde_json::Value)];

/// What harness templates can refer to.
pub(crate) fn model_vars(
    provider_name: &str,
    providers: &Providers,
    model: &str,
    models: &[String],
    context_window: Option<u64>,
    packages: &[String],
) -> [(&'static str, serde_json::Value); 13] {
    use serde_json::json;
    let provider = &providers.providers[provider_name];
    let levels: Vec<_> = models.iter().map(|model| providers.thinking_levels(model)).collect();
    [
        ("packages", json!(packages)),
        ("proxy_url", json!(format!("http://{GATEWAY_HOST}:{PROXY_PORT}"))),
        ("gateway_url", json!(format!("http://{GATEWAY_HOST}:{API_PORT}"))),
        ("provider", json!(provider_name)),
        ("model", json!(model)),
        ("each_model", json!(models)),
        (
            "base_url",
            json!(format!("http://{GATEWAY_HOST}:{API_PORT}{}", provider.base_path)),
        ),
        ("api", json!(provider.api)),
        ("thinking", json!(provider.thinking)),
        ("each_thinking_levels", json!(levels)),
        ("context_window", json!(context_window)),
        ("context_tokens", json!(context_window.map(|tokens| tokens.to_string()))),
        ("input", json!(provider.input)),
    ]
}

/// Replace {{name}} placeholders in text. One with no value, such as an
/// unknown context window, becomes nothing.
pub(crate) fn fill_text(text: &str, vars: &Vars) -> String {
    let mut text = text.to_string();
    for (key, value) in vars {
        let plain = match value {
            serde_json::Value::Null => String::new(),
            serde_json::Value::String(value) => value.clone(),
            value => value.to_string(),
        };
        text = text.replace(&format!("{{{{{key}}}}}"), &plain);
    }
    text
}

/// Repeat each object of a list that has an `{{each_...}}` placeholder as a
/// value, once for every model. Those hold one value per model.
fn repeat_for_models(items: &mut Vec<serde_json::Value>, vars: &Vars) {
    let lists: Vec<_> = vars
        .iter()
        .filter(|(key, _)| key.starts_with("each_"))
        .filter_map(|(key, values)| Some((format!("{{{{{key}}}}}"), values.as_array()?)))
        .collect();
    let list_for = |value: &serde_json::Value| lists.iter().find(|(name, _)| value == name).map(|(_, list)| *list);
    *items = std::mem::take(items)
        .into_iter()
        .flat_map(|item| {
            let count = item
                .as_object()
                .and_then(|object| object.values().find_map(list_for))
                .map(Vec::len);
            let Some(count) = count else {
                return vec![item];
            };
            (0..count)
                .map(|index| {
                    let mut copy = item.clone();
                    for value in copy.as_object_mut().into_iter().flat_map(|object| object.values_mut()) {
                        if let Some(list) = list_for(value) {
                            *value = list[index].clone();
                        }
                    }
                    copy
                })
                .collect()
        })
        .collect();
}

/// Replace placeholders inside a JSON document. A string that is exactly one
/// placeholder takes the value's own type, so "{{input}}" becomes a list. A
/// key whose value is one with no value is left out, so that the harness
/// uses its own default.
fn fill_json(node: &mut serde_json::Value, vars: &Vars) {
    use serde_json::Value;
    let no_value = |value: &Value| {
        value.as_str().is_some_and(|text| {
            vars.iter()
                .any(|(key, value)| value.is_null() && text == format!("{{{{{key}}}}}"))
        })
    };
    match node {
        Value::String(text) => match vars.iter().find(|(key, _)| *text == format!("{{{{{key}}}}}")) {
            Some((_, value)) => *node = value.clone(),
            None => *text = fill_text(text, vars),
        },
        Value::Array(items) => {
            repeat_for_models(items, vars);
            items.iter_mut().for_each(|item| fill_json(item, vars));
        }
        Value::Object(map) => {
            *map = std::mem::take(map)
                .into_iter()
                .filter(|(_, value)| !no_value(value))
                .map(|(key, mut value)| {
                    fill_json(&mut value, vars);
                    (fill_text(&key, vars), value)
                })
                .collect();
        }
        _ => {}
    }
}

/// Fill in a harness config template for the selected model. A .json
/// template is itself valid JSON; any other file is filled in as text.
pub(crate) fn render(name: &str, file: &ConfigFile, provider: &str, vars: &Vars) -> Res<String> {
    let dir = harness_dir(name);
    let template = Path::new(&file.template);
    if template.components().count() != 1 {
        return Err(fail!("Harness {name}: template must be a file name: {}", file.template));
    }
    let specific = match (template.file_stem(), template.extension()) {
        (Some(stem), Some(ext)) => {
            format!("{}.{provider}.{}", stem.to_string_lossy(), ext.to_string_lossy())
        }
        _ => format!("{}.{provider}", file.template),
    };
    let path = if dir.join(&specific).is_file() {
        dir.join(specific)
    } else {
        dir.join(template)
    };
    if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return Err(fail!(
            "Harness {name}: {} must be a regular file, not a link.",
            path.display()
        ));
    }
    let text = fs::read_to_string(&path).map_err(|e| fail!("Cannot read {}: {e}", path.display()))?;
    let filled = if file.template.ends_with(".json") {
        let mut document: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| fail!("{}: not valid JSON: {e}", path.display()))?;
        fill_json(&mut document, vars);
        serde_json::to_string_pretty(&document).expect("a JSON value always serializes") + "\n"
    } else {
        fill_text(&text, vars)
    };
    if filled.contains("{{") {
        return Err(fail!("{}: unknown placeholder.", path.display()));
    }
    Ok(filled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::load_harness;
    use crate::providers::load_providers;
    use std::collections::BTreeMap;

    fn pi_config(provider: &str, model: &str) -> BTreeMap<String, serde_json::Value> {
        pi_config_with(provider, model, Some(64000))
    }

    fn pi_config_with(provider: &str, model: &str, context: Option<u64>) -> BTreeMap<String, serde_json::Value> {
        let providers = load_providers().unwrap();
        let vars = model_vars(
            provider,
            &providers,
            model,
            &[model.to_string(), "other/model:q4".to_string()],
            context,
            &["npm:pi-example".to_string()],
        );
        let harness = load_harness("pi").unwrap();
        harness
            .config
            .iter()
            .map(|f| {
                (
                    f.path.clone(),
                    serde_json::from_str(&render("pi", f, provider, &vars).unwrap()).unwrap(),
                )
            })
            .collect()
    }

    fn claude_settings(provider: &str, model: &str) -> serde_json::Value {
        claude_settings_with(provider, model, Some(64000))
    }

    fn claude_settings_with(provider: &str, model: &str, context: Option<u64>) -> serde_json::Value {
        let providers = load_providers().unwrap();
        let vars = model_vars(provider, &providers, model, &[model.to_string()], context, &[]);
        let harness = load_harness("claude").unwrap();
        assert_eq!(harness.config[0].path, "/etc/claude-code/managed-settings.json");
        serde_json::from_str(&render("claude", &harness.config[0], provider, &vars).unwrap()).unwrap()
    }

    #[test]
    fn claude_config_points_only_at_the_gateway() {
        let local = claude_settings("ollama", "qwen3.8:27b");
        assert_eq!(local["env"]["ANTHROPIC_BASE_URL"], "http://gateway.playpen:8080");
        assert_eq!(local["env"]["ANTHROPIC_DEFAULT_HAIKU_MODEL"], "qwen3.8:27b");
        assert_eq!(local["env"]["CLAUDE_CODE_MAX_CONTEXT_TOKENS"], "64000");
        let openrouter = claude_settings("openrouter", "x/y");
        assert_eq!(
            openrouter["env"]["ANTHROPIC_BASE_URL"],
            "http://gateway.playpen:8080/api"
        );
        let subscription = claude_settings("anthropic", "sonnet");
        assert_eq!(subscription["env"]["ANTHROPIC_AUTH_TOKEN"], "playpen-gateway");
        assert!(subscription["env"].get("ANTHROPIC_MODEL").is_none());
        assert_eq!(subscription["model"], "sonnet");
    }

    fn hermes_config(provider: &str, model: &str) -> serde_json::Value {
        let providers = load_providers().unwrap();
        let vars = model_vars(provider, &providers, model, &[model.to_string()], Some(64000), &[]);
        let harness = load_harness("hermes").unwrap();
        // Hermes's managed scope: it wins over the config.yaml in its home.
        assert_eq!(harness.config[0].path, "/etc/hermes/config.yaml");
        serde_json::from_str(&render("hermes", &harness.config[0], provider, &vars).unwrap()).unwrap()
    }

    #[test]
    fn hermes_config_points_only_at_the_gateway() {
        let local = hermes_config("ollama", "qwen3.8:27b");
        assert_eq!(local["model"]["provider"], "custom");
        assert_eq!(local["model"]["base_url"], "http://gateway.playpen:8080/v1");
        assert_eq!(local["model"]["api_key"], "playpen-gateway");
        assert_eq!(local["model"]["default"], "qwen3.8:27b");
        assert_eq!(local["model"]["context_length"], 64000);
        assert_eq!(local["updates"]["check"], false);
        // A local model runs Hermes best thinking hard, without its Python tool.
        assert_eq!(local["agent"]["reasoning_effort"], "high");
        assert_eq!(
            local["agent"]["disabled_toolsets"],
            serde_json::json!(["code_execution"])
        );
        // Hermes's own `openrouter` provider would want a key of its own.
        let openrouter = hermes_config("openrouter", "x/y");
        assert_eq!(openrouter["model"]["provider"], "custom");
        assert_eq!(openrouter["model"]["base_url"], "http://gateway.playpen:8080/api/v1");
        assert_eq!(openrouter["model"]["default"], "x/y");
    }

    fn opencode_config(provider: &str, model: &str) -> serde_json::Value {
        let providers = load_providers().unwrap();
        let vars = model_vars(provider, &providers, model, &[model.to_string()], Some(64000), &[]);
        let harness = load_harness("opencode").unwrap();
        // opencode's system config: it wins over the global and project opencode.json.
        assert_eq!(harness.config[0].path, "/etc/opencode/opencode.json");
        serde_json::from_str(&render("opencode", &harness.config[0], provider, &vars).unwrap()).unwrap()
    }

    #[test]
    fn opencode_config_points_only_at_the_gateway() {
        let local = opencode_config("ollama", "qwen3.8:27b");
        assert_eq!(local["model"], "playpen/qwen3.8:27b");
        // No update checks, and sessions are never shared off the box.
        assert_eq!(local["autoupdate"], false);
        assert_eq!(local["share"], "disabled");
        let playpen = &local["provider"]["playpen"];
        assert_eq!(playpen["npm"], "@ai-sdk/openai-compatible");
        assert_eq!(playpen["options"]["baseURL"], "http://gateway.playpen:8080/v1");
        assert_eq!(playpen["options"]["apiKey"], "playpen-gateway");
        // The context window is a number, taken from the provider.
        assert_eq!(playpen["models"]["qwen3.8:27b"]["limit"]["context"], 64000);
        // openrouter's base path, and a model ID with a slash, both resolve.
        let openrouter = opencode_config("openrouter", "x/y");
        assert_eq!(openrouter["model"], "playpen/x/y");
        assert_eq!(
            openrouter["provider"]["playpen"]["options"]["baseURL"],
            "http://gateway.playpen:8080/api/v1"
        );
        assert_eq!(openrouter["provider"]["playpen"]["models"]["x/y"]["name"], "x/y");
    }

    #[test]
    fn pi_local_config() {
        let files = pi_config("ollama", "qwen3.8:27b");
        let models = &files["/root/.pi/agent/models.json"]["providers"];
        assert_eq!(models.as_object().unwrap().len(), 1);
        let ollama = &models["ollama"];
        assert_eq!(ollama["baseUrl"], "http://gateway.playpen:8080/v1");
        assert_eq!(ollama["models"][0]["id"], "qwen3.8:27b");
        assert_eq!(ollama["models"][1]["id"], "other/model:q4");
        assert_eq!(ollama["models"].as_array().unwrap().len(), 2);
        assert_eq!(ollama["models"][1]["contextWindow"], 64000);
        assert_eq!(ollama["models"][0]["reasoning"], true);
        assert_eq!(ollama["models"][0]["contextWindow"], 64000);
        let settings = &files["/root/.pi/agent/settings.json"];
        assert_eq!(settings["defaultProjectTrust"], "always");
        assert_eq!(settings["defaultModel"], "qwen3.8:27b");
        assert_eq!(settings["defaultProvider"], "ollama");
    }

    #[test]
    fn an_unknown_context_window_is_left_to_the_harness() {
        let claude = claude_settings_with("llamacpp", "m", None);
        assert!(
            claude["env"].get("CLAUDE_CODE_MAX_CONTEXT_TOKENS").is_none(),
            "{claude}"
        );
        assert_eq!(claude["env"]["ANTHROPIC_MODEL"], "m");
        for provider in ["llamacpp", "openrouter"] {
            let files = pi_config_with(provider, "m", None);
            let model = &files["/root/.pi/agent/models.json"]["providers"][provider]["models"][0];
            assert!(model.get("contextWindow").is_none(), "{model}");
            assert_eq!(model["id"], "m");
        }
    }

    #[test]
    fn pi_config_sends_only_thinking_levels_the_model_takes() {
        for provider in ["llamacpp", "ollama"] {
            let levels = |model: &str| {
                let files = pi_config(provider, model);
                let models = &files["/root/.pi/agent/models.json"]["providers"][provider]["models"];
                // Each model gets its own levels, not those of the first.
                assert_eq!(models[1]["thinkingLevelMap"], serde_json::json!({}));
                models[0]["thinkingLevelMap"].clone()
            };
            // Qwen4's chat template refuses "medium", the level Pi starts with.
            assert_eq!(levels("x/Qwen4-35B:q4")["medium"], "low");
            assert_eq!(levels("x/inkling"), serde_json::json!({}));
        }
    }

    #[test]
    fn pi_openrouter_config_has_no_key_and_names_the_model() {
        let files = pi_config("openrouter", "x/y");
        let openrouter = &files["/root/.pi/agent/models.json"]["providers"]["openrouter"];
        assert_eq!(openrouter["apiKey"], "playpen-gateway");
        assert_eq!(openrouter["baseUrl"], "http://gateway.playpen:8080/api/v1");
        // Without this Pi quietly uses another model when it does not know the ID.
        assert_eq!(openrouter["models"][0]["id"], "x/y");
        assert_eq!(openrouter["models"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn a_template_is_a_plain_file_of_the_harness_and_every_placeholder_is_known() {
        let dir = std::env::temp_dir().join(format!("playpen-template-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("good.txt"), "use {{model}}\n").unwrap();
        fs::write(dir.join("typo.txt"), "use {{modle}}\n").unwrap();
        fs::write(dir.join("typo.json"), "{\"model\": \"{{modle}}\"}").unwrap();
        fs::write(dir.join("broken.json"), "{").unwrap();
        std::os::unix::fs::symlink("good.txt", dir.join("link.txt")).unwrap();
        let vars = [("model", serde_json::json!("x/y"))];
        let fill = |template: &str| {
            let file = ConfigFile {
                path: "/root/config".to_string(),
                template: template.to_string(),
            };
            render(dir.to_str().unwrap(), &file, "ollama", &vars)
        };
        assert_eq!(fill("good.txt").ok().unwrap(), "use x/y\n");
        for (template, message) in [
            ("../good.txt", "must be a file name"),
            ("/etc/hosts", "must be a file name"),
            ("link.txt", "must be a regular file"),
            ("missing.txt", "must be a regular file"),
            ("typo.txt", "unknown placeholder"),
            ("typo.json", "unknown placeholder"),
            ("broken.json", "not valid JSON"),
        ] {
            let error = fill(template).expect_err(template);
            assert!(error.0.contains(message), "{template}: {}", error.0);
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}
