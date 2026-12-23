//! nemesis8 gateway client for sticky agent runs. Main process only (System token):
//! status, start, one-shot trigger create/poll/delete against 127.0.0.1:9801.

use std::path::{Path as FsPath, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::AppState;

pub const GATEWAY: &str = "http://127.0.0.1:9801";
pub const GATEWAY_PORT: u16 = 9801;
const KEYRING_SERVICE: &str = "nemesis8";
const KEYRING_USER: &str = "NEMESIS8_AUTH_TOKEN";
/// Fallback until n8 ships GET /providers (404 on released gateways).
pub const STATIC_PROVIDERS: [&str; 8] = ["claude", "codex", "grok", "gemini", "opencode", "hermes", "antigravity", "pi"];

type ApiResult = (StatusCode, Json<Value>);

fn err(status: StatusCode, msg: impl Into<String>) -> ApiResult {
    (status, Json(json!({"ok": false, "error": msg.into()})))
}

async fn require_system(state: &AppState, headers: &HeaderMap) -> Result<(), ApiResult> {
    let id = state.bridge.resolve_caller(crate::bearer_token(headers).as_deref()).await;
    if id.is_system() { Ok(()) } else { Err(err(StatusCode::FORBIDDEN, "nemesis8 routes are internal to Hyperia.")) }
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn read_token_blocking() -> Option<String> {
    keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER).ok()?.get_password().ok().filter(|t| !t.trim().is_empty())
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn read_token_blocking() -> Option<String> { None }

/// Keychain reads can block on a locked store, so keep them off the runtime.
pub(crate) async fn auth_token() -> Option<String> {
    tokio::task::spawn_blocking(read_token_blocking).await.ok().flatten()
}

fn client(timeout: Duration) -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(2))
        .timeout(timeout)
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

/// Authenticated gateway call → (status, parsed body or raw text).
async fn gateway(method: reqwest::Method, path: &str, body: Option<Value>) -> Result<(StatusCode, Value), String> {
    let mut req = client(Duration::from_secs(15)).request(method, format!("{GATEWAY}{path}"));
    if let Some(tok) = auth_token().await { req = req.bearer_auth(tok); }
    if let Some(b) = body { req = req.json(&b); }
    let resp = req.send().await.map_err(|e| format!("nemesis8 gateway unreachable: {e}"))?;
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let text = resp.text().await.unwrap_or_default();
    Ok((status, serde_json::from_str(&text).unwrap_or(Value::String(text))))
}

/// `/health` needs no auth; Some(version) when the gateway answers 200.
async fn health() -> Option<String> {
    let resp = client(Duration::from_secs(2)).get(format!("{GATEWAY}/health")).send().await.ok()?;
    if !resp.status().is_success() { return None; }
    let v: Value = resp.json().await.unwrap_or(Value::Null);
    Some(v["version"].as_str().unwrap_or("").to_string())
}

fn exe_names() -> &'static [&'static str] {
    if cfg!(windows) { &["n8.exe", "n8.cmd", "n8.bat"] } else { &["n8"] }
}

/// First `n8` executable in PATH, then the usual per-user install dirs.
pub fn find_n8(path_env: Option<&str>, home: Option<&FsPath>, names: &[&str]) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = path_env.map(|p| std::env::split_paths(p).collect()).unwrap_or_default();
    if let Some(h) = home {
        dirs.push(h.join(".local").join("bin"));
        dirs.push(h.join(".nemesis8"));
        dirs.push(h.join(".cargo").join("bin"));
    }
    dirs.iter().flat_map(|d| names.iter().map(move |n| d.join(n))).find(|p| p.is_file())
}

pub(crate) fn locate_n8() -> Option<PathBuf> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
    find_n8(std::env::var("PATH").ok().as_deref(), home.as_deref(), exe_names())
}

/// Gateway /providers when it exists, else the static list with `installed: null`.
pub fn providers_from(listed: Option<&Value>) -> Value {
    let from_gateway = listed.and_then(|v| v.get("providers").or(Some(v))).and_then(|v| v.as_array()).map(|arr| {
        arr.iter().filter_map(|p| match p {
            Value::String(name) => Some(json!({"name": name, "installed": null})),
            Value::Object(o) => o.get("name").and_then(|n| n.as_str())
                .map(|name| json!({"name": name, "installed": o.get("installed").cloned().unwrap_or(Value::Null)})),
            _ => None,
        }).collect::<Vec<_>>()
    });
    match from_gateway {
        Some(list) if !list.is_empty() => Value::Array(list),
        _ => Value::Array(STATIC_PROVIDERS.iter().map(|n| json!({"name": n, "installed": null})).collect()),
    }
}

/// UTC RFC 3339 for n8's `once.at` (no chrono in the sidecar).
pub fn rfc3339_utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Civil-from-days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, (rem % 3600) / 60, rem % 60)
}

#[derive(Debug, Deserialize)]
pub struct RunRequest {
    pub note: String,
    #[serde(default)]
    pub name: String,
    pub prompt: String,
    pub provider: String,
    #[serde(default)]
    pub model: Option<String>,
    pub dir: String,
    #[serde(default)]
    pub danger: bool,
}

pub fn validate_run(req: &RunRequest) -> Result<(), String> {
    if req.note.trim().is_empty() { return Err("note is required".into()); }
    if req.prompt.trim().is_empty() { return Err("prompt is required".into()); }
    if req.provider.trim().is_empty() { return Err("provider is required".into()); }
    if req.dir.trim().is_empty() { return Err("dir is required".into()); }
    Ok(())
}

/// One-shot trigger that fires on n8's next tick; tagged so it can be traced to the sticky.
pub fn trigger_body(req: &RunRequest, now_secs: u64) -> Value {
    let title = if req.name.trim().is_empty() { format!("Hyperia sticky {}", req.note) } else { format!("Hyperia sticky {}", req.name) };
    let mut body = json!({
        "title": title,
        "prompt_text": req.prompt,
        "schedule": {"type": "once", "at": rfc3339_utc(now_secs)},
        "workspace": req.dir,
        "provider": req.provider,
        "danger": req.danger,
        "tags": ["hyperia-sticky", req.note],
    });
    if let Some(m) = req.model.as_deref().filter(|m| !m.trim().is_empty()) { body["model"] = json!(m); }
    body
}

pub fn trigger_status(v: &Value) -> Value {
    json!({"last_fired": v.get("last_fired").cloned().unwrap_or(Value::Null),
           "last_status": v.get("last_status").cloned().unwrap_or(Value::Null),
           "last_error": v.get("last_error").cloned().unwrap_or(Value::Null)})
}

fn upstream_error(status: StatusCode, body: &Value) -> ApiResult {
    let detail = body.get("error").and_then(|e| e.as_str()).map(str::to_string)
        .unwrap_or_else(|| if body.is_string() { body.as_str().unwrap_or("").to_string() } else { body.to_string() });
    let hint = if status == StatusCode::UNAUTHORIZED { " (no nemesis8 token in the OS keychain?)" } else { "" };
    let code = if status == StatusCode::NOT_FOUND { StatusCode::NOT_FOUND } else { StatusCode::BAD_GATEWAY };
    err(code, format!("nemesis8 returned {}: {detail}{hint}", status.as_u16()))
}

async fn n8_version(bin: &FsPath) -> Option<String> {
    let out = tokio::time::timeout(Duration::from_secs(3), tokio::process::Command::new(bin).arg("--version")
        .stdin(std::process::Stdio::null()).kill_on_drop(true).output()).await.ok()?.ok()?;
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!s.is_empty()).then(|| s.rsplit(' ').next().unwrap_or(&s).to_string())
}

pub async fn get_status(State(state): State<AppState>, headers: HeaderMap) -> ApiResult {
    if let Err(e) = require_system(&state, &headers).await { return e; }
    let bin = locate_n8();
    let running = health().await;
    let version = match (&running, &bin) {
        (Some(v), _) if !v.is_empty() => Some(v.clone()),
        (_, Some(b)) => n8_version(b).await,
        _ => None,
    };
    let listed = if running.is_some() {
        match gateway(reqwest::Method::GET, "/providers", None).await {
            Ok((s, v)) if s.is_success() => Some(v),
            _ => None,
        }
    } else { None };
    (StatusCode::OK, Json(json!({
        "installed": bin.is_some(),
        "running": running.is_some(),
        "version": version,
        "path": bin.map(|b| b.to_string_lossy().to_string()),
        "providers": providers_from(listed.as_ref()),
    })))
}

pub async fn post_start(State(state): State<AppState>, headers: HeaderMap) -> ApiResult {
    if let Err(e) = require_system(&state, &headers).await { return e; }
    if health().await.is_some() { return (StatusCode::OK, Json(json!({"ok": true, "running": true}))); }
    let Some(bin) = locate_n8() else { return err(StatusCode::NOT_FOUND, "nemesis8 (n8) is not installed."); };
    let mut cmd = tokio::process::Command::new(&bin);
    cmd.args(["serve", "--background", "--port", &GATEWAY_PORT.to_string()])
        .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    match cmd.spawn() {
        // Reap the launcher in the background; the daemon it forks outlives it.
        Ok(mut child) => { tokio::spawn(async move { let _ = child.wait().await; }); }
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, format!("Couldn't launch n8: {e}")),
    }
    for _ in 0..25 {
        tokio::time::sleep(Duration::from_millis(200)).await;
        if health().await.is_some() { return (StatusCode::OK, Json(json!({"ok": true, "running": true}))); }
    }
    (StatusCode::OK, Json(json!({"ok": false, "running": false, "error": "nemesis8 didn't answer /health within 5 s."})))
}

pub async fn post_run(State(state): State<AppState>, headers: HeaderMap, Json(req): Json<RunRequest>) -> ApiResult {
    if let Err(e) = require_system(&state, &headers).await { return e; }
    if let Err(e) = validate_run(&req) { return err(StatusCode::BAD_REQUEST, e); }
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    match gateway(reqwest::Method::POST, "/triggers", Some(trigger_body(&req, now))).await {
        Ok((s, v)) if s.is_success() => match v.get("id").and_then(|i| i.as_str()) {
            Some(id) => (StatusCode::OK, Json(json!({"ok": true, "trigger_id": id}))),
            None => err(StatusCode::BAD_GATEWAY, "nemesis8 created no trigger id"),
        },
        Ok((s, v)) => upstream_error(s, &v),
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

pub(crate) fn safe_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

pub async fn get_run(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> ApiResult {
    if let Err(e) = require_system(&state, &headers).await { return e; }
    if !safe_id(&id) { return err(StatusCode::BAD_REQUEST, "bad trigger id"); }
    match gateway(reqwest::Method::GET, &format!("/triggers/{id}"), None).await {
        Ok((s, v)) if s.is_success() => (StatusCode::OK, Json(trigger_status(&v))),
        Ok((s, v)) => upstream_error(s, &v),
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

pub async fn delete_run(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> ApiResult {
    if let Err(e) = require_system(&state, &headers).await { return e; }
    if !safe_id(&id) { return err(StatusCode::BAD_REQUEST, "bad trigger id"); }
    match gateway(reqwest::Method::DELETE, &format!("/triggers/{id}"), None).await {
        Ok((s, _)) if s.is_success() || s == StatusCode::NOT_FOUND => (StatusCode::OK, Json(json!({"ok": true}))),
        Ok((s, v)) => upstream_error(s, &v),
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

const INFRA_IMAGES: &[&str] = &["base", "core", "runtime", "gateway", "mcp", "builder", "common", "shared", "init"];

/// Extract built Nemesis8 provider names from `docker images --format "{{.Repository}}"` lines.
/// Recognizes `nemesis8-<provider>` and `nemesis8/<provider>` (including registry prefixes),
/// excluding base/infra images.
pub fn parse_docker_n8_providers(stdout: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in stdout.lines() {
        let repo = raw.trim().to_ascii_lowercase();
        if repo.is_empty() || repo == "<none>" {
            continue;
        }
        let tail = repo.rsplit('/').next().unwrap_or(&repo);
        let provider = if let Some(p) = tail.strip_prefix("nemesis8-") {
            p
        } else if repo.ends_with(&format!("nemesis8/{tail}")) {
            tail
        } else {
            continue;
        };
        if provider.is_empty()
            || INFRA_IMAGES.contains(&provider)
            || !safe_id(provider)
        {
            continue;
        }
        if !out.iter().any(|x| x == provider) {
            out.push(provider.to_string());
        }
    }
    out.sort();
    out
}

/// Merge built/available provider names from Nemesis8 gateway `/providers` (if available)
/// and locally built `nemesis8-*` Docker images. Only keeps entries that are built/installed.
pub fn extract_built_providers(gateway: Option<&Value>, docker_providers: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push_unique = |name: &str| {
        let n = name.trim();
        if n.is_empty() || !safe_id(n) {
            return;
        }
        if !out.iter().any(|x| x.eq_ignore_ascii_case(n)) {
            out.push(n.to_string());
        }
    };
    if let Some(arr) = gateway
        .and_then(|v| v.get("providers").or(Some(v)))
        .and_then(|v| v.as_array())
    {
        for item in arr {
            match item {
                Value::String(name) => push_unique(name),
                Value::Object(o) => {
                    let installed = o.get("installed").and_then(|b| b.as_bool());
                    let built = o.get("built").and_then(|b| b.as_bool());
                    if installed == Some(false) || built == Some(false) {
                        continue;
                    }
                    if let Some(name) = o.get("name").and_then(|n| n.as_str()) {
                        push_unique(name);
                    }
                }
                _ => {}
            }
        }
    }
    for p in docker_providers {
        push_unique(p);
    }
    out.sort_by_key(|a| a.to_ascii_lowercase());
    out
}

async fn docker_built_n8_providers() -> Vec<String> {
    let mut cmd = tokio::process::Command::new("docker");
    cmd.args(["images", "--format", "{{.Repository}}"])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    let out = tokio::time::timeout(Duration::from_secs(3), cmd.output())
        .await
        .ok()
        .and_then(|r| r.ok())
        .filter(|o| o.status.success());
    match out {
        Some(o) => parse_docker_n8_providers(&String::from_utf8_lossy(&o.stdout)),
        None => Vec::new(),
    }
}

/// Common local ("bare metal") coding agent harnesses detected on the host.
const LOCAL_AGENT_DEFS: &[(&str, &[&str])] = &[
    ("Claude Code", &["claude"]),
    ("Antigravity", &["agy", "antigravity"]),
    ("Codex", &["codex"]),
    ("OpenCode", &["opencode"]),
    ("Grok", &["grok"]),
    ("Hermes", &["hermes"]),
    ("Pi", &["pi"]),
    ("Gemini CLI", &["gemini"]),
    ("Aider", &["aider"]),
    ("Goose", &["goose"]),
    ("Amp", &["amp"]),
    ("Copilot CLI", &["copilot"]),
    ("Qwen Code", &["qwen"]),
    ("Cursor Agent", &["cursor-agent"]),
];

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct LocalAgent {
    pub name: String,
    pub bin: String,
    pub path: String,
}

fn candidate_bin_names(bin: &str) -> Vec<String> {
    if cfg!(windows) {
        vec![format!("{bin}.exe"), format!("{bin}.cmd"), format!("{bin}.bat"), bin.to_string()]
    } else {
        vec![bin.to_string()]
    }
}

/// Fast, subprocess-free probe of local ("metal") agent CLIs in PATH and common
/// per-user install directories (~/.local/bin, ~/.cargo/bin, %APPDATA%\npm, homebrew).
pub fn detect_local_agents(
    path_env: Option<&str>,
    home: Option<&FsPath>,
    appdata: Option<&FsPath>,
) -> Vec<LocalAgent> {
    let mut dirs: Vec<PathBuf> = path_env.map(|p| std::env::split_paths(p).collect()).unwrap_or_default();
    if let Some(h) = home {
        dirs.push(h.join(".local").join("bin"));
        dirs.push(h.join(".cargo").join("bin"));
    }
    if let Some(a) = appdata {
        dirs.push(a.join("npm"));
    }
    if !cfg!(windows) {
        dirs.push(PathBuf::from("/opt/homebrew/bin"));
        dirs.push(PathBuf::from("/usr/local/bin"));
    }
    let mut found = Vec::new();
    for &(label, bins) in LOCAL_AGENT_DEFS {
        'bins: for &bin in bins {
            let names = candidate_bin_names(bin);
            for dir in &dirs {
                for n in &names {
                    let p = dir.join(n);
                    if p.is_file() {
                        found.push(LocalAgent {
                            name: label.to_string(),
                            bin: bin.to_string(),
                            path: p.to_string_lossy().to_string(),
                        });
                        break 'bins;
                    }
                }
            }
        }
    }
    found
}

fn locate_local_agents() -> Vec<LocalAgent> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
    let appdata = if cfg!(windows) { std::env::var_os("APPDATA").map(PathBuf::from) } else { None };
    detect_local_agents(std::env::var("PATH").ok().as_deref(), home.as_deref(), appdata.as_deref())
}

async fn docker_running_n8_containers() -> Vec<Value> {
    let fut = tokio::task::spawn_blocking(|| {
        let mut cmd = std::process::Command::new("docker");
        cmd.args(["ps", "--format", "{{.Names}}\t{{.Image}}\t{{.Status}}"]);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let out = cmd.output().ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let mut list = Vec::new();
        for line in text.lines() {
            let mut parts = line.split('\t');
            let name = parts.next().unwrap_or("").trim();
            let image = parts.next().unwrap_or("").trim();
            let status = parts.next().unwrap_or("").trim();
            if name.is_empty() {
                continue;
            }
            if name.starts_with("n8-") || image.to_ascii_lowercase().contains("nemesis8") {
                list.push(json!({"name": name, "image": image, "status": status}));
            }
        }
        Some(list)
    });
    tokio::time::timeout(Duration::from_millis(1600), fut)
        .await
        .ok()
        .and_then(|r| r.ok())
        .flatten()
        .unwrap_or_default()
}

/// GET /api/n8/providers — loopback-only discovery of built Nemesis8 providers
/// and locally installed ("metal") coding harnesses for the Hyperia picker's
/// New Agent menu. Queries the local n8 gateway's `/providers` (when running),
/// locally built `nemesis8-*` Docker images, running `n8-*` containers, and
/// local host CLIs in parallel.
pub async fn get_providers(
    axum::extract::ConnectInfo(addr): axum::extract::ConnectInfo<std::net::SocketAddr>,
) -> ApiResult {
    if !addr.ip().is_loopback() {
        return err(StatusCode::FORBIDDEN, "n8 provider discovery is local-only.");
    }
    let bin = locate_n8();
    let local_agents = locate_local_agents();
    let gw_fut = async {
        if health().await.is_none() {
            return None;
        }
        match gateway(reqwest::Method::GET, "/providers", None).await {
            Ok((s, v)) if s.is_success() => Some(v),
            _ => None,
        }
    };
    let (gw_val, docker_provs, running_containers) =
        tokio::join!(gw_fut, docker_built_n8_providers(), docker_running_n8_containers());
    let providers = extract_built_providers(gw_val.as_ref(), &docker_provs);
    let mut provider_models = serde_json::Map::new();
    for base_name in ["antigravity", "claude", "codex", "grok", "opencode"] {
        provider_models.insert(
            base_name.to_string(),
            crate::models::n8_provider_models_json(base_name),
        );
    }
    for p in &providers {
        if !provider_models.contains_key(p) {
            provider_models.insert(p.clone(), crate::models::n8_provider_models_json(p));
        }
    }
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "installed": bin.is_some(),
            "path": bin.map(|b| b.to_string_lossy().to_string()),
            "providers": providers,
            "provider_models": provider_models,
            "local_agents": local_agents,
            "running_containers": running_containers,
        })),
    )
}

// ---------------------------------------------------------------------------
// Shared Hyperia <-> Nemesis8 Gateway Contract v1 Client (Phase 4 / H-F)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct N8Capabilities {
    #[serde(default)]
    pub contract_version: String,
    #[serde(default)]
    pub host_id: String,
    #[serde(default)]
    pub providers: Vec<String>,
    #[serde(default)]
    pub isolated_runs: bool,
    #[serde(default)]
    pub durable_results: bool,
    #[serde(default)]
    pub scoped_events: bool,
    #[serde(default)]
    pub cancel_confirmed: bool,
    #[serde(default)]
    pub identity_reader: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct N8V1RunSubmit {
    pub run_id: String,
    pub workspace: String,
    pub provider: String,
    #[serde(default)]
    pub model: Option<String>,
    pub prompt: String,
    #[serde(default)]
    pub danger: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct N8V1RunSnapshot {
    pub run_id: String,
    pub state: String,
    #[serde(default)]
    pub instance_id: Option<String>,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub last_seq: u64,
    #[serde(default)]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub result: Option<Value>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct N8V1Instance {
    pub instance_id: String,
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub workspace: String,
    #[serde(default)]
    pub state: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct N8V1EventPage {
    #[serde(default)]
    pub events: Vec<Value>,
    #[serde(default)]
    pub next_after: u64,
    #[serde(default)]
    pub high_water: u64,
    #[serde(default)]
    pub gap: bool,
    #[serde(default)]
    pub has_more: bool,
}

/// Typed HTTP client for Nemesis8 Gateway Contract v1 (`/v1/*`), usable against
/// both the live host gateway (`127.0.0.1:9801`) and loopback contract fixtures.
#[derive(Debug, Clone)]
pub struct N8GatewayV1Client {
    base_url: String,
    token: Option<String>,
    http: reqwest::Client,
}

impl N8GatewayV1Client {
    pub fn new(base_url: impl Into<String>, token: Option<String>) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            token,
            http: client(Duration::from_secs(15)),
        }
    }

    fn req(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        let mut r = self.http.request(method, format!("{}{}", self.base_url, path));
        if let Some(ref tok) = self.token {
            r = r.bearer_auth(tok);
        }
        r
    }

    pub async fn capabilities(&self) -> Result<N8Capabilities, String> {
        let resp = self
            .req(reqwest::Method::GET, "/v1/capabilities")
            .send()
            .await
            .map_err(|e| format!("n8 v1 capabilities unreachable: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("n8 v1 capabilities HTTP {}", resp.status().as_u16()));
        }
        resp.json::<N8Capabilities>()
            .await
            .map_err(|e| format!("n8 v1 capabilities parse error: {e}"))
    }

    pub async fn submit_run(&self, req: &N8V1RunSubmit) -> Result<(StatusCode, N8V1RunSnapshot), String> {
        if req.run_id.trim().is_empty() || req.workspace.trim().is_empty() || req.prompt.trim().is_empty() {
            return Err("run_id, workspace, and prompt are required".into());
        }
        let resp = self
            .req(reqwest::Method::POST, "/v1/runs")
            .json(req)
            .send()
            .await
            .map_err(|e| format!("n8 v1 submit_run failed: {e}"))?;
        let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
        if status == StatusCode::CONFLICT {
            return Err("409 conflict: run_id reused with different payload".into());
        }
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(format!("n8 v1 submit_run HTTP {}: {}", status.as_u16(), body));
        }
        let snap = resp
            .json::<N8V1RunSnapshot>()
            .await
            .map_err(|e| format!("n8 v1 submit_run parse error: {e}"))?;
        Ok((status, snap))
    }

    pub async fn get_run(&self, run_id: &str) -> Result<N8V1RunSnapshot, String> {
        let resp = self
            .req(reqwest::Method::GET, &format!("/v1/runs/{}", urlencoding::encode(run_id)))
            .send()
            .await
            .map_err(|e| format!("n8 v1 get_run failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("n8 v1 get_run HTTP {}", resp.status().as_u16()));
        }
        resp.json::<N8V1RunSnapshot>()
            .await
            .map_err(|e| format!("n8 v1 get_run parse error: {e}"))
    }

    pub async fn cancel_run(&self, run_id: &str) -> Result<N8V1RunSnapshot, String> {
        let resp = self
            .req(
                reqwest::Method::POST,
                &format!("/v1/runs/{}/cancel", urlencoding::encode(run_id)),
            )
            .send()
            .await
            .map_err(|e| format!("n8 v1 cancel_run failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("n8 v1 cancel_run HTTP {}", resp.status().as_u16()));
        }
        resp.json::<N8V1RunSnapshot>()
            .await
            .map_err(|e| format!("n8 v1 cancel_run parse error: {e}"))
    }

    pub async fn list_instances(&self) -> Result<Vec<N8V1Instance>, String> {
        let resp = self
            .req(reqwest::Method::GET, "/v1/instances")
            .send()
            .await
            .map_err(|e| format!("n8 v1 list_instances failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("n8 v1 list_instances HTTP {}", resp.status().as_u16()));
        }
        let body: Value = resp
            .json()
            .await
            .map_err(|e| format!("n8 v1 list_instances parse error: {e}"))?;
        let arr = body["instances"].as_array().or_else(|| body.as_array()).cloned().unwrap_or_default();
        Ok(arr
            .into_iter()
            .filter_map(|v| serde_json::from_value::<N8V1Instance>(v).ok())
            .collect())
    }

    pub async fn instance_events(&self, instance_id: &str, after: u64, limit: usize) -> Result<N8V1EventPage, String> {
        let path = format!(
            "/v1/instances/{}/events?after={}&limit={}",
            urlencoding::encode(instance_id),
            after,
            limit.clamp(1, 500)
        );
        let resp = self
            .req(reqwest::Method::GET, &path)
            .send()
            .await
            .map_err(|e| format!("n8 v1 instance_events failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("n8 v1 instance_events HTTP {}", resp.status().as_u16()));
        }
        resp.json::<N8V1EventPage>()
            .await
            .map_err(|e| format!("n8 v1 instance_events parse error: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req() -> RunRequest {
        RunRequest { note: "note-1-abcd".into(), name: "Weather".into(), prompt: "weather in Tokyo".into(),
            provider: "claude".into(), model: None, dir: "/work".into(), danger: false }
    }

    #[test]
    fn rfc3339_known_instants() {
        assert_eq!(rfc3339_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339_utc(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(rfc3339_utc(1_790_000_000), "2026-09-21T14:13:20Z");
    }

    #[test]
    fn trigger_body_shape() {
        let mut r = req();
        let b = trigger_body(&r, 0);
        assert_eq!(b["schedule"], json!({"type": "once", "at": "1970-01-01T00:00:00Z"}));
        assert_eq!(b["tags"], json!(["hyperia-sticky", "note-1-abcd"]));
        assert_eq!(b["workspace"], "/work");
        assert!(b.get("model").is_none());
        r.model = Some("opus".into());
        assert_eq!(trigger_body(&r, 0)["model"], "opus");
    }

    #[test]
    fn validate_rejects_missing_fields() {
        assert!(validate_run(&req()).is_ok());
        let mut r = req();
        r.dir = " ".into();
        assert!(validate_run(&r).is_err());
    }

    #[test]
    fn providers_fall_back_to_static() {
        let v = providers_from(None);
        assert_eq!(v.as_array().unwrap().len(), STATIC_PROVIDERS.len());
        assert!(v[0]["installed"].is_null());
        let listed = json!({"providers": [{"name": "claude", "installed": true}, "codex"]});
        let v = providers_from(Some(&listed));
        assert_eq!(v, json!([{"name": "claude", "installed": true}, {"name": "codex", "installed": null}]));
    }

    #[test]
    fn trigger_status_picks_fields() {
        let v = trigger_status(&json!({"id": "x", "last_fired": "t", "last_status": "ok"}));
        assert_eq!(v, json!({"last_fired": "t", "last_status": "ok", "last_error": null}));
    }

    #[test]
    fn safe_ids_only() {
        assert!(safe_id("a1b2-c3"));
        assert!(!safe_id("../x"));
        assert!(!safe_id(""));
    }

    #[test]
    fn find_n8_in_path_dirs() {
        let dir = std::env::temp_dir().join(format!("n8-find-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("n8-test-bin"), b"").unwrap();
        let path = std::env::join_paths([dir.clone()]).unwrap();
        assert_eq!(find_n8(path.to_str(), None, &["n8-test-bin"]), Some(dir.join("n8-test-bin")));
        assert_eq!(find_n8(path.to_str(), None, &["absent"]), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn docker_and_gateway_n8_providers_merge_built_only() {
        let docker_out = "\
nemesis8-antigravity
nemesis8-opencode2
nemesis8-base
nemesis8/grok
ghcr.io/deepbluedynamics/nemesis8-codex
ubuntu
<none>
";
        assert_eq!(
            parse_docker_n8_providers(docker_out),
            vec!["antigravity", "codex", "grok", "opencode2"]
        );
        let gw = json!({"providers": [
            {"name": "claude", "installed": true},
            {"name": "hermes", "installed": false},
            {"name": "opencode2", "built": true}
        ]});
        assert_eq!(
            extract_built_providers(Some(&gw), &["antigravity".into(), "opencode2".into()]),
            vec!["antigravity", "claude", "opencode2"]
        );
    }

    #[test]
    fn detect_local_agents_finds_harnesses_in_path_and_user_dirs() {
        let root = std::env::temp_dir().join(format!("n8-local-agents-{}", std::process::id()));
        let path_dir = root.join("pathbin");
        let home_dir = root.join("home");
        let local_bin = home_dir.join(".local").join("bin");
        let appdata = root.join("appdata");
        let npm_dir = appdata.join("npm");
        std::fs::create_dir_all(&path_dir).unwrap();
        std::fs::create_dir_all(&local_bin).unwrap();
        std::fs::create_dir_all(&npm_dir).unwrap();

        let ext = if cfg!(windows) { ".exe" } else { "" };
        std::fs::write(path_dir.join(format!("claude{ext}")), b"").unwrap();
        std::fs::write(local_bin.join(format!("agy{ext}")), b"").unwrap();
        std::fs::write(npm_dir.join(format!("gemini{ext}")), b"").unwrap();

        let path_env = std::env::join_paths([path_dir.clone()]).unwrap();
        let found = detect_local_agents(path_env.to_str(), Some(&home_dir), Some(&appdata));
        let names: Vec<&str> = found.iter().map(|a| a.name.as_str()).collect();
        assert!(names.contains(&"Claude Code"), "expected Claude Code in {names:?}");
        assert!(names.contains(&"Antigravity"), "expected Antigravity in {names:?}");
        assert!(names.contains(&"Gemini CLI"), "expected Gemini CLI in {names:?}");
        assert!(!names.contains(&"Aider"), "unexpected Aider in {names:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn n8_gateway_v1_contract_roundtrip_idempotency_cancel_and_gap() {
        use axum::{extract::Query, routing::{get, post}, Router};
        use std::collections::HashMap;
        use std::sync::{Arc, Mutex};

        let runs: Arc<Mutex<HashMap<String, (String, N8V1RunSnapshot)>>> = Arc::new(Mutex::new(HashMap::new()));
        let r_submit = runs.clone();
        let r_get = runs.clone();
        let r_cancel = runs.clone();

        let app = Router::new()
            .route(
                "/v1/capabilities",
                get(|| async {
                    Json(json!({
                        "contract_version": "1",
                        "host_id": "host-test",
                        "providers": ["antigravity", "claude"],
                        "isolated_runs": true,
                        "durable_results": true,
                        "scoped_events": true,
                        "cancel_confirmed": true,
                        "identity_reader": false
                    }))
                }),
            )
            .route(
                "/v1/runs",
                post(move |Json(req): Json<N8V1RunSubmit>| {
                    let store = r_submit.clone();
                    async move {
                        let mut g = store.lock().unwrap();
                        if let Some((prompt, snap)) = g.get(&req.run_id) {
                            if prompt != &req.prompt {
                                return (StatusCode::CONFLICT, Json(json!({"error": "digest mismatch"})));
                            }
                            return (StatusCode::ACCEPTED, Json(serde_json::to_value(snap).unwrap()));
                        }
                        let snap = N8V1RunSnapshot {
                            run_id: req.run_id.clone(),
                            state: "running".into(),
                            instance_id: Some("inst-1".into()),
                            agent_id: Some("n8-test".into()),
                            last_seq: 1,
                            exit_code: None,
                            result: None,
                        };
                        g.insert(req.run_id.clone(), (req.prompt.clone(), snap.clone()));
                        (StatusCode::ACCEPTED, Json(serde_json::to_value(snap).unwrap()))
                    }
                }),
            )
            .route(
                "/v1/runs/{id}",
                get(move |Path(id): Path<String>| {
                    let store = r_get.clone();
                    async move {
                        let g = store.lock().unwrap();
                        match g.get(&id) {
                            Some((_, s)) => (StatusCode::OK, Json(serde_json::to_value(s).unwrap())),
                            None => (StatusCode::NOT_FOUND, Json(json!({"error": "not found"}))),
                        }
                    }
                }),
            )
            .route(
                "/v1/runs/{id}/cancel",
                post(move |Path(id): Path<String>| {
                    let store = r_cancel.clone();
                    async move {
                        let mut g = store.lock().unwrap();
                        if let Some((_, s)) = g.get_mut(&id) {
                            s.state = "cancelled".into();
                            (StatusCode::OK, Json(serde_json::to_value(s.clone()).unwrap()))
                        } else {
                            (StatusCode::NOT_FOUND, Json(json!({"error": "not found"})))
                        }
                    }
                }),
            )
            .route(
                "/v1/instances",
                get(|| async {
                    Json(json!({"instances": [{"instance_id": "inst-1", "provider": "antigravity", "workspace": "/ws", "state": "running"}]}))
                }),
            )
            .route(
                "/v1/instances/{id}/events",
                get(|Query(q): Query<HashMap<String, String>>| async move {
                    let after: u64 = q.get("after").and_then(|s| s.parse().ok()).unwrap_or(0);
                    Json(json!({
                        "events": [{"seq": 10, "kind": "tool_end"}],
                        "next_after": 10,
                        "high_water": 10,
                        "gap": after == 0,
                        "has_more": false
                    }))
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let gw = N8GatewayV1Client::new(format!("http://{addr}"), Some("tok".into()));

        let caps = gw.capabilities().await.unwrap();
        assert_eq!(caps.contract_version, "1");
        assert!(caps.isolated_runs && caps.cancel_confirmed && !caps.identity_reader);

        let sub = N8V1RunSubmit {
            run_id: "run-abc".into(),
            workspace: "/ws".into(),
            provider: "antigravity".into(),
            model: Some("gemini-helium-low".into()),
            prompt: "check status".into(),
            danger: false,
        };
        let (st1, s1) = gw.submit_run(&sub).await.unwrap();
        assert_eq!(st1, StatusCode::ACCEPTED);
        assert_eq!(s1.state, "running");

        // Idempotent replay succeeds with same run
        let (st2, s2) = gw.submit_run(&sub).await.unwrap();
        assert_eq!(st2, StatusCode::ACCEPTED);
        assert_eq!(s2.run_id, "run-abc");

        // Conflicting body on same run_id returns 409 error
        let mut conflict = sub.clone();
        conflict.prompt = "different prompt".into();
        let err = gw.submit_run(&conflict).await.unwrap_err();
        assert!(err.contains("409"), "expected 409 conflict, got: {err}");

        // Confirmed cancellation + instance discovery + cursor gap page
        let cancelled = gw.cancel_run("run-abc").await.unwrap();
        assert_eq!(cancelled.state, "cancelled");
        let fetched = gw.get_run("run-abc").await.unwrap();
        assert_eq!(fetched.state, "cancelled");

        let insts = gw.list_instances().await.unwrap();
        assert_eq!(insts.len(), 1);
        let page = gw.instance_events("inst-1", 0, 50).await.unwrap();
        assert!(page.gap);
        assert_eq!(page.next_after, 10);
    }
}
