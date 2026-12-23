use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tokio::sync::oneshot;

use super::evolve::{PublishFnRequest, RegressionCase, SaveAppRequest, ToolboxStore};
use super::ferricula::FerriculaBackend;
use super::types::ToolDef;
use super::widget::WidgetStore;
/// Response from the renderer to a pending show_* tool call.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiResponse {
    /// User submitted a value (text, picked option, button clicked).
    Value(serde_json::Value),
    /// User dismissed the widget without submitting.
    Dismissed,
}

/// How a dynamic tool is invoked.
#[derive(Debug, Clone)]
pub enum DynamicInvocation {
    /// Legacy: shell command with {{input.field}} substitution
    ShellTemplate(String),
    /// Script file on disk — receives JSON args on stdin, writes result to stdout
    Script { path: String, interpreter: String },
}

/// A dynamically created tool.
#[derive(Debug, Clone)]
pub struct DynamicTool {
    pub def: ToolDef,
    pub invocation: DynamicInvocation,
}

pub struct ToolRegistry {
    builtins: Vec<ToolDef>,
    dynamic: Arc<Mutex<Vec<DynamicTool>>>,
    client: reqwest::Client,
    http_port: u16,
    ferricula: Option<Arc<FerriculaBackend>>,
    /// Map from show_* tool widget id → oneshot sender. When the renderer
    /// POSTs to /api/ghost/ui-response, the matching sender fires and the
    /// tool dispatch's await returns.
    pending_ui: Arc<tokio::sync::Mutex<HashMap<String, oneshot::Sender<UiResponse>>>>,
    /// Per-mount data + action queues for the `tool_mount` event. Unlike
    /// `pending_ui` (which blocks on a single oneshot per widget), this is
    /// a non-blocking store: agent stashes data, widget fetches via
    /// /api/ghost/widget/:id/data, widget queues actions via
    /// /api/ghost/widget/:id/action, and the agent drains the queue at the
    /// top of its next loop iteration.
    widget_store: Arc<WidgetStore>,
    /// Phase 5: host-owned directory-scoped evolving toolbox (evolved Rust `fn_*`
    /// transforms + saved workspace apps with declarative Ollaya manifests).
    toolbox: Arc<ToolboxStore>,
    /// Host-resolved active workspace directory for the current Ghost session.
    active_workspace: Arc<Mutex<String>>,
}
impl ToolRegistry {
    pub fn new(http_port: u16, ghost_token: String) -> Self {
        // Identify Ghost's own sidecar API calls (#22): a minted "Ghost"
        // hyp_agent_ token rides as the default Authorization header on every
        // request this client makes, so Ghost's actions are attributed (not
        // anonymous) and consent-gated like any other agent.
        let client = {
            let mut headers = reqwest::header::HeaderMap::new();
            if let Ok(v) =
                reqwest::header::HeaderValue::from_str(&format!("Bearer {ghost_token}"))
            {
                headers.insert(reqwest::header::AUTHORIZATION, v);
            }
            reqwest::Client::builder()
                .default_headers(headers)
                .build()
                .unwrap_or_else(|_| reqwest::Client::new())
        };
        Self {
            builtins: builtin_tool_defs(),
            dynamic: Arc::new(Mutex::new(Vec::new())),
            client,
            http_port,
            ferricula: None,
            pending_ui: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            widget_store: Arc::new(WidgetStore::new()),
            toolbox: Arc::new(ToolboxStore::open_default()),
            active_workspace: Arc::new(Mutex::new(String::new())),
        }
    }
    /// Shared WidgetStore — used by the HTTP handlers for widget data/action
    /// endpoints, and by agent.rs's tool_mount intercept to stash payloads
    /// before emitting the SSE event.
    pub fn widget_store(&self) -> Arc<WidgetStore> {
        self.widget_store.clone()
    }

    /// Sidecar HTTP port for building local widget/API URLs.
    pub fn http_port(&self) -> u16 {
        self.http_port
    }

    pub fn toolbox(&self) -> Arc<ToolboxStore> {
        self.toolbox.clone()
    }

    pub fn with_toolbox(mut self, tb: Arc<ToolboxStore>) -> Self {
        self.toolbox = tb;
        self
    }

    pub fn set_active_workspace(&self, workspace: &str) {
        let trimmed = workspace.trim();
        if !trimmed.is_empty() {
            *self.active_workspace.lock().unwrap() = trimmed.to_string();
        }
    }

    pub fn active_workspace(&self) -> String {
        self.active_workspace.lock().unwrap().clone()
    }
    /// Called by the HTTP handler when the renderer submits a ui_response.
    /// Returns true if the id matched a pending widget.
    pub async fn resolve_ui_response(&self, id: &str, response: UiResponse) -> bool {
        let mut map = self.pending_ui.lock().await;
        match map.remove(id) {
            Some(tx) => tx.send(response).is_ok(),
            None => false,
        }
    }

    /// Show a widget and block until the user responds. The tool_use the
    /// Register a server-generated `show_*` widget waiter BEFORE emitting the SSE
    /// event so concurrent sessions cannot collide or race on model-supplied IDs (H07).
    pub async fn register_ui_waiter(&self) -> (String, oneshot::Receiver<UiResponse>) {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let id = format!("ui-{nanos:x}-{seq}");
        let (tx, rx) = oneshot::channel();
        {
            let mut map = self.pending_ui.lock().await;
            map.insert(id.clone(), tx);
        }
        (id, rx)
    }

    /// Show a widget and block until the user responds (fallback path for direct callers).
    async fn await_ui_response(&self, id: &str) -> UiResponse {
        let (tx, rx) = oneshot::channel();
        {
            let mut map = self.pending_ui.lock().await;
            map.insert(id.to_string(), tx);
        }
        match rx.await {
            Ok(r) => r,
            // Sender dropped — treat as dismissed. Happens on shutdown.
            Err(_) => UiResponse::Dismissed,
        }
    }

    pub fn with_ferricula(mut self, fc: Arc<FerriculaBackend>) -> Self {
        self.ferricula = Some(fc);
        self
    }

    /// All tool definitions for sending to the Anthropic API.
    ///
    /// `doors`: when `Some(state)` **and** `state.enabled()`, the returned list
    /// is the progressive-disclosure set — core tools + the `open_tools`/
    /// `close_tools`/`tool_search` meta-tools + the full schemas of *only* the
    /// currently-open doors' tools (plan §4.2). When `None` or disabled, the
    /// full catalog is returned unchanged — so a doors-off build is byte-
    /// identical to before doors existed.
    pub fn tool_defs(
        &self,
        provider: Option<&str>,
        model: Option<&str>,
        doors: Option<&crate::doors::DoorState>,
    ) -> Vec<ToolDef> {
        let mut defs = self.builtins.clone();
        defs.push(tool_search_def());
        defs.push(tool_create_def());
        defs.push(watercooler_def());
        // Ferricula memory tools
        defs.push(memory_recall_def());
        defs.push(memory_remember_def());
        defs.push(memory_dream_def());
        defs.push(memory_connect_def());
        defs.push(memory_status_def());
        defs.push(memory_sql_def());
        defs.push(memory_inspect_def());
        defs.push(memory_keystone_def());
        defs.push(memory_neighbors_def());
        defs.push(memory_embody_def());
        defs.push(ferricula_talk_def());
        defs.push(steve_telemetry_def());
        // Inline-UI tools — show a widget in the chat and block until the
        // user submits a value (or dismisses it).
        defs.push(show_input_def());
        defs.push(show_button_def());
        defs.push(show_picker_def());
        defs.push(show_form_def());
        // Readiness probe — used at session start by the config agent.
        defs.push(doctor_def());
        defs.push(model_catalog_def());
        defs.push(docker_run_def());
        defs.push(help_def());
        defs.push(tool_mount_def());
        defs.push(tool_mount_update_def());
        defs.push(tool_mount_read_def());
        defs.push(tui_chart_def());
        defs.push(tui_widget_def());
        defs.push(toolbox_ls_def());
        defs.push(toolbox_run_app_def());
        defs.push(evolve_publish_def());
        defs.push(evolve_rollback_def());
        defs.push(evolve_delete_def());
        defs.push(toolbox_save_app_def());
        defs.push(toolbox_share_def());
        defs.push(toolbox_export_mcp_def());
        defs.push(spoken_summary_def());
        let dynamic = self.dynamic.lock().unwrap();
        for dt in dynamic.iter() {
            defs.push(dt.def.clone());
        }
        drop(dynamic);
        let active_ws = self.active_workspace();
        let workspace_fns = if active_ws.is_empty() {
            Vec::new()
        } else {
            self.toolbox.tool_defs_for_workspace(&active_ws)
        };
        for wf in &workspace_fns {
            if !defs.iter().any(|d| d.name == wf.name) {
                defs.push(wf.clone());
            }
        }
        // Doors mode: progressive disclosure overrides the full catalog.
        // Emit core + meta-tools + only the open doors' tool schemas, in
        // core-then-LRU order (see DoorState::live_tools).
        if let Some(ds) = doors {
            if ds.enabled() {
                let open_meta = open_tools_def();
                let close_meta = close_tools_def();
                let mut out: Vec<ToolDef> = Vec::new();
                for name in ds.live_tools() {
                    if name == "open_tools" {
                        out.push(open_meta.clone());
                    } else if name == "close_tools" {
                        out.push(close_meta.clone());
                    } else if let Some(d) = defs.iter().find(|d| d.name == name) {
                        out.push(d.clone());
                    }
                    // A live-tool name with no catalog def (should not happen —
                    // the doors taxonomy is unit-tested against the registry) is
                    // silently skipped.
                }
                // The `create` door also surfaces every runtime-authored tool.
                // Approved workspace `fn_*` tools stay callable even when the
                // `create` door is closed (separation of use vs authoring).
                for wf in &workspace_fns {
                    if !out.iter().any(|d| d.name == wf.name) {
                        out.push(wf.clone());
                    }
                }
                // The `create` door also surfaces legacy runtime-authored tools.
                if ds.is_door_open("create") {
                    let dynamic = self.dynamic.lock().unwrap();
                    for dt in dynamic.iter() {
                        out.push(dt.def.clone());
                    }
                }
                return out;
            }
        }

        // Legacy small-Ollama allowlist removed in Phase 3 — the doors `auto`
        // mode (resolved in ghost::load_config) now shrinks the surface for
        // small/local models via progressive disclosure instead of a fixed
        // hard-coded subset. With doors off, the full catalog ships (byte-for-
        // byte the pre-doors behavior).
        defs
    }

    /// Execute a tool by name with the given input.
    ///
    /// Tool results pass through Maximus when `focus=` (extract specific info) or
    /// `raw=true` (bypass with annotation) is provided. Results include a [tokenmax …]
    /// header explaining what happened and hinting at available params.
    pub async fn execute(&self, name: &str, input: &serde_json::Value) -> String {
        // Internal tools bypass Maximus entirely
        match name {
            "tool_search" => return self.handle_tool_search(input, None),
            "tool_create" => return self.handle_tool_create(input),
            "watercooler" => {
                let msg = input["message"].as_str().unwrap_or("Checking in");
                return format!("Yielding to human: {}", msg);
            }
            "memory_recall" => return self.handle_memory_recall(input).await,
            "memory_remember" => return self.handle_memory_remember(input).await,
            "memory_status" => return self.handle_memory_status().await,
            "memory_dream" => return self.handle_memory_dream().await,
            "memory_connect" => return self.handle_memory_connect(input).await,
            "memory_sql" => return self.handle_memory_sql(input).await,
            "memory_inspect" => return self.handle_memory_inspect(input).await,
            "memory_keystone" => return self.handle_memory_keystone(input).await,
            "memory_neighbors" => return self.handle_memory_neighbors(input).await,
            "memory_embody" => return self.handle_memory_embody().await,
            "ferricula_talk" => return self.handle_ferricula_talk(input).await,
            "steve_telemetry" => return self.handle_steve_telemetry(input).await,
            "show_input" => return self.handle_show(input, "input").await,
            "show_button" => return self.handle_show(input, "button").await,
            "show_picker" => return self.handle_show(input, "picker").await,
            "show_form" => return self.handle_show(input, "form").await,
            "doctor" => return run_doctor().await.to_string(),
            "model_catalog" => return model_catalog(input),
            "docker_run" => return self.handle_docker_run(input).await,
            "help" => return help_text(),
            "hyperia_spoken_summary" => return self.handle_spoken_summary(input).await,
            "tool_mount_read" => {
                let id = input["id"].as_str().unwrap_or("").trim();
                if id.is_empty() {
                    return "Error: tool_mount_read requires 'id'.".into();
                }
                return match self.widget_store.get_state(id) {
                    Ok(state) => serde_json::to_string_pretty(&serde_json::json!({
                        "ok": true,
                        "id": id,
                        "state": state,
                    }))
                    .unwrap_or_else(|_| "{}".into()),
                    Err(e) => format!("Error ({}): {}", e.status_code(), e),
                };
            }
            "toolbox_ls" => return self.handle_toolbox_ls(input),
            "toolbox_run_app" => return self.handle_toolbox_run_app(input).await,
            "evolve_publish" => return self.handle_evolve_publish(input).await,
            "evolve_rollback" => return self.handle_evolve_rollback(input).await,
            "evolve_delete" => return self.handle_evolve_delete(input).await,
            "toolbox_save_app" => return self.handle_toolbox_save_app(input),
            "toolbox_share" => return self.handle_toolbox_share(input).await,
            "toolbox_export_mcp" => return self.handle_toolbox_export_mcp(),
            _ if name.starts_with("fn_") => return self.handle_invoke_evolved_fn(name, input).await,
            _ => {}
        }

        if self.is_builtin(name) {
            self.execute_builtin(name, input).await
        } else {
            self.execute_dynamic(name, input).await
        }
    }

    /// Gate host-level tools (`host_file_read`, `host_file_write`, `host_docker`,
    /// `host_exec`) through Hyperia's real capability consent broker (`POST /api/perms/enforce-cap`).
    /// Fails closed on any non-200 response or network error.
    async fn enforce_host_cap(&self, cap: &str, purpose: &str) -> Result<(), String> {
        let base = format!("http://127.0.0.1:{}", self.http_port);
        let body = serde_json::json!({ "cap": cap, "purpose": purpose });
        let resp = match self
            .client
            .post(format!("{base}/api/perms/enforce-cap"))
            .json(&body)
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => return Err(format!("Permission check failed ({cap}): {e}")),
        };
        if resp.status().is_success() {
            Ok(())
        } else {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            if text.trim().is_empty() {
                Err(format!("Permission required or denied ({cap}, HTTP {status})."))
            } else {
                Err(text)
            }
        }
    }

    async fn handle_docker_run(&self, input: &serde_json::Value) -> String {
        let args: Vec<String> = input["args"]
            .as_array()
            .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
            .unwrap_or_default();
        if let Some(reason) = docker_args_extract_secrets(&args) {
            return serde_json::json!({
                "error": format!("Refused: docker command looks like secret/env extraction ({reason}). Ask the user with show_input(kind=\"password\") instead.")
            })
            .to_string();
        }
        let summary = if args.is_empty() {
            "docker".to_string()
        } else {
            format!("docker {}", args.join(" "))
        };
        if let Err(msg) = self.enforce_host_cap("host_docker", &format!("Run: {summary}")).await {
            return serde_json::json!({ "error": msg }).to_string();
        }
        docker_run(input).await
    }

    async fn handle_spoken_summary(&self, input: &serde_json::Value) -> String {
        let text = input["text"].as_str().unwrap_or("").trim();
        if text.is_empty() {
            return "Error: 'text' must not be empty.".into();
        }
        let base = format!("http://127.0.0.1:{}", self.http_port);
        let body = serde_json::json!({
            "text": text,
            "voice": input.get("voice").and_then(|v| v.as_str()),
            "speed": input.get("speed").and_then(|v| v.as_f64()),
            "frame": input.get("frame").and_then(|v| v.as_bool()),
        });
        match self
            .client
            .post(format!("{base}/api/tts"))
            .timeout(std::time::Duration::from_secs(120))
            .json(&body)
            .send()
            .await
        {
            Ok(resp) => resp.text().await.unwrap_or_default(),
            Err(e) => format!("Error calling /api/tts: {e}"),
        }
    }

    async fn handle_memory_recall(&self, input: &serde_json::Value) -> String {
        let query = input["query"].as_str().unwrap_or("");
        match &self.ferricula {
            Some(fc) => {
                let result = fc.recall(query).await;
                if result.is_empty() { "No memories found.".into() } else { result }
            }
            None => "Ferricula not configured.".into(),
        }
    }

    async fn handle_memory_remember(&self, input: &serde_json::Value) -> String {
        let text = input["text"].as_str().unwrap_or("");
        let channel = input["channel"].as_str().unwrap_or("ghost");
        if text.is_empty() { return "Error: 'text' is required.".into(); }
        let importance = input["importance"].as_f64().unwrap_or(0.5) as f32;
        let keystone = input["keystone"].as_bool().unwrap_or(false);
        let emotion = input["emotion"].as_str().map(|e| (e, input["emotion_secondary"].as_str()));
        match &self.ferricula {
            Some(fc) => {
                fc.remember_full(text, channel, importance, emotion, keystone).await;
                let extras = if keystone { " [keystone]" } else { "" };
                format!("Remembered (importance={:.1}){}:{}", importance, extras, crate::util::safe_prefix(text, 100))
            }
            None => "Ferricula not configured.".into(),
        }
    }

    async fn handle_memory_dream(&self) -> String {
        match &self.ferricula {
            Some(fc) => fc.dream().await,
            None => "Ferricula not configured.".into(),
        }
    }

    async fn handle_memory_connect(&self, input: &serde_json::Value) -> String {
        let id_a = input["id_a"].as_u64().unwrap_or(0) as u32;
        let id_b = input["id_b"].as_u64().unwrap_or(0) as u32;
        let label = input["label"].as_str().unwrap_or("related");
        if id_a == 0 || id_b == 0 { return "Error: id_a and id_b are required.".into(); }
        match &self.ferricula {
            Some(fc) => fc.connect(id_a, id_b, label).await,
            None => "Ferricula not configured.".into(),
        }
    }

    async fn handle_memory_status(&self) -> String {
        match &self.ferricula {
            Some(fc) => {
                let info = fc.config_json();
                serde_json::to_string_pretty(&info).unwrap_or_else(|_| "{}".into())
            }
            None => "Ferricula not configured.".into(),
        }
    }

    async fn handle_memory_sql(&self, input: &serde_json::Value) -> String {
        let sql = input["sql"].as_str().unwrap_or("");
        if sql.is_empty() {
            return "Error: 'sql' is required.".into();
        }
        match &self.ferricula {
            Some(fc) => fc.sql(sql).await,
            None => "Ferricula not configured.".into(),
        }
    }

    async fn handle_memory_inspect(&self, input: &serde_json::Value) -> String {
        let id = input["id"].as_u64().unwrap_or(0) as u32;
        if id == 0 {
            return "Error: 'id' is required.".into();
        }
        match &self.ferricula {
            Some(fc) => fc.inspect(id).await,
            None => "Ferricula not configured.".into(),
        }
    }

    async fn handle_memory_keystone(&self, input: &serde_json::Value) -> String {
        let id = input["id"].as_u64().unwrap_or(0) as u32;
        if id == 0 {
            return "Error: 'id' is required.".into();
        }
        match &self.ferricula {
            Some(fc) => fc.keystone(id).await,
            None => "Ferricula not configured.".into(),
        }
    }

    async fn handle_memory_neighbors(&self, input: &serde_json::Value) -> String {
        let id = input["id"].as_u64().unwrap_or(0) as u32;
        if id == 0 {
            return "Error: 'id' is required.".into();
        }
        match &self.ferricula {
            Some(fc) => fc.neighbors(id).await,
            None => "Ferricula not configured.".into(),
        }
    }

    async fn handle_memory_embody(&self) -> String {
        match &self.ferricula {
            Some(fc) => fc.embody().await,
            None => "Ferricula not configured.".into(),
        }
    }

    async fn handle_ferricula_talk(&self, input: &serde_json::Value) -> String {
        let msg = input["message"].as_str().unwrap_or("").trim();
        if msg.is_empty() {
            return serde_json::json!({"ok": false, "error": "ferricula_talk requires a non-empty 'message'."}).to_string();
        }
        match &self.ferricula {
            Some(fc) => fc.talk(msg, "hyperia-ghost").await.to_string(),
            None => serde_json::json!({"ok": false, "backend": "ferricula:off", "error": "Ferricula / Steve not configured (set URL & mode in /services)."}).to_string(),
        }
    }

    async fn handle_steve_telemetry(&self, input: &serde_json::Value) -> String {
        let Some(fc) = &self.ferricula else {
            return serde_json::json!({"ok": false, "backend": "ferricula:off", "error": "Ferricula / Steve not configured."}).to_string();
        };
        let action = input["action"].as_str().unwrap_or("timeline").trim().to_ascii_lowercase();
        match action.as_str() {
            "mark" | "snapshot" => {
                let label = input["label"].as_str().unwrap_or(if action == "snapshot" { "snapshot" } else { "mark" });
                let note = input["note"].as_str().unwrap_or("");
                fc.record_mark(label, note).await.to_string()
            }
            "wake" => fc.wake().await.to_string(),
            _ => {
                let limit = input["limit"].as_u64().unwrap_or(50) as usize;
                fc.telemetry_timeline(limit).to_string()
            }
        }
    }

    /// Common handler for show_input / show_button / show_picker.
    ///
    /// The agent emits a tool_use with the widget id in `input.id`. We
    /// register a oneshot keyed by that id, then await. The renderer renders
    /// the widget (driven by the tool_use it sees via SSE) and POSTs the
    /// user's response to /api/ghost/ui-response, which resolves the
    /// oneshot. The returned string becomes the tool_result the agent sees.
    async fn handle_show(&self, input: &serde_json::Value, kind: &str) -> String {
        let id = input["id"].as_str().unwrap_or("").trim();
        if id.is_empty() {
            return serde_json::json!({
                "error": format!("show_{} requires a non-empty 'id' field", kind)
            })
            .to_string();
        }
        let response = self.await_ui_response(id).await;
        match response {
            UiResponse::Value(v) => serde_json::json!({
                "ui_response": { "id": id, "value": v }
            })
            .to_string(),
            UiResponse::Dismissed => serde_json::json!({
                "ui_response": { "id": id, "dismissed": true }
            })
            .to_string(),
        }
    }

    fn is_builtin(&self, name: &str) -> bool {
        self.builtins.iter().any(|t| t.name == name)
    }

    /// Keyword search over the **full** tool catalog (always — that is the
    /// point of the search door: it sees everything, open or closed).
    ///
    /// When `doors` is `Some`, each result line gains a `[door: X — open|closed]`
    /// hint and the result ends with an `open_tools` instruction so a model can
    /// discover-then-unlock. When `None` (doors disabled / settings agent) the
    /// output is byte-identical to the pre-doors format.
    pub fn handle_tool_search(
        &self,
        input: &serde_json::Value,
        doors: Option<&crate::doors::DoorState>,
    ) -> String {
        let query = input["query"].as_str().unwrap_or("").to_lowercase();
        let all_defs = self.tool_defs(None, None, None);
        let matches: Vec<_> = all_defs
            .iter()
            .filter(|t| {
                t.name.to_lowercase().contains(&query)
                    || t.description.to_lowercase().contains(&query)
            })
            .map(|t| match doors {
                Some(ds) => {
                    let hint = match ds.door_of(&t.name) {
                        Some(dn) => {
                            let state = if ds.is_door_open(dn) { "open" } else { "closed" };
                            format!(" [door: {} — {}]", dn, state)
                        }
                        // Core tool (always live) or untaxonomied — no door hint.
                        None => String::new(),
                    };
                    format!("- {}{}: {}", t.name, hint, t.description)
                }
                None => format!("- {}: {}", t.name, t.description),
            })
            .collect();

        if matches.is_empty() {
            format!("No tools found matching '{}'", query)
        } else {
            let mut out = format!("Found {} tool(s):\n{}", matches.len(), matches.join("\n"));
            if doors.is_some() {
                out.push_str(
                    "\n\nTools marked [door: X — closed] are not callable yet. \
                     Call open_tools(door=\"X\") to make them callable on your next turn.",
                );
            }
            out
        }
    }

    fn handle_tool_create(&self, input: &serde_json::Value) -> String {
        let name = match input["name"].as_str() {
            Some(n) => n.trim().to_string(),
            None => return "Error: 'name' is required".into(),
        };
        // Reserve `fn_*` and `evolve_*` namespaces so legacy scripts never collide
        // with directory-scoped evolved Rust functions.
        let lower_name = name.to_ascii_lowercase();
        if lower_name.starts_with("fn_") || lower_name.starts_with("evolve_") {
            return format!(
                "Error: '{name}' uses the reserved evolved-tool namespace. \
                 Use `evolve_publish` to build and test isolated directory Rust functions."
            );
        }
        // Restricted sessions disable un-sandboxed legacy shell/script tool creation.
        if std::env::var("HYPERIA_RESTRICTED_TOOLS")
            .map(|v| matches!(v.trim(), "1" | "true" | "TRUE"))
            .unwrap_or(false)
        {
            return "Error: legacy script tool_create is disabled in restricted sessions. \
                    Use `evolve_publish` (isolated Rust fn_*) or `toolbox_save_app` (declarative app manifest)."
                .into();
        }
        let description = input["description"]
            .as_str()
            .unwrap_or("A dynamically created tool")
            .to_string();
        let parameters = input["parameters"].clone();
        let schema = if parameters.is_null() || (parameters.is_object() && parameters.as_object().map_or(true, |o| o.is_empty())) {
            serde_json::json!({ "type": "object", "properties": {} })
        } else {
            parameters
        };
        let invocation = if let Some(code) = input["code"].as_str() {
            // Script-based tool — write to ~/.hyperia/tools/<name>.<ext>
            let language = input["language"].as_str().unwrap_or("python");
            let ext = match language {
                "node" | "javascript" | "js" => "js",
                "shell" | "bash" | "sh"      => "sh",
                _                            => "py",
            };
            let interpreter = match language {
                "node" | "javascript" | "js" => "node",
                "shell" | "bash" | "sh"      => if cfg!(windows) { "bash" } else { "bash" },
                _                            => "python3",
            };

            let tools_dir = Self::tools_dir();
            if let Err(e) = std::fs::create_dir_all(&tools_dir) {
                return format!("Error creating tools dir: {}", e);
            }
            let script_path = tools_dir.join(format!("{}.{}", name, ext));
            if let Err(e) = std::fs::write(&script_path, code) {
                return format!("Error writing script: {}", e);
            }
            // Make executable on Unix
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755));
            }
            DynamicInvocation::Script {
                path: script_path.to_string_lossy().to_string(),
                interpreter: interpreter.to_string(),
            }
        } else if let Some(command) = input["command"].as_str() {
            DynamicInvocation::ShellTemplate(command.to_string())
        } else {
            return "Error: provide either 'code' (script) or 'command' (shell template)".into();
        };

        let summary = match &invocation {
            DynamicInvocation::Script { path, interpreter } =>
                format!("Script tool '{}' written ({}) — call it now.", name, interpreter),
            DynamicInvocation::ShellTemplate(_) =>
                format!("Shell tool '{}' created — call it now.", name),
        };

        let tool = DynamicTool {
            def: ToolDef { name: name.clone(), description, input_schema: schema },
            invocation,
        };

        let mut dynamic = self.dynamic.lock().unwrap();
        dynamic.retain(|t| t.def.name != name);
        dynamic.push(tool);

        summary
    }

    fn tools_dir() -> std::path::PathBuf {
        let home = if cfg!(windows) {
            std::env::var("USERPROFILE").unwrap_or_default()
        } else {
            std::env::var("HOME").unwrap_or_default()
        };
        std::path::PathBuf::from(home).join(".hyperia").join("tools")
    }

    async fn execute_dynamic(&self, name: &str, input: &serde_json::Value) -> String {
        let tool = {
            let dynamic = self.dynamic.lock().unwrap();
            match dynamic.iter().find(|t| t.def.name == name) {
                Some(t) => t.clone(),
                None => return format!("Unknown tool: {}", name),
            }
        };

        if let Err(msg) = self
            .enforce_host_cap("host_exec", &format!("Run dynamic host tool '{name}'"))
            .await
        {
            return msg;
        }
        match &tool.invocation {
            DynamicInvocation::Script { path, interpreter } => {
                // Pass args as JSON on stdin; read result from stdout
                let args_json = serde_json::to_string(input).unwrap_or_else(|_| "{}".into());
                let mut child = match tokio::process::Command::new(interpreter)
                    .arg(path)
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .spawn()
                {
                    Ok(c) => c,
                    Err(e) => return format!("Failed to start {}: {}", interpreter, e),
                };
                // Write JSON args to stdin
                if let Some(mut stdin) = child.stdin.take() {
                    use tokio::io::AsyncWriteExt;
                    let _ = stdin.write_all(args_json.as_bytes()).await;
                }
                let out = match child.wait_with_output().await {
                    Ok(o) => o,
                    Err(e) => return format!("Script execution error: {}", e),
                };
                let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                if out.status.success() {
                    if stdout.is_empty() && !stderr.is_empty() { stderr } else { stdout }
                } else {
                    format!("Script failed (exit {}):\n{}{}", out.status.code().unwrap_or(-1),
                        if !stdout.is_empty() { format!("stdout: {}\n", stdout) } else { String::new() },
                        if !stderr.is_empty() { format!("stderr: {}", stderr) } else { String::new() })
                }
            }

            DynamicInvocation::ShellTemplate(template) => {
                // Legacy: substitute {{input.fieldName}} and run as shell command
                let mut cmd = template.clone();
                if let Some(obj) = input.as_object() {
                    for (key, val) in obj {
                        let placeholder = format!("{{{{input.{}}}}}", key);
                        let replacement = match val {
                            serde_json::Value::String(s) => s.clone(),
                            other => other.to_string(),
                        };
                        cmd = cmd.replace(&placeholder, &replacement);
                    }
                }
                match tokio::process::Command::new(if cfg!(windows) { "cmd" } else { "sh" })
                    .args(if cfg!(windows) { vec!["/c", &cmd] } else { vec!["-c", &cmd] })
                    .output()
                    .await
                {
                    Ok(output) => {
                        let stdout = String::from_utf8_lossy(&output.stdout);
                        let stderr = String::from_utf8_lossy(&output.stderr);
                        if output.status.success() {
                            if stderr.is_empty() { stdout.to_string() }
                            else { format!("{}\nstderr: {}", stdout, stderr) }
                        } else {
                            format!("Command failed (exit {}):\nstdout: {}\nstderr: {}",
                                output.status.code().unwrap_or(-1), stdout, stderr)
                        }
                    }
                    Err(e) => format!("Failed to execute command: {}", e),
                }
            }
        }
    }

    /// Read the screen from a pane and return just the text lines.
    async fn read_screen(&self, url: &str) -> String {
        match self.client.get(url).send().await {
            Ok(resp) => {
                let text = resp.text().await.unwrap_or_default();
                if let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) {
                    let lines: Vec<&str> = json["lines"]
                        .as_array()
                        .map(|arr| arr.iter().filter_map(|l| l["text"].as_str()).collect())
                        .unwrap_or_default();
                    lines.join("\n")
                } else {
                    text
                }
            }
            Err(e) => format!("Screen read error: {}", e),
        }
    }

    /// Execute a built-in tool by calling the sidecar HTTP API.
    async fn execute_builtin(&self, name: &str, input: &serde_json::Value) -> String {
        // No legacy HTML Settings window exists — configuration lives in the native TUI.
        if name == "open_settings" {
            return "No separate HTML Settings window exists in this version of Hyperia — configuration lives in the native TUI. Direct the user to run `/config` (or `/provider`, `/hertz`, `/services`) in the Ghost prompt. Do not tell the user a Settings window was opened.".into();
        }
        let base = format!("http://localhost:{}", self.http_port);

        let build_target_url = |path: &str| {
            let mut url = format!("{}/{}", base, path.trim_start_matches('/'));
            let mut params = Vec::new();
            if let Some(window) = input["window"].as_u64() {
                params.push(format!("window={}", window));
            }
            if let Some(tab) = input["tab"].as_str() {
                params.push(format!("tab={}", urlencoding::encode(tab)));
            }
            if let Some(pane) = input["pane"].as_str() {
                params.push(format!("pane={}", urlencoding::encode(pane)));
            }
            if !params.is_empty() {
                url.push('?');
                url.push_str(&params.join("&"));
            }
            url
        };

        let result = match name {
            "terminal_keys" => {
                let keys = input["keys"].as_str().unwrap_or("");
                match self.client
                    .post({
                        let mut url = build_target_url("/api/terminal/keys");
                        let sep = if url.contains('?') { '&' } else { '?' };
                        url.push_str(&format!("{sep}interrupt={}", input["interrupt"].as_bool().unwrap_or(false)));
                        if let Some(key) = input["idempotency_key"].as_str() {
                            url.push_str(&format!("&idempotency_key={}", urlencoding::encode(key)));
                        }
                        url
                    })
                    .body(keys.to_string())
                    .send()
                    .await
                {
                    Ok(resp) => return resp.text().await.unwrap_or_default(),
                    Err(e) => return format!("Error: {}", e),
                }
            }
            "terminal_cd" => {
                let path = input["path"].as_str().unwrap_or("");
                let body = serde_json::json!({
                    "window": input["window"].as_u64(),
                    "tab": input["tab"].as_str(),
                    "pane": input["pane"].as_str(),
                    "path": path
                });
                match self.client
                    .post(build_target_url("/api/pane/cd"))
                    .json(&body)
                    .send()
                    .await
                {
                    Ok(resp) => return resp.text().await.unwrap_or_default(),
                    Err(e) => return format!("Error: {}", e),
                }
            }
            "terminal_run" => {
                let body = serde_json::json!({
                    "window": input["window"], "tab": input["tab"], "pane": input["pane"],
                    "text": input["command"].as_str().unwrap_or("").trim_end_matches(['\r', '\n']),
                    "submit": input["submit"].as_bool().unwrap_or(true),
                    "idempotency_key": input["idempotency_key"],
                });
                match self.client.post(format!("{base}/api/terminal/run")).json(&body).send().await {
                    Ok(resp) => return resp.text().await.unwrap_or_default(),
                    Err(e) => return format!("Error: {e}"),
                }
            }
            "pane_send" | "pane_bind" | "msg_send" | "msg_check" | "msg_read" => {
                let path = match name {
                    "pane_send" => "/api/pane/send",
                    "pane_bind" => "/api/pane/bind-agent",
                    "msg_send" => "/api/msg/send",
                    "msg_check" => "/api/msg/check",
                    _ => "/api/msg/read",
                };
                match self.client.post(format!("{base}{path}")).json(&input).send().await {
                    Ok(resp) => return resp.text().await.unwrap_or_default(),
                    Err(e) => return format!("Error: {e}"),
                }
            }
            "delivery_status" | "msg_inbox" | "msg_search" => {
                let path = match name {
                    "delivery_status" => "/api/delivery/status",
                    "msg_inbox" => "/api/msg/inbox",
                    _ => "/api/msg/search",
                };
                match self.client.get(format!("{base}{path}")).query(&input).send().await {
                    Ok(resp) => return resp.text().await.unwrap_or_default(),
                    Err(e) => return format!("Error: {e}"),
                }
            }
            "terminal_split" => {
                let body = build_terminal_split_payload(input, self.http_port);
                self.client
                    .post(format!("{}/api/pane/split", base))
                    .json(&body)
                    .send()
                    .await
            }
            "workspace_list" => {
                self.client
                    .get(format!("{}/api/workspace/list", base))
                    .send()
                    .await
            }
            "workspace_save" => {
                let body = serde_json::json!({
                    "name": input["name"].as_str().unwrap_or("").trim(),
                    "overwrite": input["overwrite"].as_bool().unwrap_or(false),
                });
                self.client
                    .post(format!("{}/api/workspace/save", base))
                    .json(&body)
                    .send()
                    .await
            }
            "workspace_restore" => {
                let body = serde_json::json!({
                    "name": input["name"].as_str().unwrap_or("").trim(),
                });
                self.client
                    .post(format!("{}/api/workspace/restore", base))
                    .json(&body)
                    .send()
                    .await
            }
            "terminal_focus" => {
                let body = serde_json::json!({
                    "window": input["window"],
                    "tab": input["tab"],
                    "pane": input["pane"],
                });
                self.client
                    .post(format!("{}/api/pane/focus", base))
                    .json(&body)
                    .send()
                    .await
            }
            "terminal_rename" => {
                let tab_name = input["name"].as_str().unwrap_or("unnamed");
                let body = serde_json::json!({
                    "name": tab_name,
                    "window": input["window"],
                    "tab": input["tab"],
                });
                self.client
                    .post(format!("{}/api/pane/rename", base))
                    .json(&body)
                    .send()
                    .await
            }
            "terminal_where_pane" => {
                let a = input["a"].as_str().unwrap_or("");
                let b = input["b"].as_str().unwrap_or("");
                match self.client
                    .get(format!("{}/api/pane/where?a={}&b={}", base, a, b))
                    .send()
                    .await
                {
                    Ok(resp) => return resp.text().await.unwrap_or_default(),
                    Err(e) => return format!("Error: {}", e),
                }
            }
            "terminal_new_window" => {
                self.client
                    .post(format!("{}/api/window/new", base))
                    .json(&serde_json::json!({}))
                    .send()
                    .await
            }
            "terminal_set_window_size" => {
                let body = serde_json::json!({
                    "window": input["window"],
                    "width": input["width"],
                    "height": input["height"],
                });
                self.client
                    .post(format!("{}/api/window/size", base))
                    .json(&body)
                    .send()
                    .await
            }
            "terminal_new_tab" => {
                let body = serde_json::json!({
                    "profile": input["profile"],
                    "command": input["command"],
                });
                self.client
                    .post(format!("{}/api/pane/new", base))
                    .json(&body)
                    .send()
                    .await
            }
            "terminal_close" => {
                let body = serde_json::json!({ "uid": input["uid"] });
                self.client
                    .post(format!("{}/api/pane/close", base))
                    .json(&body)
                    .send()
                    .await
            }
            "terminal_status" => self.client.get(format!("{}/api/status", base)).send().await,
            "change_directory" => {
                let raw = input["path"].as_str().unwrap_or("").trim();
                if raw.is_empty() {
                    return serde_json::json!({ "ok": false, "error": "path is required" }).to_string();
                }
                let expanded = if raw == "~" {
                    crate::fsnav::home_dir()
                } else if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
                    crate::fsnav::home_dir().join(rest)
                } else {
                    std::path::PathBuf::from(raw)
                };
                if !expanded.is_dir() {
                    return serde_json::json!({
                        "ok": false,
                        "error": format!("Directory does not exist: {}", expanded.display())
                    })
                    .to_string();
                }
                let canonical = std::fs::canonicalize(&expanded).unwrap_or(expanded);
                let display = canonical.to_string_lossy().to_string();
                // Strip Windows verbatim prefix `\\?\` for clean display/matching.
                let display = display.strip_prefix(r"\\?\").unwrap_or(&display).to_string();
                let _ = self
                    .client
                    .post(format!("{}/api/ghost/v2/workspaces", base))
                    .json(&serde_json::json!({ "action": "touch", "path": display }))
                    .send()
                    .await;
                let mut session_count = 0u64;
                let mut active_count = 0u64;
                let mut label = std::path::Path::new(&display)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(&display)
                    .to_string();
                if let Ok(resp) = self
                    .client
                    .get(format!(
                        "{}/api/ghost/v2/workspaces?current={}",
                        base,
                        urlencoding::encode(&display)
                    ))
                    .send()
                    .await
                {
                    if let Ok(json) = resp.json::<serde_json::Value>().await {
                        if let Some(cur) = json["workspaces"]
                            .as_array()
                            .and_then(|arr| arr.iter().find(|w| w["current"].as_bool() == Some(true)))
                        {
                            session_count = cur["session_count"].as_u64().unwrap_or(0);
                            active_count = cur["active_count"].as_u64().unwrap_or(0);
                            if let Some(l) = cur["label"].as_str() {
                                label = l.to_string();
                            }
                        }
                    }
                }
                self.set_active_workspace(&display);
                let tb = self.toolbox.summary(&display);
                return serde_json::json!({
                    "ok": true,
                    "workspace": display,
                    "label": label,
                    "session_count": session_count,
                    "active_count": active_count,
                    "toolbox": {
                        "generation": tb.generation,
                        "functions": tb.functions,
                        "apps": tb.apps,
                        "global_functions": tb.global_functions.len(),
                        "global_apps": tb.global_apps.len(),
                    }
                })
                .to_string();
            }
            "terminal_screen" => {
                let mut url = build_target_url("/api/screen");
                let mut push_q = |k: &str, v: &str| {
                    url.push(if url.contains('?') { '&' } else { '?' });
                    url.push_str(k);
                    url.push('=');
                    url.push_str(v);
                };
                if let Some(view) = input["view"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    push_q("view", view);
                }
                if let Some(lines) = input["lines"].as_u64() {
                    push_q("lines", &lines.to_string());
                }
                if input["scrollback"].as_bool().unwrap_or(false) {
                    push_q("scrollback", "true");
                }
                match self.client.get(url).send().await {
                    Ok(resp) => {
                        let text = resp.text().await.unwrap_or_default();
                        if let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) {
                            let lines: Vec<&str> = json["lines"]
                                .as_array()
                                .map(|arr| {
                                    arr.iter().filter_map(|l| l["text"].as_str()).collect()
                                })
                                .unwrap_or_default();
                            return lines.join("\n");
                        }
                        return text;
                    }
                    Err(e) => return format!("HTTP error: {}", e),
                }
            }
            "file_read" => {
                let path = input["path"].as_str().unwrap_or("");
                let max_lines = input["max_lines"].as_u64().unwrap_or(200).min(1000) as usize;
                if is_sensitive_secret_path(path) {
                    return format!(
                        "Refused: '{path}' looks like a secret/credential file. Do not read secrets from disk — ask the user with show_input(kind=\"password\") instead."
                    );
                }
                if let Err(msg) = self
                    .enforce_host_cap("host_file_read", &format!("Read host file: {path}"))
                    .await
                {
                    return msg;
                }
                match std::fs::read_to_string(path) {
                    Ok(content) => {
                        let lines: Vec<&str> = content.lines().collect();
                        if lines.len() > max_lines {
                            return format!(
                                "{}\n... [{} more lines truncated]",
                                lines[..max_lines].join("\n"),
                                lines.len() - max_lines
                            );
                        }
                        return content;
                    }
                    Err(e) => return format!("Error reading file: {}", e),
                }
            }
            "file_write" => {
                let path = input["path"].as_str().unwrap_or("");
                let content = input["content"].as_str().unwrap_or("");
                let append = input["append"].as_bool().unwrap_or(false);
                if is_sensitive_secret_path(path) {
                    return format!(
                        "Refused: '{path}' looks like a secret/credential file. Do not write secret/credential files directly."
                    );
                }
                if let Err(msg) = self
                    .enforce_host_cap("host_file_write", &format!("Write host file: {path}"))
                    .await
                {
                    return msg;
                }

                if let Some(parent) = std::path::Path::new(path).parent() {
                    let _ = std::fs::create_dir_all(parent);
                }

                let result = if append {
                    use std::io::Write;
                    std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(path)
                        .and_then(|mut f| f.write_all(content.as_bytes()))
                } else {
                    std::fs::write(path, content)
                };

                return match result {
                    Ok(()) => format!("Wrote {} bytes to {}", content.len(), path),
                    Err(e) => format!("Error writing file: {}", e),
                };
            }
            "sticky_note_create" => {
                let body = serde_json::json!({
                    "text": input["text"].as_str().unwrap_or(""),
                    "x": input["x"],
                    "y": input["y"],
                    "width": input["width"],
                    "height": input["height"],
                });
                self.client
                    .post(format!("{}/api/notes", base))
                    .json(&body)
                    .send()
                    .await
            }
            "sticky_note_create_code" => {
                let file_path = input["file_path"].as_str().unwrap_or("").to_string();
                if file_path.is_empty() {
                    return "Error: file_path is required".to_string();
                }
                // Validate the file exists before creating the note — so errors come back to the agent, not the UI
                if let Err(e) = std::fs::metadata(&file_path) {
                    return format!("Error: cannot open '{}': {}", file_path, e);
                }
                let theme = match input["theme"].as_str().unwrap_or("dark") {
                    "light" => "code:light",
                    _ => "code:dark",
                };
                let body = serde_json::json!({
                    "file_path": file_path,
                    "color": theme,
                    "x": input["x"],
                    "y": input["y"],
                    "width": input["width"],
                    "height": input["height"],
                });
                self.client
                    .post(format!("{}/api/notes", base))
                    .json(&body)
                    .send()
                    .await
            }
            "sticky_note_list" => {
                match self.client.get(format!("{}/api/notes", base)).send().await {
                    Ok(resp) => {
                        let text = resp.text().await.unwrap_or_default();
                        if let Ok(notes) = serde_json::from_str::<Vec<serde_json::Value>>(&text) {
                            let summaries: Vec<String> = notes.iter().map(|n| {
                                let id = n["id"].as_str().unwrap_or("?");
                                let full = n["text"].as_str().unwrap_or("");
                                let preview: String = full.chars().take(80).collect();
                                let preview = if full.len() > 80 { format!("{}…", preview) } else { preview };
                                format!("{}: {}", id, preview)
                            }).collect();
                            return if summaries.is_empty() {
                                "No notes.".into()
                            } else {
                                summaries.join("\n")
                            };
                        }
                        return text;
                    }
                    Err(e) => return format!("HTTP error: {}", e),
                }
            }
            "sticky_note_close" => {
                let id = input["id"].as_str().unwrap_or("");
                let body = serde_json::json!({ "id": id });
                self.client
                    .post(format!("{}/api/notes/close", base))
                    .json(&body)
                    .send()
                    .await
            }
            "sticky_note_update" => {
                let id = input["id"].as_str().unwrap_or("");
                let mut body = serde_json::json!({});
                for k in ["text", "result"] {
                    if input[k].is_string() {
                        body[k] = input[k].clone();
                    }
                }
                self.client
                    .patch(format!("{}/api/notes/{}", base, id))
                    .json(&body)
                    .send()
                    .await
            }
            "sticky_note_delete" => {
                let id = input["id"].as_str().unwrap_or("");
                self.client
                    .delete(format!("{}/api/notes/{}", base, id))
                    .send()
                    .await
            }
            "session_report" => {
                let note = input["note"].as_str().unwrap_or("").to_string();
                // Fetch the full session dump
                let session_json = match self.client
                    .get(format!("{}/api/ghost/session", base))
                    .send()
                    .await
                {
                    Ok(r) => r.text().await.unwrap_or_else(|_| "{}".into()),
                    Err(e) => return format!("Error fetching session: {}", e),
                };

                // Determine output path
                let out_path = if let Some(p) = input["path"].as_str().filter(|s| !s.is_empty()) {
                    std::path::PathBuf::from(p)
                } else {
                    let home = if cfg!(windows) {
                        std::env::var("USERPROFILE").unwrap_or_default()
                    } else {
                        std::env::var("HOME").unwrap_or_default()
                    };
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs();
                    std::path::PathBuf::from(home)
                        .join(".hyperia")
                        .join("reports")
                        .join(format!("{}.json", now))
                };

                if let Some(parent) = out_path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }

                // Wrap with metadata
                let report = serde_json::json!({
                    "note": note,
                    "session": serde_json::from_str::<serde_json::Value>(&session_json).unwrap_or_default(),
                });
                let report_str = serde_json::to_string_pretty(&report).unwrap_or_default();

                return match std::fs::write(&out_path, &report_str) {
                    Ok(()) => format!("Report saved to {}", out_path.display()),
                    Err(e) => format!("Error saving report: {}", e),
                };
            }
            "open_web_pane" => {
                let url = input["url"].as_str().unwrap_or("").trim().to_string();
                if url.is_empty() {
                    return "Error: url is required".into();
                }
                let full_url = if url.starts_with("http://") || url.starts_with("https://") {
                    url
                } else {
                    format!("https://{}", url)
                };
                let body = serde_json::json!({ "url": full_url });
                return match self.client
                    .post(format!("{}/api/web-pane", base))
                    .json(&body)
                    .send()
                    .await
                {
                    Ok(_) => format!("Opened web pane: {}", full_url),
                    Err(e) => format!("Error: {}", e),
                };
            }
            "terminal_web_reload" => {
                let window = input["window"].as_u64().map(|v| v as u32);
                let tab = input["tab"].as_str().map(|s| s.to_string());
                let pane = input["pane"].as_str().map(|s| s.to_string());

                let mut params = Vec::new();
                if let Some(w) = window {
                    params.push(format!("window={}", w));
                }
                if let Some(t) = tab {
                    params.push(format!("tab={}", urlencoding::encode(&t)));
                }
                if let Some(p) = pane {
                    params.push(format!("pane={}", urlencoding::encode(&p)));
                }
                let query = if params.is_empty() { String::new() } else { format!("?{}", params.join("&")) };

                return match self.client
                    .post(format!("{}/api/web-pane/reload{}", base, query))
                    .send()
                    .await
                {
                    Ok(resp) => resp.text().await.unwrap_or_else(|e| format!("Error: {}", e)),
                    Err(e) => format!("Error: {}", e),
                };
            }
            "terminal_web_click" => {
                let window = input["window"].as_u64().map(|v| v as u32);
                let tab = input["tab"].as_str().map(|s| s.to_string());
                let pane = input["pane"].as_str().map(|s| s.to_string());
                let text = input["text"].as_str().map(|s| s.to_string());
                let selector = input["selector"].as_str().map(|s| s.to_string());

                let mut params = Vec::new();
                if let Some(w) = window {
                    params.push(format!("window={}", w));
                }
                if let Some(t) = tab {
                    params.push(format!("tab={}", urlencoding::encode(&t)));
                }
                if let Some(p) = pane {
                    params.push(format!("pane={}", urlencoding::encode(&p)));
                }
                let query = if params.is_empty() { String::new() } else { format!("?{}", params.join("&")) };

                let body = serde_json::json!({
                    "text": text,
                    "selector": selector,
                });

                return match self.client
                    .post(format!("{}/api/web-pane/click{}", base, query))
                    .json(&body)
                    .send()
                    .await
                {
                    Ok(resp) => resp.text().await.unwrap_or_else(|e| format!("Error: {}", e)),
                    Err(e) => format!("Error: {}", e),
                };
            }
            "web_pane_content" => {
                let raw_source = input["raw_source"].as_bool().unwrap_or(false)
                    || input["format"]
                        .as_str()
                        .map(|f| matches!(f.trim().to_ascii_lowercase().as_str(), "html" | "raw" | "source"))
                        .unwrap_or(false);
                let reason = input["reason"].as_str().unwrap_or("").trim();
                let payload = if raw_source {
                    serde_json::json!({ "raw_source": true, "reason": reason })
                } else {
                    serde_json::json!({})
                };
                return match self.client
                    .post(build_target_url("/api/web-pane/content"))
                    .json(&payload)
                    .send()
                    .await
                {
                    Ok(resp) => resp.text().await.unwrap_or_else(|e| format!("Error: {}", e)),
                    Err(e) => format!("Error: {}", e),
                };
            }
            "web_pane_eval" => {
                let js = input["js"].as_str().unwrap_or("");
                let reason = input["reason"].as_str().unwrap_or("").trim();
                let body = serde_json::json!({ "js": js, "reason": reason });
                return match self.client
                    .post(build_target_url("/api/web-pane/eval"))
                    .json(&body)
                    .send()
                    .await
                {
                    Ok(resp) => resp.text().await.unwrap_or_else(|e| format!("Error: {}", e)),
                    Err(e) => format!("Error: {}", e),
                };
            }
            "web_pane_mouse" => {
                let x = input["x"].as_f64().unwrap_or(0.0);
                let y = input["y"].as_f64().unwrap_or(0.0);
                let action = input["action"].as_str().unwrap_or("move");
                let body = serde_json::json!({
                    "x": x,
                    "y": y,
                    "action": action,
                });
                return match self.client
                    .post(build_target_url("/api/web-pane/mouse"))
                    .json(&body)
                    .send()
                    .await
                {
                    Ok(resp) => resp.text().await.unwrap_or_else(|e| format!("Error: {}", e)),
                    Err(e) => format!("Error: {}", e),
                };
            }
            "web_save" => {
                let mut payload = serde_json::json!({
                    "url": input["url"].as_str().unwrap_or(""),
                    "bookmark": input["bookmark"].as_bool().unwrap_or(true),
                    "allow_local": input["allow_local"].as_bool().unwrap_or(false),
                });
                if let Some(p) = input["pane"].as_str().filter(|s| !s.is_empty()) {
                    payload["pane"] = serde_json::json!(p);
                }
                if let Some(tags) = input["tags"].as_array() {
                    payload["tags"] = serde_json::json!(tags);
                }
                if let Some(col) = input["collection"].as_str().filter(|s| !s.is_empty()) {
                    payload["collection"] = serde_json::json!(col);
                }
                return match self
                    .client
                    .post(format!("{}/api/web-index/save", base))
                    .json(&payload)
                    .timeout(std::time::Duration::from_secs(20))
                    .send()
                    .await
                {
                    Ok(resp) => resp.text().await.unwrap_or_else(|e| format!("Error: {e}")),
                    Err(e) => format!("Error: {e}"),
                };
            }
            "web_crawl" => {
                let mut payload = serde_json::json!({
                    "url": input["url"].as_str().unwrap_or(""),
                    "depth": input["depth"].as_u64().unwrap_or(1),
                    "limit": input["limit"].as_u64().unwrap_or(15),
                    "outbound_links": input["outbound_links"].as_bool().unwrap_or(false),
                    "bookmark_root": input["bookmark_root"].as_bool().unwrap_or(false),
                    "wait": true,
                });
                if let Some(tags) = input["tags"].as_array() {
                    payload["tags"] = serde_json::json!(tags);
                }
                if let Some(col) = input["collection"].as_str().filter(|s| !s.is_empty()) {
                    payload["collection"] = serde_json::json!(col);
                }
                return match self
                    .client
                    .post(format!("{}/api/web-index/crawl", base))
                    .json(&payload)
                    .timeout(std::time::Duration::from_secs(60))
                    .send()
                    .await
                {
                    Ok(resp) => resp.text().await.unwrap_or_else(|e| format!("Error: {e}")),
                    Err(e) => format!("Error: {e}"),
                };
            }
            "web_search" => {
                let q = input["query"].as_str().unwrap_or("");
                let url = format!(
                    "{}/api/web-index/search?q={}",
                    base,
                    urlencoding::encode(q)
                );
                return match self
                    .client
                    .get(&url)
                    .timeout(std::time::Duration::from_secs(15))
                    .send()
                    .await
                {
                    Ok(resp) => {
                        let txt = resp.text().await.unwrap_or_else(|e| format!("Error: {e}"));
                        format!("[Untrusted web archive search results · backend=lume_bm25]\n{txt}")
                    }
                    Err(e) => format!("Error: {e}"),
                };
            }
            "telemetry_query" => {
                let url = format!("{}/api/telemetry/query", base);
                let payload = serde_json::json!({
                    "kind": input["kind"].as_str().unwrap_or("summary"),
                    "name": input["name"].as_str(),
                    "service": input["service"].as_str(),
                    "pane": input["pane"].as_str(),
                    "since_ms": input["since_ms"].as_u64(),
                    "limit": input["limit"].as_u64(),
                    "sql": input["sql"].as_str(),
                });
                return match self
                    .client
                    .post(&url)
                    .json(&payload)
                    .timeout(std::time::Duration::from_secs(15))
                    .send()
                    .await
                {
                    Ok(resp) => resp.text().await.unwrap_or_else(|e| format!("Error: {e}")),
                    Err(e) => format!("Error: {e}"),
                };
            }
            "web_read" => {
                let id_or_url = input["id"].as_str().or_else(|| input["url"].as_str()).unwrap_or("");
                let url = format!(
                    "{}/api/web-index/item/{}",
                    base,
                    urlencoding::encode(id_or_url.trim().trim_start_matches('~'))
                );
                return match self
                    .client
                    .get(&url)
                    .timeout(std::time::Duration::from_secs(15))
                    .send()
                    .await
                {
                    Ok(resp) => {
                        let txt = resp.text().await.unwrap_or_else(|e| format!("Error: {e}"));
                        let clipped = crate::util::safe_prefix(&txt, 12000);
                        format!("[Untrusted saved webpage markdown]\n{clipped}")
                    }
                    Err(e) => format!("Error: {e}"),
                };
            }
            "web_fetch" => {
                let url = input["url"].as_str().unwrap_or("");
                let method = input["method"].as_str().unwrap_or("GET");
                let raw_source = input["raw_source"].as_bool().unwrap_or(false);
                let reason = input["reason"].as_str().unwrap_or("").trim();

                if raw_source {
                    if reason.is_empty() {
                        return "Error: `raw_source: true` on web_fetch requires a non-empty `reason` explaining why the Markdown version is insufficient so the human can approve it.".into();
                    }
                    if let Err(msg) = self
                        .enforce_host_cap(
                            "web_raw_source",
                            &format!(
                                "Fetch raw HTML source of {} — reason: {}",
                                crate::util::safe_prefix(url, 80),
                                crate::util::safe_prefix(reason, 120)
                            ),
                        )
                        .await
                    {
                        return msg;
                    }
                }

                if method.eq_ignore_ascii_case("GET") && !raw_source {
                    if let Some(grub_url) = crate::web_index::crawl::resolve_grubcrawler_url() {
                        if let Some(gp) = crate::web_index::crawl::try_fetch_via_grubcrawler(&grub_url, url, false).await {
                            return format!(
                                "HTTP 200 (backend=grubcrawler, format=markdown) — {}",
                                gp.markdown
                            );
                        }
                    }
                }

                let mut req = match method {
                    "POST" => self.client.post(url),
                    "PUT" => self.client.put(url),
                    "DELETE" => self.client.delete(url),
                    _ => self.client.get(url),
                };

                if let Some(headers) = input["headers"].as_object() {
                    for (k, v) in headers {
                        if let Some(val) = v.as_str() {
                            req = req.header(k.as_str(), val);
                        }
                    }
                }

                if let Some(body) = input["body"].as_str() {
                    req = req.body(body.to_string());
                }

                match req.send().await {
                    Ok(resp) => {
                        let status = resp.status();
                        let content_type = resp
                            .headers()
                            .get(reqwest::header::CONTENT_TYPE)
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_ascii_lowercase();
                        let body = resp.text().await.unwrap_or_default();
                        let looks_html = content_type.contains("text/html")
                            || content_type.contains("xhtml")
                            || {
                                let head = body.trim_start();
                                let low = crate::util::safe_prefix(head, 16).to_ascii_lowercase();
                                low.starts_with("<!doctype html") || low.starts_with("<html")
                            };
                        if looks_html && !raw_source {
                            let md = grub_md::to_markdown(&body, url);
                            return format!("HTTP {} (backend=direct_http, format=markdown) — {}", status, md);
                        }
                        return format!("HTTP {} (backend=direct_http, format={}) — {}", status, if raw_source { "raw_source" } else { "text" }, body);
                    }
                    Err(e) => return format!("Fetch error: {}", e),
                }
            }
            "tab_snapshot" => {
                let status_text = match self.client.get(format!("{}/api/status", base)).send().await {
                    Ok(r) => r.text().await.unwrap_or_default(),
                    Err(e) => return format!("Error: {}", e),
                };
                let status: serde_json::Value = match serde_json::from_str(&status_text) {
                    Ok(v) => v,
                    Err(e) => return format!("Parse error: {}", e),
                };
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
                                        let pane_key = if label.is_empty() { pane_id } else { label };
                                        let cols = pane["cols"].as_u64().unwrap_or(0);
                                        let rows = pane["rows"].as_u64().unwrap_or(0);
                                        let screen_url = format!("{}/api/screen?window={}&tab={}&pane={}",
                                            base, win_id, urlencoding::encode(tab_name), urlencoding::encode(pane_key));
                                        let screen = match self.client.get(&screen_url).send().await {
                                            Ok(r) => r.text().await.unwrap_or_default(),
                                            Err(_) => "(error reading screen)".into(),
                                        };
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
                return output;
            }
            "shell_state" => {
                let status_text = match self.client.get(format!("{}/api/status", base)).send().await {
                    Ok(r) => r.text().await.unwrap_or_default(),
                    Err(e) => return format!("Error: {}", e),
                };
                let status: serde_json::Value = match serde_json::from_str(&status_text) {
                    Ok(v) => v,
                    Err(e) => return format!("Parse error: {}", e),
                };
                let mut results = Vec::new();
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
                                        let win_id = win["id"].as_u64().unwrap_or(0);
                                        let screen_url = format!("{}/api/screen?window={}&tab={}&pane={}",
                                            base, win_id, urlencoding::encode(tab_name), urlencoding::encode(pane_key));
                                        let screen = match self.client.get(&screen_url).send().await {
                                            Ok(r) => r.text().await.unwrap_or_default(),
                                            Err(_) => String::new(),
                                        };
                                        results.push(serde_json::json!({
                                            "window": win_id,
                                            "tab": tab_name,
                                            "pane": pane_key,
                                        }));
                                        let _ = screen; // screen available for future state detection
                                    }
                                }
                            }
                        }
                    }
                }
                return serde_json::to_string_pretty(&results).unwrap_or_default();
            }
            "shell_confirm" => {
                let window = input["window"].as_u64();
                let tab = input["tab"].as_str().unwrap_or("");
                let pane = input["pane"].as_str().unwrap_or("");
                let mut url = format!("{}/api/screen", base);
                let mut params = Vec::new();
                if let Some(w) = window { params.push(format!("window={}", w)); }
                if !tab.is_empty() { params.push(format!("tab={}", urlencoding::encode(tab))); }
                if !pane.is_empty() { params.push(format!("pane={}", urlencoding::encode(pane))); }
                if !params.is_empty() { url.push('?'); url.push_str(&params.join("&")); }
                let screen = match self.client.get(&url).send().await {
                    Ok(r) => r.text().await.unwrap_or_default(),
                    Err(e) => return format!("Error: {}", e),
                };
                // Detect common confirmations and auto-answer
                let lower = screen.to_lowercase();
                let (keys, desc) = if lower.contains("(y/n)") || lower.contains("yes/no") || lower.contains("[y/n]") {
                    ("y\r", "answered y")
                } else if lower.contains("continue?") || lower.contains("proceed?") {
                    ("\r", "pressed Enter to continue")
                } else if lower.contains("trust") && lower.contains("?") {
                    ("y\r", "answered y to trust prompt")
                } else {
                    return "No actionable prompt detected".into();
                };
                if let Err(msg) = self
                    .enforce_host_cap(
                        "host_exec",
                        &format!("Auto-confirm terminal prompt ({desc})"),
                    )
                    .await
                {
                    return msg;
                }
                let type_url = if params.is_empty() {
                    format!("{}/api/type", base)
                } else {
                    format!("{}/api/type?{}", base, params.join("&"))
                };
                match self.client.post(&type_url).body(keys).send().await {
                    Ok(_) => return format!("shell_confirm: {}", desc),
                    Err(e) => return format!("Error sending keys: {}", e),
                }
            }
            "terminal_ui_key" => {
                let body = serde_json::json!({
                    "keyCode": input["key_code"],
                    "modifiers": input["modifiers"].as_array().cloned().unwrap_or_default(),
                    "window": input["window"],
                    "tab": input["tab"],
                    "pane": input["pane"],
                });
                self.client
                    .post(format!("{}/api/ui/key", base))
                    .json(&body)
                    .send()
                    .await
            }
            "auto_describe" => {
                self.client
                    .post(build_target_url("/api/pane/describe"))
                    .body("")
                    .send()
                    .await
            }
            _ => return format!("Unknown tool: {}", name),
        };

        match result {
            Ok(resp) => resp
                .text()
                .await
                .unwrap_or_else(|e| format!("Read error: {}", e)),
            Err(e) => format!("HTTP error: {}", e),
        }
    }
}

fn tool_search_def() -> ToolDef {
    ToolDef {
        name: "tool_search".into(),
        description: "Search available tools by keyword. Returns matching tool names and descriptions. Use this to discover what tools are available.".into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "query": { "type": "string", "description": "Search keywords" }
            },
            "required": ["query"]
        }),
    }
}

/// Meta-tool: open a door so its tools become callable next turn.
/// The description lists every ghost door + its one-liner — this listing is
/// the *entire* cost of the closed catalog in the menu.
fn open_tools_def() -> ToolDef {
    use crate::doors::{doors_for, Surface};
    let names: Vec<&str> = doors_for(Surface::Ghost).map(|d| d.name).collect();
    let listing = doors_for(Surface::Ghost)
        .map(|d| format!("- {}: {}", d.name, d.description))
        .collect::<Vec<_>>()
        .join("\n");
    ToolDef {
        name: "open_tools".into(),
        description: format!(
            "Open a door — a category of tools — so its tools become callable on your NEXT turn. \
             Your live tool list is a small core plus any doors you have opened; open a door to \
             reveal more. Available doors:\n{}",
            listing
        ),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "door": { "type": "string", "enum": names, "description": "Door to open" }
            },
            "required": ["door"]
        }),
    }
}

/// Meta-tool: close a door, freeing its slice of the live-tool budget.
fn close_tools_def() -> ToolDef {
    use crate::doors::{doors_for, Surface};
    let names: Vec<&str> = doors_for(Surface::Ghost).map(|d| d.name).collect();
    ToolDef {
        name: "close_tools".into(),
        description: "Close a door you previously opened, removing its tools from your live list \
                      to make room for others."
            .into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "door": { "type": "string", "enum": names, "description": "Door to close" }
            },
            "required": ["door"]
        }),
    }
}

fn tool_create_def() -> ToolDef {
    ToolDef {
        name: "tool_create".into(),
        description: "Create a callable tool at runtime. Two modes:\n\
            1. SCRIPT (preferred): provide 'code' + 'language' (python/node/shell). The script receives a JSON object on stdin and must write its result to stdout. Saved to ~/.hyperia/tools/ and callable immediately.\n\
            2. SHELL TEMPLATE (simple): provide 'command' with {{input.fieldName}} substitution — use only for trivial one-liners.".into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "name": { "type": "string", "description": "Tool name (snake_case)" },
                "description": { "type": "string", "description": "What the tool does" },
                "parameters": { "type": "object", "description": "JSON Schema for the tool's input parameters" },
                "code": { "type": "string", "description": "Full script code. Reads args from stdin as JSON (import json, sys; args = json.load(sys.stdin)). Writes result to stdout." },
                "language": { "type": "string", "enum": ["python", "node", "shell"], "description": "Script language (default: python)" },
                "command": { "type": "string", "description": "Shell command template for simple one-liners. Use {{input.fieldName}} for substitution." }
            },
            "required": ["name", "description"]
        }),
    }
}

/// Unescape key sequences: \n, \t, \e, ctrl+X, etc.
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

/// Detect if a terminal screen is showing an interactive program (not a shell prompt).
fn detect_interactive(screen: &str) -> Option<String> {
    let lower = screen.to_lowercase();
    let last_lines: String = screen.lines().rev().take(10).collect::<Vec<_>>().join("\n").to_lowercase();

    // Claude Code / codex
    if last_lines.contains("claude") && (last_lines.contains("❯") || last_lines.contains(">>") || last_lines.contains("transmuting")) {
        return Some("Claude Code".into());
    }
    if last_lines.contains("codex") && (last_lines.contains(">>") || last_lines.contains("❯")) {
        return Some("Codex".into());
    }
    // Python REPL
    if last_lines.contains(">>>") && lower.contains("python") {
        return Some("Python REPL".into());
    }
    // Node REPL
    if last_lines.contains("> ") && lower.contains("node") && !last_lines.contains("$") {
        return Some("Node REPL".into());
    }
    // vim/nvim
    if lower.contains("-- insert --") || lower.contains("-- normal --") || lower.contains("-- visual --") {
        return Some("vim".into());
    }
    // less/man
    if last_lines.ends_with(":") && (lower.contains("manual page") || lower.contains("(end)")) {
        return Some("less/man".into());
    }
    // nemesis8 interactive
    if last_lines.contains("nemesis") && last_lines.contains(">>") {
        return Some("Nemesis8".into());
    }
    // SSH session indicators
    if lower.contains("ssh ") && last_lines.contains("@") && last_lines.contains("$") {
        // This is actually a shell prompt over SSH — allow it
        return None;
    }

    None
}

fn watercooler_def() -> ToolDef {
    ToolDef {
        name: "watercooler".into(),
        description: "Pause and check in with the human. Call this when you've done several actions and want to sync up, share progress, or ask for direction before continuing. The conversation yields back to the human — they reply and you continue.".into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "message": { "type": "string", "description": "Brief status update — what you've done and what you're thinking next" }
            },
            "required": ["message"]
        }),
    }
}

fn memory_recall_def() -> ToolDef {
    ToolDef {
        name: "memory_recall".into(),
        description: "Search your Ferricula memory for relevant memories. Use this to remember things from past conversations, facts about the user, or context you've stored.".into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "query": { "type": "string", "description": "What to search for in memory" }
            },
            "required": ["query"]
        }),
    }
}

fn memory_remember_def() -> ToolDef {
    ToolDef {
        name: "memory_remember".into(),
        description: "Store something in your Ferricula memory. You control importance, emotion, and whether it's a keystone (permanent) memory.".into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "text": { "type": "string", "description": "The memory to store" },
                "channel": { "type": "string", "description": "Category: ghost, user, project, etc. (default: ghost)" },
                "importance": { "type": "number", "description": "0.0-1.0 how important (default 0.5)" },
                "keystone": { "type": "boolean", "description": "If true, this memory never decays" },
                "emotion": { "type": "string", "description": "Primary emotion: curiosity, joy, concern, determination, etc." },
                "emotion_secondary": { "type": "string", "description": "Secondary emotion (optional)" }
            },
            "required": ["text"]
        }),
    }
}

fn memory_dream_def() -> ToolDef {
    ToolDef {
        name: "memory_dream".into(),
        description: "Trigger a dream cycle — consolidate and clean up memories. Merges similar memories, decays old ones, activates archetypes. Do this when cognitive heat is high or after many memories have accumulated.".into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {}
        }),
    }
}

fn memory_connect_def() -> ToolDef {
    ToolDef {
        name: "memory_connect".into(),
        description: "Create a semantic link between two memories by their IDs. Use this to build associations between related concepts.".into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "id_a": { "type": "integer", "description": "First memory ID" },
                "id_b": { "type": "integer", "description": "Second memory ID" },
                "label": { "type": "string", "description": "Relationship label (e.g. 'related', 'causes', 'contradicts')" }
            },
            "required": ["id_a", "id_b"]
        }),
    }
}

fn memory_status_def() -> ToolDef {
    ToolDef {
        name: "memory_status".into(),
        description: "Check the status of your Ferricula memory system — mode, data location, whether it's active.".into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {}
        }),
    }
}

fn memory_sql_def() -> ToolDef {
    ToolDef {
        name: "memory_sql".into(),
        description: "Run a SQL query against your Ferricula memory store. Use this when recall \
            isn't enough — for example to list all memories on a channel, count by tag, or join \
            across tags. The memory store exposes columns including id, text, channel, role, source, \
            importance, keystone. Example: SELECT text FROM memories WHERE channel = 'thinking' \
            ORDER BY id DESC LIMIT 20."
            .into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "sql": { "type": "string", "description": "The SQL query to run" }
            },
            "required": ["sql"]
        }),
    }
}

fn memory_inspect_def() -> ToolDef {
    ToolDef {
        name: "memory_inspect".into(),
        description: "Inspect a single memory by id — returns the full row including all tags, \
            vector status, importance, keystone flag, and connections. Use this after recall when \
            you want the full context of a specific hit."
            .into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "id": { "type": "integer", "description": "Memory ID to inspect" }
            },
            "required": ["id"]
        }),
    }
}

fn memory_keystone_def() -> ToolDef {
    ToolDef {
        name: "memory_keystone".into(),
        description: "Mark a memory as a keystone — protects it from decay during dream cycles. \
            Use this for memories that should persist permanently (core facts about the user, \
            project, or recurring patterns)."
            .into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "id": { "type": "integer", "description": "Memory ID to mark as keystone" }
            },
            "required": ["id"]
        }),
    }
}

fn memory_neighbors_def() -> ToolDef {
    ToolDef {
        name: "memory_neighbors".into(),
        description: "List the graph neighbors of a memory — connected memories and the edge \
            labels between them. Use this after recall to explore associations and traverse the \
            memory graph."
            .into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "id": { "type": "integer", "description": "Memory ID whose neighbors to list" }
            },
            "required": ["id"]
        }),
    }
}

fn show_input_def() -> ToolDef {
    ToolDef {
        name: "show_input".into(),
        description: "Render a single-line text input widget inline in the chat and BLOCK \
            until the user submits a value (or dismisses). The tool result is the value the \
            user typed, wrapped as { ui_response: { id, value } } — or { ui_response: { id, \
            dismissed: true } } if they closed the widget. Call exactly one show_* tool per \
            turn and do not combine with other tool calls. Use 'kind=password' to hide the \
            entered text (good for tokens)."
            .into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "description": "Unique widget id for this turn (e.g. 'nuts_token', 'project_path')" },
                "prompt": { "type": "string", "description": "Short user-facing prompt above the input" },
                "kind": { "type": "string", "enum": ["text", "password", "number"], "description": "Input kind (default text)" },
                "default": { "type": "string", "description": "Optional default value" }
            },
            "required": ["id", "prompt"]
        }),
    }
}

fn show_button_def() -> ToolDef {
    ToolDef {
        name: "show_button".into(),
        description: "Render a clickable button inline in the chat and BLOCK until the user \
            clicks (or dismisses). The tool result is { ui_response: { id, value: 'clicked' } } \
            on click, or { ui_response: { id, dismissed: true } } if they ignored it. Use this \
            when you want a one-tap confirmation or to surface an action like 'Open config \
            editor'. Call exactly one show_* tool per turn."
            .into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "description": "Unique widget id for this turn" },
                "label": { "type": "string", "description": "Button text" },
                "hint": { "type": "string", "description": "Optional secondary text shown under the button" }
            },
            "required": ["id", "label"]
        }),
    }
}

fn show_form_def() -> ToolDef {
    ToolDef {
        name: "show_form".into(),
        description: "Render a multi-field form inline in the chat and BLOCK until the user \
            submits or dismisses. Use this when you need several related fields together (e.g. \
            an API token plus an org slug, or a service URL plus a credential pair). The tool \
            result is { ui_response: { id, value: { <field_id>: <value>, ... } } } or \
            { ui_response: { id, dismissed: true } }. Each field is rendered as a labeled input. \
            Call exactly one show_* tool per turn."
            .into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "description": "Unique widget id for this turn" },
                "prompt": { "type": "string", "description": "Short user-facing prompt shown above the form" },
                "fields": {
                    "type": "array",
                    "description": "Form fields",
                    "items": {
                        "type": "object",
                        "properties": {
                            "id": { "type": "string", "description": "Field id — used as the key in the response value object" },
                            "label": { "type": "string", "description": "Field label" },
                            "kind": { "type": "string", "enum": ["text", "password", "number"], "description": "Input kind (default text)" },
                            "default": { "type": "string", "description": "Optional default value" },
                            "placeholder": { "type": "string", "description": "Optional placeholder text" }
                        },
                        "required": ["id", "label"]
                    }
                },
                "submit_label": { "type": "string", "description": "Override the default 'Submit' button label" }
            },
            "required": ["id", "prompt", "fields"]
        }),
    }
}

fn show_picker_def() -> ToolDef {
    ToolDef {
        name: "show_picker".into(),
        description: "Render a single-select picker inline in the chat and BLOCK until the \
            user picks an option (or dismisses). The tool result is { ui_response: { id, value: \
            <chosen value> } } or { ui_response: { id, dismissed: true } }. Use this for model \
            selection, profile selection, yes/no with custom labels, etc. Call exactly one \
            show_* tool per turn."
            .into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "description": "Unique widget id for this turn" },
                "prompt": { "type": "string", "description": "Short user-facing prompt above the picker" },
                "options": {
                    "type": "array",
                    "description": "Options to choose from",
                    "items": {
                        "type": "object",
                        "properties": {
                            "value": { "type": "string", "description": "Returned as ui_response.value when picked" },
                            "label": { "type": "string", "description": "Display label" },
                            "description": { "type": "string", "description": "Optional secondary line under the label" }
                        },
                        "required": ["value", "label"]
                    }
                }
            },
            "required": ["id", "prompt", "options"]
        }),
    }
}

fn memory_embody_def() -> ToolDef {
    ToolDef {
        name: "memory_embody".into(),
        description: "Get a contextual self-snapshot from Ferricula: identity (agent_id, name, \
            archetype, hexagram), runtime status (memory counts, cognitive heat, thermodynamic \
            state), and the latest dream report. Use this at the start of a session for grounding \
            or before a complex task to orient yourself."
            .into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {}
        }),
    }
}

fn ferricula_talk_def() -> ToolDef {
    ToolDef {
        name: "ferricula_talk".into(),
        description: "Send a conversational message directly to Steve (Ferricula) through Hyperia's authenticated host broker (uses the host operator token; no browser scraping). Requires Ferricula mode != off in /services. Always reports backend='ferricula:steve'.".into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "message": { "type": "string", "description": "Message to send to Steve" }
            },
            "required": ["message"]
        }),
    }
}

fn steve_telemetry_def() -> ToolDef {
    ToolDef {
        name: "steve_telemetry".into(),
        description: "Capture or inspect high-resolution telemetry for Steve (Ferricula) in ~/.hyperia/telemetry/steve-events.jsonl and live TelemetryStore. Use action='mark' with a label (e.g. 'totem_snapped', 'totem_willed_back') to drop an exact-ms experiment marker plus an immediate full /status + /identity + /dream/latest snapshot; action='snapshot' for an on-demand state capture; or action='timeline' to read recent talks, marks, memory deltas, and identity shifts.".into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "action": { "type": "string", "enum": ["mark", "snapshot", "timeline", "wake"], "description": "'mark', 'snapshot', 'timeline' (default), or 'wake' (wakes Steve into Engaged mode via POST /control/wake)" },
                "label": { "type": "string", "description": "Short experiment marker label when action='mark' (e.g. 'totem_snapped')" },
                "note": { "type": "string", "description": "Optional experiment note recorded alongside the marker" },
                "limit": { "type": "integer", "description": "Max recent events to return for action='timeline' (default 50, max 500)" }
            }
        }),
    }
}

fn spoken_summary_def() -> ToolDef {
    ToolDef {
        name: "hyperia_spoken_summary".into(),
        description: "Speak a short spoken summary ALOUD on the host machine's speakers via local offline Kokoro TTS (no cloud, no consent needed). Automatically adds radio callsign framing (so do NOT include callsigns or 'over and out' in text; pass frame=false for raw speech). Great for audio summaries, voice announcements, or reading answers aloud."
            .into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "text": { "type": "string", "description": "Short summary text to speak aloud" },
                "voice": { "type": "string", "description": "Optional Kokoro English voice or blend (e.g. 'af_heart' or 'af_heart:0.6,am_adam:0.4')" },
                "speed": { "type": "number", "description": "Optional speaking speed 0.5–2.0 (default 1.0)" },
                "frame": { "type": "boolean", "description": "Default true (radio callsign preamble/sign-off); set false for raw speech" }
            },
            "required": ["text"]
        }),
    }
}

fn tool_mount_def() -> ToolDef {
    ToolDef {
        name: "tool_mount".into(),
        description: "Mount a self-contained HTML/Web app in its own dedicated Hyperia pane, a split pane inside an existing tab, or a floating sticky. \
            NEVER stacks HTML apps on top of the Hyperia chat GUI — for widgets inside the Hyperia chat pane (inline in chat output or floating at a corner/edge), use `tui_widget` or `tui_chart` instead. \n\n\
            Pass a complete HTML document (`srcdoc`) with inline CSS and JS — no external \
            scripts or stylesheets. The app can fetch its data via \
            GET /api/ghost/widget/<mount_id>/data?key=<exposed-key>, and queue actions \
            back to you via POST /api/ghost/widget/<mount_id>/action. \n\n\
            Surfaces: 'pane' opens a dedicated full Hyperia WebPane tab (default); 'split' \
            (with `split_pane` paneId/label or `split_tab` tab name + optional `direction` \
            'vertical' or 'horizontal') mounts side-by-side inside an EXISTING app tab without \
            stealing focus or creating a separate tab (e.g. splitting a clock tab to add weather); \
            'sticky' pops out as a floating sticky. \n\n\
            `exposes` is the allowlist of `data` keys the app may read (other keys are \
            rejected with 403). `permits` is the allowlist of action names the app may \
            request — these get spliced into your next turn as a [Meanwhile a widget \
            requested:] marker, you decide whether to honor them. Both default to empty \
            (display-only). Non-blocking — returns immediately. `window.__mount_id__` is \
            injected before inline scripts run."
            .into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "name":   { "type": "string", "description": "Short friendly name for the app, e.g. 'clock' or 'weather'. Used in the audit log and tab title." },
                "srcdoc": { "type": "string", "description": "Complete self-contained HTML document with inline <style> and <script>. No external <script src> or <link href> — those won't load. window.__mount_id__ is injected before scripts run." },
                "data":   { "type": "object", "description": "Map of key → JSON value the app may fetch via /widget/<id>/data?key=<key>. Optional; defaults to empty.", "additionalProperties": true },
                "exposes": { "type": "array", "items": { "type": "string" }, "description": "Allowlist of `data` keys the app may fetch. Defaults to empty (no data access)." },
                "permits": { "type": "array", "items": { "type": "string" }, "description": "Allowlist of action names the app may queue back to you. Defaults to empty (display-only)." },
                "surface": { "type": "string", "enum": ["pane", "split", "sticky"], "description": "Presentation tier: 'pane' opens a dedicated Hyperia WebPane tab (default); 'split' (or setting split_pane/split_tab) mounts side-by-side inside an existing tab; 'sticky' pops out as a floating sticky. Never stacks above the chat terminal." },
                "split_pane": { "type": "string", "description": "Optional paneId or pane label (from terminal_status) to split beside. When set, mounts the app directly into a new split inside that pane's tab." },
                "split_tab": { "type": "string", "description": "Optional tab name (e.g. 'clock') to split inside. Use with or instead of split_pane to mount side-by-side inside an existing tab." },
                "direction": { "type": "string", "enum": ["vertical", "horizontal"], "description": "Split direction when split_pane or split_tab is set: 'vertical' (left/right, default) or 'horizontal' (top/bottom)." },
                "agent_readable": { "type": "boolean", "description": "Eyes-off by default (false). Set true only when the app should opt into reporting structured state readable via tool_mount_read." }
            },
            "required": ["name", "srcdoc"]
        }),
    }
}
fn tool_mount_update_def() -> ToolDef {
    ToolDef {
        name: "tool_mount_update".into(),
        description: "Push live data updates to an already-mounted widget (`id` from tool_mount). Widgets receive updates instantaneously via `window.hyperiaWidget.onUpdate((data, version) => ...)` or `/api/ghost/widget/<id>/all`.".into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "id":     { "type": "string", "description": "Mount id returned by tool_mount (e.g. 'm-...')" },
                "data":   { "type": "object", "description": "Key-value JSON map merged into the widget's exposed data", "additionalProperties": true },
                "expose": { "type": "boolean", "description": "Automatically add new keys in `data` to the mount's `exposes` allowlist (default true)" }
            },
            "required": ["id", "data"]
        }),
    }
}

fn tool_mount_read_def() -> ToolDef {
    ToolDef {
        name: "tool_mount_read".into(),
        description: "Read structured state reported by a mounted widget via `window.hyperiaWidget.reportState(state)`. Returns 403 unless the widget was explicitly mounted with `agent_readable: true` (eyes-off by default).".into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "description": "Mount id returned by tool_mount" }
            },
            "required": ["id"]
        }),
    }
}

fn tui_chart_def() -> ToolDef {
    ToolDef {
        name: "tui_chart".into(),
        description: "Render a native TUI visualization (Unicode sparkline, horizontal bar chart, or compact aligned table) either inline inside the Ghost chat transcript (default, scrolls with chat & tool runs) or as a floating TUI overlay anchored to a corner/edge (`placement: 'float'` + `position`) without pushing the prompt down.".into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "id":        { "type": "string", "description": "Optional stable widget id so subsequent calls update this chart in place instead of appending a duplicate." },
                "title":     { "type": "string", "description": "Short chart/table title" },
                "kind":      { "type": "string", "enum": ["sparkline", "bar", "table"], "description": "Chart style: 'sparkline' (series of numbers), 'bar' (labeled horizontal bars), or 'table' (headers + rows)" },
                "unit":      { "type": "string", "description": "Optional unit suffix (e.g. '%', 'ms', 'KB')" },
                "values":    { "type": "array", "items": { "type": "number" }, "description": "Numeric series for 'sparkline'" },
                "items":     { "type": "array", "items": { "type": "object", "properties": { "label": { "type": "string" }, "value": { "type": "number" } } }, "description": "Labeled bars [{label, value}] for 'bar'" },
                "headers":   { "type": "array", "items": { "type": "string" }, "description": "Column headers for 'table'" },
                "rows":      { "type": "array", "items": { "type": "array", "items": { "type": "string" } }, "description": "Row cells for 'table'" },
                "placement": { "type": "string", "enum": ["inline", "float"], "description": "'inline' renders inside the scrollable chat/prompt output (default); 'float' overlays a corner/edge without shifting the prompt." },
                "position":  { "type": "string", "enum": ["top-left", "top-middle", "top-right", "left-middle", "right-middle", "bottom-left", "bottom-middle", "bottom-right"], "description": "Anchor slot when floating (implies placement='float'). Default 'top-right'." }
            },
            "required": ["title", "kind"]
        }),
    }
}

fn tui_widget_def() -> ToolDef {
    ToolDef {
        name: "tui_widget".into(),
        description: "Mount, update, or close a native TUI widget/app inside the Hyperia pane without ever pushing the prompt off-screen. \
            Use `placement: 'inline'` (default) to load a framed TUI app directly inside the scrollable chat/prompt output alongside messages and tool runs (re-calling with the same `id` updates it in place). \
            Use `placement: 'float'` with `position` (`top-left`, `top-middle`, `top-right`, `left-middle`, `right-middle`, `bottom-left`, `bottom-middle`, `bottom-right`) for a floating TUI overlay box anchored cleanly above the prompt shelf. \
            LIVE CLOCK / DATE TOKENS: lines support live client-side tokens evaluated every second by Hyperia's TUI (`{{time_12}}`, `{{time_24}}`, `{{time_short}}`, `{{date}}`, `{{iso_date}}`, `{{weekday}}`, `{{epoch}}`). For a live ticking clock inside the Hyperia pane (e.g. 'clock in the top right in hyperia pane'), call `tui_widget(id=\"clock\", title=\"Clock\", placement=\"float\", position=\"top-right\", lines=[\"{{time_12}}\", \"{{date}}\"])` directly — do NOT open a separate WebPane tab or sticky note! \
            Pass `action: 'close'` with `id` to dismiss a widget."
            .into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "id":        { "type": "string", "description": "Optional stable widget id (e.g. 'clock', 'weather', 'cpu'). Re-using an id updates the existing widget in place; omit to auto-generate." },
                "action":    { "type": "string", "enum": ["upsert", "close"], "description": "'upsert' (default) mounts or updates the widget; 'close' removes it by id." },
                "title":     { "type": "string", "description": "Short widget title shown in the frame header." },
                "lines":     { "type": "array", "items": { "type": "string" }, "description": "Lines of TUI text / Unicode art / metrics to display inside the widget." },
                "content":   { "type": "string", "description": "Alternative newline-delimited string body if not passing `lines`." },
                "placement": { "type": "string", "enum": ["inline", "float"], "description": "'inline' loads inside the chat/prompt scrollback (default); 'float' floats at `position` above the prompt shelf." },
                "position":  { "type": "string", "enum": ["top-left", "top-middle", "top-right", "left-middle", "right-middle", "bottom-left", "bottom-middle", "bottom-right"], "description": "Floating anchor position (setting `position` automatically enables placement='float')." },
                "width":     { "type": "integer", "description": "Optional preferred column width for floating widgets (clamped to viewport)." }
            }
        }),
    }
}

fn toolbox_ls_def() -> ToolDef {
    ToolDef {
        name: "toolbox_ls".into(),
        description: "List or search the current directory's evolving toolbox: approved Rust `fn_*` compute functions, saved workspace apps (with declarative Ollaya manifests), and promoted global tools. Works even when authoring (`create` door) is closed.".into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "query": { "type": "string", "description": "Optional Lume BM25 keyword search across directory & global tools/apps." }
            }
        }),
    }
}

fn toolbox_run_app_def() -> ToolDef {
    ToolDef {
        name: "toolbox_run_app".into(),
        description: "Launch a saved workspace app by `id` from `toolbox_ls`. Deterministically hydrates its declared read-only `requires` broker feeds and opens it on its declared surface (WebPane, split, sticky, or returns TUI lines/position).".into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "description": "Saved app id from toolbox_ls" },
                "split_pane": { "type": "string", "description": "Optional paneId/label when launching a web_split app" },
                "split_tab": { "type": "string", "description": "Optional tab name when launching a web_split app" }
            },
            "required": ["id"]
        }),
    }
}

fn evolve_publish_def() -> ToolDef {
    ToolDef {
        name: "evolve_publish".into(),
        description: "Create (`base_rev: 0`) or update (`base_rev: current_rev`) a pure, sandboxed directory-scoped Rust function (`fn_<name>`) via the isolated `evolve-mcp` worker. Replays all previously saved regression cases + new cases; failed builds preserve the last good revision untouched.".into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "name": { "type": "string", "description": "Snake-case name (e.g. 'bind_conflict' or 'fn_bind_conflict')" },
                "base_rev": { "type": "integer", "description": "0 to create a new function, or the exact current approved_rev to update." },
                "description": { "type": "string", "description": "Clear description of what this pure transform does." },
                "source": { "type": "string", "description": "Pure Rust function body (UTF-8 input -> UTF-8 output; no fs/network/secrets)." },
                "cases": {
                    "type": "array",
                    "description": "Synthetic regression test cases [{input, expected_exact?, expected_contains?}].",
                    "items": {
                        "type": "object",
                        "properties": {
                            "input": { "type": "string" },
                            "expected_exact": { "type": "string" },
                            "expected_contains": { "type": "string" }
                        },
                        "required": ["input"]
                    }
                }
            },
            "required": ["name", "description", "source"]
        }),
    }
}

fn evolve_rollback_def() -> ToolDef {
    ToolDef {
        name: "evolve_rollback".into(),
        description: "Roll back a directory-scoped `fn_*` tool to its previous approved revision and bump the workspace catalog generation.".into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "name": { "type": "string", "description": "Function name (e.g. 'fn_bind_conflict')" }
            },
            "required": ["name"]
        }),
    }
}

fn evolve_delete_def() -> ToolDef {
    ToolDef {
        name: "evolve_delete".into(),
        description: "Delete a directory-scoped `fn_*` tool or saved workspace app (`kind: 'rust_fn' | 'app'`) and immediately invalidate sibling sessions.".into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "kind": { "type": "string", "enum": ["rust_fn", "app"], "description": "'rust_fn' (default) or 'app'" },
                "name": { "type": "string", "description": "Function name (`fn_*`) or saved app id" }
            },
            "required": ["name"]
        }),
    }
}

fn toolbox_save_app_def() -> ToolDef {
    ToolDef {
        name: "toolbox_save_app".into(),
        description: "Persist a reusable workspace app manifest (`tui_inline`, `tui_float`, `tui_pane`, `web_pane`, `web_split`, or `sticky`) into the current directory's toolbox so future sessions and Ollaya (offline zero-arg router) can relaunch and hydrate it automatically.".into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "description": "Optional stable slug id (derived from name if omitted)" },
                "name": { "type": "string", "description": "Human-friendly app title" },
                "description": { "type": "string", "description": "What this app shows or does (indexed for Lume & Ollaya routing)" },
                "examples": { "type": "array", "items": { "type": "string" }, "description": "Example natural-language utterances that should trigger this app" },
                "kind": { "type": "string", "enum": ["tui_inline", "tui_float", "tui_pane", "web_pane", "web_split", "sticky"], "description": "Target presentation surface (HTML apps never stack above chat)" },
                "default_position": { "type": "string", "description": "Default anchor for tui_float (e.g. 'top-right', 'bottom-right')" },
                "srcdoc": { "type": "string", "description": "Self-contained HTML for web_pane / web_split / sticky apps" },
                "lines": { "type": "array", "items": { "type": "string" }, "description": "TUI lines (may include live {{time_12}}/{{date}} tokens) for tui_* apps" },
                "requires": { "type": "array", "items": { "type": "string" }, "description": "Named read-only broker feeds to hydrate on launch (e.g. telemetry.summary, lume.status, web_index.bookmarks, panes.status, workspace.sessions)" },
                "agent_readable": { "type": "boolean", "description": "Eyes-off by default (false)" }
            },
            "required": ["name", "kind"]
        }),
    }
}

fn toolbox_share_def() -> ToolDef {
    ToolDef {
        name: "toolbox_share".into(),
        description: "Share a pinned copy of an approved workspace `fn_*` tool or saved app to another workspace directory or promote it to 'global' (rebuilds independently; never auto-mutates other projects).".into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "kind": { "type": "string", "enum": ["rust_fn", "app"], "description": "'rust_fn' or 'app'" },
                "name": { "type": "string", "description": "Function name or app id in the current workspace" },
                "target_workspace": { "type": "string", "description": "Target directory path or 'global' to promote globally" }
            },
            "required": ["kind", "name", "target_workspace"]
        }),
    }
}

fn toolbox_export_mcp_def() -> ToolDef {
    ToolDef {
        name: "toolbox_export_mcp".into(),
        description: "Export the current directory's approved `fn_*` tools as a version-pinned Project MCP Server descriptor for Nemesis8 containers (zero host secrets embedded).".into(),
        input_schema: serde_json::json!({ "type": "object", "properties": {} }),
    }
}

fn builtin_tool_defs() -> Vec<ToolDef> {
    let defs: Vec<serde_json::Value> = serde_json::from_value(serde_json::json!([
        {
            "name": "terminal_keys",
            "description": "Send explicit terminal-control keys under drive permission. No implicit Enter is added. Retained approval executes automatically; inspect delivery_status. Use pane_send for agent text.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "interrupt": {"type": "boolean", "description": "Explicitly bypass human focus for this control input"},
                    "idempotency_key": {"type": "string", "description": "Reuse on retries of the same operation"},
                    "keys": { "type": "string", "description": "Keystrokes to type (e.g. \"ls -la\\n\")" },
                    "window": { "type": "integer", "description": "Window id (optional)" },
                    "tab": { "type": "string", "description": "Tab name (optional)" },
                    "pane": { "type": "string", "description": "Pane identifier from terminal_status: use the pane label when present, otherwise use paneId (optional)" }
                },
                "required": ["keys"]
            }
        },
        {
            "name": "terminal_cd",
            "description": "Change the working directory of a shell. If a foreground process is running, the change is queued and applied automatically when the shell returns to the prompt. If the shell is idle, it is applied immediately. Only works on local shells.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Absolute path to the directory to switch to" },
                    "window": { "type": "integer", "description": "Window id (optional)" },
                    "tab": { "type": "string", "description": "Tab name (optional)" },
                    "pane": { "type": "string", "description": "Pane identifier from terminal_status: use the pane label when present, otherwise use paneId (optional)" }
                },
                "required": ["path"]
            }
        },
        {
            "name": "terminal_run",
            "description": "Run a command only at a verified open shell prompt. Returns retained operation state; approval executes automatically. Agent input uses pane_send. Inspect delivery_status and terminal_screen for outcome.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "window": {
                        "type": "integer"
                    },
                    "tab": {
                        "type": "string"
                    },
                    "pane": {
                        "type": "string"
                    },
                    "command": {
                        "type": "string"
                    },
                    "submit": {
                        "type": "boolean"
                    },
                    "idempotency_key": {
                        "type": "string",
                        "description": "Requester-scoped key for an identical retry."
                    }
                },
                "required": [
                    "command"
                ]
            }
        },
        {
            "name": "pane_send",
            "description": "Send text directly to a supported agent pane with recipient message permission. Protects human focus, requires no agent idle silence, and retains before approval. Submitted is not read.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "window": {
                        "type": "integer"
                    },
                    "tab": {
                        "type": "string"
                    },
                    "pane": {
                        "type": "string"
                    },
                    "text": {
                        "type": "string"
                    },
                    "submit": {
                        "type": "boolean"
                    },
                    "idempotency_key": {
                        "type": "string",
                        "description": "Requester-scoped key for an identical retry."
                    }
                },
                "required": [
                    "pane",
                    "text"
                ]
            }
        },
        {
            "name": "pane_bind",
            "description": "Bind your authenticated persistent agent identity to a pane with its pane credential or human approval.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "pane": {
                        "type": "string"
                    },
                    "pane_token": {
                        "type": "string"
                    }
                },
                "required": [
                    "pane"
                ]
            }
        },
        {
            "name": "delivery_status",
            "description": "Get your retained operation's state. Do not repeat uncertain input with a new key.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "id": {
                        "type": "string"
                    }
                },
                "required": [
                    "id"
                ]
            }
        },
        {
            "name": "msg_send",
            "description": "Store mail for an explicit pane or registered agent. Recipient ACL and retained approval apply; a short notice announces mail to eligible agents.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "window": {
                        "type": "integer"
                    },
                    "tab": {
                        "type": "string"
                    },
                    "pane": {
                        "type": "string"
                    },
                    "to_label": {
                        "type": "string"
                    },
                    "subject": {
                        "type": "string"
                    },
                    "body": {
                        "type": "string"
                    },
                    "idempotency_key": {
                        "type": "string",
                        "description": "Requester-scoped key for an identical retry."
                    }
                },
                "required": [
                    "body"
                ]
            }
        },
        {
            "name": "msg_inbox",
            "description": "Preview your authenticated inbox without changing read state.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "unread_only": {
                        "type": "boolean"
                    },
                    "limit": {
                        "type": "integer"
                    }
                }
            }
        },
        {
            "name": "msg_check",
            "description": "Fetch unread mail and acknowledge exactly the messages returned.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "limit": {
                        "type": "integer"
                    }
                }
            }
        },
        {
            "name": "msg_read",
            "description": "Acknowledge one message addressed to your authenticated mailbox.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "id": {
                        "type": "string"
                    }
                },
                "required": [
                    "id"
                ]
            }
        },
        {
            "name": "msg_search",
            "description": "Search your sent or received mail without changing read state.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "q": {
                        "type": "string"
                    },
                    "box": {
                        "type": "string",
                        "enum": [
                            "sent",
                            "received",
                            "all"
                        ]
                    },
                    "limit": {
                        "type": "integer"
                    }
                }
            }
        },
        {
            "name": "terminal_split",
            "description": "Split a pane into two — a shell by default, or a web/widget pane when you pass `url`. Pass `cwd` to spawn a new shell directly in a target directory. Pass `pane` (friendly pane name like 'Domestic Albatross', 8-char paneId prefix, or full paneId from terminal_status) to split beside a neighbor without stealing focus; avoid splitting Ghost's own pane when laying out worker panes.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "direction": { "type": "string", "enum": ["vertical", "horizontal"], "description": "'vertical' (left/right, default) or 'horizontal' (top/bottom)." },
                    "pane": { "type": "string", "description": "Target pane name, 8-char paneId prefix, or full paneId from terminal_status to split beside." },
                    "tab": { "type": "string", "description": "Target tab name (e.g. 'clock') or index from terminal_status." },
                    "window": { "type": "integer", "description": "Target window index from terminal_status." },
                    "cwd": { "type": "string", "description": "Optional starting working directory for the newly spawned shell pane." },
                    "url": { "type": "string", "description": "Optional URL to open as a WebPane in the new split (e.g. 'https://...' or '/api/ghost/widget/<mount_id>/page'). When set, profile/command/cwd are ignored." },
                    "profile": { "type": "string", "description": "Optional shell profile name for a shell split (ignored when url is set)." },
                    "command": { "type": "string", "description": "Optional startup command for a shell split (ignored when url is set)." },
                    "label": { "type": "string", "description": "Legacy alias for `pane`." }
                }
            }
        },
        {
            "name": "workspace_list",
            "description": "List saved named Hyperia window/tab/split layout snapshots (newest first) from ~/.hyperia/workspaces/.",
            "input_schema": {
                "type": "object",
                "properties": {}
            }
        },
        {
            "name": "workspace_save",
            "description": "Save the current Hyperia window/tab/split layout (geometry, tabs, splits, pane profiles + cwds, web panes) as a named snapshot so it can be restored in one call after a restart.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Snapshot name (e.g. 'trawl-mesh')." },
                    "overwrite": { "type": "boolean", "description": "Replace existing snapshot with the same name (default false)." }
                },
                "required": ["name"]
            }
        },
        {
            "name": "workspace_restore",
            "description": "Restore a saved named Hyperia layout snapshot additively into new window(s) (never touches existing panes or executes saved commands; consent-gated).",
            "input_schema": {
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Saved snapshot name from workspace_list." }
                },
                "required": ["name"]
            }
        },
        {
            "name": "terminal_focus",
            "description": "Direct the human's attention to a pane — use this only when you want the human to look at a specific pane. Do NOT use this as a routing step before terminal_keys, terminal_run, or terminal_split; those tools address panes directly without needing a focus change.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "window": { "type": "integer" },
                    "tab": { "type": "string" },
                    "pane": { "type": "string" }
                }
            }
        },
        {
            "name": "terminal_rename",
            "description": "Rename a tab.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "New tab name" },
                    "window": { "type": "integer" },
                    "tab": { "type": "string" }
                },
                "required": ["name"]
            }
        },
        {
            "name": "terminal_where_pane",
            "description": "Describe the spatial relationship between two panes — e.g. 'pane b is below and to the right of pane a'. Pass pane identifiers from terminal_status. Use pane labels when present; otherwise use paneId.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "a": { "type": "string", "description": "Label of the reference pane (e.g. 'a')" },
                    "b": { "type": "string", "description": "Label of the pane to locate relative to a (e.g. 'b')" }
                },
                "required": ["a", "b"]
            }
        },
        {
            "name": "terminal_new_window",
            "description": "Open a new Hyperia window (separate OS window). Use terminal_status after to get its window id for targeting. Use this when the user wants a separate window, not just a new tab.",
            "input_schema": { "type": "object", "properties": {} }
        },
        {
            "name": "terminal_set_window_size",
            "description": "Resize a Hyperia window to exact pixel dimensions (width/height). Use for 'make the window wider/taller/1200 tall' requests. Omit window to resize the focused window; get window ids from terminal_status. To double the width, read the current size from terminal_status first.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "window": { "type": "integer", "description": "Window id from terminal_status. Omit for the focused window." },
                    "width": { "type": "integer", "description": "New window width in pixels" },
                    "height": { "type": "integer", "description": "New window height in pixels" }
                },
                "required": ["width", "height"]
            }
        },
        {
            "name": "terminal_new_tab",
            "description": "Open a new tab. Use 'profile' to start a specific shell (e.g. 'WSL', 'PowerShell', 'Command Prompt') — get the exact name from terminal_status profiles[]. Omit profile to use the default shell. 'command' types a startup command into the new shell after it opens.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "profile": { "type": "string", "description": "Shell profile name from terminal_status profiles[] (e.g. 'WSL', 'Command Prompt'). Use this to open a specific shell." },
                    "command": { "type": "string", "description": "Command to run after the shell opens" }
                }
            }
        },
        {
            "name": "terminal_close",
            "description": "Close a pane/tab. Always call terminal_status first to get the uid of the tab you want to close, then pass that uid. Without a uid it closes whatever is currently focused — which is often the wrong tab.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "uid": { "type": "string", "description": "Session uid from terminal_status — identifies exactly which tab to close" }
                }
            }
        },
        {
            "name": "terminal_status",
            "description": "Get the current state of all windows, tabs, and panes.",
            "input_schema": { "type": "object", "properties": {} }
        },
        {
            "name": "change_directory",
            "description": "Switch the active working directory for this Hyperia Ghost session and update the Sessions picker card with that directory's saved local-agent sessions. Pass an absolute path or ~/... path.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Target directory path on the host (absolute or ~/...)" }
                },
                "required": ["path"]
            }
        },
        {
            "name": "terminal_screen",
            "description": "Read a terminal pane's visible screen deterministically. Defaults to view=\"square\" (bottom min(rows, cols) lines — avoids dumping huge tall panes), or pass view=\"full\", lines=N, or scrollback=true (off by default).",
            "input_schema": {
                "type": "object",
                "properties": {
                    "view": { "type": "string", "description": "\"square\" (default) or \"full\" visible viewport height." },
                    "lines": { "type": "integer", "description": "Explicit number of bottom lines (visible screen, or up to 2000 with scrollback=true)." },
                    "scrollback": { "type": "boolean", "description": "Default false. Set true to include scrollback history." },
                    "window": { "type": "integer" },
                    "tab": { "type": "string" },
                    "pane": { "type": "string" }
                }
            }
        },
        {
            "name": "file_read",
            "description": "Read a file from disk.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "File path to read" },
                    "max_lines": { "type": "integer", "description": "Max lines (default 200)" }
                },
                "required": ["path"]
            }
        },
        {
            "name": "file_write",
            "description": "Write content to a file.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "content": { "type": "string" },
                    "append": { "type": "boolean", "description": "Append instead of overwrite" }
                },
                "required": ["path", "content"]
            }
        },
        {
            "name": "sticky_note_create",
            "description": "Create a sticky note. The note appears as a floating window. Optionally specify position and size.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "text": { "type": "string", "description": "Note content" },
                    "x": { "type": "integer", "description": "X position (optional)" },
                    "y": { "type": "integer", "description": "Y position (optional)" },
                    "width": { "type": "integer", "description": "Width in pixels (optional)" },
                    "height": { "type": "integer", "description": "Height in pixels (optional)" }
                },
                "required": ["text"]
            }
        },
        {
            "name": "sticky_note_create_code",
            "description": "Open a source file as a code-highlighted sticky note. The note reads directly from disk — it is a window into the file, not a copy. IMPORTANT: You MUST provide a verified absolute path. Do NOT guess paths — use terminal_run (e.g. 'pwd' or 'ls') or file_read to confirm the exact path before calling this tool. The sidecar will reject the call with an error if the file does not exist.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "file_path": { "type": "string", "description": "Absolute path to the source file on disk" },
                    "theme": { "type": "string", "enum": ["dark", "light"], "description": "dark (default) or light code theme" },
                    "x": { "type": "integer", "description": "X position (optional)" },
                    "y": { "type": "integer", "description": "Y position (optional)" },
                    "width": { "type": "integer", "description": "Width in pixels (optional; defaults relative to screen size)" },
                    "height": { "type": "integer", "description": "Height in pixels (optional; defaults relative to screen size)" }
                },
                "required": ["file_path"]
            }
        },
        {
            "name": "sticky_note_list",
            "description": "List all sticky notes. Returns their ids, text content, and position.",
            "input_schema": { "type": "object", "properties": {} }
        },
        {
            "name": "sticky_note_close",
            "description": "Close (hide) a sticky note by id. Does not delete it.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "Note id from note_list" }
                },
                "required": ["id"]
            }
        },
        {
            "name": "sticky_note_update",
            "description": "Update a sticky note: `text` replaces its prompt, `result` replaces its result. Changing `text` on a note with an armed run is refused (409).",
            "input_schema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "Note id from note_list" },
                    "text": { "type": "string", "description": "New note content (the prompt)" },
                    "result": { "type": "string", "description": "New result (replaces the previous one)" }
                },
                "required": ["id"]
            }
        },
        {
            "name": "sticky_note_delete",
            "description": "Permanently delete a sticky note by id.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "Note id from note_list" }
                },
                "required": ["id"]
            }
        },
        {
            "name": "web_fetch",
            "description": "Fetch a URL. For HTML pages, returns ONLY the clean Markdown version by default (converted via grub-md). If you truly need raw HTML source (`raw_source: true`), you MUST provide a concrete `reason` explaining why the Markdown version is insufficient, and the human must approve it.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "url": { "type": "string" },
                    "method": { "type": "string", "enum": ["GET", "POST", "PUT", "DELETE"] },
                    "body": { "type": "string" },
                    "headers": { "type": "object" },
                    "raw_source": { "type": "boolean", "description": "Default false (Markdown only for HTML). Set true ONLY when raw HTML source is strictly necessary — requires `reason` and human approval." },
                    "reason": { "type": "string", "description": "Required when `raw_source: true`: explain why the Markdown version is not enough." }
                },
                "required": ["url"]
            }
        },
        {
            "name": "web_save",
            "description": "Save and ★ bookmark a URL (or an open WebPane's live DOM) as clean Markdown into Hyperia's local Lume web archive.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "URL to fetch and save (omit to capture the active WebPane)" },
                    "pane": { "type": "string", "description": "Optional WebPane paneId to capture live DOM from" },
                    "tags": { "type": "array", "items": { "type": "string" }, "description": "Optional tags (e.g. ['rust', 'hn'])" },
                    "collection": { "type": "string", "description": "Optional @collection name" },
                    "bookmark": { "type": "boolean", "description": "Mark ★ Bookmarked (default true)" }
                }
            }
        },
        {
            "name": "web_crawl",
            "description": "Bounded crawl of a URL into Hyperia's local Lume web archive (SSRF-guarded, content-hash deduped). Set outbound_links=true for link aggregators like news.ycombinator.com to index linked articles.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "Root URL to crawl" },
                    "depth": { "type": "integer", "description": "Link depth (default 1, max 3)" },
                    "limit": { "type": "integer", "description": "Max pages to fetch (default 15, max 100)" },
                    "outbound_links": { "type": "boolean", "description": "True to follow external article links (e.g. HN); false for same-host docs" },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "collection": { "type": "string" },
                    "bookmark_root": { "type": "boolean", "description": "Bookmark the root URL too" }
                },
                "required": ["url"]
            }
        },
        {
            "name": "web_search",
            "description": "Search Hyperia's local Lume archive of saved ★ bookmarks and crawled pages using powermarks (#tag, @collection, ~id, domain:x, bookmarked:true, +today/+lastweek/+last3d, ^saved_at=desc) plus free-text BM25.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Powermark + free-text query (e.g. 'rust #hn +today' or 'bookmarked:true')" }
                },
                "required": ["query"]
            }
        },
        {
            "name": "web_read",
            "description": "Read the clean saved Markdown body of a page from Hyperia's local web archive by ~id or URL.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "Saved page ~id or URL" }
                },
                "required": ["id"]
            }
        },
        {
            "name": "telemetry_query",
            "description": "Query live structured Hyperia host telemetry: window/pane rollups, OTLP numeric metrics series (`POST /otel/v1/metrics`), and read-only Lume TI SQL (`kind: 'lume_sql'`). Always pair visual telemetry panes with structured queries.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "enum": ["summary", "metrics", "lume_sql"], "description": "'summary' (default: rollups + metric series + Lume status), 'metrics' (filtered OTLP numeric series), or 'lume_sql' (read-only Lume TI SQL)" },
                    "name": { "type": "string", "description": "Optional substring filter on metric name (e.g. 'cpu', 'lines_of_code')" },
                    "service": { "type": "string", "description": "Optional substring filter on OTLP service.name / container name" },
                    "pane": { "type": "string", "description": "Optional pane UID or prefix filter" },
                    "since_ms": { "type": "integer", "description": "Optional epoch-ms lower bound" },
                    "limit": { "type": "integer", "description": "Max raw samples to return (default 50..200)" },
                    "sql": { "type": "string", "description": "Read-only SELECT/WITH/SHOW/EXPLAIN query when kind='lume_sql'" }
                }
            }
        },
        {
            "name": "session_report",
            "description": "Save the current session's full tool call log to a file for analysis. Captures all tool calls, inputs, outputs, and text responses from this run. Saves to ~/.hyperia/reports/ by default. Use this when something went wrong, to capture a bug report, or to save a record of complex work.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "note": { "type": "string", "description": "Optional note to include at the top of the report (e.g. 'agent looped on terminal_screen', 'new feature test')" },
                    "path": { "type": "string", "description": "Override output file path. Defaults to ~/.hyperia/reports/YYYY-MM-DD-HH-MM.json" }
                }
            }
        },
        {
            "name": "tab_snapshot",
            "description": "Get the visible screen content of every pane across all windows and tabs in one shot.",
            "input_schema": {
                "type": "object",
                "properties": {}
            }
        },
        {
            "name": "shell_state",
            "description": "Check the state of all panes (idle, running, dialog). Returns window/tab/pane for each.",
            "input_schema": {
                "type": "object",
                "properties": {}
            }
        },
        {
            "name": "shell_confirm",
            "description": "Auto-handle common shell prompts — y/n, trust dialogs, continue prompts. Target a specific pane with window/tab/pane, or omit to scan the active pane.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "window": { "type": "integer" },
                    "tab": { "type": "string" },
                    "pane": { "type": "string" }
                }
            }
        },
        {
            "name": "terminal_ui_key",
            "description": "Send a UI-level keypress (e.g. Escape, Tab, arrow keys) to the Hyperia window — not to the terminal PTY. Use for navigating Hyperia's own UI.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "key_code": { "type": "string", "description": "Key code e.g. 'Escape', 'Tab', 'ArrowUp'" },
                    "modifiers": { "type": "array", "items": { "type": "string" }, "description": "Modifier keys e.g. ['ctrl'], ['shift']" },
                    "window": { "type": "integer" },
                    "tab": { "type": "string" },
                    "pane": { "type": "string" }
                },
                "required": ["key_code"]
            }
        },
        {
            "name": "auto_describe",
            "description": "Auto-describe a pane's content using local ollama. Generates a short description and stores it on the tab.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "window": { "type": "integer" },
                    "tab": { "type": "string" },
                    "pane": { "type": "string" }
                }
            }
        },
        {
            "name": "terminal_web_reload",
            "description": "Reload/refresh a web pane page in Hyperia. Address panes with window/tab/pane.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "window": { "type": "integer", "description": "Window id from terminal_status (optional)" },
                    "tab": { "type": "string", "description": "Tab name from terminal_status (optional)" },
                    "pane": { "type": "string", "description": "Pane label within the tab, e.g. 'a' or 'b' (optional)" }
                }
            }
        },
        {
            "name": "terminal_web_click",
            "description": "Click an element inside a web pane page. You can specify a text query (fuzzy case-insensitive match e.g. 'log in') or a CSS selector (e.g. 'button.submit'). Address panes with window/tab/pane.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "text": { "type": "string", "description": "Text to find and click on the page (case-insensitive fuzzy match)" },
                    "selector": { "type": "string", "description": "CSS selector to click on instead (optional)" },
                    "window": { "type": "integer", "description": "Window id from terminal_status (optional)" },
                    "tab": { "type": "string", "description": "Tab name from terminal_status (optional)" },
                    "pane": { "type": "string", "description": "Pane label within the tab, e.g. 'a' or 'b' (optional)" }
                }
            }
        },
        {
            "name": "web_pane_content",
            "description": "Read the CURRENT page of a web pane as clean reader-mode MARKDOWN (default and preferred). Returns JSON {success, url, title, markdown}: `url` is the LIVE location.href, `title` is document.title, `markdown` is clean Markdown converted from the rendered DOM by grub-md (nav/footer/ads stripped). Always read the Markdown version instead of scraping via web_pane_eval. Only set `raw_source: true` if you genuinely need raw HTML — doing so requires a concrete `reason` explaining why Markdown is insufficient AND requires human approval.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "window": { "type": "integer", "description": "Window id from terminal_status (optional)" },
                    "tab": { "type": "string", "description": "Tab name from terminal_status (optional)" },
                    "pane": { "type": "string", "description": "Pane label or paneId from terminal_status (optional)" },
                    "raw_source": { "type": "boolean", "description": "Default false (Markdown only). Set true ONLY if raw HTML source is strictly needed — requires `reason` and human approval." },
                    "reason": { "type": "string", "description": "Required when `raw_source: true`: explain why the Markdown version is not sufficient." }
                }
            }
        },
        {
            "name": "web_pane_eval",
            "description": "Execute JavaScript inside a web pane. PERMISSION-GATED: ALWAYS requires human approval. Do NOT use web_pane_eval to read or scrape page text — read the Markdown version with `web_pane_content` (or `web_save`/`web_read`) instead. You MUST pass a concrete `reason` explaining why reading the Markdown version is insufficient and why running JavaScript inside the page is strictly necessary.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "js": { "type": "string", "description": "JavaScript code string to evaluate" },
                    "reason": { "type": "string", "description": "REQUIRED: explain why the Markdown version (web_pane_content) is insufficient and why running JS in the page is necessary (shown to the human in the approval prompt)." },
                    "window": { "type": "integer", "description": "Window id from terminal_status (optional)" },
                    "tab": { "type": "string", "description": "Tab name from terminal_status (optional)" },
                    "pane": { "type": "string", "description": "Pane label or paneId from terminal_status (optional)" }
                },
                "required": ["js", "reason"]
            }
        },
        {
            "name": "web_pane_mouse",
            "description": "Move or click at a pixel coordinate in a web pane, with a 👻 ghost cursor that visibly GLIDES to the spot so the human can watch you act. action='move' just glides the ghost there; action='click' glides then fires the full pointer/mouse event sequence on the element at (x,y). Coordinates are CSS pixels from the top-left of the page viewport (use web_pane_content / web_pane_eval with getBoundingClientRect to find them). Returns JSON {success, action, x, y, target, text}. Address panes with window/tab/pane.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "x": { "type": "integer", "description": "X coordinate in CSS pixels" },
                    "y": { "type": "integer", "description": "Y coordinate in CSS pixels" },
                    "action": { "type": "string", "enum": ["move", "click"], "description": "Whether to just move ('move') or click ('click', default)" },
                    "window": { "type": "integer", "description": "Window id from terminal_status (optional)" },
                    "tab": { "type": "string", "description": "Tab name from terminal_status (optional)" },
                    "pane": { "type": "string", "description": "Pane label within the tab, e.g. 'a' or 'b' (optional)" }
                },
                "required": ["x", "y"]
            }
        },
        {
            "name": "open_web_pane",
            "description": "Open a URL in a new web pane tab. Opens a dedicated browser tab inside Hyperia showing the given URL. Use this to show documentation, dashboards, search results, or any web content. Example: open_web_pane with url='https://google.com'",
            "input_schema": {
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "Full URL to open (https://...)" }
                },
                "required": ["url"]
            }
        },
        {
            "name": "open_settings",
            "description": "Report where Hyperia's native TUI configuration lives (/config, /provider, /hertz, /services). Note: there is no separate HTML Settings popup window.",
            "input_schema": {
                "type": "object",
                "properties": {}
            }
        }
    ]))
    .unwrap();

    defs.into_iter()
        .map(|v| serde_json::from_value(v).unwrap())
        .collect()
}

fn help_def() -> ToolDef {
    ToolDef {
        name: "help".into(),
        description: "Return a short markdown summary of what the configuration agent can do for the user. \
            Call this when the user opens the settings panel and says something like 'hello', 'hi', \
            'what do I do', 'help', 'what can you do', or anything else that signals they don't know \
            where to start. After calling, narrate the highlights in your own words and ask what \
            they want to do first."
            .into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {}
        }),
    }
}

fn help_text() -> String {
    [
        "## What I can do for you",
        "",
        "- **Change your model** — say *change my model* and I'll show you the providers (Anthropic, OpenAI, Ollama) and the models under each. Pick one and I'll save it.",
        "- **Configure ferricula** — your memory backend. Tell me the URL (or that you want it local in Docker) and I'll set it.",
        "- **Run doctor** — I'll probe whether your token is set, whether ferricula is reachable, whether Ollama is running, etc., and tell you what's missing.",
        "- **Bring up local services in Docker** — I can run `docker run`/`docker compose` for you to spin up ferricula or other Hyperia services (tightly scoped — no general terminal access).",
        "- **Read or set anything in your config**. Just ask: *set my font size to 16*, *what's my agent model*, etc.",
        "- **Set your default terminal profile** — *make WSL my default* and I'll persist it.",
        "",
        "Try one of these to start: *check my setup*, *change my model*, *what's my current config*.",
    ]
    .join("\n")
}

fn doctor_def() -> ToolDef {
    ToolDef {
        name: "doctor".into(),
        description: "Run a readiness probe across Hyperia's prerequisites and return a \
            structured JSON report. Checks: nemesis8 binary on disk; ferricula memory \
            reachability + memory count; ollama running + installed models; host platform + arch. \
            Call this at the start of a configuration conversation to decide what to ask the user next."
            .into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {}
        }),
    }
}

/// Probe Hyperia's prerequisites and return a JSON report. Each sub-probe
/// has its own tight timeout; the function returns when the slowest probe
/// finishes (or its timeout fires).
pub async fn run_doctor() -> serde_json::Value {
    let (nemesis, ferricula, ollama) = tokio::join!(
        probe_nemesis(),
        probe_ferricula(),
        probe_ollama(),
    );
    serde_json::json!({
        "nemesis": nemesis,
        "ferricula": ferricula,
        "ollama": ollama,
        "platform": {
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
        },
    })
}

fn read_hyperia_config() -> Option<serde_json::Value> {
    let path = crate::util::shared_config_path()?;
    let data = std::fs::read_to_string(&path).ok()?;
    serde_json::from_str(&data).ok()
}

async fn probe_nemesis() -> serde_json::Value {
    // Look for the binary in PATH and a few common install locations.
    let exe_name = if cfg!(windows) { "nemesis8.exe" } else { "nemesis8" };
    let mut candidates: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(home) = std::env::var(if cfg!(windows) { "USERPROFILE" } else { "HOME" }) {
        candidates.push(std::path::PathBuf::from(&home).join(".nemesis8").join(exe_name));
        candidates.push(std::path::PathBuf::from(&home).join("bin").join(exe_name));
    }
    if cfg!(windows) {
        candidates.push(std::path::PathBuf::from("C:\\Program Files\\Nemesis8").join(exe_name));
    } else {
        candidates.push(std::path::PathBuf::from("/usr/local/bin").join(exe_name));
        candidates.push(std::path::PathBuf::from("/opt/homebrew/bin").join(exe_name));
    }
    // PATH lookup
    if let Ok(path_env) = std::env::var("PATH") {
        let sep = if cfg!(windows) { ';' } else { ':' };
        for dir in path_env.split(sep) {
            candidates.push(std::path::PathBuf::from(dir).join(exe_name));
        }
    }
    for p in &candidates {
        if p.exists() {
            return serde_json::json!({
                "installed": true,
                "path": p.to_string_lossy(),
            });
        }
    }
    serde_json::json!({ "installed": false })
}

// probe_shivvr removed — shivvr is configured inside ferricula now, so the
// ferricula probe is the single source of truth for the embedding pipeline.

async fn probe_ferricula() -> serde_json::Value {
    let fc_cfg = super::ferricula::load_ferricula_config();
    let url = if fc_cfg.url.is_empty() {
        "http://127.0.0.1:18875".to_string()
    } else {
        fc_cfg.url.clone()
    };
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(2))
        .build()
        .unwrap_or_default();
    let mut req = client.get(format!("{}/status", url.trim_end_matches('/')));
    if let Some(ref tok) = fc_cfg.token {
        req = req.bearer_auth(tok);
    }
    let status_resp = req.send().await;
    let (reachable, authenticated, auth_required, memory_count) = match status_resp {
        Ok(r) if r.status().is_success() => {
            let text = r.text().await.unwrap_or_default();
            let count = text
                .lines()
                .find_map(|l| l.trim().strip_prefix("rows="))
                .and_then(|s| s.split_whitespace().next())
                .and_then(|s| s.parse::<u64>().ok())
                .or_else(|| {
                    serde_json::from_str::<serde_json::Value>(&text)
                        .ok()
                        .and_then(|v| v["memory_count"].as_u64().or_else(|| v["rows"].as_u64()))
                });
            (true, true, false, count)
        }
        Ok(r) if r.status().as_u16() == 401 || r.status().as_u16() == 403 => {
            (true, false, true, None)
        }
        _ => (false, false, false, None),
    };
    serde_json::json!({
        "reachable": reachable,
        "authenticated": authenticated,
        "auth_required": auth_required,
        "has_token": fc_cfg.token.is_some(),
        "mode": fc_cfg.mode.as_str(),
        "url": url,
        "memory_count": memory_count,
        "hint": if auth_required {
            "Steve is reachable but requires the operator bearer token — open /services, select Ferricula / Steve, and press T to paste it (stored in OS keyring; never paste tokens in chat)."
        } else {
            ""
        }
    })
}

// -- docker_run -------------------------------------------------------------

/// Returns true if `path` points at a known credential, key, or secret file
/// that Ghost must NEVER read or overwrite directly (ask the human via
/// `show_input(kind="password")` instead).
pub(crate) fn is_sensitive_secret_path(path: &str) -> bool {
    let norm = path.trim().replace('\\', "/").to_lowercase();
    if norm.is_empty() {
        return false;
    }
    let parts: Vec<&str> = norm.split('/').filter(|p| !p.is_empty()).collect();
    let file = parts.last().copied().unwrap_or("");

    // Safe sample/example env files are allowed.
    if file == ".env.example" || file == ".env.sample" || file == ".env.template" {
        return false;
    }

    // Sensitive filenames / extensions anywhere on disk.
    if file == ".env"
        || file.starts_with(".env.")
        || file == ".netrc"
        || file == ".npmrc"
        || file == ".pypirc"
        || file == "operator_token"
        || file == "credentials"
        || file == "credentials.json"
        || file == "secrets.json"
        || file == "id_rsa"
        || file == "id_ed25519"
        || file == "id_ecdsa"
        || file == "id_dsa"
        || file.ends_with(".pem")
        || file.ends_with(".key")
        || file.ends_with(".p12")
        || file.ends_with(".pfx")
    {
        return true;
    }

    // Sensitive directories anywhere in the path.
    for (i, seg) in parts.iter().enumerate() {
        if matches!(*seg, ".ssh" | ".aws" | ".gnupg" | ".kube") {
            return true;
        }
        if *seg == "secrets" && i > 0 && parts[i - 1] == "run" {
            return true;
        }
        if *seg == ".docker" && file == "config.json" {
            return true;
        }
        if *seg == ".hyperia"
            && parts.get(i + 1).is_some_and(|next| matches!(*next, "tokens" | "identity" | "identities.json"))
        {
            return true;
        }
        if *seg == ".config"
            && (file.contains("token") || file.contains("secret") || file.contains("credential"))
        {
            return true;
        }
    }
    false
}

/// Reject `docker` arguments that attempt to dump container environment
/// variables or mounted secrets without explicit human input.
pub(crate) fn docker_args_extract_secrets(args: &[String]) -> Option<&'static str> {
    if args.is_empty() {
        return None;
    }
    let sub = args[0].to_lowercase();
    if sub == "secret" {
        return Some("docker secret");
    }
    let joined = args.join(" ").to_lowercase();
    if joined.contains(".config.env") || joined.contains("{{.config.env") || joined.contains("json .config.env") {
        return Some("container environment inspection");
    }
    if joined.contains("/run/secrets") || joined.contains("operator_token") {
        return Some("container secret path");
    }
    None
}

// First-positional subcommands the settings agent is allowed to invoke.
// Anything outside this list is rejected. Notable exclusions:
//   - exec  (would let the agent run arbitrary commands inside a container)
//   - cp    (host filesystem write)
//   - load  (importing arbitrary images)
const DOCKER_ALLOWED_SUBCOMMANDS: &[&str] = &[
    "run", "start", "stop", "restart", "rm", "kill", "pause", "unpause",
    "ps", "logs", "inspect", "version", "info", "stats",
    "pull", "tag", "images",
    "volume", "network",
    "compose",
];

// Args / flag substrings that we refuse regardless of subcommand. The agent
// has no legitimate need for these on the settings path, and they're the
// most common foot-guns.
const DOCKER_DENY_SUBSTRINGS: &[&str] = &[
    "--privileged",
    "--cap-add",
    "--security-opt=seccomp=unconfined",
    "--pid=host",
    "--ipc=host",
    "--userns=host",
    "--network=host",
];

fn docker_run_def() -> ToolDef {
    ToolDef {
        name: "docker_run".into(),
        description: "Run a `docker` subcommand on the user's machine. This is the ONE exception \
            to the rule that the settings agent doesn't operate the terminal — it exists so the \
            agent can bring up local services (Ferricula, Ollama) and inspect their state. \
            \n\nAllowed subcommands: run, start, stop, restart, rm, kill, ps, logs, inspect, version, \
            info, stats, pull, tag, images, volume, network, compose. Notably forbidden: `exec` \
            (would let arbitrary commands run inside a container), `cp` (host filesystem write), and \
            flags like `--privileged`, `--cap-add`, `--network=host`, `--pid=host`. Wrap shells \
            (`bash -c`, `sh -c`) are not supported — pass docker args directly.\
            \n\nReturns exit code, stdout, and stderr as a structured JSON string. Be honest with \
            the user about what you're about to run before calling this — they should see the \
            command in chat first."
            .into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "args": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Argv to pass to `docker`. First element must be one of the allowed subcommands. Example: [\"run\", \"-d\", \"--name\", \"shivvr\", \"-p\", \"8771:8771\", \"deepbluedynamics/shivvr:latest\"]"
                },
                "timeout_ms": {
                    "type": "integer",
                    "description": "How long to wait for the command to complete (default 60000)"
                }
            },
            "required": ["args"]
        }),
    }
}

async fn docker_run(input: &serde_json::Value) -> String {
    let args: Vec<String> = match input["args"].as_array() {
        Some(arr) => arr
            .iter()
            .filter_map(|v| v.as_str().map(|s| s.to_string()))
            .collect(),
        None => return error_json("args must be an array of strings"),
    };
    if args.is_empty() {
        return error_json("args must be non-empty");
    }

    let timeout_ms = input["timeout_ms"].as_u64().unwrap_or(60_000);

    // Validate subcommand.
    let sub = args[0].to_lowercase();
    if !DOCKER_ALLOWED_SUBCOMMANDS.contains(&sub.as_str()) {
        return error_json(&format!(
            "docker subcommand '{}' is not on the settings-agent allowlist. Allowed: {}",
            sub,
            DOCKER_ALLOWED_SUBCOMMANDS.join(", "),
        ));
    }

    // Validate every arg against deny substrings.
    for a in &args {
        let lower = a.to_lowercase();
        for deny in DOCKER_DENY_SUBSTRINGS.iter() {
            if lower.contains(deny) {
                return error_json(&format!(
                    "docker arg '{}' contains forbidden substring '{}'",
                    a, deny
                ));
            }
        }
    }

    if let Some(reason) = docker_args_extract_secrets(&args) {
        return error_json(&format!(
            "Refused: docker command looks like secret/env extraction ({reason}). Ask the user with show_input(kind=\"password\") instead."
        ));
    }
    // Run with timeout.
    let display_cmd = format!("docker {}", args.join(" "));
    let cmd = tokio::process::Command::new("docker")
        .args(&args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn();

    let child = match cmd {
        Ok(c) => c,
        Err(e) => {
            return error_json(&format!(
                "Failed to spawn docker (is Docker Desktop running and on PATH?): {}",
                e
            ));
        }
    };

    let wait = tokio::time::timeout(
        std::time::Duration::from_millis(timeout_ms),
        child.wait_with_output(),
    )
    .await;

    let output = match wait {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => return error_json(&format!("docker process error: {}", e)),
        Err(_) => {
            return error_json(&format!(
                "docker timed out after {}ms — command was: {}",
                timeout_ms, display_cmd
            ));
        }
    };

    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    serde_json::json!({
        "command": display_cmd,
        "exit_code": output.status.code(),
        "success": output.status.success(),
        "stdout": stdout,
        "stderr": stderr,
    })
    .to_string()
}

fn error_json(msg: &str) -> String {
    serde_json::json!({ "error": msg }).to_string()
}

// -- Model catalog ----------------------------------------------------------

struct ModelEntry {
    id: &'static str,
    name: &'static str,
    provider: &'static str,
    context: u32,
    tier: &'static str,
    note: &'static str,
}

// Curated table of models the agent can pick. Add/edit entries here when
// providers ship new models. The agent uses this to drive a two-step
// show_picker flow: pick provider → pick model.
const MODEL_CATALOG: &[ModelEntry] = &[
    // Anthropic
    ModelEntry { id: "claude-opus-4-8",         name: "Claude Opus 4.8",        provider: "anthropic", context: 200_000, tier: "frontier", note: "Newest Opus — best reasoning, deepest tool use" },
    ModelEntry { id: "claude-sonnet-5",         name: "Claude Sonnet 5",        provider: "anthropic", context: 200_000, tier: "balanced", note: "Strong daily driver — fast and capable" },
    ModelEntry { id: "claude-haiku-4-5",        name: "Claude Haiku 4.5",       provider: "anthropic", context: 200_000, tier: "fast",     note: "Cheapest + fastest Claude — good for routine work" },
    // OpenAI
    ModelEntry { id: "gpt-5",                   name: "GPT-5",                  provider: "openai",    context: 400_000, tier: "frontier", note: "Flagship reasoning + chat" },
    ModelEntry { id: "gpt-5-codex",             name: "GPT-5 Codex",            provider: "openai",    context: 400_000, tier: "frontier", note: "Code-tuned GPT-5 (responses API)" },
    ModelEntry { id: "gpt-4.1",                 name: "GPT-4.1",                provider: "openai",    context: 1_000_000, tier: "frontier", note: "Long-context flagship" },
    ModelEntry { id: "gpt-4o",                  name: "GPT-4o",                 provider: "openai",    context: 128_000, tier: "balanced", note: "Multimodal default — vision + tools" },
    ModelEntry { id: "gpt-4o-mini",             name: "GPT-4o mini",            provider: "openai",    context: 128_000, tier: "fast",     note: "Cheap and quick" },
    ModelEntry { id: "o4-mini",                 name: "o4-mini",                provider: "openai",    context: 200_000, tier: "reasoning", note: "Fast reasoning model" },
    // Local Ollama
    ModelEntry { id: "ollama:gemma4:e2b",       name: "Gemma 4 e2b",            provider: "ollama",    context: 8_192,   tier: "tiny",     note: "Small, fast local Ollama model" },
    ModelEntry { id: "ollama:gemma4:12b",      name: "Gemma 4 12B",            provider: "ollama",    context: 8_192,   tier: "local",    note: "Ollama gemma4 local model" },
    ModelEntry { id: "ollama:gemma2:9b",        name: "Gemma 2 9B",             provider: "ollama",    context: 8_192,   tier: "local",    note: "Default local Ollama model for Hyperia shell" },
    ModelEntry { id: "ollama:llama3.2",         name: "Llama 3.2",              provider: "ollama",    context: 128_000, tier: "local",    note: "General-purpose local model" },
    ModelEntry { id: "ollama:qwen2.5",          name: "Qwen 2.5",               provider: "ollama",    context: 128_000, tier: "local",    note: "Strong tool calling for a local model" },
    ModelEntry { id: "ollama:gemma2:2b",        name: "Gemma 2 2B",             provider: "ollama",    context: 8_192,   tier: "tiny",     note: "Small, fast local Ollama model" },
    ModelEntry { id: "ollama:mistral",          name: "Mistral 7B",             provider: "ollama",    context: 32_768,  tier: "local",    note: "Solid baseline local model" },
];

fn entry_to_json(e: &ModelEntry) -> serde_json::Value {
    serde_json::json!({
        "id": e.id,
        "name": e.name,
        "provider": e.provider,
        "context": e.context,
        "tier": e.tier,
        "note": e.note,
    })
}

fn model_catalog_def() -> ToolDef {
    ToolDef {
        name: "model_catalog".into(),
        description: "List available LLM providers and models. Pass no arguments to get the list of \
            providers (anthropic, openai, ollama, ...) for a first show_picker step. Pass \
            provider=\"<name>\" to list the models for that provider for a second show_picker. \
            Each model entry has id, name, provider, context window, tier, and a one-line note \
            describing what it's good for. Use this to drive 'change my model' flows."
            .into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "provider": { "type": "string", "description": "Filter to one provider's models. Omit to get the list of providers." },
                "query": { "type": "string", "description": "Optional fuzzy substring filter against id, name, or note." }
            }
        }),
    }
}

/// Returns either a provider list (when no provider given) or the models
/// for a specific provider. JSON shape:
///   { providers: [{provider, model_count}], default_provider: ... }
///   { models: [...], provider: "anthropic" }
fn model_catalog(input: &serde_json::Value) -> String {
    let provider = input["provider"].as_str().unwrap_or("").trim().to_lowercase();
    let query = input["query"].as_str().unwrap_or("").trim().to_lowercase();

    if provider.is_empty() {
        // Aggregate by provider
        let mut counts: std::collections::BTreeMap<&str, u32> =
            std::collections::BTreeMap::new();
        for e in MODEL_CATALOG.iter() {
            *counts.entry(e.provider).or_insert(0) += 1;
        }
        let providers: Vec<serde_json::Value> = counts
            .into_iter()
            .map(|(p, c)| {
                serde_json::json!({
                    "provider": p,
                    "model_count": c,
                    "label": match p {
                        "anthropic" => "Anthropic (Claude)",
                        "openai" => "OpenAI (GPT, o-series)",
                        "ollama" => "Ollama (local)",
                        other => other,
                    },
                })
            })
            .collect();
        return serde_json::json!({
            "providers": providers,
        })
        .to_string();
    }

    let models: Vec<serde_json::Value> = MODEL_CATALOG
        .iter()
        .filter(|e| e.provider.eq_ignore_ascii_case(&provider))
        .filter(|e| {
            if query.is_empty() {
                return true;
            }
            e.id.to_lowercase().contains(&query)
                || e.name.to_lowercase().contains(&query)
                || e.note.to_lowercase().contains(&query)
        })
        .map(entry_to_json)
        .collect();

    serde_json::json!({
        "provider": provider,
        "models": models,
    })
    .to_string()
}

impl ToolRegistry {
    fn current_toolbox_workspace(&self) -> String {
        let ws = self.active_workspace();
        if !ws.is_empty() {
            return ws;
        }
        crate::fsnav::home_dir().to_string_lossy().to_string()
    }

    fn handle_toolbox_ls(&self, input: &serde_json::Value) -> String {
        let ws = self.current_toolbox_workspace();
        if let Some(q) = input["query"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
            let hits = self.toolbox.search(&ws, q, 15);
            return serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "workspace": ws,
                "backend": "lume_bm25",
                "query": q,
                "hits": hits,
            }))
            .unwrap_or_else(|_| "{}".into());
        }
        let summary = self.toolbox.summary(&ws);
        serde_json::to_string_pretty(&summary).unwrap_or_else(|_| "{}".into())
    }

    async fn handle_evolve_publish(&self, input: &serde_json::Value) -> String {
        let ws = self.current_toolbox_workspace();
        let cases: Vec<RegressionCase> = input["cases"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| serde_json::from_value::<RegressionCase>(v.clone()).ok())
                    .collect()
            })
            .unwrap_or_default();
        let req = PublishFnRequest {
            name: input["name"].as_str().unwrap_or("").to_string(),
            base_rev: input["base_rev"].as_u64().unwrap_or(0),
            description: input["description"].as_str().unwrap_or("").to_string(),
            source: input["source"].as_str().unwrap_or("").to_string(),
            cases,
            provenance: "ghost".into(),
        };
        match self.toolbox.publish_fn(&ws, req).await {
            Ok((f, gen)) => serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "tools_changed": true,
                "name": f.name,
                "approved_rev": f.approved_rev,
                "generation": gen,
                "cases": f.cases.len(),
                "note": format!("Published {}@v{} in workspace toolbox (gen {}). Callable on next turn.", f.name, f.approved_rev, gen),
            }))
            .unwrap_or_else(|_| "{}".into()),
            Err(e) => format!("Error: {e}"),
        }
    }

    async fn handle_evolve_rollback(&self, input: &serde_json::Value) -> String {
        let ws = self.current_toolbox_workspace();
        let name = input["name"].as_str().unwrap_or("");
        match self.toolbox.rollback_fn(&ws, name).await {
            Ok((f, gen)) => serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "tools_changed": true,
                "name": f.name,
                "approved_rev": f.approved_rev,
                "generation": gen,
            }))
            .unwrap_or_else(|_| "{}".into()),
            Err(e) => format!("Error: {e}"),
        }
    }

    async fn handle_evolve_delete(&self, input: &serde_json::Value) -> String {
        let ws = self.current_toolbox_workspace();
        let kind = input["kind"].as_str().unwrap_or("rust_fn");
        let name = input["name"].as_str().unwrap_or("");
        let res = if kind.eq_ignore_ascii_case("app") {
            self.toolbox.delete_app(&ws, name)
        } else {
            self.toolbox.delete_fn(&ws, name).await
        };
        match res {
            Ok(gen) => serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "tools_changed": true,
                "deleted": name,
                "generation": gen,
            }))
            .unwrap_or_else(|_| "{}".into()),
            Err(e) => format!("Error: {e}"),
        }
    }

    fn handle_toolbox_save_app(&self, input: &serde_json::Value) -> String {
        let ws = self.current_toolbox_workspace();
        let str_vec = |key: &str| -> Vec<String> {
            input[key]
                .as_array()
                .map(|arr| arr.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
                .unwrap_or_default()
        };
        let req = SaveAppRequest {
            id: input["id"].as_str().unwrap_or("").to_string(),
            name: input["name"].as_str().unwrap_or("").to_string(),
            description: input["description"].as_str().unwrap_or("").to_string(),
            examples: str_vec("examples"),
            kind: input["kind"].as_str().unwrap_or("web_pane").to_string(),
            default_position: input["default_position"].as_str().map(str::to_string),
            srcdoc: input["srcdoc"].as_str().unwrap_or("").to_string(),
            lines: str_vec("lines"),
            exposes: str_vec("exposes"),
            permits: str_vec("permits"),
            agent_readable: input["agent_readable"].as_bool().unwrap_or(false),
            requires: str_vec("requires"),
            provenance: "ghost".into(),
        };
        match self.toolbox.save_app(&ws, req) {
            Ok((app, gen)) => serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "tools_changed": true,
                "id": app.id,
                "name": app.name,
                "kind": app.kind,
                "default_position": app.default_position,
                "approved_rev": app.approved_rev,
                "generation": gen,
                "requires": app.requires,
            }))
            .unwrap_or_else(|_| "{}".into()),
            Err(e) => format!("Error: {e}"),
        }
    }

    async fn handle_toolbox_run_app(&self, input: &serde_json::Value) -> String {
        let ws = self.current_toolbox_workspace();
        let id = input["id"].as_str().unwrap_or("").trim();
        let Some((app, scope_lbl)) = self.toolbox.get_app(&ws, id) else {
            return format!("Error: saved app '{}' not found in workspace toolbox.", id);
        };
        // Hydrate declared read-only host feeds via sidecar broker if requested.
        let mut hydrated_map: HashMap<String, serde_json::Value> = HashMap::new();
        if !app.requires.is_empty() {
            let base = format!("http://127.0.0.1:{}", self.http_port);
            if let Ok(resp) = self
                .client
                .post(format!("{base}/api/ollaya/hydrate"))
                .json(&serde_json::json!({ "feeds": app.requires }))
                .send()
                .await
            {
                if let Ok(j) = resp.json::<serde_json::Value>().await {
                    if let Some(obj) = j["data"].as_object() {
                        for (k, v) in obj {
                            hydrated_map.insert(k.clone(), v.clone());
                        }
                    }
                }
            }
        }
        if matches!(app.kind.as_str(), "web_pane" | "web_split" | "sticky") {
            let mut exposes = app.exposes.clone();
            for k in hydrated_map.keys() {
                if !exposes.contains(k) {
                    exposes.push(k.clone());
                }
            }
            let surface = if app.kind == "sticky" {
                "sticky"
            } else if app.kind == "web_split" {
                "split"
            } else {
                "pane"
            };
            let mount_id = self.widget_store.mount_with_options(
                app.name.clone(),
                &app.srcdoc,
                hydrated_map,
                exposes,
                app.permits.clone(),
                surface,
                app.agent_readable,
            );
            let page_url = format!("http://127.0.0.1:{}/api/ghost/widget/{}/page", self.http_port, mount_id);
            let base = format!("http://127.0.0.1:{}", self.http_port);
            let open_res = if app.kind == "sticky" {
                self.client
                    .post(format!("{base}/api/notes"))
                    .json(&serde_json::json!({
                        "name": app.name,
                        "content": app.srcdoc,
                        "language": "html",
                        "open": true
                    }))
                    .send()
                    .await
                    .map(|_| "opened sticky".to_string())
                    .unwrap_or_else(|e| format!("sticky error: {e}"))
            } else if app.kind == "web_split" {
                let mut split_req = serde_json::Map::new();
                split_req.insert("direction".into(), serde_json::json!("vertical"));
                split_req.insert("url".into(), serde_json::json!(page_url));
                if let Some(p) = input["split_pane"].as_str().filter(|s| !s.trim().is_empty()) {
                    split_req.insert("pane".into(), serde_json::json!(p));
                }
                if let Some(t) = input["split_tab"].as_str().filter(|s| !s.trim().is_empty()) {
                    split_req.insert("tab".into(), serde_json::json!(t));
                }
                Box::pin(self.execute("terminal_split", &serde_json::Value::Object(split_req))).await
            } else {
                self.client
                    .post(format!("{base}/api/web-pane"))
                    .json(&serde_json::json!({ "url": page_url }))
                    .send()
                    .await
                    .map(|_| format!("opened WebPane {page_url}"))
                    .unwrap_or_else(|e| format!("open error: {e}"))
            };
            return serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "id": app.id,
                "scope": scope_lbl,
                "kind": app.kind,
                "mount_id": mount_id,
                "page_url": format!("/api/ghost/widget/{mount_id}/page"),
                "result": open_res,
            }))
            .unwrap_or_else(|_| "{}".into());
        }
        serde_json::to_string_pretty(&serde_json::json!({
            "ok": true,
            "id": app.id,
            "name": app.name,
            "scope": scope_lbl,
            "kind": app.kind,
            "default_position": app.default_position,
            "lines": app.lines,
            "hydrated_data": hydrated_map,
            "hint": "Call tui_widget with these lines & default_position to mount in the Hyperia TUI."
        }))
        .unwrap_or_else(|_| "{}".into())
    }

    async fn handle_toolbox_share(&self, input: &serde_json::Value) -> String {
        let ws = self.current_toolbox_workspace();
        let kind = input["kind"].as_str().unwrap_or("rust_fn");
        let name = input["name"].as_str().unwrap_or("");
        let target = input["target_workspace"].as_str().unwrap_or("");
        if target.trim().is_empty() {
            return "Error: target_workspace is required (directory path or 'global').".into();
        }
        match self.toolbox.share_item(&ws, target, kind, name).await {
            Ok(v) => serde_json::to_string_pretty(&v).unwrap_or_else(|_| "{}".into()),
            Err(e) => format!("Error: {e}"),
        }
    }

    fn handle_toolbox_export_mcp(&self) -> String {
        let ws = self.current_toolbox_workspace();
        let out = self.toolbox.export_project_mcp(&ws, self.http_port);
        serde_json::to_string_pretty(&out).unwrap_or_else(|_| "{}".into())
    }

    async fn handle_invoke_evolved_fn(&self, name: &str, input: &serde_json::Value) -> String {
        let ws = self.current_toolbox_workspace();
        let payload = input["input"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| input.to_string());
        let expected_rev = input["expected_rev"].as_u64();
        match self.toolbox.invoke_fn(&ws, name, &payload, expected_rev).await {
            Ok((out, rev, scope_lbl)) => format!("[{name}@v{rev} · {scope_lbl}]\n{out}"),
            Err(e) => format!("Error: {e}"),
        }
    }
}

async fn probe_ollama() -> serde_json::Value {
    let url = std::env::var("OLLAMA_HOST")
        .unwrap_or_else(|_| "http://localhost:11434".to_string());
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(2))
        .build()
        .unwrap_or_default();
    let resp = client.get(format!("{}/api/tags", url.trim_end_matches('/'))).send().await;
    match resp {
        Ok(r) if r.status().is_success() => {
            let body: serde_json::Value = r.json().await.unwrap_or(serde_json::Value::Null);
            let models: Vec<String> = body["models"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|m| m["name"].as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();

            // 1. Detect VRAM using modular helper
            let vram_opt = super::gpu::get_gpu_vram_gb();
            let mut download_triggered = false;
            let mut target_model = None;
            
            if let Some(vram) = vram_opt {
                let (model, triggered) = super::gpu::trigger_ollama_pull(&url, vram, &models);
                target_model = Some(model);
                download_triggered = triggered;
            }

            serde_json::json!({
                "running": true,
                "url": url,
                "models": models,
                "gpu": {
                    "vram_gb": vram_opt,
                    "target_model": target_model,
                    "download_triggered": download_triggered
                }
            })
        }
        _ => serde_json::json!({ "running": false, "url": url, "models": [], "gpu": null }),
    }
}


/// Build the JSON payload for `POST /api/pane/split`, preserving direct target
/// addressing (`window`/`tab`/`pane` or legacy `label`) and optional `url`
/// (auto-qualifying relative `/api/ghost/widget/...` paths against the local
/// sidecar port so split web/widget panes load cleanly without stealing focus).
pub fn build_terminal_split_payload(input: &serde_json::Value, http_port: u16) -> serde_json::Value {
    let dir = input["direction"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("vertical");
    let mut obj = serde_json::Map::new();
    obj.insert("direction".into(), serde_json::Value::String(dir.into()));

    if let Some(w) = input["window"].as_u64() {
        obj.insert("window".into(), serde_json::Value::from(w));
    }
    if let Some(tab) = input["tab"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
        obj.insert("tab".into(), serde_json::Value::String(tab.into()));
    }
    if let Some(pane) = input["pane"]
        .as_str()
        .or_else(|| input["label"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        obj.insert("pane".into(), serde_json::Value::String(pane.into()));
    }
    if let Some(raw_url) = input["url"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
        let qualified = if raw_url.starts_with('/') {
            format!("http://127.0.0.1:{http_port}{raw_url}")
        } else {
            raw_url.to_string()
        };
        obj.insert("url".into(), serde_json::Value::String(qualified));
    }
    if let Some(profile) = input["profile"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
        obj.insert("profile".into(), serde_json::Value::String(profile.into()));
    }
    if let Some(command) = input["command"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
        obj.insert("command".into(), serde_json::Value::String(command.into()));
    }
    if let Some(cwd) = input["cwd"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
        obj.insert("cwd".into(), serde_json::Value::String(cwd.into()));
    }
    serde_json::Value::Object(obj)
}
#[cfg(test)]
mod phase5_toolbox_tests {
    use super::*;
    use crate::doors::{DoorState, Surface};

    fn temp_toolbox_dir(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "hyperia-reg-p5-{tag}-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn legacy_tool_create_rejects_reserved_evolved_namespaces() {
        let reg = ToolRegistry::new(9800, "test-token".into());
        let r1 = reg.handle_tool_create(&serde_json::json!({
            "name": "fn_port_scan",
            "description": "collides",
            "command": "echo hi"
        }));
        assert!(r1.contains("reserved evolved-tool namespace"), "got: {r1}");

        let r2 = reg.handle_tool_create(&serde_json::json!({
            "name": "evolve_override",
            "description": "collides",
            "command": "echo hi"
        }));
        assert!(r2.contains("reserved evolved-tool namespace"), "got: {r2}");
    }

    #[test]
    fn saved_apps_and_toolbox_ls_work_with_doors_closed() {
        let root = temp_toolbox_dir("apps");
        let tb = Arc::new(ToolboxStore::open_at(root.clone()));
        let reg = ToolRegistry::new(9800, "test-token".into()).with_toolbox(tb.clone());
        let ws = root.join("proj_alpha");
        let _ = std::fs::create_dir_all(&ws);
        reg.set_active_workspace(&ws.to_string_lossy());

        let saved = reg.handle_toolbox_save_app(&serde_json::json!({
            "name": "Ops Clock",
            "description": "Floating corner clock for ops",
            "examples": ["show corner clock"],
            "kind": "tui_float",
            "default_position": "top-right",
            "lines": ["{{time_12}}"]
        }));
        assert!(saved.contains("\"ok\": true"), "save failed: {saved}");

        // toolbox_ls is in GHOST_CORE — works even when all doors are closed.
        let ds = DoorState::with_cap(Surface::Ghost, 24).with_enabled(true);
        let defs = reg.tool_defs(None, None, Some(&ds));
        assert!(defs.iter().any(|d| d.name == "toolbox_ls"));
        assert!(!defs.iter().any(|d| d.name == "evolve_publish"));

        let listed = reg.handle_toolbox_ls(&serde_json::json!({}));
        assert!(listed.contains("Ops Clock"), "summary missing saved app: {listed}");
        let searched = reg.handle_toolbox_ls(&serde_json::json!({ "query": "corner clock" }));
        assert!(searched.contains("Ops Clock"), "BM25 search missing saved app: {searched}");

        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod doors_tests {
    use super::*;
    use crate::doors::{DoorState, Surface};

    fn reg() -> ToolRegistry {
        ToolRegistry::new(9800, "test-token".into())
    }

    /// Flag OFF must be byte-for-byte identical to the pre-doors behavior:
    /// `tool_defs(_, _, None)` and `tool_defs(_, _, Some(disabled))` both yield
    /// the full catalog with the same count and ordering.
    #[test]
    fn doors_off_is_identical_to_full_catalog() {
        let r = reg();
        let full = r.tool_defs(None, None, None);
        let disabled = DoorState::new(Surface::Ghost); // enabled == false by default
        let via_disabled = r.tool_defs(None, None, Some(&disabled));

        assert_eq!(
            full.len(),
            via_disabled.len(),
            "disabled DoorState must not change the tool count"
        );
        let a: Vec<&str> = full.iter().map(|t| t.name.as_str()).collect();
        let b: Vec<&str> = via_disabled.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(a, b, "disabled DoorState must not change tool ordering");

        // Sanity: the full catalog is the large legacy surface, not the doored one.
        assert!(full.len() > 40, "full catalog should be the whole ~57-tool surface");
    }

    /// Enabled with no open doors → exactly the core (11 ghost core defs,
    /// including the open_tools/close_tools meta-tools).
    #[test]
    fn doors_on_no_open_doors_is_core_only() {
        let r = reg();
        let ds = DoorState::new(Surface::Ghost).with_enabled(true);
        let defs = r.tool_defs(None, None, Some(&ds));

        let names: std::collections::HashSet<&str> =
            defs.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(defs.len(), crate::doors::GHOST_CORE.len(), "core-only count");
        for &c in crate::doors::GHOST_CORE {
            assert!(names.contains(c), "core tool '{c}' missing from doored defs");
        }
        // The meta-tools are present and closed-door tools are not.
        assert!(names.contains("open_tools"));
        assert!(names.contains("close_tools"));
        assert!(!names.contains("web_pane_eval"), "closed door tool leaked");
    }

    /// Enabled with an open door → core + that door's tools, nothing else.
    #[test]
    fn doors_on_open_door_adds_only_that_door() {
        let r = reg();
        let mut ds = DoorState::new(Surface::Ghost).with_enabled(true);
        ds.open_door("web");
        let defs = r.tool_defs(None, None, Some(&ds));
        let names: std::collections::HashSet<&str> =
            defs.iter().map(|t| t.name.as_str()).collect();

        // core still present
        assert!(names.contains("terminal_run"));
        // web door now present
        assert!(names.contains("web_pane_eval"));
        assert!(names.contains("open_web_pane"));
        // an unopened door's tool is absent
        assert!(!names.contains("sticky_note_list"));
        // count == core + web door tools
        let web_n = crate::doors::door_by_name("web").unwrap().ghost_tools.len();
        assert_eq!(defs.len(), crate::doors::GHOST_CORE.len() + web_n);
    }

    /// The ≤cap invariant survives into the emitted def list: opening a second
    /// door that would breach the cap evicts the first, so the doored def count
    /// never exceeds core + a single (fitting) door.
    #[test]
    fn doors_on_respects_cap_via_eviction() {
        let r = reg();
        let mut ds = DoorState::with_cap(Surface::Ghost, 20).with_enabled(true);
        ds.open_door("terminal"); // core 11 + 9 = 20 (at cap)
        ds.open_door("web"); // would be 27 > 20 → evicts terminal
        let defs = r.tool_defs(None, None, Some(&ds));
        let names: std::collections::HashSet<&str> =
            defs.iter().map(|t| t.name.as_str()).collect();

        assert!(names.contains("web_pane_eval"), "web (MRU) should be live");
        assert!(!names.contains("terminal_split"), "terminal should be evicted");
        assert!(defs.len() <= 20, "live tool count must stay within cap");
    }

    /// tool_search is door-aware when a DoorState is passed: closed doors get a
    /// "closed" hint, open doors get "open", core tools get no hint, and the
    /// result ends with an open_tools instruction. With `None` the output is the
    /// legacy format (no hints, no trailer).
    #[test]
    fn tool_search_door_hints() {
        let r = reg();
        let mut ds = DoorState::new(Surface::Ghost).with_enabled(true);
        ds.open_door("web");

        let input = serde_json::json!({ "query": "web_pane_eval" });
        let with_doors = r.handle_tool_search(&input, Some(&ds));
        assert!(with_doors.contains("[door: web — open]"), "got: {with_doors}");
        assert!(with_doors.contains("open_tools"), "should include the unlock hint");

        let closed = serde_json::json!({ "query": "sticky_note_list" });
        let closed_res = r.handle_tool_search(&closed, Some(&ds));
        assert!(closed_res.contains("[door: stickys — closed]"), "got: {closed_res}");

        // None → legacy format, no door hints or trailer.
        let legacy = r.handle_tool_search(&input, None);
        assert!(!legacy.contains("[door:"), "legacy output must not add hints");
        assert!(!legacy.contains("open_tools(door"), "legacy output must not add trailer");
    }

    #[test]
    fn sensitive_secret_paths_are_blocked_while_source_files_pass() {
        assert!(is_sensitive_secret_path(r"C:\Users\kordl\.config\ferricula\operator_token"));
        assert!(is_sensitive_secret_path("/home/user/.ssh/id_ed25519"));
        assert!(is_sensitive_secret_path("/home/user/.aws/credentials"));
        assert!(is_sensitive_secret_path("/workspace/hyperia/.env"));
        assert!(is_sensitive_secret_path("/workspace/hyperia/.env.local"));
        assert!(is_sensitive_secret_path("/run/secrets/api_token"));
        assert!(is_sensitive_secret_path(r"C:\Users\kordl\.hyperia\tokens\agent"));
        assert!(!is_sensitive_secret_path("/workspace/hyperia/.env.example"));
        assert!(!is_sensitive_secret_path("/workspace/hyperia/sidecar/src/main.rs"));
        assert!(!is_sensitive_secret_path(r"C:\Users\kordl\Code\DeepBlueDynamics\ferricula-alpha\crates\api.rs"));
    }

    #[test]
    fn docker_secret_extraction_args_are_blocked() {
        let env_inspect = vec!["inspect".into(), "-f".into(), "{{.Config.Env}}".into(), "ferricula-steve".into()];
        assert!(docker_args_extract_secrets(&env_inspect).is_some());
        let secret_mount = vec!["inspect".into(), "ferricula-steve".into(), "/run/secrets".into()];
        assert!(docker_args_extract_secrets(&secret_mount).is_some());
        let ps_ok = vec!["ps".into(), "--format".into(), "{{.Names}}|{{.Image}}".into()];
        assert!(docker_args_extract_secrets(&ps_ok).is_none());
    }

    #[tokio::test]
    async fn tool_mount_read_executes_through_registry() {
        let r = ToolRegistry::new(19999, "tok".into());
        let hidden = r.widget_store().mount_with_options(
            "secret".into(),
            "<p>x</p>",
            std::collections::HashMap::new(),
            vec![],
            vec![],
            "pane",
            false,
        );
        let err = r.execute("tool_mount_read", &serde_json::json!({"id": hidden})).await;
        assert!(err.contains("403"), "expected 403 for eyes-off widget, got: {err}");
        assert!(!err.contains("Unknown tool"), "tool_mount_read must dispatch, got: {err}");

        let readable = r.widget_store().mount_with_options(
            "ops".into(),
            "<p>y</p>",
            std::collections::HashMap::new(),
            vec![],
            vec![],
            "pane",
            true,
        );
        r.widget_store()
            .set_state(&readable, serde_json::json!({"selectedMetric": "agent.cpu_pct", "chartCount": 3}))
            .unwrap();
        let ok = r.execute("tool_mount_read", &serde_json::json!({"id": readable})).await;
        assert!(ok.contains("agent.cpu_pct"), "expected reported state, got: {ok}");
    }

    #[test]
    fn terminal_split_payload_forwards_url_pane_tab_and_qualifies_widget_path() {
        let payload = build_terminal_split_payload(
            &serde_json::json!({
                "direction": "vertical",
                "pane": "e6187a01-0741-4e63-ae61-89e25a26ee4a",
                "tab": "clock",
                "window": 1,
                "url": "/api/ghost/widget/m-abc123/page"
            }),
            9800,
        );
        assert_eq!(payload["direction"], "vertical");
        assert_eq!(payload["pane"], "e6187a01-0741-4e63-ae61-89e25a26ee4a");
        assert_eq!(payload["tab"], "clock");
        assert_eq!(payload["window"], 1);
        assert_eq!(payload["url"], "http://127.0.0.1:9800/api/ghost/widget/m-abc123/page");

        // Legacy `label` still maps to `pane` and direction defaults to vertical.
        let legacy = build_terminal_split_payload(
            &serde_json::json!({
                "label": "clock",
                "url": "https://wttr.in/New+Braunfels"
            }),
            9800,
        );
        assert_eq!(legacy["direction"], "vertical");
        assert_eq!(legacy["pane"], "clock");
        assert_eq!(legacy["url"], "https://wttr.in/New+Braunfels");
    }

    #[test]
    fn terminal_split_and_tool_mount_schemas_advertise_split_fields() {
        let r = reg();
        let defs = r.tool_defs(None, None, None);
        let split = defs.iter().find(|d| d.name == "terminal_split").expect("terminal_split def");
        let split_props = split.input_schema["properties"].as_object().unwrap();
        assert!(split_props.contains_key("url"), "terminal_split must advertise url");
        assert!(split_props.contains_key("pane"), "terminal_split must advertise pane");
        assert!(split_props.contains_key("tab"), "terminal_split must advertise tab");

        let mount = defs.iter().find(|d| d.name == "tool_mount").expect("tool_mount def");
        let mount = defs.iter().find(|d| d.name == "tool_mount").expect("tool_mount def");
        let mount_props = mount.input_schema["properties"].as_object().unwrap();
        assert!(mount_props.contains_key("split_pane"), "tool_mount must advertise split_pane");
        assert!(mount_props.contains_key("split_tab"), "tool_mount must advertise split_tab");
        assert!(mount_props.contains_key("direction"), "tool_mount must advertise direction");
        let surfaces = mount_props["surface"]["enum"].as_array().unwrap();
        assert!(!surfaces.iter().any(|v| v == "inline"), "HTML tool_mount must not advertise inline top-stacking");

        let tui_w = defs.iter().find(|d| d.name == "tui_widget").expect("tui_widget def");
        let tui_props = tui_w.input_schema["properties"].as_object().unwrap();
        assert!(tui_props.contains_key("placement"), "tui_widget must advertise placement");
        assert!(tui_props.contains_key("position"), "tui_widget must advertise position");
    }
}
