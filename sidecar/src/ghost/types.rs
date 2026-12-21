use serde::{Deserialize, Serialize};

/// What the SSE stream sends to the Ghost browser window.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum GhostEvent {
    #[serde(rename = "text_delta")]
    TextDelta { text: String },
    #[serde(rename = "tool_start")]
    ToolStart { name: String, id: String },
    #[serde(rename = "tool_result")]
    ToolResult { id: String, name: String, input: serde_json::Value, output: String },
    /// Fires for show_input / show_button / show_picker tools right before
    /// the dispatch blocks on user input. The renderer uses this to render
    /// the matching inline widget (passing `input` through). The agent's
    /// `tool_result` arrives later when the user submits via
    /// POST /api/ghost/ui-response.
    #[serde(rename = "show_widget")]
    ShowWidget { id: String, kind: String, input: serde_json::Value },
    /// Mounts a self-contained dynamic UI widget (HTML+CSS+JS in one srcdoc
    /// string) into the chat scrollback. Non-blocking — agent continues
    /// immediately. The widget fetches its data via
    /// GET /api/ghost/widget/:id/data?key=<exposed-key> and can queue
    /// actions back to the agent via POST /api/ghost/widget/:id/action.
    /// `exposes` allowlists the data keys the widget may fetch; `permits`
    /// allowlists the action names it may request.
    #[serde(rename = "tool_mount")]
    ToolMount {
        id: String,
        name: String,
        srcdoc: String,
        exposes: Vec<String>,
        permits: Vec<String>,
        height: u32,
        #[serde(default)]
        surface: String,
        #[serde(default)]
        agent_readable: bool,
    },
    /// Live push update for an already-mounted widget (`tool_mount_update`).
    #[serde(rename = "tool_mount_update")]
    ToolMountUpdate {
        id: String,
        version: u64,
        data: serde_json::Value,
    },
    /// Tier 1 inline TUI visualization block (sparklines, bar charts, tables)
    /// rendered directly inside the Ghost chat transcript so it scrolls naturally.
    #[serde(rename = "tui_block")]
    TuiBlock {
        title: String,
        kind: String,
        lines: Vec<String>,
    },
    /// Native TUI widget/app inside the Hyperia pane:
    /// - `placement = "inline"`: loads directly inside the scrollable chat/prompt output
    /// - `placement = "float"`: floats at an anchored corner/edge (`top-left`, `top-middle`,
    ///   `top-right`, `left-middle`, `right-middle`, `bottom-left`, `bottom-middle`, `bottom-right`)
    ///   strictly above the prompt shelf so it never pushes the prompt off-screen.
    #[serde(rename = "tui_widget")]
    TuiWidget {
        id: String,
        action: String,
        title: String,
        placement: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        position: Option<String>,
        lines: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        width: Option<u32>,
    },
    #[serde(rename = "watercooler")]
    Watercooler {
        summary: String,
        tool_calls: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    Retrying { attempt: u32, wait_secs: u64 },
    #[serde(rename = "done")]
    Done { stop_reason: String, turns: usize },
    #[serde(rename = "error")]
    Error { message: String },
    #[serde(rename = "stats")]
    Stats { input_tokens: u64, output_tokens: u64, tool_calls: usize, turns: usize },
    #[serde(rename = "thinking_start")]
    ThinkingStart { id: String },
    #[serde(rename = "thinking_delta")]
    ThinkingDelta { id: String, text: String },
    #[serde(rename = "thinking_end")]
    ThinkingEnd { id: String },
    /// Live status line (e.g. "Loading gemma4:12b into Ollama…" or "Launching n8 (antigravity)…").
    #[serde(rename = "status")]
    Status { text: String },
    /// Emitted when the directory-scoped toolbox changes (publish/update/delete/rollback)
    /// so sibling tabs and UI panels invalidate cached catalogs immediately.
    #[serde(rename = "tools_changed")]
    ToolsChanged {
        workspace_id: String,
        generation: u64,
        summary: String,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub input_schema: serde_json::Value,
}

/// A pending tool call accumulated from streaming deltas.
#[derive(Debug, Clone)]
pub struct PendingToolCall {
    pub id: String,
    pub name: String,
    pub json_fragments: String,
}

/// Normalized events from the streaming provider.
#[derive(Debug)]
pub enum ProviderEvent {
    TextDelta(String),
    ToolCallStart { id: String, name: String },
    ToolCallDelta { id: String, json_fragment: String },
    ToolCallEnd { id: String },
    Usage { input_tokens: u64, output_tokens: u64 },
    MessageStop { stop_reason: String },
    Retrying { attempt: u32, wait_secs: u64 },
    Error(String),
    ThinkingStart { id: String },
    ThinkingDelta { id: String, text: String },
    ThinkingEnd { id: String },
    Status(String),
}

/// Ghost agent config, loaded from the shared Hyperia config.
///
/// Provider is explicit — no string-prefix detection. The renderer (or the
/// settings agent via model_catalog/show_picker) writes both
/// `config.agent.provider` and `config.agent.model` together so routing is
/// unambiguous. Tokens and endpoints come from
/// `config.providers.<provider>.{token, endpoint}` so users can keep multiple
/// providers configured side-by-side and switch agent.model without
/// re-pasting keys.
#[derive(Debug, Clone)]
pub struct GhostConfig {
    /// One of: "anthropic", "openai", "gemini", "ollama". Lower-case.
    pub provider: String,
    /// The full model id (e.g. "claude-sonnet-4-6", "gpt-4o", "llama3.2").
    /// Pass through verbatim to the underlying provider.
    pub model: String,
    /// API key for cloud providers. Empty string for ollama local.
    pub api_key: String,
    /// HTTP endpoint base. Falls back to a built-in default per provider:
    ///   anthropic → https://api.anthropic.com
    ///   openai    → https://api.openai.com
    ///   gemini    → https://generativelanguage.googleapis.com
    ///   ollama    → http://localhost:11434
    pub endpoint: String,
    pub max_turns: usize,
    /// Resolved MCP-tool-doors settings for this run (enabled/cap/small),
    /// derived once at config load from `config.agent.tool_doors` + provider +
    /// env so the provider, the loop, and the compressor all agree.
    pub doors: crate::doors::DoorConfig,
    /// Hard context-window budget in tokens (`config.agent.context_tokens`,
    /// 0 = off). When >0 the agent loop trims older messages deterministically
    /// so system + tools + history fits (e.g. 8000 for a small local model).
    pub context_tokens: usize,
    /// Opt-in flag (`config.agent.n8_danger`, default false): when true,
    /// passes `--danger` to `n8` for Ghost `n8:<provider>` runs.
    pub n8_danger: bool,
    /// Optional explicit workspace directory (`config.agent.n8_workspace`)
    /// used when a Ghost `n8:<provider>` chat request doesn't specify one.
    pub n8_workspace: String,
    /// Per-model resolved settings (`config.agent.model_settings.<model>` merged over defaults).
    pub model_settings: crate::models::ModelSettings,
}

/// Chat request from the browser / TUI.
#[derive(Debug, Deserialize)]
pub struct ChatRequest {
    pub message: String,
    /// Per-pane / per-client session identifier so concurrent Ghost panes
    /// keep isolated conversation histories and cancellation flags.
    #[serde(default)]
    pub session_id: Option<String>,
    /// Explicit target workspace directory for `n8:<provider>` and session turns.
    #[serde(default)]
    pub workspace: Option<String>,
    /// Optional expected session generation for stale-write protection.
    #[serde(default)]
    pub generation: Option<u64>,
    /// Optional per-turn idempotency key so retries never duplicate execution.
    #[serde(default)]
    pub idempotency_key: Option<String>,
}
