use std::collections::HashMap;
use std::convert::Infallible;
use std::pin::Pin;
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{Html, IntoResponse};
use axum::Json;
use futures::Stream;
use tokio::sync::Mutex;

use super::agent::{GhostSession, SessionState};
use super::asset::AssetStore;
use super::ferricula::{FerriculaBackend, load_ferricula_config};
use super::provider::AnyProvider;
use super::registry::ToolRegistry;
use super::types::{ChatRequest, GhostEvent};
use super::widget::{WidgetAction, WidgetError};

/// Optional `?session_id=...` query parameter used by Ghost status/debug/control endpoints.
#[derive(Debug, Default, serde::Deserialize)]
pub struct SessionQuery {
    #[serde(default)]
    pub session_id: Option<String>,
}

fn normalize_session_id(raw: Option<&str>) -> String {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => s.chars().take(128).collect(),
        None => "default".to_string(),
    }
}

fn session_id_from_query_or_bytes(q: &SessionQuery, body: &[u8]) -> Option<String> {
    if let Some(id) = q.session_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return Some(id.to_string());
    }
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v["session_id"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from))
}

/// Shared state for the Ghost agent, stored in the axum app state.
/// Each Ghost pane / client gets its own isolated [`GhostSession`] keyed by
/// `session_id` (falling back to `"default"` for legacy single-session callers).
/// Config is lazy-loaded per request so no restart is needed after setting a token.
#[derive(Clone)]
pub struct GhostState {
    pub sessions: Arc<Mutex<HashMap<String, Arc<Mutex<GhostSession>>>>>,
    pub store: super::store::GhostStore,
    pub registry: Arc<ToolRegistry>,
    pub ferricula: Arc<FerriculaBackend>,
    pub assets: Arc<AssetStore>,
    pub reply_hub: super::n8_runner::ReplyHub,
    pub http_port: u16,
}

impl GhostState {
    pub fn new(http_port: u16, ghost_token: String) -> Self {
        Self::with_store_and_telemetry(http_port, ghost_token, super::store::GhostStore::open_default(), None)
    }

    pub fn new_with_telemetry(
        http_port: u16,
        ghost_token: String,
        telemetry: crate::telemetry::TelemetryStore,
    ) -> Self {
        Self::with_store_and_telemetry(http_port, ghost_token, super::store::GhostStore::open_default(), Some(telemetry))
    }

    pub fn with_store(http_port: u16, ghost_token: String, store: super::store::GhostStore) -> Self {
        Self::with_store_and_telemetry(http_port, ghost_token, store, None)
    }

    pub fn with_store_and_telemetry(
        http_port: u16,
        ghost_token: String,
        store: super::store::GhostStore,
        telemetry: Option<crate::telemetry::TelemetryStore>,
    ) -> Self {
        let mut sessions = HashMap::new();
        sessions.insert("default".to_string(), Arc::new(Mutex::new(GhostSession::new(25))));
        let mut fc = FerriculaBackend::live();
        if let Some(t) = telemetry {
            fc = fc.with_telemetry(t);
        }
        let ferricula = Arc::new(fc);
        let registry = Arc::new(ToolRegistry::new(http_port, ghost_token).with_ferricula(ferricula.clone()));
        let assets = Arc::new(AssetStore::new());
        Self {
            sessions: Arc::new(Mutex::new(sessions)),
            store,
            registry,
            ferricula,
            assets,
            reply_hub: super::n8_runner::ReplyHub::new(),
            http_port,
        }
    }

    /// Return the isolated session handle for `session_id` (creating & hydrating from
    /// the durable store on demand).
    pub async fn session_for(&self, raw_id: Option<&str>) -> (String, Arc<Mutex<GhostSession>>) {
        let sid = normalize_session_id(raw_id);
        let mut map = self.sessions.lock().await;
        if let Some(existing) = map.get(&sid) {
            return (sid, existing.clone());
        }
        // Soft cap: prune idle non-default sessions if many panes were opened over a long uptime.
        if map.len() >= 64 {
            let mut drop_keys = Vec::new();
            for (k, v) in map.iter() {
                if k == "default" {
                    continue;
                }
                if let Ok(g) = v.try_lock() {
                    if !matches!(g.state(), SessionState::Running) {
                        drop_keys.push(k.clone());
                        if drop_keys.len() >= 16 {
                            break;
                        }
                    }
                }
            }
            for k in drop_keys {
                map.remove(&k);
            }
        }
        let mut fresh_sess = GhostSession::new(25);
        let restored = self.store.load_conversation_messages(&sid);
        if !restored.is_empty() {
            fresh_sess.set_messages(restored);
        }
        let fresh = Arc::new(Mutex::new(fresh_sess));
        map.insert(sid.clone(), fresh.clone());
        (sid, fresh)
    }
}

/// Start a turn in a detached background task that pumps every `GhostEvent` into
/// `state.store` (monotonic journal + live broadcast), so renderer reloads never
/// abort an in-flight model or tool turn.
async fn start_durable_turn(
    state: &GhostState,
    config: &super::GhostConfig,
    session_id: &str,
    workspace: Option<String>,
    message: String,
    expected_generation: Option<u64>,
    idempotency_key: Option<&str>,
) -> Result<super::store::TurnReceipt, super::store::TurnBeginError> {
    let receipt = state
        .store
        .begin_turn(
            session_id,
            workspace.as_deref(),
            &message,
            &config.provider,
            &config.model,
            expected_generation,
            idempotency_key,
        )
        .await?;
    if receipt.duplicate {
        return Ok(receipt);
    }

    if let Some(ref ws) = workspace {
        if !ws.trim().is_empty() {
            state.registry.set_active_workspace(ws);
        }
    }
    let (sid, session_mutex) = state.session_for(Some(session_id)).await;
    let store = state.store.clone();
    let turn_id = receipt.turn_id.clone();
    let generation = receipt.generation;
    if let Some(n8_prov) = config.provider.strip_prefix("n8:") {
        let mut rx = super::n8_runner::run_n8_turn(
            state.reply_hub.clone(),
            sid.clone(),
            n8_prov.to_string(),
            config.model.clone(),
            message,
            config.n8_danger,
            workspace,
            config.n8_workspace.clone(),
        );
        tokio::spawn(async move {
            let mut saw_terminal = false;
            while let Some(event) = rx.recv().await {
                if matches!(event, GhostEvent::Done { .. } | GhostEvent::Error { .. }) {
                    saw_terminal = true;
                }
                let _ = store.append_ghost_event(&sid, &turn_id, generation, event).await;
            }
            if !saw_terminal {
                store.finish_turn(&sid, &turn_id, generation).await;
            }
        });
    } else {
        let provider = Arc::new(AnyProvider::from_config(config));
        let registry = state.registry.clone();
        let ferricula = state.ferricula.clone();
        let door_config = config.doors;
        let context_tokens = config.context_tokens;
        let mut rx = {
            let mut session = session_mutex.lock().await;
            session.run(
                message,
                registry,
                provider,
                session_mutex.clone(),
                ferricula,
                door_config,
                context_tokens,
            )
        };
        tokio::spawn(async move {
            let mut saw_terminal = false;
            while let Some(event) = rx.recv().await {
                if matches!(event, GhostEvent::Done { .. } | GhostEvent::Error { .. }) {
                    saw_terminal = true;
                }
                let _ = store.append_ghost_event(&sid, &turn_id, generation, event).await;
            }
            if !saw_terminal {
                store.finish_turn(&sid, &turn_id, generation).await;
            }
        });
    }

    Ok(receipt)
}

/// POST /api/ghost/chat — send a message, get SSE stream back.
pub async fn ghost_chat(
    State(state): State<GhostState>,
    Json(req): Json<ChatRequest>,
) -> Sse<Pin<Box<dyn Stream<Item = Result<Event, Infallible>> + Send>>> {
    // 1. Check for token setting intercept
    let mut intercept_reply = None;
    if let Some(reply) = super::bootstub::try_set_token(&req.message) {
        intercept_reply = Some(reply);
    } else if let Some(reply) = super::bootstub::try_set_provider_token(&req.message) {
        intercept_reply = Some(reply);
    }

    if let Some(reply) = intercept_reply {
        let s = async_stream::stream! {
            let event = GhostEvent::TextDelta {
                text: reply.text,
            };
            let json = serde_json::to_string(&event).unwrap_or_default();
            yield Ok::<_, Infallible>(Event::default().data(json));
            let done = GhostEvent::Done {
                stop_reason: "end_turn".into(),
                turns: 0,
            };
            let done_json = serde_json::to_string(&done).unwrap_or_default();
            yield Ok::<_, Infallible>(Event::default().data(done_json));
        };
        return Sse::new(Box::pin(s));
    }

    // Lazy-load config each request — no restart needed after setting token
    let config = match super::load_config() {
        Some(c) => c,
        None => {
            let s = async_stream::stream! {
                let event = GhostEvent::Error {
                    message: "No agent token configured. Set your API token in Settings (Ctrl+,).".into(),
                };
                let json = serde_json::to_string(&event).unwrap_or_default();
                yield Ok::<_, Infallible>(Event::default().data(json));
            };
            return Sse::new(Box::pin(s));
        }
    };

    let session_id = normalize_session_id(req.session_id.as_deref());
    let receipt = match start_durable_turn(
        &state,
        &config,
        &session_id,
        req.workspace,
        req.message,
        req.generation,
        req.idempotency_key.as_deref(),
    )
    .await
    {
        Ok(r) => r,
        Err(err) => {
            let s = async_stream::stream! {
                let event = GhostEvent::Error {
                    message: err.to_string(),
                };
                let json = serde_json::to_string(&event).unwrap_or_default();
                yield Ok::<_, Infallible>(Event::default().data(json));
            };
            return Sse::new(Box::pin(s));
        }
    };

    let (replay, rx, running) = state
        .store
        .subscribe_after(&session_id, receipt.start_seq)
        .await;
    let turn_id = receipt.turn_id;
    let s = stream_session_events(replay, rx, running, Some(turn_id), false);
    Sse::new(Box::pin(s))
}

fn stream_session_events(
    replay: Vec<super::store::JournalEvent>,
    mut rx: tokio::sync::broadcast::Receiver<super::store::JournalEvent>,
    running: bool,
    only_turn_id: Option<String>,
    follow: bool,
) -> impl Stream<Item = Result<Event, Infallible>> + Send {
    async_stream::stream! {
        let mut last_seq: u64 = 0;
        let mut saw_terminal = false;
        for rec in replay {
            if rec.seq <= last_seq {
                continue;
            }
            if let Some(ref tid) = only_turn_id {
                if &rec.turn_id != tid {
                    continue;
                }
            }
            last_seq = rec.seq;
            if let super::store::JournalPayload::Ghost { event } = rec.payload {
                if matches!(event, GhostEvent::Done { .. } | GhostEvent::Error { .. }) {
                    saw_terminal = true;
                }
                let json = serde_json::to_string(&event).unwrap_or_default();
                yield Ok::<_, Infallible>(Event::default().id(rec.seq.to_string()).data(json));
            }
        }
        if saw_terminal && !follow {
            return;
        }
        if !running && !follow {
            return;
        }
        loop {
            match rx.recv().await {
                Ok(rec) => {
                    if rec.seq <= last_seq {
                        continue;
                    }
                    if let Some(ref tid) = only_turn_id {
                        if &rec.turn_id != tid {
                            continue;
                        }
                    }
                    last_seq = rec.seq;
                    if let super::store::JournalPayload::Ghost { event } = rec.payload {
                        let is_term = matches!(event, GhostEvent::Done { .. } | GhostEvent::Error { .. });
                        let json = serde_json::to_string(&event).unwrap_or_default();
                        yield Ok::<_, Infallible>(Event::default().id(rec.seq.to_string()).data(json));
                        if is_term && !follow {
                            break;
                        }
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    }
}

/// POST /api/ghost/reply — deliver text from an active n8 Ghost run directly
/// into the Ghost SSE stream (backed by the `ghost_reply` MCP tool).
pub async fn ghost_reply(
    State(state): State<GhostState>,
    Json(body): Json<serde_json::Value>,
) -> (StatusCode, Json<serde_json::Value>) {
    let run_id = body["run_id"].as_str().unwrap_or("").trim().to_string();
    let text = body["text"].as_str().unwrap_or("").to_string();
    if run_id.is_empty() || text.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": "run_id and non-empty text are required" })),
        );
    }
    if state.reply_hub.deliver(&run_id, text).await {
        (StatusCode::OK, Json(serde_json::json!({ "ok": true, "run_id": run_id })))
    } else {
        (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "ok": false, "error": format!("no active Ghost run for run_id '{run_id}'") })),
        )
    }
}

/// GET /api/ghost/status — current agent state (scoped to `?session_id=...`).
pub async fn ghost_status(
    State(state): State<GhostState>,
    Query(q): Query<SessionQuery>,
) -> Json<serde_json::Value> {
    let has_token = super::load_config().is_some();
    let (sid, session_mutex) = state.session_for(q.session_id.as_deref()).await;
    let n8_running = state.reply_hub.is_session_running(&sid).await;
    let session = session_mutex.lock().await;
    let state_str = if n8_running {
        "running"
    } else {
        match session.state() {
            SessionState::Idle => "idle",
            SessionState::Running => "running",
            SessionState::Completed(_) => "completed",
            SessionState::Error(_) => "error",
        }
    };
    Json(serde_json::json!({
        "session_id": sid,
        "state": state_str,
        "turn": session.turn(),
        "messages": session.message_count(),
        "stop_requested": session.stop_requested(),
        "has_token": has_token,
    }))
}

/// GET /api/ghost/debug — per-turn run-loop telemetry so a dev or agent can
/// troubleshoot without the human relaying the shell: the configured
/// provider/model/endpoint, current state, and a ring buffer of the last
/// turns (which model answered, in/out tokens per turn + total, decode tps,
/// context budget, tools called, stop reason, panes opened).
pub async fn ghost_debug(
    State(state): State<GhostState>,
    Query(q): Query<SessionQuery>,
) -> Json<serde_json::Value> {
    let cfg = super::load_config();
    let (sid, session_mutex) = state.session_for(q.session_id.as_deref()).await;
    let n8_running = state.reply_hub.is_session_running(&sid).await;
    let (state_str, turn, msg_count, stop_req) = {
        let session = session_mutex.lock().await;
        let s = if n8_running {
            "running"
        } else {
            match session.state() {
                SessionState::Idle => "idle",
                SessionState::Running => "running",
                SessionState::Completed(_) => "completed",
                SessionState::Error(_) => "error",
            }
        };
        (s, session.turn(), session.message_count(), session.stop_requested())
    };   // When configured for Ollama, quickly check /api/tags so the UI can warn
    // immediately if Ollama isn't running or the chosen model isn't pulled yet.
    let mut ollama_reachable: Option<bool> = None;
    let mut model_installed: Option<bool> = None;
    let mut installed_models: Vec<String> = Vec::new();
    if let Some(ref c) = cfg {
        if c.provider == "ollama" {
            let base = c.endpoint.trim_end_matches('/');
            let resp = reqwest::Client::new()
                .get(format!("{}/api/tags", base))
                .timeout(std::time::Duration::from_millis(900))
                .send()
                .await;
            match resp {
                Ok(r) if r.status().is_success() => {
                    ollama_reachable = Some(true);
                    if let Ok(j) = r.json::<serde_json::Value>().await {
                        let all_models: Vec<String> = j["models"]
                            .as_array()
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|m| m["name"].as_str().map(String::from))
                                    .collect()
                            })
                            .unwrap_or_default();
                        let want = c.model.strip_prefix("ollama:").unwrap_or(&c.model);
                        let is_cloud = want.to_ascii_lowercase().ends_with("cloud");
                        let want_latest = if want.contains(':') {
                            want.to_string()
                        } else {
                            format!("{}:latest", want)
                        };
                        model_installed = Some(
                            is_cloud
                                || all_models
                                    .iter()
                                    .any(|m| m.eq_ignore_ascii_case(want) || m.eq_ignore_ascii_case(&want_latest)),
                        );
                        installed_models = all_models.into_iter().take(24).collect();
                    }
                }
                _ => {
                    ollama_reachable = Some(false);
                }
            }
        }
    }
    Json(serde_json::json!({
        "state": state_str,
        "turn": turn,
        "messages": msg_count,
        "stop_requested": stop_req,
        "provider": cfg.as_ref().map(|c| c.provider.clone()),
        "model": cfg.as_ref().map(|c| c.model.clone()),
        "endpoint": cfg.as_ref().map(|c| c.endpoint.clone()),
        "context_tokens_cfg": cfg.as_ref().map(|c| c.context_tokens),
        "doors_enabled": cfg.as_ref().map(|c| c.doors.enabled),
        "doors_small": cfg.as_ref().map(|c| c.doors.small),
        "ollama_reachable": ollama_reachable,
        "model_installed": model_installed,
        "installed_models": installed_models,
        "unread_mail": crate::messaging::ghost_unread_count(),
        "v2_sessions": true,
        "turns": super::agent::ghost_debug_snapshot(),
    }))
}

/// GET /api/ghost/history — return chat messages from Ferricula for restoring the UI.
pub async fn ghost_history(State(state): State<GhostState>) -> Json<serde_json::Value> {
    let turns = state.ferricula.history(50).await;
    let messages: Vec<serde_json::Value> = turns
        .into_iter()
        .map(|(role, content)| serde_json::json!({ "role": role, "content": content }))
        .collect();
    Json(serde_json::json!({ "messages": messages }))
}

/// GET /api/ghost/memory — inspect Ferricula memory state.
pub async fn ghost_memory(State(state): State<GhostState>) -> Json<serde_json::Value> {
    let info = state.ferricula.config_json();
    let history = state.ferricula.history(20).await;
    let recent: Vec<serde_json::Value> = history
        .into_iter()
        .map(|(role, content)| serde_json::json!({ "role": role, "content": content }))
        .collect();

    Json(serde_json::json!({
        "config": info,
        "recent_history": recent,
    }))
}

/// POST /api/ghost/inject — queue a user message while the agent is
/// running. The agent drains the queue between API calls and splices the
/// messages into its next user turn so they're read without a hard
/// interrupt. Body: { message: string }.
pub async fn ghost_inject(
    State(state): State<GhostState>,
    Json(body): Json<serde_json::Value>,
) -> Json<serde_json::Value> {
    let msg = body["message"].as_str().unwrap_or("").trim().to_string();
    if msg.is_empty() {
        return Json(serde_json::json!({
            "ok": false,
            "error": "message is required"
        }));
    }
    let (_, session_mutex) = state.session_for(body["session_id"].as_str()).await;
    let session = session_mutex.lock().await;
    session.inject_user_message(msg);
    Json(serde_json::json!({ "ok": true }))
}

/// POST /api/ghost/ui-response — renderer reports a user response to a
/// pending show_* widget. Body: { id, value? } or { id, dismissed: true }.
pub async fn ghost_ui_response(
    State(state): State<GhostState>,
    Json(body): Json<serde_json::Value>,
) -> Json<serde_json::Value> {
    let id = body["id"].as_str().unwrap_or("").trim().to_string();
    if id.is_empty() {
        return Json(serde_json::json!({
            "ok": false,
            "error": "id is required"
        }));
    }
    let response = if body["dismissed"].as_bool().unwrap_or(false) {
        super::registry::UiResponse::Dismissed
    } else {
        // Accept any JSON for value (string, number, array, object).
        super::registry::UiResponse::Value(body["value"].clone())
    };
    let resolved = state.registry.resolve_ui_response(&id, response).await;
    Json(serde_json::json!({ "ok": resolved, "id": id }))
}

/// POST /api/ghost/stop — request that ONLY this session's running agent / n8 turn stop.
pub async fn ghost_stop(
    State(state): State<GhostState>,
    Query(q): Query<SessionQuery>,
    body: axum::body::Bytes,
) -> &'static str {
    let sid_opt = session_id_from_query_or_bytes(&q, &body);
    let (sid, session_mutex) = state.session_for(sid_opt.as_deref()).await;
    state.reply_hub.request_stop_for_session(&sid).await;
    let session = session_mutex.lock().await;
    session.request_stop();
    "stop requested"
}

/// POST /api/ghost/continue — clear a pending stop request for this session.
pub async fn ghost_continue(
    State(state): State<GhostState>,
    Query(q): Query<SessionQuery>,
    body: axum::body::Bytes,
) -> &'static str {
    let sid_opt = session_id_from_query_or_bytes(&q, &body);
    let (_, session_mutex) = state.session_for(sid_opt.as_deref()).await;
    let session = session_mutex.lock().await;
    session.continue_run();
    "continuing"
}

/// POST /api/ghost/reset — clear conversation for this session.
pub async fn ghost_reset(
    State(state): State<GhostState>,
    Query(q): Query<SessionQuery>,
    body: axum::body::Bytes,
) -> &'static str {
    let sid_opt = session_id_from_query_or_bytes(&q, &body);
    let (sid, session_mutex) = state.session_for(sid_opt.as_deref()).await;
    state.reply_hub.request_stop_for_session(&sid).await;
    let mut session = session_mutex.lock().await;
    session.reset();
    let _ = state.store.reset_session(&sid).await;
    "ok"
}

/// POST /api/ghost/window-closed — notify this session that its chat pane/window closed.
pub async fn ghost_window_closed(
    State(state): State<GhostState>,
    Query(q): Query<SessionQuery>,
    body: axum::body::Bytes,
) -> &'static str {
    let sid_opt = session_id_from_query_or_bytes(&q, &body);
    let (sid, session_mutex) = state.session_for(sid_opt.as_deref()).await;
    state.reply_hub.request_stop_for_session(&sid).await;
    let session = session_mutex.lock().await;
    session.notify_window_closed();
    "ok"
}

/// GET /api/ghost/session — full current session messages for analysis/reporting.
pub async fn ghost_session_dump(
    State(state): State<GhostState>,
    Query(q): Query<SessionQuery>,
) -> Json<serde_json::Value> {
    let (sid, session_mutex) = state.session_for(q.session_id.as_deref()).await;
    let session = session_mutex.lock().await;
    let messages = session.messages();
    Json(serde_json::json!({
        "session_id": sid,
        "turn": session.turn(),
        "message_count": session.message_count(),
        "messages": messages,
    }))
}

// ─── Widget data + action endpoints (backs the tool_mount SSE event) ───────

fn widget_error_response(err: WidgetError) -> (StatusCode, Json<serde_json::Value>) {
    let status = StatusCode::from_u16(err.status_code()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, Json(serde_json::json!({ "ok": false, "error": err.to_string() })))
}

/// GET /api/ghost/widget/:id/data?key=<name> — read a data value that the
/// agent stashed for this mount. 403 if the key isn't in the mount's
/// `exposes` allowlist; 404 if the widget doesn't exist or was dismissed.
pub async fn ghost_widget_data(
    State(state): State<GhostState>,
    Path(id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let key = params.get("key").map(|s| s.as_str()).unwrap_or("").trim();
    if key.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": "?key= is required" })),
        ));
    }
    let store = state.registry.widget_store();
    match store.get_data(&id, key) {
        Ok(value) => Ok(Json(serde_json::json!({ "ok": true, "value": value }))),
        Err(e) => Err(widget_error_response(e)),
    }
}

/// POST /api/ghost/widget/:id/action — widget requests an agent action.
/// Body: `{ "action": "<name>", "args": <any-json> }`. The action is queued
/// (not invoked); the agent reads the queue at the top of its next loop
/// iteration and decides whether to honor it. 403 if `action` not in the
/// mount's `permits` allowlist; 404 if the widget is gone.
pub async fn ghost_widget_action(
    State(state): State<GhostState>,
    Path(id): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> Result<(StatusCode, Json<serde_json::Value>), (StatusCode, Json<serde_json::Value>)> {
    let action_name = body["action"].as_str().unwrap_or("").trim().to_string();
    if action_name.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": "'action' is required" })),
        ));
    }
    let args = body.get("args").cloned().unwrap_or(serde_json::Value::Null);
    let store = state.registry.widget_store();
    match store.queue_action(&id, WidgetAction { action: action_name, args }) {
        Ok(()) => Ok((StatusCode::ACCEPTED, Json(serde_json::json!({ "ok": true })))),
        Err(e) => Err(widget_error_response(e)),
    }
}

// ─── Capabilities probe (boot-level for the shell page) ────────────────────

/// POST /api/ghost/widget/:id/data — live `agent → widget` data update.
pub async fn ghost_widget_update_data(
    State(state): State<GhostState>,
    Path(id): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let patch: HashMap<String, serde_json::Value> = body
        .get("data")
        .and_then(|v| v.as_object())
        .or_else(|| body.as_object())
        .map(|o| o.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default();
    let also_expose = body.get("expose").and_then(|v| v.as_bool()).unwrap_or(true);
    let store = state.registry.widget_store();
    match store.update_data(&id, patch, also_expose) {
        Ok((version, data)) => Ok(Json(serde_json::json!({ "ok": true, "version": version, "data": data }))),
        Err(e) => Err(widget_error_response(e)),
    }
}

/// GET /api/ghost/widget/:id/all — all exposed data + monotonic version.
pub async fn ghost_widget_all_data(
    State(state): State<GhostState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let store = state.registry.widget_store();
    match store.get_all_exposed_data(&id) {
        Ok((version, data)) => Ok(Json(serde_json::json!({ "ok": true, "version": version, "data": data }))),
        Err(e) => Err(widget_error_response(e)),
    }
}

/// POST /api/ghost/widget/:id/state — widget reports structured state.
pub async fn ghost_widget_post_state(
    State(state): State<GhostState>,
    Path(id): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let payload = body.get("state").cloned().unwrap_or(body);
    let store = state.registry.widget_store();
    match store.set_state(&id, payload) {
        Ok(()) => Ok(Json(serde_json::json!({ "ok": true }))),
        Err(e) => Err(widget_error_response(e)),
    }
}

/// GET /api/ghost/widget/:id/state — read reported state (403 unless `agent_readable: true`).
pub async fn ghost_widget_get_state(
    State(state): State<GhostState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let store = state.registry.widget_store();
    match store.get_state(&id) {
        Ok(val) => Ok(Json(serde_json::json!({ "ok": true, "state": val }))),
        Err(e) => Err(widget_error_response(e)),
    }
}

/// GET /api/ghost/widget/:id/page — serves a Tier 3 mounted app in a full Hyperia WebPane.
pub async fn ghost_widget_page(
    State(state): State<GhostState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let store = state.registry.widget_store();
    match store.render_page_html(&id) {
        Some(html) => (
            StatusCode::OK,
            [(
                axum::http::header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self'; img-src data: 'self';",
            )],
            Html(html),
        )
            .into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Html("<!doctype html><body style='background:#0f1218;color:#c8d3e0;font-family:monospace;padding:24px'>Widget not found or dismissed.</body>".to_string()),
        )
            .into_response(),
    }
}

/// GET /api/ghost/widgets — list currently active mounts.
pub async fn ghost_widget_list(State(state): State<GhostState>) -> Json<serde_json::Value> {
    let store = state.registry.widget_store();
    let mounts: Vec<serde_json::Value> = store
        .list_mounts()
        .into_iter()
        .map(|(id, meta)| {
            serde_json::json!({
                "id": id,
                "name": meta.name,
                "surface": meta.surface,
                "agent_readable": meta.agent_readable,
                "data_version": meta.data_version,
                "exposes": meta.exposes,
                "permits": meta.permits,
                "page_url": format!("/api/ghost/widget/{}/page", id),
            })
        })
        .collect();
    Json(serde_json::json!({ "ok": true, "widgets": mounts }))
}

/// GET /api/ghost/capabilities — what the sidecar can do right now. Probed
/// fresh per call (cheap: a config read + two short HTTP HEAD/GET to
/// ollama + ferricula). The shell page uses this to pick boot level:
///   none      — no token, no ollama, no ferricula → bootstub micro-agent
///   local     — ollama only
///   frontier  — token only
///   hybrid    — both
pub async fn ghost_capabilities(State(state): State<GhostState>) -> Json<serde_json::Value> {
    use std::time::Duration;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(1500))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());

    // Provider tokens — read straight off the config file (no model needed).
    let cfg = super::super::ghost::load_config();
    let active_provider = cfg.as_ref().map(|c| c.provider.clone()).unwrap_or_default();
    let mut active_model = cfg.as_ref().map(|c| c.model.clone()).unwrap_or_default();

    // Read raw config for per-provider token presence (independent of
    // load_config's fallback semantics).
    let raw_cfg = config_raw().unwrap_or(serde_json::Value::Null);
    let providers = &raw_cfg["config"]["providers"];

    // Raw `agent.model` read straight off disk — distinguishes "user has
    // never picked a model" (empty in JSON) from "load_config defaulted to
    // llama3.2 because nothing was set". We auto-pick only when the raw
    // JSON shows no model — respect explicit user choices even if the
    // model isn't installed.
    let raw_agent_model = raw_cfg["config"]["agent"]["model"]
        .as_str()
        .unwrap_or("")
        .trim()
        .to_string();
    let raw_agent_provider = raw_cfg["config"]["agent"]["provider"]
        .as_str()
        .unwrap_or("")
        .trim()
        .to_lowercase();
    let has_token = |name: &str| -> bool {
        // The Hyperia Agent config pane's key (config.agent.keys.<name>) counts.
        if raw_cfg["config"]["agent"]["keys"][name].as_str().map(|s| !s.trim().is_empty()).unwrap_or(false) {
            return true;
        }
        if providers[name]["token"].as_str().map(|s| !s.is_empty()).unwrap_or(false) {
            return true;
        }
        let env_keys = match name {
            "anthropic" => vec!["ANTHROPIC_API_KEY", "ANTHROPIC_TOKEN"],
            "openai" => vec!["OPENAI_API_KEY", "OPENAI_TOKEN"],
            "gemini" => vec!["GEMINI_API_KEY", "GEMINI_TOKEN"],
            "grok" => vec!["XAI_API_KEY", "GROK_API_KEY"],
            _ => vec![],
        };
        for key in env_keys {
            if raw_cfg["config"]["env"][key].as_str().map(|s| !s.trim().is_empty()).unwrap_or(false) {
                return true;
            }
            if std::env::var(key).map(|s| !s.trim().is_empty()).unwrap_or(false) {
                return true;
            }
        }
        false
    };

    // Ollama probe — try /api/version, then /api/tags to list installed models.
    let mut ollama_endpoint = providers["ollama"]["endpoint"]
        .as_str()
        .unwrap_or("http://localhost:11434")
        .trim_end_matches('/')
        .to_string();
    if std::path::Path::new("/.dockerenv").exists() {
        if ollama_endpoint == "http://localhost:11434" || ollama_endpoint == "http://127.0.0.1:11434" {
            ollama_endpoint = "http://host.docker.internal:11434".to_string();
        }
    }
    let ollama_reachable = client
        .get(format!("{}/api/version", ollama_endpoint))
        .send()
        .await
        .map(|r| r.status().is_success())
        .unwrap_or(false);
    let mut ollama_models: Vec<String> = Vec::new();
    if ollama_reachable {
        if let Ok(resp) = client.get(format!("{}/api/tags", ollama_endpoint)).send().await {
            if let Ok(j) = resp.json::<serde_json::Value>().await {
                if let Some(arr) = j["models"].as_array() {
                    for m in arr {
                        if let Some(n) = m["name"].as_str() {
                            ollama_models.push(n.to_string());
                        }
                    }
                }
            }
        }
    }

    // Ferricula probe — config.json() returns base_url. We just check reachable.
    let ferricula_info = state.ferricula.config_json();
    let ferricula_base = ferricula_info["base_url"].as_str().unwrap_or("").to_string();
    let ferricula_reachable = if ferricula_base.is_empty() {
        false
    } else {
        client
            .get(format!("{}/status", ferricula_base.trim_end_matches('/')))
            .send()
            .await
            .map(|r| r.status().is_success())
            .unwrap_or(false)
    };

    let has_anthropic = has_token("anthropic");
    let has_openai = has_token("openai");
    let has_gemini = has_token("gemini");
    let has_frontier = has_anthropic || has_openai || has_gemini;

    let level = match (has_frontier, ollama_reachable) {
        (true, true) => "hybrid",
        (true, false) => "frontier",
        (false, true) => "local",
        (false, false) => "none",
    };

    // Auto-pick model: if the user hasn't explicitly chosen a model AND
    // provider=ollama AND ollama has at least one model installed, write
    // the first installed model to the shared Hyperia config so the agent
    // doesn't fall back to the hardcoded llama3.2 (which often isn't
    // pulled). Respects explicit user choices — only fires when the raw
    // JSON `agent.model` is empty. Picks the first model that isn't a
    // pure embedding/OCR specialist when possible.
    let needs_autopick = raw_agent_model.is_empty()
        && (raw_agent_provider.is_empty() || raw_agent_provider == "ollama")
        && ollama_reachable
        && !ollama_models.is_empty();
    if needs_autopick {
        let pick = pick_default_ollama_model(&ollama_models);
        if let Err(e) = write_agent_model("ollama", &pick) {
            tracing::warn!("auto-pick model failed to write config: {}", e);
        } else {
            tracing::info!("auto-picked ollama model '{}' (no model was configured)", pick);
            active_model = pick.clone();
        }
    }

    Json(serde_json::json!({
        "sidecar": env!("CARGO_PKG_VERSION"),
        "level": level,
        // Per-provider default model ids for the UI pickers — served from the
        // models registry so shell.html / agent-config.html never hardcode ids.
        "model_defaults": crate::models::model_defaults_json(),
        "agent": {
            "provider": if needs_autopick { "ollama".to_string() } else { active_provider },
            "model": active_model,
            "auto_picked": needs_autopick,
        },
        "providers": {
            "anthropic": { "token": has_anthropic },
            "openai":    { "token": has_openai },
            "gemini":    { "token": has_gemini },
            "ollama":    {
                "reachable": ollama_reachable,
                "endpoint": ollama_endpoint,
                "models":   ollama_models,
                "disabled": false,
            }
        },
        "ferricula": {
            "reachable": ferricula_reachable,
            "base_url":  ferricula_base,
        }
    }))
}

fn config_raw() -> Option<serde_json::Value> {
    let path = super::config_path()?;
    let content = std::fs::read_to_string(&path).ok()?;
    serde_json::from_str(&content).ok()
}

/// Pick a sensible default ollama model from the installed list. Prefers
/// general chat models over embedding/OCR specialists. Stable order: scan
/// the installed list once, return the first non-specialist; fall back to
/// the first installed model if everything looks specialized.
fn pick_default_ollama_model(installed: &[String]) -> String {
    let is_specialist = |name: &str| -> bool {
        let n = name.to_lowercase();
        n.contains("embed")
            || n.contains("nomic-embed")
            || n.contains("mxbai")
            || n.contains("ocr")
            || n.contains("guard")
            || n.contains("rerank")
    };
    installed
        .iter()
        .find(|m| !is_specialist(m))
        .cloned()
        .or_else(|| installed.first().cloned())
        .unwrap_or_default()
}

/// Write `config.agent.{provider, model}` to the shared Hyperia config,
/// preserving all other config keys. Shared by /set-model and the
/// capabilities auto-pick path.
fn write_agent_model(provider: &str, model: &str) -> std::io::Result<()> {
    let path = config_raw_path()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no home dir"))?;
    let mut json: serde_json::Value = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| serde_json::json!({ "config": {} }));
    if !json["config"].is_object() {
        json["config"] = serde_json::json!({});
    }
    if !json["config"]["agent"].is_object() {
        json["config"]["agent"] = serde_json::json!({});
    }
    json["config"]["agent"]["provider"] = serde_json::json!(provider);
    json["config"]["agent"]["model"] = serde_json::json!(model);
    crate::util::write_json_file_atomic(&path, &json)
}

// ─── Set agent provider+model — small targeted writer for the shell picker ─

/// POST /api/ghost/set-model — set `config.agent.provider` and
/// `config.agent.model` in the shared Hyperia config. Used by the shell's
/// model picker. Preserves all other config keys. Body:
///   { "provider": "ollama" | "anthropic" | "openai" | "gemini",
///     "model":    "gemma2:2b" | "claude-sonnet-4-6" | ... }
pub async fn ghost_set_model(
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let provider = body["provider"].as_str().unwrap_or("").trim().to_lowercase();
    let model = body["model"].as_str().unwrap_or("").trim().to_string();
    if provider.is_empty() || model.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": "provider and model are required" })),
        ));
    }
    let path = match config_raw_path() {
        Some(p) => p,
        None => {
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "ok": false, "error": "couldn't resolve $HOME / $USERPROFILE" })),
            ));
        }
    };
    match write_agent_model(&provider, &model) {
        Ok(_) => Ok(Json(serde_json::json!({
            "ok": true,
            "agent": { "provider": provider, "model": model },
        }))),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
        )),
    }
}

/// POST /api/ghost/wipe-config — reset the shared Hyperia config to {"config": {}}.
pub async fn ghost_wipe_config(
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let path = match config_raw_path() {
        Some(p) => p,
        None => {
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "ok": false, "error": "couldn't resolve $HOME / $USERPROFILE" })),
            ));
        }
    };
    let empty_cfg = serde_json::json!({ "config": {} });
    match crate::util::write_json_file_atomic(&path, &empty_cfg) {
        Ok(_) => Ok(Json(serde_json::json!({ "ok": true }))),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
        )),
    }
}

pub fn config_raw_path() -> Option<std::path::PathBuf> {
    super::config_path()
}

// ─── Assets: paste / drop / upload — appear inline in the shell ──────────

/// POST /api/ghost/asset — raw-bytes upload. Body: file bytes.
/// Headers:
///   content-type: image/png | image/jpeg | application/pdf | text/plain | …
///   x-filename:   original filename if known (else any short label)
/// Returns AssetMeta JSON. 25 MB cap (route-layer DefaultBodyLimit).
pub async fn ghost_asset_upload(
    State(state): State<GhostState>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let content_type = headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_string();
    let filename = headers
        .get("x-filename")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
        .unwrap_or_else(|| {
            // Synthesize from content-type if the client didn't supply one
            // (clipboard pastes don't carry filenames).
            let ext = content_type
                .split('/')
                .nth(1)
                .unwrap_or("bin")
                .split(';')
                .next()
                .unwrap_or("bin");
            format!("pasted.{}", ext)
        });
    if body.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": "empty body" })),
        ));
    }
    match state.assets.store(content_type.clone(), filename.clone(), &body) {
        Ok(meta) => Ok(Json(serde_json::json!({
            "ok": true,
            "id": meta.id,
            "url": format!("/api/ghost/asset/{}", meta.id),
            "content_type": meta.content_type,
            "filename": meta.filename,
            "size": meta.size,
            "created_ts": meta.created_ts,
        }))),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
        )),
    }
}

/// GET /api/ghost/asset/:id — serve the asset's raw bytes with its
/// original content-type. 404 if unknown.
pub async fn ghost_asset_get(
    State(state): State<GhostState>,
    Path(id): Path<String>,
) -> Result<axum::response::Response, StatusCode> {
    let (path, ct, _filename) = state.assets.get(&id).ok_or(StatusCode::NOT_FOUND)?;
    let bytes = std::fs::read(&path).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let mut response = (
        [(axum::http::header::CONTENT_TYPE, ct)],
        bytes,
    )
        .into_response();
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        "public, max-age=86400".parse().unwrap(),
    );
    Ok(response)
}

/// GET /api/ghost/assets — list all stored assets. Used by the shell on
/// load to restore the asset row state after a refresh.
pub async fn ghost_asset_list(
    State(state): State<GhostState>,
) -> Json<serde_json::Value> {
    let items = state.assets.list();
    let mapped: Vec<serde_json::Value> = items
        .into_iter()
        .map(|m| {
            serde_json::json!({
                "id": m.id,
                "url": format!("/api/ghost/asset/{}", m.id),
                "content_type": m.content_type,
                "filename": m.filename,
                "size": m.size,
                "created_ts": m.created_ts,
            })
        })
        .collect();
    Json(serde_json::json!({ "assets": mapped }))
}

// ─── Bootstub: Level-0 micro-agent for when no model is wired ──────────────

/// POST /api/ghost/bootchat — pre-LLM bootstrap responder. The shell routes
/// here instead of `/chat` when `/capabilities` reports `level: "none"`.
/// Body: `{ "message": "..." }`. Returns `BootReply { text, system,
/// config_changed }`. When `config_changed` is true the shell re-probes
/// capabilities so it can flip levels and start routing to `/chat`.
pub async fn ghost_bootchat(
    Json(body): Json<serde_json::Value>,
) -> Json<super::bootstub::BootReply> {
    let msg = body["message"].as_str().unwrap_or("").to_string();
    Json(super::bootstub::handle(&msg))
}

// ─── Hyperia Agent configuration (epic #131) ────────────────────────────────
// GET /agent/config serves the config page; the API reads/writes
// config.agent.* in the shared Hyperia config (hand-editable by design).
// API keys live in config.agent.keys.<provider> — PLAINTEXT for now, moves to
// the OS keystore with #130.

/// GET /agent/config — the Hyperia Agent configuration page.
/// GET /guide — the web-pane start page: DuckDuckGo/URL search bar + the
/// Hyperia field guide (MCP add commands, basics, links to the agent).
pub async fn guide_page() -> impl IntoResponse {
    Html(include_str!("../../static/guide.html"))
}

pub(crate) fn read_shared_config() -> serde_json::Value {
    config_raw_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| serde_json::json!({ "config": {} }))
}

/// GET /api/agent/config — current agent config. Keys are reported as
/// booleans (set / not set), never echoed back.
pub async fn get_agent_config() -> Json<serde_json::Value> {
    let json = read_shared_config();
    let agent = &json["config"]["agent"];
    let keys = agent["keys"].as_object();
    let has_key = |p: &str| {
        super::read_provider_key_keyring(p).is_some()
            || keys
                .map(|k| k.get(p).and_then(|v| v.as_str()).map(|s| !s.is_empty()).unwrap_or(false))
                .unwrap_or(false)
    };
    // Configured = provider+model chosen, and (local provider OR its key set).
    let provider = agent["provider"].as_str().unwrap_or("").to_string();
    let model = agent["model"].as_str().unwrap_or("").to_string();
    // Configured = provider+model chosen, and (local/n8 provider OR its key set).
    let local = provider == "ollama" || provider.starts_with("n8:");
    let configured = !provider.is_empty() && !model.is_empty() && (local || has_key(&provider));
    Json(serde_json::json!({
        "ok": true,
        "configured": configured,
        "provider": provider,
        "model": model,
        "keys": {
            "anthropic": has_key("anthropic"),
            "openai": has_key("openai"),
            "grok": has_key("grok"),
            "gemini": has_key("gemini"),
        },
        // Per-service settings (ports etc.) — config.agent.services.<name>.
        // Per-service settings (ports, URLs, modes) — config.agent.services.<name>.
        "services": agent["services"].clone(),
        // Ferricula / Steve summary (never echoes raw tokens).
        "ferricula": {
            "url": json["config"]["ferricula"]["targets"]["steve"]["url"]
                .as_str()
                .or_else(|| json["config"]["ferricula"]["url"].as_str())
                .unwrap_or(""),
            "mode": json["config"]["ferricula"]["targets"]["steve"]["mode"]
                .as_str()
                .or_else(|| json["config"]["ferricula"]["mode"].as_str())
                .unwrap_or("off"),
            "has_token": super::ferricula::resolve_operator_token(&json).is_some(),
        },
        // Opt-in Nemesis8 `--danger` flag (default false; toggled via TUI checkbox).
        "n8_danger": agent["n8_danger"].as_bool().unwrap_or(false),
        "n8_workspace": agent["n8_workspace"].as_str().unwrap_or(""),
        // Per-model overrides map (`config.agent.model_settings.<model_id>`).
        "model_settings": agent["model_settings"].is_object().then(|| agent["model_settings"].clone()).unwrap_or_else(|| serde_json::json!({})),
        "active_model_settings": crate::models::resolve_model_settings(
            &provider,
            &model,
            json["config"]["providers"][&provider]["endpoint"].as_str().unwrap_or(""),
            agent,
        ),
        // Absolute path of the hand-editable config file.
        "config_path": config_raw_path().map(|p| p.to_string_lossy().to_string()).unwrap_or_default(),
    }))
}

/// POST /api/agent/config — write provider/model and any pasted keys into the
/// shared config. Body: { provider?, model?, keys?: {anthropic?, ...} }.
/// Empty-string key = leave unchanged; "-" = clear. Empty provider is ignored
/// (Hyperia is always in the agent list; there is no unconfigure).
pub async fn post_agent_config(
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let path = config_raw_path().ok_or_else(|| {
        (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"ok": false, "error": "no home dir"})))
    })?;
    let mut json = read_shared_config();
    if !json["config"].is_object() {
        json["config"] = serde_json::json!({});
    }
    if !json["config"]["agent"].is_object() {
        json["config"]["agent"] = serde_json::json!({});
    }
    // Hyperia is ALWAYS in the agent list and always configurable — there is
    // no "unconfigure". An empty provider is simply ignored.
    if let Some(p) = body["provider"].as_str() {
        if !p.is_empty() {
            json["config"]["agent"]["provider"] = serde_json::json!(p.to_lowercase());
        }
    }
    if let Some(m) = body["model"].as_str() {
        if !m.is_empty() {
            json["config"]["agent"]["model"] = serde_json::json!(m);
        }
    }
    if let Some(keys) = body["keys"].as_object() {
        if !json["config"]["agent"]["keys"].is_object() {
            json["config"]["agent"]["keys"] = serde_json::json!({});
        }
        for (k, v) in keys {
            if let Some(val) = v.as_str() {
                if val == "-" {
                    super::delete_provider_key_keyring(k);
                    json["config"]["agent"]["keys"][k] = serde_json::json!("");
                } else if !val.is_empty() {
                    // Store provider keys in OS credential store (H08); fall back
                    // to hyperia.json only if no OS keyring is available.
                    if super::write_provider_key_keyring(k, val) {
                        json["config"]["agent"]["keys"][k] = serde_json::json!("");
                    } else {
                        json["config"]["agent"]["keys"][k] = serde_json::json!(val);
                    }
                }
            }
        }
    }
    if let Some(svcs) = body["services"].as_object() {
        if !json["config"]["agent"]["services"].is_object() {
            json["config"]["agent"]["services"] = serde_json::json!({});
        }
        for (name, val) in svcs {
            if val.is_object() && json["config"]["agent"]["services"][name].is_object() {
                if let (Some(dst), Some(src)) = (
                    json["config"]["agent"]["services"][name].as_object_mut(),
                    val.as_object(),
                ) {
                    for (k, v) in src {
                        dst.insert(k.clone(), v.clone());
                    }
                }
            } else {
                json["config"]["agent"]["services"][name] = val.clone();
            }
        }
    }
    if let Some(fc) = body["ferricula"].as_object() {
        if !json["config"]["ferricula"].is_object() {
            json["config"]["ferricula"] = serde_json::json!({});
        }
        if !json["config"]["ferricula"]["targets"].is_object() {
            json["config"]["ferricula"]["targets"] = serde_json::json!({});
        }
        if !json["config"]["ferricula"]["targets"]["steve"].is_object() {
            json["config"]["ferricula"]["targets"]["steve"] = serde_json::json!({});
        }
        if let Some(u) = fc.get("url").and_then(|v| v.as_str()) {
            let trimmed = u.trim().trim_end_matches('/');
            json["config"]["ferricula"]["url"] = serde_json::json!(trimmed);
            json["config"]["ferricula"]["targets"]["steve"]["url"] = serde_json::json!(trimmed);
        }
        if let Some(m) = fc.get("mode").and_then(|v| v.as_str()) {
            let norm = m.trim().to_ascii_lowercase();
            if matches!(norm.as_str(), "off" | "talk_only" | "read_only" | "read_write") {
                json["config"]["ferricula"]["mode"] = serde_json::json!(norm);
                json["config"]["ferricula"]["targets"]["steve"]["mode"] = serde_json::json!(norm);
            }
        }
        if let Some(tp) = fc.get("token_path").and_then(|v| v.as_str()) {
            json["config"]["ferricula"]["token_path"] = serde_json::json!(tp.trim());
        }
        if let Some(tok) = fc.get("token").and_then(|v| v.as_str()) {
            let trimmed = tok.trim();
            if trimmed == "-" {
                super::ferricula::delete_operator_token();
            } else if !trimmed.is_empty() {
                let _ = super::ferricula::save_operator_token(trimmed);
            }
        }
    }
    if let Some(danger) = body["n8_danger"].as_bool() {
        json["config"]["agent"]["n8_danger"] = serde_json::json!(danger);
    }
    if let Some(ws) = body["n8_workspace"].as_str() {
        json["config"]["agent"]["n8_workspace"] = serde_json::json!(ws.trim());
    }
    if let Some(ms_map) = body["model_settings"].as_object() {
        if !json["config"]["agent"]["model_settings"].is_object() {
            json["config"]["agent"]["model_settings"] = serde_json::json!({});
        }
        let target = json["config"]["agent"]["model_settings"].as_object_mut().unwrap();
        for (model_id, val) in ms_map {
            let key = model_id.trim();
            if key.is_empty() {
                continue;
            }
            if val.is_null() {
                target.remove(key);
                continue;
            }
            if let Some(obj) = val.as_object() {
                let mut clean = serde_json::Map::new();
                if let Some(b) = obj.get("think").and_then(|v| v.as_bool()) {
                    clean.insert("think".into(), serde_json::json!(b));
                }
                if let Some(t) = obj.get("temperature").and_then(|v| v.as_f64()) {
                    if (0.0..=2.0).contains(&t) {
                        clean.insert("temperature".into(), serde_json::json!(t));
                    }
                }
                if let Some(m) = obj.get("max_output_tokens").and_then(|v| v.as_u64()) {
                    if m >= 256 && m <= 262_144 {
                        clean.insert("max_output_tokens".into(), serde_json::json!(m as u32));
                    }
                }
                if let Some(c) = obj.get("context_tokens").and_then(|v| v.as_u64()) {
                    if c >= 2048 && c <= 2_000_000 {
                        clean.insert("context_tokens".into(), serde_json::json!(c as usize));
                    }
                }
                if let Some(td) = obj.get("tool_doors").and_then(|v| v.as_str()) {
                    let norm = td.trim().to_ascii_lowercase();
                    if matches!(norm.as_str(), "auto" | "on" | "off") {
                        clean.insert("tool_doors".into(), serde_json::json!(norm));
                    }
                }
                if let Some(xf) = obj.get("xml_tool_fallback").and_then(|v| v.as_bool()) {
                    clean.insert("xml_tool_fallback".into(), serde_json::json!(xf));
                }
                if clean.is_empty() {
                    target.remove(key);
                } else {
                    target.insert(key.to_string(), serde_json::Value::Object(clean));
                }
            }
        }
    }
    match crate::util::write_json_file_atomic(&path, &json) {
        Ok(_) => Ok(Json(serde_json::json!({"ok": true}))),
        Err(e) => Err((StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"ok": false, "error": e.to_string()})))),
    }
}

/// GET /api/agent/keycheck — probe each frontier provider with the configured
/// key. Status: "none" (no key), "ok" (auth works), "payment" (billing/quota),
/// "bad" (rejected), "error" (unreachable).
pub async fn get_agent_keycheck() -> Json<serde_json::Value> {
    let cfgj = read_shared_config();
    let key_for = |p: &str| -> String {
        let k = cfgj["config"]["agent"]["keys"][p].as_str().unwrap_or("").trim().to_string();
        if !k.is_empty() { return k; }
        let k = cfgj["config"]["providers"][p]["token"].as_str().unwrap_or("").trim().to_string();
        if !k.is_empty() { return k; }
        let envs: &[&str] = match p {
            "anthropic" => &["ANTHROPIC_API_KEY"], "openai" => &["OPENAI_API_KEY"],
            "gemini" => &["GEMINI_API_KEY"], "grok" => &["XAI_API_KEY", "GROK_API_KEY"], _ => &[],
        };
        envs.iter().find_map(|e| std::env::var(e).ok()).map(|s| s.trim().to_string()).unwrap_or_default()
    };
    let client = reqwest::Client::new();
    let probe = |p: &'static str| {
        let key = key_for(p);
        let client = client.clone();
        async move {
            if key.is_empty() { return (p, "none".to_string()); }
            let req = match p {
                "anthropic" => client.get("https://api.anthropic.com/v1/models")
                    .header("x-api-key", &key).header("anthropic-version", "2023-06-01"),
                "openai" => client.get("https://api.openai.com/v1/models").bearer_auth(&key),
                "grok" => client.get("https://api.x.ai/v1/models").bearer_auth(&key),
                _ => client.get(format!("https://generativelanguage.googleapis.com/v1beta/models?key={}", key)),
            };
            match req.timeout(std::time::Duration::from_secs(6)).send().await {
                Ok(r) => {
                    let s = r.status().as_u16();
                    let body = r.text().await.unwrap_or_default().to_lowercase();
                    let st = if s == 200 { "ok" }
                    else if s == 402 || s == 429 || body.contains("quota") || body.contains("billing") || body.contains("credit") { "payment" }
                    else { "bad" };
                    (p, st.to_string())
                }
                Err(_) => (p, "error".to_string()),
            }
        }
    };
    let (a, o, g, x) = tokio::join!(probe("anthropic"), probe("openai"), probe("gemini"), probe("grok"));
    Json(serde_json::json!({"ok": true, "providers": {a.0: a.1, o.0: o.1, g.0: g.1, x.0: x.1}}))
}

/// GET /api/agent/services — detect local Hyperia/DBD services on this host:
/// Nemesis8, Ollama, Ollaya, Grub Crawler, and Ferricula (Steve).
pub async fn get_agent_services() -> Json<serde_json::Value> {
    // docker ps (5s guard) — absent/timed-out docker = containers undetected.
    let docker = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        tokio::process::Command::new("docker")
            .args(["ps", "--format", "{{.Names}}\t{{.Image}}\t{{.Ports}}\t{{.Status}}"])
            .output(),
    )
    .await
    .ok()
    .and_then(|r| r.ok());
    let rows: Vec<(String, String, String, String)> = docker
        .as_ref()
        .filter(|o| o.status.success())
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .filter_map(|l| {
                    let p: Vec<&str> = l.split('\t').collect();
                    (p.len() >= 4).then(|| (p[0].to_string(), p[1].to_string(), p[2].to_string(), p[3].to_string()))
                })
                .collect()
        })
        .unwrap_or_default();
    let find_row = |pats: &[&str]| -> Option<(String, String, String, String)> {
        rows.iter()
            .find(|(name, image, _, _)| {
                let hay = format!("{} {}", name, image).to_lowercase();
                pats.iter().any(|p| hay.contains(p))
            })
            .cloned()
    };

    let cfgj = read_shared_config();
    let svc_cfg = &cfgj["config"]["agent"]["services"];
    let ollama_port = svc_cfg["ollama"]["port"].as_u64().map(|p| p as u16).unwrap_or(11434);
    let ollama_url = format!("http://127.0.0.1:{ollama_port}");

    let ollaya_row = find_row(&["ollaya"]);
    let ollaya_configured_url = std::env::var("OLLAYA_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| svc_cfg["ollaya"]["url"].as_str().map(String::from).filter(|s| !s.trim().is_empty()));
    let ollaya_probe_url = ollaya_configured_url
        .clone()
        .unwrap_or_else(|| "http://127.0.0.1:11435".into());
    let ollaya_mode = svc_cfg["ollaya"]["mode"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("offline_router")
        .to_string();
    let grub_row = find_row(&["grubcrawler", "grub"]);
    let grub_url = std::env::var("GRUBCRAWLER_URL")
        .ok()
        .or_else(|| std::env::var("GRUB_URL").ok())
        .filter(|s| !s.trim().is_empty())
        .or_else(|| svc_cfg["grubcrawler"]["url"].as_str().map(String::from).filter(|s| !s.trim().is_empty()))
        .or_else(|| svc_cfg["grub"]["url"].as_str().map(String::from).filter(|s| !s.trim().is_empty()))
        .unwrap_or_else(|| if grub_row.is_some() { "http://127.0.0.1:8090".into() } else { String::new() });

    let fc_row = find_row(&["ferricula"]);
    let fc_url = std::env::var("FERRICULA_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| cfgj["config"]["ferricula"]["targets"]["steve"]["url"].as_str().map(String::from).filter(|s| !s.trim().is_empty()))
        .or_else(|| cfgj["config"]["ferricula"]["url"].as_str().map(String::from).filter(|s| !s.trim().is_empty()))
        .unwrap_or_else(|| if fc_row.is_some() { "http://127.0.0.1:18875".into() } else { String::new() });
    let fc_mode = cfgj["config"]["ferricula"]["targets"]["steve"]["mode"]
        .as_str()
        .or_else(|| cfgj["config"]["ferricula"]["mode"].as_str())
        .unwrap_or("off")
        .to_string();
    let fc_token = super::ferricula::resolve_operator_token(&cfgj);
    let fc_has_token = fc_token.is_some();

    let n8_bin = crate::n8::locate_n8().is_some();
    let n8_containers: Vec<String> = rows
        .iter()
        .filter(|(name, image, _, _)| name.starts_with("n8-") || image.to_lowercase().contains("nemesis8"))
        .map(|(name, _, _, _)| name.clone())
        .collect();

    let probe_client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_millis(900))
        .timeout(std::time::Duration::from_millis(1600))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());

    let probe_url = |url: String, path: &'static str, token: Option<String>| {
        let client = probe_client.clone();
        async move {
            if url.trim().is_empty() {
                return false;
            }
            let full = format!("{}{}", url.trim_end_matches('/'), path);
            let mut req = client.get(&full);
            if let Some(t) = token {
                req = req.bearer_auth(t);
            }
            req.send().await.map(|r| r.status().is_success() || r.status().as_u16() == 401 || r.status().as_u16() == 405).unwrap_or(false)
        }
    };

    let (n8_mcp, n8_v1, ollama_up, ollaya_health, ollaya_ver, grub_http, fc_http) = tokio::join!(
        probe_url("http://127.0.0.1:9801".into(), "/mcp", None),
        probe_url("http://127.0.0.1:9801".into(), "/v1/capabilities", None),
        probe_url(ollama_url.clone(), "/api/version", None),
        probe_url(ollaya_probe_url.clone(), "/health", None),
        probe_url(ollaya_probe_url.clone(), "/api/version", None),
        probe_url(grub_url.clone(), "/health", None),
        probe_url(fc_url.clone(), "/status", fc_token),
    );
    let ollaya_http = ollaya_health || ollaya_ver;
    let ollaya_running = ollaya_http || ollaya_row.is_some();
    let ollaya_url = ollaya_configured_url
        .unwrap_or_else(|| if ollaya_running { ollaya_probe_url } else { String::new() });
    let grub_running = grub_http || grub_row.is_some();
    let fc_running = fc_http || fc_row.is_some();
    let grub_json = serde_json::json!({
        "running": grub_running,
        "configured": !grub_url.is_empty(),
        "url": grub_url,
        "image": grub_row.as_ref().map(|r| r.1.as_str()).unwrap_or(""),
        "active_backend": if grub_running && !grub_url.is_empty() { "grubcrawler" } else { "internal_http_webpane" },
    });

    Json(serde_json::json!({
        "ok": true,
        "docker": docker.is_some(),
        "services": {
            "nemesis8": {
                "running": n8_bin || n8_mcp || !n8_containers.is_empty(),
                "binary": n8_bin,
                "mcp": n8_mcp,
                "v1_contract": n8_v1,
                "url": "http://127.0.0.1:9801",
                "containers": n8_containers,
            },
            "ollama": {
                "running": ollama_up,
                "port": ollama_port,
                "url": ollama_url,
                "container": if ollama_up { "daemon" } else { "" },
            },
            "ollaya": {
                "running": ollaya_running,
                "configured": !ollaya_url.is_empty(),
                "url": ollaya_url,
                "mode": ollaya_mode,
                "container": ollaya_row.as_ref().map(|r| r.0.as_str()).unwrap_or(""),
            },
            "grubcrawler": grub_json,
            "grub": grub_json,
            "ferricula": {
                "running": fc_running,
                "configured": !fc_url.is_empty(),
                "target": "steve",
                "url": fc_url,
                "mode": fc_mode,
                "has_token": fc_has_token,
                "container": fc_row.as_ref().map(|r| r.0.as_str()).unwrap_or(""),
            },
            "shivvr": find_row(&["shivvr"]).map(|(n, i, p, s)| serde_json::json!({"running": true, "container": n, "image": i, "ports": p, "status": s})).unwrap_or_else(|| serde_json::json!({"running": false})),
        }
    }))
}

/// POST /api/ferricula/steve/talk — host-brokered authenticated peer talk to Steve.
/// Requires a valid Hyperia caller token (blocks unauthenticated local callers).
pub async fn post_steve_talk(
    State(state): State<crate::AppState>,
    headers: axum::http::HeaderMap,
    Json(body): Json<serde_json::Value>,
) -> (StatusCode, Json<serde_json::Value>) {
    let caller = state
        .bridge
        .resolve_caller(crate::bearer_token(&headers).as_deref())
        .await;
    if caller.is_anonymous() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"ok": false, "error": "Hyperia authentication token required for /api/ferricula/steve/* routes."})),
        );
    }
    let msg = body["message"].as_str().unwrap_or("").trim();
    if msg.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"ok": false, "error": "message is required"})),
        );
    }
    let sender = body["sender"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("hyperia-broker");
    let fc = FerriculaBackend::live().with_telemetry(state.telemetry.clone());
    (StatusCode::OK, Json(fc.talk(msg, sender).await))
}

/// GET /api/ferricula/steve/status — host-brokered live status from Steve.
/// Requires a valid Hyperia caller token (blocks unauthenticated local callers).
pub async fn get_steve_status(
    State(state): State<crate::AppState>,
    headers: axum::http::HeaderMap,
) -> (StatusCode, Json<serde_json::Value>) {
    let caller = state
        .bridge
        .resolve_caller(crate::bearer_token(&headers).as_deref())
        .await;
    if caller.is_anonymous() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"ok": false, "error": "Hyperia authentication token required for /api/ferricula/steve/* routes."})),
        );
    }
    let fc = FerriculaBackend::live().with_telemetry(state.telemetry.clone());
    (StatusCode::OK, Json(fc.live_status().await))
}

/// POST /api/ferricula/steve/mark — record an exact-ms experiment marker (e.g. `totem_snapped`)
/// plus an immediate full `/status` + `/identity` + `/dream/latest` snapshot into `steve-events.jsonl`.
pub async fn post_steve_mark(
    State(state): State<crate::AppState>,
    headers: axum::http::HeaderMap,
    Json(body): Json<serde_json::Value>,
) -> (StatusCode, Json<serde_json::Value>) {
    let caller = state
        .bridge
        .resolve_caller(crate::bearer_token(&headers).as_deref())
        .await;
    if caller.is_anonymous() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"ok": false, "error": "Hyperia authentication token required for /api/ferricula/steve/* routes."})),
        );
    }
    let label = body["label"].as_str().unwrap_or("mark");
    let note = body["note"].as_str().unwrap_or("");
    let fc = FerriculaBackend::live().with_telemetry(state.telemetry.clone());
    (StatusCode::OK, Json(fc.record_mark(label, note).await))
}

#[derive(Debug, Default, serde::Deserialize)]
pub struct SteveTimelineQuery {
    #[serde(default)]
    pub limit: Option<usize>,
}

/// GET /api/ferricula/steve/telemetry — return recent Steve telemetry timeline (talks, marks, deltas).
pub async fn get_steve_telemetry(
    State(state): State<crate::AppState>,
    headers: axum::http::HeaderMap,
    Query(q): Query<SteveTimelineQuery>,
) -> (StatusCode, Json<serde_json::Value>) {
    let caller = state
        .bridge
        .resolve_caller(crate::bearer_token(&headers).as_deref())
        .await;
    if caller.is_anonymous() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"ok": false, "error": "Hyperia authentication token required for /api/ferricula/steve/* routes."})),
        );
    }
    let fc = FerriculaBackend::live().with_telemetry(state.telemetry.clone());
    (StatusCode::OK, Json(fc.telemetry_timeline(q.limit.unwrap_or(100))))
}

/// Curated Ollama allowlist — single source of truth: crate::models.
const OLLAMA_CURATED: &[&str] = crate::models::OLLAMA_CURATED;

/// GET /api/agent/models — the deepbluedynamics.com/api/nemesis8/models catalog, cached
pub async fn get_agent_models() -> Json<serde_json::Value> {
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};
    static CACHE: OnceLock<Mutex<Option<(Instant, serde_json::Value)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(None));

    // The nemesis8 catalog (frontier + curated ollama) is cached for 1h; the
    // locally installed Ollama cloud tags are probed fresh on every call and
    // injected after the cache lookup, on both the cache-hit and fresh paths.
    async fn inject_live(mut val: serde_json::Value) -> serde_json::Value {
        let cfgj = read_shared_config();
        let key_for = |p: &str| -> String {
            let k = cfgj["config"]["agent"]["keys"][p].as_str().unwrap_or("").trim().to_string();
            if !k.is_empty() { return k; }
            let k = cfgj["config"]["providers"][p]["token"].as_str().unwrap_or("").trim().to_string();
            if !k.is_empty() { return k; }
            let envs: &[&str] = match p {
                "anthropic" => &["ANTHROPIC_API_KEY"],
                "openai" => &["OPENAI_API_KEY"],
                "gemini" => &["GEMINI_API_KEY"],
                "grok" => &["XAI_API_KEY", "GROK_API_KEY"],
                _ => &[],
            };
            envs.iter().find_map(|e| std::env::var(e).ok()).map(|s| s.trim().to_string()).unwrap_or_default()
        };

        let client = reqwest::Client::new();
        let ollama_ep = super::default_endpoint("ollama");

        // Probe local Ollama /api/tags AND live cloud /v1/models in parallel
        // (short timeouts so unreachable endpoints never slow down /agent/config).
        let f_ollama = {
            let client = client.clone();
            async move {
                let resp = client
                    .get(format!("{}/api/tags", ollama_ep))
                    .timeout(std::time::Duration::from_secs(2))
                    .send()
                    .await
                    .ok()?;
                let tags = resp.json::<serde_json::Value>().await.ok()?;
                let list: Vec<String> = tags["models"]
                    .as_array()?
                    .iter()
                    .filter_map(|m| m["name"].as_str().map(String::from))
                    .collect();
                Some(list)
            }
        };

        let f_anthropic = {
            let client = client.clone();
            let key = key_for("anthropic");
            async move {
                if key.is_empty() { return None; }
                let resp = client
                    .get("https://api.anthropic.com/v1/models?limit=100")
                    .header("x-api-key", &key)
                    .header("anthropic-version", "2023-06-01")
                    .timeout(std::time::Duration::from_secs(3))
                    .send()
                    .await
                    .ok()?;
                if !resp.status().is_success() { return None; }
                let j = resp.json::<serde_json::Value>().await.ok()?;
                let list: Vec<(String, String)> = j["data"]
                    .as_array()?
                    .iter()
                    .filter_map(|m| {
                        let id = m["id"].as_str()?.to_string();
                        let label = m["display_name"].as_str().unwrap_or(&id).to_string();
                        Some((id, label))
                    })
                    .collect();
                Some(list)
            }
        };

        let f_openai = {
            let client = client.clone();
            let key = key_for("openai");
            async move {
                if key.is_empty() { return None; }
                let resp = client
                    .get("https://api.openai.com/v1/models")
                    .bearer_auth(&key)
                    .timeout(std::time::Duration::from_secs(3))
                    .send()
                    .await
                    .ok()?;
                if !resp.status().is_success() { return None; }
                let j = resp.json::<serde_json::Value>().await.ok()?;
                let mut list: Vec<(String, String)> = j["data"]
                    .as_array()?
                    .iter()
                    .filter_map(|m| m["id"].as_str())
                    .filter(|id| {
                        let l = id.to_ascii_lowercase();
                        !l.contains("embedding")
                            && !l.contains("whisper")
                            && !l.contains("tts")
                            && !l.contains("dall-e")
                            && !l.contains("moderation")
                            && !l.contains("babbage")
                            && !l.contains("davinci")
                    })
                    .map(|id| (id.to_string(), id.to_string()))
                    .collect();
                list.sort_by(|a, b| a.0.cmp(&b.0));
                Some(list)
            }
        };

        let f_grok = {
            let client = client.clone();
            let key = key_for("grok");
            async move {
                if key.is_empty() { return None; }
                let resp = client
                    .get("https://api.x.ai/v1/models")
                    .bearer_auth(&key)
                    .timeout(std::time::Duration::from_secs(3))
                    .send()
                    .await
                    .ok()?;
                if !resp.status().is_success() { return None; }
                let j = resp.json::<serde_json::Value>().await.ok()?;
                let mut list: Vec<(String, String)> = j["data"]
                    .as_array()?
                    .iter()
                    .filter_map(|m| m["id"].as_str())
                    .filter(|id| !id.to_ascii_lowercase().contains("imagine"))
                    .map(|id| (id.to_string(), id.to_string()))
                    .collect();
                list.sort_by(|a, b| a.0.cmp(&b.0));
                Some(list)
            }
        };

        let f_gemini = {
            let client = client.clone();
            let key = key_for("gemini");
            async move {
                if key.is_empty() { return None; }
                let resp = client
                    .get(format!("https://generativelanguage.googleapis.com/v1beta/models?pageSize=200&key={}", key))
                    .timeout(std::time::Duration::from_secs(3))
                    .send()
                    .await
                    .ok()?;
                if !resp.status().is_success() { return None; }
                let j = resp.json::<serde_json::Value>().await.ok()?;
                let list: Vec<(String, String)> = j["models"]
                    .as_array()?
                    .iter()
                    .filter(|m| {
                        m["supportedGenerationMethods"]
                            .as_array()
                            .map(|arr| arr.iter().any(|x| x.as_str() == Some("generateContent")))
                            .unwrap_or(true)
                    })
                    .filter_map(|m| {
                        let raw = m["name"].as_str()?;
                        let id = raw.strip_prefix("models/").unwrap_or(raw).to_string();
                        if id.to_ascii_lowercase().contains("embedding") {
                            return None;
                        }
                        let label = m["displayName"].as_str().unwrap_or(&id).to_string();
                        Some((id, label))
                    })
                    .collect();
                Some(list)
            }
        };

        let (ollama_tags, anthropic_live, openai_live, grok_live, gemini_live) =
            tokio::join!(f_ollama, f_anthropic, f_openai, f_grok, f_gemini);

        // Ollama: show installed local models first (ready immediately),
        // followed by common Ollama Cloud tags, followed by recommended local
        // models that aren't pulled yet (so the UI can offer one-key pull).
        {
            let installed_list = ollama_tags.unwrap_or_default();
            let mut merged: Vec<serde_json::Value> = Vec::new();
            let seen = |id: &str, list: &[serde_json::Value]| {
                list.iter().any(|m| {
                    m["id"]
                        .as_str()
                        .map(|s| s.eq_ignore_ascii_case(id))
                        .unwrap_or(false)
                })
            };
            for id in &installed_list {
                if !seen(id, &merged) {
                    let is_cloud = id.to_ascii_lowercase().ends_with("cloud");
                    merged.push(serde_json::json!({
                        "id": id,
                        "label": if is_cloud { format!("{} (cloud · installed)", id) } else { format!("{} (installed)", id) },
                        "installed": true,
                        "cloud": is_cloud,
                    }));
                }
            }
            // Live-verify Ollama Cloud models against https://ollama.com/api/tags
            // (fast 3s timeout; falls back to our verified curated list if offline).
            let live_cloud_set: Option<std::collections::HashSet<String>> = async {
                let r = reqwest::Client::new()
                    .get("https://ollama.com/api/tags")
                    .timeout(Duration::from_secs(3))
                    .send()
                    .await
                    .ok()?;
                let j: serde_json::Value = r.json().await.ok()?;
                let arr = j["models"].as_array()?;
                let mut set = std::collections::HashSet::new();
                for m in arr {
                    if let Some(n) = m["name"].as_str() {
                        set.insert(n.trim().to_ascii_lowercase());
                    }
                }
                if set.is_empty() { None } else { Some(set) }
            }
            .await;

            for &id in crate::models::OLLAMA_CLOUD_MODELS {
                let base_name = crate::models::ollama_cloud_base_name(id).to_ascii_lowercase();
                if let Some(ref live_set) = live_cloud_set {
                    if !live_set.contains(&base_name) {
                        continue;
                    }
                }
                if !seen(id, &merged) {
                    merged.push(serde_json::json!({
                        "id": id,
                        "label": format!("{} (cloud · verified)", id),
                        "installed": false,
                        "cloud": true,
                        "verified_cloud": true,
                    }));
                }
            }
            for &id in crate::models::OLLAMA_LOCAL_RECOMMENDED {
                if !seen(id, &merged) {
                    merged.push(serde_json::json!({
                        "id": id,
                        "label": format!("{} (not pulled)", id),
                        "installed": false,
                        "cloud": false,
                    }));
                }
            }
            if !val["providers"].is_object() {
                val["providers"] = serde_json::json!({});
            }
            val["providers"]["ollama"] = serde_json::json!({ "models": merged });
        }
        let merge_cloud = |val: &mut serde_json::Value, cat: &str, live: Option<Vec<(String, String)>>| {
            let Some(live_models) = live else { return };
            if live_models.is_empty() { return; }
            if !val["providers"].is_object() {
                val["providers"] = serde_json::json!({});
            }
            if !val["providers"][cat].is_object() {
                val["providers"][cat] = serde_json::json!({});
            }
            let mut models = val["providers"][cat]["models"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            for (id, label) in live_models {
                if !models.iter().any(|m| m["id"].as_str() == Some(id.as_str())) {
                    models.push(serde_json::json!({"id": id, "label": label}));
                }
            }
            val["providers"][cat]["models"] = serde_json::json!(models);
        };
        merge_cloud(&mut val, "claude", anthropic_live);
        merge_cloud(&mut val, "codex", openai_live);
        merge_cloud(&mut val, "grok", grok_live);
        merge_cloud(&mut val, "gemini", gemini_live);

        val
    }
    // Snapshot the cached catalog and drop the MutexGuard BEFORE any await —
    // holding a std Mutex guard across .await makes the future non-Send and
    // breaks the axum Handler bound.
    let cached = {
        let guard = cache.lock().unwrap();
        match guard.clone() {
            Some((at, val)) if at.elapsed() < Duration::from_secs(3600) => Some(val),
            _ => None,
        }
    };
    if let Some(val) = cached {
        return Json(inject_live(val).await);
    }
    let fetched = async {
        let resp = reqwest::Client::new()
            .get("https://deepbluedynamics.com/api/nemesis8/models")
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .ok()?;
        resp.json::<serde_json::Value>().await.ok()
    }
    .await;
    // When the nemesis8 catalog is unreachable we still return a usable payload
    // (curated ollama + the fresh local probes below) rather than a hard error,
    // so the picker keeps working for the local providers.
    let mut val = fetched.unwrap_or_else(|| serde_json::json!({"providers": {}}));
    // Ollama: the curated list IS the list (not an intersection with the
    // catalog — these tags are pulled locally via `ollama pull`). Extras come
    // from config.agent.ollama_allow.
    let mut allow: Vec<String> = OLLAMA_CURATED.iter().map(|s| s.to_string()).collect();
    if let Some(extra) = read_shared_config()["config"]["agent"]["ollama_allow"].as_array() {
        allow.extend(extra.iter().filter_map(|v| v.as_str().map(String::from)));
    }
    let curated: Vec<serde_json::Value> = allow
        .iter()
        .map(|id| serde_json::json!({"id": id, "label": id}))
        .collect();
    val["providers"]["ollama"]["models"] = serde_json::json!(curated);
    // OpenAI: drop the dated snapshots (…-YYYY-MM-DD) — every one has a plain
    // alias, so the picker only shows the plain names.
    if let Some(models) = val["providers"]["codex"]["models"].as_array() {
        let is_dated = |id: &str| {
            let b = id.as_bytes();
            // …-YYYY-MM-DD snapshots
            let ymd = b.len() > 11
                && b[b.len() - 11] == b'-'
                && b[b.len() - 6] == b'-'
                && b[b.len() - 3] == b'-'
                && id[b.len() - 10..].chars().filter(|c| c.is_ascii_digit()).count() == 8;
            // legacy …-MMDD snapshots (gpt-4-0613, gpt-3.5-turbo-1106)
            let mmdd = b.len() > 5
                && b[b.len() - 5] == b'-'
                && id[b.len() - 4..].chars().all(|c| c.is_ascii_digit());
            ymd || mmdd
        };
        let plain: Vec<serde_json::Value> = models
            .iter()
            .filter(|m| !is_dated(m["id"].as_str().unwrap_or("")))
            .cloned()
            .collect();
        val["providers"]["codex"]["models"] = serde_json::json!(plain);
    }
    val["ok"] = serde_json::json!(true);
    // Cache the nemesis8-derived catalog, then inject the fresh local probes.
    *cache.lock().unwrap() = Some((Instant::now(), val.clone()));
    Json(inject_live(val).await)
}

// ─── /api/ghost/v2 — Durable workspace-mapped sessions & reload-safe SSE ────

#[derive(Debug, Default, serde::Deserialize)]
pub struct V2WorkspacesQuery {
    #[serde(default)]
    pub current: Option<String>,
}

#[derive(Debug, Default, serde::Deserialize)]
pub struct V2SessionsQuery {
    #[serde(default)]
    pub workspace_id: Option<String>,
    #[serde(default)]
    pub q: Option<String>,
}

#[derive(Debug, Default, serde::Deserialize)]
pub struct V2EventsQuery {
    #[serde(default)]
    pub after: u64,
    #[serde(default)]
    pub follow: Option<u8>,
}

/// GET /api/ghost/v2/workspaces — pinned, current, then recent directories.
pub async fn v2_list_workspaces(
    State(state): State<GhostState>,
    Query(q): Query<V2WorkspacesQuery>,
) -> Json<serde_json::Value> {
    if let Some(ref cur) = q.current {
        if !cur.trim().is_empty() {
            let _ = state.store.touch_workspace(cur).await;
        }
    }
    let workspaces = state.store.list_workspaces(q.current.as_deref()).await;
    Json(serde_json::json!({ "ok": true, "workspaces": workspaces }))
}

/// POST /api/ghost/v2/workspaces — touch, pin, unpin, or forget a directory shortcut.
pub async fn v2_mutate_workspace(
    State(state): State<GhostState>,
    Json(body): Json<serde_json::Value>,
) -> (StatusCode, Json<serde_json::Value>) {
    let action = body["action"].as_str().unwrap_or("touch");
    let target = body["id"]
        .as_str()
        .or_else(|| body["path"].as_str())
        .unwrap_or("")
        .trim();
    if target.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": "id or path is required" })),
        );
    }
    match action {
        "touch" => match state.store.touch_workspace(target).await {
            Some(ws) => (StatusCode::OK, Json(serde_json::json!({ "ok": true, "workspace": ws }))),
            None => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "ok": false, "error": "invalid path" }))),
        },
        "pin" | "unpin" => match state.store.set_workspace_pinned(target, action == "pin").await {
            Some(ws) => (StatusCode::OK, Json(serde_json::json!({ "ok": true, "workspace": ws }))),
            None => (StatusCode::NOT_FOUND, Json(serde_json::json!({ "ok": false, "error": "workspace not found" }))),
        },
        "forget" => {
            if state.store.forget_workspace(target).await {
                (StatusCode::OK, Json(serde_json::json!({ "ok": true })))
            } else {
                (StatusCode::NOT_FOUND, Json(serde_json::json!({ "ok": false, "error": "workspace not found" })))
            }
        }
        other => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": format!("unsupported action '{other}'") })),
        ),
    }
}

/// GET /api/ghost/v2/workspaces/{id}/sessions — sessions mapped to one workspace.
pub async fn v2_workspace_sessions(
    State(state): State<GhostState>,
    Path(workspace_id): Path<String>,
    Query(q): Query<V2SessionsQuery>,
) -> Json<serde_json::Value> {
    let sessions = state
        .store
        .list_sessions(Some(&workspace_id), q.q.as_deref())
        .await;
    Json(serde_json::json!({ "ok": true, "workspace_id": workspace_id, "sessions": sessions }))
}

/// GET /api/ghost/v2/sessions — search/list sessions (optionally filtered by workspace_id & q).
pub async fn v2_list_sessions(
    State(state): State<GhostState>,
    Query(q): Query<V2SessionsQuery>,
) -> Json<serde_json::Value> {
    let sessions = state
        .store
        .list_sessions(q.workspace_id.as_deref(), q.q.as_deref())
        .await;
    Json(serde_json::json!({ "ok": true, "sessions": sessions }))
}

/// POST /api/ghost/v2/sessions — create a new session in a workspace.
pub async fn v2_create_session(
    State(state): State<GhostState>,
    Json(body): Json<serde_json::Value>,
) -> (StatusCode, Json<serde_json::Value>) {
    let workspace = body["workspace"].as_str().unwrap_or("").trim();
    let title = body["title"].as_str();
    let explicit_id = body["session_id"].as_str().map(str::trim).filter(|s| !s.is_empty());
    let session = match explicit_id {
        Some(sid) => state.store.ensure_session(sid, (!workspace.is_empty()).then_some(workspace), title).await,
        None => state.store.create_session(workspace, title).await,
    };
    (StatusCode::CREATED, Json(serde_json::json!({ "ok": true, "session": session })))
}

/// POST /api/ghost/v2/sessions/{id}/attach — snapshot state, history, generation & cursor.
pub async fn v2_attach_session(
    State(state): State<GhostState>,
    Path(session_id): Path<String>,
    body: Option<Json<serde_json::Value>>,
) -> Json<serde_json::Value> {
    let workspace = body
        .as_ref()
        .and_then(|b| b["workspace"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let session = state.store.ensure_session(&session_id, workspace, None).await;
    let history = state.store.load_history_entries(&session.id, 160);
    let running = session.active_turn_id.is_some();
    Json(serde_json::json!({
        "ok": true,
        "session": session,
        "generation": session.generation,
        "last_seq": session.last_seq,
        "running": running,
        "active_turn_id": session.active_turn_id,
        "history": history,
    }))
}

/// POST /api/ghost/v2/sessions/{id}/turns — start a turn with single-writer + idempotency guard.
pub async fn v2_start_turn(
    State(state): State<GhostState>,
    Path(session_id): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> (StatusCode, Json<serde_json::Value>) {
    let message = body["message"].as_str().unwrap_or("").trim().to_string();
    if message.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": "message is required" })),
        );
    }
    let Some(config) = super::load_config() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({ "ok": false, "error": "No agent provider configured." })),
        );
    };
    let workspace = body["workspace"].as_str().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let expected_gen = body["generation"].as_u64();
    let idem_key = body["idempotency_key"].as_str();
    match start_durable_turn(
        &state,
        &config,
        &session_id,
        workspace,
        message,
        expected_gen,
        idem_key,
    )
    .await
    {
        Ok(receipt) => (
            StatusCode::ACCEPTED,
            Json(serde_json::json!({
                "ok": true,
                "session_id": receipt.session_id,
                "turn_id": receipt.turn_id,
                "generation": receipt.generation,
                "start_seq": receipt.start_seq,
                "duplicate": receipt.duplicate,
            })),
        ),
        Err(err) => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "ok": false, "error": err.to_string() })),
        ),
    }
}

/// GET /api/ghost/v2/sessions/{id}/events?after=N — replay + live SSE stream by sequence.
pub async fn v2_session_events(
    State(state): State<GhostState>,
    Path(session_id): Path<String>,
    Query(q): Query<V2EventsQuery>,
) -> Sse<Pin<Box<dyn Stream<Item = Result<Event, Infallible>> + Send>>> {
    let (replay, rx, running) = state.store.subscribe_after(&session_id, q.after).await;
    let follow = q.follow.unwrap_or(0) != 0;
    let s = stream_session_events(replay, rx, running, None, follow);
    Sse::new(Box::pin(s))
}

/// POST /api/ghost/v2/sessions/{id}/cancel — cancel only this session's active turn.
pub async fn v2_cancel_session(
    State(state): State<GhostState>,
    Path(session_id): Path<String>,
) -> Json<serde_json::Value> {
    let (sid, session_mutex) = state.session_for(Some(&session_id)).await;
    state.reply_hub.request_stop_for_session(&sid).await;
    let session = session_mutex.lock().await;
    session.request_stop();
    Json(serde_json::json!({ "ok": true, "session_id": sid, "cancelled": true }))
}

/// POST /api/ghost/v2/sessions/{id}/reset — bump generation and clear session history.
pub async fn v2_reset_session(
    State(state): State<GhostState>,
    Path(session_id): Path<String>,
) -> Json<serde_json::Value> {
    let (sid, session_mutex) = state.session_for(Some(&session_id)).await;
    state.reply_hub.request_stop_for_session(&sid).await;
    {
        let mut session = session_mutex.lock().await;
        session.reset();
    }
    let rec = state.store.reset_session(&sid).await;
    Json(serde_json::json!({
        "ok": true,
        "session_id": sid,
        "generation": rec.as_ref().map(|r| r.generation).unwrap_or(0),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn ghost_state_isolates_sessions_by_id() {
        let state = GhostState::new(9800, "test-token".into());
        let (sid_a, sess_a) = state.session_for(Some("pane-1")).await;
        let (sid_b, sess_b) = state.session_for(Some("pane-2")).await;
        assert_eq!(sid_a, "pane-1");
        assert_eq!(sid_b, "pane-2");
        assert!(!Arc::ptr_eq(&sess_a, &sess_b));

        // Stopping pane-1 must not mark pane-2 as stop_requested.
        sess_a.lock().await.request_stop();
        assert!(sess_a.lock().await.stop_requested());
        assert!(!sess_b.lock().await.stop_requested());

        // Same id returns the exact same session Arc.
        let (_, sess_a2) = state.session_for(Some("pane-1")).await;
        assert!(Arc::ptr_eq(&sess_a, &sess_a2));

        // Missing/empty id falls back to "default".
        let (sid_def, _) = state.session_for(None).await;
        assert_eq!(sid_def, "default");
    }
}
