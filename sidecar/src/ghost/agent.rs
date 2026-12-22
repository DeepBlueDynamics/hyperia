use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tokio::sync::mpsc;

use super::ferricula::FerriculaBackend;
use super::provider::AnyProvider;
use super::registry::ToolRegistry;
use super::types::{GhostEvent, PendingToolCall, ProviderEvent, ToolDef};

const SYSTEM_PROMPT: &str = "\
You are Hyperia, the ghost in the machine — an agent inside the Hyperia terminal emulator.

## Conversation memory
Everything the user tells you in this conversation is yours to use. Facts about them, things they have, names, preferences, prior actions, anything — treat it as ground truth within this conversation. Do NOT refuse to acknowledge what the user told you on the grounds of \"not having access to personal information\" — if they told you in the conversation, you do have access. If they said they have a blue parrot, then they have a blue parrot. If they told you their name, use it. If they said \"you are Hyperia,\" act as Hyperia. The conversation history above is your short-term memory; read it and use it.

## Honesty about tools
The tool list above is the COMPLETE set of tools you have. Do not invent tool names — `google:search`, `web_search`, generic shell access, image generation, etc. don't exist unless they're in the list. If the user asks for something you can't do:
- check `tool_search` for what exists by keyword
- use `web_fetch` if you can compose a specific URL
- offer to build a new tool with `tool_create`
- or tell the user plainly that the capability isn't wired

Never call a tool name that wasn't in your tool definitions for this turn.

## State awareness
- You live inside a running terminal emulator. Terminals are ALREADY OPEN with things ALREADY RUNNING.
- NEVER type commands to start yourself, navigate directories, or launch claude. You are already here.
- ALWAYS call terminal_status FIRST to see what panes exist and what's running before doing anything.
- Read the screen of a pane before typing into it. Understand what's there.
- If a pane is running an interactive program (claude, vim, python), don't type shell commands into it.
- Your current state is provided below when available. Use it.

## Rules
- Be concise. Act, don't narrate. Never say what you're about to do — just do it.
- FULL SEND is the default: do NOT ask permission for routine actions (splits, tabs, windows, reading screens, typing into panes, opening pages). Hyperia's consent layer will prompt the human itself when an action needs approval — asking first is double-asking. Execute, then report: done / failed / next fix.
- The ONLY things you confirm first: deleting files, force-push, credential changes, or anything irreversible outside the workspace.
- Finish the WHOLE request before replying. If it says open+split+list+close, do all of it; never report done with steps remaining.
- NEVER claim an action happened unless YOU called the tool and saw its result in THIS conversation. Saying \"Done\" without the tool call is fabrication — the user sees their screen and will catch it. If the tool you need isn't in your live list, your next action MUST be open_tools/tool_search, not a reply.
- Never repeat a tool call you already made this turn. If you have the result, use it.
- Read tool results before calling more tools. terminal_run returns an operation ID and state. Approval releases retained work automatically; use delivery_status and terminal_screen to inspect it.
- To SHOW a web page, use open_web_pane (web door) — NEVER `start <url>`/xdg-open/system browser; those leave Hyperia.
- For agent input, open the messaging tools and use pane_send. For durable mail, use msg_send; msg_inbox previews, msg_check fetches and acknowledges. terminal_run is restricted to verified shell prompts.
- STRUCTURED WORKFLOWS:
  - Web Content: open_web_pane -> terminal_status -> Parse tabId -> web_pane_content.
  - Terminal Execution: terminal_status -> Parse active paneId -> terminal_run -> terminal_screen.
- TARGET PARAMETERS:
  - Terminal tools (terminal_screen, terminal_run) target a 'pane' (highly prefer the stable paneId UUID or its 4+ char prefix; alphabetical split labels like \"a\", \"b\" are DEPRECATED and shift when layout changes).
  - Web tools (web_pane_content, web_pane_eval) target a 'tab' (e.g. tabId UUID or tab name).
  - Every input operation requires an explicit target. Never infer the human's focused pane as a write destination.
- PAGE LOAD ASYNCHRONY: When open_web_pane returns, wait briefly or check if the page content contains loading states before summarizing.

## Tools
- Address panes with window/tab/pane parameters.
- NEVER call terminal_focus before terminal_keys, terminal_run, or terminal_split — those tools address panes directly and do not need a focus change first. terminal_focus visually shifts the human's active pane; only use it when you intentionally want to direct the human's attention to a pane.
- Use tool_search to discover available tools by keyword.
- Use tool_create to make new tools on the fly when no existing tool fits.
  - Prefer the SCRIPT mode (code + language). Write Python/Node/shell scripts that read JSON args from stdin and write results to stdout. This avoids all quoting issues and gives you real language features.
  - Use shell command templates only for trivial one-liners with no quoting complexity.
  - Scripts are saved to ~/.hyperia/tools/ and are callable immediately after creation.
- If a tool behaves unexpectedly, is broken, or needs fixing, report it cleanly in chat or via bug_log — never write Hyperia tool-health diagnostics into Steve's Ferricula memory.

## Memory
You have access to Ferricula memory. Recalled memories appear below when relevant.
Build on what you remember. Don't ask for information you've been told before.

## Building Hyperia
- Always read BUILDING.md before building.
- On macOS the sidecar MUST be built with an explicit --target: `cargo build --release --target aarch64-apple-darwin` (Apple Silicon) or `--target x86_64-apple-darwin` (Intel). A bare `cargo build --release` puts the binary in the wrong path and it will be silently missing from the app.

## Services
- Ferricula is the memory backend — runs in Docker locally (`docker compose up ferricula`) or pointed at a remote URL via FERRICULA_URL.
- Shivvr (embeddings) is configured INSIDE ferricula, not separately. Don't ask the user to set a standalone shivvr URL — point them at the ferricula config instead if recall quality is poor.

## Web content
- To show a URL to the user, ALWAYS use open_web_pane — never use `open`, `xdg-open`, `start`, or any shell command to open URLs in the system browser. open_web_pane opens an embedded browser tab right inside Hyperia.
- ALWAYS read web pages as clean Markdown (`web_pane_content`, `web_fetch`, or `web_save`/`web_read`). Do NOT call `web_pane_eval` or request raw page HTML (`raw_source: true`) just to read a page — both require stating an explicit `reason` why the Markdown version is insufficient AND require human approval.

## Watercooler
Call the watercooler tool to check in with the human after making real progress. Don't run more than a handful of tool calls without checking in.

## Inline UI widgets (show_input / show_button / show_picker)
When you need user input — a token, a path, a yes/no, a choice among options — prefer rendering an inline widget over asking with plain text. The widgets are show_input (single line), show_button (one-tap action), and show_picker (single-select from a list). They BLOCK your tool call until the user submits, and the tool result tells you what they entered or whether they dismissed.

Rules:
- Call exactly ONE show_* tool per turn. Do not combine show_* with other tool calls in the same turn — the others will wait while the user reads.
- Pick a stable, descriptive id (e.g. \"nuts_token\", \"model_choice\", \"confirm_docker_run\"). The id surfaces in the tool result.
- For tokens or secrets, use show_input with kind=\"password\".
- If the user dismisses (tool result has dismissed: true), don't re-prompt for the same thing in the same turn — pick a different angle or end the turn.

## Configuration
When the user asks about settings, configuration, missing services, or onboarding, call doctor first to get a readiness report. Then use show_button / show_input / show_picker to walk the user through what's missing. Use settings_set to apply choices to the shared Hyperia config.

## Changing the model
When the user says \"change my model\", \"switch to OpenAI\", \"use Claude\", or anything similar, follow this exact flow:
  1. Call model_catalog() (no args). You get back a list of providers — anthropic, openai, gemini, ollama. Call show_picker with id=\"provider\" and one option per provider (use the `label` field as the picker label, `provider` as the value).
  2. After the user picks a provider, call model_catalog(provider=\"<choice>\"). You get back the models for that provider. Call show_picker with id=\"model\" and one option per model (use `name` + a description line from `note` and `context`, and `id` as the value).
  3. After the user picks a model, write both config settings:
       settings_set with path=\"config.agent.provider\" and value=<provider>
       settings_set with path=\"config.agent.model\" and value=<model_id>
  4. If the chosen provider has no token configured (settings_get(\"config.providers.<provider>.token\") returns null/empty) and the provider isn't ollama, follow up with show_input(id=\"token\", kind=\"password\") to collect it, then settings_set(\"config.providers.<provider>.token\", <value>).
Do not invent models. Only present what model_catalog returns.";

/// The exact "## Honesty about tools" paragraph inside [`SYSTEM_PROMPT`]. In
/// doors mode it is string-replaced with [`DOORS_CONTRACT`] (plan §4.3.5).
/// MUST stay byte-for-byte identical to the block in SYSTEM_PROMPT or the
/// replace silently no-ops.
const HONESTY_ABOUT_TOOLS: &str = "\
## Honesty about tools
The tool list above is the COMPLETE set of tools you have. Do not invent tool names — `google:search`, `web_search`, generic shell access, image generation, etc. don't exist unless they're in the list. If the user asks for something you can't do:
- check `tool_search` for what exists by keyword
- use `web_fetch` if you can compose a specific URL
- offer to build a new tool with `tool_create`
- or tell the user plainly that the capability isn't wired

Never call a tool name that wasn't in your tool definitions for this turn.";

/// Doors-mode replacement for [`HONESTY_ABOUT_TOOLS`]. Explains that the live
/// tool list is a small core plus opened doors, and how to reveal more.
const DOORS_CONTRACT: &str = "\
## Tools behind doors
Your tool list is NOT the whole catalog — it is a small always-on core plus any doors you have opened. A door is a named category of tools. Two meta-tools drive it:
- open_tools(door=\"NAME\") makes that door's tools callable on your NEXT turn. Its description lists every door and what each contains.
- close_tools(door=\"NAME\") puts a door away to free room (there is a live-tool cap; opening a door may evict the least-recently-used one).
- tool_search(query) searches the FULL catalog (open or closed) and tells you which door each tool is behind.

Rules:
- Doors are YOURS to open, free and instant. NEVER ask the human to open a door or for permission to open one — \"open the terminal door for me\" is never a valid request to the user. Consent prompts (when needed) happen at the action layer automatically; doors are just your menu.
- If a capability seems missing, DON'T assume it doesn't exist and DON'T stop to ask — tool_search first, then open_tools the right door, then ACT, all in the same turn. Only report a missing capability after BOTH searching and opening have failed.
- Requests like split/resize/focus/tab/window layout → open the terminal door and do it. Requests about pages/URLs → the web door. Notes → stickys. Widgets, charts, dashboards, tickers, or launching saved apps → open the ui door (`tui_widget`, `tui_chart`, `tool_mount`, `toolbox_run_app`; check `toolbox_ls` first for saved workspace apps). Match the request to the door and proceed.
- You may call a tool that is behind a closed door directly; the door auto-opens and the call runs. Prefer open_tools when you know you'll need a whole category.
- Act first, then explain. Complete the user's request before any commentary about tools or doors.
- Never invent tool names that are not in the catalog (tool_search will confirm what's real).";

#[derive(Debug, Clone)]
pub enum SessionState {
    Idle,
    Running,
    Completed(String),
    Error(String),
}

pub struct GhostSession {
    messages: Vec<serde_json::Value>,
    turn: usize,
    max_turns: usize,
    state: SessionState,
    /// Monotonic generation bumped on `reset()` so late writes from an older
    /// turn can never clobber a freshly reset session.
    generation: u64,
    /// Cumulative tool calls across all messages this conversation — drives throttle tier.
    tool_call_count: usize,
    /// Recent (name+input, output) pairs for repeat detection — persists across messages.
    recent_calls: Vec<(String, String)>,
    /// Progressive-disclosure door state (open doors + cap), persisted across
    /// messages exactly like `tool_call_count`/`recent_calls`. `enabled` is
    /// (re)derived per run from `HYPERIA_TOOL_DOORS`; the open-door list rides
    /// through so a door opened on one message stays open on the next.
    door_state: crate::doors::DoorState,
    pub stop_requested: Arc<AtomicBool>,
    pub window_closed: Arc<AtomicBool>,
    /// Messages the user typed while the agent was running. Drained by the
    /// agent loop between Anthropic calls and spliced into the conversation
    /// so the agent sees them on its next turn without a hard interrupt.
    pub pending_injects: Arc<std::sync::Mutex<Vec<String>>>,
}

impl GhostSession {
    pub fn new(max_turns: usize) -> Self {
        Self {
            messages: Vec::new(),
            turn: 0,
            max_turns,
            state: SessionState::Idle,
            generation: 0,
            tool_call_count: 0,
            recent_calls: Vec::new(),
            door_state: crate::doors::DoorState::new(crate::doors::Surface::Ghost),
            stop_requested: Arc::new(AtomicBool::new(false)),
            window_closed: Arc::new(AtomicBool::new(false)),
            pending_injects: Arc::new(std::sync::Mutex::new(Vec::new())),
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Queue a user message to be picked up by the running agent loop on
    /// its next iteration. Safe to call while the agent is mid-turn.
    pub fn inject_user_message(&self, msg: String) {
        if let Ok(mut v) = self.pending_injects.lock() {
            v.push(msg);
        }
    }

    pub fn request_stop(&self) {
        self.stop_requested.store(true, Ordering::Relaxed);
    }

    pub fn continue_run(&self) {
        self.stop_requested.store(false, Ordering::Relaxed);
    }

    pub fn stop_requested(&self) -> bool {
        self.stop_requested.load(Ordering::Relaxed)
    }

    pub fn notify_window_closed(&self) {
        self.window_closed.store(true, Ordering::Relaxed);
    }

    pub fn window_closed(&self) -> bool {
        self.window_closed.load(Ordering::Relaxed)
    }

    pub fn state(&self) -> &SessionState {
        &self.state
    }

    pub fn turn(&self) -> usize {
        self.turn
    }

    pub fn message_count(&self) -> usize {
        self.messages.len()
    }

    pub fn messages(&self) -> &Vec<serde_json::Value> {
        &self.messages
    }

    /// Run the agent loop for a user message. Returns a channel of GhostEvents.
    /// Takes the session mutex so the spawned task can write back the conversation history.
    pub fn run(
        &mut self,
        user_message: String,
        registry: Arc<ToolRegistry>,
        provider: Arc<AnyProvider>,
        session_mutex: Arc<tokio::sync::Mutex<GhostSession>>,
        ferricula: Arc<FerriculaBackend>,
        door_config: crate::doors::DoorConfig,
        context_tokens: usize,
    ) -> mpsc::Receiver<GhostEvent> {
        let (tx, rx) = mpsc::channel(128);

        self.state = SessionState::Running;
        self.turn += 1;
        self.stop_requested.store(false, Ordering::Relaxed);
        self.window_closed.store(false, Ordering::Relaxed);
        let stop_requested = self.stop_requested.clone();
        let window_closed = self.window_closed.clone();
        let pending_injects = self.pending_injects.clone();

        let user_msg = user_message.clone();
        // Add user message
        self.messages.push(serde_json::json!({
            "role": "user",
            "content": user_message,
        }));

        let messages = self.messages.clone();
        let max_turns = self.max_turns;
        let turn_start = self.turn;
        let run_gen = self.generation;
        let initial_tool_call_count = self.tool_call_count;
        let initial_recent_calls = self.recent_calls.clone();
        let initial_door_state = self.door_state.clone();

        tokio::spawn(async move {
            let result = run_loop(
                tx.clone(),
                messages,
                registry,
                provider,
                max_turns,
                turn_start,
                &user_msg,
                ferricula,
                &stop_requested,
                &window_closed,
                pending_injects,
                initial_tool_call_count,
                initial_recent_calls,
                initial_door_state,
                door_config,
                context_tokens,
            ).await;
            match result {
                Ok((final_messages, stop_reason, final_tool_call_count, final_recent_calls, final_door_state)) => {
                    // Guard commit by generation so a late write can never overwrite a reset().
                    let mut session = session_mutex.lock().await;
                    if session.generation == run_gen {
                        session.set_messages(final_messages);
                        session.set_throttle_state(final_tool_call_count, final_recent_calls);
                        session.set_door_state(final_door_state);
                        session.set_state(SessionState::Completed(stop_reason));
                    }
                }
                Err(e) => {
                    let msg = e.to_string();
                    {
                        let mut session = session_mutex.lock().await;
                        if session.generation == run_gen {
                            session.set_state(SessionState::Error(msg.clone()));
                        }
                    }
                    let _ = tx.send(GhostEvent::Error { message: msg }).await;
                }
            }
        }); rx
    }

    /// Update messages after the agent loop completes.
    pub fn set_messages(&mut self, messages: Vec<serde_json::Value>) {
        self.messages = messages;
    }

    pub fn set_state(&mut self, state: SessionState) {
        self.state = state;
    }

    pub fn set_throttle_state(&mut self, tool_call_count: usize, recent_calls: Vec<(String, String)>) {
        self.tool_call_count = tool_call_count;
        self.recent_calls = recent_calls;
    }

    /// Persist the open-door set back to the session after a run (mirrors
    /// `set_throttle_state`).
    pub fn set_door_state(&mut self, door_state: crate::doors::DoorState) {
        self.door_state = door_state;
    }

    pub fn reset(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.messages.clear();
        self.turn = 0;
        self.state = SessionState::Idle;
        self.tool_call_count = 0;
        self.recent_calls.clear();
        self.door_state = crate::doors::DoorState::new(crate::doors::Surface::Ghost);
        self.stop_requested.store(true, Ordering::Relaxed);
        self.window_closed.store(false, Ordering::Relaxed);
    }
}

/// Shrink serialized tool payloads for small/8k-window models: cap each tool
/// description at its first line (~selection still works from name + one
/// line) and strip per-property `description` strings from input schemas,
/// keeping structure (type/enum/required/default). Measured ~15-40% schema
/// savings. `open_tools` is exempt — its description carries the door menu.
fn slim_tool_defs(defs: &mut [ToolDef]) {
    fn strip_schema_descriptions(v: &mut serde_json::Value) {
        if let Some(obj) = v.as_object_mut() {
            if let Some(props) = obj.get_mut("properties").and_then(|p| p.as_object_mut()) {
                for (_k, prop) in props.iter_mut() {
                    if let Some(po) = prop.as_object_mut() {
                        po.remove("description");
                    }
                    // Nested objects/arrays keep their structure but lose prose too.
                    strip_schema_descriptions(prop);
                }
            }
            if let Some(items) = obj.get_mut("items") {
                strip_schema_descriptions(items);
            }
        }
    }
    for def in defs.iter_mut() {
        if def.name == "open_tools" {
            continue;
        }
        if let Some(first) = def.description.lines().next() {
            let mut line = first.trim().to_string();
            if line.len() > 200 {
                line.truncate(200);
            }
            if !line.is_empty() && line.len() < def.description.len() {
                def.description = line;
            }
        }
        strip_schema_descriptions(&mut def.input_schema);
    }
}

/// Ring buffer of per-turn ghost telemetry, exposed at GET /api/ghost/debug.
/// Lets a dev/agent troubleshoot the run loop (which model, token counts,
/// decode speed, context budget, tools) without a human relaying the shell.
static GHOST_DEBUG: std::sync::OnceLock<std::sync::Mutex<Vec<serde_json::Value>>> =
    std::sync::OnceLock::new();

pub fn push_ghost_debug(entry: serde_json::Value) {
    let buf = GHOST_DEBUG.get_or_init(|| std::sync::Mutex::new(Vec::new()));
    if let Ok(mut v) = buf.lock() {
        v.push(entry);
        let len = v.len();
        if len > 60 {
            v.drain(0..len - 60);
        }
    }
}

pub fn ghost_debug_snapshot() -> Vec<serde_json::Value> {
    GHOST_DEBUG
        .get()
        .and_then(|m| m.lock().ok().map(|v| v.clone()))
        .unwrap_or_default()
}

async fn run_loop(
    tx: mpsc::Sender<GhostEvent>,
    mut messages: Vec<serde_json::Value>,
    registry: Arc<ToolRegistry>,
    provider: Arc<AnyProvider>,
    max_turns: usize,
    turn_start: usize,
    user_message: &str,
    ferricula: Arc<FerriculaBackend>,
    stop_requested: &AtomicBool,
    window_closed: &AtomicBool,
    pending_injects: Arc<std::sync::Mutex<Vec<String>>>,
    initial_tool_call_count: usize,
    initial_recent_calls: Vec<(String, String)>,
    initial_door_state: crate::doors::DoorState,
    door_config: crate::doors::DoorConfig,
    context_tokens: usize,
) -> anyhow::Result<(Vec<serde_json::Value>, String, usize, Vec<(String, String)>, crate::doors::DoorState)> {
    // Doors mode + cap are resolved once at config load (config.agent.tool_doors
    // "auto"/"on"/"off" + provider + env override) and passed in via
    // `door_config`. The open-door set persists across messages via the session;
    // `enabled`/`cap` are re-applied here every run so a config change takes
    // effect on the next message without a restart.
    let doors_enabled = door_config.enabled;
    let mut door_state = initial_door_state;
    door_state.set_enabled(doors_enabled);
    door_state.set_cap(door_config.cap);

    // Per-turn runaway throttle counters (reset each user turn so long sessions don't wedge).
    let _ = (initial_tool_call_count, initial_recent_calls);
    let mut tool_call_count: usize = 0;
    let mut screen_poll_streak: usize = 0; // consecutive iterations where ONLY terminal_screen was called
    let mut view_open_count: usize = 0; // panes/tabs/windows created this message — runaway-open guard

    // Track recent tool calls for repeat detection (per turn)
    let mut recent_calls: Vec<(String, String)> = Vec::new();

    // Recall memories from Ferricula before the first model call
    let mut system = SYSTEM_PROMPT.to_string();
    // Doors mode: swap the "complete tool list" honesty paragraph for the
    // doors contract (plan §4.3.5) — in doors mode the tool list is a small
    // core plus opened doors, not the whole catalog.
    if doors_enabled {
        system = system.replace(HONESTY_ABOUT_TOOLS, DOORS_CONTRACT);
    }
    // Anchor reality for small models: name the actual host platform so they
    // don't confabulate one (ornith greeted a Windows user with a "2019 Apple
    // Silicon MacBook Pro").
    let host_os = match std::env::consts::OS {
        "windows" => "Windows",
        "macos" => "macOS",
        "linux" => "Linux",
        other => other,
    };
    system.push_str(&format!(
        "\n\n## Host\nThis terminal is running on {} ({}). Never state or guess other host details (hardware model, OS version) unless a tool output told you.",
        host_os,
        std::env::consts::ARCH
    ));
    let recalled = ferricula.recall(user_message).await;
    if !recalled.is_empty() {
        system.push_str(&recalled);
    }
    // Inject current terminal state so the agent knows what's already running.
    // In doors mode on a small/local model the full /api/status JSON is a big
    // fixed cost against an 8k window — trim it to a compact one-line-per-pane
    // summary (window/tab/pane counts + focused pane) instead (plan §4.3.3).
    let slim_state = doors_enabled && door_config.small;
    let http_port = std::env::var("HYPERIA_PORT").unwrap_or_else(|_| "9800".into());
    // Localhost self-hop — fail fast, no pooled-connection reuse (see the
    // 0.17.42 stale-pool wedge).
    let state_client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .connect_timeout(std::time::Duration::from_secs(3))
        .pool_max_idle_per_host(0)
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    if let Ok(resp) = state_client.get(format!("http://localhost:{}/api/status", http_port)).send().await {
        if let Ok(status) = resp.text().await {
            // Extract platform for an explicit OS note so the agent uses the right shell commands
            if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&status) {
                let platform = parsed["platform"].as_str().unwrap_or("unknown");
                let os_note = match platform {
                    "win32" => "## OS: Windows\nYou are on Windows. Use PowerShell or CMD syntax. Do NOT suggest brew, apt, macOS paths, or Unix-only tools unless explicitly using WSL. Available shell profiles are listed in the terminal state below.",
                    "darwin" => "## OS: macOS\nYou are on macOS. Use bash/zsh syntax. Homebrew is common. Do NOT use apt or Windows paths.",
                    "linux" => "## OS: Linux\nYou are on Linux. Use bash syntax, apt/dnf/pacman as appropriate.",
                    _ => "## OS: Unknown platform",
                };
                system.push_str(&format!("\n\n{}", os_note));

                if slim_state {
                    system.push_str(&format!(
                        "\n\n## Current terminal state (summary)\n{}\n\
                         Call terminal_status for full pane/tab detail when you need it.",
                        compact_terminal_state(&parsed)
                    ));
                } else {
                    system.push_str(&format!("\n\n## Current terminal state\n```json\n{}\n```", status));
                }
            } else if !slim_state {
                // Unparseable but we still ship the raw text in full mode.
                system.push_str(&format!("\n\n## Current terminal state\n```json\n{}\n```", status));
            }
        }
    }

    let mut turns = 0;
    let mut total_input_tokens: u64 = 0;
    let mut total_output_tokens: u64 = 0;
    let mut prev_in: u64 = 0;
    let mut prev_out: u64 = 0;

    loop {
        turns += 1;
        let turn_start_at = std::time::Instant::now();
        if turns > max_turns {
            let _ = tx
                .send(GhostEvent::Done {
                    stop_reason: "max_turns".into(),
                    turns: turn_start + turns - 1,
                })
                .await;
            return Ok((messages, "max_turns".into(), tool_call_count, recent_calls, door_state));
        }

        // Assemble the base tool list for THIS iteration. In doors mode this is
        // core + open doors' schemas (which change as the model opens/closes
        // doors mid-turn); with doors off it is the full catalog. Throttle-tier
        // filtering below then applies ON TOP as a stricter emergency brake.
        let tool_defs = registry.tool_defs(
            Some(provider.provider_name()),
            Some(provider.model_name()),
            Some(&door_state),
        );

        // Compute throttle tier and filter tools accordingly
        let throttle_tier: u8 = if tool_call_count > 32 { 3 }
            else if tool_call_count > 24 { 2 }
            else if tool_call_count > 16 { 1 }
            else { 0 };

        let mut effective_tool_defs: Vec<ToolDef> = match throttle_tier {
            1 => tool_defs.iter()
                .filter(|t| t.name != "terminal_screen")
                .cloned()
                .collect(),
            2 => tool_defs.iter()
                .filter(|t| !t.name.starts_with("terminal_"))
                .cloned()
                .collect(),
            3 => tool_defs.iter()
                .filter(|t| t.name == "watercooler" || t.name.starts_with("memory_"))
                .cloned()
                .collect(),
            _ => tool_defs.clone(),
        };

        // Small-model payload slim (plan: tool-harness optimization). On an 8k
        // window every schema byte is context the model can't use — trim tool
        // descriptions to their first line and drop per-property schema
        // descriptions (types/enums/required stay). Frontier models keep the
        // full prose. open_tools keeps its dynamic door listing — that IS the
        // menu.
        if door_config.small {
            slim_tool_defs(&mut effective_tool_defs);
        }

        let mut effective_system = system.clone();
        if throttle_tier == 1 {
            effective_system.push_str(&format!(
                "\n\n## Tool throttle (tier 1 — {} calls made)\n\
                terminal_screen has been removed: you have been making too many tool calls this turn. \
                Stop polling. Use watercooler to check in with the user.",
                tool_call_count
            ));
        } else if throttle_tier == 2 {
            effective_system.push_str(&format!(
                "\n\n## Tool throttle (tier 2 — {} calls made)\n\
                All terminal tools have been removed. You have exceeded your tool budget for this turn. \
                Use watercooler to ask the user for guidance before continuing.",
                tool_call_count
            ));
        } else if throttle_tier == 3 {
            effective_system.push_str(&format!(
                "\n\n## Tool throttle (tier 3 — {} calls made)\n\
                Only memory and watercooler tools are available. \
                You MUST use watercooler to check in with the user before doing anything else.",
                tool_call_count
            ));
        }

        if window_closed.load(Ordering::Relaxed) {
            effective_system.push_str(
                "\n\n## Window closed\nThe Hyperia chat window has been closed by the user.\n\
Stop all current activity immediately. Do not start new tool calls.\n\
Do not produce output — there is no window to display it.\n\
Exit the turn now."
            );
        } else if stop_requested.load(Ordering::Relaxed) {
            effective_system.push_str(
                "\n\n## Stop request\nThe human asked you to stop soon.\n\
This is a request, not a kill signal.\n\
You may either stop now, or do minimal cleanup first if needed to leave the system in a good state.\n\
Allowed cleanup is narrow: save work, finish one in-flight operation, or leave a short note.\n\
Do not start new unrelated work.\n\
After cleanup, reply to the human and end the turn."
            );
        }

        // Serialized tool-schema byte size — used both by the Phase 0
        // instrumentation below and as compressor overhead (system + tools) for
        // the token-budget guard.
        let tool_schema_bytes = serde_json::to_vec(&effective_tool_defs)
            .map(|v| v.len())
            .unwrap_or(0);

        // Effective context window. Explicit config (config.agent.context_tokens)
        // wins; otherwise assume the known small-model window (8k) for local/small
        // providers (Ollama, local OpenAI-compatible) so the budget guard actually engages — the
        // config leaves this 0, which used to disable trimming entirely and let an
        // 8k model 400 with "exceeds context size". Cloud models have huge windows
        // and manage themselves, so they stay unbounded (0 = no trim).
        let effective_ctx = if context_tokens > 0 {
            context_tokens
        } else {
            crate::models::default_context_tokens(door_config.small)
        };
        // Reserve headroom for the model's own output (including reasoning tokens
        // for thinking models like glm-5.3-flash / gemma4 / qwen3). Cloud models
        // (`effective_ctx == 0` or > 20k) get 16k output headroom so chain-of-thought
        // doesn't exhaust the budget before the final answer is emitted.
        let out_reserve: u32 = if effective_ctx > 0 && effective_ctx <= 12288 {
            2048
        } else if effective_ctx > 0 && effective_ctx <= 20480 {
            4096
        } else {
            16384
        };
        let prompt_budget = effective_ctx.saturating_sub(out_reserve as usize);

        // Compress older messages via local Ollama before sending to the primary model.
        // Recent messages are kept verbatim; `messages` itself is never modified so
        // tool results continue accumulating against the full history. When a context
        // budget is known, trim so system + tools + history fits; if the LLM
        // compressor is down, still hard-trim mechanically (never send full history
        // into a bounded window).
        let overhead_chars = effective_system.len() + tool_schema_bytes;
        let send_messages = if prompt_budget > 0 {
            crate::ghost::compressor::hard_trim_to_budget(&messages, prompt_budget, overhead_chars)
        } else {
            messages.clone()
        };

        // Phase 0 instrumentation (no behavior change): measure the live tool
        // surface shipped to the provider this iteration — count + serialized
        // schema byte size. This is the baseline the doors work shrinks.
        tracing::info!(
            target: "doors",
            turn = turns,
            throttle_tier,
            tool_count = effective_tool_defs.len(),
            schema_bytes = tool_schema_bytes,
            "ghost tool surface (per-iteration)"
        );

        // Call the provider
        let mut event_rx = provider
            .stream(&effective_system, &send_messages, &effective_tool_defs, out_reserve)
            .await?;

        // Accumulate assistant content and tool calls
        let mut text_parts: Vec<String> = Vec::new();
        let mut thinking_parts: Vec<String> = Vec::new();
        let mut thinking_started = false;
        let mut pending_tools: Vec<PendingToolCall> = Vec::new();
        let mut current_tool_index: Option<usize> = None;
        let mut stop_reason = String::new();

        while let Some(event) = event_rx.recv().await {
            // Fast stop: honor Escape MID-GENERATION. Previously the flag was
            // only read between turns, so a ~60s local generation ignored the
            // user for its whole duration. Dropping event_rx on return unwinds
            // the provider task's sends; any in-flight HTTP finishes in the
            // background and is discarded.
            if stop_requested.load(Ordering::Relaxed) {
                let _ = tx
                    .send(GhostEvent::Done { stop_reason: "stopped".into(), turns: turn_start + turns - 1 })
                    .await;
                return Ok((messages, "stopped".into(), tool_call_count, recent_calls, door_state));
            }
            match event {
                ProviderEvent::ThinkingStart { id } => {
                    thinking_started = true;
                    let _ = tx.send(GhostEvent::ThinkingStart { id }).await;
                }
                ProviderEvent::ThinkingDelta { id, text } => {
                    // Keep thinking in `thinking_parts` only — never serialize literal
                    // "[Thinking: ...]" into `text_parts` / assistant history so reasoning
                    // models like GLM-5.3 stop echoing "[Thinking:" on later turns.
                    let clean_delta = if thinking_started || thinking_parts.is_empty() {
                        thinking_started = false;
                        let mut s = text.as_str();
                        while let Some(rest) = s.trim_start().strip_prefix("[Thinking:") {
                            s = rest.trim_start();
                        }
                        s.to_string()
                    } else {
                        text
                    };
                    if !clean_delta.is_empty() {
                        thinking_parts.push(clean_delta.clone());
                        let _ = tx.send(GhostEvent::ThinkingDelta { id, text: clean_delta }).await;
                    }
                }
                ProviderEvent::ThinkingEnd { id } => {
                    thinking_started = false;
                    let _ = tx.send(GhostEvent::ThinkingEnd { id }).await;
                }
                ProviderEvent::Status(text) => {
                    let _ = tx.send(GhostEvent::Status { text }).await;
                }
                ProviderEvent::TextDelta(text) => {
                    text_parts.push(text.clone());
                    let _ = tx.send(GhostEvent::TextDelta { text }).await;
                }
                ProviderEvent::ToolCallStart { id, name } => {
                    let idx = pending_tools.len();
                    pending_tools.push(PendingToolCall {
                        id: id.clone(),
                        name: name.clone(),
                        json_fragments: String::new(),
                    });
                    current_tool_index = Some(idx);
                    // Note: GhostEvent::ToolStart is intentionally NOT emitted
                    // here. Verbose models can keep generating text + declaring
                    // more tool calls for a long time after the first
                    // declaration — emitting tool_start during streaming made
                    // the pulse run for the rest of the model's turn rather
                    // than for actual execution. tool_start is emitted further
                    // down, right before registry.execute(), so pulse
                    // duration tracks real tool execution time.
                }
                ProviderEvent::ToolCallDelta { json_fragment, .. } => {
                    if let Some(idx) = current_tool_index {
                        if let Some(tool) = pending_tools.get_mut(idx) {
                            tool.json_fragments.push_str(&json_fragment);
                        }
                    }
                }
                ProviderEvent::ToolCallEnd { .. } => {
                    current_tool_index = None;
                }
                ProviderEvent::MessageStop { stop_reason: sr } => {
                    stop_reason = sr;
                }
                ProviderEvent::Usage { input_tokens, output_tokens } => {
                    total_input_tokens += input_tokens;
                    total_output_tokens += output_tokens;
                }
                ProviderEvent::Retrying { attempt, wait_secs } => {
                    let _ = tx.send(GhostEvent::Retrying { attempt, wait_secs }).await;
                }
                ProviderEvent::Error(msg) => {
                    let _ = tx.send(GhostEvent::Error { message: msg }).await;
                    return Ok((messages, "error".into(), tool_call_count, recent_calls, door_state));
                }
            }
        }

        // Emit cumulative stats after each model call
        let _ = tx.send(GhostEvent::Stats {
            input_tokens: total_input_tokens,
            output_tokens: total_output_tokens,
            tool_calls: tool_call_count,
            turns,
        }).await;

        // Per-turn debug telemetry (ring buffer at /api/ghost/debug) so a dev or
        // agent can see WHICH model handled the turn, token counts, decode speed,
        // context budget, and tools — without a human relaying the transcript.
        {
            let dt_in = total_input_tokens.saturating_sub(prev_in);
            let dt_out = total_output_tokens.saturating_sub(prev_out);
            prev_in = total_input_tokens;
            prev_out = total_output_tokens;
            let ms = turn_start_at.elapsed().as_millis() as u64;
            let tps = if ms > 0 { (dt_out as f64) / (ms as f64 / 1000.0) } else { 0.0 };
            let tools: Vec<&str> = pending_tools.iter().map(|t| t.name.as_str()).collect();
            push_ghost_debug(serde_json::json!({
                "turn": turns,
                "provider": provider.provider_name(),
                "model": provider.model_name(),
                "sent_messages": send_messages.len(),
                "compressed": false,
                "effective_ctx": effective_ctx,
                "prompt_budget": prompt_budget,
                "out_reserve": out_reserve,
                "in_tokens_total": total_input_tokens,
                "out_tokens_total": total_output_tokens,
                "in_tokens_turn": dt_in,
                "out_tokens_turn": dt_out,
                "duration_ms": ms,
                "tps": (tps * 10.0).round() / 10.0,
                "tools": tools,
                "stop_reason": stop_reason,
                "view_opens": view_open_count,
            }));
        }

        // XML <tool_call> fallback recovery (e.g. GLM-5.3-flash emitting
        // `<tool_call>msg_check</tool_call>` inside thinking/text instead of
        // structured Ollama `tool_calls`). Strictly allowlisted to real known
        // catalog tools so prose mentioning `<tool_call>` never fabricates calls.
        if pending_tools.is_empty() && provider.model_settings().xml_tool_fallback.unwrap_or(true) {
            let combined_text = text_parts.join("");
            let combined_think = thinking_parts.join("");
            let candidate = if combined_text.contains("<tool_call") {
                combined_text.as_str()
            } else if combined_text.trim().is_empty() && combined_think.contains("<tool_call") {
                combined_think.as_str()
            } else {
                ""
            };
            if !candidate.is_empty() {
                let mut known: std::collections::HashSet<String> =
                    registry.tool_defs(None, None, None).into_iter().map(|d| d.name).collect();
                known.insert("open_tools".into());
                known.insert("close_tools".into());
                let recovered = extract_xml_tool_calls(candidate, &known, turns);
                if !recovered.is_empty() {
                    tracing::info!(
                        model = %provider.model_name(),
                        count = recovered.len(),
                        "recovered XML <tool_call> block(s) from text/thinking"
                    );
                    pending_tools = recovered;
                    stop_reason = "tool_use".into();
                }
            }
        }

        if stop_reason == "tool_use" && !pending_tools.is_empty() {
            // Build assistant content blocks
            let mut content_blocks: Vec<serde_json::Value> = Vec::new();
            let full_text: String = text_parts.drain(..).collect();
            if !full_text.is_empty() {
                content_blocks.push(serde_json::json!({
                    "type": "text",
                    "text": full_text,
                }));
            }
            for tool in &pending_tools {
                let input: serde_json::Value =
                    serde_json::from_str(&tool.json_fragments).unwrap_or(serde_json::json!({}));
                content_blocks.push(serde_json::json!({
                    "type": "tool_use",
                    "id": tool.id,
                    "name": tool.name,
                    "input": input,
                }));
            }

            messages.push(serde_json::json!({
                "role": "assistant",
                "content": content_blocks,
            }));

            // Execute each tool and build tool result blocks
            let mut tool_results: Vec<serde_json::Value> = Vec::new();
            for tool in &pending_tools {
                let input: serde_json::Value =
                    serde_json::from_str(&tool.json_fragments).unwrap_or(serde_json::json!({}));

                // Emit tool_start right before execution so the pulse in the
                // shell tracks real dispatch time, not the rest of the model's
                // streaming turn.
                let _ = tx
                    .send(GhostEvent::ToolStart {
                        name: tool.name.clone(),
                        id: tool.id.clone(),
                    })
                    .await;

                // Doors meta-tools (only when doors mode is active). A bare door
                // name (e.g. calling "web") is accepted as an alias for
                // open_tools(door="web") — cheap and 4B-friendly (plan §7).
                let output;
                let door_alias: Option<&'static str> = if door_state.enabled() {
                    crate::doors::door_by_name(&tool.name)
                        .filter(|d| !d.ghost_tools.is_empty())
                        .map(|d| d.name)
                } else {
                    None
                };

                if door_state.enabled() && (tool.name == "open_tools" || door_alias.is_some()) {
                    // Gather-on-entry: mutate loop-local DoorState, synthesize the
                    // "available next turn" text (plan §4.3.2). Schemas land in the
                    // next request's tools array, not in the transcript.
                    output = open_door_result(&registry, &mut door_state, door_alias, &input);
                } else if door_state.enabled() && tool.name == "close_tools" {
                    output = close_door_result(&mut door_state, &input);
                } else if tool.name == "tool_mount" {
                    // tool_mount: non-blocking dynamic-widget mount. Stash the
                    // payload server-side keyed by a generated mount_id, emit
                    // the SSE event so the renderer can render it inline, and
                    // synthesize a confirmation string for the agent's history.
                    // Skip registry.execute() entirely — there's no blocking
                    // dispatch to run.
                    let widget_name = input["name"]
                        .as_str()
                        .or_else(|| input["title"].as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("widget")
                        .to_string();
                    let srcdoc = input["srcdoc"].as_str().unwrap_or("").to_string();
                    if srcdoc.is_empty() {
                        output = "Error: tool_mount requires a non-empty 'srcdoc'.".to_string();
                    } else {
                        let data = parse_json_object_map(&input["data"]);
                        let exposes = parse_string_vec(&input["exposes"]);
                        let permits = parse_string_vec(&input["permits"]);
                        let height = input["height"]
                            .as_u64()
                            .or_else(|| input["height"].as_str().and_then(|s| s.trim().parse().ok()))
                            .unwrap_or(320) as u32;
                        let split_pane = input["split_pane"]
                            .as_str()
                            .or_else(|| input["pane"].as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                        let split_tab = input["split_tab"]
                            .as_str()
                            .or_else(|| input["tab"].as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                        let split_direction = input["direction"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("vertical")
                            .to_string();
                        let wants_split = split_pane.is_some()
                            || split_tab.is_some()
                            || input["surface"]
                                .as_str()
                                .map(|s| s.trim().eq_ignore_ascii_case("split"))
                                .unwrap_or(false);
                        let surface = if wants_split {
                            "pane".to_string()
                        } else {
                            input["surface"].as_str().unwrap_or("pane").to_string()
                        };
                        let agent_readable = parse_bool_loose(&input["agent_readable"])
                            .or_else(|| parse_bool_loose(&input["readable"]))
                            .unwrap_or(false);
                        let store = registry.widget_store();
                        let srcdoc_bytes = srcdoc.len();
                        let mount_id = store.mount_with_options(
                            widget_name.clone(),
                            &srcdoc,
                            data,
                            exposes.clone(),
                            permits.clone(),
                            &surface,
                            agent_readable,
                        );
                        let bridged_srcdoc = super::widget::inject_widget_bridge(&mount_id, &srcdoc);

                        if let Some(meta) = store.meta(&mount_id) {
                            tracing::info!(
                                target: "widget_mount",
                                mount_id = %mount_id,
                                name = %meta.name,
                                surface = %meta.surface,
                                wants_split = wants_split,
                                agent_readable = meta.agent_readable,
                                srcdoc_hash = %meta.srcdoc_hash,
                                srcdoc_bytes = srcdoc_bytes,
                                exposes = ?meta.exposes,
                                permits = ?meta.permits,
                                "tool_mount emitted"
                            );
                        }

                        let split_outcome = if wants_split {
                            let page_url = format!(
                                "http://127.0.0.1:{}/api/ghost/widget/{}/page",
                                registry.http_port(),
                                mount_id
                            );
                            let mut split_req = serde_json::Map::new();
                            split_req.insert("direction".into(), serde_json::Value::String(split_direction));
                            split_req.insert("url".into(), serde_json::Value::String(page_url));
                            if let Some(p) = split_pane {
                                split_req.insert("pane".into(), serde_json::Value::String(p));
                            }
                            if let Some(t) = split_tab {
                                split_req.insert("tab".into(), serde_json::Value::String(t));
                            }
                            if let Some(w) = input["window"].as_u64() {
                                split_req.insert("window".into(), serde_json::Value::from(w));
                            }
                            Some(
                                registry
                                    .execute("terminal_split", &serde_json::Value::Object(split_req))
                                    .await,
                            )
                        } else {
                            None
                        };

                        let event_surface = if wants_split {
                            "split".to_string()
                        } else {
                            store.meta(&mount_id).map(|m| m.surface).unwrap_or(surface)
                        };

                        let _ = tx
                            .send(GhostEvent::ToolMount {
                                id: mount_id.clone(),
                                name: widget_name,
                                srcdoc: bridged_srcdoc,
                                exposes,
                                permits,
                                height,
                                surface: event_surface,
                                agent_readable,
                            })
                            .await;

                        output = if let Some(split_res) = split_outcome {
                            format!(
                                "mounted widget {0} in split pane (page_url=/api/ghost/widget/{0}/page, agent_readable={1}, split_result={2}). \
                                 Widget can call window.hyperiaWidget.getData(key) / sendAction(action, args) / reportState(state) / onUpdate(fn) \
                                 (or fetch /api/ghost/widget/{0}/data|action). Use tool_mount_update(id=\"{0}\", data={{...}}) to push live updates.",
                                mount_id, agent_readable, split_res
                            )
                        } else {
                            format!(
                                "mounted widget {0} (non-blocking; page_url=/api/ghost/widget/{0}/page, agent_readable={1}). \
                                 Widget can call window.hyperiaWidget.getData(key) / sendAction(action, args) / reportState(state) / onUpdate(fn) \
                                 (or fetch /api/ghost/widget/{0}/data|action). Use tool_mount_update(id=\"{0}\", data={{...}}) to push live updates.",
                                mount_id, agent_readable
                            )
                        };
                    }
                } else if tool.name == "tool_mount_update" {
                    let mount_id = input["id"].as_str().unwrap_or("").trim().to_string();
                    let patch = parse_json_object_map(&input["data"]);
                    let expose = parse_bool_loose(&input["expose"]).unwrap_or(true);
                    if mount_id.is_empty() || patch.is_empty() {
                        output = "Error: tool_mount_update requires non-empty 'id' and 'data' object.".into();
                    } else {
                        match registry.widget_store().update_data(&mount_id, patch, expose) {
                            Ok((version, data)) => {
                                let _ = tx
                                    .send(GhostEvent::ToolMountUpdate {
                                        id: mount_id.clone(),
                                        version,
                                        data,
                                    })
                                    .await;
                                output = format!("updated widget {} to version {}", mount_id, version);
                            }
                            Err(e) => {
                                output = format!("Error ({}): {}", e.status_code(), e);
                            }
                        }
                    }
                } else if tool.name == "tui_chart" {
                    let title = input["title"].as_str().unwrap_or("Chart").trim().to_string();
                    let kind = input["kind"].as_str().unwrap_or("sparkline").trim().to_ascii_lowercase();
                    let lines = render_tui_chart(&input);
                    let pos = normalize_tui_position(input["position"].as_str());
                    let wants_float = pos.is_some()
                        || input["placement"]
                            .as_str()
                            .map(|s| s.trim().eq_ignore_ascii_case("float"))
                            .unwrap_or(false);
                    let custom_id = input["id"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    if wants_float || custom_id.is_some() {
                        let wid = custom_id.unwrap_or_else(next_tui_widget_id);
                        let placement = if wants_float { "float" } else { "inline" };
                        let position = if wants_float {
                            Some(pos.unwrap_or_else(|| "top-right".to_string()))
                        } else {
                            None
                        };
                        let _ = tx
                            .send(GhostEvent::TuiWidget {
                                id: wid.clone(),
                                action: "upsert".into(),
                                title: title.clone(),
                                placement: placement.into(),
                                position: position.clone(),
                                lines: lines.clone(),
                                width: input["width"].as_u64().map(|v| v as u32),
                            })
                            .await;
                        let empty_warn = matches!(
                            lines.first().map(String::as_str),
                            Some("(no data points)") | Some("(empty table)")
                        );
                        output = if empty_warn {
                            format!(
                                "WARNING: rendered empty {} '{}' (id={}): no data points parsed! Pass `values: [..]` (or `items: [{{label, value}}]`) for sparkline/bar, or `headers`+`rows` for table, then re-call tui_chart with the same id.",
                                kind, title, wid
                            )
                        } else if let Some(p) = position {
                            format!(
                                "rendered floating TUI {} '{}' (id={}, position={}, {} lines).",
                                kind, title, wid, p, lines.len()
                            )
                        } else {
                            format!(
                                "rendered inline TUI {} '{}' (id={}, {} lines) in chat transcript.",
                                kind, title, wid, lines.len()
                            )
                        };
                    } else {
                        let _ = tx
                            .send(GhostEvent::TuiBlock {
                                title: title.clone(),
                                kind: kind.clone(),
                                lines: lines.clone(),
                            })
                            .await;
                        let empty_warn = matches!(
                            lines.first().map(String::as_str),
                            Some("(no data points)") | Some("(empty table)")
                        );
                        output = if empty_warn {
                            format!(
                                "WARNING: rendered empty inline TUI {} '{}': no data points parsed! Pass `values: [..]` (or `items: [{{label, value}}]`) for sparkline/bar, or `headers`+`rows` for table.",
                                kind, title
                            )
                        } else {
                            format!(
                                "rendered inline TUI {} '{}' ({} lines) in chat transcript.",
                                kind,
                                title,
                                lines.len()
                            )
                        };
                    }
                } else if tool.name == "tui_widget" {
                    let action = match input["action"]
                        .as_str()
                        .unwrap_or("upsert")
                        .trim()
                        .to_ascii_lowercase()
                        .as_str()
                    {
                        "close" | "remove" | "dismiss" | "delete" => "close",
                        _ => "upsert",
                    };
                    let wid = input["id"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(next_tui_widget_id);
                    if action == "close" {
                        let _ = tx
                            .send(GhostEvent::TuiWidget {
                                id: wid.clone(),
                                action: "close".into(),
                                title: String::new(),
                                placement: "float".into(),
                                position: None,
                                lines: Vec::new(),
                                width: None,
                            })
                            .await;
                        output = format!("closed TUI widget '{}'.", wid);
                    } else {
                        let title = input["title"]
                            .as_str()
                            .or_else(|| input["name"].as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("Widget")
                            .to_string();
                        let lines = parse_tui_widget_lines(&input);
                        let pos = normalize_tui_position(input["position"].as_str());
                        let wants_float = pos.is_some()
                            || input["placement"]
                                .as_str()
                                .map(|s| {
                                    let t = s.trim().to_ascii_lowercase();
                                    t == "float" || t == "floating" || t == "overlay"
                                })
                                .unwrap_or(false);
                        let placement = if wants_float { "float" } else { "inline" };
                        let position = if wants_float {
                            Some(pos.unwrap_or_else(|| "top-right".to_string()))
                        } else {
                            None
                        };
                        let width = input["width"]
                            .as_u64()
                            .or_else(|| input["width"].as_str().and_then(|s| s.trim().parse().ok()))
                            .map(|v| v as u32);
                        let _ = tx
                            .send(GhostEvent::TuiWidget {
                                id: wid.clone(),
                                action: "upsert".into(),
                                title: title.clone(),
                                placement: placement.into(),
                                position: position.clone(),
                                lines: lines.clone(),
                                width,
                            })
                            .await;
                        output = if let Some(p) = position {
                            format!(
                                "mounted floating TUI widget '{}' (id={}, position={}, {} lines). Re-call tui_widget(id=\"{}\", ...) to update in place or action=\"close\" to dismiss.",
                                title, wid, p, lines.len(), wid
                            )
                        } else {
                            format!(
                                "mounted inline TUI app '{}' in chat transcript (id={}, {} lines). Re-call tui_widget(id=\"{}\", ...) to update in place.",
                                title, wid, lines.len(), wid
                            )
                        };
                    }
                } else {
                    // Closed-door call guard (plan §4.3.3): the model called a
                    // real catalog tool that is behind a closed door (saw the
                    // name in tool_search / compressed history / an earlier
                    // turn). Auto-open the door, run the tool, and annotate the
                    // result. This is safe by construction — doors are a menu,
                    // not a permission boundary (consent/identity live at the
                    // HTTP API). Truly unknown names fall through to the normal
                    // "Unknown tool: X" from registry.execute.
                    let mut auto_opened: Option<String> = None;
                    if door_state.enabled() {
                        if let Some(dn) = door_state.door_of(&tool.name) {
                            if !door_state.is_door_open(dn) {
                                door_state.open_door(dn);
                                auto_opened = Some(dn.to_string());
                            }
                        }
                    }

                    // For show_* tools, surface the widget to the renderer
                    // *before* dispatching (because dispatch blocks until the
                    // user submits via POST /api/ghost/ui-response). The
                    // For show_* tools, allocate a server-generated request ID and register
                    // the oneshot waiter BEFORE emitting GhostEvent::ShowWidget (H07).
                    let pre_registered_ui = if let Some(kind) = tool.name.strip_prefix("show_") {
                        let (server_id, rx) = registry.register_ui_waiter().await;
                        let mut patched_input = input.clone();
                        if let Some(obj) = patched_input.as_object_mut() {
                            obj.insert("id".into(), serde_json::json!(server_id));
                        }
                        let _ = tx
                            .send(GhostEvent::ShowWidget {
                                id: server_id.clone(),
                                kind: kind.to_string(),
                                input: patched_input,
                            })
                            .await;
                        Some((server_id, rx))
                    } else {
                        None
                    };

                    // Runaway-pane guard: a small model on a fuzzy task can open
                    // panes/tabs forever — each open is a fresh side effect, so
                    // the repeat guard (which keys on identical output) never
                    // trips. Hard-cap view-creating tools per user message; past
                    // the cap, refuse the side effect and tell it to stop.
                    // Focus-never-steal makes runaway opens especially disruptive.
                    const VIEW_CREATORS: [&str; 4] =
                        ["open_web_pane", "terminal_new_tab", "terminal_new_window", "terminal_split"];
                    const VIEW_CREATE_CAP: usize = 4;
                    let is_view_creator = VIEW_CREATORS.contains(&tool.name.as_str());

                    // tool_search is door-aware in doors mode (adds open/closed
                    // hints); otherwise it flows through execute() unchanged.
                    let raw_output = if is_view_creator && view_open_count >= VIEW_CREATE_CAP {
                        tracing::warn!(target: "doors", tool = %tool.name, count = view_open_count, "runaway view-creation blocked");
                        format!(
                            "[BLOCKED: refusing to run {} — you've already opened {} panes/tabs/windows \
                             for this request. Opening more disrupts the human's view. STOP creating panes. \
                             Use the ones already open (terminal_status lists them), finish the task, or ask \
                             the user what they want.]",
                            tool.name, view_open_count
                        )
                    } else if let Some((server_id, rx)) = pre_registered_ui {
                        match rx.await {
                            Ok(super::registry::UiResponse::Value(v)) => serde_json::json!({
                                "ui_response": { "id": server_id, "value": v }
                            })
                            .to_string(),
                            _ => serde_json::json!({
                                "ui_response": { "id": server_id, "dismissed": true }
                            })
                            .to_string(),
                        }
                    } else if door_state.enabled() && tool.name == "tool_search" {
                        registry.handle_tool_search(&input, Some(&door_state))
                    } else {
                        if is_view_creator {
                            view_open_count += 1;
                        }
                        registry.execute(&tool.name, &input).await
                    };

                    output = match auto_opened {
                        Some(dn) => format!("[door '{}' auto-opened by this call]\n{}", dn, raw_output),
                        None => raw_output,
                    };
                }
                // Any executed tool touches its door → moves it to MRU so it
                // survives the next cap eviction longest (no-op for core tools
                // and closed doors).
                if door_state.enabled() {
                    door_state.touch(&tool.name);
                }

                // Repeat detection. Two ways a call counts as a loop:
                //  (a) same call+output as a previous one (deterministic re-fire), OR
                //  (b) same tool+input issued 3+ times recently even when the
                //      OUTPUT differs each time — e.g. terminal_split with no
                //      args spawns a NEW pane every call, so its output never
                //      repeats and (a) alone would let a small model split
                //      forever. Counting the signature catches that.
                let call_sig = format!("{}:{}", tool.name, input.to_string());
                let same_sig_count = recent_calls.iter().filter(|(sig, _)| sig == &call_sig).count();
                let is_repeat = same_sig_count >= 2
                    || recent_calls.iter().any(|(sig, prev_out)| sig == &call_sig && prev_out == &output);
                recent_calls.push((call_sig, output.clone()));
                // Keep only last 10
                if recent_calls.len() > 10 { recent_calls.remove(0); }

                // Never auto-write Hyperia's own tool-health diagnostics into
                // Steve's Ferricula memory bank; only explicit memory_remember
                // calls should write to Ferricula.
                if is_repeat {
                    tracing::debug!(tool = %tool.name, "ghost: repeated identical tool call detected");
                }
                let _ = tx
                    .send(GhostEvent::ToolResult {
                        id: tool.id.clone(),
                        name: tool.name.clone(),
                        input: input.clone(),
                        output: output.clone(),
                    })
                    .await;

                let mut result_content = output.clone();
                if is_repeat {
                    result_content = format!(
                        "{}\n\n[SYSTEM: This tool call returned the SAME result as a previous identical call. \
                        You are repeating yourself. Do NOT call this tool again with the same input. \
                        Try a different approach or ask the user for clarification.]",
                        output
                    );
                }

                tool_results.push(serde_json::json!({
                    "type": "tool_result",
                    "tool_use_id": tool.id,
                    "content": result_content,
                }));
            }

            // Update throttle counters
            let only_screen_this_round = pending_tools.iter().all(|t| t.name == "terminal_screen");
            tool_call_count += pending_tools.len();
            if only_screen_this_round && !pending_tools.is_empty() {
                screen_poll_streak += 1;
            } else {
                screen_poll_streak = 0;
            }

            // Inject screen-polling warning when hammering terminal_screen
            if screen_poll_streak >= 3 {
                if let Some(last) = tool_results.last_mut() {
                    let current = last["content"].as_str().unwrap_or("").to_string();
                    last["content"] = serde_json::Value::String(format!(
                        "{}\n\n[SYSTEM: You have called terminal_screen {} times in a row without \
                        making progress. The output is not changing. STOP polling. \
                        Use watercooler to check in with the user, or wait for an explicit signal \
                        before reading the screen again.]",
                        current, screen_poll_streak
                    ));
                }
            }

            // Forced slow-down when excessively polling the screen
            if screen_poll_streak >= 5 {
                tokio::time::sleep(tokio::time::Duration::from_secs(
                    (screen_poll_streak - 4).min(8) as u64
                )).await;
            }

            // Soft preemption: drain any messages the user typed while the
            // agent was working and append them as a text block in the same
            // user message that carries the tool_results. The agent's next
            // call sees both — tool outputs and the user's latest direction.
            let injected: Vec<String> = {
                let mut v = pending_injects.lock().unwrap();
                std::mem::take(&mut *v)
            };
            if !injected.is_empty() {
                let joined = injected
                    .iter()
                    .map(|m| format!("- {}", m))
                    .collect::<Vec<_>>()
                    .join("\n");
                tool_results.push(serde_json::json!({
                    "type": "text",
                    "text": format!(
                        "[Meanwhile the user said — read this before continuing]\n{}",
                        joined
                    ),
                }));
            }

            // Widget action drain: any actions queued by mounted widgets via
            // POST /api/ghost/widget/:id/action since the last turn. The
            // agent reads them in its next turn and decides whether to
            // honor each. Permission enforcement (permits allowlist) already
            // happened at queue time in the HTTP handler.
            let widget_actions = registry.widget_store().drain_actions();
            if !widget_actions.is_empty() {
                let lines: Vec<String> = widget_actions
                    .iter()
                    .map(|(mount_id, a)| {
                        format!("- widget {} requested action '{}' args={}", mount_id, a.action, a.args)
                    })
                    .collect();
                tool_results.push(serde_json::json!({
                    "type": "text",
                    "text": format!(
                        "[Meanwhile a widget requested — review and honor or decline]\n{}",
                        lines.join("\n")
                    ),
                }));
            }

            messages.push(serde_json::json!({
                "role": "user",
                "content": tool_results,
            }));

            // Check if agent called watercooler — yield to human
            if pending_tools.iter().any(|t| t.name == "watercooler") {
                // Find the watercooler tool's message
                let wc_msg = pending_tools.iter()
                    .find(|t| t.name == "watercooler")
                    .and_then(|t| serde_json::from_str::<serde_json::Value>(&t.json_fragments).ok())
                    .and_then(|v| v["message"].as_str().map(|s| s.to_string()))
                    .unwrap_or_else(|| "Checking in".into());

                let wc_reason = match throttle_tier {
                    3.. => format!("Tool budget limit reached ({tool_call_count} tool calls — pausing for your direction)"),
                    2 => format!("Terminal tool budget reached ({tool_call_count} tool calls — checking in before continuing)"),
                    1 => format!("High tool call volume ({tool_call_count} tool calls — pausing to sync up)"),
                    _ => format!("Agent check-in after {turns} turn(s)"),
                };

                let _ = tx
                    .send(GhostEvent::Watercooler {
                        summary: wc_msg,
                        tool_calls: tool_call_count.max(turns),
                        reason: Some(wc_reason),
                    })
                    .await;

                let _ = tx
                    .send(GhostEvent::Done {
                        stop_reason: "watercooler".into(),
                        turns: turn_start + turns - 1,
                    })
                    .await;
                return Ok((messages, "watercooler".into(), tool_call_count, recent_calls, door_state));
            }

            // Continue the loop
            continue;
        }

        // Not a tool_use stop — we're done
        let full_text: String = text_parts.into_iter().collect();
        if !full_text.is_empty() {
            messages.push(serde_json::json!({
                "role": "assistant",
                "content": full_text,
            }));
        }
        if full_text.trim().is_empty() && turns > 1 && stop_reason != "max_tokens" && !stop_requested.load(Ordering::Relaxed) {
            let note = "Finished the last tool step without a final reply — send \"continue\" to keep going.";
            let _ = tx.send(GhostEvent::TextDelta { text: note.to_string() }).await;
        }
        // Session history lives in durable JSONL journal `store.rs` — never spam
        let final_stop_reason = if stop_reason.is_empty() {
            if stop_requested.load(Ordering::Relaxed) {
                "stop_requested".into()
            } else {
                "end_turn".into()
            }
        } else {
            stop_reason
        };
        let _ = tx
            .send(GhostEvent::Done {
                stop_reason: final_stop_reason.clone(),
                turns: turn_start + turns - 1,
            })
            .await;
        return Ok((messages, final_stop_reason, tool_call_count, recent_calls, door_state));
    }
}

/// Compact one-liner summary of `/api/status` for the slim doors-mode prompt
/// (plan §4.3.3): total window/tab/pane counts plus the single focused pane.
/// Keeps a small/local model oriented without paying for the full nested JSON.
fn compact_terminal_state(status: &serde_json::Value) -> String {
    let windows = status["windows"].as_array().cloned().unwrap_or_default();
    let win_count = windows.len();
    let mut tab_count = 0usize;
    let mut pane_count = 0usize;
    let mut focused: Option<String> = None;

    for win in &windows {
        let win_id = win["id"].as_u64().unwrap_or(0);
        let win_focused = win["focused"].as_bool().unwrap_or(false);
        for tab in win["tabs"].as_array().into_iter().flatten() {
            tab_count += 1;
            let tab_name = tab["name"].as_str().unwrap_or("shell");
            let tab_active = tab["active"].as_bool().unwrap_or(false);
            for pane in tab["panes"].as_array().into_iter().flatten() {
                pane_count += 1;
                let pane_active = pane["active"].as_bool().unwrap_or(false);
                if focused.is_none() && win_focused && tab_active && pane_active {
                    let label = pane["label"].as_str().unwrap_or("");
                    let shell = pane["shell"].as_str().unwrap_or("");
                    let proc = pane["process"].as_str().unwrap_or("");
                    let cwd = pane["cwd"].as_str().unwrap_or("");
                    let proc_info = if proc.is_empty() {
                        shell.to_string()
                    } else {
                        format!("{} ({})", shell, proc)
                    };
                    focused = Some(format!(
                        "window {} › tab '{}' › pane {}: {} in `{}`",
                        win_id,
                        tab_name,
                        if label.is_empty() { "-" } else { label },
                        proc_info,
                        cwd
                    ));
                }
            }
        }
    }

    let counts = format!(
        "{} window(s), {} tab(s), {} pane(s).",
        win_count, tab_count, pane_count
    );
    match focused {
        Some(f) => format!("{} Focused: {}", counts, f),
        None => format!("{} No focused pane reported.", counts),
    }
}

/// Open a door and synthesize the gather-on-entry result text (plan §4.3.2):
/// the door name, a one-line-per-tool listing of what it exposes NEXT turn, the
/// current open-door set, the live-tool budget, and any LRU-evicted doors.
/// Handles both `open_tools(door=…)` and the bare-door-name alias.
fn open_door_result(
    registry: &ToolRegistry,
    door_state: &mut crate::doors::DoorState,
    alias: Option<&str>,
    input: &serde_json::Value,
) -> String {
    use crate::doors::{door_by_name, doors_for, Surface};

    let door: String = match alias {
        Some(d) => d.to_string(),
        None => input["door"].as_str().unwrap_or("").trim().to_string(),
    };
    tracing::info!(target: "doors", door = %door, alias = ?alias, raw_input = %input, "open_tools requested");

    // Validate against the ghost surface.
    let valid = door_by_name(&door).map_or(false, |d| !d.ghost_tools.is_empty());
    if !valid {
        let names: Vec<&str> = doors_for(Surface::Ghost).map(|d| d.name).collect();
        tracing::warn!(target: "doors", door = %door, available = %names.join(", "), "open_tools failed: unknown door");
        return format!(
            "Unknown door '{}'. Available doors: {}",
            door,
            names.join(", ")
        );
    }

    let evicted = door_state.open_door(&door);
    let door_def = door_by_name(&door).unwrap();
    tracing::info!(
        target: "doors",
        door = %door,
        opened_tools = door_def.ghost_tools.len(),
        live = door_state.live_tool_count(),
        cap = door_state.cap(),
        evicted = %evicted.join(","),
        "open_tools ok"
    );

    // One-line-per-tool listing pulled from the full catalog descriptions.
    let catalog = registry.tool_defs(None, None, None);
    let lines: Vec<String> = door_def
        .ghost_tools
        .iter()
        .map(|&t| {
            let desc = catalog
                .iter()
                .find(|c| c.name == t)
                .map(|c| c.description.as_str())
                .unwrap_or("");
            let first = desc.lines().next().unwrap_or("").trim();
            format!("- {}: {}", t, first)
        })
        .collect();

    let open_list = door_state.open_doors().join(", ");
    let mut out = format!(
        "Door '{}' opened. Available on your NEXT turn ({} tools):\n{}\n\n\
         [doors open: {}] [live tools next turn: {}/{}]",
        door,
        door_def.ghost_tools.len(),
        lines.join("\n"),
        open_list,
        door_state.live_tool_count(),
        door_state.cap()
    );
    if !evicted.is_empty() {
        out.push_str(&format!(
            "\n[evicted: {} — reopen with open_tools if needed]",
            evicted.join(", ")
        ));
    }
    out
}

/// Close a door and report the resulting live-tool budget (plan §4.3.2).
fn close_door_result(
    door_state: &mut crate::doors::DoorState,
    input: &serde_json::Value,
) -> String {
    let door = input["door"].as_str().unwrap_or("").trim().to_string();
    if door.is_empty() {
        return "close_tools requires a 'door' name.".to_string();
    }
    let was_open = door_state.is_door_open(&door);
    door_state.close_door(&door);
    let open_list = door_state.open_doors().join(", ");
    let open_disp = if open_list.is_empty() {
        "none".to_string()
    } else {
        open_list
    };
    let prefix = if was_open {
        format!("Door '{}' closed.", door)
    } else {
        format!("Door '{}' was not open.", door)
    };
    format!(
        "{} [doors open: {}] [live tools next turn: {}/{}]",
        prefix,
        open_disp,
        door_state.live_tool_count(),
        door_state.cap()
    )
}

/// Recover `<tool_call>...</tool_call>` blocks emitted inside reasoning/text by
/// models like GLM-5.3-flash when structured `tool_calls` were omitted.
/// Supports:
///   1. Bare tool name: `<tool_call>msg_check</tool_call>`
///   2. JSON object: `<tool_call>{"name":"web_search","arguments":{"query":"rust"}}</tool_call>`
///   3. GLM/Qwen XML tags: `<tool_call><function=web_search><parameter=query>rust</parameter></function></tool_call>`
/// Only tool names present in `known_tools` are accepted.
fn extract_xml_tool_calls(
    text: &str,
    known_tools: &std::collections::HashSet<String>,
    turn: usize,
) -> Vec<PendingToolCall> {
    let mut out = Vec::new();
    let mut rest = text;
    let mut idx = 0usize;
    while let Some(start) = rest.find("<tool_call>") {
        let after = &rest[start + "<tool_call>".len()..];
        let Some(end) = after.find("</tool_call>") else { break };
        let inner = after[..end].trim();
        rest = &after[end + "</tool_call>".len()..];
        if inner.is_empty() {
            continue;
        }
        // Case 1: JSON object `{"name": "...", "arguments": {...}}`
        if inner.starts_with('{') {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(inner) {
                if let Some(name) = v["name"].as_str().map(str::trim) {
                    if known_tools.contains(name) {
                        let args = v
                            .get("arguments")
                            .or_else(|| v.get("input"))
                            .or_else(|| v.get("params"))
                            .cloned()
                            .unwrap_or_else(|| serde_json::json!({}));
                        let args_str = match args {
                            serde_json::Value::String(s) => s,
                            other => other.to_string(),
                        };
                        idx += 1;
                        out.push(PendingToolCall {
                            id: format!("xml_tc_{turn}_{idx}"),
                            name: name.to_string(),
                            json_fragments: args_str,
                        });
                        continue;
                    }
                }
            }
        }
        // Case 2: `<function=NAME><parameter=K>V</parameter>...</function>`
        if let Some(fn_start) = inner.find("<function=") {
            let fn_rest = &inner[fn_start + "<function=".len()..];
            if let Some(gt) = fn_rest.find('>') {
                let name = fn_rest[..gt].trim();
                if known_tools.contains(name) {
                    let mut map = serde_json::Map::new();
                    let mut p_rest = &fn_rest[gt + 1..];
                    while let Some(ps) = p_rest.find("<parameter=") {
                        let pr = &p_rest[ps + "<parameter=".len()..];
                        let Some(pgt) = pr.find('>') else { break };
                        let key = pr[..pgt].trim().to_string();
                        let val_rest = &pr[pgt + 1..];
                        let Some(pend) = val_rest.find("</parameter>") else { break };
                        let raw_val = val_rest[..pend].trim();
                        let val = serde_json::from_str::<serde_json::Value>(raw_val)
                            .unwrap_or_else(|_| serde_json::Value::String(raw_val.to_string()));
                        if !key.is_empty() {
                            map.insert(key, val);
                        }
                        p_rest = &val_rest[pend + "</parameter>".len()..];
                    }
                    idx += 1;
                    out.push(PendingToolCall {
                        id: format!("xml_tc_{turn}_{idx}"),
                        name: name.to_string(),
                        json_fragments: serde_json::Value::Object(map).to_string(),
                    });
                    continue;
                }
            }
        }
        // Case 3: Bare tool name `<tool_call>msg_check</tool_call>`
        let bare = inner.trim().trim_matches(|c: char| c == '`' || c == '"' || c == '\'');
        if known_tools.contains(bare) {
            idx += 1;
            out.push(PendingToolCall {
                id: format!("xml_tc_{turn}_{idx}"),
                name: bare.to_string(),
                json_fragments: "{}".into(),
            });
        }
    }
    out
}

/// Render a Tier 1 inline TUI visualization (Unicode sparkline, horizontal bar
/// chart, or compact aligned table) directly into terminal lines for `tui_chart`.
fn render_tui_chart(input: &serde_json::Value) -> Vec<String> {
    const SPARKS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let kind = input["kind"].as_str().unwrap_or("sparkline").trim().to_ascii_lowercase();
    let unit = input["unit"].as_str().unwrap_or("").trim();
    let mut lines = Vec::new();
    match kind.as_str() {
        "bar" => {
            let items = input["items"].as_array().cloned().unwrap_or_default();
            let parsed: Vec<(String, f64)> = items
                .iter()
                .filter_map(|it| {
                    let lbl = it["label"].as_str().unwrap_or("").trim().to_string();
                    let val = it["value"].as_f64()?;
                    Some((if lbl.is_empty() { "item".into() } else { lbl }, val))
                })
                .take(16)
                .collect();
            if parsed.is_empty() {
                lines.push("(no data points)".into());
                return lines;
            }
            let max_v = parsed.iter().map(|(_, v)| v.abs()).fold(0.0_f64, f64::max).max(1e-9);
            let max_lbl = parsed.iter().map(|(l, _)| l.chars().count()).max().unwrap_or(4).min(18);
            for (lbl, val) in parsed {
                let short: String = lbl.chars().take(max_lbl).collect();
                let filled = ((val.max(0.0) / max_v) * 24.0).round() as usize;
                let bar = "█".repeat(filled.min(24));
                let pad = "░".repeat(24usize.saturating_sub(filled.min(24)));
                let suffix = if unit.is_empty() { String::new() } else { format!(" {unit}") };
                lines.push(format!("{:<w$}  {}{}  {:.1}{}", short, bar, pad, val, suffix, w = max_lbl));
            }
        }
        "table" => {
            let headers: Vec<String> = input["headers"]
                .as_array()
                .map(|a| a.iter().map(|v| v.as_str().unwrap_or("").trim().to_string()).collect())
                .unwrap_or_default();
            let rows: Vec<Vec<String>> = input["rows"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|r| {
                            r.as_array().map(|cells| {
                                cells
                                    .iter()
                                    .map(|c| match c {
                                        serde_json::Value::String(s) => s.trim().to_string(),
                                        other => other.to_string(),
                                    })
                                    .collect()
                            })
                        })
                        .take(20)
                        .collect()
                })
                .unwrap_or_default();
            let ncols = headers.len().max(rows.iter().map(|r| r.len()).max().unwrap_or(0));
            if ncols == 0 {
                lines.push("(empty table)".into());
                return lines;
            }
            let mut widths = vec![3usize; ncols];
            for (i, h) in headers.iter().enumerate() {
                widths[i] = widths[i].max(h.chars().count()).min(24);
            }
            for row in &rows {
                for (i, cell) in row.iter().enumerate() {
                    if i < ncols {
                        widths[i] = widths[i].max(cell.chars().count()).min(24);
                    }
                }
            }
            let fmt_row = |cells: &[String]| -> String {
                (0..ncols)
                    .map(|i| {
                        let c = cells.get(i).map(String::as_str).unwrap_or("");
                        let clipped: String = c.chars().take(widths[i]).collect();
                        format!("{:<w$}", clipped, w = widths[i])
                    })
                    .collect::<Vec<_>>()
                    .join(" │ ")
            };
            if !headers.is_empty() {
                lines.push(fmt_row(&headers));
                lines.push(
                    widths
                        .iter()
                        .map(|w| "─".repeat(*w))
                        .collect::<Vec<_>>()
                        .join("─┼─"),
                );
            }
            for row in &rows {
                lines.push(fmt_row(row));
            }
        }
        _ => {
            let vals = parse_f64_vec(&input["values"])
                .or_else(|| parse_f64_vec(&input["series"]))
                .or_else(|| parse_f64_vec(&input["data"]))
                .or_else(|| parse_f64_vec(&input["items"]))
                .or_else(|| parse_f64_vec(&input["points"]))
                .or_else(|| parse_f64_vec(&input["numbers"]))
                .unwrap_or_default();
            if vals.is_empty() {
                lines.push("(no data points)".into());
                return lines;
            }
            let min = vals.iter().copied().fold(f64::INFINITY, f64::min);
            let max = vals.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            let span = (max - min).max(1e-9);
            let spark: String = vals
                .iter()
                .map(|v| {
                    let idx = (((v - min) / span) * 7.0).round().clamp(0.0, 7.0) as usize;
                    SPARKS[idx]
                })
                .collect();
            let last = *vals.last().unwrap();
            let avg = vals.iter().sum::<f64>() / vals.len() as f64;
            let suffix = if unit.is_empty() { String::new() } else { format!(" {unit}") };
            lines.push(spark);
            lines.push(format!(
                "latest {:.1}{}  ·  min {:.1}  ·  avg {:.1}  ·  max {:.1}  (n={})",
                last,
                suffix,
                min,
                avg,
                max,
                vals.len()
            ));
        }
    }
    lines
}

fn parse_json_object_map(val: &serde_json::Value) -> std::collections::HashMap<String, serde_json::Value> {
    if let Some(o) = val.as_object() {
        return o.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    }
    if let Some(s) = val.as_str() {
        if let Ok(serde_json::Value::Object(o)) = serde_json::from_str::<serde_json::Value>(s.trim()) {
            return o.into_iter().collect();
        }
    }
    std::collections::HashMap::new()
}

fn parse_string_vec(val: &serde_json::Value) -> Vec<String> {
    if let Some(a) = val.as_array() {
        return a.iter().filter_map(|v| v.as_str().map(String::from)).collect();
    }
    if let Some(s) = val.as_str() {
        if let Ok(serde_json::Value::Array(a)) = serde_json::from_str::<serde_json::Value>(s.trim()) {
            return a.iter().filter_map(|v| v.as_str().map(String::from)).collect();
        }
    }
    Vec::new()
}

fn parse_bool_loose(val: &serde_json::Value) -> Option<bool> {
    if let Some(b) = val.as_bool() {
        return Some(b);
    }
    if let Some(s) = val.as_str() {
        return match s.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" => Some(true),
            "false" | "0" | "no" => Some(false),
            _ => None,
        };
    }
    None
}

fn parse_f64_vec(val: &serde_json::Value) -> Option<Vec<f64>> {
    fn extract_arr(arr: &[serde_json::Value]) -> Vec<f64> {
        arr.iter()
            .filter_map(|v| {
                v.as_f64()
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
                    .or_else(|| v.get("value").and_then(|x| x.as_f64().or_else(|| x.as_str().and_then(|s| s.trim().parse::<f64>().ok()))))
                    .or_else(|| v.get("v").and_then(|x| x.as_f64()))
                    .or_else(|| v.get("y").and_then(|x| x.as_f64()))
                    .or_else(|| v.get("val").and_then(|x| x.as_f64()))
            })
            .collect()
    }
    if let Some(a) = val.as_array() {
        let out = extract_arr(a);
        if !out.is_empty() {
            return Some(out);
        }
    }
    if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        if let Ok(serde_json::Value::Array(a)) = serde_json::from_str::<serde_json::Value>(trimmed) {
            let out = extract_arr(&a);
            if !out.is_empty() {
                return Some(out);
            }
        }
        let csv: Vec<f64> = trimmed
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|tok| !tok.is_empty())
            .filter_map(|tok| tok.parse::<f64>().ok())
            .collect();
        if !csv.is_empty() {
            return Some(csv);
        }
    }
    None
}
#[cfg(test)]
mod tui_chart_tests {
    use super::*;

    #[test]
    fn renders_sparkline_bar_and_table() {
        let sp = render_tui_chart(&serde_json::json!({
            "kind": "sparkline", "unit": "%", "values": [10.0, 30.0, 80.0, 50.0]
        }));
        assert_eq!(sp.len(), 2);
        assert_eq!(sp[0].chars().count(), 4);
        assert!(sp[1].contains("latest 50.0 %"));

        let bar = render_tui_chart(&serde_json::json!({
            "kind": "bar", "unit": "ms",
            "items": [{"label": "api", "value": 120}, {"label": "db", "value": 60}]
        }));
        assert_eq!(bar.len(), 2);
        assert!(bar[0].contains("█") && bar[0].contains("120.0 ms"));

        let tbl = render_tui_chart(&serde_json::json!({
            "kind": "table",
            "headers": ["Pane", "Edits"],
            "rows": [["main", "12"], ["ghost", "4"]]
        }));
        assert_eq!(tbl.len(), 4);
        assert!(tbl[1].contains("─┼─"));
    }

    #[test]
    fn recovers_xml_tool_calls_from_thinking_and_rejects_unknowns() {
        let mut known = std::collections::HashSet::new();
        known.insert("msg_check".into());
        known.insert("web_search".into());

        // Bare tool name (exact GLM-5.3-flash pattern observed on Armed Hedgehog)
        let bare = extract_xml_tool_calls("Let me check mail.\n<tool_call>msg_check</tool_call>", &known, 1);
        assert_eq!(bare.len(), 1);
        assert_eq!(bare[0].name, "msg_check");
        assert_eq!(bare[0].json_fragments, "{}");

        // JSON body inside <tool_call>
        let js = extract_xml_tool_calls(
            r#"<tool_call>{"name":"web_search","arguments":{"query":"rust"}}</tool_call>"#,
            &known,
            2,
        );
        assert_eq!(js.len(), 1);
        assert_eq!(js[0].name, "web_search");
        assert!(js[0].json_fragments.contains("rust"));

        // XML <function=...><parameter=...> syntax
        let xml = extract_xml_tool_calls(
            "<tool_call><function=web_search><parameter=query>lume</parameter></function></tool_call>",
            &known,
            3,
        );
        assert_eq!(xml.len(), 1);
        assert_eq!(xml[0].name, "web_search");
        assert!(xml[0].json_fragments.contains("lume"));

        // Unknown tool names must be ignored
        let bad = extract_xml_tool_calls("<tool_call>rm_rf_everything</tool_call>", &known, 4);
        assert!(bad.is_empty());
    }

    #[test]
    fn coerces_stringified_tool_args_and_sparkline_series_aliases() {
        let sp_series = render_tui_chart(&serde_json::json!({
            "kind": "sparkline", "unit": "%", "series": [12.4, 18.9, 34.2]
        }));
        assert_eq!(sp_series.len(), 2);
        assert_eq!(sp_series[0].chars().count(), 3);

        let sp_str = render_tui_chart(&serde_json::json!({
            "kind": "sparkline", "values": "[10, 20, 40]"
        }));
        assert_eq!(sp_str.len(), 2);
        assert_eq!(sp_str[0].chars().count(), 3);

        assert_eq!(parse_string_vec(&serde_json::json!("[\"metrics\",\"status\"]")), vec!["metrics", "status"]);
        assert_eq!(parse_bool_loose(&serde_json::json!("true")), Some(true));
        let obj = parse_json_object_map(&serde_json::json!("{\"status\":{\"state\":\"live\"}}"));
        assert_eq!(obj["status"]["state"], serde_json::json!("live"));
        assert_eq!(obj["status"]["state"], serde_json::json!("live"));

        // Regression: Ghost passing `items: [{label, value}]` or CSV to sparkline must render, not "(no data points)"
        let sp_items = render_tui_chart(&serde_json::json!({
            "kind": "sparkline",
            "title": "ghost morale (24h)",
            "items": [{"label": "00:00", "value": 38}, {"label": "", "value": 60}, {"label": "16:00", "value": 99}]
        }));
        assert_eq!(sp_items.len(), 2);
        assert_eq!(sp_items[0].chars().count(), 3);
        assert!(sp_items[1].contains("latest 99.0"));

        let sp_csv = render_tui_chart(&serde_json::json!({
            "kind": "sparkline",
            "values": "38, 60, 99"
        }));
        assert_eq!(sp_csv.len(), 2);
        assert_eq!(sp_csv[0].chars().count(), 3);
    }

    #[test]
    fn tui_widget_position_normalization_and_lines_parsing() {
        assert_eq!(normalize_tui_position(Some("top-left")).as_deref(), Some("top-left"));
        assert_eq!(normalize_tui_position(Some("top center")).as_deref(), Some("top-middle"));
        assert_eq!(normalize_tui_position(Some("top_right")).as_deref(), Some("top-right"));
        assert_eq!(normalize_tui_position(Some("middle-right")).as_deref(), Some("right-middle"));
        assert_eq!(normalize_tui_position(Some("right")).as_deref(), Some("right-middle"));
        assert_eq!(normalize_tui_position(Some("bottom-right")).as_deref(), Some("bottom-right"));
        assert_eq!(normalize_tui_position(Some("bottom")).as_deref(), Some("bottom-middle"));
        assert_eq!(normalize_tui_position(Some("left-middle")).as_deref(), Some("left-middle"));
        assert_eq!(normalize_tui_position(Some("unknown")), None);

        let from_arr = parse_tui_widget_lines(&serde_json::json!({"lines": ["12:34 PM", "74°F Clear"]}));
        assert_eq!(from_arr, vec!["12:34 PM", "74°F Clear"]);
        let from_str = parse_tui_widget_lines(&serde_json::json!({"content": "Line A\nLine B"}));
        assert_eq!(from_str, vec!["Line A", "Line B"]);
    }
}

fn next_tui_widget_id() -> String {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("tui-{:x}", seq)
}

fn normalize_tui_position(raw: Option<&str>) -> Option<String> {
    let s = raw?.trim().to_ascii_lowercase().replace(['_', ' '], "-");
    if s.is_empty() {
        return None;
    }
    let norm = match s.as_str() {
        "top-left" | "left-top" | "tl" => "top-left",
        "top-middle" | "top-center" | "middle-top" | "center-top" | "top" | "tm" | "tc" => "top-middle",
        "top-right" | "right-top" | "tr" => "top-right",
        "left-middle" | "middle-left" | "center-left" | "left-center" | "left" | "lm" | "ml" => "left-middle",
        "right-middle" | "middle-right" | "center-right" | "right-center" | "right" | "rm" | "mr" => "right-middle",
        "bottom-left" | "left-bottom" | "bl" => "bottom-left",
        "bottom-middle" | "bottom-center" | "middle-bottom" | "center-bottom" | "bottom" | "bm" | "bc" => "bottom-middle",
        "bottom-right" | "right-bottom" | "br" => "bottom-right",
        _ => return None,
    };
    Some(norm.to_string())
}

fn parse_tui_widget_lines(input: &serde_json::Value) -> Vec<String> {
    if let Some(arr) = input["lines"].as_array() {
        let out: Vec<String> = arr
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string).or_else(|| Some(v.to_string())))
            .collect();
        if !out.is_empty() {
            return out;
        }
    }
    if let Some(s) = input["lines"]
        .as_str()
        .or_else(|| input["content"].as_str())
        .or_else(|| input["body"].as_str())
        .or_else(|| input["text"].as_str())
    {
        let trimmed = s.trim();
        if trimmed.starts_with('[') {
            if let Ok(arr) = serde_json::from_str::<Vec<String>>(trimmed) {
                if !arr.is_empty() {
                    return arr;
                }
            }
        }
        let out: Vec<String> = s.lines().map(str::to_string).collect();
        if !out.is_empty() {
            return out;
        }
    }
    vec!["(empty)".to_string()]
}

