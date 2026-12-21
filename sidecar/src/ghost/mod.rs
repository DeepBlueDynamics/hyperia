pub mod agent;
pub mod api;
pub mod asset;
pub mod bootstub;
pub mod compressor;
pub mod evolve;
pub mod ferricula;
pub mod n8_runner;
pub mod ollaya;
pub mod provider;
pub mod registry;
pub mod store;
pub mod types;
pub mod widget;
pub mod gpu;

pub use api::GhostState;
pub use types::GhostConfig;

use std::path::PathBuf;

/// Built-in default endpoint per known provider. Users can override per
/// provider via `config.providers.<name>.endpoint`.
fn default_endpoint(provider: &str) -> String {
    match provider {
        "anthropic" => "https://api.anthropic.com".to_string(),
        "openai" => "https://api.openai.com".to_string(),
        "grok" => "https://api.x.ai".to_string(),
        "gemini" => "https://generativelanguage.googleapis.com/v1beta/openai".to_string(),
        "ollama" => {
            let port = api::read_shared_config()["config"]["agent"]["services"]["ollama"]["port"]
                .as_u64()
                .map(|p| p as u16)
                .unwrap_or(11434);
            if std::path::Path::new("/.dockerenv").exists() {
                format!("http://host.docker.internal:{}", port)
            } else {
                format!("http://localhost:{}", port)
            }
        }
        _ => "".to_string(),
    }
}

/// Load Ghost config from the shared Hyperia config file.
///
/// Example schema (omit model to use crate::models::default_model):
///   {
///     "config": {
///       "agent":     { "provider": "anthropic", "model": "claude-sonnet-4-6" },
///       "providers": {
///         "anthropic": { "token": "sk-ant-...", "endpoint": "..." },
///         "openai":    { "token": "sk-...",      "endpoint": "..." },
///         "gemini":    { "token": "...",          "endpoint": "..." },
///         "ollama":    { "endpoint": "http://localhost:11434", "token": "" }
///       }
///     }
///   }
///
/// Both endpoint and token are optional per provider. Ollama doesn't need a
/// token for the local default; if a user runs Ollama Cloud they can set
/// one and it'll be passed through.
///
/// Falls back to local Ollama with `gemma2:9b` if nothing else is usable.
pub fn load_config() -> Option<GhostConfig> {
    let cfg_path = config_path()?;
    let content = std::fs::read_to_string(&cfg_path).ok()?;
    let json: serde_json::Value = serde_json::from_str(&content).ok()?;
    let cfg = &json["config"];
    let fallback = || default_local_ollama();

    // -- Resolve agent.provider + agent.model with legacy migration ----

    // New shape first.
    let mut provider = cfg["agent"]["provider"]
        .as_str()
        .unwrap_or("")
        .to_lowercase();
    let mut model = cfg["agent"]["model"].as_str().unwrap_or("").to_string();

    // Legacy migration. If `agent.provider` isn't set, fall back to
    // `agentModel` (old single-field). Detect provider from the legacy
    // model name only as a one-time migration heuristic — never used at
    // runtime once the user has the new schema.
    if provider.is_empty() {
        let legacy_model = cfg["agentModel"].as_str().unwrap_or("").to_string();
        if !legacy_model.is_empty() {
            provider = legacy_provider_hint(&legacy_model);
            if model.is_empty() {
                model = legacy_model;
            }
        }
    }

    // Final fallback if still nothing.
    if provider.is_empty() {
        return Some(fallback());
    }

    // -- Resolve token + endpoint for that provider --------------------

    let providers = &cfg["providers"];
    let provider_section = &providers[&provider];

    // Token: OS keyring (H08) wins first, then config.agent.keys.<p>,
    // then the provider section, then stored env from chooser config, then
    // system env, then legacy agentToken.
    let mut api_key = read_provider_key_keyring(&provider).unwrap_or_default();
    if api_key.is_empty() {
        api_key = cfg["agent"]["keys"][&provider].as_str().unwrap_or("").trim().to_string();
    }
    if api_key.is_empty() {
        api_key = provider_section["token"].as_str().unwrap_or("").to_string();
    }
    if api_key.is_empty() {
        let env_keys = match provider.as_str() {
            "anthropic" => vec!["ANTHROPIC_API_KEY", "ANTHROPIC_TOKEN"],
            "openai" => vec!["OPENAI_API_KEY", "OPENAI_TOKEN"],
            "gemini" => vec!["GEMINI_API_KEY", "GEMINI_TOKEN"],
            "grok" => vec!["XAI_API_KEY", "GROK_API_KEY"],
            _ => vec![],
        };
        for key in env_keys {
            if let Some(val) = cfg["env"][key].as_str() {
                if !val.trim().is_empty() {
                    api_key = val.trim().to_string();
                    break;
                }
            }
            if let Ok(val) = std::env::var(key) {
                if !val.trim().is_empty() {
                    api_key = val.trim().to_string();
                    break;
                }
            }
        }
    }
    if api_key.is_empty() {
        let legacy = cfg["agentToken"].as_str().unwrap_or("");
        let looks_anthropic = legacy.starts_with("sk-ant-");
        match provider.as_str() {
            "anthropic" if looks_anthropic => api_key = legacy.to_string(),
            "openai" if !legacy.is_empty() && !looks_anthropic => api_key = legacy.to_string(),
            _ => {}
        }
    }

    let mut endpoint = {
        let configured = provider_section["endpoint"].as_str().unwrap_or("").trim();
        if configured.is_empty() {
            default_endpoint(&provider)
        } else {
            configured.trim_end_matches('/').to_string()
        }
    };

    if provider == "ollama" && std::path::Path::new("/.dockerenv").exists() {
        if endpoint == "http://localhost:11434" || endpoint == "http://127.0.0.1:11434" {
            endpoint = "http://host.docker.internal:11434".to_string();
        }
    }

    // Local Ollama and Nemesis8 (`n8:<provider>`) don't need an API key in
    // Hyperia (n8 containers carry their own provider auth/OAuth sessions).
    // Cloud HTTP providers do — without one we fall back to local Ollama.
    if provider != "ollama" && !provider.starts_with("n8:") && api_key.is_empty() {
        tracing::warn!(
            "agent.provider = '{}' but no token configured at config.providers.{}.token — falling back to local Ollama. Use the settings agent to paste a key.",
            provider, provider
        );
        return Some(fallback());
    }

    if model.is_empty() {
        model = if let Some(n8_prov) = provider.strip_prefix("n8:") {
            if n8_prov == "antigravity" {
                "gemini-helium-low".to_string()
            } else {
                "default".to_string()
            }
        } else {
            default_model(&provider).to_string()
        };
    }

    let model_settings = crate::models::resolve_model_settings(&provider, &model, &endpoint, &cfg["agent"]);

    // MCP-tool-doors: mode + context budget. Per-model overrides take priority
    // over global agent settings; env HYPERIA_TOOL_DOORS still overrides.
    let tool_doors_mode = model_settings
        .tool_doors
        .as_deref()
        .or_else(|| cfg["agent"]["tool_doors"].as_str())
        .unwrap_or("auto");
    let doors = crate::doors::resolve_door_config(tool_doors_mode, &provider, &model, &endpoint);
    let context_tokens = model_settings
        .context_tokens
        .unwrap_or_else(|| cfg["agent"]["context_tokens"].as_u64().unwrap_or(0) as usize);
    let n8_danger = cfg["agent"]["n8_danger"].as_bool().unwrap_or(false);
    let n8_workspace = cfg["agent"]["n8_workspace"].as_str().unwrap_or("").trim().to_string();

    Some(GhostConfig {
        provider,
        model,
        api_key,
        endpoint,
        max_turns: 25,
        doors,
        context_tokens,
        n8_danger,
        n8_workspace,
        model_settings,
    })
}

/// Pick a sensible default model when the user has set a provider but no
/// specific model yet. Single source of truth: crate::models.
fn default_model(provider: &str) -> &'static str {
    crate::models::default_model(provider)
}
fn default_local_ollama() -> GhostConfig {
    let endpoint = default_endpoint("ollama");
    let model = default_model("ollama");
    // Local Ollama is always a small/local model → auto-doors on with the tight
    // cap (env still overrides). Keep this consistent with load_config's path.
    let doors = crate::doors::resolve_door_config("auto", "ollama", model, &endpoint);
    let model_settings = crate::models::default_model_settings("ollama", model, &endpoint);
    GhostConfig {
        provider: "ollama".into(),
        model: model.into(),
        api_key: String::new(),
        endpoint,
        max_turns: 25,
        doors,
        context_tokens: 0,
        n8_danger: false,
        n8_workspace: String::new(),
        model_settings,
    }
}

/// One-time migration helper — given a legacy agentModel string from an
/// older config, guess which provider the user meant. NEVER used at runtime
/// routing once the new schema is in place; only when migrating.
fn legacy_provider_hint(legacy_model: &str) -> String {
    let m = legacy_model.to_lowercase();
    if m.starts_with("ollama:") || m == "ollama" {
        return "ollama".into();
    }
    if m == "anthropic" || m.starts_with("claude-") || m.starts_with("claude_") {
        return "anthropic".into();
    }
    if m == "openai"
        || m.starts_with("gpt-")
        || m.starts_with("gpt_")
        || m.starts_with("o1")
        || m.starts_with("o3")
        || m.starts_with("o4")
    {
        return "openai".into();
    }
    if m == "gemini" || m.starts_with("gemini-") || m.starts_with("gemini_") {
        return "gemini".into();
    }
    // Unknown legacy model — best effort: anthropic if token looks anthropic
    // (caller decides), otherwise empty so we fall back to ollama.
    String::new()
}

pub(crate) fn config_path() -> Option<PathBuf> {
    crate::util::shared_config_path()
}

const PROVIDER_KEYRING_SERVICE: &str = "hyperia-agent";

/// Read a provider API key from the OS credential store (H08).
pub fn read_provider_key_keyring(provider: &str) -> Option<String> {
    let p = provider.trim().to_ascii_lowercase();
    if p.is_empty() {
        return None;
    }
    let user = format!("provider:{p}");
    keyring::Entry::new(PROVIDER_KEYRING_SERVICE, &user)
        .ok()?
        .get_password()
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Persist a provider API key into the OS credential store (H08).
/// Returns `true` when stored in the OS keyring so callers can omit plaintext from JSON.
pub fn write_provider_key_keyring(provider: &str, secret: &str) -> bool {
    let p = provider.trim().to_ascii_lowercase();
    let val = secret.trim();
    if p.is_empty() || val.is_empty() {
        return false;
    }
    let user = format!("provider:{p}");
    keyring::Entry::new(PROVIDER_KEYRING_SERVICE, &user)
        .and_then(|e| e.set_password(val))
        .is_ok()
}

/// Remove a provider API key from the OS credential store (best-effort).
pub fn delete_provider_key_keyring(provider: &str) {
    let p = provider.trim().to_ascii_lowercase();
    if p.is_empty() {
        return;
    }
    let user = format!("provider:{p}");
    if let Ok(entry) = keyring::Entry::new(PROVIDER_KEYRING_SERVICE, &user) {
        let _ = entry.delete_credential();
    }
}

