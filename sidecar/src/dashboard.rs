//! Serves the telemetry dashboard at /dashboard and widget JSON at /api/telemetry/*.
//! The HTML page is self-contained with inline JS that polls the JSON endpoints.
//! Widgets are programmable: POST /api/dashboard/widgets to reconfigure on the fly.

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Html;
use crate::telemetry::TelemetryStore;
use std::sync::{Arc, Mutex};
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Widget config — programmable on the fly
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WidgetConfig {
    pub id: String,
    pub kind: String,       // "file_ops", "network", "tokens", "custom"
    pub title: String,
    pub color: String,       // hex color for the widget frame
    pub level: String,       // "window", "pane"
    pub pane_uid: Option<String>,
    pub visible: bool,
    pub order: u32,
}

impl Default for WidgetConfig {
    fn default() -> Self {
        Self {
            id: "default".into(),
            kind: "file_ops".into(),
            title: "File Operations".into(),
            color: "#10b981".into(),
            level: "window".into(),
            pane_uid: None,
            visible: true,
            order: 0,
        }
    }
}

#[derive(Clone)]
pub struct DashboardState {
    pub telemetry: TelemetryStore,
    pub widgets: Arc<Mutex<Vec<WidgetConfig>>>,
    pub system_status: Arc<Mutex<serde_json::Value>>,
}

impl DashboardState {
    pub fn new(telemetry: TelemetryStore) -> Self {
        // Default widget set
        let defaults = vec![
            WidgetConfig {
                id: "file_ops".into(),
                kind: "file_ops".into(),
                title: "File Operations".into(),
                color: "#10b981".into(),
                level: "window".into(),
                pane_uid: None,
                visible: true,
                order: 0,
            },
            WidgetConfig {
                id: "network".into(),
                kind: "network".into(),
                title: "Network Traffic".into(),
                color: "#38bdf8".into(),
                level: "window".into(),
                pane_uid: None,
                visible: true,
                order: 1,
            },
            WidgetConfig {
                id: "tokens".into(),
                kind: "tokens".into(),
                title: "Token Usage".into(),
                color: "#8b5cf6".into(),
                level: "window".into(),
                pane_uid: None,
                visible: true,
                order: 2,
            },
        ];
        
        let system_status = Arc::new(Mutex::new(serde_json::json!({
            "level": "none",
            "vram_gb": serde_json::Value::Null,
            "agent": {
                "provider": "none",
                "model": "none",
            },
            "providers": {
                "anthropic": { "has_token": false },
                "openai":    { "has_token": false },
                "gemini":    { "has_token": false },
                "ollama":    {
                    "reachable": false,
                    "endpoint": "http://localhost:11434",
                    "models": Vec::<String>::new(),
                }
            },
            "ferricula": {
                "reachable": false,
                "base_url": "http://localhost:8765",
                "memory_count": serde_json::Value::Null,
            }
        })));
        
        let system_status_clone = system_status.clone();
        
        // Spawn background diagnostics thread
        tokio::spawn(async move {
            let client = reqwest::Client::builder()
                .timeout(std::time::Duration::from_millis(2000))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new());
            
            loop {
                let status_payload = get_status_data(&client).await;
                if let Ok(mut lock) = system_status_clone.lock() {
                    *lock = status_payload;
                }
                tokio::time::sleep(std::time::Duration::from_secs(4)).await;
            }
        });

        Self {
            telemetry,
            widgets: Arc::new(Mutex::new(defaults)),
            system_status,
        }
    }
}

// ---------------------------------------------------------------------------
// Route handlers
// ---------------------------------------------------------------------------

/// Embedded seed page — written to disk on first serve and on upgrade, otherwise
/// DISK WINS (see sync_dashboard_seed). Editing
/// `~/.hyperia/dashboard/index.html` updates the live page (~1.5s reload poll)
/// with no rebuild/reinstall (plan/dashboard-live.md).
const DASHBOARD_SEED: &str = include_str!("../static/dashboard.html");

/// Kokoro's last successful TTS utterance (epoch ms; 0 = never this session).
pub static LAST_TTS_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Stamp "Kokoro just spoke" — called from the /api/tts handler.
pub fn mark_tts_spoke() {
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    LAST_TTS_MS.store(ms, std::sync::atomic::Ordering::Relaxed);
}

fn dirs_home() -> std::path::PathBuf {
    std::env::var("USERPROFILE")
        .ok()
        .or_else(|| std::env::var("HOME").ok())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("."))
}

fn dashboard_disk_path() -> std::path::PathBuf {
    dirs_home().join(".hyperia").join("dashboard").join("index.html")
}

/// FNV-1a 64 — stable across Rust versions (unlike DefaultHasher), so a stamp
/// written by one build is comparable by the next.
fn fnv1a64(bytes: &[u8]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// Keep the disk page in step with the build. Disk wins only WITHIN a build:
/// `.seed` records the hash of the seed last written. When the embedded seed
/// changes (an upgrade), the disk page is replaced — after backing it up to
/// `index.html.bak-<ms>` if it was hand-edited. Without this, the first-ever
/// seed was served forever and upgrades never reached the dashboard.
fn sync_dashboard_seed(disk: &std::path::Path) {
    let Some(dir) = disk.parent() else { return };
    let stamp_path = dir.join(".seed");
    let seed_hash = fnv1a64(DASHBOARD_SEED.as_bytes());
    let stamp = std::fs::read_to_string(&stamp_path).ok().map(|s| s.trim().to_string());
    if disk.is_file() && stamp.as_deref() == Some(seed_hash.as_str()) {
        return; // already on this build's seed; any edits since are the user's
    }
    let _ = std::fs::create_dir_all(dir);
    if let Ok(cur) = std::fs::read(disk) {
        let cur_hash = fnv1a64(&cur);
        let pristine = cur_hash == seed_hash || stamp.as_deref() == Some(cur_hash.as_str());
        if !pristine {
            let ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0);
            if std::fs::copy(disk, dir.join(format!("index.html.bak-{ms}"))).is_err() {
                return; // never overwrite edits we couldn't back up
            }
        }
    }
    if std::fs::write(disk, DASHBOARD_SEED).is_ok() {
        let _ = std::fs::write(&stamp_path, &seed_hash);
    }
}

/// GET /dashboard — disk-first: serve ~/.hyperia/dashboard/index.html, re-seeded
/// from the embedded page on first run and on upgrade (see sync_dashboard_seed).
pub async fn get_dashboard(State(_state): State<DashboardState>) -> Html<String> {
    let disk = dashboard_disk_path();
    sync_dashboard_seed(&disk);
    match std::fs::read_to_string(&disk) {
        Ok(page) => Html(page),
        Err(_) => Html(DASHBOARD_SEED.to_string()),
    }
}

/// GET /api/dashboard/version — mtime of the disk page; the page polls this and
/// reloads itself when it changes (the live-edit loop).
pub async fn get_dashboard_version() -> (StatusCode, String) {
    // Re-seed here too, so a page left open across an upgrade sees the mtime
    // change and reloads itself onto the new build's page.
    let disk = dashboard_disk_path();
    sync_dashboard_seed(&disk);
    let v = std::fs::metadata(&disk)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    (StatusCode::OK, format!("{{\"v\":\"{v}\"}}"))
}



/// GET /api/telemetry/snapshot?level=window|pane&uid=optional
pub async fn get_telemetry_snapshot(
    State(state): State<DashboardState>,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> axum::Json<serde_json::Value> {
    let level = params.get("level").map(|s| s.as_str()).unwrap_or("window");
    let uid = params.get("uid").map(|s| s.as_str());
    
    let telemetry_data = state.telemetry.snapshot_json(level, uid);
    let system_data = state.system_status.lock().unwrap().clone();
    
    axum::Json(serde_json::json!({
        "telemetry": telemetry_data,
        "system": system_data,
    }))
}

/// GET /api/dashboard/widgets — current widget config
pub async fn get_widgets(State(state): State<DashboardState>) -> axum::Json<Vec<WidgetConfig>> {
    let widgets = state.widgets.lock().unwrap().clone();
    axum::Json(widgets)
}

/// POST /api/dashboard/widgets — replace widget config on the fly
pub async fn post_widgets(
    State(state): State<DashboardState>,
    body: String,
) -> (StatusCode, String) {
    match serde_json::from_str::<Vec<WidgetConfig>>(&body) {
        Ok(new_widgets) => {
            *state.widgets.lock().unwrap() = new_widgets;
            (StatusCode::OK, "ok".into())
        }
        Err(e) => (StatusCode::BAD_REQUEST, format!("Bad widget config: {e}")),
    }
}

/// POST /api/telemetry/toggle — enable/disable telemetry collection
pub async fn post_telemetry_toggle(
    State(state): State<DashboardState>,
    body: String,
) -> axum::Json<serde_json::Value> {
    let enabled = serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| v["enabled"].as_bool())
        .unwrap_or(!state.telemetry.is_enabled());
    let new_state = state.telemetry.set_enabled(enabled);
    axum::Json(serde_json::json!({"enabled": new_state}))
}

/// POST /api/telemetry/reset — clear all counters
pub async fn post_telemetry_reset(
    State(state): State<DashboardState>,
) -> &'static str {
    state.telemetry.reset();
    "ok"
}

/// POST /api/telemetry/event — ingest a telemetry event for a pane
pub async fn post_telemetry_event(
    State(state): State<DashboardState>,
    body: String,
) -> (StatusCode, String) {
    #[derive(Deserialize)]
    struct Envelope {
        pane_uid: String,
        #[serde(flatten)]
        event: crate::telemetry::TelemetryEvent,
    }
    match serde_json::from_str::<Envelope>(&body) {
        Ok(env) => {
            state.telemetry.record(&env.pane_uid, env.event);
            (StatusCode::OK, "ok".into())
        }
        Err(e) => (StatusCode::BAD_REQUEST, format!("Bad event: {e}")),
    }
}

/// GET /api/telemetry/metrics?name=&service=&pane=&since_ms=&limit=
pub async fn get_telemetry_metrics(
    State(state): State<DashboardState>,
    axum::extract::Query(q): axum::extract::Query<crate::telemetry::MetricQuery>,
) -> axum::Json<crate::telemetry::MetricQueryResult> {
    axum::Json(state.telemetry.query_metrics(&q))
}

#[derive(Deserialize)]
pub struct TelemetryQueryRequest {
    #[serde(default = "default_query_kind")]
    pub kind: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub service: Option<String>,
    #[serde(default)]
    pub pane: Option<String>,
    #[serde(default)]
    pub since_ms: Option<u64>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub sql: Option<String>,
}

fn default_query_kind() -> String {
    "summary".into()
}

/// POST /api/telemetry/query — structured telemetry query broker supporting:
///   - `kind: "summary"`  → window rollup + per-pane counts + metric series + Lume binary status
///   - `kind: "metrics"`  → filtered OTLP metric series & samples
///   - `kind: "lume_sql"` → strictly read-only SQL via host `@deepbluedynamics/lume` TI binary
pub async fn post_telemetry_query(
    State(state): State<DashboardState>,
    axum::Json(req): axum::Json<TelemetryQueryRequest>,
) -> (StatusCode, axum::Json<serde_json::Value>) {
    match req.kind.trim().to_ascii_lowercase().as_str() {
        "metrics" => {
            let res = state.telemetry.query_metrics(&crate::telemetry::MetricQuery {
                name: req.name,
                service: req.service,
                pane: req.pane,
                since_ms: req.since_ms,
                limit: req.limit,
            });
            (StatusCode::OK, axum::Json(serde_json::json!({ "ok": true, "kind": "metrics", "data": res })))
        }
        "lume_sql" => {
            let sql = req.sql.as_deref().unwrap_or("");
            match crate::lume_cli::ti_query(sql, None).await {
                Ok(data) => (StatusCode::OK, axum::Json(serde_json::json!({ "ok": true, "kind": "lume_sql", "data": data }))),
                Err(err) => (StatusCode::BAD_REQUEST, axum::Json(serde_json::json!({ "ok": false, "kind": "lume_sql", "error": err }))),
            }
        }
        _ => {
            let window = state.telemetry.snapshot_json("window", None);
            let panes = state.telemetry.snapshot_json("pane", req.pane.as_deref());
            let metrics = state.telemetry.query_metrics(&crate::telemetry::MetricQuery {
                name: req.name,
                service: req.service,
                pane: req.pane,
                since_ms: req.since_ms,
                limit: Some(req.limit.unwrap_or(50).min(200)),
            });
            let lume = crate::lume_cli::probe_status().await;
            (
                StatusCode::OK,
                axum::Json(serde_json::json!({
                    "ok": true,
                    "kind": "summary",
                    "window": window,
                    "panes": panes,
                    "metrics": metrics,
                    "lume": lume,
                })),
            )
        }
    }
}

// Helper to query and construct the system diagnostic snapshot
async fn get_status_data(client: &reqwest::Client) -> serde_json::Value {
    let raw_cfg: serde_json::Value = crate::util::read_shared_config().unwrap_or(serde_json::Value::Null);

    let active_provider = raw_cfg["config"]["agent"]["provider"]
        .as_str()
        .unwrap_or("none")
        .trim()
        .to_string();
    let active_model = raw_cfg["config"]["agent"]["model"]
        .as_str()
        .unwrap_or("none")
        .trim()
        .to_string();

    let has_token = |name: &str| -> bool {
        let providers = &raw_cfg["config"]["providers"];
        if providers[name]["token"].as_str().map(|s| !s.is_empty()).unwrap_or(false) {
            return true;
        }
        let env_keys = match name {
            "anthropic" => vec!["ANTHROPIC_API_KEY", "ANTHROPIC_TOKEN"],
            "openai" => vec!["OPENAI_API_KEY", "OPENAI_TOKEN"],
            "gemini" => vec!["GEMINI_API_KEY", "GEMINI_TOKEN"],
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

    let has_anthropic = has_token("anthropic");
    let has_openai = has_token("openai");
    let has_gemini = has_token("gemini");
    let has_frontier = has_anthropic || has_openai || has_gemini;

    // Ollama probe
    let mut ollama_endpoint = raw_cfg["config"]["providers"]["ollama"]["endpoint"]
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

    let mut ollama_models = Vec::new();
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

    // Ferricula probe
    let ferricula_base = raw_cfg["config"]["ferricula"]["url"]
        .as_str()
        .unwrap_or("http://localhost:8765")
        .trim_end_matches('/')
        .to_string();
    let ferricula_reachable = client
        .get(format!("{}/status", ferricula_base))
        .send()
        .await
        .map(|r| r.status().is_success())
        .unwrap_or(false);

    let mut ferricula_memory_count = None;
    if ferricula_reachable {
        if let Ok(resp) = client.get(format!("{}/status", ferricula_base)).send().await {
            if let Ok(text) = resp.text().await {
                let count = text
                    .lines()
                    .find_map(|l| l.trim().strip_prefix("rows="))
                    .and_then(|s| s.split_whitespace().next())
                    .and_then(|s| s.parse::<u64>().ok());
                ferricula_memory_count = count;
            }
        }
    }

    let level = match (has_frontier, ollama_reachable) {
        (true, true) => "hybrid",
        (true, false) => "frontier",
        (false, true) => "local",
        (false, false) => "none",
    };

    let vram = crate::ghost::gpu::get_gpu_vram_gb();
    let vram_used = crate::ghost::gpu::get_gpu_vram_used_gb();

    // Built-in (in-process) services — invisible to port probes, real all the same.
    let kokoro_dir = dirs_home().join(".hyperia").join("kokoro");
    let kokoro_present = kokoro_dir.is_dir()
        && std::fs::read_dir(&kokoro_dir).map(|mut d| d.next().is_some()).unwrap_or(false);
    let last_spoke = LAST_TTS_MS.load(std::sync::atomic::Ordering::Relaxed);

    serde_json::json!({
        "level": level,
        "vram_gb": vram,
        "vram_used_gb": vram_used,
        "version": env!("CARGO_PKG_VERSION"),
        "dashboard_source": if dashboard_disk_path().is_file() { "disk" } else { "embedded" },
        "kokoro": {
            "model_present": kokoro_present,
            "last_spoke_ms": if last_spoke > 0 { serde_json::json!(last_spoke) } else { serde_json::Value::Null },
        },
        "agent": {
            "provider": active_provider,
            "model": active_model,
        },
        "providers": {
            "anthropic": { "has_token": has_anthropic },
            "openai":    { "has_token": has_openai },
            "gemini":    { "has_token": has_gemini },
            "ollama":    {
                "reachable": ollama_reachable,
                "endpoint": ollama_endpoint,
                "models": ollama_models,
            }
        },
        "ferricula": {
            "reachable": ferricula_reachable,
            "base_url": ferricula_base,
            "memory_count": ferricula_memory_count,
        }
    })
}


