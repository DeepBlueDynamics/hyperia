//! models.rs — the single source of truth for model knowledge.
//!
//! Every "which model / how does this model behave" fact lives HERE, not
//! scattered through providers, bootstub, doors, api handlers, or HTML.
//! Consumers: ghost/mod.rs + bootstub.rs (defaults), ghost/provider.rs
//! (endpoint routing + token param naming), doors.rs (small-model
//! classification), ghost/api.rs (curated ollama list + UI defaults served
//! via /api/ghost/capabilities so shell.html stops hardcoding model ids).
//!
//! History: a stale `claude-opus-4-7` sat in the picker catalog and
//! `claude-sonnet-4-6` was duplicated as the anthropic default in THREE
//! places (ghost/mod.rs, bootstub.rs, provider.rs) — nobody noticed because
//! there was no one place to look. That's the failure mode this module ends.

// ---------------------------------------------------------------------------
// Defaults
// ---------------------------------------------------------------------------

/// Default model when the user has set a provider but no model. UI pickers
/// receive this via /api/ghost/capabilities `model_defaults` — do not
/// duplicate these ids in HTML/JS.
/// Defaults are each provider's TOP CHEAP/FAST model (per user policy) — the
/// picker offers the full catalog for stepping up.
pub fn default_model(provider: &str) -> &'static str {
    match provider {
        "anthropic" => "claude-haiku-4-5",
        "openai" => "gpt-5-mini",
        "gemini" => "gemini-3-flash-preview",
        "grok" => "grok-4.3",
        "ollama" => "qwen3:8b",
        _ => "qwen3:8b",
    }
}

/// Per-provider defaults as JSON for the shell/config UI (served on
/// capabilities). Keys match the provider ids the UI uses.
pub fn model_defaults_json() -> serde_json::Value {
    serde_json::json!({
        "anthropic": default_model("anthropic"),
        "openai":    default_model("openai"),
        "gemini":    default_model("gemini"),
        "grok":      default_model("grok"),
        "ollama":    default_model("ollama"),
    })
}

// ---------------------------------------------------------------------------
// Curation / allowlists
// ---------------------------------------------------------------------------

/// Recommended local Ollama models (native tool calling + compact footprint).
pub const OLLAMA_LOCAL_RECOMMENDED: &[&str] = &[
    "qwen3:8b",
    "qwen3:4b",
    "qwen3:14b",
    "gemma4:e4b",
    "gemma4:12b",
    "ministral-3:3b",
    "llama3.1:8b",
];

/// Common Ollama Cloud model tags (`ollama pull <tag>` downloads a tiny remote
/// manifest; inference runs in Ollama Cloud with large context windows).
pub const OLLAMA_CLOUD_MODELS: &[&str] = &[
    "gemma4:cloud",
    "gemma4:31b-cloud",
    "glm-5.3-flash:cloud",
    "glm-5.2:cloud",
    "qwen3.5:cloud",
    "qwen3-coder:480b-cloud",
    "deepseek-v3.2:cloud",
    "gpt-oss:120b-cloud",
];

/// Combined curated Ollama allowlist (local + cloud).
pub const OLLAMA_CURATED: &[&str] = &[
    "qwen3:8b",
    "qwen3:4b",
    "qwen3:14b",
    "gemma4:e4b",
    "gemma4:12b",
    "ministral-3:3b",
    "llama3.1:8b",
    "gemma4:cloud",
    "gemma4:31b-cloud",
    "glm-5.3-flash:cloud",
    "glm-5.2:cloud",
    "qwen3.5:cloud",
    "qwen3-coder:480b-cloud",
    "deepseek-v3.2:cloud",
    "gpt-oss:120b-cloud",
];

/// Curated sensible/cheap models for Nemesis8 (`n8`) providers used by Ghost.
/// Models with `has_levels = true` support selectable effort levels
/// (`low` / `medium` / `high` / `xhigh`).
pub fn n8_provider_models_json(provider: &str) -> serde_json::Value {
    match provider.to_ascii_lowercase().as_str() {
        "antigravity" => serde_json::json!([
            {"id": "gemini-helium-low", "base": "gemini-helium", "label": "Gemini Helium (Low)", "levels": ["low", "medium", "high", "xhigh"]},
            {"id": "gemini-4-hydrogen-low", "base": "gemini-4-hydrogen", "label": "Gemini Hydrogen (Low)", "levels": ["low", "medium", "high", "xhigh"]},
            {"id": "gemini-4-carbon-low", "base": "gemini-4-carbon", "label": "Gemini Carbon (Low)", "levels": ["low", "medium", "high"]},
            {"id": "gemini-4-neon-low", "base": "gemini-4-neon", "label": "Gemini Neon (Low)", "levels": ["low", "medium", "high", "xhigh"]},
            {"id": "default", "label": "Provider default (n8 configured)"}
        ]),
        "claude" => serde_json::json!([
            {"id": "claude-haiku-4-5", "label": "Claude Haiku 4.5 (fast / cheap)"},
            {"id": "claude-sonnet-4-6", "label": "Claude Sonnet 4.6"},
            {"id": "claude-opus-4-6", "label": "Claude Opus 4.6"},
            {"id": "default", "label": "Provider default (n8 configured)"}
        ]),
        "codex" => serde_json::json!([
            {"id": "gpt-5-mini", "label": "GPT-5 Mini (fast / cheap)"},
            {"id": "gpt-5.4-mini", "label": "GPT-5.4 Mini"},
            {"id": "gpt-5.4", "label": "GPT-5.4"},
            {"id": "default", "label": "Provider default (n8 configured)"}
        ]),
        "grok" => serde_json::json!([
            {"id": "grok-4.3", "label": "Grok 4.3 (fast)"},
            {"id": "grok-4", "label": "Grok 4"},
            {"id": "default", "label": "Provider default (n8 configured)"}
        ]),
        _ => serde_json::json!([
            {"id": "default", "label": "Provider default (n8 configured)"}
        ]),
    }
}

/// Models served ONLY by OpenAI's /v1/responses endpoint (they 404 on
/// /v1/chat/completions): the codex, -pro, and deep-research variants. Base
/// chat models and the standard reasoning models (o1/o3/o4-mini) support
/// both, so they stay on chat/completions.
pub fn needs_responses_api(model: &str) -> bool {
    let m = model.to_ascii_lowercase();
    m.contains("codex") || m.contains("-pro") || m.contains("deep-research")
}

/// api.openai.com rejects `max_tokens` on reasoning/gpt-5.x chat models
/// ("use max_completion_tokens") but accepts max_completion_tokens on all
/// current chat models. OpenAI-COMPATIBLE servers (llama.cpp,
/// vLLM, Ollama) generally only know `max_tokens` — key off the endpoint.
pub fn uses_max_completion_tokens(endpoint: &str) -> bool {
    endpoint.contains("api.openai.com")
}

/// Heuristic: is this a small / local model that benefits most from a tight
/// tool menu, a slim system prompt, slimmed tool schemas, and temperature 0?
///
/// True for Ollama, any OpenAI-compatible endpoint that is NOT
/// api.openai.com (llama.cpp, vLLM, …), or a model name carrying a small-
/// parameter tag.
/// True when an Ollama model tag or endpoint runs in Ollama Cloud rather than
/// on a local GPU (e.g. `glm-5.3-flash:cloud`, `qwen3-coder:480b-cloud`,
/// `deepseek-v3.2:cloud`, or `https://ollama.com`). Cloud models have large
/// native context windows and should not be clamped to local small-model limits.
pub fn is_ollama_cloud_model(model: &str, endpoint: &str) -> bool {
    let m = model.trim().to_ascii_lowercase();
    let e = endpoint.trim().to_ascii_lowercase();
    m.ends_with(":cloud") || m.ends_with("-cloud") || e.contains("ollama.com")
}

pub fn is_small_model(provider: &str, model: &str, endpoint: &str) -> bool {
    let p = provider.trim().to_lowercase();
    if p == "ollama" {
        return !is_ollama_cloud_model(model, endpoint);
    }
    if p == "openai" && !endpoint.contains("api.openai.com") {
        return true;
    }
    let m = model.to_lowercase();
    const SMALL_TAGS: &[&str] = &["e4b", "e2b", "1b", "2b", "3b", "4b", "mini-local"];
    SMALL_TAGS.iter().any(|t| m.contains(t))
}

/// Assumed context window when config.agent.context_tokens is unset (0).
/// Local Ollama requests `num_ctx: 16384` explicitly via `/api/chat`, so 16k
/// gives tool doors + thinking models (gemma4/qwen3) comfortable headroom.
pub fn default_context_tokens(small: bool) -> usize {
    if small { 16384 } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn responses_api_routing() {
        assert!(needs_responses_api("gpt-5-codex"));
        assert!(needs_responses_api("o1-pro"));
        assert!(needs_responses_api("o4-mini-deep-research"));
        assert!(!needs_responses_api("gpt-4o"));
        assert!(!needs_responses_api("o4-mini"));
        assert!(!needs_responses_api("gpt-5"));
    }

    #[test]
    fn small_model_classification() {
        assert!(is_small_model("ollama", "anything", "http://localhost:11434"));
        assert!(is_small_model("openai", "whatever", "http://localhost:8080"));
        assert!(!is_small_model("openai", "gpt-4o", "https://api.openai.com"));
        assert!(!is_small_model("anthropic", "claude-sonnet-5", "https://api.anthropic.com"));
        assert!(!is_small_model("ollama", "glm-5.3-flash:cloud", "http://localhost:11434"));
        assert!(!is_small_model("ollama", "qwen3-coder:480b-cloud", "http://localhost:11434"));
        assert!(is_ollama_cloud_model("glm-5.3-flash:cloud", "http://localhost:11434"));
        assert!(!is_ollama_cloud_model("qwen3:8b", "http://localhost:11434"));
    }

    #[test]
    fn defaults_exist_for_all_providers() {
        for p in ["anthropic", "openai", "gemini", "ollama"] {
            assert!(!default_model(p).is_empty(), "no default for {p}");
        }
    }
}
