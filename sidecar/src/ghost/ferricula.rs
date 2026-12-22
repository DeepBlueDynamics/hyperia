//! Ferricula / Steve host-brokered HTTP client.
//!
//! Security & design posture:
//! - Host-only operator bearer token loaded from `FERRICULA_TOKEN`,
//!   `FERRICULA_OPERATOR_TOKEN`, `config.ferricula.token_path`, or
//!   `~/.config/ferricula/operator_token`. Never echoed to prompts, widgets, or containers.
//! - Zero `nuts.services` references.
//! - Explicit mode gating (`off` | `talk_only` | `read_only` | `read_write`),
//!   defaulting to `off` so Hyperia never blocks or pollutes Steve unexpectedly.
//! - Never sends dummy 768-dim zero vectors (lets Ferricula/Shivvr embed server-side).
//! - Live config reload on every call so changes in `/services` take effect immediately.

use std::path::PathBuf;

/// Access mode for Ferricula / Steve.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FerriculaMode {
    Off,
    TalkOnly,
    ReadOnly,
    ReadWrite,
}

impl FerriculaMode {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "talk_only" | "talk" => Self::TalkOnly,
            "read_only" | "readonly" | "read" => Self::ReadOnly,
            "read_write" | "readwrite" | "rw" | "on" => Self::ReadWrite,
            _ => Self::Off,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::TalkOnly => "talk_only",
            Self::ReadOnly => "read_only",
            Self::ReadWrite => "read_write",
        }
    }

    pub fn allows_talk(&self) -> bool {
        !matches!(self, Self::Off)
    }

    pub fn allows_read(&self) -> bool {
        matches!(self, Self::ReadOnly | Self::ReadWrite)
    }

    pub fn allows_write(&self) -> bool {
        matches!(self, Self::ReadWrite)
    }
}

#[derive(Debug, Clone)]
pub struct FerriculaConfig {
    pub url: String,
    pub mode: FerriculaMode,
    pub token: Option<String>,
}

const FERRICULA_KEYRING_SERVICE: &str = "hyperia-agent";
const FERRICULA_KEYRING_USER: &str = "ferricula:steve";

/// Read the Ferricula / Steve operator bearer token from the OS credential store.
pub fn read_ferricula_token_keyring() -> Option<String> {
    keyring::Entry::new(FERRICULA_KEYRING_SERVICE, FERRICULA_KEYRING_USER)
        .ok()?
        .get_password()
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Store the Ferricula / Steve operator bearer token securely: tries the OS
/// credential store first, falling back to `~/.config/ferricula/operator_token`
/// (mode 0600 on Unix). Never writes raw tokens into `hyperia.json`.
pub fn save_operator_token(secret: &str) -> Result<&'static str, String> {
    let val = secret.trim();
    if val.is_empty() {
        return Err("Token cannot be empty".into());
    }
    if keyring::Entry::new(FERRICULA_KEYRING_SERVICE, FERRICULA_KEYRING_USER)
        .and_then(|e| e.set_password(val))
        .is_ok()
    {
        return Ok("os_keyring");
    }
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .ok_or_else(|| "Could not determine home directory for token file".to_string())?;
    let dir = home.join(".config").join("ferricula");
    std::fs::create_dir_all(&dir).map_err(|e| format!("create_dir_all failed: {e}"))?;
    let path = dir.join("operator_token");
    std::fs::write(&path, val).map_err(|e| format!("write operator_token failed: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok("token_file")
}

/// Delete the stored Ferricula / Steve operator token from OS keyring (best-effort).
pub fn delete_operator_token() {
    if let Ok(entry) = keyring::Entry::new(FERRICULA_KEYRING_SERVICE, FERRICULA_KEYRING_USER) {
        let _ = entry.delete_credential();
    }
    if let Some(h) = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from) {
        let default_path = h.join(".config").join("ferricula").join("operator_token");
        let _ = std::fs::remove_file(default_path);
    }
}

/// Resolve the host-side operator bearer token for Ferricula / Steve.
/// Never exposed to prompts, widgets, or container envs.
pub fn resolve_operator_token(cfg: &serde_json::Value) -> Option<String> {
    for env_key in ["FERRICULA_OPERATOR_TOKEN", "FERRICULA_TOKEN"] {
        if let Ok(v) = std::env::var(env_key) {
            let t = v.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }

    for file_env in ["FERRICULA_OPERATOR_TOKEN_FILE", "FERRICULA_TOKEN_FILE"] {
        if let Ok(p) = std::env::var(file_env) {
            let trimmed = p.trim();
            if !trimmed.is_empty() {
                if let Ok(raw) = std::fs::read_to_string(trimmed) {
                    let t = raw.trim();
                    if !t.is_empty() {
                        return Some(t.to_string());
                    }
                }
            }
        }
    }

    if let Some(t) = read_ferricula_token_keyring() {
        return Some(t);
    }

    let explicit_path = cfg["config"]["ferricula"]["token_path"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    if let Some(p) = explicit_path {
        if let Ok(raw) = std::fs::read_to_string(&p) {
            let t = raw.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }

    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from);
    if let Some(h) = home {
        let default_path = h.join(".config").join("ferricula").join("operator_token");
        if let Ok(raw) = std::fs::read_to_string(&default_path) {
            let t = raw.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }

    let docker_secret = PathBuf::from("/run/secrets/ferricula_operator_token");
    if let Ok(raw) = std::fs::read_to_string(&docker_secret) {
        let t = raw.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
    }
    None
}

/// Load live Ferricula / Steve configuration from env + shared Hyperia config.
pub fn load_ferricula_config() -> FerriculaConfig {
    let json = super::api::read_shared_config();
    let fc = &json["config"]["ferricula"];
    let steve = &fc["targets"]["steve"];

    let url = std::env::var("FERRICULA_URL")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            steve["url"]
                .as_str()
                .or_else(|| fc["url"].as_str())
                .map(|s| s.trim().trim_end_matches('/').to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_default();

    let mode = if let Ok(m) = std::env::var("FERRICULA_MODE") {
        FerriculaMode::parse(&m)
    } else if std::env::var("HYPERIA_FERRICULA").map(|v| v == "1").unwrap_or(false) {
        FerriculaMode::ReadWrite
    } else {
        let raw_mode = steve["mode"]
            .as_str()
            .or_else(|| fc["mode"].as_str())
            .unwrap_or("off");
        FerriculaMode::parse(raw_mode)
    };

    let token = resolve_operator_token(&json);
    FerriculaConfig { url, mode, token }
}

/// Current UNIX epoch timestamp in milliseconds.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Durable append-only JSONL journal for all Steve interactions, watcher deltas,
/// and experiment marks (`~/.hyperia/telemetry/steve-events.jsonl`).
pub fn steve_telemetry_path() -> PathBuf {
    if let Ok(p) = std::env::var("HYPERIA_STEVE_TELEMETRY_PATH") {
        let trimmed = p.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    crate::fsnav::home_dir()
        .join(".hyperia")
        .join("telemetry")
        .join("steve-events.jsonl")
}

/// Append one redacted JSON event line to `steve-events.jsonl`.
pub fn append_steve_event(event: &serde_json::Value) {
    append_steve_event_at(event, &steve_telemetry_path());
}

pub fn append_steve_event_at(event: &serde_json::Value, path: &std::path::Path) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        use std::io::Write;
        if let Ok(line) = serde_json::to_string(event) {
            let safe = crate::util::redact_secrets(&line);
            let _ = writeln!(file, "{safe}");
        }
    }
}

/// Read the latest `limit` events from `steve-events.jsonl`.
pub fn read_steve_events(limit: usize) -> Vec<serde_json::Value> {
    read_steve_events_at(limit, &steve_telemetry_path())
}

pub fn read_steve_events_at(limit: usize, path: &std::path::Path) -> Vec<serde_json::Value> {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut rows: Vec<serde_json::Value> = raw
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .collect();
    let cap = limit.max(1);
    if rows.len() > cap {
        rows = rows.split_off(rows.len() - cap);
    }
    rows
}

/// Extract numeric memory row count from Steve's `/status` response (JSON or `rows=N` text).
pub fn extract_memory_count(status_val: &serde_json::Value) -> Option<u64> {
    if let Some(n) = status_val
        .get("memory_count")
        .or_else(|| status_val.get("rows"))
        .or_else(|| status_val.get("memories"))
        .or_else(|| status_val.get("count"))
        .and_then(|v| v.as_u64())
    {
        return Some(n);
    }
    if let Some(raw) = status_val.get("raw").and_then(|v| v.as_str()).or_else(|| status_val.as_str()) {
        for line in raw.lines() {
            if let Some(rest) = line.trim().strip_prefix("rows=") {
                if let Some(n) = rest.split_whitespace().next().and_then(|s| s.parse::<u64>().ok()) {
                    return Some(n);
                }
            }
        }
    }
    None
}

/// Combined live snapshot of Steve (`/status`, `/identity`, `/life`, `/dream/latest`).
#[derive(Debug, Clone, serde::Serialize)]
pub struct SteveSnapshot {
    pub ts_ms: u64,
    pub reachable: bool,
    pub http_status: u16,
    pub memory_count: Option<u64>,
    pub identity: serde_json::Value,
    pub status: serde_json::Value,
    pub life: serde_json::Value,
    pub latest_dream: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Fetch a full authenticated snapshot from Steve (`/status`, `/identity`, `/life`, `/dream/latest`).
pub async fn fetch_steve_full_snapshot(client: &reqwest::Client, cfg: &FerriculaConfig) -> SteveSnapshot {
    let ts_ms = now_ms();
    let base = cfg.url.trim_end_matches('/');
    let get = |path: &str| {
        let mut r = client.get(format!("{base}{path}"));
        if let Some(ref tok) = cfg.token {
            r = r.bearer_auth(tok);
        }
        r.send()
    };
    let (st_res, id_res, life_res, dr_res) = tokio::join!(
        get("/status"),
        get("/identity"),
        get("/life?journal=10"),
        get("/dream/latest"),
    );

    let (reachable, http_status, status_val, error) = match st_res {
        Ok(r) => {
            let code = r.status().as_u16();
            let text = r.text().await.unwrap_or_default();
            let parsed = serde_json::from_str::<serde_json::Value>(&text)
                .unwrap_or_else(|_| serde_json::json!({ "raw": text }));
            ((200..300).contains(&code), code, parsed, None)
        }
        Err(e) => (false, 0, serde_json::Value::Null, Some(e.to_string())),
    };

    let parse_opt = |res: Result<reqwest::Response, reqwest::Error>| async move {
        match res {
            Ok(r) if r.status().is_success() => {
                let txt = r.text().await.unwrap_or_default();
                serde_json::from_str::<serde_json::Value>(&txt)
                    .unwrap_or_else(|_| serde_json::json!({ "raw": txt }))
            }
            _ => serde_json::Value::Null,
        }
    };
    let (identity, life, latest_dream) = tokio::join!(parse_opt(id_res), parse_opt(life_res), parse_opt(dr_res));
    let memory_count = extract_memory_count(&status_val);

    SteveSnapshot {
        ts_ms,
        reachable,
        http_status,
        memory_count,
        identity,
        status: status_val,
        life,
        latest_dream,
        error,
    }
}

/// Zero-dependency RFC 4122 UUIDv4 generator for Ferricula 3.0 `ChatRequest` IDs.
fn new_uuid_v4() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn splitmix64(mut x: u64) -> u64 {
        x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        x ^ (x >> 31)
    }

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id() as u64;
    let hi = splitmix64(nanos ^ seq.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ (pid << 32));
    let lo = splitmix64(hi ^ nanos.rotate_left(17) ^ seq.wrapping_add(0x517c_c1b7_2722_0a95));

    let mut b = [0u8; 16];
    b[..8].copy_from_slice(&hi.to_be_bytes());
    b[8..].copy_from_slice(&lo.to_be_bytes());
    b[6] = (b[6] & 0x0f) | 0x40; // version 4
    b[8] = (b[8] & 0x3f) | 0x80; // RFC 4122 variant 1

    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3],
        b[4], b[5],
        b[6], b[7],
        b[8], b[9],
        b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

/// Host-brokered HTTP client to Ferricula / Steve.
pub struct FerriculaBackend {
    /// Optional explicit override (used by unit tests); when `None`, reads live config.
    override_cfg: Option<FerriculaConfig>,
    client: reqwest::Client,
    chat_client: reqwest::Client,
    conversation_id: String,
    telemetry: Option<crate::telemetry::TelemetryStore>,
}

impl FerriculaBackend {
    /// Live-reloading backend for production: re-reads `/services` config and
    /// operator token on every call so changes take effect without restarting.
    pub fn live() -> Self {
        Self {
            override_cfg: None,
            client: reqwest::Client::builder()
                .connect_timeout(std::time::Duration::from_secs(2))
                .timeout(std::time::Duration::from_secs(12))
                .build()
                .unwrap_or_default(),
            chat_client: reqwest::Client::builder()
                .connect_timeout(std::time::Duration::from_secs(3))
                .timeout(std::time::Duration::from_secs(90))
                .build()
                .unwrap_or_default(),
            conversation_id: new_uuid_v4(),
            telemetry: None,
        }
    }

    pub fn new(config: &FerriculaConfig) -> Self {
        let override_cfg = if config.url.is_empty() && config.mode == FerriculaMode::Off && config.token.is_none() {
            None
        } else {
            Some(config.clone())
        };
        Self {
            override_cfg,
            client: reqwest::Client::builder()
                .connect_timeout(std::time::Duration::from_secs(2))
                .timeout(std::time::Duration::from_secs(12))
                .build()
                .unwrap_or_default(),
            chat_client: reqwest::Client::builder()
                .connect_timeout(std::time::Duration::from_secs(3))
                .timeout(std::time::Duration::from_secs(90))
                .build()
                .unwrap_or_default(),
            conversation_id: new_uuid_v4(),
            telemetry: None,
        }
    }

    pub fn with_telemetry(mut self, telemetry: crate::telemetry::TelemetryStore) -> Self {
        self.telemetry = Some(telemetry);
        self
    }

    fn emit_metrics(&self, samples: Vec<crate::telemetry::MetricSample>) {
        if samples.is_empty() {
            return;
        }
        crate::lume_cli::append_ti_metrics_disk(&samples);
        if let Some(ref t) = self.telemetry {
            t.record_metrics(samples);
        }
    }

    /// Record an explicit experiment marker (e.g. `totem_snapped`, `totem_returned`)
    /// and immediately capture Steve's full `/status` + `/identity` + `/dream/latest` snapshot.
    pub async fn record_mark(&self, label: &str, note: &str) -> serde_json::Value {
        let cfg = self.effective_config();
        let clean_label = label.trim();
        let clean_label = if clean_label.is_empty() { "mark" } else { clean_label };
        let snap = if cfg.mode.allows_talk() && !cfg.url.is_empty() {
            Some(fetch_steve_full_snapshot(&self.client, &cfg).await)
        } else {
            None
        };
        let ts = now_ms();
        let ev = serde_json::json!({
            "ts_ms": ts,
            "op": "experiment_mark",
            "label": clean_label,
            "note": note.trim(),
            "mode": cfg.mode.as_str(),
            "snapshot": snap,
        });
        append_steve_event(&ev);
        let mut attrs = std::collections::HashMap::new();
        attrs.insert("label".into(), clean_label.to_string());
        self.emit_metrics(vec![crate::telemetry::MetricSample {
            ts_ms: ts,
            name: "steve.experiment.mark".into(),
            unit: "events".into(),
            kind: "sum".into(),
            value: 1.0,
            service: "ferricula:steve".into(),
            pane_uid: String::new(),
            attrs,
        }]);
        serde_json::json!({
            "ok": true,
            "event": ev,
            "journal": steve_telemetry_path().to_string_lossy(),
        })
    }

    /// Read recent Steve telemetry events (talks, marks, watcher deltas, memories).
    pub fn telemetry_timeline(&self, limit: usize) -> serde_json::Value {
        let events = read_steve_events(limit.clamp(1, 500));
        serde_json::json!({
            "ok": true,
            "journal": steve_telemetry_path().to_string_lossy(),
            "count": events.len(),
            "events": events,
        })
    }

    pub fn effective_config(&self) -> FerriculaConfig {
        self.override_cfg.clone().unwrap_or_else(load_ferricula_config)
    }

    fn authed(&self, req: reqwest::RequestBuilder, cfg: &FerriculaConfig) -> reqwest::RequestBuilder {
        if let Some(ref tok) = cfg.token {
            req.bearer_auth(tok)
        } else {
            req
        }
    }

    /// Wake Steve into Engaged mode (`POST {url}/control/wake`).
    pub async fn wake(&self) -> serde_json::Value {
        let cfg = self.effective_config();
        if !cfg.mode.allows_talk() || cfg.url.is_empty() {
            return serde_json::json!({
                "ok": false,
                "backend": "ferricula:off",
                "error": "Ferricula / Steve is off or unconfigured.",
            });
        }
        match self
            .authed(self.client.post(format!("{}/control/wake", cfg.url)), &cfg)
            .send()
            .await
        {
            Ok(resp) => {
                let status = resp.status().as_u16();
                let ok = (200..300).contains(&status);
                let text = resp.text().await.unwrap_or_default();
                let parsed = serde_json::from_str::<serde_json::Value>(&text)
                    .unwrap_or_else(|_| serde_json::json!({ "raw": text }));
                append_steve_event(&serde_json::json!({
                    "ts_ms": now_ms(),
                    "op": "control_wake",
                    "ok": ok,
                    "http_status": status,
                    "response": parsed,
                }));
                serde_json::json!({
                    "ok": ok,
                    "status": status,
                    "backend": "ferricula:steve",
                    "response": parsed,
                })
            }
            Err(e) => serde_json::json!({
                "ok": false,
                "backend": "ferricula:steve",
                "error": format!("wake failed: {e}"),
            }),
        }
    }

    /// Send a conversational peer message to Steve (`POST {url}/chat`, matching
    /// Ferricula 3.0's `#[serde(deny_unknown_fields)] ChatRequest`).
    pub async fn talk(&self, message: &str, sender: &str) -> serde_json::Value {
        let cfg = self.effective_config();
        if !cfg.mode.allows_talk() || cfg.url.is_empty() {
            return serde_json::json!({
                "ok": false,
                "backend": "ferricula:off",
                "mode": cfg.mode.as_str(),
                "error": "Ferricula / Steve is off or unconfigured (configure in /services).",
            });
        }
        let t0 = std::time::Instant::now();
        let req_id = new_uuid_v4();
        let conv_id = self.conversation_id.as_str();
        let reported_origin = if sender.eq_ignore_ascii_case("human") || sender.eq_ignore_ascii_case("user") {
            "human"
        } else {
            "agent"
        };
        let body = serde_json::json!({
            "request_id": req_id,
            "conversation_id": conv_id,
            "message": message,
            "reported_origin": reported_origin,
        });
        match self
            .authed(self.chat_client.post(format!("{}/chat", cfg.url)), &cfg)
            .json(&body)
            .send()
            .await
        {
            Ok(resp) => {
                let status = resp.status().as_u16();
                let ok = (200..300).contains(&status);
                let text = resp.text().await.unwrap_or_default();
                let latency_ms = t0.elapsed().as_millis() as u64;
                let parsed: serde_json::Value =
                    serde_json::from_str(&text).unwrap_or_else(|_| serde_json::json!({ "text": text }));
                let ts = now_ms();
                append_steve_event(&serde_json::json!({
                    "ts_ms": ts,
                    "op": "talk",
                    "ok": ok,
                    "http_status": status,
                    "latency_ms": latency_ms,
                    "request_id": req_id,
                    "conversation_id": conv_id,
                    "sender": sender,
                    "reported_origin": reported_origin,
                    "message": message,
                    "reply_chars": text.chars().count(),
                    "response": parsed,
                }));
                let mut attrs = std::collections::HashMap::new();
                attrs.insert("sender".into(), sender.to_string());
                attrs.insert("http_status".into(), status.to_string());
                self.emit_metrics(vec![
                    crate::telemetry::MetricSample {
                        ts_ms: ts,
                        name: "steve.talk.latency_ms".into(),
                        unit: "ms".into(),
                        kind: "gauge".into(),
                        value: latency_ms as f64,
                        service: "ferricula:steve".into(),
                        pane_uid: String::new(),
                        attrs: attrs.clone(),
                    },
                    crate::telemetry::MetricSample {
                        ts_ms: ts,
                        name: "steve.talk.reply_chars".into(),
                        unit: "chars".into(),
                        kind: "gauge".into(),
                        value: text.chars().count() as f64,
                        service: "ferricula:steve".into(),
                        pane_uid: String::new(),
                        attrs,
                    },
                ]);
                serde_json::json!({
                    "ok": ok,
                    "status": status,
                    "latency_ms": latency_ms,
                    "conversation_id": conv_id,
                    "backend": "ferricula:steve",
                    "mode": cfg.mode.as_str(),
                    "response": parsed,
                })
            }
            Err(e) => {
                let latency_ms = t0.elapsed().as_millis() as u64;
                let ts = now_ms();
                append_steve_event(&serde_json::json!({
                    "ts_ms": ts,
                    "op": "talk",
                    "ok": false,
                    "latency_ms": latency_ms,
                    "sender": sender,
                    "message": message,
                    "error": format!("Steve unreachable: {e}"),
                }));
                serde_json::json!({
                    "ok": false,
                    "latency_ms": latency_ms,
                    "backend": "ferricula:steve",
                    "mode": cfg.mode.as_str(),
                    "error": format!("Steve unreachable: {e}"),
                })
            }
        }
    }

    /// Probe live status from Steve (`GET {url}/status`).
    pub async fn live_status(&self) -> serde_json::Value {
        let cfg = self.effective_config();
        if cfg.url.is_empty() || !cfg.mode.allows_talk() {
            return serde_json::json!({
                "ok": false,
                "backend": "ferricula:off",
                "mode": cfg.mode.as_str(),
                "has_token": cfg.token.is_some(),
                "url": cfg.url,
            });
        }
        match self
            .authed(self.client.get(format!("{}/status", cfg.url)), &cfg)
            .send()
            .await
        {
            Ok(resp) => {
                let status = resp.status().as_u16();
                let text = resp.text().await.unwrap_or_default();
                let parsed: serde_json::Value =
                    serde_json::from_str(&text).unwrap_or_else(|_| serde_json::json!({ "raw": text }));
                serde_json::json!({
                    "ok": (200..300).contains(&status),
                    "http_status": status,
                    "backend": "ferricula:steve",
                    "mode": cfg.mode.as_str(),
                    "has_token": cfg.token.is_some(),
                    "url": cfg.url,
                    "status": parsed,
                })
            }
            Err(e) => serde_json::json!({
                "ok": false,
                "backend": "ferricula:steve",
                "mode": cfg.mode.as_str(),
                "has_token": cfg.token.is_some(),
                "url": cfg.url,
                "error": format!("unreachable: {e}"),
            }),
        }
    }

    /// Recall memories relevant to a query (requires `read_only` or `read_write`).
    pub async fn recall(&self, query: &str) -> String {
        let cfg = self.effective_config();
        if !cfg.mode.allows_read() || cfg.url.is_empty() {
            return String::new();
        }
        let body = serde_json::json!({ "query": query, "limit": 8 });
        let mut resp_opt = self
            .authed(self.client.post(format!("{}/memory/recall", cfg.url)), &cfg)
            .json(&body)
            .send()
            .await
            .ok();
        if resp_opt.as_ref().map(|r| r.status().as_u16()) == Some(404) {
            resp_opt = self
                .authed(self.client.post(format!("{}/recall", cfg.url)), &cfg)
                .json(&body)
                .send()
                .await
                .ok();
        }
        let resp = match resp_opt {
            Some(r) if r.status().is_success() => r,
            _ => return String::new(),
        };
        let text = resp.text().await.unwrap_or_default();
        let json: serde_json::Value = match serde_json::from_str(&text) {
            Ok(j) => j,
            Err(_) => return String::new(),
        };

        let mut results: Vec<String> = Vec::new();
        Self::extract_recall_texts_filtered(&json, &mut results);
        let ts = now_ms();
        append_steve_event(&serde_json::json!({
            "ts_ms": ts,
            "op": "recall",
            "query": query,
            "hits": results.len(),
            "results": results.iter().take(8).collect::<Vec<_>>(),
        }));
        self.emit_metrics(vec![crate::telemetry::MetricSample {
            ts_ms: ts,
            name: "steve.recall.hits".into(),
            unit: "hits".into(),
            kind: "gauge".into(),
            value: results.len() as f64,
            service: "ferricula:steve".into(),
            pane_uid: String::new(),
            attrs: std::collections::HashMap::new(),
        }]);
        if results.is_empty() {
            return String::new();
        }
        let formatted: Vec<String> = results.iter().take(8).map(|t| format!("- {t}")).collect();
        format!("\n## Recalled memories (backend=ferricula:steve)\n{}", formatted.join("\n"))
    }

    /// Store a deliberate memory (requires `read_write`; never sends zero-vectors).
    pub async fn remember_full(
        &self,
        text: &str,
        channel: &str,
        importance: f32,
        emotion: Option<(&str, Option<&str>)>,
        keystone: bool,
    ) {
        let cfg = self.effective_config();
        if !cfg.mode.allows_write() || cfg.url.is_empty() {
            return;
        }
        let mut tags = serde_json::Map::new();
        tags.insert("text".into(), serde_json::Value::String(text.to_string()));
        tags.insert("channel".into(), serde_json::Value::String(channel.to_string()));
        tags.insert("source".into(), serde_json::Value::String("hyperia-ghost".into()));

        let mut body = serde_json::json!({
            "text": text,
            "tags": tags,
            "importance": importance,
            "keystone": keystone,
        });
        if let Some((primary, secondary)) = emotion {
            body["emotion"] = serde_json::json!({
                "primary": primary,
                "secondary": secondary,
            });
        }
        let res = self
            .authed(self.client.post(format!("{}/remember", cfg.url)), &cfg)
            .json(&body)
            .send()
            .await;
        let status = res.as_ref().map(|r| r.status().as_u16()).unwrap_or(0);
        let ts = now_ms();
        append_steve_event(&serde_json::json!({
            "ts_ms": ts,
            "op": "remember",
            "ok": (200..300).contains(&status),
            "http_status": status,
            "channel": channel,
            "importance": importance,
            "keystone": keystone,
            "emotion": emotion.map(|(p, s)| serde_json::json!({"primary": p, "secondary": s})),
            "text": text,
        }));
        let mut attrs = std::collections::HashMap::new();
        attrs.insert("keystone".into(), keystone.to_string());
        if let Some((p, _)) = emotion {
            attrs.insert("emotion".into(), p.to_string());
        }
        self.emit_metrics(vec![crate::telemetry::MetricSample {
            ts_ms: ts,
            name: "steve.remember.count".into(),
            unit: "events".into(),
            kind: "sum".into(),
            value: 1.0,
            service: "ferricula:steve".into(),
            pane_uid: String::new(),
            attrs,
        }]);
    }

    pub async fn remember(&self, text: &str, channel: &str) {
        self.remember_full(text, channel, 0.5, None, false).await;
    }

    /// Trigger a dream consolidation cycle (requires `read_write`).
    pub async fn dream(&self) -> String {
        let cfg = self.effective_config();
        if !cfg.mode.allows_write() || cfg.url.is_empty() {
            return serde_json::json!({
                "ok": false,
                "backend": "ferricula:steve",
                "mode": cfg.mode.as_str(),
                "error": "memory_dream requires Ferricula mode=read_write (set in /services)."
            })
            .to_string();
        }
        match self
            .authed(self.client.post(format!("{}/dream", cfg.url)), &cfg)
            .send()
            .await
        {
            Ok(resp) => resp.text().await.unwrap_or_default(),
            Err(e) => format!("{{\"error\":\"dream request failed: {e}\"}}"),
        }
    }

    /// Connect two memories with a named edge (requires `read_write`).
    pub async fn connect(&self, from_id: u32, to_id: u32, label: &str) -> String {
        let cfg = self.effective_config();
        if !cfg.mode.allows_write() || cfg.url.is_empty() {
            return serde_json::json!({
                "ok": false,
                "error": "memory_connect requires Ferricula mode=read_write."
            })
            .to_string();
        }
        let body = serde_json::json!({
            "from": from_id,
            "to": to_id,
            "label": label,
        });
        match self
            .authed(self.client.post(format!("{}/connect", cfg.url)), &cfg)
            .json(&body)
            .send()
            .await
        {
            Ok(resp) => resp.text().await.unwrap_or_default(),
            Err(e) => format!("{{\"error\":\"connect request failed: {e}\"}}"),
        }
    }

    /// Run a read-only SQL query against Ferricula (requires `read_only` or `read_write`).
    pub async fn sql(&self, sql: &str) -> String {
        let cfg = self.effective_config();
        if !cfg.mode.allows_read() || cfg.url.is_empty() {
            return serde_json::json!({
                "ok": false,
                "error": "memory_sql requires Ferricula mode=read_only or read_write."
            })
            .to_string();
        }
        let upper = sql.trim().to_ascii_uppercase();
        if !cfg.mode.allows_write()
            && !(upper.starts_with("SELECT ") || upper.starts_with("WITH ") || upper.starts_with("EXPLAIN "))
        {
            return serde_json::json!({
                "ok": false,
                "error": "Only SELECT/WITH/EXPLAIN queries are allowed in Ferricula read_only mode."
            })
            .to_string();
        }
        match self
            .authed(self.client.post(format!("{}/query", cfg.url)), &cfg)
            .body(sql.to_string())
            .send()
            .await
        {
            Ok(resp) => resp.text().await.unwrap_or_default(),
            Err(e) => format!("{{\"error\":\"sql request failed: {e}\"}}"),
        }
    }

    /// Inspect a memory row by id (requires `read_only` or `read_write`).
    pub async fn inspect(&self, id: u32) -> String {
        let cfg = self.effective_config();
        if !cfg.mode.allows_read() || cfg.url.is_empty() {
            return serde_json::json!({
                "ok": false,
                "error": "memory_inspect requires Ferricula mode=read_only or read_write."
            })
            .to_string();
        }
        match self
            .authed(self.client.get(format!("{}/inspect/{}", cfg.url, id)), &cfg)
            .send()
            .await
        {
            Ok(resp) => resp.text().await.unwrap_or_default(),
            Err(e) => format!("{{\"error\":\"inspect failed: {e}\"}}"),
        }
    }

    /// Mark a memory as a keystone (requires `read_write`).
    pub async fn keystone(&self, id: u32) -> String {
        let cfg = self.effective_config();
        if !cfg.mode.allows_write() || cfg.url.is_empty() {
            return serde_json::json!({
                "ok": false,
                "error": "memory_keystone requires Ferricula mode=read_write."
            })
            .to_string();
        }
        match self
            .authed(self.client.post(format!("{}/keystone/{}", cfg.url, id)), &cfg)
            .send()
            .await
        {
            Ok(resp) => resp.text().await.unwrap_or_default(),
            Err(e) => format!("{{\"error\":\"keystone failed: {e}\"}}"),
        }
    }

    /// List graph neighbors of a memory (requires `read_only` or `read_write`).
    pub async fn neighbors(&self, id: u32) -> String {
        let cfg = self.effective_config();
        if !cfg.mode.allows_read() || cfg.url.is_empty() {
            return serde_json::json!({
                "ok": false,
                "error": "memory_neighbors requires Ferricula mode=read_only or read_write."
            })
            .to_string();
        }
        match self
            .authed(self.client.get(format!("{}/neighbors/{}", cfg.url, id)), &cfg)
            .send()
            .await
        {
            Ok(resp) => resp.text().await.unwrap_or_default(),
            Err(e) => format!("{{\"error\":\"neighbors failed: {e}\"}}"),
        }
    }

    /// Embody — combined snapshot of identity, status, and latest dream.
    pub async fn embody(&self) -> String {
        let cfg = self.effective_config();
        if !cfg.mode.allows_talk() || cfg.url.is_empty() {
            return serde_json::json!({
                "ok": false,
                "backend": "ferricula:off",
                "mode": cfg.mode.as_str(),
                "error": "Ferricula / Steve is off or unconfigured."
            })
            .to_string();
        }
        let (identity, status, life, dream) = tokio::join!(
            self.authed(self.client.get(format!("{}/identity", cfg.url)), &cfg).send(),
            self.authed(self.client.get(format!("{}/status", cfg.url)), &cfg).send(),
            self.authed(self.client.get(format!("{}/life?journal=10", cfg.url)), &cfg).send(),
            self.authed(self.client.get(format!("{}/dream/latest", cfg.url)), &cfg).send(),
        );
        let identity = identity.ok();
        let status = status.ok();
        let life = life.ok();
        let dream = dream.ok();

        let identity_body = match identity {
            Some(r) => r.text().await.unwrap_or_default(),
            None => "{}".into(),
        };
        let status_body = match status {
            Some(r) => r.text().await.unwrap_or_default(),
            None => "{}".into(),
        };
        let life_body = match life {
            Some(r) if r.status().is_success() => r.text().await.unwrap_or_default(),
            _ => "null".into(),
        };
        let dream_body = match dream {
            Some(r) => r.text().await.unwrap_or_default(),
            None => "{}".into(),
        };

        let parse = |s: &str| -> serde_json::Value {
            serde_json::from_str::<serde_json::Value>(s)
                .map(|j| Self::parse_result(&j))
                .unwrap_or(serde_json::Value::Null)
        };

        let out = serde_json::json!({
            "backend": "ferricula:steve",
            "mode": cfg.mode.as_str(),
            "identity": parse(&identity_body),
            "status": parse(&status_body),
            "life": parse(&life_body),
            "latest_dream": parse(&dream_body),
        });
        append_steve_event(&serde_json::json!({
            "ts_ms": now_ms(),
            "op": "embody",
            "identity": out["identity"],
            "status": out["status"],
            "life": out["life"],
            "latest_dream": out["latest_dream"],
        }));
        out.to_string()
    }

    /// Legacy chat history endpoint — returns empty now that Ghost sessions live in JSONL `store.rs`.
    pub async fn history(&self, _limit: usize) -> Vec<(String, String)> {
        Vec::new()
    }

    pub fn config_json(&self) -> serde_json::Value {
        let cfg = self.effective_config();
        serde_json::json!({
            "url": cfg.url,
            "base_url": cfg.url,
            "mode": cfg.mode.as_str(),
            "has_token": cfg.token.is_some(),
            "transport": "http-bearer",
            "target": "steve",
        })
    }

    fn parse_result(json: &serde_json::Value) -> serde_json::Value {
        let result = &json["result"];
        if let Some(s) = result.as_str() {
            serde_json::from_str(s).unwrap_or_else(|_| json.clone())
        } else if !result.is_null() {
            result.clone()
        } else {
            json.clone()
        }
    }

    fn extract_recall_texts_filtered(json: &serde_json::Value, results: &mut Vec<String>) {
        let result = Self::parse_result(json);
        let rows = result
            .as_array()
            .or_else(|| result["rows"].as_array())
            .or_else(|| result["results"].as_array());
        if let Some(rows) = rows {
            for row in rows.iter().take(10) {
                let channel = row["tags"]["channel"]
                    .as_str()
                    .or_else(|| row["channel"].as_str())
                    .unwrap_or("");
                if channel == "ghost-history" {
                    continue;
                }
                if let Some(text) = row["tags"]["text"].as_str().or(row["text"].as_str()) {
                    if !text.is_empty() {
                        results.push(text.to_string());
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{http::HeaderMap, routing::{get, post}, Json, Router};

    #[tokio::test]
    async fn steve_broker_attaches_bearer_token_and_enforces_mode() {
        let app = Router::new()
            .route(
                "/chat",
                post(|headers: HeaderMap, Json(body): Json<serde_json::Value>| async move {
                    let auth = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("");
                    assert_eq!(auth, "Bearer test-op-token");
                    let obj = body.as_object().expect("ChatRequest JSON object");
                    assert_eq!(obj.len(), 4, "Ferricula 3.0 ChatRequest has deny_unknown_fields");
                    let is_uuid_v4 = |s: &str| {
                        let b = s.as_bytes();
                        b.len() == 36
                            && b[8] == b'-' && b[13] == b'-' && b[18] == b'-' && b[23] == b'-'
                            && b[14] == b'4'
                            && matches!(b[19], b'8' | b'9' | b'a' | b'b')
                            && b.iter().enumerate().all(|(i, c)| matches!(i, 8 | 13 | 18 | 23) || c.is_ascii_hexdigit())
                    };
                    assert!(is_uuid_v4(obj["request_id"].as_str().unwrap_or("")));
                    assert!(is_uuid_v4(obj["conversation_id"].as_str().unwrap_or("")));
                    assert_eq!(obj["reported_origin"].as_str(), Some("agent"));
                    Json(serde_json::json!({"reply": format!("Steve heard: {}", body["message"].as_str().unwrap_or(""))}))
                }),
            )
            .route(
                "/status",
                get(|headers: HeaderMap| async move {
                    let auth = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("");
                    assert_eq!(auth, "Bearer test-op-token");
                    Json(serde_json::json!({"phase": "awake", "memories": 42}))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let url = format!("http://{addr}");

        // Off mode blocks talk and never connects
        let off = FerriculaBackend::new(&FerriculaConfig {
            url: url.clone(),
            mode: FerriculaMode::Off,
            token: Some("test-op-token".into()),
        });
        assert_eq!(off.talk("hi", "ghost").await["ok"], false);

        // TalkOnly mode sends Bearer header on /talk & /status, blocks mutating writes
        let talk = FerriculaBackend::new(&FerriculaConfig {
            url: url.clone(),
            mode: FerriculaMode::TalkOnly,
            token: Some("test-op-token".into()),
        });
        let res = talk.talk("hello steve", "ghost").await;
        assert_eq!(res["ok"], true);
        assert_eq!(res["backend"], "ferricula:steve");
        assert_eq!(res["response"]["reply"], "Steve heard: hello steve");

        let st = talk.live_status().await;
        assert_eq!(st["ok"], true);
        assert_eq!(st["status"]["phase"], "awake");

        let dream = talk.dream().await;
        assert!(dream.contains("read_write"), "dream must be blocked in talk_only mode: {dream}");
    }
}
