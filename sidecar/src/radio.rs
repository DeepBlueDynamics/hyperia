//! Radio call signs for agent panes.
//!
//! Each agent pane that hertz-radio may message gets a random two-word NATO
//! call sign. While the radio is running and was just used, the signs show as
//! gold badges on those panes. hertz routes a call by sign, and delivering on
//! a sign rotates it: a sign heard over the air (or replayed) never works twice.
//! A pane otherwise keeps its sign while the grant lasts — brief not-an-agent
//! blips don't churn it. Signs are only ever given to the human (badges and
//! the local-only Control Deck) and to hertz-radio.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::json;

use crate::bridge::Bridge;
use crate::AppState;

// No Quebec: both recognizers mishear it ("Tibet Gulf", "Cubac Golf", "Too big, Mike").
const WORDS: [&str; 25] = [
    "Alpha", "Bravo", "Charlie", "Delta", "Echo", "Foxtrot", "Golf", "Hotel", "India", "Juliet", "Kilo", "Lima",
    "Mike", "November", "Oscar", "Papa", "Romeo", "Sierra", "Tango", "Uniform", "Victor", "Whiskey",
    "X-ray", "Yankee", "Zulu",
];
/// Badges stay up this long after the last transmission heard.
const SHOW_FOR: Duration = Duration::from_secs(5 * 60);
/// Retired signs not handed out again for a while.
const RECENT: usize = 120;
/// A sign survives this long a stretch of the pane not looking like an agent
/// (running a tool flips the foreground to bash/pwsh and back).
const SIGN_GRACE: Duration = Duration::from_secs(120);

#[derive(Default)]
struct RadioState {
    running: bool,
    heard_at: Option<Instant>,
    /// pane uid → call sign
    signs: HashMap<String, String>,
    /// When each pane last looked like an agent; anchors the sign grace clock.
    last_agent: HashMap<String, Instant>,
    recent: VecDeque<String>,
    /// Last rotation (pane, unix ms) so the badge can flash.
    rotated: Option<(String, u64)>,
    last_push: String,
}

static STATE: Mutex<Option<RadioState>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut RadioState) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(RadioState::default))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn config() -> serde_json::Value {
    crate::util::read_shared_config()
        .unwrap_or_default()["config"]["radio"]
        .clone()
}

/// The agent allowed to read and use signs (config.radio.agent).
fn radio_agent() -> String {
    config()["agent"].as_str().unwrap_or("hertz-radio").to_string()
}

/// hertz daemon base URL; "off" disables the radio features.
fn hertz_url() -> Option<String> {
    let u = std::env::var("HYPERIA_HERTZ_URL")
        .ok()
        .or_else(|| config()["hertz_url"].as_str().map(str::to_string))
        .unwrap_or_else(|| "http://127.0.0.1:9080".into());
    let u = u.trim().trim_end_matches('/').to_string();
    (!u.is_empty() && !matches!(u.to_ascii_lowercase().as_str(), "off" | "none" | "disabled")).then_some(u)
}

/// Unbiased index into WORDS from the OS CSPRNG.
fn pick() -> usize {
    let n = WORDS.len();
    loop {
        let mut b = [0u8; 1];
        if getrandom::getrandom(&mut b).is_err() {
            continue;
        }
        if (b[0] as usize) < 256 / n * n {
            return b[0] as usize % n;
        }
    }
}

fn new_sign(taken: &HashSet<String>, recent: &VecDeque<String>) -> String {
    for _ in 0..2000 {
        let (a, b) = (pick(), pick());
        if a == b {
            continue;
        }
        let s = format!("{} {}", WORDS[a], WORDS[b]);
        let k = normalize(&s);
        if !taken.contains(&k) && !recent.iter().any(|r| normalize(r) == k) {
            return s;
        }
    }
    format!("{} {}", WORDS[pick()], WORDS[pick()])
}

/// Case/punctuation-insensitive form: "x-ray tango" == "Xray, Tango".
pub fn normalize(s: &str) -> String {
    s.split(|c: char| c.is_whitespace() || c == ',' || c == '.')
        .filter(|w| !w.is_empty())
        .map(|w| w.chars().filter(|c| c.is_ascii_alphabetic()).collect::<String>().to_ascii_lowercase())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn visible(s: &RadioState) -> bool {
    s.running && s.heard_at.is_some_and(|t| t.elapsed() < SHOW_FOR)
}

/// Push the badge state to the renderer when it changed (or `force`).
async fn push(bridge: &Bridge, force: bool) {
    let msg = with(|s| {
        let body = json!({
            "type": "RadioCallsigns",
            "running": s.running,
            "visible": visible(s),
            "signs": s.signs,
            "rotated": s.rotated.as_ref().map(|(p, t)| json!({"pane": p, "at": t})),
        });
        let key = body.to_string();
        if !force && key == s.last_push {
            return None;
        }
        s.last_push = key;
        Some(body)
    });
    if let Some(m) = msg {
        let _ = bridge.notify(m).await;
    }
}

/// The pane's current call sign, while the radio runs (for the spoken sign-off).
pub fn sign_for(pane: &str) -> Option<String> {
    with(|s| s.running.then(|| s.signs.get(pane).cloned()).flatten())
}

/// For the deck's health panel: is hertz up, how many signs, when last heard.
pub fn summary() -> serde_json::Value {
    with(|s| json!({"running": s.running, "signs": s.signs.len(), "heard_s_ago": s.heard_at.map(|t| t.elapsed().as_secs())}))
}

/// GET /api/radio/badges — local-only, for the Control Deck: each pane's sign,
/// shown like the pane badges. Signs only let hertz-radio route a call.
pub async fn get_badges(axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>) -> Response {
    if let Some(r) = crate::radio_log::local_only(&peer) {
        return r;
    }
    let body = with(|s| json!({"running": s.running, "visible": visible(s), "signs": s.signs}));
    Json(body).into_response()
}

/// Keep an existing sign? A gone grant (or a pane with no live session, which
/// refresh never offers as grant_ok) drops it at once; a pane that merely
/// stopped looking like an agent keeps it for SIGN_GRACE since it last was one.
fn keep_sign(grant_ok: bool, agent_now: bool, last_agent: Option<Instant>, now: Instant) -> bool {
    if !grant_ok {
        return false;
    }
    agent_now || last_agent.is_some_and(|t| now.duration_since(t) <= SIGN_GRACE)
}

/// Keep/drop existing signs, then hand first signs to newly eligible panes.
/// Takes only the gathered snapshot, so tests need no Bridge.
fn apply_refresh(s: &mut RadioState, grant_ok: &HashSet<String>, agent_now: &HashSet<String>, now: Instant) {
    s.signs.retain(|uid, _| keep_sign(grant_ok.contains(uid), agent_now.contains(uid), s.last_agent.get(uid).copied(), now));
    for uid in agent_now {
        s.last_agent.insert(uid.clone(), now);
    }
    let mut taken: HashSet<String> = s.signs.values().map(|v| normalize(v)).collect();
    for uid in agent_now.iter().filter(|u| grant_ok.contains(*u)) {
        if !s.signs.contains_key(uid) {
            let sign = new_sign(&taken, &s.recent);
            taken.insert(normalize(&sign));
            s.signs.insert(uid.clone(), sign);
        }
    }
    // Prune after assigning, so a first sign also keeps its grace anchor.
    s.last_agent.retain(|uid, _| s.signs.contains_key(uid));
}

/// Keep signs on the panes hertz-radio may message, surviving brief
/// not-an-agent blips (see keep_sign); grant checks only cover live sessions,
/// so a dead session drops its sign as a side effect.
async fn refresh(bridge: &Bridge) {
    let uids: Vec<String> = bridge
        .sessions()
        .await
        .iter()
        .filter(|(_, i)| i.name != "web")
        .map(|(u, _)| u.clone())
        .collect();
    let requester = format!("agent:{}", radio_agent());
    let mut grant_ok = HashSet::new();
    let mut agent_now = HashSet::new();
    for uid in &uids {
        if !bridge.perms().has_message_grant(&requester, &format!("pane:{uid}")).await {
            continue;
        }
        grant_ok.insert(uid.clone());
        if bridge.is_agent_pane(&uid).await {
            agent_now.insert(uid.clone());
        }
    }
    let now = Instant::now();
    with(|s| apply_refresh(s, &grant_ok, &agent_now, now));
}

/// Watch hertz's event stream: connected = running; a transcription = heard.
async fn watch_hertz(bridge: Bridge) {
    let client = reqwest::Client::builder().connect_timeout(Duration::from_secs(3)).build().unwrap_or_default();
    loop {
        let Some(base) = hertz_url() else {
            with(|s| s.running = false);
            push(&bridge, false).await;
            tokio::time::sleep(Duration::from_secs(30)).await;
            continue;
        };
        let mut rb = client.get(format!("{base}/events")).header("accept", "text/event-stream");
        if let Some(t) = config()["hertz_token"].as_str() {
            rb = rb.bearer_auth(t);
        }
        if let Ok(resp) = rb.send().await {
            if resp.status().is_success() {
                with(|s| s.running = true);
                push(&bridge, false).await;
                use futures::StreamExt;
                let mut stream = resp.bytes_stream();
                let mut buf = String::new();
                while let Some(Ok(chunk)) = stream.next().await {
                    buf.push_str(&String::from_utf8_lossy(&chunk));
                    while let Some(i) = buf.find('\n') {
                        let line = buf[..i].trim().to_string();
                        buf.drain(..=i);
                        if line == "event: transcription" {
                            with(|s| s.heard_at = Some(Instant::now()));
                            refresh(&bridge).await;
                            push(&bridge, false).await;
                        }
                    }
                    if buf.len() > 1 << 20 {
                        buf.clear();
                    }
                }
            }
        }
        with(|s| s.running = false);
        push(&bridge, false).await;
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

pub fn spawn(bridge: Bridge) {
    tokio::spawn(watch_hertz(bridge.clone()));
    tokio::spawn(async move {
        let mut n = 0u32;
        loop {
            refresh(&bridge).await;
            // Re-send now and then so a reloaded renderer catches up.
            push(&bridge, n % 10 == 0).await;
            n = n.wrapping_add(1);
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    });
}

#[derive(Debug, PartialEq, Eq)]
pub enum ConsumeError {
    NotFound,
    PaneMismatch { expected: String, actual: String },
}

/// Spend a heard sign: returns (pane, the sign as issued, the fresh rotated sign).
pub fn consume(sign: &str) -> Option<(String, String, String)> {
    consume_checked(sign, None).ok()
}

/// Read-only check matching `consume_checked` without mutating or rotating signs.
pub fn peek_checked(sign: &str, expected_pane_id: Option<&str>) -> Result<String, ConsumeError> {
    let want = normalize(sign);
    if want.split(' ').count() != 2 {
        return Err(ConsumeError::NotFound);
    }
    let expected = expected_pane_id.map(str::trim).filter(|s| !s.is_empty());
    with(|s| {
        let uid = s
            .signs
            .iter()
            .find(|(_, v)| normalize(v) == want)
            .map(|(u, _)| u.clone())
            .ok_or(ConsumeError::NotFound)?;
        if let Some(exp) = expected {
            if uid != exp {
                return Err(ConsumeError::PaneMismatch { expected: exp.to_string(), actual: uid });
            }
        }
        Ok(uid)
    })
}

/// Atomically verify optional `expected_pane_id`, then consume and rotate the heard sign.
/// On mismatch, returns `Err(ConsumeError::PaneMismatch)` without consuming or rotating.
pub fn consume_checked(sign: &str, expected_pane_id: Option<&str>) -> Result<(String, String, String), ConsumeError> {
    let want = normalize(sign);
    if want.split(' ').count() != 2 {
        return Err(ConsumeError::NotFound);
    }
    let expected = expected_pane_id.map(str::trim).filter(|s| !s.is_empty());
    with(|s| {
        let uid = s
            .signs
            .iter()
            .find(|(_, v)| normalize(v) == want)
            .map(|(u, _)| u.clone())
            .ok_or(ConsumeError::NotFound)?;
        if let Some(exp) = expected {
            if uid != exp {
                return Err(ConsumeError::PaneMismatch { expected: exp.to_string(), actual: uid });
            }
        }
        let old = s.signs.remove(&uid).ok_or(ConsumeError::NotFound)?;
        s.recent.push_back(old.clone());
        while s.recent.len() > RECENT {
            s.recent.pop_front();
        }
        let taken: HashSet<String> = s.signs.values().map(|v| normalize(v)).collect();
        let fresh = new_sign(&taken, &s.recent);
        s.signs.insert(uid.clone(), fresh.clone());
        s.rotated = Some((uid.clone(), now_ms()));
        s.heard_at = Some(Instant::now());
        Ok((uid, old, fresh))
    })
}

/// Signs rotate after every call, so by the time a queued call is read the pane
/// holds a different one. Say up front that the heard sign was this pane's.
pub fn addressed_body(sign: &str, body: &str) -> String {
    format!(
        "[radio] You were called as \u{201c}{sign}\u{201d}, this pane's call sign at the time of the call. \
         Signs are single-use, so the next call will use a different one. This call is for you.\n\n{body}"
    )
}

/// The caller is hertz-radio (or a session it owns).
async fn is_radio_agent(state: &AppState, headers: &HeaderMap) -> bool {
    let token = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().trim_start_matches("Bearer ").trim_start_matches("bearer ").trim().to_string());
    let id = state.bridge.resolve_caller(token.as_deref()).await;
    let crate::identity::CallerIdentity::Agent { name, .. } = &id else { return false };
    let agent = radio_agent();
    if *name == agent {
        return true;
    }
    state.bridge.identity().sessions.by_name(name).filter(|s| !s.parent_is_pane).is_some_and(|s| s.parent == agent)
}

/// GET /api/radio/callsigns — hertz-radio only: the live signs plus a `paneId -> callsign`
/// map (no display names) so Hertz can enforce its user-checked pane allowlist.
pub async fn get_callsigns(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_radio_agent(&state, &headers).await {
        return (StatusCode::FORBIDDEN, Json(json!({"ok": false, "error": "only the radio agent can read call signs"}))).into_response();
    }
    refresh(&state.bridge).await;
    let (running, signs, panes) = with(|s| (s.running, s.signs.values().cloned().collect::<Vec<_>>(), s.signs.clone()));
    Json(json!({"ok": true, "running": running, "callsigns": signs, "panes": panes})).into_response()
}

#[derive(Deserialize)]
pub struct DeliverReq {
    callsign: String,
    #[serde(default)]
    subject: String,
    body: String,
    #[serde(default)]
    expected_pane_id: Option<String>,
    #[serde(default)]
    idempotency_key: Option<String>,
}

/// POST /api/radio/deliver {callsign, subject, body, expected_pane_id?, idempotency_key?} —
/// hertz-radio only. When `expected_pane_id` is supplied, atomically rejects a mismatched pane
/// with 409 Conflict before sending or rotating. Otherwise mails the pane holding that sign
/// (normal consent rules apply), rotates the sign, and returns the retained operation payload
/// enriched with `callsign`, `next_callsign`, and `pane`.
pub async fn deliver(State(state): State<AppState>, headers: HeaderMap, Json(req): Json<DeliverReq>) -> Response {
    if !is_radio_agent(&state, &headers).await {
        return (StatusCode::FORBIDDEN, Json(json!({"ok": false, "error": "only the radio agent can deliver by call sign"}))).into_response();
    }
    // Refuse radio mail to a non-agent shell/SSH pane BEFORE consuming or
    // rotating its call sign so hertz can fall back instead of dropping mail
    // into a shell where nothing can read it (bug-log #17).
    if let Ok(candidate_pane) = peek_checked(&req.callsign, req.expected_pane_id.as_deref()) {
        let (deliverable, summary) = crate::messaging::pane_mail_deliverability(&state.bridge, &candidate_pane).await;
        if !deliverable {
            let pane_name = state.bridge.pane_display_name(&candidate_pane).await.unwrap_or_else(|| candidate_pane.clone());
            return (
                StatusCode::CONFLICT,
                Json(json!({
                    "ok": false,
                    "code": "non_agent_pane",
                    "error": format!("Pane '{pane_name}' ({}) is not running an agent ({summary}) and has no bound agent; radio mail refused so it is not lost.", &candidate_pane[..candidate_pane.len().min(8)]),
                    "pane": candidate_pane,
                    "pane_name": pane_name,
                    "recipient_class": summary,
                })),
            )
                .into_response();
        }
    }
    let (pane, sign, next_sign) = match consume_checked(&req.callsign, req.expected_pane_id.as_deref()) {
        Ok(hit) => hit,
        Err(ConsumeError::NotFound) => {
            return (StatusCode::NOT_FOUND, Json(json!({"ok": false, "error": "no pane holds that call sign (it may have rotated)"}))).into_response();
        }
        Err(ConsumeError::PaneMismatch { expected, actual }) => {
            return (
                StatusCode::CONFLICT,
                Json(json!({
                    "ok": false,
                    "code": "pane_mismatch",
                    "error": "call sign does not belong to expected_pane_id (sign was not consumed or rotated)",
                    "expected_pane_id": expected,
                    "actual_pane_id": actual,
                })),
            )
                .into_response();
        }
    };
    push(&state.bridge, false).await;
    let send = crate::messaging::SendRequest {
        window: None,
        tab: None,
        pane: Some(pane.clone()),
        to_label: None,
        subject: req.subject,
        body: addressed_body(&sign, &req.body),
        idempotency_key: req.idempotency_key,
    };
    match crate::delivery_service::send_mail(State(state), headers, Json(send)).await {
        Ok((status, Json(mut body))) => {
            if let Some(obj) = body.as_object_mut() {
                obj.insert("callsign".into(), json!(sign));
                obj.insert("next_callsign".into(), json!(next_sign));
                obj.insert("pane".into(), json!(pane));
            }
            (status, Json(body)).into_response()
        }
        Err(err) => err.into_response(),
    }
}

// ---------------------------------------------------------------------------
// Off-host Hertz-on-Pi provisioning (Batch 6) — local-only Control Deck API
// ---------------------------------------------------------------------------

/// Best-effort primary non-loopback LAN IPv4 address using an unconnected UDP
/// route lookup (no packets leave the host).
fn detect_primary_lan_ipv4() -> Option<String> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("1.1.1.1:80").ok()?;
    let ip = sock.local_addr().ok()?.ip();
    if !ip.is_loopback() && !ip.is_unspecified() {
        Some(ip.to_string())
    } else {
        None
    }
}

pub(crate) fn validate_hertz_url(raw: &str) -> Result<String, &'static str> {
    let s = raw.trim().trim_end_matches('/');
    if s.is_empty() || matches!(s.to_ascii_lowercase().as_str(), "off" | "none" | "disabled") {
        return Ok(s.to_string());
    }
    if s.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("hertz_url must not contain spaces or control characters");
    }
    if !s.starts_with("http://") && !s.starts_with("https://") {
        return Err("hertz_url must start with http:// or https:// (or be 'off')");
    }
    Ok(s.to_string())
}

pub(crate) fn validate_bind_ip(raw: &str) -> Result<Option<String>, &'static str> {
    let s = raw.trim();
    if s.is_empty() {
        return Ok(None);
    }
    s.parse::<std::net::IpAddr>()
        .map(|ip| Some(ip.to_string()))
        .map_err(|_| "bind must be a valid IP address (e.g. 127.0.0.1, 0.0.0.0, or your LAN/Tailscale IP)")
}

pub(crate) fn build_pi_env_snippet(agent: &str, token: &str, host: &str, port: u16) -> String {
    format!(
        "# Hyperia radio-scoped credentials for Hertz on Raspberry Pi\n\
         # Agent: {agent} (scope: radio — callsigns, deliver, tts, mail, status, whoami only)\n\
         HYPERIA_URL=http://{host}:{port}\n\
         HYPERIA_AGENT_TOKEN={token}\n"
    )
}

fn active_bind_and_port() -> (String, u16, bool) {
    match crate::active_listen_addr() {
        Some((ip, port)) => (ip.to_string(), port, ip.is_loopback()),
        None => ("127.0.0.1".into(), 9800, true),
    }
}

/// GET /api/radio/setup — local-only: Hertz-on-Pi readiness, active bind IP,
/// and token metadata (NEVER returns the raw bearer token on GET).
pub async fn get_setup(
    State(state): State<AppState>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>,
) -> Response {
    if let Some(r) = crate::radio_log::local_only(&peer) {
        return r;
    }
    let agent = radio_agent();
    let rec = state
        .bridge
        .identity()
        .list()
        .await
        .into_iter()
        .find(|a| a.name == agent);
    let (bind_active, port, active_is_loopback) = active_bind_and_port();
    let bind_env = std::env::var("HYPERIA_BIND").ok().filter(|s| !s.trim().is_empty());
    let bind_configured = bind_env
        .clone()
        .or_else(crate::config_bind_ip)
        .unwrap_or_default();
    let needs_restart = !bind_configured.is_empty() && bind_configured != bind_active;
    let lan_ip = detect_primary_lan_ipv4();
    let cfg = config();
    let hertz_url_env = std::env::var("HYPERIA_HERTZ_URL").ok().filter(|s| !s.trim().is_empty());
    let hertz_url_val = hertz_url_env
        .clone()
        .or_else(|| cfg["hertz_url"].as_str().map(str::to_string))
        .unwrap_or_else(|| "http://127.0.0.1:9080".into());
    let has_hertz_token = cfg["hertz_token"]
        .as_str()
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);

    Json(json!({
        "ok": true,
        "agent": agent,
        "has_token": rec.is_some(),
        "token_scope": rec.as_ref().map(|r| r.scope.as_str()),
        "token_created_ms": rec.as_ref().map(|r| r.created_ms),
        "hertz_url": hertz_url_val,
        "hertz_url_env_override": hertz_url_env.is_some(),
        "has_hertz_token": has_hertz_token,
        "bind_active": bind_active,
        "bind_active_is_loopback": active_is_loopback,
        "bind_configured": bind_configured,
        "bind_env_override": bind_env.is_some(),
        "port": port,
        "lan_ip": lan_ip,
        "remote_auth_gate": true,
        "needs_restart": needs_restart,
        "radio": summary(),
    }))
    .into_response()
}

#[derive(Deserialize, Default)]
pub struct SetupTokenReq {
    #[serde(default)]
    rotate: bool,
    #[serde(default)]
    host_hint: Option<String>,
}

/// POST /api/radio/setup/token — local-only: mint or rotate a least-privilege
/// `TokenScope::Radio` token for `hertz-radio` and return a copy-paste `.env`
/// snippet + SSH tunnel fallback for the Raspberry Pi.
pub async fn post_setup_token(
    State(state): State<AppState>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>,
    Json(req): Json<SetupTokenReq>,
) -> Response {
    if let Some(r) = crate::radio_log::local_only(&peer) {
        return r;
    }
    let agent = radio_agent();
    let rec = match state
        .bridge
        .identity()
        .register_scoped(
            &agent,
            true,
            Some(true),
            req.rotate,
            Some(crate::identity::TokenScope::Radio),
        )
        .await
    {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"ok": false, "error": e})),
            )
                .into_response();
        }
    };
    let (bind_active, port, active_is_loopback) = active_bind_and_port();
    let lan_ip = detect_primary_lan_ipv4();
    let explicit_host = req
        .host_hint
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.chars().any(|c| c.is_whitespace() || c.is_control()))
        .map(str::to_string);
    let host = explicit_host
        .or_else(|| {
            if !active_is_loopback && bind_active != "0.0.0.0" && bind_active != "::" {
                Some(bind_active.clone())
            } else {
                None
            }
        })
        .or(lan_ip.clone())
        .unwrap_or_else(|| "127.0.0.1".into());
    let env_snippet = build_pi_env_snippet(&rec.name, &rec.token, &host, port);
    let ssh_host = lan_ip.unwrap_or_else(|| host.clone());
    let ssh_tunnel_cmd = format!(
        "ssh -N -L {port}:127.0.0.1:{port} <windows-user>@{ssh_host}"
    );
    let bind_configured = std::env::var("HYPERIA_BIND")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(crate::config_bind_ip)
        .unwrap_or_default();
    let needs_restart = !bind_configured.is_empty() && bind_configured != bind_active;

    Json(json!({
        "ok": true,
        "agent": rec.name,
        "token": rec.token,
        "scope": rec.scope.as_str(),
        "created_ms": rec.created_ms,
        "rotated": req.rotate,
        "hyperia_url": format!("http://{host}:{port}"),
        "env_snippet": env_snippet,
        "ssh_tunnel_cmd": ssh_tunnel_cmd,
        "bind_active": bind_active,
        "bind_active_is_loopback": active_is_loopback,
        "needs_restart": needs_restart,
    }))
    .into_response()
}

#[derive(Deserialize, Default)]
pub struct SetupConfigReq {
    #[serde(default)]
    hertz_url: Option<String>,
    #[serde(default)]
    hertz_token: Option<String>,
    #[serde(default)]
    clear_hertz_token: bool,
    #[serde(default)]
    bind: Option<String>,
}

/// POST /api/radio/setup/config — local-only: save `config.radio.hertz_url`,
/// `config.radio.hertz_token`, and `config.sidecar.bind` atomically to `hyperia.json`.
pub async fn post_setup_config(
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>,
    Json(req): Json<SetupConfigReq>,
) -> Response {
    if let Some(r) = crate::radio_log::local_only(&peer) {
        return r;
    }
    let validated_url = match req.hertz_url.as_deref() {
        Some(raw) => match validate_hertz_url(raw) {
            Ok(v) => Some(v),
            Err(e) => return (StatusCode::BAD_REQUEST, Json(json!({"ok": false, "error": e}))).into_response(),
        },
        None => None,
    };
    let validated_bind = match req.bind.as_deref() {
        Some(raw) => match validate_bind_ip(raw) {
            Ok(v) => Some(v),
            Err(e) => return (StatusCode::BAD_REQUEST, Json(json!({"ok": false, "error": e}))).into_response(),
        },
        None => None,
    };

    let mut doc = crate::util::read_shared_config().unwrap_or_else(|_| json!({"config": {}}));
    if !doc.is_object() {
        doc = json!({"config": {}});
    }
    if !doc["config"].is_object() {
        doc["config"] = json!({});
    }
    if validated_url.is_some() || req.hertz_token.is_some() || req.clear_hertz_token {
        if !doc["config"]["radio"].is_object() {
            doc["config"]["radio"] = json!({});
        }
        if let Some(ref url) = validated_url {
            if url.is_empty() {
                if let Some(obj) = doc["config"]["radio"].as_object_mut() {
                    obj.remove("hertz_url");
                }
            } else {
                doc["config"]["radio"]["hertz_url"] = json!(url);
            }
        }
        if req.clear_hertz_token {
            if let Some(obj) = doc["config"]["radio"].as_object_mut() {
                obj.remove("hertz_token");
            }
        } else if let Some(ref tok) = req.hertz_token {
            let trimmed = tok.trim();
            if !trimmed.is_empty() {
                doc["config"]["radio"]["hertz_token"] = json!(trimmed);
            }
        }
    }
    if let Some(ref bind_opt) = validated_bind {
        if !doc["config"]["sidecar"].is_object() {
            doc["config"]["sidecar"] = json!({});
        }
        match bind_opt {
            Some(ip) => {
                doc["config"]["sidecar"]["bind"] = json!(ip);
            }
            None => {
                if let Some(obj) = doc["config"]["sidecar"].as_object_mut() {
                    obj.remove("bind");
                }
            }
        }
    }

    if let Err(e) = crate::util::write_shared_config_atomic(&doc) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"ok": false, "error": format!("failed to save hyperia.json: {e}")})),
        )
            .into_response();
    }

    let (bind_active, _port, _) = active_bind_and_port();
    let bind_configured = doc["config"]["sidecar"]["bind"]
        .as_str()
        .unwrap_or("")
        .to_string();
    let needs_restart = !bind_configured.is_empty() && bind_configured != bind_active;
    let has_hertz_token = doc["config"]["radio"]["hertz_token"]
        .as_str()
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);

    Json(json!({
        "ok": true,
        "hertz_url": doc["config"]["radio"]["hertz_url"].as_str().unwrap_or(""),
        "has_hertz_token": has_hertz_token,
        "bind_configured": bind_configured,
        "bind_active": bind_active,
        "needs_restart": needs_restart,
    }))
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delivered_mail_names_the_sign_it_was_called_by() {
        let body = addressed_body("Golf India", "Golf India, do you copy?");
        assert!(body.starts_with("[radio] You were called as \u{201c}Golf India\u{201d}, this pane's call sign"));
        assert!(body.ends_with("\n\nGolf India, do you copy?"));
    }

    #[test]
    fn new_signs_never_use_quebec() {
        let taken = HashSet::new();
        for _ in 0..500 {
            assert!(!new_sign(&taken, &VecDeque::new()).contains("Quebec"));
        }
    }

    static STATE_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn signs_normalize_and_rotate_once() {
        let _guard = STATE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(normalize("X-ray, Tango."), "xray tango");
        assert_eq!(normalize("xray tango"), normalize("X-ray Tango"));
        with(|s| {
            s.signs.clear();
            s.signs.insert("pane-a".into(), "Bravo Tango".into());
        });
        let (pane, old, next_sign) = consume("bravo tango").expect("sign consumed");
        assert_eq!(pane, "pane-a");
        assert_eq!(old, "Bravo Tango");
        // The heard sign is spent; the pane has a new one matching next_sign.
        assert!(consume("Bravo Tango").is_none());
        let fresh = with(|s| s.signs.get("pane-a").cloned()).unwrap();
        assert_eq!(next_sign, fresh);
        assert_ne!(normalize(&fresh), "bravo tango");
        assert_eq!(fresh.split(' ').count(), 2);
        assert!(consume("Bravo").is_none());
    }

    #[test]
    fn expected_pane_id_mismatch_does_not_consume_or_rotate() {
        let _guard = STATE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        with(|s| {
            s.signs.clear();
            s.signs.insert("pane-a".into(), "Delta Echo".into());
        });
        assert_eq!(
            consume_checked("Delta Echo", Some("pane-b")),
            Err(ConsumeError::PaneMismatch { expected: "pane-b".into(), actual: "pane-a".into() })
        );
        // Sign must remain intact on pane-a after rejected delivery.
        assert_eq!(with(|s| s.signs.get("pane-a").cloned()), Some("Delta Echo".into()));
        // Matching expected_pane_id succeeds and rotates.
        let (pane, old, next_sign) = consume_checked("Delta Echo", Some("pane-a")).expect("matching pane succeeds");
        assert_eq!(pane, "pane-a");
        assert_eq!(old, "Delta Echo");
        assert_ne!(normalize(&next_sign), "delta echo");
        assert_eq!(with(|s| s.signs.get("pane-a").cloned()), Some(next_sign));
    }
    #[test]
    fn new_signs_avoid_taken_and_recent() {
        let mut taken = HashSet::new();
        let recent = VecDeque::new();
        for _ in 0..300 {
            let s = new_sign(&taken, &recent);
            assert!(taken.insert(normalize(&s)), "duplicate sign {s}");
        }
    }

    fn ids(v: &[&str]) -> HashSet<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn blip_under_grace_keeps_sign() {
        let mut s = RadioState::default();
        s.signs.insert("pane-a".into(), "Bravo Tango".into());
        let was = Instant::now();
        s.last_agent.insert("pane-a".into(), was);
        // Tool running: pane momentarily not an agent, grant intact.
        apply_refresh(&mut s, &ids(&["pane-a"]), &ids(&[]), was + Duration::from_secs(119));
        assert_eq!(s.signs.get("pane-a").map(String::as_str), Some("Bravo Tango"));
        assert!(keep_sign(true, false, Some(was), was + SIGN_GRACE)); // edge keeps
    }

    #[test]
    fn over_grace_drops_sign() {
        let mut s = RadioState::default();
        s.signs.insert("pane-a".into(), "Bravo Tango".into());
        let was = Instant::now();
        s.last_agent.insert("pane-a".into(), was);
        apply_refresh(&mut s, &ids(&["pane-a"]), &ids(&[]), was + Duration::from_secs(121));
        assert!(s.signs.get("pane-a").is_none());
        assert!(s.last_agent.get("pane-a").is_none());
        assert!(!keep_sign(true, false, None, Instant::now())); // never an agent
    }

    #[test]
    fn missing_grant_drops_sign_at_once() {
        let mut s = RadioState::default();
        s.signs.insert("pane-a".into(), "Bravo Tango".into());
        let now = Instant::now();
        s.last_agent.insert("pane-a".into(), now);
        // Revoked grant (or dead session) drops immediately, even mid-agent.
        apply_refresh(&mut s, &ids(&[]), &ids(&[]), now + Duration::from_secs(1));
        assert!(s.signs.get("pane-a").is_none());
        assert!(!keep_sign(false, true, Some(now), now));
    }

    #[test]
    fn first_time_eligible_gets_sign() {
        let mut s = RadioState::default();
        let now = Instant::now();
        apply_refresh(&mut s, &ids(&["pane-a"]), &ids(&["pane-a"]), now);
        let sign = s.signs.get("pane-a").cloned().expect("eligible pane gets a sign");
        assert_eq!(sign.split(' ').count(), 2);
        assert_eq!(s.last_agent.get("pane-a"), Some(&now));
        // Staying eligible keeps that sign: no churn between refreshes.
        apply_refresh(&mut s, &ids(&["pane-a"]), &ids(&["pane-a"]), now + Duration::from_secs(3));
        assert_eq!(s.signs.get("pane-a").map(String::as_str), Some(sign.as_str()));
    }

    #[test]
    fn peek_checked_reads_without_consuming_or_rotating() {
        let _guard = STATE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        with(|s| {
            s.signs.clear();
            s.signs.insert("pane-shell".into(), "Charlie Foxtrot".into());
        });
        assert_eq!(peek_checked("Charlie Foxtrot", None), Ok("pane-shell".into()));
        assert_eq!(peek_checked("charlie foxtrot", Some("pane-shell")), Ok("pane-shell".into()));
        assert_eq!(
            peek_checked("Charlie Foxtrot", Some("pane-other")),
            Err(ConsumeError::PaneMismatch { expected: "pane-other".into(), actual: "pane-shell".into() })
        );
        assert_eq!(peek_checked("Unknown Sign", None), Err(ConsumeError::NotFound));
        assert_eq!(peek_checked("SingleWord", None), Err(ConsumeError::NotFound));
        // Sign must remain unconsumed and unrotated.
        assert_eq!(with(|s| s.signs.get("pane-shell").cloned()), Some("Charlie Foxtrot".into()));
    }

    #[test]
    fn pi_setup_validators_and_env_snippet_work() {
        assert_eq!(validate_hertz_url("http://hertz.local:9080/").unwrap(), "http://hertz.local:9080");
        assert_eq!(validate_hertz_url("https://100.64.0.5:9080").unwrap(), "https://100.64.0.5:9080");
        assert_eq!(validate_hertz_url("off").unwrap(), "off");
        assert_eq!(validate_hertz_url("   ").unwrap(), "");
        assert!(validate_hertz_url("ftp://bad").is_err());
        assert!(validate_hertz_url("http://bad host:9080").is_err());

        assert_eq!(validate_bind_ip("").unwrap(), None);
        assert_eq!(validate_bind_ip("127.0.0.1").unwrap(), Some("127.0.0.1".into()));
        assert_eq!(validate_bind_ip("0.0.0.0").unwrap(), Some("0.0.0.0".into()));
        assert_eq!(validate_bind_ip("100.88.12.34").unwrap(), Some("100.88.12.34".into()));
        assert!(validate_bind_ip("not-an-ip").is_err());

        let env = build_pi_env_snippet("hertz-radio", "hyp_agent_secret", "100.88.12.34", 9800);
        assert!(env.contains("HYPERIA_URL=http://100.88.12.34:9800"), "{env}");
        assert!(env.contains("HYPERIA_AGENT_TOKEN=hyp_agent_secret"), "{env}");
        assert!(env.contains("scope: radio"), "{env}");
    }
}
