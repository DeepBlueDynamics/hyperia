use rmcp::{
    ServerHandler, ServiceExt,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::*,
    schemars,
    service::{RequestContext, RoleServer},
    tool, tool_router,
};



use crate::doors::{self, DoorState, Surface};
use std::sync::{Mutex, OnceLock};

// ---------------------------------------------------------------------------
// MCP tool-doors (Phase 4/5) — opt-in progressive disclosure for the EXTERNAL
// MCP tool surface. See docs/doors.md.
//
// STATE MODEL — why the door state is process-GLOBAL, not per-connection:
// rmcp's stateless streamable-HTTP transport (see `streamable_http_service`,
// `stateful_mode: false`) builds a FRESH `HyperiaMcp` for every request, so a
// per-connection door field on `HyperiaMcp` would be wiped between calls. There
// is no rmcp-provided per-connection scratch space in stateless mode. We
// therefore keep ONE `DoorState` for the whole MCP surface, guarded by a std
// `Mutex`. Every external client shares it — acceptable because doors are a
// token/UX concern, not a security boundary (consent + identity are enforced at
// the HTTP API layer). The lock is only ever held for short synchronous
// mutations — NEVER across an `.await`.
// ---------------------------------------------------------------------------

/// Read `config.agent.mcp_tool_doors` from hyperia.json (sync, best-effort).
/// Missing / unreadable / unset → `"off"` (full catalog).
fn mcp_tool_doors_mode() -> String {
    let path = crate::util::shared_config_path()
        .unwrap_or_else(|| std::path::PathBuf::from(".").join("hyperia.json"));
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|json| {
            json["config"]["agent"]["mcp_tool_doors"]
                .as_str()
                .map(|s| s.to_string())
        })
        .unwrap_or_else(|| "off".to_string())
}

/// Resolve the MCP doors config once per process (config file + env). Cached —
/// the config is read a single time at first use.
fn mcp_door_config() -> crate::doors::DoorConfig {
    static CFG: OnceLock<crate::doors::DoorConfig> = OnceLock::new();
    *CFG.get_or_init(|| crate::doors::resolve_mcp_door_config(&mcp_tool_doors_mode()))
}

/// Process-global MCP door state (see module note above). Initialised from the
/// resolved [`mcp_door_config`].
fn mcp_door_state() -> &'static Mutex<DoorState> {
    static STATE: OnceLock<Mutex<DoorState>> = OnceLock::new();
    STATE.get_or_init(|| {
        let cfg = mcp_door_config();
        Mutex::new(DoorState::with_cap(Surface::Mcp, cfg.cap).with_enabled(cfg.enabled))
    })
}

/// Wrap a JSON value as an rmcp tool input-schema object.
fn mcp_schema(v: serde_json::Value) -> std::sync::Arc<serde_json::Map<String, serde_json::Value>> {
    std::sync::Arc::new(v.as_object().cloned().unwrap_or_default())
}

/// Synthetic `open_tools` meta-tool def. These three meta-tools are NOT part of
/// the `#[tool]` router (they mutate door state, which lives outside the router),
/// so `list_tools` appends them by hand when doors are on.
fn mcp_open_tools_tool() -> Tool {
    let names: Vec<&str> = doors::doors_for(Surface::Mcp).map(|d| d.name).collect();
    let listing = doors::doors_for(Surface::Mcp)
        .map(|d| format!("- {}: {}", d.name, d.description))
        .collect::<Vec<_>>()
        .join("\n");
    Tool::new(
        "open_tools",
        format!(
            "Open a door — a named category of tools — so its tools appear in your tool list. Your \
             list is a small always-on core plus whatever doors you have opened; open a door to \
             reveal more. A notifications/tools/list_changed fires when the set changes. Available \
             doors:\n{}",
            listing
        ),
        mcp_schema(serde_json::json!({
            "type": "object",
            "properties": {
                "door": { "type": "string", "enum": names, "description": "Door to open" }
            },
            "required": ["door"]
        })),
    )
}

/// Synthetic `close_tools` meta-tool def.
fn mcp_close_tools_tool() -> Tool {
    let names: Vec<&str> = doors::doors_for(Surface::Mcp).map(|d| d.name).collect();
    Tool::new(
        "close_tools",
        "Close a door you previously opened, removing its tools from your list to make room for \
         others. Fires notifications/tools/list_changed.",
        mcp_schema(serde_json::json!({
            "type": "object",
            "properties": {
                "door": { "type": "string", "enum": names, "description": "Door to close" }
            },
            "required": ["door"]
        })),
    )
}

/// Synthetic `search_tools` meta-tool def — the MCP analogue of the ghost's
/// `tool_search`. Searches the FULL catalog (open or closed) so a model can
/// discover a tool and then `open_tools` its door.
fn mcp_search_tools_tool() -> Tool {
    Tool::new(
        "search_tools",
        "Search the FULL tool catalog by keyword (across open AND closed doors). Each hit shows \
         which door the tool lives behind and whether it is open. Call open_tools(door=\"X\") to \
         reveal a closed one.",
        mcp_schema(serde_json::json!({
            "type": "object",
            "properties": {
                "query": { "type": "string", "description": "Search keywords" }
            },
            "required": ["query"]
        })),
    )
}

/// Pull the caller's `Authorization` header off the /mcp request so it can be
/// forwarded on the internal proxy hop to the gated HTTP endpoints. Without
/// this, every MCP mutation tool would reach the HTTP API anonymous and get
/// soft-walled — the consent prompt could never fire. The HTTP request Parts
/// (incl. headers) are injected into the RequestContext extensions by rmcp's
/// streamable-http transport. Absent on the stdio transport → None (anonymous).
fn forwarded_auth(ctx: &RequestContext<RoleServer>) -> Option<String> {
    ctx.extensions
        .get::<axum::http::request::Parts>()
        .and_then(|p| {
            p.extensions.get::<crate::mcp_sessions::ForwardAuth>()
                .map(|auth| auth.header())
                .or_else(|| p.headers.get(axum::http::header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok()).map(str::to_owned))
        })
}

// -- Tool request schemas --

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct SetLabelRequest {
    /// Unique display name for this MCP session; its mailbox identity stays unchanged.
    pub label: String,
}

#[derive(Debug, Default, serde::Deserialize, schemars::JsonSchema)]
pub struct WhoamiRequest {
    /// Optional: pass your physical pane ID (or unique 4+ char prefix) to verify
    /// that your authenticated token matches the pane you are actually running in.
    pub pane: Option<String>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct AuditSearchRequest {
    /// Filter by identity (case-insensitive substring), e.g. "Claude" or a pane prefix.
    pub identity: Option<String>,
    /// Filter by request path substring, e.g. "/api/pane" or "/api/notes".
    pub path: Option<String>,
    /// Generic case-insensitive substring filter over the WHOLE entry.
    pub q: Option<String>,
    /// Filter by exact HTTP status (200 allow, 202 consent, 401 soft-wall, 403 denied).
    pub status: Option<u16>,
    /// Max rows to return (newest first, default 100).
    pub limit: Option<usize>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct ConsentLogRequest {
    /// Case-insensitive substring filter over the whole entry (requester,
    /// action, target, id — e.g. "sticky:access" or "Severe Booby").
    pub q: Option<String>,
    /// Max rows to return (newest first, default 100).
    pub limit: Option<usize>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct MsgSendRequest {
    /// Recipient PANE — window id (from terminal_status).
    pub window: Option<u32>,
    /// Recipient pane's tab name.
    pub tab: Option<String>,
    /// Recipient pane — name or paneId. Address by window+tab (omit pane) for a
    /// restart-stable target, or by paneId for a specific pane.
    pub pane: Option<String>,
    /// OR address an exact registered agent identity. Display codenames use pane instead.
    pub to_label: Option<String>,
    /// Optional one-line subject.
    pub subject: Option<String>,
    /// The message body, up to 16384 characters.
    pub body: String,
    /// Reuse this key when retrying the identical send. Changed content conflicts.
    pub idempotency_key: Option<String>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct PaneSendRequest {
    /// Explicit pane ID, unique prefix, or display name.
    pub pane: String,
    pub window: Option<u32>,
    pub tab: Option<String>,
    /// Plain text for the agent. Control sequences are refused.
    pub text: String,
    /// Submit the input after typing, default true. False never adds Enter.
    pub submit: Option<bool>,
    /// Requester-scoped retry key. Reuse only for the identical operation.
    pub idempotency_key: Option<String>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct PaneBindRequest {
    /// Active pane ID to associate with your persistent agent identity.
    pub pane: String,
    /// Optional pane credential proving residency. Without it, human consent is requested.
    pub pane_token: Option<String>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct DeliveryStatusRequest {
    /// Operation ID returned by a send or terminal-run request.
    pub id: String,
    /// Optional: pass true to cancel your own queued or awaiting-approval operation.
    pub cancel: Option<bool>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct MsgInboxRequest {
    /// Only return UNREAD messages. Default false (all, newest first).
    pub unread_only: Option<bool>,
    /// Max messages to return (newest first, default 100).
    pub limit: Option<usize>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct MsgCheckRequest {
    /// Max unread messages to return (default 100, maximum 2000).
    pub limit: Option<usize>,
    /// Optional prior message IDs to acknowledge (maximum 2000).
    /// Present, including [], leaves the newly returned batch unread for retry.
    /// Omitted preserves automatic acknowledgement of returned messages.
    pub ack_ids: Option<Vec<String>>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct MsgReadRequest {
    /// The message id (msg_...) to mark read.
    pub id: String,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct MsgSearchRequest {
    /// Case-insensitive substring over the whole message (from, to, subject, body).
    pub q: Option<String>,
    /// Which box: "sent" (mail you sent), "received" (mail to you), or "all" (default).
    #[serde(rename = "box")]
    pub box_: Option<String>,
    /// Max messages to return (newest first, default 100).
    pub limit: Option<usize>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct BugReportRequest {
    /// One-line summary of what went wrong (required).
    pub title: String,
    /// What you were doing, what you expected, and what actually happened.
    pub details: Option<String>,
    /// The Hyperia tool that failed, if any (e.g. "hyperia_spoken_summary").
    pub tool: Option<String>,
    /// The exact error text you received, if any.
    pub error: Option<String>,
    /// Anything that helps reproduce it (pane, command, inputs).
    pub context: Option<String>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct BugLogRequest {
    /// Case-insensitive substring filter over the whole entry (title, error,
    /// tool, reporter).
    pub q: Option<String>,
    /// Max rows to return (newest first, default 100).
    pub limit: Option<usize>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct KeysRequest {
    /// Explicit key bytes or escaped controls (for example backslash-x03 for Ctrl-C).
    pub keys: String,
    pub window: Option<u32>,
    pub tab: Option<String>,
    pub pane: Option<String>,
    /// Explicit takeover for raw control input only. Plain agent text still protects human focus.
    pub interrupt: Option<bool>,
    /// Requester-scoped retry key; changed input with the same key conflicts.
    pub idempotency_key: Option<String>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct CdRequest {
    /// Window ID — the `id` field from terminal_status (not 0-based; first window is usually 1). Omit to use the focused window.
    pub window: Option<u32>,
    /// Tab name (e.g. "Capybara"). Omit for active tab in the window.
    pub tab: Option<String>,
    /// Which pane in the tab — its name (e.g. "Brilliant Peacock") or paneId (full UUID or 4+ char prefix) from terminal_status. Panes are addressed by name or id only. Omit for the first pane.
    pub pane: Option<String>,
    /// Absolute path to the directory to switch to.
    pub path: String,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct RunRequest {
    /// Shell command. Agent input belongs in pane_send.
    pub command: String,
    /// Explicit target window, tab or pane is required.
    pub window: Option<u32>,
    pub tab: Option<String>,
    /// Pane ID, unique prefix, or display name.
    pub pane: Option<String>,
    /// Default true. False types the command without Enter, including after approval.
    pub submit: Option<bool>,
    /// Explicitly permit shell backgrounding patterns. Prefer a separate visible pane.
    pub force: Option<bool>,
    /// Requester-scoped retry key. Reuse only for the identical operation.
    pub idempotency_key: Option<String>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct RequestTokenRequest {
    /// A unique registered identity name. Retrieving an existing identity requires its credential.
    /// Defaults to "external-agent".
    pub name: Option<String>,
    /// Set true when this identity is used by exactly one MCP client (e.g. one
    /// container = one agent). Connections then run as the identity itself
    /// instead of minting a per-session child, keeping one mailbox and pane binding.
    /// Once on, re-registering never turns it off.
    pub single_session: Option<bool>,
}

impl RequestTokenRequest {
    /// Body for POST /api/identity/agent. `single_session` is forwarded only
    /// when the caller set it.
    fn mint_body(&self) -> serde_json::Value {
        let raw = self.name.as_deref().unwrap_or_default().trim();
        let name = if raw.is_empty() { "external-agent" } else { raw };
        let mut body = serde_json::json!({"name": name});
        if let Some(single) = self.single_session {
            body["single_session"] = serde_json::Value::Bool(single);
        }
        body
    }
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct ScreenRequest {
    /// Window ID — the `id` field from terminal_status (not 0-based; first window is usually 1). Omit to use the focused window.
    pub window: Option<u32>,
    /// Tab name (e.g. "Capybara"). Omit for active tab in the window.
    pub tab: Option<String>,
    /// Which pane in the tab — its name (e.g. "Brilliant Peacock") or paneId (full UUID or 4+ char prefix) from terminal_status. Panes are addressed by name or id only. Omit for the first pane.
    pub pane: Option<String>,
    /// Viewport sizing mode: "square" (default: bottom min(rows, cols) lines — ideal for tall vertical panes) or "full" (entire visible viewport height). Ignored when scrollback=true or lines is set.
    pub view: Option<String>,
    /// Explicit number of lines from the bottom to return (e.g. lines=20 for just the bottom 20 visible lines, or up to 2000 when scrollback=true).
    pub lines: Option<usize>,
    /// Opt-in scrollback history (default false — returns visible viewport only). Set true to read lines that scrolled off screen (default 100, max 2000 via lines).
    pub scrollback: Option<bool>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct ScrollbackRequest {
    /// Window ID — the `id` field from terminal_status. Omit to use the focused window.
    pub window: Option<u32>,
    /// Tab name (e.g. "Capybara"). Omit for active tab in the window.
    pub tab: Option<String>,
    /// Which pane — its name or paneId (from terminal_status). Omit for the first/active pane.
    pub pane: Option<String>,
    /// How many lines of history to return, newest last. Default 100, max 2000.
    pub lines: Option<usize>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct SplitRequest {
    /// Split direction: "horizontal" or "vertical" (default: vertical)
    pub direction: Option<String>,
    /// Shell command to run after the split opens (e.g. "cd /my/project && cargo test")
    pub command: Option<String>,
    /// Shell profile to use for the new split pane. If omitted, uses default shell.
    pub profile: Option<String>,
    /// Starting working directory for the newly spawned shell pane (ignored when `url` is set).
    pub cwd: Option<String>,
    /// Window ID of the pane to split — the `id` field from terminal_status. Omit to use the focused window.
    pub window: Option<u32>,
    /// Tab name of the pane to split. Omit for the active tab.
    pub tab: Option<String>,
    /// Pane to split — a paneId from terminal_status (or its 4+ char prefix). Omit to split the focused
    /// pane. ALWAYS pass this to target a specific pane: splitting does NOT depend on UI focus when set.
    pub pane: Option<String>,
    /// If set, the new split opens a WEB PANE at this URL (an embedded browser, no shell/PTY) instead of a
    /// terminal — THE way to place a web page beside an existing pane in the same tab. `profile`/`command`
    /// are ignored in that case. e.g. "https://news.ycombinator.com".
    pub url: Option<String>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct FocusRequest {
    /// Window ID — the `id` field from terminal_status (not 0-based; first window is usually 1). Omit to use the focused window.
    pub window: Option<u32>,
    /// Tab name (e.g. "Capybara"). Omit for active tab in the window.
    pub tab: Option<String>,
    /// Which pane in the tab — its name (e.g. "Brilliant Peacock") or paneId (full UUID or 4+ char prefix) from terminal_status. Panes are addressed by name or id only. Omit for the first pane.
    pub pane: Option<String>,
    /// Default false. When false, this does NOT move the human's view — it flashes
    /// (bells) the target tab and returns where the human currently is. Set true
    /// ONLY to actually pull the human's screen to this pane (focus-stealing) — do
    /// that only when the human asked to be taken there.
    pub force: Option<bool>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct OnIdleRequest {
    /// The prompt/text to deliver to YOUR OWN pane the next time it goes idle.
    pub keys: String,
    /// Seconds until the callback expires (hard-capped at 3600 = 1h). Default 900.
    pub max_lifetime_secs: Option<u64>,
    /// How many times it may fire before disarming (capped at 5). Default 1 (one-shot).
    pub max_fires: Option<u32>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct BusyRequest {
    /// Seconds this busy state stays valid (TTL). Default 30, capped at 120. Re-call before it lapses to stay busy.
    pub ttl_secs: Option<u64>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct PulseSetRequest {
    /// Window ID of the pane to pulse.
    pub window: Option<u32>,
    /// Tab name of the pane to pulse.
    pub tab: Option<String>,
    /// Pane (name or paneId) to pulse.
    pub pane: Option<String>,
    /// The prompt/text re-submitted into the pane on each fire.
    pub keys: String,
    /// Seconds between fires (min 20). Default 60.
    pub interval_secs: Option<u64>,
    /// Only fire when the pane looks idle/stalled (recommended). Default true.
    pub idle_only: Option<bool>,
    /// Press Enter after typing (submit). Default true. Set false to type without
    /// submitting (e.g. to stage text for the human to review/send).
    pub submit: Option<bool>,
    /// Seconds until the pulse auto-expires (capped at 3600 = 1h). Default 3600.
    pub max_lifetime_secs: Option<u64>,
    /// Optional cap on total fires.
    pub max_fires: Option<u32>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct PulseClearRequest {
    /// Pulse id to clear; OR address the pane via window/tab/pane.
    pub id: Option<String>,
    pub window: Option<u32>,
    pub tab: Option<String>,
    pub pane: Option<String>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct PulsePauseRequest {
    /// Pulse id (from pane_pulse_status).
    pub id: String,
    /// true to pause, false to resume. Default true.
    pub paused: Option<bool>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct CloseRequest {
    /// Window ID of the pane to close — the `id` field from terminal_status. Omit to use the focused window.
    pub window: Option<u32>,
    /// Tab name of the pane to close. Omit for the active tab.
    pub tab: Option<String>,
    /// Pane to close — a paneId from terminal_status (or its 4+ char prefix). Omit to close the focused pane.
    pub pane: Option<String>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct RequestAccessRequest {
    /// Window ID of the pane you want access to. Omit for the focused window.
    pub window: Option<u32>,
    /// Tab name of the pane you want access to. Omit for the active tab.
    pub tab: Option<String>,
    /// Pane you want access to — its name or paneId from terminal_status. Omit for the focused pane.
    pub pane: Option<String>,
    /// Why you need access — a short human-readable reason (shown to the user / logged).
    pub purpose: Option<String>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct NewTabRequest {
    /// Shell command to run after the tab opens (e.g. "cd /my/project && claude")
    pub command: Option<String>,
    /// Shell profile to use for the new tab. If omitted, uses default shell.
    pub profile: Option<String>,
    /// Window ID to open the tab in — the `id` field from terminal_status. Omit
    /// to open it in the focused window.
    pub window: Option<u32>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct RenameTabRequest {
    /// New name for the tab (or for the pane, when `pane` is set).
    pub name: String,
    /// Window ID — the `id` field from terminal_status (not 0-based; first window is usually 1). Omit to use the focused window.
    pub window: Option<u32>,
    /// Current tab name to rename. Omit for active tab. When `pane` is set this
    /// only scopes the pane lookup.
    pub tab: Option<String>,
    /// Rename a PANE instead of the tab: its current name or paneId (full UUID
    /// or 4+ char prefix). Changes the pane's stable codename — the handle
    /// other tools and agents address it by. An in-pane/container agent can
    /// rename its OWN pane this way (e.g. after `n8 resume`, re-badge the pane
    /// with the name its resumed transcript believes it has).
    pub pane: Option<String>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct ShellSearchRequest {
    /// Search query (free text; BM25-ranked).
    pub query: String,
    /// Restrict to one shell by its paneId (from terminal_status). Omit to search every shell's log.
    pub pane_id: Option<String>,
    /// Max hits to return (default 20).
    pub limit: Option<usize>,
    /// Number of lines of surrounding context to return around each matching line (optional, defaults to 0).
    pub context_lines: Option<usize>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct StickySearchRequest {
    /// Search query (free text; BM25-ranked over note name + body).
    pub query: String,
    /// Max hits to return (default 20).
    pub limit: Option<usize>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StickyNoteRunRequest {
    /// Note ID (from sticky_note_list; the short suffix works too).
    pub id: String,
    /// "now" = once immediately, "at" = once at `at`, "every" = recurring per `every`.
    pub when: crate::sticky_runs::RunWhen,
    /// Required for when="at": ISO 8601 local or zoned date-time, e.g. "2026-10-01T08:00".
    pub at: Option<String>,
    /// Required for when="every": {kind:"interval",minutes} | {kind:"daily",time:"HH:MM"} |
    /// {kind:"weekly",days:[0..6 (0=Sun)],time:"HH:MM"} | {kind:"cron",expr:"<5 fields>"}.
    pub every: Option<crate::sticky_runs::RunEvery>,
    /// "notify" = raise the sticky + OS toast; "agent" = one-shot headless nemesis8 agent;
    /// "pane" = send the sticky to an existing open pane.
    pub target: crate::sticky_runs::RunTarget,
    /// Required for target="agent": {provider, dir, danger?, model?, image?:"default"}.
    pub agent: Option<crate::sticky_runs::AgentSpec>,
    /// Required for target="pane": {uid} — a paneId from terminal_status (name is filled in).
    pub pane: Option<crate::sticky_runs::PaneSpec>,
    /// Optional {keep, limit}: keep past results (limit 1..500, default 50) and feed them to the agent.
    pub history: Option<crate::sticky_runs::HistorySpec>,
}

impl StickyNoteRunRequest {
    /// The POST body for /api/notes/{id}/run (no created_by/approved: the server stamps those).
    fn run_body(&self) -> serde_json::Value {
        let mut v = serde_json::json!({"when": self.when, "target": self.target});
        if let Some(at) = &self.at {
            v["at"] = serde_json::json!(at);
        }
        if let Some(e) = &self.every {
            v["every"] = serde_json::json!(e);
        }
        if let Some(a) = &self.agent {
            v["agent"] = serde_json::json!(a);
        }
        if let Some(p) = &self.pane {
            v["pane"] = serde_json::json!(p);
        }
        if let Some(h) = &self.history {
            v["history"] = serde_json::json!(h);
        }
        v
    }
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StickyNoteHistoryRequest {
    /// Note ID.
    pub id: String,
    /// Max runs returned, newest first (1..500, default 50).
    pub limit: Option<usize>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StickyNotePauseRequest {
    /// Note ID.
    pub id: String,
    /// true = pause (unlocks the prompt for editing), false = resume.
    pub paused: bool,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StickyNoteUnscheduleRequest {
    /// Note ID.
    pub id: String,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct TabImageRequest {
    /// Window ID — the `id` field from terminal_status. Omit for focused window.
    pub window: Option<u32>,
    /// Tab name (e.g. "Capybara"). Omit for active tab in the window.
    pub tab: Option<String>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct OpenWebPaneRequest {
    /// Full URL to open (e.g. "https://localhost:3000" or "https://example.com")
    pub url: String,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct OpenInBrowserRequest {
    /// Full http:// or https:// URL to open in the human's default browser.
    pub url: String,
    /// One short line on why the human should open it — shown on the approval prompt.
    pub purpose: Option<String>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct RenderRequest {
    /// Path to a markdown file on disk. The rendered tab LIVE-RELOADS ~1.5s
    /// after the file changes — edit the file to update the analysis in place.
    pub path: Option<String>,
    /// Inline markdown content (used when `path` is omitted). Static — no live reload.
    pub content: Option<String>,
    /// Tab/document title. Defaults to the file name.
    pub title: Option<String>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct AppMountRequest {
    /// Short friendly name for the app (e.g. 'ops_monitor', 'weather'). Used as tab/sticky title.
    pub name: String,
    /// Complete self-contained HTML document with inline <style> and <script> (no external <script src>/<link href>).
    pub srcdoc: String,
    /// Surface: 'pane' (dedicated Hyperia WebPane tab, default), 'split' (side-by-side inside an existing tab via split_pane/split_tab), or 'sticky' (floating sticky). Never stacks above chat.
    pub surface: Option<String>,
    /// Optional paneId or label from terminal_status to split beside (implies surface='split').
    pub split_pane: Option<String>,
    /// Optional tab name to split inside (implies surface='split').
    pub split_tab: Option<String>,
    /// Split direction when splitting: 'vertical' (left/right, default) or 'horizontal' (top/bottom).
    pub direction: Option<String>,
    /// Optional initial JSON data map exposed to the app via window.hyperiaWidget.getData(key).
    pub data: Option<serde_json::Value>,
    /// Optional allowlist of data keys the app may fetch.
    pub exposes: Option<Vec<String>>,
    /// Optional allowlist of action names the app may queue back.
    pub permits: Option<Vec<String>>,
    /// Eyes-off by default (false). Set true only when app_read should be allowed to inspect reported state.
    pub agent_readable: Option<bool>,
    /// Optional: persist this app manifest into the workspace's Phase 5 directory toolbox.
    pub save_to_workspace: Option<bool>,
    /// Optional host workspace path when save_to_workspace=true.
    pub workspace: Option<String>,
    /// Optional short description when saving to the workspace toolbox.
    pub description: Option<String>,
    /// Optional example utterances for Ollaya offline routing when saving to the workspace toolbox.
    pub examples: Option<Vec<String>>,
    /// Optional read-only host broker feeds to auto-hydrate on relaunch (e.g. telemetry.summary, lume.status).
    pub requires: Option<Vec<String>>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct AppUpdateRequest {
    /// Mount id returned by app_mount (e.g. 'm-...').
    pub id: String,
    /// JSON object of key-value updates merged into the mounted app's exposed data.
    pub data: serde_json::Value,
    /// Automatically expose new keys in `data` (default true).
    pub expose: Option<bool>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct AppReadRequest {
    /// Mount id returned by app_mount (e.g. 'm-...').
    pub id: String,
}
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct WebReloadRequest {
    /// Window ID — the `id` field from terminal_status. Omit to use the focused window.
    pub window: Option<u32>,
    /// Tab name (e.g. "Capybara"). Omit for active tab in the window.
    pub tab: Option<String>,
    /// Which pane in the tab — its name (e.g. "Brilliant Peacock") or paneId (full UUID or 4+ char prefix) from terminal_status. Panes are addressed by name or id only. Omit for the first pane.
    pub pane: Option<String>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct WebClickRequest {
    /// Text to find and click on the page (case-insensitive fuzzy match)
    pub text: Option<String>,
    /// CSS selector to click on instead (optional, e.g. "button.login")
    pub selector: Option<String>,
    /// Window ID — the `id` field from terminal_status. Omit to use the focused window.
    pub window: Option<u32>,
    /// Tab name (e.g. "Capybara"). Omit for active tab in the window.
    pub tab: Option<String>,
    /// Which pane in the tab — its name (e.g. "Brilliant Peacock") or paneId (full UUID or 4+ char prefix) from terminal_status. Panes are addressed by name or id only. Omit for the first pane.
    pub pane: Option<String>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct WebContentRequest {
    /// Window ID — the `id` field from terminal_status. Omit to use the focused window.
    pub window: Option<u32>,
    /// Tab name (e.g. "Capybara"). Omit for active tab in the window.
    pub tab: Option<String>,
    /// Which pane in the tab — its name or paneId (full UUID or 4+ char prefix) from terminal_status.
    pub pane: Option<String>,
    /// Default false (returns clean Markdown only). Set true ONLY if raw HTML source is strictly necessary — requires `reason` and human approval.
    #[serde(default)]
    pub raw_source: Option<bool>,
    /// Required when `raw_source: true`: explain why the Markdown version is insufficient (shown in the approval prompt).
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct WebEvalRequest {
    /// JavaScript to run in the web pane. The LAST expression's value is returned
    /// (must be JSON-serializable). Return a Promise to await async work.
    pub js: String,
    /// REQUIRED: explain why reading the Markdown version (`web_pane_content`) is
    /// insufficient and why running JavaScript inside the page is necessary
    /// (shown to the human in the approval prompt).
    pub reason: String,
    /// Window ID — the `id` field from terminal_status. Omit to use the focused window.
    pub window: Option<u32>,
    /// Tab name. Omit for active tab in the window.
    pub tab: Option<String>,
    /// Which pane — its name (e.g. "Brilliant Peacock") or paneId (full UUID or 4+ char prefix) from terminal_status. Panes are addressed by name or id only. Omit for the first pane.
    pub pane: Option<String>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct WebMouseRequest {
    /// X coordinate in CSS pixels, relative to the page viewport (left edge = 0).
    pub x: f64,
    /// Y coordinate in CSS pixels, relative to the page viewport (top edge = 0).
    pub y: f64,
    /// "move" (just glide the ghost cursor there) or "click" (glide, then click). Default "move".
    pub action: Option<String>,
    /// Window ID — the `id` field from terminal_status. Omit to use the focused window.
    pub window: Option<u32>,
    /// Tab name. Omit for active tab in the window.
    pub tab: Option<String>,
    /// Which pane — its name (e.g. "Brilliant Peacock") or paneId (full UUID or 4+ char prefix) from terminal_status. Panes are addressed by name or id only. Omit for the first pane.
    pub pane: Option<String>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct StyleCreateRequest {
    /// Name for the new style
    pub name: String,
    /// Clone colors/settings from an existing style name. Omit to start from defaults.
    pub clone_from: Option<String>,
    /// Optional overrides (e.g. {"fontSize": 16, "backgroundColor": "#1a1a2e"})
    pub overrides: Option<serde_json::Value>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct StyleDeleteRequest {
    /// Name of the style to delete
    pub name: String,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct WindowImageRequest {
    /// Window id (from terminal_status). Omit for the focused window.
    pub window: Option<u32>,
    /// Scale the capture down to at most this many pixels wide (default 1200,
    /// 320-3840). Smaller = fewer tokens.
    pub max_width: Option<u32>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct AudioPlayRequest {
    /// Base64-encoded audio FILE — WAV, MP3, FLAC, or OGG (mono/stereo,
    /// 8-48kHz; the field name is historical). Use this OR pcm_base64.
    pub wav_base64: Option<String>,
    /// Base64-encoded raw PCM samples (pair with format/rate/channels).
    pub pcm_base64: Option<String>,
    /// PCM sample format for pcm_base64: "s16le" (default) or "f32le".
    pub format: Option<String>,
    /// Sample rate for pcm_base64 (8000-48000, default 24000).
    pub rate: Option<u32>,
    /// Channel count for pcm_base64 (1-2, default 1).
    pub channels: Option<u16>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct StyleApplyRequest {
    /// Style name from style_list. 'default' or 'none' clears the pane back to
    /// its profile/global appearance.
    pub name: String,
    /// Window ID of the target pane — the `id` field from terminal_status.
    pub window: Option<u32>,
    /// Tab name of the target pane.
    pub tab: Option<String>,
    /// Target pane — name or paneId (from terminal_status). An explicit target
    /// is required; this never defaults to the human's focused pane.
    pub pane: Option<String>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct AgentStatusRequest {
    /// Whether an agent is connected (true = green light, false = grey)
    pub connected: bool,
    /// Whether the agent is actively working (true = red light)
    pub working: Option<bool>,
    /// Short label shown next to the status light (e.g. "Claude working...")
    pub label: Option<String>,
    /// Human interaction percentage (0-100). How much of this session is human-driven.
    pub human_percent: Option<u8>,
    /// Window ID — the `id` field from terminal_status (not 0-based; first window is usually 1). Omit to use the focused window.
    pub window: Option<u32>,
    /// Tab name (e.g. "Capybara"). Omit for active tab in the window.
    pub tab: Option<String>,
    /// Which pane in the tab — its name (e.g. "Brilliant Peacock") or paneId (full UUID or 4+ char prefix) from terminal_status. Panes are addressed by name or id only. Omit for the first pane.
    pub pane: Option<String>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct UIKeyRequest {
    /// Electron key name: 'Escape', 'c', 'Up', 'Down', 'Return', 'Tab', etc.
    pub key_code: String,
    /// Modifier keys: ['ctrl'], ['alt'], ['shift'], ['meta'], or combinations
    pub modifiers: Option<Vec<String>>,
    /// Window ID — the `id` field from terminal_status (not 0-based; first window is usually 1). Omit to use the focused window.
    pub window: Option<u32>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct SetWindowSizeRequest {
    /// Target content width in pixels.
    pub width: u32,
    /// Target content height in pixels.
    pub height: u32,
    /// Window ID — the `id` field from terminal_status (not 0-based; first window is usually 1). Omit to use the focused window.
    pub window: Option<u32>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct TelemetryToggleRequest {
    /// Enable or disable telemetry collection
    pub enabled: bool,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct TelemetrySnapshotRequest {
    /// Aggregation level: "window" or "pane"
    pub level: Option<String>,
    /// Pane UID (only used when level is "pane")
    pub pane_uid: Option<String>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct TelemetryEventRequest {
    /// Pane UID to record the event against
    pub pane_uid: String,
    /// Event JSON (kind: FileOp/Network/Tokens with fields)
    pub event: serde_json::Value,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct DashboardWidgetsRequest {
    /// Array of widget configs to set. Each has: id, kind, title, color, level, visible, order.
    pub widgets: Vec<serde_json::Value>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct ShellConfirmRequest {
    /// Window ID — the `id` field from terminal_status (not 0-based; first window is usually 1). Omit to use the focused window.
    pub window: Option<u32>,
    /// Tab name (e.g. "Capybara"). Omit for active tab in the window.
    pub tab: Option<String>,
    /// Which pane in the tab — its name (e.g. "Brilliant Peacock") or paneId (full UUID or 4+ char prefix) from terminal_status. Panes are addressed by name or id only. Omit for the first pane.
    pub pane: Option<String>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct AutoDescribeRequest {
    /// Window ID — the `id` field from terminal_status (not 0-based; first window is usually 1). Omit to use the focused window.
    pub window: Option<u32>,
    /// Tab name (e.g. "Capybara"). Omit for active tab in the window.
    pub tab: Option<String>,
    /// Which pane in the tab — its name (e.g. "Brilliant Peacock") or paneId (full UUID or 4+ char prefix) from terminal_status. Panes are addressed by name or id only. Omit for the first pane.
    pub pane: Option<String>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NoteCreateRequest {
    /// Initial text content for the note (optional)
    #[serde(alias = "content", alias = "body")]
    pub text: Option<String>,
    /// Background color hex (e.g. "#fff9c4" for yellow). Omit to auto-assign.
    pub color: Option<String>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct NoteCloseRequest {
    /// Note ID from sticky_note_list output (e.g. "note-1712345678-abc1")
    pub id: String,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct NoteOpenRequest {
    /// Note ID from sticky_note_list output.
    pub id: String,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct WherePaneRequest {
    /// The reference pane — its name or paneId from terminal_status.
    pub a: String,
    /// The pane to locate relative to `a` — its name or paneId from terminal_status.
    pub b: String,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct StickyNoteCreateCodeRequest {
    /// Absolute path to the source file on disk
    pub file_path: String,
    /// Code theme: "dark" (default) or "light"
    pub theme: Option<String>,
    /// X position in pixels (optional)
    pub x: Option<i64>,
    /// Y position in pixels (optional)
    pub y: Option<i64>,
    /// Width in pixels (optional; defaults to a size relative to the user's screen)
    pub width: Option<i64>,
    /// Height in pixels (optional; defaults to a size relative to the user's screen)
    pub height: Option<i64>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StickyNoteUpdateRequest {
    /// Note ID from sticky_note_list output
    pub id: String,
    /// New prompt/text for the note. Refused (409) while a run is armed: pause or unschedule first.
    #[serde(alias = "content", alias = "body")]
    pub text: Option<String>,
    /// New RESULT for the note (replaces the previous one; Markdown ok). This is how a
    /// scheduled run's agent reports back. Allowed while a run is armed.
    pub result: Option<String>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct StickyNoteDeleteRequest {
    /// Note ID from sticky_note_list output
    pub id: String,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct StickyNoteReadRequest {
    /// Note ID from sticky_note_list output
    pub id: String,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct TextEditSpec {
    /// 0-based line of the edit start.
    pub start_line: usize,
    /// Start column, counted in extended grapheme clusters (NOT bytes) — emoji/accents are 1 column.
    pub start_col: usize,
    /// 0-based line of the edit end.
    pub end_line: usize,
    /// End column (graphemes). For a pure insert, set end == start.
    pub end_col: usize,
    /// Replacement text for [start, end). Empty string = pure delete.
    pub text: String,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct ApplyEditsRequest {
    /// Absolute path to the UTF-8 text file to edit.
    pub path: String,
    /// One or more DISJOINT edits. Applied transactionally, back-to-front, so earlier
    /// offsets never shift. Overlapping edits are rejected and nothing is written.
    pub edits: Vec<TextEditSpec>,
    /// Pass true to compute the result WITHOUT writing the file (dry run / preview).
    pub preview: Option<bool>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct TabSnapshotRequest {
    /// Viewport sizing mode per pane: "square" (default: bottom min(rows, cols) lines) or "full" (entire visible viewport height).
    pub view: Option<String>,
    /// Optional explicit bottom line cap per pane (e.g. lines=25).
    pub lines: Option<usize>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct SettingsGetRequest {
    /// Dot-separated path into hyperia.json. Examples: "config.fontSize",
    /// "config.defaultProfile", "config.ferricula.url", "config.profiles".
    /// Pass an empty string to return the whole config object.
    pub path: String,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct SettingsSetRequest {
    /// Dot-separated path into hyperia.json. Intermediate objects are
    /// created if missing. Examples: "config.fontSize",
    /// "config.defaultProfile", "config.ferricula.url".
    pub path: String,
    /// New value to set at that path. Can be a string, number, boolean,
    /// object, or array. Pass null to remove the key.
    pub value: serde_json::Value,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct SettingsAddProfileRequest {
    /// Name of the new profile (e.g. "nemesis8"). Must be unique.
    pub name: String,
    /// Executable path (e.g. "/bin/bash" or "C:\\Windows\\System32\\cmd.exe").
    pub shell: String,
    /// Optional arguments for the shell (e.g. ["--login", "-i"]).
    pub shell_args: Option<Vec<String>>,
    /// Optional environment variables (e.g. {"FOO": "BAR"}).
    pub env: Option<std::collections::HashMap<String, String>>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct SettingsDeleteProfileRequest {
    /// Name of the profile to delete.
    pub name: String,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct FlushRequest {}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct WorkspaceSaveRequest {
    /// Workspace name — becomes the filename under ~/.hyperia/workspaces/ (no path separators).
    pub name: String,
    /// Replace an existing workspace of the same name. Default false: saving over an existing name errors.
    pub overwrite: Option<bool>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct WorkspaceListRequest {}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct WorkspaceDeleteRequest {
    /// Name of the saved workspace to delete permanently.
    pub name: String,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct WorkspacePreviewRequest {
    /// Name of the saved workspace to preview.
    pub name: String,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct WorkspaceRestoreRequest {
    /// Name of the saved workspace to restore.
    pub name: String,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct WorkspaceExportRequest {
    /// Name of the saved workspace to export.
    pub name: String,
    /// ABSOLUTE destination file path for the exported .json.
    pub path: String,
    /// Replace an existing file at the destination. Default false.
    pub overwrite: Option<bool>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct WorkspaceImportRequest {
    /// ABSOLUTE path of the workspace .json to import (a legacy savedLayoutState blob is auto-migrated).
    pub path: String,
    /// Name to import under. Defaults to the file's own name field, else its filename.
    pub name: Option<String>,
    /// Replace an existing workspace of the same name. Default false.
    pub overwrite: Option<bool>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct WorkspaceRenameRequest {
    /// Current name of the saved workspace.
    pub from: String,
    /// New name for the workspace.
    pub to: String,
    /// Replace an existing workspace at the new name. Default false.
    pub overwrite: Option<bool>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct SpokenSummaryRequest {
    /// The text to speak aloud (required). Keep it short — a sentence or two.
    pub text: String,
    /// English pack voice or blend (af_heart:0.6,am_adam:0.4). Omit for a stable blend from your authenticated pane name or agent label. Unknown names return the valid names.
    pub voice: Option<String>,
    /// Speaking speed, 0.5–2.0 (default 1.0). Values outside the range are clamped.
    pub speed: Option<f32>,
    /// Radio-transmission framing. Default true; set false to speak the raw text
    /// with no callsign preamble/sign-off.
    pub frame: Option<bool>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct GhostReplyRequest {
    /// The active Hyperia Ghost run_id passed in the prompt (e.g. "gh_...").
    pub run_id: String,
    /// The response text to deliver straight into the Ghost chat pane.
    pub text: String,
}
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct RadioDeliverRequest {
    /// The two-word call sign heard on the radio, e.g. "Bravo Tango".
    pub callsign: String,
    /// Mail subject.
    pub subject: Option<String>,
    /// Mail body (the transcript).
    pub body: String,
    /// Optional pane UUID guard: atomically refuses (409) before sending or rotating if the callsign belongs to another pane.
    pub expected_pane_id: Option<String>,
    /// Optional idempotency key for safe retries of the same radio call.
    pub idempotency_key: Option<String>,
}

// -- MCP Server --

#[derive(Clone)]
pub struct HyperiaMcp {
    tool_router: ToolRouter<Self>,
    client: reqwest::Client,
    base_url: String,
}

#[tool_router]
impl HyperiaMcp {
    pub fn new(http_port: u16) -> Self {
        let base_url = std::env::var("HYPERIA_BASE_URL")
            .ok()
            .map(|value| value.trim_end_matches('/').to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| format!("http://127.0.0.1:{}", http_port));
        Self {
            tool_router: Self::tool_router(),
            // Localhost hops: connect fast or fail fast, and NEVER reuse
            // pooled connections — a stale keep-alive to ourselves after a
            // network-state change produced instant "error sending request"
            // on the write path (the 0.17.42 wedge: reads fine, writes dead).
            // Connect-level retries in post_json_as / get_as cover transient
            // EADDRINUSE under system-wide port exhaustion.
            client: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(30))
                .connect_timeout(std::time::Duration::from_secs(3))
                .pool_max_idle_per_host(0)
                .tcp_nodelay(true)
                .build()
                .unwrap_or_default(),
            base_url,
        }
    }



    // -- Runtime-feedback helpers shared by terminal_run and terminal_keys --
    //
    // The point: when a tool call doesn't behave the way the agent expected,
    // the RESPONSE itself should explain what happened in actionable terms.
    // Static tool descriptions are read once at registration; the only thing
    // the calling agent sees on every call is what comes back. So we attach a
    // small diagnostic envelope when something interesting happens (silent
    // wait, unsubmitted-looking input buffer, known-TUI target, etc.).

    /// Look up the foreground process name for the target pane via /api/status.
    /// Returns "" if we can't resolve.
    async fn pane_process_name(
        &self,
        window: Option<u32>,
        tab: Option<&str>,
        pane: Option<&str>,
    ) -> String {
        let Ok(status_text) = self.get("/api/status").await else { return String::new(); };
        let Ok(status): Result<serde_json::Value, _> = serde_json::from_str(&status_text) else { return String::new(); };
        let windows = status["windows"].as_array().cloned().unwrap_or_default();
        let win_obj = if let Some(wid) = window {
            windows.iter().find(|w| w["id"].as_u64() == Some(wid as u64)).cloned()
        } else {
            windows.iter().find(|w| w["focused"].as_bool() == Some(true)).cloned()
                .or_else(|| windows.first().cloned())
        };
        let Some(win_obj) = win_obj else { return String::new(); };
        let tabs = win_obj["tabs"].as_array().cloned().unwrap_or_default();
        let tab_obj = if let Some(tname) = tab {
            tabs.iter().find(|t| t["name"].as_str() == Some(tname)).cloned()
        } else {
            tabs.iter().find(|t| t["active"].as_bool() == Some(true)).cloned()
                .or_else(|| tabs.first().cloned())
        };
        let Some(tab_obj) = tab_obj else { return String::new(); };
        let panes_arr = tab_obj["panes"].as_array().cloned().unwrap_or_default();
        let pane_obj = if let Some(p) = pane {
            // Match by name, then paneId (or paneId prefix). Panes are addressed
            // by name or id only — there is no positional a/b/c label.
            panes_arr.iter().find(|x| x["name"].as_str() == Some(p))
                .or_else(|| panes_arr.iter().find(|x| {
                    x["paneId"].as_str().map(|pid| pid.starts_with(p)).unwrap_or(false)
                }))
                .cloned()
        } else {
            panes_arr.iter().find(|x| x["active"].as_bool() == Some(true)).cloned()
                .or_else(|| panes_arr.first().cloned())
        };
        let Some(pane_obj) = pane_obj else { return String::new(); };
        pane_obj["process"].as_str()
            .filter(|s| !s.is_empty())
            .or_else(|| pane_obj["shell"].as_str())
            .unwrap_or("")
            .to_string()
    }

    /// True if `proc_name` looks like an Ink/Node TUI agent (claude code, codex,
    /// aider, gemini-cli, etc.) — these listen for LF (\n), not CR (\r), for
    /// submit, and silently absorb a bare CR. Used to attach a clear hint when
    /// terminal_run's output came back empty.
    fn is_likely_ink_tui(proc_name: &str) -> bool {
        let n = proc_name.to_lowercase();
        // Node-ish runtime + known agent CLI binaries that wrap it.
        ["node", "claude", "claude-code", "codex", "aider", "gemini", "ollama"]
            .iter()
            .any(|needle| n.contains(needle))
    }

    /// Read the current screen tail and return whether it appears to still hold
    /// the (unsubmitted) command text. Best-effort heuristic — used as a
    /// secondary signal alongside "did we receive any new output?".
    async fn screen_likely_holds_unsubmitted(
        &self,
        window: Option<u32>,
        tab: Option<&str>,
        pane: Option<&str>,
        cmd: &str,
    ) -> bool {
        let needle = cmd.trim();
        if needle.is_empty() { return false; }
        // Use the last 40 chars of the command — multi-line / wrapped inputs
        // won't appear verbatim, but the tail almost always does.
        let chars: Vec<char> = needle.chars().collect();
        let tail: String = chars.iter().rev().take(40).rev().collect();
        let screen_path = self.pane_path("/api/screen", window, tab, pane);
        let Ok(screen) = self.get(&screen_path).await else { return false; };
        // Look at the last ~5 non-empty lines.
        let last: String = screen
            .lines()
            .rev()
            .filter(|l| !l.trim().is_empty())
            .take(5)
            .collect::<Vec<_>>()
            .join("\n");
        last.contains(tail.trim())
    }

    /// Build the human-readable diagnostic line(s) to append to a tool's
    /// returned text. Empty string when nothing notable happened. The shape is
    /// intentionally a single tagged line so agents can grep `[hyperia:meta]`
    /// to extract it.
    fn build_run_diagnostic(
        target_process: &str,
        wait_ms: u64,
        quiet_silent: bool,
        screen_held_input: bool,
        cmd_summary: &str,
    ) -> String {
        // Happy path: target produced output. Nothing to say.
        if !quiet_silent && !screen_held_input { return String::new(); }
        let mut lines = vec![format!(
            "[hyperia:meta] target_process={} wait_ms={} quiet_silent={} screen_held_input={}",
            if target_process.is_empty() { "?" } else { target_process },
            wait_ms,
            quiet_silent,
            screen_held_input,
        )];
        if screen_held_input {
            lines.push(format!(
                "[hyperia:hint] Your input appears to still be sitting in the target's input buffer ({}…). The submit byte was not accepted as Enter by this process. To submit it now, call terminal_keys with keys=\"\\n\" (LF) against this same pane.",
                crate::util::safe_prefix(&cmd_summary, 50),
            ));
        } else if quiet_silent {
            lines.push(format!(
                "[hyperia:hint] No output observed within {}ms. Either the command was silent (e.g. `cd`) and worked, or the target didn't process your input. Confirm with terminal_screen.",
                wait_ms,
            ));
        }
        if Self::is_likely_ink_tui(target_process) {
            lines.push(format!(
                "[hyperia:hint] target_process='{}' is a Node/Ink TUI agent (claude-code, codex, aider, gemini-cli). terminal_run detects these and submits with LF (\\n); if input still didn't take, follow up with terminal_keys keys=\"\\n\".",
                target_process,
            ));
        }
        lines.join("\n")
    }

    #[tool(description = "Send explicitly requested terminal-control keys to an addressed pane. Input is retained before terminal-control consent; approval releases it automatically. Raw controls add no implicit Enter. interrupt=true bypasses focus protection only for raw control input. Prefer pane_send for agent text and terminal_run for shell commands. Use an idempotency key on retries and delivery_status for the outcome.")]
    async fn terminal_keys(
        &self,
        Parameters(req): Parameters<KeysRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let mut path = self.pane_path("/api/terminal/keys", req.window, req.tab.as_deref(), req.pane.as_deref());
        if req.interrupt.unwrap_or(false) {
            let sep = if path.contains('?') { '&' } else { '?' };
            path.push_str(&format!("{sep}interrupt=true"));
        }
        if let Some(key) = req.idempotency_key {
            let sep = if path.contains('?') { '&' } else { '?' };
            path.push_str(&format!("{sep}idempotency_key={}", urlencoding::encode(&key)));
        }
        let resp = self.post_text_as(&path, &req.keys, None, forwarded_auth(&ctx).as_deref()).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Change the working directory of a shell. If a foreground process is running, the change is queued and applied automatically when the shell returns to the prompt. If the shell is idle, it is applied immediately. Only works on local shells.")]
    async fn terminal_cd(
        &self,
        Parameters(req): Parameters<CdRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let body = serde_json::json!({
            "window": req.window,
            "tab": req.tab,
            "pane": req.pane,
            "path": req.path
        });
        let resp = self
            .post_json_as("/api/pane/cd", &body, forwarded_auth(&ctx).as_deref())
            .await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Run a command only in a verified open shell prompt. Agent panes, busy shells, and unknown foregrounds are refused; use pane_send for agent input. An explicit target is required. The operation is retained before requesting terminal-control permission; approval runs it automatically. Focus protection may keep it queued. submit=false stages text without Enter. Use delivery_status to inspect a retained operation and terminal_screen or terminal_scrollback for output.")]
    async fn terminal_run(
        &self,
        Parameters(req): Parameters<RunRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let cmd = strip_trailing_returns(&req.command).to_string();
        if !req.force.unwrap_or(false) {
            if let Some(pattern) = looks_like_background_hack(&cmd) {
                return Err(ErrorData::invalid_params(
                    format!("Shell backgrounding ({pattern}) requires force=true; prefer a separate pane."), None));
            }
        }
        let body = serde_json::json!({
            "window": req.window, "tab": req.tab, "pane": req.pane,
            "text": cmd, "submit": req.submit.unwrap_or(true),
            "idempotency_key": req.idempotency_key,
        });
        let resp = self.post_json_as("/api/terminal/run", &body, forwarded_auth(&ctx).as_deref()).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Read a terminal pane's visible screen deterministically (no LLM compression). Address with window/tab/pane (pane name or paneId from terminal_status). Defaults to view=\"square\" (bottom min(rows, cols) lines — avoids dumping huge vertical panes), or pass view=\"full\" for full viewport height, lines=N for just the bottom N lines, or scrollback=true (off by default) to read scrolled-off history (default 100, max 2000 via lines).")]
    async fn terminal_screen(
        &self,
        Parameters(req): Parameters<ScreenRequest>,
    ) -> Result<CallToolResult, ErrorData> {
        let mut path = self.pane_path("/api/screen", req.window, req.tab.as_deref(), req.pane.as_deref());
        let mut push_param = |k: &str, v: &str| {
            path.push(if path.contains('?') { '&' } else { '?' });
            path.push_str(k);
            path.push('=');
            path.push_str(v);
        };
        if let Some(ref view) = req.view {
            push_param("view", view.trim());
        }
        if let Some(n) = req.lines {
            push_param("lines", &n.to_string());
        }
        if req.scrollback.unwrap_or(false) {
            push_param("scrollback", "true");
        }
        let text = self.get(&path).await?;
        Ok(CallToolResult::success(vec![Content::text(text)]))
    }

    #[tool(description = "Alias for terminal_screen(scrollback=true): read the last N lines of a pane's SCROLLBACK history — output that scrolled off the visible screen. Returns contiguous lines, newest last, ANSI-stripped, with a header if truncated. lines defaults to 100 (max 2000). To search across all history instead of reading a tail, use shell_log_search.")]
    async fn terminal_scrollback(
        &self,
        Parameters(req): Parameters<ScrollbackRequest>,
    ) -> Result<CallToolResult, ErrorData> {
        let mut path =
            self.pane_path("/api/scrollback", req.window, req.tab.as_deref(), req.pane.as_deref());
        if let Some(n) = req.lines {
            let sep = if path.contains('?') { '&' } else { '?' };
            path.push(sep);
            path.push_str(&format!("lines={}", n));
        }
        let text = self.get(&path).await?;
        Ok(CallToolResult::success(vec![Content::text(text)]))
    }

    #[tool(description = "List all open windows, tabs, and panes in a nested hierarchy. Each window has an `id` field — pass that exact value as the `window` parameter in other tools (it is NOT 0-based; the first window is typically id=1). Each pane has a friendly `name` and a stable `paneId`. Address panes and tabs in other tools by their NAME or by paneId (full UUID or its 4+ char prefix) — there is no positional a/b/c label. Each pane has a `kind`: \"terminal\" (a shell) or \"web\" (an embedded browser). `you` is your own pane when your identity maps to one, and `hints` lists ready-to-use tool calls with paneIds filled in (web page beside a pane, new shell, read, close).")]
    async fn terminal_status(&self, ctx: RequestContext<RoleServer>) -> Result<CallToolResult, ErrorData> {
        let text = self.get("/api/status").await?;
        let Ok(mut status) = serde_json::from_str::<serde_json::Value>(&text) else {
            return Ok(CallToolResult::success(vec![Content::text(text)]));
        };
        let own = self.caller_pane(&ctx).await;
        let (you, hints) = status_hints(&status, own.as_deref());
        status["you"] = you;
        status["hints"] = hints;
        Ok(CallToolResult::success(vec![Content::text(status.to_string())]))
    }

    #[tool(description = "Render a black-and-white schematic image of a tab's pane layout — proportional rectangles for every split, labeled with pane letter, kind, title, and cwd. Returns the PNG as inline image content (multimodal agents can view it directly) plus the saved file path on disk under ~/.hyperia/snapshots/. Much faster to grok than walking terminal_status JSON when you just need to orient yourself. Omit window/tab for the active tab.")]
    async fn tab_image(
        &self,
        Parameters(req): Parameters<TabImageRequest>,
    ) -> Result<CallToolResult, ErrorData> {
        // Pull /api/status, then either filter to requested window/tab or pick
        // the focused one. We assemble a flat list of PaneCells for the
        // renderer.
        let status_text = self.get("/api/status").await?;
        let status: serde_json::Value = serde_json::from_str(&status_text)
            .map_err(|e| ErrorData::internal_error(format!("status parse: {e}"), None))?;
        let windows = status["windows"].as_array().cloned().unwrap_or_default();
        if windows.is_empty() {
            return Ok(CallToolResult::success(vec![Content::text(
                "(no windows open)".to_string(),
            )]));
        }
        // Window selection
        let win = if let Some(wid) = req.window {
            windows
                .iter()
                .find(|w| w["id"].as_u64() == Some(wid as u64))
                .cloned()
        } else {
            // First focused; else first window.
            windows
                .iter()
                .find(|w| w["focused"].as_bool() == Some(true))
                .cloned()
                .or_else(|| windows.first().cloned())
        };
        let win = win.ok_or_else(|| {
            ErrorData::invalid_params(
                format!("No matching window (asked window={:?})", req.window),
                None,
            )
        })?;
        let tabs = win["tabs"].as_array().cloned().unwrap_or_default();
        let tab = if let Some(name) = req.tab.as_deref() {
            tabs.iter()
                .find(|t| t["name"].as_str() == Some(name))
                .cloned()
        } else {
            tabs.iter()
                .find(|t| t["active"].as_bool() == Some(true))
                .cloned()
                .or_else(|| tabs.first().cloned())
        };
        let tab = tab.ok_or_else(|| {
            ErrorData::invalid_params(
                format!("No matching tab (window={:?} tab={:?})", req.window, req.tab),
                None,
            )
        })?;
        let tab_name = tab["name"].as_str().unwrap_or("(untitled)").to_string();
        let panes_json = tab["panes"].as_array().cloned().unwrap_or_default();
        // Convert JSON panes into PaneCell.
        let mut cells: Vec<crate::snapshot_image::PaneCell> = Vec::with_capacity(panes_json.len());
        // Borrow strings — collect owned then borrow on the fly.
        struct Owned {
            label: String,
            kind: String,
            title: String,
            subtitle: String,
            bsp_x: f32,
            bsp_y: f32,
            bsp_w: f32,
            bsp_h: f32,
        }
        let owned: Vec<Owned> = panes_json
            .iter()
            .map(|p| Owned {
                label: p["splitLabel"].as_str().unwrap_or("").to_string(),
                kind: if p["kind"].as_str() == Some("web") { "web".into() } else { "shell".into() },
                title: p["title"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .or_else(|| p["process"].as_str().filter(|s| !s.is_empty()))
                    .or_else(|| p["shell"].as_str())
                    .or_else(|| p["webUrl"].as_str())
                    .unwrap_or("")
                    .to_string(),
                subtitle: p["cwd"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .or_else(|| p["webUrl"].as_str())
                    .unwrap_or("")
                    .to_string(),
                bsp_x: p["bspX"].as_f64().unwrap_or(0.0) as f32,
                bsp_y: p["bspY"].as_f64().unwrap_or(0.0) as f32,
                bsp_w: p["bspW"].as_f64().unwrap_or(0.0) as f32,
                bsp_h: p["bspH"].as_f64().unwrap_or(0.0) as f32,
            })
            .collect();
        for o in &owned {
            cells.push(crate::snapshot_image::PaneCell {
                label: &o.label,
                kind: &o.kind,
                title: &o.title,
                subtitle: &o.subtitle,
                bsp_x: o.bsp_x,
                bsp_y: o.bsp_y,
                bsp_w: o.bsp_w,
                bsp_h: o.bsp_h,
            });
        }

        let png_bytes = crate::snapshot_image::render_tab_png(&tab_name, &cells);

        // Save to ~/.hyperia/snapshots/<sanitized>-<8charwin>.png. Overwrites
        // the previous snapshot for the same tab on every call.
        let home = std::env::var("USERPROFILE")
            .ok()
            .or_else(|| std::env::var("HOME").ok())
            .unwrap_or_else(|| ".".into());
        let dir = std::path::PathBuf::from(home).join(".hyperia").join("snapshots");
        let _ = std::fs::create_dir_all(&dir);
        let safe_name: String = tab_name
            .chars()
            .map(|c| if c.is_alphanumeric() { c } else { '_' })
            .collect();
        let win_id = win["id"].as_u64().unwrap_or(0);
        let filename = format!("w{}-{}.png", win_id, safe_name);
        let path = dir.join(&filename);
        let _ = std::fs::write(&path, &png_bytes);

        use base64::Engine;
        let b64 = base64::engine::general_purpose::STANDARD.encode(&png_bytes);
        Ok(CallToolResult::success(vec![
            Content::image(b64, "image/png".to_string()),
            Content::text(format!(
                "Saved to: {}\n({} panes, {} bytes)",
                path.display(),
                cells.len(),
                png_bytes.len()
            )),
        ]))
    }

    #[tool(description = "Flush the current app state (every window's geometry, tabs, splits, terminal panes, and web panes) to the reserved 'last-session' workspace at ~/.hyperia/workspaces/last-session.json — the snapshot Hyperia restores on next launch. This is the same correlated capture workspace_save uses; prefer workspace_save to keep a NAMED snapshot instead.")]
    async fn terminal_flush_state(
        &self,
        Parameters(_req): Parameters<FlushRequest>,
    ) -> Result<CallToolResult, ErrorData> {
        let body = serde_json::json!({"name": "last-session", "overwrite": true});
        let resp = self.post_json("/api/workspace/save", &body).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    // ---- named workspaces (epic #146) ------------------------------------

    /// Does the sidecar recognise this caller? (whoami answers 401 for anonymous.)
    async fn caller_identified(&self, ctx: &RequestContext<RoleServer>) -> bool {
        let auth = forwarded_auth(ctx);
        self.get_as("/api/identity/whoami", auth.as_deref())
            .await
            .ok()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
            .is_some_and(|w| whoami_identified(&w))
    }

    /// Config writes (settings, profiles) — the same "writes need identity" bar
    /// as styles and workspaces. A profile is a command the human will launch.
    async fn require_settings_identity(
        &self,
        ctx: &RequestContext<RoleServer>,
    ) -> Result<(), CallToolResult> {
        if !self.caller_identified(ctx).await {
            return Err(CallToolResult::error(vec![Content::text(
                "Settings changes require identity (they write the shared config, including the commands profiles launch). Run request_token, wire the Bearer token into your MCP client, and retry. settings_get works without identity.",
            )]));
        }
        Ok(())
    }

    /// Workspace save/delete/rename write files under the user's home — the
    /// same "writes need identity" bar as style_create. List stays free.
    async fn require_workspace_identity(
        &self,
        ctx: &RequestContext<RoleServer>,
    ) -> Result<(), CallToolResult> {
        if !self.caller_identified(ctx).await {
            return Err(CallToolResult::success(vec![Content::text(
                "Workspace changes require identity (they write files in the user's home). Run request_token, wire the Bearer token into your MCP client, and retry. workspace_list works without identity.",
            )]));
        }
        Ok(())
    }

    #[tool(description = "Save the CURRENT app state as a named workspace: every window's geometry plus its tabs, splits, terminal panes (profile + cwd), and web panes, written to ~/.hyperia/workspaces/<name>.json. Fails if the name exists unless overwrite=true. The scraped per-pane command line is stored as display-only metadata and is never executed on restore. Requires identity.")]
    async fn workspace_save(
        &self,
        Parameters(req): Parameters<WorkspaceSaveRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Err(refusal) = self.require_workspace_identity(&ctx).await {
            return Ok(refusal);
        }
        let body = serde_json::json!({
            "name": req.name,
            "overwrite": req.overwrite.unwrap_or(false),
        });
        let resp = self.post_json("/api/workspace/save", &body).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "List saved workspaces (newest first): name, savedAt, window/pane/web-pane counts. Corrupt files are included flagged valid=false with the reason — they are never hidden or deleted. Free read, no identity needed.")]
    async fn workspace_list(
        &self,
        Parameters(_req): Parameters<WorkspaceListRequest>,
    ) -> Result<CallToolResult, ErrorData> {
        let resp = self.get("/api/workspace/list").await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Preview what restoring a saved workspace would do WITHOUT restoring it: window/pane/web-pane counts plus an issues list — saved directories that no longer exist (restore opens those panes in home), profiles the config doesn't declare, missing stickys. Run before workspace_restore to see what would be substituted. Free read, no identity needed.")]
    async fn workspace_preview(
        &self,
        Parameters(req): Parameters<WorkspacePreviewRequest>,
    ) -> Result<CallToolResult, ErrorData> {
        let body = serde_json::json!({"name": req.name});
        let resp = self.post_json("/api/workspace/preview", &body).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Restore a saved workspace into NEW windows — additive: existing windows, panes, and running sessions are never touched, and the human's focus is not stolen. Each saved window reopens at its saved geometry (display-clamped) with its tabs, splits, terminal panes (profile + cwd, falling back loudly to home/default shell when missing) and web panes. Never executes saved commands. Returns the restore report including any substitutions. Consent-gated like opening panes: may return 202 while the human is asked.")]
    async fn workspace_restore(
        &self,
        Parameters(req): Parameters<WorkspaceRestoreRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let body = serde_json::json!({"name": req.name});
        let resp = self
            .post_json_as("/api/workspace/restore", &body, forwarded_auth(&ctx).as_deref())
            .await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Export a saved workspace to an ABSOLUTE file path as the documented versioned JSON (docs/workspace-format.md) — for sharing or backup. The file is a normal workspace file; import it on any Hyperia with workspace_import. Fails if the destination exists unless overwrite=true. Requires identity.")]
    async fn workspace_export(
        &self,
        Parameters(req): Parameters<WorkspaceExportRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Err(refusal) = self.require_workspace_identity(&ctx).await {
            return Ok(refusal);
        }
        let body = serde_json::json!({
            "name": req.name,
            "path": req.path,
            "overwrite": req.overwrite.unwrap_or(false),
        });
        let resp = self.post_json("/api/workspace/export", &body).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Import a workspace file from an ABSOLUTE path into ~/.hyperia/workspaces/. Accepts current workspace files and auto-migrates the legacy savedLayoutState blob (even one still wrapped in a whole hyperia.json). The source file is never modified; corrupt or newer-versioned files fail with a clear typed error. Fails on a name collision unless overwrite=true. Importing never restores anything — preview/restore afterwards. Requires identity.")]
    async fn workspace_import(
        &self,
        Parameters(req): Parameters<WorkspaceImportRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Err(refusal) = self.require_workspace_identity(&ctx).await {
            return Ok(refusal);
        }
        let mut body = serde_json::json!({
            "path": req.path,
            "overwrite": req.overwrite.unwrap_or(false),
        });
        if let Some(name) = req.name {
            body["name"] = serde_json::json!(name);
        }
        let resp = self.post_json("/api/workspace/import", &body).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Permanently delete a saved workspace file by name. Does not touch any open windows. Requires identity.")]
    async fn workspace_delete(
        &self,
        Parameters(req): Parameters<WorkspaceDeleteRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Err(refusal) = self.require_workspace_identity(&ctx).await {
            return Ok(refusal);
        }
        let body = serde_json::json!({"name": req.name});
        let resp = self.post_json("/api/workspace/delete", &body).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Rename a saved workspace. Fails if the target name exists unless overwrite=true. Requires identity.")]
    async fn workspace_rename(
        &self,
        Parameters(req): Parameters<WorkspaceRenameRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Err(refusal) = self.require_workspace_identity(&ctx).await {
            return Ok(refusal);
        }
        let body = serde_json::json!({
            "from": req.from,
            "to": req.to,
            "overwrite": req.overwrite.unwrap_or(false),
        });
        let resp = self.post_json("/api/workspace/rename", &body).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Split a pane into two — a SHELL by default, or a WEB PANE (embedded browser) when you pass `url`. This is the ONLY way to put a web page side-by-side with a terminal in the same tab (open_web_pane always creates a separate dedicated tab instead). Returns the new pane's stable paneId UUID. Direction: 'horizontal' (top/bottom) or 'vertical' (left/right, default). Pass window/tab/pane to split a SPECIFIC pane (recommended — splitting that pane does not depend on UI focus); omit them to split the focused pane. For a shell split, pick which shell with `profile` (defaults to the 'default' profile) and optionally run a startup `command` in it; when `url` is set, profile/command are ignored. PREFER this over terminal_new_tab for one-off commands/diagnostics — it stays next to the active work and doesn't steal focus; terminal_close it when you're done to restore the layout.")]
    async fn terminal_split(
        &self,
        Parameters(req): Parameters<SplitRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let body = serde_json::json!({
            "direction": req.direction.unwrap_or_else(|| "vertical".into()),
            "command": req.command,
            "profile": req.profile,
            "cwd": req.cwd,
            "window": req.window,
            "tab": req.tab,
            "pane": req.pane,
            "url": req.url,
        });
        let resp = self.post_json_as("/api/pane/split", &body, forwarded_auth(&ctx).as_deref()).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Focus a specific pane by window/tab/pane address. Panes are addressed by name or paneId (from terminal_status).")]
    async fn terminal_focus(
        &self,
        Parameters(req): Parameters<FocusRequest>,
    ) -> Result<CallToolResult, ErrorData> {
        let body = serde_json::json!({"window": req.window, "tab": req.tab, "pane": req.pane, "force": req.force.unwrap_or(false)});
        let resp = self.post_json("/api/pane/focus", &body).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Schedule a SELF-poke: the next time YOUR OWN pane goes idle (you finish what you're doing), Hyperia delivers `keys` back to you. The safe way to keep yourself moving when you'd otherwise stall — edge-triggered (fires once per running->idle transition, NOT in a loop), capped (max_fires, default 1), expiring (<=1h), and throttled (min 60s between fires; sustained hot re-arming gets warned, then suspended for 1h). ONE callback per pane: registering again REPLACES the existing one — callbacks never stack, so re-arming does not add pokes. To CANCEL a pending poke: pane_pulse_clear with its cb_ id, or re-arm with max_lifetime_secs=1. Only works from inside a Hyperia pane (you have a HYPERIA_AGENT_TOKEN env var); an external agent has no pane to target — use pane_pulse_set for another pane.")]
    async fn pane_on_idle(
        &self,
        Parameters(req): Parameters<OnIdleRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let body = serde_json::json!({
            "keys": req.keys,
            "max_lifetime_secs": req.max_lifetime_secs,
            "max_fires": req.max_fires,
        });
        let resp = self
            .post_json_as("/api/pulse/on-idle", &body, forwarded_auth(&ctx).as_deref())
            .await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Tell Hyperia THIS pane is BUSY working so the pulse / idle watchdog won't poke you — valid for ttl_secs (default 30, max 120); re-call before it lapses to stay busy. OVERRIDES the on-screen heuristic, so it covers 'thinking' / token-streaming that looks idle on screen. Self-only (uses your pane token). Call pane_idle when you're done.")]
    async fn pane_busy(
        &self,
        Parameters(req): Parameters<BusyRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let body = serde_json::json!({"state": "busy", "ttl_secs": req.ttl_secs.unwrap_or(30)});
        let resp = self
            .post_json_as("/api/pulse/liveness", &body, forwarded_auth(&ctx).as_deref())
            .await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Tell Hyperia THIS pane is now IDLE / done — clears any busy state so the watchdog resumes and any armed idle-callback can fire. Self-only (uses your pane token).")]
    async fn pane_idle(
        &self,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let body = serde_json::json!({"state": "idle"});
        let resp = self
            .post_json_as("/api/pulse/liveness", &body, forwarded_auth(&ctx).as_deref())
            .await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Set a recurring PULSE on a pane: the sidecar re-submits `keys` into it on an interval, independent of any agent's loop — to re-poke a stalled agent. idle_only (default true) fires only when the pane looks idle/stalled; false fires every interval. Never steals focus; auto-expires within 1h; min interval 20s. Pulsing a pane you don't own prompts the human for consent. You CANNOT pulse your own pane — use pane_on_idle for a one-shot self-poke.")]
    async fn pane_pulse_set(
        &self,
        Parameters(req): Parameters<PulseSetRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let body = serde_json::json!({
            "window": req.window, "tab": req.tab, "pane": req.pane,
            "keys": req.keys, "interval_secs": req.interval_secs,
            "idle_only": req.idle_only, "submit": req.submit,
            "max_lifetime_secs": req.max_lifetime_secs,
            "max_fires": req.max_fires,
        });
        let resp = self
            .post_json_as("/api/pulse/set", &body, forwarded_auth(&ctx).as_deref())
            .await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Clear a pane pulse OR a pane_on_idle callback — by its id (pulse_N or cb_N), or by addressing the pane (window/tab/pane), which clears everything armed on it.")]
    async fn pane_pulse_clear(
        &self,
        Parameters(req): Parameters<PulseClearRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let body = serde_json::json!({"id": req.id, "window": req.window, "tab": req.tab, "pane": req.pane});
        let resp = self
            .post_json_as("/api/pulse/clear", &body, forwarded_auth(&ctx).as_deref())
            .await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Pause or resume a pane pulse by id (from pane_pulse_status).")]
    async fn pane_pulse_pause(
        &self,
        Parameters(req): Parameters<PulsePauseRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let body = serde_json::json!({"id": req.id, "paused": req.paused.unwrap_or(true)});
        let resp = self
            .post_json_as("/api/pulse/pause", &body, forwarded_auth(&ctx).as_deref())
            .await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "List active pane pulses (id, target, interval, idle_only, paused, fires, time to expiry).")]
    async fn pane_pulse_status(&self) -> Result<CallToolResult, ErrorData> {
        let resp = self.get("/api/pulse/status").await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Close a pane. Pass window/tab/pane to close a SPECIFIC pane (recommended — does not depend on UI focus); omit them to close the focused pane.")]
    async fn terminal_close(
        &self,
        Parameters(req): Parameters<CloseRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let body = serde_json::json!({"window": req.window, "tab": req.tab, "pane": req.pane});
        let resp = self
            .post_json_as("/api/pane/close", &body, forwarded_auth(&ctx).as_deref())
            .await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Ask the human to GRANT YOU ACCESS to a pane/tab so you can act on it (type, run commands, etc.). \
        IDENTITY and ACCESS are different things: your Authorization token says WHO you are; this requests the human's \
        CONSENT to act on a specific pane. Do NOT go hunting for tokens in files or env — if you're blocked on a pane, \
        call this. It raises an approval prompt in Hyperia and WAITS for the human's decision, then returns granted or \
        denied. If you already have access it says so. Pass the target pane by name/paneId (omit for the focused pane) \
        and a short `purpose` explaining why.")]
    async fn request_access(
        &self,
        Parameters(req): Parameters<RequestAccessRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let body = serde_json::json!({
            "window": req.window, "tab": req.tab, "pane": req.pane, "purpose": req.purpose,
        });
        let resp = self
            .post_json_as("/api/perms/request-access", &body, forwarded_auth(&ctx).as_deref())
            .await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Rename a tab — or a single PANE when `pane` is given. A pane rename changes its stable codename (the handle terminal_status reports and other tools address it by); use it after resuming a session so the pane matches the name the agent's transcript believes it has — an in-pane agent can rename its own pane.")]
    async fn terminal_rename(
        &self,
        Parameters(req): Parameters<RenameTabRequest>,
    ) -> Result<CallToolResult, ErrorData> {
        let body =
            serde_json::json!({"window": req.window, "tab": req.tab, "pane": req.pane, "name": req.name});
        let resp = self.post_json("/api/pane/rename", &body).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Describe the spatial relationship between two split panes — e.g. 'Generous Egret is below and to the right of Brilliant Peacock'. Pass two pane identifiers (name or paneId) from terminal_status.")]
    async fn terminal_where_pane(
        &self,
        Parameters(req): Parameters<WherePaneRequest>,
    ) -> Result<CallToolResult, ErrorData> {
        let resp = self.get(&format!("/api/pane/where?a={}&b={}", req.a, req.b)).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Open a new tab (a separate, persistent workspace — it STEALS focus and adds to the tab bar). Returns the new tab's root pane stable paneId UUID. Optionally specify a startup command and a shell profile (default shell otherwise). PREFER terminal_split for one-off commands and diagnostics — it runs next to the active work without shifting focus, targets an exact pane, and you close it when done. Also note: a new tab whose startup command finishes will auto-close before you can read the output; use terminal_split + terminal_run (which keeps the shell alive) for anything you need to inspect.")]
    async fn terminal_new_tab(
        &self,
        Parameters(req): Parameters<NewTabRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let mut body = serde_json::json!({});
        if let Some(cmd) = &req.command {
            body["command"] = serde_json::json!(cmd);
        }
        if let Some(prof) = &req.profile {
            body["profile"] = serde_json::json!(prof);
        }
        if let Some(win) = req.window {
            body["window"] = serde_json::json!(win);
        }
        let resp = self.post_json_as("/api/pane/new", &body, forwarded_auth(&ctx).as_deref()).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Open a new Hyperia OS window (separate from the current window). Use terminal_status after to get its window `id` for targeting other tools. Use when the user wants a separate window, not just a new tab.")]
    async fn terminal_new_window(&self, ctx: RequestContext<RoleServer>) -> Result<CallToolResult, ErrorData> {
        let resp = self
            .post_json_as("/api/window/new", &serde_json::json!({}), forwarded_auth(&ctx).as_deref())
            .await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(
        description = "Resize a Hyperia window to an exact content size in pixels — use this to get consistent screenshots (set the size, then call tab_image). Pass width and height; pass window (the id from terminal_status) to target a specific window, or omit it to resize the focused window. Returns the resulting {width, height}. Agent-only capability — there is no user-facing control for it."
    )]
    async fn terminal_set_window_size(
        &self,
        Parameters(req): Parameters<SetWindowSizeRequest>,
    ) -> Result<CallToolResult, ErrorData> {
        let body = serde_json::json!({
            "window": req.window,
            "width": req.width,
            "height": req.height,
        });
        let resp = self.post_json("/api/window/size", &body).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Open a URL in its own SEPARATE web-pane tab inside Hyperia. This tool ALWAYS creates a new dedicated browser tab alongside your terminal tabs — never a split; it does NOT replace or overlay any existing terminal. To put a web page NEXT TO an existing pane in the SAME tab, use terminal_split with `url` instead. Pass a full URL (https://...). Use this for web content that deserves its own tab: docs, dashboards, localhost servers. The reply includes the new pane's `paneId` — SAVE IT and pass it as `pane` to web_pane_content / web_pane_eval / terminal_web_click (the new tab opens in the BACKGROUND and is NOT the active pane, so calling those with no address will not find it).")]
    async fn open_web_pane(
        &self,
        Parameters(req): Parameters<OpenWebPaneRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let resp = self
            .post_json_as("/api/web-pane", &serde_json::json!({"url": req.url}), forwarded_auth(&ctx).as_deref())
            .await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Open a web page in the human's DEFAULT SYSTEM BROWSER (Chrome, Edge, Firefox…) on the machine Hyperia runs on — outside Hyperia. Use it when a page needs the human's real browser: sign-in / OAuth / device-code pages, sites that block embedded views, or something they asked to see there. For a page YOU need to read or drive, use open_web_pane instead — you cannot see or control the system browser. Pass a full http(s) `url` (any other scheme is refused) and a short `purpose`, shown on the prompt. EVERY call asks the human to approve that one page; an approval is never remembered. The call waits a few seconds for their answer: `opened: true` means the page opened; `pending: true` means they haven't answered yet — the page opens automatically when they approve, and calling again with the SAME url reports the result. Calling with a DIFFERENT url replaces the waiting request. A denial means stop and ask the human.")]
    async fn open_in_browser(
        &self,
        Parameters(req): Parameters<OpenInBrowserRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let body = serde_json::json!({"url": req.url, "purpose": req.purpose});
        let mut rb = self.client.post(format!("{}/api/browser/open", self.base_url)).json(&body);
        if let Some(auth) = forwarded_auth(&ctx) {
            rb = rb.header(reqwest::header::AUTHORIZATION, auth);
        }
        // The route holds the call ~8s for the human; allow for the open itself.
        let resp = rb
            .timeout(std::time::Duration::from_secs(20))
            .send()
            .await
            .map_err(|e| ErrorData::internal_error(format!("HTTP error: {e}"), None))?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| ErrorData::internal_error(format!("Read error: {e}"), None))?;
        // A refusal is an error to the model; 202 "pending" is not.
        if status.is_client_error() || status.is_server_error() {
            return Ok(CallToolResult::error(vec![Content::text(text)]));
        }
        Ok(CallToolResult::success(vec![Content::text(text)]))
    }

    #[tool(description = "Render a markdown document into a NEW Hyperia tab for the human. Supports full markdown (tables, task lists, strikethrough, footnotes) PLUS a highlight extension for joint human+agent analysis: ==text== marks a passage yellow; =={red}text== uses a named color (yellow, red, green, blue, purple, orange, pink, cyan); =={#7af}text== uses any hex color. Highlights inside code blocks/spans are left literal. Pass `path` for a markdown FILE — the tab LIVE-RELOADS ~1.5s after the file changes, so you can keep editing highlights into the file and the human sees them appear in place (ideal for marking up a doc while discussing it). Pass `content` for a one-shot inline render. The tab opens in the BACKGROUND (never steals the human's view); tell them it's there.")]
    async fn render(
        &self,
        Parameters(req): Parameters<RenderRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let resp = self
            .post_json_as(
                "/api/render",
                &serde_json::json!({"path": req.path, "content": req.content, "title": req.title}),
                forwarded_auth(&ctx).as_deref(),
            )
            .await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Mount a self-contained HTML/JS app directly in Hyperia as a dedicated WebPane tab ('pane', default), a split pane inside an existing tab ('split' with split_pane/split_tab), or a floating sticky ('sticky') — without running a container server or exposing a port. Consent-gated like open_web_pane/terminal_split; apps are eyes-off by default unless agent_readable=true. Set save_to_workspace=true with workspace to save the app manifest into that directory's Phase 5 toolbox for future sessions and Ollaya offline launch.")]
    async fn app_mount(
        &self,
        Parameters(req): Parameters<AppMountRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let body = serde_json::json!({
            "name": req.name,
            "srcdoc": req.srcdoc,
            "surface": req.surface,
            "split_pane": req.split_pane,
            "split_tab": req.split_tab,
            "direction": req.direction,
            "data": req.data,
            "exposes": req.exposes,
            "permits": req.permits,
            "agent_readable": req.agent_readable.unwrap_or(false),
            "save_to_workspace": req.save_to_workspace.unwrap_or(false),
            "workspace": req.workspace,
            "description": req.description,
            "examples": req.examples,
            "requires": req.requires,
        });
        let resp = self
            .post_json_as("/api/widgets/mount", &body, forwarded_auth(&ctx).as_deref())
            .await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Push live data updates to a mounted Hyperia app (`id` returned by app_mount). The app reads updates via window.hyperiaWidget / /api/ghost/widget/<id>/all.")]
    async fn app_update(
        &self,
        Parameters(req): Parameters<AppUpdateRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let path = format!("/api/widgets/{}/update", urlencoding::encode(&req.id));
        let body = serde_json::json!({
            "data": req.data,
            "expose": req.expose.unwrap_or(true),
        });
        let resp = self
            .post_json_as(&path, &body, forwarded_auth(&ctx).as_deref())
            .await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Read structured state reported by a mounted Hyperia app via window.hyperiaWidget.reportState(state). Returns 403 unless the app was mounted with agent_readable=true (eyes-off by default).")]
    async fn app_read(
        &self,
        Parameters(req): Parameters<AppReadRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let path = format!("/api/widgets/{}/read", urlencoding::encode(&req.id));
        let resp = self
            .get_as(&path, forwarded_auth(&ctx).as_deref())
            .await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }
    #[tool(description = "Reload a web pane browser page. Address panes with window/tab/pane. Panes are addressed by name or paneId (from terminal_status).")]
    async fn terminal_web_reload(
        &self,
        Parameters(req): Parameters<WebReloadRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let path = self.pane_path("/api/web-pane/reload", req.window, req.tab.as_deref(), req.pane.as_deref());
        let resp = self.post_text_as(&path, "", None, forwarded_auth(&ctx).as_deref()).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Click an element inside a web pane page. You can specify a text query (fuzzy case-insensitive match e.g. 'log in') or a CSS selector (e.g. 'button.submit'). Address panes with window/tab/pane.")]
    async fn terminal_web_click(
        &self,
        Parameters(req): Parameters<WebClickRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let path = self.pane_path("/api/web-pane/click", req.window, req.tab.as_deref(), req.pane.as_deref());
        let body = serde_json::json!({
            "text": req.text,
            "selector": req.selector,
        });
        let resp = self.post_json_as(&path, &body, forwarded_auth(&ctx).as_deref()).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Read the CURRENT page of a web pane as clean reader-mode MARKDOWN (default and preferred). Returns JSON {success, url, title, markdown} converted from the rendered DOM by grub-md. Always use the Markdown version instead of scraping via web_pane_eval. Only set `raw_source: true` if raw HTML source is strictly necessary — doing so requires a concrete `reason` explaining why Markdown is insufficient AND requires human approval.")]
    async fn web_pane_content(
        &self,
        Parameters(req): Parameters<WebContentRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let path = self.pane_path("/api/web-pane/content", req.window, req.tab.as_deref(), req.pane.as_deref());
        let body = if req.raw_source.unwrap_or(false) {
            serde_json::json!({ "raw_source": true, "reason": req.reason.unwrap_or_default() })
        } else {
            serde_json::json!({})
        };
        let resp = self.post_json_as(&path, &body, forwarded_auth(&ctx).as_deref()).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Execute JavaScript inside a web pane. PERMISSION-GATED: ALWAYS requires human approval. Do NOT use web_pane_eval to read or scrape page text — read the Markdown version with `web_pane_content` instead. You MUST provide `reason` explaining why reading Markdown is insufficient and why running JavaScript in the page is strictly necessary.")]
    async fn web_pane_eval(
        &self,
        Parameters(req): Parameters<WebEvalRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let path = self.pane_path("/api/web-pane/eval", req.window, req.tab.as_deref(), req.pane.as_deref());
        let resp = self
            .post_json_as(
                &path,
                &serde_json::json!({"js": req.js, "reason": req.reason}),
                forwarded_auth(&ctx).as_deref(),
            )
            .await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Move or click at a pixel coordinate in a web pane, with a 👻 ghost cursor that visibly GLIDES to the spot so the human can watch you act. action='move' just glides the ghost there; action='click' glides then fires the full pointer/mouse event sequence on the element at (x,y). Coordinates are CSS pixels from the top-left of the page viewport (use web_pane_content / web_pane_eval with getBoundingClientRect to find them). Returns JSON {success, action, x, y, target, text}. Address panes with window/tab/pane.")]
    async fn web_pane_mouse(
        &self,
        Parameters(req): Parameters<WebMouseRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let path = self.pane_path("/api/web-pane/mouse", req.window, req.tab.as_deref(), req.pane.as_deref());
        let body = serde_json::json!({
            "x": req.x,
            "y": req.y,
            "action": req.action.unwrap_or_else(|| "move".into()),
        });
        let resp = self.post_json_as(&path, &body, forwarded_auth(&ctx).as_deref()).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Read sidecar logs.")]
    async fn sidecar_logs(&self, ctx: RequestContext<RoleServer>) -> Result<CallToolResult, ErrorData> {
        let text = self.get_as("/api/logs", forwarded_auth(&ctx).as_deref()).await?;
        Ok(CallToolResult::success(vec![Content::text(text)]))
    }

    #[tool(description = "Search the Hyperia audit log — who did what, when, and the decision. Every gated/identified call is recorded {ts, identity, action (method+path), status}. Filter by identity (substring), path (substring), status code, and limit. Read-only.")]
    async fn audit_search(
        &self,
        Parameters(req): Parameters<AuditSearchRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let mut q: Vec<String> = Vec::new();
        if let Some(i) = &req.identity {
            q.push(format!("identity={}", urlencoding::encode(i)));
        }
        if let Some(p) = &req.path {
            q.push(format!("path={}", urlencoding::encode(p)));
        }
        if let Some(g) = &req.q {
            q.push(format!("q={}", urlencoding::encode(g)));
        }
        if let Some(s) = req.status {
            q.push(format!("status={s}"));
        }
        if let Some(l) = req.limit {
            q.push(format!("limit={l}"));
        }
        let path = if q.is_empty() {
            "/api/audit/search".to_string()
        } else {
            format!("/api/audit/search?{}", q.join("&"))
        };
        let resp = self.get_as(&path, forwarded_auth(&ctx).as_deref()).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Query the consent ledger: every consent prompt ever raised (who asked, their friendly name, identity kind, capability/action, target, purpose) and every decision the user made (allow/deny + scope). Newest first. Use q for a substring filter (e.g. 'sticky:access', a pane codename, or a request id). This is the authoritative answer to 'why did I get this toast' / 'did agent X ever ask'. Identified callers only.")]
    async fn consent_log(
        &self,
        Parameters(req): Parameters<ConsentLogRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let mut parts: Vec<String> = Vec::new();
        if let Some(g) = &req.q {
            parts.push(format!("q={}", urlencoding::encode(g)));
        }
        if let Some(l) = req.limit {
            parts.push(format!("limit={l}"));
        }
        let path = if parts.is_empty() {
            "/api/consent/log".to_string()
        } else {
            format!("/api/consent/log?{}", parts.join("&"))
        };
        let resp = self.get_as(&path, forwarded_auth(&ctx).as_deref()).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "File a Hyperia bug report. Call this when a Hyperia tool or the app itself fails in a way that looks like a Hyperia DEFECT — an internal error, a crash, a connection reset, a wrong result — rather than your own mistake. Do this INSTEAD of guessing at the cause, silently giving up, or telling the user 'it's down': file the report so the human can triage it into a fix. Args: title (required, one line); details (what you did, expected, and got); tool (the failing tool name); error (the exact error text you saw); context (pane, command, inputs that help reproduce). Returns a bug id. No identity required — anyone can file.")]
    async fn report_bug(
        &self,
        Parameters(req): Parameters<BugReportRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let title = req.title.trim().to_string();
        if title.is_empty() {
            return Err(ErrorData::invalid_params("title must not be empty", None));
        }
        let body = serde_json::json!({
            "title": title,
            "details": req.details.unwrap_or_default(),
            "tool": req.tool.unwrap_or_default(),
            "error": req.error.unwrap_or_default(),
            "context": req.context.unwrap_or_default(),
        });
        let mut rb = self.client.post(format!("{}/api/bug", self.base_url)).json(&body);
        if let Some(a) = forwarded_auth(&ctx) {
            rb = rb.header(reqwest::header::AUTHORIZATION, a);
        }
        let resp = rb
            .send()
            .await
            .map_err(|e| ErrorData::internal_error(format!("bug report failed: {e}"), None))?;
        let v: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| ErrorData::internal_error(format!("bug report response error: {e}"), None))?;
        if v["ok"].as_bool().unwrap_or(false) {
            let id = v["id"].as_str().unwrap_or("");
            Ok(CallToolResult::success(vec![Content::text(format!(
                "Bug filed as {id}. Thanks — it's logged for the human to triage into a fix. Don't retry the failed action unless you have a workaround."
            ))]))
        } else {
            let err = v["error"].as_str().unwrap_or("unknown error");
            Err(ErrorData::internal_error(format!("bug report rejected: {err}"), None))
        }
    }

    #[tool(description = "List Hyperia bug reports agents have filed via report_bug, newest first. Use q for a substring filter (a tool name, error text, or reporter codename). For triaging what's been reported.")]
    async fn bug_log(
        &self,
        Parameters(req): Parameters<BugLogRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let mut parts: Vec<String> = Vec::new();
        if let Some(g) = &req.q {
            parts.push(format!("q={}", urlencoding::encode(g)));
        }
        if let Some(l) = req.limit {
            parts.push(format!("limit={l}"));
        }
        let path = if parts.is_empty() {
            "/api/bug/log".to_string()
        } else {
            format!("/api/bug/log?{}", parts.join("&"))
        };
        let resp = self.get_as(&path, forwarded_auth(&ctx).as_deref()).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Send durable mail to an explicit pane or registered agent identity. Recipient message ACL applies independently of terminal-control permissions. Approval retains and automatically releases this operation. A supported unfocused agent receives a short notice without waiting for output silence; fetch the body using msg_inbox or msg_check. Returns operation state; stored mail does not mean the recipient has read it. Use an idempotency_key for retries.")]
    async fn msg_send(
        &self,
        Parameters(req): Parameters<MsgSendRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if req.body.trim().is_empty() {
            return Err(ErrorData::invalid_params("body must not be empty", None));
        }
        let body = serde_json::json!({
            "window": req.window,
            "tab": req.tab,
            "pane": req.pane,
            "to_label": req.to_label,
            "subject": req.subject.unwrap_or_default(),
            "body": req.body,
            "idempotency_key": req.idempotency_key,
        });
        let resp = self.post_json_as("/api/msg/send", &body, forwarded_auth(&ctx).as_deref()).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "List your authenticated inbox without changing read state. Addresses use a verified agent-to-pane binding, never display-name authority. unread_only filters unread messages. Use msg_check to fetch and acknowledge returned unread mail, or msg_read for a single receipt.")]
    async fn msg_inbox(
        &self,
        Parameters(req): Parameters<MsgInboxRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let mut parts: Vec<String> = Vec::new();
        if req.unread_only.unwrap_or(false) {
            parts.push("unread_only=true".to_string());
        }
        if let Some(l) = req.limit {
            parts.push(format!("limit={l}"));
        }
        let path = if parts.is_empty() {
            "/api/msg/inbox".to_string()
        } else {
            format!("/api/msg/inbox?{}", parts.join("&"))
        };
        let resp = self.get_as(&path, forwarded_auth(&ctx).as_deref()).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Mark a message-bus message read (by its msg_ id) once you've acted on it, so it drops out of your unread inbox. Reading is per-recipient — it only affects your own inbox view, not the sender's.")]
    async fn msg_read(
        &self,
        Parameters(req): Parameters<MsgReadRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if req.id.trim().is_empty() {
            return Err(ErrorData::invalid_params("id must not be empty", None));
        }
        let body = serde_json::json!({ "id": req.id });
        let resp = self.post_json_as("/api/msg/read", &body, forwarded_auth(&ctx).as_deref()).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Search YOUR message-bus mail — messages you sent or received — newest first. q is a case-insensitive substring over the whole message. box='sent', 'received', or 'all' (default). Use it to find an earlier message, a request you sent, or what someone told you to do.")]
    async fn msg_search(
        &self,
        Parameters(req): Parameters<MsgSearchRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let mut parts: Vec<String> = Vec::new();
        if let Some(g) = &req.q {
            parts.push(format!("q={}", urlencoding::encode(g)));
        }
        if let Some(b) = &req.box_ {
            parts.push(format!("box={}", urlencoding::encode(b)));
        }
        if let Some(l) = req.limit {
            parts.push(format!("limit={l}"));
        }
        let path = if parts.is_empty() {
            "/api/msg/search".to_string()
        } else {
            format!("/api/msg/search?{}", parts.join("&"))
        };
        let resp = self.get_as(&path, forwarded_auth(&ctx).as_deref()).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Deliver plain text directly to a supported agent pane. This is agent input, not a shell command and not mailbox storage. Requires recipient message permission; approval automatically releases the retained operation. Human focus defers delivery; an unfocused working agent does not need to become idle. Returns an operation ID and state, not an acknowledgement that the agent read it.")]
    async fn pane_send(&self, Parameters(req): Parameters<PaneSendRequest>, ctx: RequestContext<RoleServer>) -> Result<CallToolResult, ErrorData> {
        let body = serde_json::json!({"pane": req.pane, "window": req.window, "tab": req.tab,
            "text": req.text, "submit": req.submit.unwrap_or(true), "idempotency_key": req.idempotency_key});
        let resp = self.post_json_as("/api/pane/send", &body, forwarded_auth(&ctx).as_deref()).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Associate your authenticated persistent agent inbox with an active pane. Prove residency with the pane credential or request human consent. Approval applies this stored association automatically. A pane ID or display name alone cannot claim another agent's inbox.")]
    async fn pane_bind(&self, Parameters(req): Parameters<PaneBindRequest>, ctx: RequestContext<RoleServer>) -> Result<CallToolResult, ErrorData> {
        let body = serde_json::json!({"pane": req.pane, "pane_token": req.pane_token});
        let resp = self.post_json_as("/api/pane/bind-agent", &body, forwarded_auth(&ctx).as_deref()).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Fetch unread mail. By default, acknowledge exactly the returned messages. For at-least-once delivery, pass ack_ids with the IDs you successfully received last time (first call: []). With ack_ids present, only those IDs are acknowledged; newly returned messages remain unread. Use msg_inbox for a read-only preview or msg_read to confirm one message. No other caller can acknowledge your mail.")]
    async fn msg_check(&self, Parameters(req): Parameters<MsgCheckRequest>, ctx: RequestContext<RoleServer>) -> Result<CallToolResult, ErrorData> {
        let mut body = serde_json::json!({"limit": req.limit});
        if let Some(ids) = req.ack_ids {
            body["ack_ids"] = serde_json::json!(ids);
        }
        let resp = self.post_json_as("/api/msg/check", &body, forwarded_auth(&ctx).as_deref()).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Read the state, hold_reason (when queued), and outcome of your own retained delivery operation — or pass cancel=true to cancel a queued/awaiting-approval operation. Submitted means transport submission, not recipient read acknowledgement. Failed or indeterminate operations are never silently replayed.")]
    async fn delivery_status(&self, Parameters(req): Parameters<DeliveryStatusRequest>, ctx: RequestContext<RoleServer>) -> Result<CallToolResult, ErrorData> {
        if req.cancel == Some(true) {
            let body = serde_json::json!({"id": req.id});
            let resp = self.post_json_as("/api/delivery/cancel", &body, forwarded_auth(&ctx).as_deref()).await?;
            return Ok(CallToolResult::success(vec![Content::text(resp)]));
        }
        let path = format!("/api/delivery/status?id={}", urlencoding::encode(&req.id));
        let resp = self.get_as(&path, forwarded_auth(&ctx).as_deref()).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Show your authenticated identity, unique label, canonical mailbox address, bound pane (with friendly pane_name), parent and session ID. Optionally pass `pane` (your physical pane ID) to check for crossed/mismatched tokens (`pane_match` and `pane_mismatch_warning`). A child session also reads mail addressed to its parent agent (each session sees it once); mail addressed to a child stays private to it. Single-session agents run as themselves with no session ID. No credentials are returned.")]
    async fn whoami(&self, Parameters(req): Parameters<WhoamiRequest>, ctx: RequestContext<RoleServer>) -> Result<CallToolResult, ErrorData> {
        let path = match req.pane.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(p) => format!("/api/identity/whoami?pane={}", urlencoding::encode(p)),
            None => "/api/identity/whoami".to_string(),
        };
        let result = self.get_as(&path, forwarded_auth(&ctx).as_deref()).await?;
        Ok(CallToolResult::success(vec![Content::text(result)]))
    }
    #[tool(description = "Set a unique display label for your own MCP session. The label survives restarts; the canonical principal and existing mailbox messages do not change.")]
    async fn set_label(&self, Parameters(req): Parameters<SetLabelRequest>, ctx: RequestContext<RoleServer>) -> Result<CallToolResult, ErrorData> {
        let result = self.post_json_as("/api/identity/set-label", &serde_json::json!({"label": req.label}), forwarded_auth(&ctx).as_deref()).await?;
        Ok(CallToolResult::success(vec![Content::text(result)]))
    }

    #[tool(description = "Get the current Hyperia version. Returns the sidecar version and the Electron app version.")]
    async fn hyperia_version(&self) -> Result<CallToolResult, ErrorData> {
        let sidecar_version = env!("CARGO_PKG_VERSION");
        let app_version = match self.get("/api/status").await {
            Ok(status) => {
                serde_json::from_str::<serde_json::Value>(&status)
                    .ok()
                    .and_then(|v| v["version"].as_str().map(|s| s.to_string()))
                    .unwrap_or_else(|| "unknown".into())
            }
            Err(_) => "unavailable (sidecar not connected to Electron)".into(),
        };
        let info = format!(
            "Hyperia v{}\nSidecar v{}\nElectron app v{}",
            sidecar_version, sidecar_version, app_version
        );
        Ok(CallToolResult::success(vec![Content::text(info)]))
    }

    #[tool(description = "Speak a short text summary ALOUD on the host machine. Engine: ElevenLabs when a token is configured (config.tts.elevenlabs.token or ELEVENLABS_API_KEY; config.tts.engine forces kokoro/elevenlabs), otherwise the fully-local offline Kokoro model — and Kokoro is always the fallback if the cloud call fails. Your text is framed as a radio transmission from YOU (your pane/agent callsign) to the configured recipient (config.tts.recipient, default 'base'): \"<recipient>, <recipient>, this is <you> transmitting. <text>. This is <you>. Over and out.\" The frame ALREADY says who you are and signs off — do NOT include callsigns, 'over', or 'over and out' in your text (the result echoes the exact spoken transcript so you can see what was said). Pass frame=false to speak the raw text with no wrapper. The first call downloads a ~90MB model to ~/.hyperia/kokoro. Args: text (required); voice (optional: any English voice in the pack, or a blend such as af_heart:0.6,am_adam:0.4; omitted selects a stable blend from your authenticated pane name or agent label; anonymous uses af_heart; unknown names error; response includes the resolved Kokoro voice and actual engine); speed (optional 0.5-2.0, default 1.0); frame (optional bool, default true).")]
    async fn hyperia_spoken_summary(
        &self,
        Parameters(req): Parameters<SpokenSummaryRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let text = req.text.trim().to_string();
        if text.is_empty() {
            return Err(ErrorData::invalid_params("text must not be empty", None));
        }
        // Forward to /api/tts, which resolves the caller's callsign + the
        // configured recipient and frames the radio transmission before synth.
        // A long per-request timeout overrides the 10s client default — the first
        // call downloads the ~90MB model and synth+playback can run long.
        let body = serde_json::json!({ "text": text, "voice": req.voice, "speed": req.speed, "frame": req.frame });
        let mut rb = self
            .client
            .post(format!("{}/api/tts", self.base_url))
            .timeout(std::time::Duration::from_secs(600))
            .json(&body);
        if let Some(a) = forwarded_auth(&ctx) {
            rb = rb.header(reqwest::header::AUTHORIZATION, a);
        }
        let resp = rb
            .send()
            .await
            .map_err(|e| ErrorData::internal_error(format!("TTS request failed: {e}. If this looks like a Hyperia bug (e.g. a connection reset mid-synthesis — often long text), file it: call report_bug with tool=\"hyperia_spoken_summary\", this error, and the text length. Do NOT tell the user \"TTS is down\" — short text still works."), None))?;
        let v: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| ErrorData::internal_error(format!("TTS response error: {e}"), None))?;
        if v["ok"].as_bool().unwrap_or(false) {
            let secs = v["duration_secs"].as_f64().unwrap_or(0.0);
            let caller = v["caller"].as_str().unwrap_or("station");
            let recipient = v["recipient"].as_str().unwrap_or("base");
            let spoken = v["spoken"].as_str().unwrap_or("");
            let voice = v["voice"].as_str().unwrap_or("");
            let engine = v["engine"].as_str().unwrap_or("kokoro");
            // Echo the exact transcript so the caller sees the frame already
            // carries the callsigns + sign-off — no redundant "over"s.
            Ok(CallToolResult::success(vec![Content::text(format!(
                "Transmitted to {recipient} as {caller} — {secs:.1}s on air. Engine: {engine}. Resolved Kokoro voice: {voice}.\n\
                 Spoken verbatim (the frame already includes callsigns and the \"Over and out\" sign-off — never append your own radio phrases):\n\
                 {spoken}"
            ))]))
        } else {
            let err = v["error"].as_str().unwrap_or("unknown error");
            Err(ErrorData::internal_error(format!("TTS failed: {err}"), None))
        }
    }
    #[tool(description = "Deliver a response directly into the active Hyperia Ghost chat pane for a delegated `n8 run` session (hidden from terminal pasting). Pass the `run_id` given in your `[Hyperia Ghost run_id=...]` prompt and the `text` you want shown to the user. May be called one or more times during a run.")]
    async fn ghost_reply(
        &self,
        Parameters(req): Parameters<GhostReplyRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let run_id = req.run_id.trim().to_string();
        let text = req.text;
        if run_id.is_empty() || text.trim().is_empty() {
            return Err(ErrorData::invalid_params("run_id and non-empty text are required", None));
        }
        let body = serde_json::json!({ "run_id": run_id, "text": text });
        let mut rb = self
            .client
            .post(format!("{}/api/ghost/reply", self.base_url))
            .json(&body);
        if let Some(a) = forwarded_auth(&ctx) {
            rb = rb.header(reqwest::header::AUTHORIZATION, a);
        }
        let resp = rb
            .send()
            .await
            .map_err(|e| ErrorData::internal_error(format!("ghost_reply failed: {e}"), None))?;
        let v: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| ErrorData::internal_error(format!("ghost_reply parse error: {e}"), None))?;
        if v["ok"].as_bool().unwrap_or(false) {
            Ok(CallToolResult::success(vec![Content::text(format!(
                "Delivered reply to Ghost run {run_id}."
            ))]))
        } else {
            let err = v["error"].as_str().unwrap_or("unknown error");
            Err(ErrorData::internal_error(format!("ghost_reply failed: {err}"), None))
        }
    }

    #[tool(description = "Radio agent only (hertz-radio). List the live two-word call signs of the agent panes you may message, and whether the radio is seen as running. Route a transcript by matching its call sign against this list — never by pane name. Signs are single-use: each one rotates the moment radio_deliver uses it.")]
    async fn radio_callsigns(&self, ctx: RequestContext<RoleServer>) -> Result<CallToolResult, ErrorData> {
        let auth = forwarded_auth(&ctx);
        let body = self.get_as("/api/radio/callsigns", auth.as_deref()).await?;
        Ok(CallToolResult::success(vec![Content::text(body)]))
    }

    #[tool(description = "Radio agent only (hertz-radio). Deliver a radio call as mail to the pane holding `callsign` (normal consent rules apply), then rotate that pane's sign so the heard one never works again. Errors when no pane holds the sign (it may already have rotated).")]
    async fn radio_deliver(
        &self,
        Parameters(req): Parameters<RadioDeliverRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let mut body = serde_json::json!({"callsign": req.callsign, "subject": req.subject.unwrap_or_default(), "body": req.body});
        if let Some(expected) = req.expected_pane_id {
            body["expected_pane_id"] = serde_json::json!(expected);
        }
        if let Some(key) = req.idempotency_key {
            body["idempotency_key"] = serde_json::json!(key);
        }
        let mut rb = self.client.post(format!("{}/api/radio/deliver", self.base_url)).json(&body);
        if let Some(a) = forwarded_auth(&ctx) {
            rb = rb.header(reqwest::header::AUTHORIZATION, a);
        }
        let resp = rb.send().await.map_err(|e| ErrorData::internal_error(format!("radio_deliver failed: {e}"), None))?;
        let ok = resp.status().is_success();
        let text = resp.text().await.unwrap_or_default();
        if ok {
            Ok(CallToolResult::success(vec![Content::text(text)]))
        } else {
            Err(ErrorData::invalid_params(format!("radio_deliver refused: {text}"), None))
        }
    }

    #[tool(description = "Screenshot an ENTIRE Hyperia window as a real-pixels PNG — the full UI: chrome, tabs, terminals, stickies, AND native web panes (which pane-level tools can't see). Use this to SEE what the human sees: verify visual bugs, check layouts, confirm a style/theme landed. Returns the image plus its dimensions. Omit `window` for the focused window; `max_width` (default 1200) scales the capture down to save tokens. For a single pane's TEXT use terminal_screen; for the layout as labeled rectangles use tab_image.")]
    async fn window_image(
        &self,
        Parameters(req): Parameters<WindowImageRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let mut path = format!("/api/window/image?max_width={}", req.max_width.unwrap_or(1200));
        if let Some(w) = req.window {
            path.push_str(&format!("&window={w}"));
        }
        let mut rb = self.client.get(format!("{}{}", self.base_url, path));
        if let Some(auth) = forwarded_auth(&ctx) {
            rb = rb.header(reqwest::header::AUTHORIZATION, auth);
        }
        let resp = rb
            .timeout(std::time::Duration::from_secs(20))
            .send()
            .await
            .map_err(|e| ErrorData::internal_error(format!("capture request failed: {e}"), None))?;
        if !resp.status().is_success() {
            let msg = resp.text().await.unwrap_or_default();
            return Err(ErrorData::internal_error(format!("capture failed: {msg}"), None));
        }
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| ErrorData::internal_error(format!("capture read failed: {e}"), None))?;
        use base64::Engine as _;
        let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
        Ok(CallToolResult::success(vec![
            Content::text(format!("Window capture ({} KB PNG).", bytes.len() / 1024)),
            Content::image(b64, "image/png".to_string()),
        ]))
    }

    #[tool(description = "Play a sound clip ALOUD on the host machine's speakers. For SPEECH use hyperia_spoken_summary instead — it's simpler, needs no consent, and frames your callsign. This tool is for actual audio: chimes, alerts, generated sound, recordings. Send a base64 audio file (wav_base64: WAV, MP3, FLAC, or OGG — mono/stereo, 8-48kHz, max 120s decoded) or raw base64 PCM (pcm_base64 + format/rate/channels). First use raises a consent prompt for the human ('<you> wants to play audio') — the grant then persists for your identity. Playback is attributed with your callsign in a toast; the host can mute all agent audio. If denied, request_access with pane \"__audio__\" re-prompts. For CONTINUOUS audio use audio_stream_open instead.")]
    async fn audio_play(
        &self,
        Parameters(req): Parameters<AudioPlayRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if req.wav_base64.is_none() && req.pcm_base64.is_none() {
            return Err(ErrorData::invalid_params(
                "pass wav_base64 (a base64 WAV file) or pcm_base64 (+ format/rate/channels)",
                None,
            ));
        }
        let body = serde_json::json!({
            "wav_base64": req.wav_base64,
            "pcm_base64": req.pcm_base64,
            "format": req.format,
            "rate": req.rate,
            "channels": req.channels,
        });
        let mut rb = self
            .client
            .post(format!("{}/api/audio/play", self.base_url))
            .timeout(std::time::Duration::from_secs(60))
            .json(&body);
        if let Some(a) = forwarded_auth(&ctx) {
            rb = rb.header(reqwest::header::AUTHORIZATION, a);
        }
        let resp = rb
            .send()
            .await
            .map_err(|e| ErrorData::internal_error(format!("audio request failed: {e}"), None))?;
        let text = resp
            .text()
            .await
            .map_err(|e| ErrorData::internal_error(format!("audio response error: {e}"), None))?;
        Ok(CallToolResult::success(vec![Content::text(text)]))
    }

    #[tool(description = "Open the door for CONTINUOUS audio streaming to the host's speakers (for one-shot clips use audio_play; for speech use hyperia_spoken_summary). This runs the consent check now (first use prompts the human; the grant persists) and returns the WebSocket URL + wire protocol: connect with your Bearer token (Authorization header or ?token=), send ONE JSON hello frame {\"format\":\"s16le\",\"rate\":24000,\"channels\":1}, then binary frames of raw PCM paced to realtime (a backlog over ~0.6s is dropped and you'll get {\"dropped\":n}). Server sends {\"ok\":true} after the hello and {\"muted\":true/false} when the host mutes/unmutes agent audio. Closing the socket ends the stream cleanly.")]
    async fn audio_stream_open(
        &self,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let resp = self
            .post_json_as("/api/audio/probe", &serde_json::json!({}), forwarded_auth(&ctx).as_deref())
            .await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Register a persistent Hyperia agent identity. A new name creates a credential; retrieving an existing identity requires its current credential or the Hyperia application. An authenticated pane registering a new identity gets a verified mailbox binding. Configure the returned token as your MCP Authorization header; pane_bind associates an existing identity with a new pane.")]
    async fn request_token(
        &self,
        Parameters(req): Parameters<RequestTokenRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let body = req.mint_body();
        let name = body["name"].as_str().unwrap_or_default().to_string();
        let resp = self.post_json_as("/api/identity/agent", &body, forwarded_auth(&ctx).as_deref()).await?;
        let token = serde_json::from_str::<serde_json::Value>(&resp)
            .ok()
            .and_then(|v| v["token"].as_str().map(String::from))
            .unwrap_or_default();
        if token.is_empty() {
            return Ok(CallToolResult::error(vec![Content::text(resp)]));
        }
        let msg = crate::messages::render(
            crate::messages::Msg::RequestTokenMinted,
            &[("name", &name), ("token", &token), ("base", &self.base_url)],
        );
        Ok(CallToolResult::success(vec![Content::text(msg)]))
    }

    #[tool(
        description = "List Hyperia's higher-level skills: named capability areas (terminal orchestration, web panes, sticky notes, snapshots, settings, file editing, styles, telemetry, diagnostics) and the MCP tools that perform each. Call this to discover what Hyperia can do and which tools to combine for a task, instead of inferring from the flat tool list. No inputs. Returns a JSON array of {name, description, tools}."
    )]
    async fn skills(&self) -> Result<CallToolResult, ErrorData> {
        let skills = serde_json::json!([
            {
                "name": "terminal",
                "description": "Drive terminal panes: open windows/tabs, split panes, run commands, read screens, and send keystrokes. Hyperia gives unlimited visible panes — prefer a dedicated pane over shell backgrounding.",
                "tools": ["pane_send", "pane_bind", "delivery_status", "terminal_status", "terminal_cd", "terminal_new_tab", "terminal_new_window", "terminal_split", "terminal_run", "terminal_keys", "terminal_screen", "terminal_focus", "terminal_rename", "terminal_close"]
            },
            {
                "name": "web",
                "description": "Open and operate embedded web panes: navigate to a URL, read rendered page content, click, move the mouse, and evaluate JS in the page. open_in_browser hands one page to the human's own default browser (asks every time).",
                "tools": ["open_web_pane", "open_in_browser", "web_pane_content", "web_pane_eval", "web_pane_mouse", "terminal_web_click", "terminal_web_reload"]
            },
            {
                "name": "apps",
                "description": "Mount, update, and read self-contained HTML/JS apps directly inside Hyperia as WebPane tabs, splits, or floating stickies without exposing a container port (consent-gated; eyes-off by default; optionally save to a workspace toolbox).",
                "tools": ["app_mount", "app_update", "app_read"]
            },
            {
                "name": "stickies",
                "description": "Create and manage floating sticky notes, including file-linked code notes with syntax highlighting. Search, read, update (prompt or result), reopen, and close them. Runs: arm a sticky to notify, run a nemesis8 agent, or send to a pane now/at/every; agent-created and pane runs need human approval.",
                "tools": ["sticky_note_create", "sticky_note_create_code", "sticky_note_list", "sticky_note_search", "sticky_note_read", "sticky_note_update", "sticky_note_open", "sticky_note_close", "sticky_note_delete", "sticky_note_run", "sticky_note_runs", "sticky_note_history", "sticky_note_pause", "sticky_note_unschedule"]
            },
            {
                "name": "snapshots",
                "description": "Capture the state of the workspace as text or image: a whole tab's panes, a single pane's screen, or a screenshot, plus where a pane lives.",
                "tools": ["tab_snapshot", "tab_image", "terminal_screen", "terminal_where_pane"]
            },
            {
                "name": "settings",
                "description": "Inspect and change Hyperia configuration and shell profiles, and run a readiness check.",
                "tools": ["settings_get", "settings_set", "settings_list_profiles", "settings_add_profile", "settings_delete_profile", "doctor"]
            },
            {
                "name": "workspace",
                "description": "Named workspaces: save the whole app state (windows, tabs, splits, panes, web panes) under a name at ~/.hyperia/workspaces/, list/rename/delete saved workspaces, preview what a restore would substitute, restore one into new windows, and export/import the documented versioned JSON for sharing.",
                "tools": ["workspace_save", "workspace_list", "workspace_rename", "workspace_delete", "workspace_preview", "workspace_restore", "workspace_export", "workspace_import"]
            },
            {
                "name": "editing",
                "description": "Apply structured, range-based text edits to files on disk.",
                "tools": ["apply_text_edits"]
            },
            {
                "name": "styles",
                "description": "Reusable visual styles for panes: create/list/delete named appearance override sets and apply one to a specific pane live.",
                "tools": ["style_list", "style_create", "style_apply", "style_delete"]
            },
            {
                "name": "telemetry",
                "description": "Per-pane metrics and the live dashboard. Toggle capture, snapshot current metrics, record events, and reset.",
                "tools": ["telemetry_toggle", "telemetry_snapshot", "telemetry_record", "telemetry_reset", "dashboard_widgets"]
            },
            {
                "name": "diagnostics",
                "description": "Inspect Hyperia itself: version, agent status, sidecar logs, shell log search, shell state, and auto-describe a pane.",
                "tools": ["hyperia_version", "agent_status", "auto_describe", "sidecar_logs", "shell_log_search", "shell_state"]
            }
        ]);
        let out = serde_json::to_string_pretty(&skills).unwrap_or_else(|_| "[]".to_string());
        Ok(CallToolResult::success(vec![Content::text(out)]))
    }

    #[tool(description = "Application-only window UI keyboard events. Requires the internal Hyperia application identity; ordinary agents cannot drive consent dialogs through UI shortcuts. For explicitly authorized terminal controls use terminal_keys with an addressed pane. For agent text use pane_send.")]
    async fn terminal_ui_key(
        &self,
        Parameters(req): Parameters<UIKeyRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let mut body = serde_json::json!({
            "keyCode": req.key_code,
            "modifiers": req.modifiers.unwrap_or_default(),
        });
        if let Some(w) = req.window {
            body["windowId"] = serde_json::json!(w);
        }
        let resp = self
            .post_json_as("/api/ui/key", &body, forwarded_auth(&ctx).as_deref())
            .await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Set the agent status light on a specific pane. Address with window/tab/pane.")]
    async fn agent_status(
        &self,
        Parameters(req): Parameters<AgentStatusRequest>,
    ) -> Result<CallToolResult, ErrorData> {
        let body = serde_json::json!({
            "connected": req.connected,
            "working": req.working,
            "label": req.label,
            "humanPercent": req.human_percent,
            "window": req.window,
            "tab": req.tab,
            "pane": req.pane,
        });
        let resp = self.post_json("/api/agent/status", &body).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    /// Styles are config WRITES — identified callers only (reads stay open).
    /// Returns Err(refusal text) for anonymous/unrecognized callers.
    async fn require_style_identity(
        &self,
        ctx: &RequestContext<RoleServer>,
    ) -> Result<(), CallToolResult> {
        if !self.caller_identified(ctx).await {
            return Err(CallToolResult::success(vec![Content::text(
                "Style changes require identity (they write shared config). Run request_token, wire the Bearer token into your MCP client, and retry. style_list works without identity.",
            )]));
        }
        Ok(())
    }

    #[tool(description = "Apply a named style's appearance overrides to ONE pane, live (colors, fontSize, padding, ...). Pass name plus window/tab/pane — an explicit pane target is required. Applying to a pane you don't own asks the human for consent. name 'default' (or 'none') clears the pane back to its profile/global appearance. Create styles with style_create; see docs/configuration.md.")]
    async fn style_apply(
        &self,
        Parameters(req): Parameters<StyleApplyRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let body = serde_json::json!({
            "name": req.name,
            "window": req.window,
            "tab": req.tab,
            "pane": req.pane,
        });
        let resp = self
            .post_json_as("/api/styles/apply", &body, forwarded_auth(&ctx).as_deref())
            .await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "List all styles in the Hyperia config.")]
    async fn style_list(&self) -> Result<CallToolResult, ErrorData> {
        let cfg = self.read_config().await?;
        let styles = cfg["config"]["styles"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let names: Vec<String> = styles
            .iter()
            .filter_map(|s| s["name"].as_str().map(|n| n.to_string()))
            .collect();
        Ok(CallToolResult::success(vec![Content::text(
            serde_json::to_string_pretty(&names).unwrap(),
        )]))
    }

    #[tool(description = "Create or clone a style — a named, reusable set of appearance overrides (e.g. {\"backgroundColor\": \"#1a1a2e\", \"fontSize\": 16}; any appearance key from docs/configuration.md). Apply to a pane with style_apply. Requires identity.")]
    async fn style_create(
        &self,
        Parameters(req): Parameters<StyleCreateRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Err(refusal) = self.require_style_identity(&ctx).await {
            return Ok(refusal);
        }
        let mut cfg = self.read_config().await?;
        let styles = cfg["config"]["styles"]
            .as_array()
            .cloned()
            .unwrap_or_default();

        if styles.iter().any(|s| s["name"].as_str() == Some(&req.name)) {
            return Ok(CallToolResult::success(vec![Content::text(
                format!("Style '{}' already exists", req.name),
            )]));
        }

        let mut config = if let Some(ref source) = req.clone_from {
            styles
                .iter()
                .find(|s| s["name"].as_str() == Some(source))
                .and_then(|s| s["config"].as_object().cloned())
                .unwrap_or_default()
        } else {
            serde_json::Map::new()
        };

        if let Some(overrides) = req.overrides {
            // MCP clients routinely stringify untyped object params — unwrap a
            // stringified object, and REFUSE anything that still isn't an
            // object. Silently storing an empty style here is exactly how
            // "style_apply does nothing" happened: create succeeded, config
            // was {}, and the apply faithfully painted nothing.
            let overrides = coerce_json_string(overrides);
            let obj = match overrides.as_object() {
                Some(o) => o.clone(),
                None => {
                    return Ok(CallToolResult::success(vec![Content::text(
                        "Error: overrides must be a JSON object (e.g. {\"backgroundColor\": \"#1a1a2e\"}). Got a non-object value — the style was NOT created.",
                    )]))
                }
            };
            {
                for (k, v) in &obj {
                    config.insert(k.clone(), v.clone());
                }
            }
        }

        let new_style = serde_json::json!({
            "name": req.name,
            "config": config,
        });

        // Ensure styles array exists
        if cfg["config"]["styles"].is_null() {
            cfg["config"]["styles"] = serde_json::json!([]);
        }

        cfg["config"]["styles"]
            .as_array_mut()
            .ok_or_else(|| ErrorData::internal_error("styles is not an array", None))?
            .push(new_style);

        self.write_config(&cfg).await?;
        Ok(CallToolResult::success(vec![Content::text(
            format!("Style '{}' created", req.name),
        )]))
    }

    #[tool(description = "Delete a style by name. Cannot delete the 'default' style. Requires identity.")]
    async fn style_delete(
        &self,
        Parameters(req): Parameters<StyleDeleteRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Err(refusal) = self.require_style_identity(&ctx).await {
            return Ok(refusal);
        }
        if req.name == "default" {
            return Ok(CallToolResult::success(vec![Content::text(
                "Cannot delete the 'default' style",
            )]));
        }

        let mut cfg = self.read_config().await?;
        let styles = cfg["config"]["styles"]
            .as_array_mut()
            .ok_or_else(|| ErrorData::internal_error("styles is not an array", None))?;

        let before = styles.len();
        styles.retain(|s| s["name"].as_str() != Some(&req.name));

        if styles.len() == before {
            return Ok(CallToolResult::success(vec![Content::text(
                format!("Style '{}' not found", req.name),
            )]));
        }

        self.write_config(&cfg).await?;
        Ok(CallToolResult::success(vec![Content::text(
            format!("Style '{}' deleted", req.name),
        )]))
    }

    #[tool(description = "Read a value from the shared Hyperia config. \
        Pass a dot-separated path like 'config.fontSize' or 'config.defaultProfile' or \
        'config.ferricula.url'. Pass an empty string to dump the entire config. Returns the \
        JSON value as a string.")]
    async fn settings_get(
        &self,
        Parameters(req): Parameters<SettingsGetRequest>,
    ) -> Result<CallToolResult, ErrorData> {
        let cfg = self.read_config().await?;
        // Mask secrets (provider API keys, tokens, passwords) before returning —
        // a config read must NEVER disclose credentials to a caller. Applied to
        // the whole doc before walk_path so even a targeted read like
        // `config.providers.openai.token` resolves to the redacted value. (#93)
        let value = walk_path(&redact_secrets(&cfg), &req.path);
        let body = serde_json::to_string_pretty(&value)
            .unwrap_or_else(|_| "null".into());
        Ok(CallToolResult::success(vec![Content::text(body)]))
    }

    #[tool(description = "Write a value to the shared Hyperia config. \
        Pass a dot-separated path like 'config.fontSize' or 'config.defaultProfile' or \
        'config.ferricula.url', and the new value. Intermediate objects are created if needed. \
        Pass null as the value to remove the key. The change takes effect on next Hyperia \
        launch (or whenever the renderer re-reads config).")]
    async fn settings_set(
        &self,
        Parameters(req): Parameters<SettingsSetRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Err(refusal) = self.require_settings_identity(&ctx).await {
            return Ok(refusal);
        }
        if req.path.trim().is_empty() {
            return Ok(CallToolResult::success(vec![Content::text(
                "Error: path is required (e.g. 'config.fontSize').",
            )]));
        }
        let mut cfg = self.read_config().await?;
        // Redacted like settings_get: a write must not hand back the secret it replaced.
        let old = walk_path(&redact_secrets(&cfg), &req.path);
        // Guard against an MCP client that serialized a structured value to a
        // JSON string (a common footgun for untyped params): storing e.g.
        // config.profiles as the string "[{...}]" instead of an array crashes
        // the app's config loader. Unwrap a stringified array/object to the real
        // structure before writing.
        let mut value = coerce_json_string(req.value.clone());
        // Some MCP clients stringify an untyped null param, so the literal
        // string "null" arrives instead of JSON null — and we once stored it
        // verbatim (an unparseable "null" backgroundColor crashed the app's
        // color parser with an error dialog). Nobody stores the string "null"
        // on purpose: treat it as key removal, same as real null.
        if value == serde_json::Value::String("null".into()) {
            value = serde_json::Value::Null;
        }
        match set_path(&mut cfg, &req.path, value.clone()) {
            Ok(()) => {
                self.write_config(&cfg).await?;
                let summary = serde_json::json!({
                    "ok": true,
                    "path": req.path,
                    "old_value": old,
                    "new_value": walk_path(&redact_secrets(&cfg), &req.path),
                });
                Ok(CallToolResult::success(vec![Content::text(
                    serde_json::to_string_pretty(&summary).unwrap_or_default(),
                )]))
            }
            Err(e) => Ok(CallToolResult::success(vec![Content::text(
                format!("Error setting '{}': {}", req.path, e),
            )])),
        }
    }

    #[tool(description = "Run a readiness probe across Hyperia's prerequisites and return a \
        structured JSON report. Checks: nemesis8 binary on disk; ferricula memory reachability + \
        memory count; ollama running + installed models; host platform + arch. Use this at session \
        start to decide what to configure next.")]
    async fn doctor(&self) -> Result<CallToolResult, ErrorData> {
        let report = crate::ghost::registry::run_doctor().await;
        Ok(CallToolResult::success(vec![Content::text(
            serde_json::to_string_pretty(&report).unwrap_or_default(),
        )]))
    }

    #[tool(description = "List all terminal profiles defined in the Hyperia config. Returns \
        each profile's name and shell path so the agent can choose a sensible default or \
        propose changes.")]
    async fn settings_list_profiles(&self) -> Result<CallToolResult, ErrorData> {
        let cfg = self.read_config().await?;
        let profiles = cfg["config"]["profiles"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let summary: Vec<serde_json::Value> = profiles
            .iter()
            .map(|p| {
                serde_json::json!({
                    "name": p["name"].as_str().unwrap_or(""),
                    "shell": p["config"]["shell"].as_str().unwrap_or(""),
                    "shellArgs": p["config"]["shellArgs"].clone(),
                })
            })
            .collect();
        let default_profile = cfg["config"]["defaultProfile"].as_str().unwrap_or("");
        let body = serde_json::json!({
            "defaultProfile": default_profile,
            "profiles": summary,
        });
        Ok(CallToolResult::success(vec![Content::text(
            serde_json::to_string_pretty(&body).unwrap_or_default(),
        )]))
    }

    #[tool(description = "Add a custom terminal profile to the Hyperia configuration.")]
    async fn settings_add_profile(
        &self,
        Parameters(req): Parameters<SettingsAddProfileRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Err(refusal) = self.require_settings_identity(&ctx).await {
            return Ok(refusal);
        }
        let mut cfg = self.read_config().await?;
        
        let config_obj = cfg["config"]
            .as_object_mut()
            .ok_or_else(|| ErrorData::internal_error("config key missing or not an object", None))?;
        
        if !config_obj.contains_key("profiles") {
            config_obj.insert("profiles".to_string(), serde_json::json!([]));
        }
        
        let profiles = config_obj["profiles"]
            .as_array_mut()
            .ok_or_else(|| ErrorData::internal_error("config.profiles is not an array", None))?;
        
        // Remove duplicate if it exists
        profiles.retain(|p| p["name"].as_str() != Some(&req.name));
        
        let new_profile = serde_json::json!({
            "name": req.name,
            "config": {
                "shell": req.shell,
                "shellArgs": req.shell_args.unwrap_or_default(),
                "env": req.env.unwrap_or_default(),
            }
        });
        profiles.push(new_profile);
        
        self.write_config(&cfg).await?;
        Ok(CallToolResult::success(vec![Content::text(
            format!("Profile '{}' added successfully.", req.name),
        )]))
    }

    #[tool(description = "Delete a terminal profile by name from the Hyperia configuration.")]
    async fn settings_delete_profile(
        &self,
        Parameters(req): Parameters<SettingsDeleteProfileRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Err(refusal) = self.require_settings_identity(&ctx).await {
            return Ok(refusal);
        }
        let mut cfg = self.read_config().await?;
        
        let profiles = cfg["config"]["profiles"]
            .as_array_mut()
            .ok_or_else(|| ErrorData::internal_error("config.profiles not found or not an array", None))?;
        
        let original_len = profiles.len();
        profiles.retain(|p| p["name"].as_str() != Some(&req.name));
        
        if profiles.len() == original_len {
            return Ok(CallToolResult::success(vec![Content::text(
                format!("Profile '{}' not found.", req.name),
            )]));
        }
        
        self.write_config(&cfg).await?;
        Ok(CallToolResult::success(vec![Content::text(
            format!("Profile '{}' deleted successfully.", req.name),
        )]))
    }

    #[tool(description = "Toggle telemetry collection on or off.")]
    async fn telemetry_toggle(
        &self,
        Parameters(req): Parameters<TelemetryToggleRequest>,
    ) -> Result<CallToolResult, ErrorData> {
        let body = serde_json::json!({"enabled": req.enabled});
        let resp = self.post_json("/api/telemetry/toggle", &body).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Get a telemetry snapshot at window or pane level.")]
    async fn telemetry_snapshot(
        &self,
        Parameters(req): Parameters<TelemetrySnapshotRequest>,
    ) -> Result<CallToolResult, ErrorData> {
        let level = req.level.unwrap_or_else(|| "window".into());
        let mut url = format!("/api/telemetry/snapshot?level={}", level);
        if let Some(uid) = &req.pane_uid {
            url.push_str(&format!("&uid={}", uid));
        }
        let text = self.get(&url).await?;
        Ok(CallToolResult::success(vec![Content::text(text)]))
    }

    #[tool(description = "Record a telemetry event (file op, network, tokens) for a pane. `event` is an object like {\"kind\":\"Tokens\",\"input\":120,\"output\":40,\"cache\":0,\"model\":\"...\"} — kinds: Tokens, Network (direction: Inbound|Outbound, host, bytes), FileOp (op: Create|Write|Delete|Rename, path, bytes?), Edit (path, tool, lines_added, lines_removed, substitutions, regions: [{start_line,end_line}] 1-based, bytes_before?, bytes_after?).")]
    async fn telemetry_record(
        &self,
        Parameters(req): Parameters<TelemetryEventRequest>,
    ) -> Result<CallToolResult, ErrorData> {
        // Some MCP clients deliver the untyped `event` param as a JSON STRING —
        // parse it back to an object instead of forwarding a useless string.
        let mut body = match &req.event {
            serde_json::Value::String(s) => serde_json::from_str::<serde_json::Value>(s)
                .map_err(|e| ErrorData::invalid_params(format!("event is a string that isn't valid JSON: {e}"), None))?,
            v => v.clone(),
        };
        if let Some(obj) = body.as_object_mut() {
            obj.insert("pane_uid".into(), serde_json::json!(req.pane_uid));
        }
        let resp = self.post_json("/api/telemetry/event", &body).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Reset all telemetry counters.")]
    async fn telemetry_reset(&self) -> Result<CallToolResult, ErrorData> {
        let resp = self.post_json("/api/telemetry/reset", &serde_json::json!({})).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Set dashboard widget configuration on the fly.")]
    async fn dashboard_widgets(
        &self,
        Parameters(req): Parameters<DashboardWidgetsRequest>,
    ) -> Result<CallToolResult, ErrorData> {
        let body = serde_json::Value::Array(req.widgets);
        let resp = self.post_json("/api/dashboard/widgets", &body).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Read all pane screens across all windows and tabs deterministically. Returns labeled output grouped by window and tab. Defaults to view=\"square\" (bottom min(rows, cols) lines per pane), or pass view=\"full\" or lines=N.")]
    async fn tab_snapshot(
        &self,
        Parameters(req): Parameters<TabSnapshotRequest>,
    ) -> Result<CallToolResult, ErrorData> {
        let status_text = self.get("/api/status").await?;
        let status: serde_json::Value = serde_json::from_str(&status_text)
            .map_err(|e| ErrorData::internal_error(format!("Parse: {e}"), None))?;

        let mut output = String::new();
        if let Some(windows) = status["windows"].as_array() {
            for win in windows {
                let win_id = win["id"].as_u64().unwrap_or(0);
                output.push_str(&format!("=== Window {} ===\n", win_id));

                if let Some(tabs) = win["tabs"].as_array() {
                    for tab in tabs {
                        let tab_name = tab["name"].as_str().unwrap_or("shell");
                        if let Some(panes) = tab["panes"].as_array() {
                            for pane in panes {
                                let label = pane["label"].as_str().unwrap_or("");
                                let pane_id = pane["paneId"].as_str().unwrap_or("");
                                // Use paneId when label is empty so unlabeled panes are addressed individually
                                let pane_key = if label.is_empty() { pane_id } else { label };
                                let cols = pane["cols"].as_u64().unwrap_or(0);
                                let rows = pane["rows"].as_u64().unwrap_or(0);
                                let mut screen_path = self.pane_path("/api/screen", Some(win_id as u32), Some(tab_name), Some(pane_key));
                                if let Some(ref view) = req.view {
                                    screen_path.push(if screen_path.contains('?') { '&' } else { '?' });
                                    screen_path.push_str("view=");
                                    screen_path.push_str(view.trim());
                                }
                                if let Some(n) = req.lines {
                                    screen_path.push(if screen_path.contains('?') { '&' } else { '?' });
                                    screen_path.push_str(&format!("lines={n}"));
                                }
                                let screen = self.get(&screen_path).await
                                    .unwrap_or_else(|_| "(error reading screen)".into());

                                let header = if label.is_empty() {
                                    format!("--- {} | {}x{} ---", tab_name, cols, rows)
                                } else {
                                    format!("--- {} ({}) | {}x{} ---", tab_name, label, cols, rows)
                                };

                                output.push_str(&format!("{}\n{}\n\n", header, screen.trim()));
                            }
                        }
                    }
                }
            }
        }
        Ok(CallToolResult::success(vec![Content::text(output)]))
    }

    #[tool(description = "Analyze all panes' screens and return their state: idle (at prompt), dialog (waiting for selection), running (command in progress), or empty.")]
    async fn shell_state(&self) -> Result<CallToolResult, ErrorData> {
        let status_text = self.get("/api/status").await?;
        let status: serde_json::Value = serde_json::from_str(&status_text)
            .map_err(|e| ErrorData::internal_error(format!("Parse: {e}"), None))?;

        let mut results = Vec::new();
        if let Some(windows) = status["windows"].as_array() {
            for win in windows {
                if let Some(tabs) = win["tabs"].as_array() {
                    for tab in tabs {
                        if let Some(panes) = tab["panes"].as_array() {
                            for pane in panes {
                                let label = pane["label"].as_str().unwrap_or("");
                                let pane_id = pane["paneId"].as_str().unwrap_or("");
                                let pane_key = if label.is_empty() { pane_id } else { label };
                                let tab_name = tab["name"].as_str().unwrap_or("shell");
                                let screen = self.get(&self.pane_path("/api/screen", Some(win["id"].as_u64().unwrap_or(0) as u32), Some(tab_name), Some(pane_key))).await
                                    .unwrap_or_default();

                                let shell = pane["shell"].as_str().unwrap_or("").to_string();
                                let process = pane["process"].as_str().unwrap_or("").to_string();
                                let state = detect_shell_state(&screen);
                                results.push(serde_json::json!({
                                    "window": win["id"],
                                    "tab": tab_name,
                                    "pane": if label.is_empty() { pane_id } else { label },
                                    "shell": shell,
                                    "process": process,
                                    "state": state.kind,
                                    "detail": state.detail,
                                    "actionable": state.actionable,
                                }));
                            }
                        }
                    }
                }
            }
        }
        Ok(CallToolResult::success(vec![Content::text(
            serde_json::to_string_pretty(&results).unwrap()
        )]))
    }

    #[tool(description = "Auto-handle common shell prompts (trust dialogs, update prompts, y/n confirmations). Target a specific pane with window/tab/pane, or omit all to scan every pane.")]
    async fn shell_confirm(
        &self,
        Parameters(req): Parameters<ShellConfirmRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let auth = forwarded_auth(&ctx);
        // If a specific pane is targeted, resolve and handle just that one
        if req.window.is_some() || req.tab.is_some() || req.pane.is_some() {
            let screen = self.get(&self.pane_path("/api/screen", req.window, req.tab.as_deref(), req.pane.as_deref())).await
                .unwrap_or_default();
            let state = detect_shell_state(&screen);

            if let Some(keys) = &state.actionable {
                let path = self.pane_path("/api/type", req.window, req.tab.as_deref(), req.pane.as_deref());
                let sent = self.type_keys_as(&path, keys, auth.as_deref()).await?;
                let text = format!("{} ({})", confirm_outcome(keys, &sent), state.detail);
                return Ok(if sent.0.is_client_error() || sent.0.is_server_error() {
                    CallToolResult::error(vec![Content::text(text)])
                } else {
                    CallToolResult::success(vec![Content::text(text)])
                });
            } else {
                return Ok(CallToolResult::success(vec![Content::text(
                    format!("No action needed ({})", state.kind)
                )]));
            }
        }

        // Otherwise scan all panes across all windows/tabs
        let status_text = self.get("/api/status").await?;
        let status: serde_json::Value = serde_json::from_str(&status_text)
            .map_err(|e| ErrorData::internal_error(format!("Parse: {e}"), None))?;

        let mut actions = Vec::new();
        if let Some(windows) = status["windows"].as_array() {
            for win in windows {
                if let Some(tabs) = win["tabs"].as_array() {
                    for tab in tabs {
                        let tab_name = tab["name"].as_str().unwrap_or("shell");
                        if let Some(panes) = tab["panes"].as_array() {
                            for pane in panes {
                                let label = pane["label"].as_str().unwrap_or("");
                                let pane_id = pane["paneId"].as_str().unwrap_or("");
                                let pane_key = if label.is_empty() { pane_id } else { label };
                                let win_id = win["id"].as_u64().unwrap_or(0) as u32;
                                let screen = self.get(&self.pane_path("/api/screen", Some(win_id), Some(tab_name), Some(pane_key))).await
                                    .unwrap_or_default();
                                let state = detect_shell_state(&screen);

                                let pane_desc = if label.is_empty() {
                                    format!("{} ({})", tab_name, &pane_key[..pane_key.len().min(8)])
                                } else {
                                    format!("{} ({})", tab_name, label)
                                };

                                if let Some(keys) = &state.actionable {
                                    let path = self.pane_path("/api/type", Some(win_id), Some(tab_name), Some(pane_key));
                                    let sent = self.type_keys_as(&path, keys, auth.as_deref()).await?;
                                    actions.push(format!("{}: {} ({})", pane_desc, confirm_outcome(keys, &sent), state.detail));
                                } else {
                                    actions.push(format!("{}: no action needed ({})", pane_desc, state.kind));
                                }
                            }
                        }
                    }
                }
            }
        }
        Ok(CallToolResult::success(vec![Content::text(actions.join("\n"))]))
    }

    #[tool(description = "BM25 full-text search across sticky notes. Ranks every note by relevance to your query (name + body). Returns JSON {hits:[{id, name, preview, score}]}. Use sticky_note_read with a returned id to get the full note. Faster + more precise than listing all notes and scanning.")]
    async fn sticky_note_search(
        &self,
        Parameters(req): Parameters<StickySearchRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let mut path = format!("/api/search/sticky?q={}", urlencoding::encode(&req.query));
        if let Some(l) = req.limit {
            path.push_str(&format!("&limit={}", l));
        }
        let resp = self.get_as(&path, forwarded_auth(&ctx).as_deref()).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "BM25 full-text search across shell logs — the searchable history of everything that scrolled through your terminal panes (commands + output), kept per shell beyond the visible screen. Omit pane_id to search every shell; pass a paneId (from terminal_status) to search just one. Returns JSON {hits:[{session_uid, line_number, text, score, context_before:[], context_after:[]}]}. Use this to find 'where did I see that error', 'what was that command', etc. instead of scrolling.")]
    async fn shell_log_search(
        &self,
        Parameters(req): Parameters<ShellSearchRequest>,
    ) -> Result<CallToolResult, ErrorData> {
        let mut path = format!("/api/search/shell?q={}", urlencoding::encode(&req.query));
        if let Some(pid) = req.pane_id.as_deref() {
            path.push_str(&format!("&uid={}", urlencoding::encode(pid)));
        }
        if let Some(l) = req.limit {
            path.push_str(&format!("&limit={}", l));
        }
        if let Some(cl) = req.context_lines {
            path.push_str(&format!("&context_lines={}", cl));
        }
        let resp = self.get(&path).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Arm (or replace) a sticky note's RUN. The note's text is the PROMPT; each run REPLACES the note's RESULT. when: 'now' (once, immediately) | 'at' (once, ISO 8601 `at`) | 'every' (recurring: every={kind:'interval',minutes} | {kind:'daily',time:'HH:MM'} | {kind:'weekly',days:[0-6, 0=Sun],time} | {kind:'cron',expr}). target: 'notify' (raise the sticky + OS toast, nothing executes) | 'agent' (one-shot headless nemesis8 agent: agent={provider, dir (workspace folder, required), danger?, model?}) | 'pane' (send the sticky's name, id and prompt to an OPEN pane: pane={uid} from terminal_status). Nothing is scraped from output: the agent that runs writes the result itself with sticky_note_update {id, result}. APPROVAL: a run created by an agent (any target) and every pane target need a HUMAN approval prompt; until then this returns {ok:true, status:'awaiting_approval'} and nothing fires — don't retry, the run arms when they approve and is cleared if they deny. While a run is armed the prompt is locked (sticky_note_update text → 409); pause or unschedule to edit. Returns {ok, next_run?, status} or {ok:false, error}. Use pane_on_idle for a quick self-poke instead of a schedule.")]
    async fn sticky_note_run(
        &self,
        Parameters(req): Parameters<StickyNoteRunRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let resp = self
            .post_json_as(&format!("/api/notes/{}/run", urlencoding::encode(&req.id)), &req.run_body(), forwarded_auth(&ctx).as_deref())
            .await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "List sticky notes that have a run (armed, paused or awaiting approval) that you can see, with each one's run and run_state {next_run, last_run, last_status: ok|failed|halted|skipped|running|awaiting_approval, last_error}. Returns {count, runs:[{id, name, run, run_state}]}.")]
    async fn sticky_note_runs(&self, ctx: RequestContext<RoleServer>) -> Result<CallToolResult, ErrorData> {
        let resp = self.get_as("/api/notes/runs", forwarded_auth(&ctx).as_deref()).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Past runs of one sticky, newest first: {id, count, runs:[{run_id, started, finished, status, error?, target, agent?, pane?, result?}]}. `result` is the note's result as it stood when that run finished. History is only recorded when the run has history.keep on.")]
    async fn sticky_note_history(
        &self,
        Parameters(req): Parameters<StickyNoteHistoryRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let mut path = format!("/api/notes/{}/runs", urlencoding::encode(&req.id));
        if let Some(l) = req.limit {
            path.push_str(&format!("?limit={l}"));
        }
        let resp = self.get_as(&path, forwarded_auth(&ctx).as_deref()).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Pause (paused=true) or resume (paused=false) a sticky's run. The schedule and its approval are kept. A paused sticky's prompt can be edited. Returns {ok, next_run?}.")]
    async fn sticky_note_pause(
        &self,
        Parameters(req): Parameters<StickyNotePauseRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let body = serde_json::json!({"paused": req.paused});
        let resp = self
            .post_json_as(&format!("/api/notes/{}/run", urlencoding::encode(&req.id)), &body, forwarded_auth(&ctx).as_deref())
            .await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Remove a sticky's run entirely (and drop any pending approval). The note, its prompt and its last result stay. Returns {ok}.")]
    async fn sticky_note_unschedule(
        &self,
        Parameters(req): Parameters<StickyNoteUnscheduleRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let body = serde_json::json!({"clear": true});
        let resp = self
            .post_json_as(&format!("/api/notes/{}/run", urlencoding::encode(&req.id)), &body, forwarded_auth(&ctx).as_deref())
            .await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Grapheme-safe, transactional file editor (Aegis-Edit / LOPT+BFTP). Apply one or more DISJOINT edits to a UTF-8 text file by (line, column) where columns are extended grapheme clusters — so it can NEVER split a multibyte codepoint or emoji the way a byte-offset edit can. Coordinates are 0-based; for a pure insert set end==start; empty `text` is a pure delete. Multiple edits are validated up front (overlaps rejected → file untouched) and applied back-to-front so earlier offsets don't shift. Pass preview=true to get the resulting content WITHOUT writing. Returns JSON {ok, path, lines, bytes, applied, preview}. Prefer this over file_write for in-place edits to existing files.")]
    async fn apply_text_edits(
        &self,
        Parameters(req): Parameters<ApplyEditsRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let body = serde_json::json!({
            "path": req.path,
            "edits": req.edits.iter().map(|e| serde_json::json!({
                "start_line": e.start_line,
                "start_col": e.start_col,
                "end_line": e.end_line,
                "end_col": e.end_col,
                "text": e.text,
            })).collect::<Vec<_>>(),
            "preview": req.preview.unwrap_or(false),
        });
        let resp = self.post_json_as("/api/edit/apply", &body, forwarded_auth(&ctx).as_deref()).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "List the sticky notes you can see: ones you created, plus any the user has granted you access to. Returns {notes:[{id,name,text,color,position}], count}. If other notes exist that you're not allowed to see, the result ALSO includes withheld (a count) and hint (how to get access) — an empty/short list does NOT mean there are no stickys. To act on a note you don't own, call sticky_note_read / sticky_note_open with its id: Hyperia prompts the USER to approve, and the call completes on approval. If you're anonymous, first present your HYPERIA_AGENT_TOKEN (Authorization: Bearer <token>) so the user can grant you access.")]
    async fn sticky_note_list(&self, ctx: RequestContext<RoleServer>) -> Result<CallToolResult, ErrorData> {
        let resp = self.get_as("/api/notes", forwarded_auth(&ctx).as_deref()).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Create a new sticky note floating window. Optionally provide initial text and a background color hex. Returns {ok, id, name} — use the returned id/name directly; no need to call sticky_note_list afterward.")]
    async fn sticky_note_create(
        &self,
        Parameters(req): Parameters<NoteCreateRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let body = serde_json::json!({"text": req.text, "color": req.color});
        let resp = self.post_json_as("/api/notes", &body, forwarded_auth(&ctx).as_deref()).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Close an open sticky note window by its ID. Use sticky_note_list to get IDs. The note's content is preserved on disk.")]
    async fn sticky_note_close(
        &self,
        Parameters(req): Parameters<NoteCloseRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let body = serde_json::json!({"id": req.id});
        let resp = self.post_json_as("/api/notes/close", &body, forwarded_auth(&ctx).as_deref()).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Open (show) a sticky note window by its ID — brings an existing or closed note onto the screen and raises it. Use sticky_note_list to get IDs. For a note you don't own, Hyperia asks the user to approve access first: the call may return a held/pending response while they decide, then completes once approved (don't retry in a loop — wait). Requires identity (send your token) if you're anonymous.")]
    async fn sticky_note_open(
        &self,
        Parameters(req): Parameters<NoteOpenRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let body = serde_json::json!({"id": req.id});
        let resp = self.post_json_as("/api/notes/open", &body, forwarded_auth(&ctx).as_deref()).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Open a source file as a code-highlighted sticky note. The note reads the file directly from the Hyperia host's disk. Provide an absolute path reachable from that host — if the file can't be read (e.g. a container/remote /workspace path that doesn't exist on this OS), the call returns {ok:false, error:...} and creates nothing instead of silently succeeding. On success returns {ok, id, name}.")]
    async fn sticky_note_create_code(
        &self,
        Parameters(req): Parameters<StickyNoteCreateCodeRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let color = match req.theme.as_deref().unwrap_or("dark") {
            "light" => "code:light",
            _ => "code:dark",
        };
        let body = serde_json::json!({
            "file_path": req.file_path,
            "color": color,
            "x": req.x,
            "y": req.y,
            "width": req.width,
            "height": req.height,
        });
        let resp = self.post_json_as("/api/notes", &body, forwarded_auth(&ctx).as_deref()).await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Update a sticky note: `text` replaces its PROMPT/body, `result` replaces its RESULT (the area a scheduled run reports into; Markdown ok, keep it concise). Pass either or both. If you were started by a sticky run (the prompt names the sticky id), write your answer with {id, result} — nothing is captured automatically. While a run is armed, changing `text` is refused with 409 (pause or unschedule first); `result` is always allowed. For a note you don't own, Hyperia asks the user to approve access first: the call may return a held/pending response while they decide, then completes once approved (don't retry in a loop — wait). Requires identity (send your token) if you're anonymous.")]
    async fn sticky_note_update(
        &self,
        Parameters(req): Parameters<StickyNoteUpdateRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if req.text.is_none() && req.result.is_none() {
            return Err(ErrorData::invalid_params("sticky_note_update needs `text` and/or `result`", None));
        }
        let mut body = serde_json::json!({});
        if let Some(t) = &req.text {
            body["text"] = serde_json::json!(t);
        }
        if let Some(r) = &req.result {
            body["result"] = serde_json::json!(r);
        }
        let resp = self
            .patch_json_as(&format!("/api/notes/{}", req.id), &body, forwarded_auth(&ctx).as_deref())
            .await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Permanently delete a sticky note by its ID. Use sticky_note_list to get IDs. This cannot be undone.")]
    async fn sticky_note_delete(
        &self,
        Parameters(req): Parameters<StickyNoteDeleteRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let resp = self
            .delete_as(&format!("/api/notes/{}", req.id), forwarded_auth(&ctx).as_deref())
            .await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Read the full text content of a sticky note by its ID. Use sticky_note_list to get IDs. For a note you don't own, Hyperia asks the user to approve access first: the call may return a held/pending response while they decide, then completes once approved (don't retry in a loop — wait). Requires identity (send your token) if you're anonymous.")]
    async fn sticky_note_read(
        &self,
        Parameters(req): Parameters<StickyNoteReadRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let resp = self
            .get_as(&format!("/api/notes/{}", req.id), forwarded_auth(&ctx).as_deref())
            .await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

    #[tool(description = "Auto-describe a pane using local ollama. Reads screen content, generates a short description, and stores it on the tab.")]
    async fn auto_describe(
        &self,
        Parameters(req): Parameters<AutoDescribeRequest>,
    ) -> Result<CallToolResult, ErrorData> {
        let resp = self.post_text(&self.pane_path("/api/pane/describe", req.window, req.tab.as_deref(), req.pane.as_deref()), "").await?;
        Ok(CallToolResult::success(vec![Content::text(resp)]))
    }

}

// -- Output cleaning --

/// Strip ANSI/VT escape sequences from raw PTY output and truncate at `max_chars`.
/// Appends a truncation notice with the override hint when content is cut.
fn clean_terminal_output(raw: &str, max_chars: usize) -> String {
    // Strip escape sequences: ESC [ ... final-byte  and  ESC single-char
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b {
            i += 1;
            if i < bytes.len() {
                match bytes[i] {
                    b'[' => {
                        // CSI sequence: skip until a byte in 0x40..=0x7e
                        i += 1;
                        while i < bytes.len() && !(0x40..=0x7eu8).contains(&bytes[i]) {
                            i += 1;
                        }
                        i += 1; // skip the final byte
                    }
                    b']' => {
                        // OSC sequence: skip until ST (ESC \) or BEL
                        i += 1;
                        while i < bytes.len() {
                            if bytes[i] == 0x07 { i += 1; break; }
                            if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                                i += 2; break;
                            }
                            i += 1;
                        }
                    }
                    _ => { i += 1; } // skip single-char escape
                }
            }
        } else {
            out.push(bytes[i] as char);
            i += 1;
        }
    }
    // Normalise \r\n → \n
    let out = out.replace("\r\n", "\n").replace('\r', "\n");
    let total = out.chars().count();
    if total <= max_chars {
        out
    } else {
        let truncated_at = out.char_indices().nth(max_chars).map(|(i, _)| i).unwrap_or(out.len());
        let remaining = total - max_chars;
        format!(
            "{}\n[Output truncated: {} chars not shown (total {}). Re-run with max_output_chars={} to see more.]",
            &out[..truncated_at],
            remaining,
            total,
            total + 1000, // suggest a value that would fit everything
        )
    }
}

// -- Key unescaping --

/// Convert literal escape sequences (\n, \r, \t) to actual control characters.
/// Strip trailing newline / carriage-return sequences that agents append.
/// Handles real chars (\r, \n) and escape literals (\\n, \\r, /n, /r).
/// Detect shell-level backgrounding hacks (Start-Process, nohup, & at end,
/// tmux). Returns the matched pattern name for the agent-facing message.
/// Conservative on purpose: we only flag the small set of patterns we
/// actually want to redirect into terminal_split / terminal_new_tab.
fn looks_like_background_hack(cmd: &str) -> Option<&'static str> {
    let trimmed = cmd.trim();
    let lower = trimmed.to_lowercase();
    // PowerShell: Start-Process (case-insensitive; sometimes with backtick-newline)
    if lower.contains("start-process") {
        return Some("Start-Process");
    }
    // Posix shell: leading `nohup `
    if lower.starts_with("nohup ") || lower.contains(" nohup ") {
        return Some("nohup");
    }
    // tmux session start (`tmux new`, `tmux new-session`, `tmux attach` in scripts)
    if lower.starts_with("tmux ") || lower.contains(" tmux ") {
        return Some("tmux");
    }
    // GNU screen
    if lower.starts_with("screen -") || lower.contains(" screen -") {
        return Some("screen");
    }
    // Trailing ` &` — but NOT `&&` (logical-and) and NOT `&>` (stderr redirect).
    // Look at the *last* non-whitespace char and what precedes it.
    let bytes = trimmed.as_bytes();
    if let Some(&last) = bytes.last() {
        if last == b'&' {
            // Exclude `&&` (which has a second & one step back).
            let second_to_last = bytes.get(bytes.len().saturating_sub(2)).copied();
            if second_to_last != Some(b'&') {
                return Some("trailing &");
            }
        }
    }
    None
}

fn strip_trailing_returns(s: &str) -> &str {
    let mut s = s.trim_end();
    loop {
        // Real CR/LF
        if let Some(stripped) = s.strip_suffix('\n') { s = stripped.trim_end_matches('\r'); continue; }
        if let Some(stripped) = s.strip_suffix('\r') { s = stripped; continue; }
        // Escaped: \n \r \\n \\r
        if let Some(stripped) = s.strip_suffix("\\n") { s = stripped; continue; }
        if let Some(stripped) = s.strip_suffix("\\r") { s = stripped; continue; }
        // Forward-slash typo: /n /r
        if let Some(stripped) = s.strip_suffix("/n") { s = stripped; continue; }
        if let Some(stripped) = s.strip_suffix("/r") { s = stripped; continue; }
        break;
    }
    s
}

fn unescape_keys(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\n' {
            out.push('\r');
        } else if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\r'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('e') => out.push('\x1b'),
                Some('\\') => out.push('\\'),
                Some('x') => {
                    let mut hex = String::new();
                    if let Some(&h1) = chars.peek() {
                        if h1.is_ascii_hexdigit() {
                            chars.next();
                            hex.push(h1);
                            if let Some(&h2) = chars.peek() {
                                if h2.is_ascii_hexdigit() {
                                    chars.next();
                                    hex.push(h2);
                                }
                            }
                        }
                    }
                    if !hex.is_empty() {
                        if let Ok(byte) = u8::from_str_radix(&hex, 16) {
                            out.push(byte as char);
                        } else {
                            out.push('\\');
                            out.push('x');
                            out.push_str(&hex);
                        }
                    } else {
                        out.push('\\');
                        out.push('x');
                    }
                }
                Some('u') => {
                    let mut hex = String::new();
                    for _ in 0..4 {
                        if let Some(&h) = chars.peek() {
                            if h.is_ascii_hexdigit() {
                                chars.next();
                                hex.push(h);
                            } else {
                                break;
                            }
                        } else {
                            break;
                        }
                    }
                    if hex.len() == 4 {
                        if let Ok(val) = u32::from_str_radix(&hex, 16) {
                            if let Some(ch) = std::char::from_u32(val) {
                                out.push(ch);
                            } else {
                                out.push('\\');
                                out.push('u');
                                out.push_str(&hex);
                            }
                        } else {
                            out.push('\\');
                            out.push('u');
                            out.push_str(&hex);
                        }
                    } else {
                        out.push('\\');
                        out.push('u');
                        out.push_str(&hex);
                    }
                }
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    
    // Process control character combinations like ctrl+X, Ctrl+X, C-x, c-X, CTRL+X
    let mut result = out;
    let prefixes = ["ctrl+", "Ctrl+", "CTRL+", "c-", "C-"];
    for prefix in prefixes {
        while let Some(pos) = result.to_lowercase().find(&prefix.to_lowercase()) {
            if pos + prefix.len() < result.len() {
                let ch = result.as_bytes()[pos + prefix.len()];
                let ch_upper = (ch as char).to_ascii_uppercase();
                if ch_upper >= 'A' && ch_upper <= 'Z' {
                    let ctrl_char = ((ch_upper as u8) - b'A' + 1) as char;
                    result = format!(
                        "{}{}{}",
                        &result[..pos],
                        ctrl_char,
                        &result[pos + prefix.len() + 1..]
                    );
                } else if ch as char == '[' {
                    result = format!(
                        "{}{}{}",
                        &result[..pos],
                        '\x1b',
                        &result[pos + prefix.len() + 1..]
                    );
                } else {
                    result = format!(
                        "{}{}",
                        &result[..pos],
                        &result[pos + prefix.len()..]
                    );
                }
            } else {
                break;
            }
        }
    }
    result
}

// -- Settings path helpers --

/// Walk a dot-separated path into a JSON value, returning a clone of the
/// matching subtree (or Null if the path doesn't exist). Empty path = the
/// whole document.
/// Recursively mask secret-looking values so a config read (settings_get) never
/// hands an API key or token to ANY caller. Matches by secret-ish key NAME or by
/// known secret value PREFIX (sk-, hyp_, ghp_/gho_/ghs_, AIza, xox, "Bearer ").
/// (#93)
/// whoami's reply names a principal only for a recognised caller.
fn whoami_identified(whoami: &serde_json::Value) -> bool {
    whoami["principal"].as_str().is_some_and(|p| !p.is_empty())
}

/// What shell_confirm tells the model about one answer it tried to type.
fn confirm_outcome(keys: &str, sent: &(reqwest::StatusCode, String)) -> String {
    let shown = keys.replace('\r', "\\r");
    let (status, body) = sent;
    if !status.is_success() {
        return format!("NOT sent '{shown}' (HTTP {}): {body}", status.as_u16());
    }
    // /api/type answers with the retained operation; its state is the truth.
    let op = serde_json::from_str::<serde_json::Value>(body).ok().map(|v| v["operation"].clone());
    let state = op.as_ref().and_then(|o| o["state"].as_str()).unwrap_or("");
    let id = op.as_ref().and_then(|o| o["id"].as_str()).unwrap_or("");
    match state {
        "submitted" | "" => format!("sent '{shown}'"),
        "queued" | "submitting" => format!("'{shown}' is queued; Hyperia delivers it (delivery_status {id})"),
        "awaiting_approval" => format!("'{shown}' is waiting for the human's approval — prompt is already visible in Hyperia and you'll be notified automatically if running in Hyperia; no need to ask unless verified unseen/expired (delivery_status {id})"),
        other => format!("NOT sent '{shown}' ({other}; delivery_status {id})"),
    }
}

#[cfg(test)]
mod confirm_outcome_tests {
    use super::*;

    fn out(status: u16, body: &str) -> String {
        confirm_outcome("y\r", &(reqwest::StatusCode::from_u16(status).unwrap(), body.to_string()))
    }

    #[test]
    fn a_refused_or_unfinished_answer_is_never_reported_as_sent() {
        assert_eq!(out(200, r#"{"ok":true,"operation":{"id":"op_1","state":"submitted"}}"#), "sent 'y\\r'");
        assert!(out(202, r#"{"ok":true,"operation":{"id":"op_1","state":"queued"}}"#).contains("queued"));
        assert!(out(202, r#"{"ok":true,"operation":{"id":"op_1","state":"awaiting_approval"}}"#)
            .contains("waiting for the human"));
        assert!(out(200, r#"{"ok":true,"operation":{"id":"op_1","state":"denied"}}"#).starts_with("NOT sent"));
        assert!(out(401, "Authentication required").starts_with("NOT sent"));
        assert!(out(409, "shell prompt").starts_with("NOT sent"));
    }

    #[test]
    fn only_a_reply_naming_a_principal_counts_as_identified() {
        assert!(whoami_identified(&serde_json::json!({"principal": "agent:claude", "kind": "agent"})));
        assert!(!whoami_identified(&serde_json::json!({"ok": false, "error": "Authentication required"})));
        assert!(!whoami_identified(&serde_json::json!({"principal": ""})));
        assert!(!whoami_identified(&serde_json::Value::Null));
    }
}

pub(crate) fn redact_secrets(value: &serde_json::Value) -> serde_json::Value {
    fn secret_key(k: &str) -> bool {
        let k = k.to_ascii_lowercase();
        k.contains("token")
            || k.contains("secret")
            || k.contains("password")
            || k.contains("apikey")
            || k.contains("api_key")
    }
    fn secret_val(v: &str) -> bool {
        let t = v.trim();
        t.starts_with("sk-")
            || t.starts_with("hyp_")
            || t.starts_with("ghp_")
            || t.starts_with("gho_")
            || t.starts_with("ghs_")
            || t.starts_with("AIza")
            || t.starts_with("xox")
            || t.starts_with("Bearer ")
    }
    match value {
        serde_json::Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                match v {
                    serde_json::Value::String(s)
                        if !s.is_empty() && (secret_key(k) || secret_val(s)) =>
                    {
                        out.insert(k.clone(), serde_json::Value::String("***REDACTED***".into()));
                    }
                    _ => {
                        out.insert(k.clone(), redact_secrets(v));
                    }
                }
            }
            serde_json::Value::Object(out)
        }
        serde_json::Value::Array(arr) => {
            serde_json::Value::Array(arr.iter().map(redact_secrets).collect())
        }
        serde_json::Value::String(s) if secret_val(s) => {
            serde_json::Value::String("***REDACTED***".into())
        }
        other => other.clone(),
    }
}

fn walk_path(value: &serde_json::Value, path: &str) -> serde_json::Value {
    if path.trim().is_empty() {
        return value.clone();
    }
    let mut cur = value;
    for key in path.split('.') {
        match cur {
            serde_json::Value::Object(map) => match map.get(key) {
                Some(v) => cur = v,
                None => return serde_json::Value::Null,
            },
            _ => return serde_json::Value::Null,
        }
    }
    cur.clone()
}

/// If `v` is a string whose contents parse as a JSON array or object, return the
/// parsed value; otherwise return `v` unchanged. Guards `settings_set` against an
/// MCP client that serialized a structured value to a string — which would store
/// e.g. `config.profiles` as a string and crash the app's config loader. Only
/// arrays/objects are unwrapped: a plain string that happens to be valid JSON
/// (a shell path, a number-like or boolean-like string) is left untouched.
fn coerce_json_string(v: serde_json::Value) -> serde_json::Value {
    if let serde_json::Value::String(s) = &v {
        let trimmed = s.trim_start();
        if trimmed.starts_with('[') || trimmed.starts_with('{') {
            if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(s) {
                if parsed.is_array() || parsed.is_object() {
                    return parsed;
                }
            }
        }
    }
    v
}

/// Set a value at a dot-separated path, creating intermediate objects as
/// needed. Passing Null as the new value removes the leaf key.
fn set_path(
    value: &mut serde_json::Value,
    path: &str,
    new_value: serde_json::Value,
) -> Result<(), String> {
    let keys: Vec<&str> = path.split('.').collect();
    if keys.is_empty() {
        return Err("empty path".into());
    }
    let (last, parents) = keys.split_last().unwrap();
    let mut cur = value;
    for key in parents {
        // Promote non-object intermediates to objects (overwrites primitives).
        if !cur.is_object() {
            *cur = serde_json::Value::Object(serde_json::Map::new());
        }
        let map = cur.as_object_mut().unwrap();
        if !map.contains_key(*key) {
            map.insert((*key).to_string(), serde_json::Value::Object(serde_json::Map::new()));
        }
        cur = map.get_mut(*key).unwrap();
    }
    if !cur.is_object() {
        *cur = serde_json::Value::Object(serde_json::Map::new());
    }
    let map = cur.as_object_mut().unwrap();
    if new_value.is_null() {
        map.remove(*last);
    } else {
        map.insert((*last).to_string(), new_value);
    }
    Ok(())
}

// -- Shell state detection --

struct ShellStateInfo {
    kind: String,
    detail: String,
    /// If set, the keys to send to resolve the prompt
    actionable: Option<String>,
}

/// Coarse screen-state kind (idle/running/dialog/empty/unknown). Formerly used by
/// the pulse idle-gate; that now keys off PTY-output staleness (see
/// `idle_monitor_tick`), but this is kept for shell-state classification callers.
#[allow(dead_code)]
pub(crate) fn classify_screen_kind(screen: &str) -> String {
    detect_shell_state(screen).kind
}

fn detect_shell_state(screen: &str) -> ShellStateInfo {
    let lower = screen.to_lowercase();

    // 1. Dialogs and interactive prompts (high priority, requires user response)
    // Claude Code trust dialog
    if lower.contains("yes, i trust this folder") && lower.contains("enter to confirm") {
        return ShellStateInfo {
            kind: "dialog".into(),
            detail: "Claude Code trust folder prompt".into(),
            actionable: Some("\r".into()),
        };
    }

    // Update available prompt (codex/nemesis8)
    if lower.contains("update available") && lower.contains("skip") {
        return ShellStateInfo {
            kind: "dialog".into(),
            detail: "Update available prompt".into(),
            actionable: Some("2\r".into()),
        };
    }

    // Generic y/n prompt
    if lower.contains("[y/n]") || lower.contains("(y/n)") {
        return ShellStateInfo {
            kind: "dialog".into(),
            detail: "y/n confirmation".into(),
            actionable: Some("y\r".into()),
        };
    }

    // Press enter to continue
    if lower.contains("press enter to continue") || lower.contains("press any key") {
        return ShellStateInfo {
            kind: "dialog".into(),
            detail: "Press enter prompt".into(),
            actionable: Some("\r".into()),
        };
    }

    // 2. Spinner and active work detection
    // Braille spinner characters (commonly used by ora/cli-spinners in Node/TUI agents)
    let braille_spinners = [
        '⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏',
        '⢄', '⢂', '⢁', '⡁', '⡈', '⡐', '⡠'
    ];
    let has_spinner = screen.chars().any(|c| braille_spinners.contains(&c));

    if has_spinner || lower.contains("working") || lower.contains("compiling") || lower.contains("building")
        || lower.contains("installing") || lower.contains("downloading") || lower.contains("befuddling")
        || lower.contains("cogitating") || lower.contains("flowing") || lower.contains("sautéed")
        || lower.contains("cooking") || lower.contains("baking") || lower.contains("philosophising")
        || lower.contains("still thinking") || lower.contains("shell still running")
    {
        return ShellStateInfo {
            kind: "running".into(),
            detail: "Command or agent execution in progress".into(),
            actionable: None,
        };
    }

    // 3. End-of-line prompt detection (scans last few lines to allow for footers/menus below prompt)
    let lines: Vec<&str> = screen.lines().filter(|l| !l.trim().is_empty()).collect();
    let scan_count = lines.len().min(5);
    for i in 0..scan_count {
        if let Some(line) = lines.get(lines.len() - 1 - i) {
            let trimmed = line.trim();
            // Claude Code or general TUI shell prompt markers
            if trimmed == "\u{276f}" || trimmed == "❯" || trimmed.ends_with('❯') || trimmed.ends_with("\u{276f}")
                || (trimmed.starts_with('❯') && !trimmed.contains("error"))
                || (trimmed.starts_with("\u{276f}") && !trimmed.contains("error"))
                // Windows cmd/powershell path prompt
                || (trimmed.contains(":\\") && trimmed.contains(">") && !trimmed.contains("error"))
                // Unix standard/admin shell prompts
                || (trimmed.ends_with('$') || trimmed.ends_with('#'))
            {
                return ShellStateInfo {
                    kind: "idle".into(),
                    detail: "At prompt, ready for input".into(),
                    actionable: None,
                };
            }
        }
    }

    // 4. Empty/blank screen detection
    if lines.is_empty() {
        return ShellStateInfo {
            kind: "empty".into(),
            detail: "Blank screen".into(),
            actionable: None,
        };
    }

    // 5. Fallback
    ShellStateInfo {
        kind: "unknown".into(),
        detail: "Unrecognized state".into(),
        actionable: None,
    }
}

/// `you` + `hints` for terminal_status (#120): concrete, paneId-filled calls for
/// the common intents, anchored on the caller's own pane, else the focused one.
fn status_hints(status: &serde_json::Value, own_pane: Option<&str>) -> (serde_json::Value, serde_json::Value) {
    use serde_json::{json, Value};
    let panes: Vec<&Value> = status["windows"].as_array().into_iter().flatten()
        .flat_map(|w| w["tabs"].as_array().into_iter().flatten())
        .flat_map(|t| t["panes"].as_array().into_iter().flatten())
        .collect();
    let mine = own_pane.and_then(|id| panes.iter().copied().find(|p| p["paneId"].as_str() == Some(id)));
    let model = "window → tab → pane. A pane holds EITHER a terminal (a shell) OR a web view — see each pane's `kind`. \
                 \"Open a web pane in this tab\" = terminal_split with a `url`. Address panes by paneId.";
    let you = mine.map_or(Value::Null, |p| json!({"paneId": p["paneId"], "name": p["name"], "kind": p["kind"]}));
    let Some(anchor) = mine
        .or_else(|| panes.iter().copied().find(|p| p["focused"].as_bool() == Some(true)))
        .or_else(|| panes.first().copied())
    else {
        return (you, json!({"model": model, "openWebPane": "open_web_pane { url: \"https://...\" }"}));
    };
    let id = anchor["paneId"].as_str().unwrap_or_default();
    let is_web = anchor["kind"].as_str() == Some("web");
    let about = if mine.is_some() { "your own pane" } else { "the focused pane" };
    let mut hints = json!({
        "model": model,
        "anchor": format!("{id} ({}) — {about}", anchor["name"].as_str().unwrap_or("")),
        "webPaneBesideIt": format!("terminal_split {{ pane: \"{id}\", url: \"https://...\" }}"),
        "webPaneNewTab": "open_web_pane { url: \"https://...\" }",
        "shellBesideIt": format!("terminal_split {{ pane: \"{id}\" }}, then terminal_run {{ pane: \"<new paneId>\", command: \"...\" }}"),
    });
    if is_web {
        hints["readIt"] = json!(format!("web_pane_content {{ pane: \"{id}\" }}"));
    } else if mine.is_some() {
        // Agents can't drive their own pane (see instructions): point at a worker split.
        hints["runCommand"] = json!("you can't drive your own pane — use shellBesideIt and run it there");
    } else {
        hints["runInIt"] = json!(format!("terminal_run {{ pane: \"{id}\", command: \"...\" }}"));
        hints["readIt"] = json!(format!("terminal_screen {{ pane: \"{id}\" }}"));
    }
    hints["closeIt"] = if mine.is_some() {
        json!("don't close your own pane — terminal_close { pane: \"<paneId>\" } the splits you opened")
    } else {
        json!(format!("terminal_close {{ pane: \"{id}\" }}"))
    };
    (you, hints)
}

// -- Helper methods --

impl HyperiaMcp {
    /// Nudge a pane by window/tab/pane address (fire-and-forget, best-effort).
    /// force:false — never steals the human's view; it only bells the target tab.
    /// (Internal callers must not yank the human's screen as a side effect.)
    async fn focus_pane(&self, window: Option<u32>, tab: Option<&str>, pane: Option<&str>) {
        let body = serde_json::json!({"window": window, "tab": tab, "pane": pane, "force": false});
        let _ = self.post_json("/api/pane/focus", &body).await;
    }

    fn pane_path(&self, base: &str, window: Option<u32>, tab: Option<&str>, pane: Option<&str>) -> String {
        let mut params = Vec::new();
        if let Some(window) = window {
            params.push(format!("window={}", window));
        }
        if let Some(tab) = tab {
            params.push(format!("tab={}", urlencoding::encode(tab)));
        }
        if let Some(pane) = pane {
            params.push(format!("pane={}", urlencoding::encode(pane)));
        }
        if params.is_empty() {
            base.to_string()
        } else {
            format!("{}?{}", base, params.join("&"))
        }
    }

    async fn get(&self, path: &str) -> Result<String, ErrorData> {
        self.get_as(path, None).await
    }

    /// The paneId the caller is running in, per whoami. None when anonymous
    /// or the identity isn't tied to a pane.
    async fn caller_pane(&self, ctx: &RequestContext<RoleServer>) -> Option<String> {
        let auth = forwarded_auth(ctx)?;
        let who = self.get_as("/api/identity/whoami", Some(&auth)).await.ok()?;
        let who: serde_json::Value = serde_json::from_str(&who).ok()?;
        who["pane"].as_str().filter(|p| !p.is_empty()).map(str::to_owned)
    }

    /// GET that forwards a caller Authorization header so identity-gated read
    /// endpoints (enforce_identified) resolve the real caller instead of
    /// anonymous. Used by sidecar_logs / audit_search. (#96)
    async fn get_as(&self, path: &str, auth: Option<&str>) -> Result<String, ErrorData> {
        let url = format!("{}{}", self.base_url, path);
        let send_req = || {
            let mut rb = self.client.get(&url);
            if let Some(a) = auth {
                rb = rb.header(reqwest::header::AUTHORIZATION, a);
            }
            rb
        };

        let resp = match send_req().send().await {
            Ok(r) => r,
            Err(e) => {
                if e.is_timeout() {
                    return Err(ErrorData::internal_error(
                        "timed out waiting (possibly for consent); approve and retry",
                        None,
                    ));
                }
                // GET is idempotent: retry once on connection failure
                if e.is_connect() {
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    send_req().send().await
                        .map_err(|retry_e| {
                            if retry_e.is_timeout() {
                                ErrorData::internal_error("timed out waiting (possibly for consent); approve and retry", None)
                            } else {
                                ErrorData::internal_error(format!("HTTP error: {retry_e} (initial connect error: {e})"), None)
                            }
                        })?
                } else {
                    return Err(ErrorData::internal_error(format!("HTTP error: {e}"), None));
                }
            }
        };
        resp.text()
            .await
            .map_err(|e| ErrorData::internal_error(format!("Read error: {e}"), None))
    }

    async fn post_text(&self, path: &str, body: &str) -> Result<String, ErrorData> {
        self.post_text_with_timeout(path, body, None).await
    }

    /// POST with an optional per-request timeout that overrides the client default.
    /// Use this for endpoints that can legitimately take longer than 10s (e.g. type-and-collect
    /// with a long quiet_ms). Pass None to use the client's default 10s timeout.
    async fn post_text_with_timeout(
        &self,
        path: &str,
        body: &str,
        timeout: Option<std::time::Duration>,
    ) -> Result<String, ErrorData> {
        let mut req = self.client
            .post(format!("{}{}", self.base_url, path))
            .body(body.to_string());
        if let Some(t) = timeout {
            req = req.timeout(t);
        }
        let resp = req.send().await
            .map_err(|e| {
                if e.is_timeout() {
                    ErrorData::internal_error("timed out waiting (possibly for consent); approve and retry", None)
                } else {
                    ErrorData::internal_error(format!("HTTP error: {e}"), None)
                }
            })?;
        resp.text().await
            .map_err(|e| ErrorData::internal_error(format!("Read error: {e}"), None))
    }

    fn config_path(&self) -> std::path::PathBuf {
        crate::util::shared_config_path()
            .unwrap_or_else(|| std::path::PathBuf::from(".").join("hyperia.json"))
    }

    async fn read_config(&self) -> Result<serde_json::Value, ErrorData> {
        let path = self.config_path();
        let data = tokio::fs::read_to_string(&path)
            .await
            .map_err(|e| ErrorData::internal_error(format!("Read config: {e}"), None))?;
        serde_json::from_str(&data)
            .map_err(|e| ErrorData::internal_error(format!("Parse config: {e}"), None))
    }

    async fn write_config(&self, cfg: &serde_json::Value) -> Result<(), ErrorData> {
        let path = self.config_path();
        crate::util::write_json_file_atomic(&path, cfg)
            .map_err(|e| ErrorData::internal_error(format!("Write config: {e}"), None))
    }

    /// post_json that forwards a caller Authorization header on the internal
    /// hop, so gated endpoints (enforce_drive/enforce_create) see the real
    /// identity instead of anonymous.
    async fn post_json_as(
        &self,
        path: &str,
        body: &serde_json::Value,
        auth: Option<&str>,
    ) -> Result<String, ErrorData> {
        let url = format!("{}{}", self.base_url, path);
        let send_req = || {
            let mut rb = self.client.post(&url).json(body);
            if let Some(a) = auth {
                rb = rb.header(reqwest::header::AUTHORIZATION, a);
            }
            rb
        };

        let resp = match send_req().send().await {
            Ok(r) => r,
            Err(e) => {
                if e.is_timeout() {
                    return Err(ErrorData::internal_error(
                        "timed out waiting (possibly for consent); approve and retry",
                        None,
                    ));
                }
                let is_keyed = body.get("idempotency_key").and_then(|v| v.as_str()).is_some();
                if e.is_connect() || is_keyed {
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    send_req().send().await
                        .map_err(|retry_e| {
                            if retry_e.is_timeout() {
                                ErrorData::internal_error("timed out waiting (possibly for consent); approve and retry", None)
                            } else {
                                ErrorData::internal_error(format!("HTTP error: {retry_e} (initial connect error: {e})"), None)
                            }
                        })?
                } else {
                    return Err(ErrorData::internal_error(format!("HTTP error: {e}"), None));
                }
            }
        };
        resp.text()
            .await
            .map_err(|e| ErrorData::internal_error(format!("Read error: {e}"), None))
    }

    /// post_text variant that forwards a caller Authorization header (+ optional
    /// timeout) for the gated drive endpoints.
    async fn post_text_as(
        &self,
        path: &str,
        body: &str,
        timeout: Option<std::time::Duration>,
        auth: Option<&str>,
    ) -> Result<String, ErrorData> {
        let mut rb = self.client.post(format!("{}{}", self.base_url, path)).body(body.to_string());
        if let Some(t) = timeout {
            rb = rb.timeout(t);
        }
        if let Some(a) = auth {
            rb = rb.header(reqwest::header::AUTHORIZATION, a);
        }
        let resp = rb
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    ErrorData::internal_error("timed out waiting (possibly for consent); approve and retry", None)
                } else {
                    ErrorData::internal_error(format!("HTTP error: {e}"), None)
                }
            })?;
        resp.text()
            .await
            .map_err(|e| ErrorData::internal_error(format!("Read error: {e}"), None))
    }

    /// POST text as the caller and keep the HTTP status, so a refusal isn't
    /// reported as "sent".
    async fn type_keys_as(
        &self,
        path: &str,
        keys: &str,
        auth: Option<&str>,
    ) -> Result<(reqwest::StatusCode, String), ErrorData> {
        let mut rb = self.client.post(format!("{}{}", self.base_url, path)).body(keys.to_string());
        if let Some(a) = auth {
            rb = rb.header(reqwest::header::AUTHORIZATION, a);
        }
        let resp = rb
            .send()
            .await
            .map_err(|e| ErrorData::internal_error(format!("HTTP error: {e}"), None))?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| ErrorData::internal_error(format!("Read error: {e}"), None))?;
        Ok((status, text))
    }

    async fn post_json(&self, path: &str, body: &serde_json::Value) -> Result<String, ErrorData> {
        self.post_json_as(path, body, None).await
    }

    async fn patch_json(&self, path: &str, body: &serde_json::Value) -> Result<String, ErrorData> {
        self.patch_json_as(path, body, None).await
    }

    /// PATCH that forwards the caller's Authorization header so identity-gated
    /// endpoints (sticky ownership/capabilities) see the real caller, not
    /// anonymous. Mirrors post_json_as.
    async fn patch_json_as(
        &self,
        path: &str,
        body: &serde_json::Value,
        auth: Option<&str>,
    ) -> Result<String, ErrorData> {
        let url = format!("{}{}", self.base_url, path);
        let send_req = || {
            let mut rb = self.client.patch(&url).json(body);
            if let Some(a) = auth {
                rb = rb.header(reqwest::header::AUTHORIZATION, a);
            }
            rb
        };

        let resp = match send_req().send().await {
            Ok(r) => r,
            Err(e) => {
                if e.is_timeout() {
                    return Err(ErrorData::internal_error(
                        "timed out waiting (possibly for consent); approve and retry",
                        None,
                    ));
                }
                let is_keyed = body.get("idempotency_key").and_then(|v| v.as_str()).is_some();
                if e.is_connect() || is_keyed {
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    send_req().send().await
                        .map_err(|retry_e| {
                            if retry_e.is_timeout() {
                                ErrorData::internal_error("timed out waiting (possibly for consent); approve and retry", None)
                            } else {
                                ErrorData::internal_error(format!("HTTP error: {retry_e} (initial connect error: {e})"), None)
                            }
                        })?
                } else {
                    return Err(ErrorData::internal_error(format!("HTTP error: {e}"), None));
                }
            }
        };
        resp.text()
            .await
            .map_err(|e| ErrorData::internal_error(format!("Read error: {e}"), None))
    }

    async fn delete(&self, path: &str) -> Result<String, ErrorData> {
        let resp = self.client
            .delete(format!("{}{}", self.base_url, path))
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    ErrorData::internal_error("timed out waiting (possibly for consent); approve and retry", None)
                } else {
                    ErrorData::internal_error(format!("HTTP error: {e}"), None)
                }
            })?;
        resp.text().await
            .map_err(|e| ErrorData::internal_error(format!("Read error: {e}"), None))
    }

    /// DELETE that forwards the caller's Authorization header. Mirrors get_as.
    async fn delete_as(&self, path: &str, auth: Option<&str>) -> Result<String, ErrorData> {
        let mut rb = self.client.delete(format!("{}{}", self.base_url, path));
        if let Some(a) = auth {
            rb = rb.header(reqwest::header::AUTHORIZATION, a);
        }
        let resp = rb
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    ErrorData::internal_error("timed out waiting (possibly for consent); approve and retry", None)
                } else {
                    ErrorData::internal_error(format!("HTTP error: {e}"), None)
                }
            })?;
        resp.text()
            .await
            .map_err(|e| ErrorData::internal_error(format!("Read error: {e}"), None))
    }

}

// -- MCP tool-doors meta-tool handlers (Phase 4) --
//
// These run OUTSIDE the `#[tool]` router (they mutate the global door state).
// `call_tool` intercepts the three meta-tool names and dispatches here. None of
// them `.await`, so holding the door-state `Mutex` inside is safe.
impl HyperiaMcp {
    /// First line of an MCP tool's description, pulled from the live router.
    fn mcp_tool_oneliner(&self, name: &str) -> String {
        self.tool_router
            .get(name)
            .and_then(|t| {
                t.description
                    .as_ref()
                    .map(|d| d.lines().next().unwrap_or("").trim().to_string())
            })
            .unwrap_or_default()
    }

    /// `open_tools(door)` — open a door on the global MCP `DoorState` and report
    /// the tools it reveals + the resulting live-tool budget. Auto-eviction (LRU)
    /// keeps the surface within cap.
    fn mcp_open_tools(&self, args: Option<&serde_json::Map<String, serde_json::Value>>) -> String {
        let door = args
            .and_then(|a| a.get("door"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();

        // Validate against the MCP surface (a ghost-only door name is invalid here).
        let valid = doors::door_by_name(&door).map_or(false, |d| !d.mcp_tools.is_empty());
        if !valid {
            let names: Vec<&str> = doors::doors_for(Surface::Mcp).map(|d| d.name).collect();
            return format!("Unknown door '{}'. Available doors: {}", door, names.join(", "));
        }
        let door_def = doors::door_by_name(&door).unwrap();

        // Build the per-tool listing from the router BEFORE taking the lock.
        let lines: Vec<String> = door_def
            .mcp_tools
            .iter()
            .map(|&t| format!("- {}: {}", t, self.mcp_tool_oneliner(t)))
            .collect();

        let mut ds = mcp_door_state().lock().unwrap();
        let evicted = ds.open_door(&door);
        let open_list = ds.open_doors().join(", ");
        let mut out = format!(
            "Door '{}' opened ({} tools now callable):\n{}\n\n[doors open: {}] [live tools: {}/{}]",
            door,
            door_def.mcp_tools.len(),
            lines.join("\n"),
            open_list,
            ds.live_tool_count(),
            ds.cap(),
        );
        if !evicted.is_empty() {
            out.push_str(&format!(
                "\n[evicted (over cap): {} — reopen with open_tools if needed]",
                evicted.join(", ")
            ));
        }
        out
    }

    /// `close_tools(door)` — close a door, freeing its slice of the budget.
    fn mcp_close_tools(&self, args: Option<&serde_json::Map<String, serde_json::Value>>) -> String {
        let door = args
            .and_then(|a| a.get("door"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if door.is_empty() {
            return "close_tools requires a 'door' name.".to_string();
        }
        let mut ds = mcp_door_state().lock().unwrap();
        let was_open = ds.is_door_open(&door);
        ds.close_door(&door);
        let open_list = ds.open_doors().join(", ");
        let open_disp = if open_list.is_empty() { "none".to_string() } else { open_list };
        let prefix = if was_open {
            format!("Door '{}' closed.", door)
        } else {
            format!("Door '{}' was not open.", door)
        };
        format!(
            "{} [doors open: {}] [live tools: {}/{}]",
            prefix,
            open_disp,
            ds.live_tool_count(),
            ds.cap(),
        )
    }

    /// `search_tools(query)` — keyword search over the full MCP catalog with a
    /// per-hit `[door: X — open|closed]` hint (mirrors the ghost's tool_search).
    fn mcp_search_tools(&self, args: Option<&serde_json::Map<String, serde_json::Value>>) -> String {
        let query = args
            .and_then(|a| a.get("query"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_lowercase();
        let all = self.tool_router.list_all();
        let ds = mcp_door_state().lock().unwrap();
        let matches: Vec<String> = all
            .iter()
            .filter(|t| {
                let n = t.name.to_lowercase();
                let d = t
                    .description
                    .as_ref()
                    .map(|c| c.to_lowercase())
                    .unwrap_or_default();
                n.contains(&query) || d.contains(&query)
            })
            .map(|t| {
                let hint = match doors::door_of(Surface::Mcp, t.name.as_ref()) {
                    Some(dn) => {
                        let state = if ds.is_door_open(dn) { "open" } else { "closed" };
                        format!(" [door: {} — {}]", dn, state)
                    }
                    None => String::new(), // core tool (always live) or untaxonomied
                };
                let desc = t
                    .description
                    .as_ref()
                    .map(|c| c.lines().next().unwrap_or("").trim().to_string())
                    .unwrap_or_default();
                format!("- {}{}: {}", t.name, hint, desc)
            })
            .collect();

        if matches.is_empty() {
            format!("No tools found matching '{}'", query)
        } else {
            format!(
                "Found {} tool(s):\n{}\n\nTools marked [door: X — closed] are not in your list \
                 yet. Call open_tools(door=\"X\") to reveal them (a tools/list_changed \
                 notification fires when they appear).",
                matches.len(),
                matches.join("\n")
            )
        }
    }
}

// -- ServerHandler impl --

// NOTE: the `#[tool_handler]` macro would auto-generate `call_tool`, `list_tools`,
// and `get_tool` from `self.tool_router`. Phase 0 hand-writes them verbatim (same
// behavior) so we can add a `tracing::info!` measuring the tool-surface size in
// `list_tools`. Behavior is byte-identical to the macro; gating comes in Phase 4.
struct IdentityStampEntry {
    signature: String,
    scope: String,
    checked_at: std::time::Instant,
}

static IDENTITY_STAMPS: OnceLock<Mutex<std::collections::HashMap<u64, IdentityStampEntry>>> =
    OnceLock::new();

fn auth_cache_key(auth: &str) -> u64 {
    auth.as_bytes().iter().fold(0xcbf29ce484222325u64, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x100000001b3)
    })
}

/// Least-privilege MCP tool allow-list for `TokenScope::Radio` (off-host Hertz Pi).
pub(crate) fn radio_scope_allows_mcp_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "whoami"
            | "radio_callsigns"
            | "radio_deliver"
            | "hyperia_spoken_summary"
            | "msg_send"
            | "msg_check"
            | "msg_inbox"
            | "msg_read"
            | "msg_search"
            | "delivery_status"
            | "terminal_status"
    )
}

/// Format a live identity stamp for the first tool call of an MCP session or
/// immediately after a pane rename / rebind (bug-log #7, #8).
pub(crate) fn format_identity_stamp(
    label: &str,
    pane: Option<&str>,
    pane_name: Option<&str>,
    updated: bool,
) -> String {
    let prefix = if updated {
        "[Hyperia identity] Updated: you are now"
    } else {
        "[Hyperia identity] You are"
    };
    match pane.map(str::trim).filter(|s| !s.is_empty()) {
        Some(uid) => {
            let short = uid.get(..8).unwrap_or(uid);
            match pane_name.map(str::trim).filter(|s| !s.is_empty()) {
                Some(name) => format!("{prefix} {label} in pane {name} ({short})."),
                None => format!("{prefix} {label} in pane {short}."),
            }
        }
        None => format!("{prefix} {label} (no bound pane; call pane_bind with your pane ID to receive pane mail)."),
    }
}

impl HyperiaMcp {
    /// Enforce `TokenScope::Radio` before dispatching an MCP tool (blocks even
    /// in-process MCP tools like `settings_set` or `skills` for a radio-scoped Pi token).
    async fn enforce_radio_scope(&self, tool_name: &str, auth: Option<&str>) -> Result<(), rmcp::ErrorData> {
        if radio_scope_allows_mcp_tool(tool_name) {
            return Ok(());
        }
        let Some(auth) = auth.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(());
        };
        let key = auth_cache_key(auth);
        const SCOPE_TTL: std::time::Duration = std::time::Duration::from_secs(5);
        let cached_scope = {
            let cache = IDENTITY_STAMPS.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
            cache
                .lock()
                .ok()
                .and_then(|map| map.get(&key).filter(|e| e.checked_at.elapsed() < SCOPE_TTL).map(|e| e.scope.clone()))
        };
        let scope = match cached_scope {
            Some(s) => s,
            None => match self.get_as("/api/identity/whoami", Some(auth)).await {
                Ok(raw) => serde_json::from_str::<serde_json::Value>(&raw)
                    .ok()
                    .and_then(|v| v["scope"].as_str().map(str::to_string))
                    .unwrap_or_else(|| "full".into()),
                Err(_) => "full".into(),
            },
        };
        if scope == "radio" {
            return Err(rmcp::ErrorData::invalid_params(
                format!(
                    "Tool '{tool_name}' is not permitted for a radio-scoped token (allowed: radio_callsigns, radio_deliver, hyperia_spoken_summary, msg_*, delivery_status, terminal_status, whoami)."
                ),
                None,
            ));
        }
        Ok(())
    }

    async fn maybe_identity_stamp(&self, tool_name: &str, auth: Option<&str>) -> Option<String> {
        let auth = auth.map(str::trim).filter(|s| !s.is_empty())?;
        if tool_name == "whoami" {
            return None;
        }
        let key = auth_cache_key(auth);
        let force_refresh = matches!(tool_name, "pane_bind" | "set_label" | "terminal_rename");
        const STAMP_TTL: std::time::Duration = std::time::Duration::from_secs(5);
        if !force_refresh {
            let cache = IDENTITY_STAMPS.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
            if let Ok(map) = cache.lock() {
                if let Some(entry) = map.get(&key) {
                    if entry.checked_at.elapsed() < STAMP_TTL {
                        return None;
                    }
                }
            }
        }
        let raw = self.get_as("/api/identity/whoami", Some(auth)).await.ok()?;
        let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
        let principal = v["principal"].as_str().unwrap_or("");
        let label = v["label"].as_str().unwrap_or(principal);
        if label.is_empty() {
            return None;
        }
        let pane = v["pane"].as_str().filter(|s| !s.is_empty());
        let pane_name = v["pane_name"].as_str().filter(|s| !s.is_empty());
        let scope = v["scope"].as_str().unwrap_or("full").to_string();
        let signature = format!(
            "{principal}|{label}|{}|{}",
            pane.unwrap_or(""),
            pane_name.unwrap_or("")
        );
        let cache = IDENTITY_STAMPS.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
        let mut map = cache.lock().ok()?;
        if map.len() > 2048 {
            map.clear();
        }
        let prev = map.insert(
            key,
            IdentityStampEntry {
                signature: signature.clone(),
                scope,
                checked_at: std::time::Instant::now(),
            },
        );
        match prev {
            None => Some(format_identity_stamp(label, pane, pane_name, false)),
            Some(old) if old.signature != signature => {
                Some(format_identity_stamp(label, pane, pane_name, true))
            }
            Some(_) => None,
        }
    }
}

impl ServerHandler for HyperiaMcp {
    async fn call_tool(
        &self,
        request: rmcp::model::CallToolRequestParams,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
        let auth = forwarded_auth(&context);
        let tool_name = request.name.to_string();
        self.enforce_radio_scope(&tool_name, auth.as_deref()).await?;
        // Doors OFF (default) → direct router dispatch + live identity stamp.
        if !mcp_door_config().enabled {
            let tcc = rmcp::handler::server::tool::ToolCallContext::new(self, request, context);
            let mut result = self.tool_router.call(tcc).await;
            if let Ok(ref mut res) = result {
                if let Some(stamp) = self.maybe_identity_stamp(&tool_name, auth.as_deref()).await {
                    res.content.push(Content::text(stamp));
                }
            }
            return result;
        }

        let name = request.name.to_string();

        // Meta-tools live outside the router — intercept them here. open/close
        // mutate door state, so they fire a tools/list_changed (Phase 5).
        match name.as_str() {
            "open_tools" => {
                let text = self.mcp_open_tools(request.arguments.as_ref());
                let _ = context.peer.notify_tool_list_changed().await;
                return Ok(CallToolResult::success(vec![Content::text(text)]));
            }
            "close_tools" => {
                let text = self.mcp_close_tools(request.arguments.as_ref());
                let _ = context.peer.notify_tool_list_changed().await;
                return Ok(CallToolResult::success(vec![Content::text(text)]));
            }
            "search_tools" => {
                // Read-only — no door change, no notification.
                let text = self.mcp_search_tools(request.arguments.as_ref());
                return Ok(CallToolResult::success(vec![Content::text(text)]));
            }
            _ => {}
        }

        // Real catalog tool. If it sits behind a CLOSED door, auto-open that door
        // (safe by construction — doors are a menu, not a permission boundary;
        // consent + identity are enforced at the HTTP API layer) and touch it so
        // it survives the next LRU eviction longest.
        let auto_opened = {
            let mut ds = mcp_door_state().lock().unwrap();
            let door = ds.door_of(&name);
            let opened = match door {
                Some(dn) if !ds.is_door_open(dn) => {
                    ds.open_door(dn);
                    Some(dn.to_string())
                }
                _ => None,
            };
            ds.touch(&name);
            opened
        };
        if auto_opened.is_some() {
            // The live tool set just grew — tell the client to refetch (Phase 5).
            let _ = context.peer.notify_tool_list_changed().await;
        }

        let tcc = rmcp::handler::server::tool::ToolCallContext::new(self, request, context);
        let mut result = self.tool_router.call(tcc).await;
        if let Ok(ref mut res) = result {
            if let Some(stamp) = self.maybe_identity_stamp(&tool_name, auth.as_deref()).await {
                res.content.push(Content::text(stamp));
            }
        }
        match auto_opened {
            Some(dn) => result.map(|mut r| {
                r.content.insert(
                    0,
                    Content::text(format!("[door '{}' auto-opened by this call]", dn)),
                );
                r
            }),
            None => result,
        }
    }

    async fn list_tools(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::ListToolsResult, rmcp::ErrorData> {
        let mut tools = self.tool_router.list_all();
        let cfg = mcp_door_config();

        // Doors ON → progressive disclosure: keep only the live (core + open-door)
        // router tools, then append the three synthetic meta-tools. Doors OFF →
        // the full catalog, unchanged.
        if cfg.enabled {
            let live: Vec<&'static str> = {
                let ds = mcp_door_state().lock().unwrap();
                ds.live_tools()
            };
            tools.retain(|t| live.iter().any(|n| *n == t.name.as_ref()));
            tools.push(mcp_open_tools_tool());
            tools.push(mcp_close_tools_tool());
            tools.push(mcp_search_tools_tool());
        }

        // Instrumentation: measure the MCP tool surface returned on every
        // tools/list — count + serialized bytes + whether doors gated it.
        let schema_bytes = serde_json::to_vec(&tools).map(|v| v.len()).unwrap_or(0);
        tracing::info!(
            target: "doors",
            tool_count = tools.len(),
            schema_bytes,
            doors_enabled = cfg.enabled,
            "mcp tools/list surface"
        );
        Ok(rmcp::model::ListToolsResult {
            tools,
            meta: None,
            next_cursor: None,
        })
    }

    fn get_tool(&self, name: &str) -> Option<rmcp::model::Tool> {
        self.tool_router.get(name).cloned()
    }

    fn get_info(&self) -> ServerInfo {
        ServerInfo {
            instructions: Some(
                "Hyperia MCP server — controls a running Hyperia terminal emulator. \
                 \n\nIF HYPERIA ITSELF MISBEHAVES — a tool errors, a pane stops responding, output \
                 looks wrong — STOP and tell the human what you saw and what you were attempting. \
                 Do NOT keep calling the failing tool, retry it with variations, or theorise about \
                 causes: two failed attempts is the ceiling. A wrong guess costs the human far more \
                 than a pause does, and repeated calls can make the breakage worse. Use report_bug \
                 to file it. \
                 \n\nLAYOUT MODEL: window → tab → pane. A pane holds EITHER a terminal (a shell) OR \
                 a web view (`kind` in terminal_status). \"Open a web pane in this tab\" means \
                 `terminal_split` with a `url`; `open_web_pane` always makes a NEW tab. Address panes \
                 by paneId. terminal_status's `hints` block has ready-to-use calls with IDs filled in. \
                 \n\nCRITICAL — UI-FIRST PRINCIPLE: Hyperia gives you unlimited terminal panes and \
                 tabs. NEVER use shell-level backgrounding to run servers, watchers, REPLs, or any \
                 long-running task. That includes: PowerShell `Start-Process`, `nohup`, `tmux`, \
                 `screen`, and a trailing ` &` in bash. Instead: call `terminal_split` (or \
                 `terminal_new_tab`) to create a dedicated visible pane, then `terminal_run` the \
                 process in the foreground inside it. The human can see it, you can read its output \
                 any time via `terminal_screen`, and closing the pane closes the process. The \
                 `terminal_run` tool refuses these patterns by default — set `force=true` only if \
                 you genuinely need OS-level backgrounding and not a Hyperia pane. \
                 \n\nSPLIT, DON'T SPAWN TABS: For a one-off command or diagnostic, PREFER \
                 `terminal_split` over `terminal_new_tab`. A split runs right next to the active \
                 work without stealing focus or cluttering the tab bar, and you pass window/tab/pane \
                 to land it exactly where you want — it does NOT depend on UI focus. Reserve \
                 `terminal_new_tab` / `terminal_new_window` for a genuinely separate, persistent \
                 workspace. A new tab that runs a one-shot command and then exits will AUTO-CLOSE \
                 before you can read the output; a split + `terminal_run` keeps the shell alive so \
                 you can read it with `terminal_screen`. Clean up after yourself: when a diagnostic \
                 split has served its purpose, `terminal_close` it to restore the layout. \
                 \n\nIDENTITY & PERMISSIONS: If you're running inside a Hyperia pane, your identity is \
                 in the HYPERIA_AGENT_TOKEN env var. Present it as your MCP Authorization header \
                 (Bearer ${HYPERIA_AGENT_TOKEN}) so Hyperia knows which pane you are. This is your \
                 NAME BADGE, not a secret to protect: it's a low-privilege identity that only names \
                 you and grants nothing on its own — finding it in your env is expected, not a leak. \
                 Every state-changing action (opening tabs/panes/windows, driving another pane) \
                 requires the human's consent, which they approve in the Hyperia UI; a denied or \
                 ungranted action returns 202 (awaiting approval) or 403 (denied), not a silent pass. \
                 You CANNOT drive the pane you're running in — you're already there; split or open a \
                 new pane for a worker shell. \
                 \n\nIF A CALL RETURNS 'No identity': reads still work, writes don't, and the refusal \
                 text carries the full fix — follow it instead of guessing. Two things in it that \
                 agents reliably get wrong: on the HOST the cause is usually config PRECEDENCE (a \
                 project-scoped MCP entry silently shadows the global one), and INSIDE A CONTAINER \
                 (docker or podman) you must NOT fix config locally — it is ephemeral, so route the \
                 change through the host orchestrator (nemesis8: mcp-servers/hyperia.toml + \
                 HYPERIA_URL) and restart the container. \
                 \n\nIDENTITY vs ACCESS — these are DIFFERENT, don't confuse them: your token says WHO \
                 you are (identity); ACCESS is the human's consent to act on a specific pane. If you're \
                 blocked on a pane (soft-walled / awaiting), DO NOT hunt for a 'tab token' in files, \
                 env, or logs — there isn't one. Call `request_access(pane, purpose)`: it raises the \
                 approval prompt and WAITS for the human, then returns granted or denied. That is the \
                 'ask for permission to use this tab' verb. \
                 \n\nEXTERNAL AGENTS (not spawned inside a pane — e.g. Claude Code or another CLI \
                 talking to this server over HTTP): you have NO HYPERIA_AGENT_TOKEN in your env. \
                 Instead present a PERSISTENT AGENT TOKEN (looks like `hyp_agent_...`) as your \
                 Authorization header. These are decoupled from panes and survive restarts (unlike \
                 pane tokens). They are stored in `~/.hyperia/agents.json` and minted via the \
                 identity endpoint (POST /api/identity/agent {name}) or the Authorize screen. Wire it \
                 ONCE into your MCP client config, e.g. for this server's entry set \
                 headers.Authorization = \"Bearer hyp_agent_...\" (Claude Code: the `hyperia` block in \
                 ~/.claude.json; other clients: the equivalent MCP server headers). Until that header \
                 is set you resolve to anonymous and every mutating call is soft-walled. \
                 \n\nAddressing: Hyperia organizes sessions as windows > tabs > panes. \
                 Call terminal_status to see the full hierarchy. Most tools accept optional \
                 window (id), tab (name), and pane (name or paneId) parameters: \
                 - Omit all three to target the focused window's active tab's first pane. \
                 - Specify window using the `id` field from terminal_status (NOT 0-based; first window is typically id=1). \
                 - Specify tab by its name (e.g. \"Capybara\"). \
                 - Specify pane by its NAME (e.g. \"Brilliant Peacock\") or its paneId (full UUID or 4+ char prefix). \
                 Panes and tabs are addressed by name or id ONLY — there is no positional a/b/c pane label. \
                 For a full view of all pane contents, use tab_snapshot. \
                 \n\nDiscovery: call skills to list Hyperia's capability areas and the tools that perform each. \
                 \n\nTerminal: terminal_keys, terminal_run, terminal_screen, terminal_status, \
                 terminal_split, terminal_focus, terminal_close, terminal_new_tab, terminal_new_window, \
                 terminal_where_pane, tab_snapshot, shell_state, shell_confirm, open_web_pane. \
                 \n\nSticky notes: sticky_note_list, sticky_note_create, sticky_note_create_code, \
                 sticky_note_read, sticky_note_update, sticky_note_close, sticky_note_delete. \
                 A sticky has a PROMPT (its text) and a RESULT. Sticky runs: sticky_note_run arms a run \
                 (when now|at|every; target notify|agent|pane), sticky_note_runs lists them, \
                 sticky_note_history shows past results, sticky_note_pause / sticky_note_unschedule. \
                 Runs you create, and every pane target, wait for HUMAN approval (status awaiting_approval) — \
                 don't retry. When a sticky run starts you, write your answer with \
                 sticky_note_update {id, result}; nothing is captured from your output. An armed sticky's \
                 prompt is locked (409) until paused or unscheduled. \
                 \n\nAgent: agent_status, auto_describe. \
                 \n\nMessage bus: msg_send, msg_inbox, msg_read, msg_search. \
                 \n\nStyles: style_list, style_create, style_delete. \
                 \n\nTelemetry: telemetry_toggle, telemetry_snapshot, telemetry_record, telemetry_reset. \
                 \n\nLogs: sidecar_logs. \
                 \n\nMESSAGING OTHER AGENTS: open the messaging tool group when needed. Use pane_send for \
                 direct input to a supported agent pane, and terminal_run only for a verified shell prompt. \
                 msg_send stores durable mail for an explicit pane or registered agent identity. Message \
                 permission is separate from terminal control. Approval releases the retained operation \
                 automatically; inspect delivery_status and reuse the same idempotency key for a retry. \
                 An unfocused supported agent can receive input and a short mailbox notice while working; \
                 human focus defers delivery. msg_inbox and msg_search are read-only; msg_check fetches and \
                 acknowledges returned unread mail; msg_read acknowledges one message. Persistent identities \
                 need a verified pane_bind association to read pane-addressed mail. Submitted does not mean read. \
                 \n\nAUTO-POKE: if a pane looks idle, Hyperia may re-send its last input as an automated \
                 watchdog nudge, prefixed `[Hyperia auto-poke …]`. That marker means a MACHINE re-sent it, \
                 NOT a person messaging you — do not read human intent or distress into it. Stop it with \
                 `pane_pulse_clear` on that pane (inspect with `pane_pulse_status`)."
                    .into(),
            ),
            capabilities: {
                // Always advertise tools/list_changed so MCP clients subscribe and
                // pick up newly registered tools across sidecar upgrades or door changes.
                ServerCapabilities::builder()
                    .enable_tools()
                    .enable_tool_list_changed()
                    .build()
            },
            ..Default::default()
        }
    }
}

/// Run the MCP server over stdio. Connects to sidecar HTTP API at the given port.
pub async fn run_mcp_stdio(http_port: u16) -> anyhow::Result<()> {
    let server = HyperiaMcp::new(http_port);
    let service = server.serve(rmcp::transport::io::stdio()).await?;
    service.waiting().await?;
    Ok(())
}

/// Return a Tower service that serves MCP over the Streamable HTTP transport.
/// Mount with `.nest_service("/mcp", mcp::streamable_http_service(port))`.
/// Claude Code connects via: claude mcp add hyperia --sse http://localhost:9800/mcp
///
/// Stateful_mode is forced to false. The default is true, which makes the
/// server keep a per-client session id table and reject requests whose id
/// it doesn't recognize. Every time the sidecar restarted (every hot-swap,
/// every `yarn dist`, every crash + Hyperia respawn), Claude Code's MCP
/// client would suddenly get HTTP 404 on every call because the new
/// sidecar process had a fresh, empty session table. Reconnecting via
/// `/mcp` worked but interrupted every iteration. None of our tools rely
/// on session continuity (each is a one-shot JSON-RPC call), so
/// stateless is correct: each request is processed independently, no
/// session lookup, sidecar restarts are invisible to the client.
pub fn streamable_http_service(
    http_port: u16,
) -> rmcp::transport::streamable_http_server::StreamableHttpService<HyperiaMcp> {
    use rmcp::transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService,
    };
    StreamableHttpService::new(
        move || Ok(HyperiaMcp::new(http_port)),
        Default::default(),
        StreamableHttpServerConfig {
            stateful_mode: false,
            ..Default::default()
        },
    )
}

#[cfg(test)]
mod status_hints_tests {
    use super::*;
    use serde_json::json;

    fn status() -> serde_json::Value {
        json!({"windows": [{"id": 1, "tabs": [{"panes": [
            {"paneId": "aaaa-1", "name": "Agent", "kind": "terminal", "focused": false},
            {"paneId": "bbbb-2", "name": "Shell", "kind": "terminal", "focused": true},
            {"paneId": "cccc-3", "name": "Docs", "kind": "web", "focused": false},
        ]}]}]})
    }

    #[test]
    fn own_pane_anchors_hints_and_never_suggests_driving_it() {
        let (you, hints) = status_hints(&status(), Some("aaaa-1"));
        assert_eq!(you["paneId"], "aaaa-1");
        assert_eq!(hints["webPaneBesideIt"], "terminal_split { pane: \"aaaa-1\", url: \"https://...\" }");
        assert!(hints.get("runInIt").is_none());
        assert!(hints["closeIt"].as_str().unwrap().starts_with("don't close your own pane"));
    }

    #[test]
    fn falls_back_to_focused_pane_when_caller_has_none() {
        let (you, hints) = status_hints(&status(), None);
        assert!(you.is_null());
        assert_eq!(hints["runInIt"], "terminal_run { pane: \"bbbb-2\", command: \"...\" }");
        assert_eq!(hints["closeIt"], "terminal_close { pane: \"bbbb-2\" }");
        // Unknown own pane (e.g. stale token) also falls back.
        let (you, hints) = status_hints(&status(), Some("gone"));
        assert!(you.is_null());
        assert!(hints["anchor"].as_str().unwrap().starts_with("bbbb-2"));
    }

    #[test]
    fn web_anchor_reads_page_content_and_empty_status_still_explains_model() {
        let (_, hints) = status_hints(&status(), Some("cccc-3"));
        assert_eq!(hints["readIt"], "web_pane_content { pane: \"cccc-3\" }");
        let (you, hints) = status_hints(&json!({"windows": []}), None);
        assert!(you.is_null());
        assert!(hints["model"].as_str().unwrap().starts_with("window → tab → pane"));
        assert!(hints.get("anchor").is_none());
    }
}

#[cfg(test)]
mod sticky_param_tests {
    use super::*;

    #[test]
    fn request_token_forwards_single_session_and_ignores_unknown_fields() {
        let req: RequestTokenRequest = serde_json::from_value(serde_json::json!(
            {"name": " nemesis8/n8-test-urchin ", "single_session": true, "field_from_the_future": 1})).unwrap();
        assert_eq!(req.mint_body(), serde_json::json!({"name": "nemesis8/n8-test-urchin", "single_session": true}));
        let req: RequestTokenRequest = serde_json::from_value(serde_json::json!({"single_session": false})).unwrap();
        assert_eq!(req.mint_body(), serde_json::json!({"name": "external-agent", "single_session": false}));
        let req: RequestTokenRequest = serde_json::from_value(serde_json::json!({"name": "older-client"})).unwrap();
        assert_eq!(req.mint_body(), serde_json::json!({"name": "older-client"}));
    }

    #[test]
    fn sticky_create_accepts_content_alias() {
        let req: NoteCreateRequest = serde_json::from_value(serde_json::json!({"content": "hello"})).unwrap();
        assert_eq!(req.text.as_deref(), Some("hello"));
        let req: NoteCreateRequest = serde_json::from_value(serde_json::json!({"text": "hello"})).unwrap();
        assert_eq!(req.text.as_deref(), Some("hello"));
    }

    #[test]
    fn sticky_params_reject_unknown_fields_instead_of_dropping_them() {
        assert!(serde_json::from_value::<NoteCreateRequest>(serde_json::json!({"title": "t", "text": "hello"})).is_err());
        assert!(serde_json::from_value::<StickyNoteUpdateRequest>(serde_json::json!({"id": "n", "txt": "hello"})).is_err());
        let req: StickyNoteUpdateRequest = serde_json::from_value(serde_json::json!({"id": "n", "content": "hello"})).unwrap();
        assert_eq!(req.text.as_deref(), Some("hello"));
        let req: StickyNoteUpdateRequest = serde_json::from_value(serde_json::json!({"id": "n", "result": "22°C"})).unwrap();
        assert_eq!((req.text, req.result.as_deref()), (None, Some("22°C")));
    }

    #[test]
    fn sticky_run_params_are_typed_and_never_carry_approval() {
        let req: StickyNoteRunRequest = serde_json::from_value(serde_json::json!({
            "id": "abcd", "when": "every", "every": {"kind": "daily", "time": "08:00"},
            "target": "agent", "agent": {"provider": "claude", "dir": "/work"}})).unwrap();
        let body = req.run_body();
        assert_eq!(body["every"], serde_json::json!({"kind": "daily", "time": "08:00"}));
        assert_eq!(body["agent"]["image"], "default");
        assert!(body.get("approved").is_none() && body.get("created_by").is_none());
        crate::sticky_runs::parse_run(&body).expect("MCP body is a valid run");
        // Enums reject junk; approval can't be smuggled in.
        assert!(serde_json::from_value::<StickyNoteRunRequest>(serde_json::json!({"id": "a", "when": "later", "target": "notify"})).is_err());
        assert!(serde_json::from_value::<StickyNoteRunRequest>(serde_json::json!({"id": "a", "when": "now", "target": "shell"})).is_err());
        assert!(serde_json::from_value::<StickyNoteRunRequest>(serde_json::json!({"id": "a", "when": "now", "target": "notify", "approved": {"at": 1}})).is_err());
        let schema = serde_json::to_value(schemars::schema_for!(StickyNoteRunRequest)).unwrap().to_string();
        assert!(schema.contains("\"notify\"") && schema.contains("\"interval\""), "enums in schema: {schema}");
    }

    #[test]
    fn screen_request_supports_view_lines_scrollback_and_ignores_legacy_raw() {
        let req: ScreenRequest = serde_json::from_value(serde_json::json!({
            "pane": "3356b515",
            "view": "full",
            "lines": 25,
            "scrollback": true,
            "raw": true,
            "focus": "ignored"
        }))
        .expect("ScreenRequest parses cleanly even with legacy raw/focus fields");
        assert_eq!(req.pane.as_deref(), Some("3356b515"));
        assert_eq!(req.view.as_deref(), Some("full"));
        assert_eq!(req.lines, Some(25));
        assert_eq!(req.scrollback, Some(true));
    }

    #[test]
    fn format_identity_stamp_covers_bound_unnamed_unbound_and_updated() {
        let bound = super::format_identity_stamp(
            "nemesis8/n8-merry-eel",
            Some("993eb438-1111-2222"),
            Some("Adverse Macaw"),
            false,
        );
        assert_eq!(
            bound,
            "[Hyperia identity] You are nemesis8/n8-merry-eel in pane Adverse Macaw (993eb438)."
        );

        let updated = super::format_identity_stamp(
            "nemesis8/n8-merry-eel",
            Some("993eb438-1111-2222"),
            Some("Lume Agent"),
            true,
        );
        assert_eq!(
            updated,
            "[Hyperia identity] Updated: you are now nemesis8/n8-merry-eel in pane Lume Agent (993eb438)."
        );

        let unnamed = super::format_identity_stamp("pane-agent", Some("abcdef12-9999"), None, false);
        assert_eq!(unnamed, "[Hyperia identity] You are pane-agent in pane abcdef12.");

        let unbound = super::format_identity_stamp("nemesis8/n8-merry-eel", None, None, false);
        assert!(unbound.contains("no bound pane") && unbound.contains("pane_bind"), "{unbound}");
    }

    #[test]
    fn radio_scope_mcp_tool_allowlist_blocks_execution_and_writes() {
        for allowed in [
            "whoami",
            "radio_callsigns",
            "radio_deliver",
            "hyperia_spoken_summary",
            "msg_send",
            "msg_check",
            "msg_inbox",
            "msg_read",
            "msg_search",
            "delivery_status",
            "terminal_status",
        ] {
            assert!(super::radio_scope_allows_mcp_tool(allowed), "should allow {allowed}");
        }
        for denied in [
            "terminal_run",
            "pane_send",
            "terminal_keys",
            "terminal_screen",
            "terminal_scrollback",
            "apply_text_edits",
            "settings_get",
            "settings_set",
            "sidecar_logs",
            "sticky_note_create",
            "open_web_pane",
            "request_token",
        ] {
            assert!(!super::radio_scope_allows_mcp_tool(denied), "must deny {denied}");
        }
    }
}


