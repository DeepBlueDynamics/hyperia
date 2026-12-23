//! Durable workspace-mapped session store & reload-safe event journal for Ghost.
//!
//! Lives under `~/.hyperia/ghost/sessions/` (outside Git workspaces and n8
//! container mounts so writes never bounce dev watchers). Provides:
//! - Canonical workspace registry (pinned, current, recent)
//! - Multiple durable sessions per workspace with generation + atomic single-writer lock
//! - Append-only monotonic-sequence event journal per session (`events/<id>.jsonl`)
//! - Live per-session broadcast stream so renderer reloads detach without stopping
//!   active turns and reconnect cleanly from `after=<seq>`.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, Mutex};

use super::types::GhostEvent;

const BROADCAST_CAP: usize = 256;

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Deterministic, filesystem-aware canonical path key so `C:\Users\Foo\` and
/// `c:/users/foo` map to the same workspace record.
pub fn normalize_workspace_key(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let slash = trimmed.replace('\\', "/");
    let stripped = if slash.len() > 1 {
        slash.trim_end_matches('/')
    } else {
        slash.as_str()
    };
    // Preserve drive root like "c:/" on Windows; lowercase Windows drive paths.
    let bytes = stripped.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        if stripped.len() == 2 {
            format!("{}/", stripped.to_ascii_lowercase())
        } else {
            stripped.to_ascii_lowercase()
        }
    } else {
        stripped.to_string()
    }
}

/// Stable short workspace ID derived from the canonical path key (FNV-1a 64-bit).
pub fn workspace_id_for(canonical_key: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in canonical_key.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("ws_{:012x}", hash & 0x0000_ffff_ffff_ffff)
}

/// Sanitize a session ID so it is always a safe single filename component.
pub fn sanitize_session_id(raw: &str) -> String {
    let clean: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(96)
        .collect();
    if clean.is_empty() {
        "default".to_string()
    } else {
        clean
    }
}

fn short_folder_name(path: &str) -> String {
    let s = path.trim().replace('\\', "/");
    let trimmed = s.trim_end_matches('/');
    trimmed
        .rsplit('/')
        .find(|part| !part.is_empty())
        .unwrap_or(trimmed)
        .to_string()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorkspaceRecord {
    pub id: String,
    pub canonical_key: String,
    pub display_path: String,
    pub label: String,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub last_visit_ms: u64,
    #[serde(default)]
    pub archived: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionRecord {
    pub id: String,
    pub workspace_id: String,
    pub workspace_path: String,
    /// All workspace IDs this session has actively worked in (multi-workspace sessions).
    #[serde(default)]
    pub workspace_ids: Vec<String>,
    /// Display paths corresponding to `workspace_ids`.
    #[serde(default)]
    pub workspace_paths: Vec<String>,
    pub title: String,
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub generation: u64,
    #[serde(default)]
    pub last_seq: u64,
    #[serde(default)]
    pub active_turn_id: Option<String>,
    #[serde(default)]
    pub created_ms: u64,
    #[serde(default)]
    pub updated_ms: u64,
    #[serde(default)]
    pub message_count: usize,
}

impl SessionRecord {
    /// True if this session belongs to or has actively worked in `wid`.
    pub fn touches_workspace(&self, wid: &str) -> bool {
        self.workspace_id == wid || self.workspace_ids.iter().any(|x| x == wid)
    }

    pub fn ensure_workspace_listed(&mut self, wid: &str, path: &str) {
        if wid.is_empty() || wid == "ws_unassigned" {
            return;
        }
        if !self.workspace_ids.iter().any(|x| x == wid) {
            self.workspace_ids.push(wid.to_string());
        }
        if !path.is_empty() && !self.workspace_paths.iter().any(|p| p.eq_ignore_ascii_case(path)) {
            self.workspace_paths.push(path.to_string());
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JournalEvent {
    pub seq: u64,
    pub ts_ms: u64,
    pub turn_id: String,
    pub generation: u64,
    #[serde(flatten)]
    pub payload: JournalPayload,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "record_kind", rename_all = "snake_case")]
pub enum JournalPayload {
    UserMessage { text: String },
    Ghost { event: GhostEvent },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TurnReceipt {
    pub session_id: String,
    pub turn_id: String,
    pub generation: u64,
    pub start_seq: u64,
    pub duplicate: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct HistoryEntry {
    pub kind: String,
    pub text: String,
}

#[derive(Debug, Clone)]
pub enum TurnBeginError {
    Busy(String),
    StaleGeneration { expected: u64, actual: u64 },
}

impl std::fmt::Display for TurnBeginError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TurnBeginError::Busy(tid) => write!(f, "Session already has an active turn ({tid})."),
            TurnBeginError::StaleGeneration { expected, actual } => {
                write!(f, "Stale session generation (got {expected}, current {actual}).")
            }
        }
    }
}

#[derive(Default)]
struct StoreData {
    workspaces: HashMap<String, WorkspaceRecord>,
    sessions: HashMap<String, SessionRecord>,
    /// `(session_id, idempotency_key) -> TurnReceipt` for duplicate-safe retries.
    idempotency: HashMap<(String, String), TurnReceipt>,
    /// Live per-session broadcast channels (created lazily).
    channels: HashMap<String, broadcast::Sender<JournalEvent>>,
}

#[derive(Clone)]
pub struct GhostStore {
    root: PathBuf,
    inner: Arc<Mutex<StoreData>>,
}

impl GhostStore {
    pub fn open_default() -> Self {
        let root = crate::fsnav::home_dir().join(".hyperia").join("ghost").join("sessions");
        Self::open(root)
    }

    pub fn open(root: PathBuf) -> Self {
        let _ = fs::create_dir_all(root.join("events"));
        let mut data = StoreData::default();
        if let Ok(raw) = fs::read_to_string(root.join("workspaces.json")) {
            if let Ok(list) = serde_json::from_str::<Vec<WorkspaceRecord>>(&raw) {
                for w in list {
                    data.workspaces.insert(w.id.clone(), w);
                }
            }
        }
        if let Ok(raw) = fs::read_to_string(root.join("sessions.json")) {
            if let Ok(list) = serde_json::from_str::<Vec<SessionRecord>>(&raw) {
                for mut s in list {
                    // Any active_turn_id persisted before a sidecar restart is no longer running.
                    s.active_turn_id = None;
                    let wid = s.workspace_id.clone();
                    let wpath = s.workspace_path.clone();
                    s.ensure_workspace_listed(&wid, &wpath);
                    data.sessions.insert(s.id.clone(), s);
                }
            }
        }
        Self {
            root,
            inner: Arc::new(Mutex::new(data)),
        }
    }

    fn events_path(&self, session_id: &str) -> PathBuf {
        self.root
            .join("events")
            .join(format!("{}.jsonl", sanitize_session_id(session_id)))
    }

    fn persist_workspaces(root: &Path, map: &HashMap<String, WorkspaceRecord>) {
        let mut list: Vec<&WorkspaceRecord> = map.values().collect();
        list.sort_by(|a, b| {
            b.pinned
                .cmp(&a.pinned)
                .then_with(|| b.last_visit_ms.cmp(&a.last_visit_ms))
                .then_with(|| a.display_path.cmp(&b.display_path))
        });
        atomic_write_json(&root.join("workspaces.json"), &list);
    }

    fn persist_sessions(root: &Path, map: &HashMap<String, SessionRecord>) {
        let mut list: Vec<&SessionRecord> = map.values().collect();
        list.sort_by(|a, b| b.updated_ms.cmp(&a.updated_ms));
        atomic_write_json(&root.join("sessions.json"), &list);
    }

    fn channel_for(data: &mut StoreData, session_id: &str) -> broadcast::Sender<JournalEvent> {
        data.channels
            .entry(session_id.to_string())
            .or_insert_with(|| broadcast::channel(BROADCAST_CAP).0)
            .clone()
    }

    /// Ensure a workspace path exists in the registry and update `last_visit_ms`.
    pub async fn touch_workspace(&self, raw_path: &str) -> Option<WorkspaceRecord> {
        let key = normalize_workspace_key(raw_path);
        if key.is_empty() {
            return None;
        }
        let id = workspace_id_for(&key);
        let now = now_ms();
        let mut data = self.inner.lock().await;
        let rec = data
            .workspaces
            .entry(id.clone())
            .and_modify(|w| {
                w.display_path = raw_path.trim().to_string();
                w.label = short_folder_name(raw_path);
                w.last_visit_ms = now;
                w.archived = false;
            })
            .or_insert_with(|| WorkspaceRecord {
                id,
                canonical_key: key,
                display_path: raw_path.trim().to_string(),
                label: short_folder_name(raw_path),
                pinned: false,
                last_visit_ms: now,
                archived: false,
            })
            .clone();
        Self::persist_workspaces(&self.root, &data.workspaces);
        Some(rec)
    }

    pub async fn set_workspace_pinned(&self, id_or_path: &str, pinned: bool) -> Option<WorkspaceRecord> {
        let key = normalize_workspace_key(id_or_path);
        let mut data = self.inner.lock().await;
        let target_id = if data.workspaces.contains_key(id_or_path) {
            Some(id_or_path.to_string())
        } else {
            let derived = workspace_id_for(&key);
            data.workspaces.contains_key(&derived).then_some(derived)
        };
        let id = target_id?;
        let rec = data.workspaces.get_mut(&id)?;
        rec.pinned = pinned;
        rec.archived = false;
        let cloned = rec.clone();
        Self::persist_workspaces(&self.root, &data.workspaces);
        Some(cloned)
    }

    /// Forget removes the workspace shortcut from the picker list without
    /// deleting underlying session journals.
    pub async fn forget_workspace(&self, id_or_path: &str) -> bool {
        let key = normalize_workspace_key(id_or_path);
        let mut data = self.inner.lock().await;
        let target_id = if data.workspaces.contains_key(id_or_path) {
            Some(id_or_path.to_string())
        } else {
            let derived = workspace_id_for(&key);
            data.workspaces.contains_key(&derived).then_some(derived)
        };
        let Some(id) = target_id else { return false };
        if let Some(w) = data.workspaces.get_mut(&id) {
            w.archived = true;
            w.pinned = false;
            Self::persist_workspaces(&self.root, &data.workspaces);
            true
        } else {
            false
        }
    }

    pub async fn list_workspaces(&self, current_path: Option<&str>) -> Vec<serde_json::Value> {
        let current_key = current_path.map(normalize_workspace_key).unwrap_or_default();
        let data = self.inner.lock().await;
        let mut list: Vec<&WorkspaceRecord> = data
            .workspaces
            .values()
            .filter(|w| !w.archived)
            .collect();
        list.sort_by(|a, b| {
            let a_cur = !current_key.is_empty() && a.canonical_key == current_key;
            let b_cur = !current_key.is_empty() && b.canonical_key == current_key;
            b.pinned
                .cmp(&a.pinned)
                .then_with(|| b_cur.cmp(&a_cur))
                .then_with(|| b.last_visit_ms.cmp(&a.last_visit_ms))
        });
        list.into_iter()
            .map(|w| {
                let sessions: Vec<&SessionRecord> = data
                    .sessions
                    .values()
                    .filter(|s| s.touches_workspace(&w.id))
                    .collect();
                let active_count = sessions.iter().filter(|s| s.active_turn_id.is_some()).count();
                let last_activity = sessions
                    .iter()
                    .map(|s| s.updated_ms)
                    .max()
                    .unwrap_or(w.last_visit_ms);
                serde_json::json!({
                    "id": w.id,
                    "label": w.label,
                    "display_path": w.display_path,
                    "pinned": w.pinned,
                    "current": !current_key.is_empty() && w.canonical_key == current_key,
                    "session_count": sessions.len(),
                    "active_count": active_count,
                    "last_activity_ms": last_activity,
                })
            })
            .collect()
    }

    /// Ensure a session exists and is bound to a workspace (creating the workspace
    /// record if a non-empty `workspace_path` is provided).
    pub async fn ensure_session(
        &self,
        raw_session_id: &str,
        workspace_path: Option<&str>,
        title: Option<&str>,
    ) -> SessionRecord {
        let sid = sanitize_session_id(raw_session_id);
        let ws_rec = match workspace_path.map(str::trim).filter(|s| !s.is_empty()) {
            Some(p) => self.touch_workspace(p).await,
            None => None,
        };
        let now = now_ms();
        let mut data = self.inner.lock().await;
        let rec = data
            .sessions
            .entry(sid.clone())
            .and_modify(|s| {
                if let Some(ref w) = ws_rec {
                    if s.workspace_id.is_empty() || s.workspace_id == "ws_unassigned" || s.message_count == 0 {
                        // Cleanly re-home a 0-message session that was started in the wrong folder.
                        s.workspace_id = w.id.clone();
                        s.workspace_path = w.display_path.clone();
                        s.workspace_ids = vec![w.id.clone()];
                        s.workspace_paths = vec![w.display_path.clone()];
                    } else {
                        // Multi-workspace session: keep one continuous session_id while recording
                        // every folder it actively works in and tracking the current active folder.
                        let prev_id = s.workspace_id.clone();
                        let prev_path = s.workspace_path.clone();
                        s.ensure_workspace_listed(&prev_id, &prev_path);
                        s.workspace_id = w.id.clone();
                        s.workspace_path = w.display_path.clone();
                        s.ensure_workspace_listed(&w.id, &w.display_path);
                    }
                }
                if let Some(t) = title.map(str::trim).filter(|t| !t.is_empty()) {
                    s.title = t.chars().take(80).collect();
                }
            })
            .or_insert_with(|| {
                let wid = ws_rec
                    .as_ref()
                    .map(|w| w.id.clone())
                    .unwrap_or_else(|| "ws_unassigned".to_string());
                let wpath = ws_rec
                    .as_ref()
                    .map(|w| w.display_path.clone())
                    .unwrap_or_default();
                let workspace_ids = if wid != "ws_unassigned" { vec![wid.clone()] } else { Vec::new() };
                let workspace_paths = if !wpath.is_empty() { vec![wpath.clone()] } else { Vec::new() };
                SessionRecord {
                    id: sid,
                    workspace_id: wid,
                    workspace_path: wpath,
                    workspace_ids,
                    workspace_paths,
                    title: title
                        .map(str::trim)
                        .filter(|t| !t.is_empty())
                        .map(|t| t.chars().take(80).collect())
                        .unwrap_or_else(|| "New session".to_string()),
                    provider: String::new(),
                    model: String::new(),
                    generation: 0,
                    last_seq: 0,
                    active_turn_id: None,
                    created_ms: now,
                    updated_ms: now,
                    message_count: 0,
                }
            })
            .clone();
        Self::persist_sessions(&self.root, &data.sessions);
        rec
    }

    pub async fn create_session(&self, workspace_path: &str, title: Option<&str>) -> SessionRecord {
        let sid = format!("sess_{:x}_{:04x}", now_ms(), rand_u16());
        self.ensure_session(&sid, Some(workspace_path), title).await
    }

    pub async fn get_session(&self, raw_session_id: &str) -> Option<SessionRecord> {
        let sid = sanitize_session_id(raw_session_id);
        self.inner.lock().await.sessions.get(&sid).cloned()
    }

    pub async fn list_sessions(&self, workspace_id: Option<&str>, query: Option<&str>) -> Vec<SessionRecord> {
        let data = self.inner.lock().await;
        let q = query.map(|s| s.trim().to_ascii_lowercase()).unwrap_or_default();
        let mut out: Vec<SessionRecord> = data
            .sessions
            .values()
            .filter(|s| workspace_id.map_or(true, |wid| s.touches_workspace(wid)))
            .filter(|s| {
                q.is_empty()
                    || s.title.to_ascii_lowercase().contains(&q)
                    || s.workspace_path.to_ascii_lowercase().contains(&q)
                    || s.workspace_paths.iter().any(|p| p.to_ascii_lowercase().contains(&q))
                    || s.id.to_ascii_lowercase().contains(&q)
            })
            .cloned()
            .collect();
        out.sort_by(|a, b| {
            b.active_turn_id
                .is_some()
                .cmp(&a.active_turn_id.is_some())
                .then_with(|| b.updated_ms.cmp(&a.updated_ms))
        });
        out
    }

    /// Atomically reserve a single writer for `session_id` with optional
    /// idempotency key and expected generation guard.
    pub async fn begin_turn(
        &self,
        raw_session_id: &str,
        workspace_path: Option<&str>,
        user_message: &str,
        provider: &str,
        model: &str,
        expected_generation: Option<u64>,
        idempotency_key: Option<&str>,
    ) -> Result<TurnReceipt, TurnBeginError> {
        let sid = sanitize_session_id(raw_session_id);
        let _ = self.ensure_session(&sid, workspace_path, None).await;
        let mut data = self.inner.lock().await;
        if let Some(key) = idempotency_key.map(str::trim).filter(|k| !k.is_empty()) {
            if let Some(prev) = data.idempotency.get(&(sid.clone(), key.to_string())) {
                let mut dup = prev.clone();
                dup.duplicate = true;
                return Ok(dup);
            }
        }
        let session = data.sessions.get_mut(&sid).expect("ensured above");
        if let Some(exp) = expected_generation {
            if session.generation != exp {
                return Err(TurnBeginError::StaleGeneration {
                    expected: exp,
                    actual: session.generation,
                });
            }
        }
        if let Some(ref active) = session.active_turn_id {
            return Err(TurnBeginError::Busy(active.clone()));
        }
        let turn_id = format!("turn_{:x}_{:04x}", now_ms(), rand_u16());
        session.active_turn_id = Some(turn_id.clone());
        session.provider = provider.to_string();
        session.model = model.to_string();
        let safe_user_msg = crate::util::redact_secrets(user_message);
        if session.title == "New session" && !safe_user_msg.trim().is_empty() {
            let clean: String = safe_user_msg
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(56)
                .collect();
            if !clean.is_empty() {
                session.title = clean;
            }
        }
        session.message_count += 1;
        session.last_seq += 1;
        let seq = session.last_seq;
        let generation = session.generation;
        session.updated_ms = now_ms();
        let ev = JournalEvent {
            seq,
            ts_ms: session.updated_ms,
            turn_id: turn_id.clone(),
            generation,
            payload: JournalPayload::UserMessage {
                text: safe_user_msg,
            },
        };
        append_jsonl(&self.events_path(&sid), &ev);
        Self::persist_sessions(&self.root, &data.sessions);
        let tx = Self::channel_for(&mut data, &sid);
        let _ = tx.send(ev);

        let receipt = TurnReceipt {
            session_id: sid.clone(),
            turn_id,
            generation,
            start_seq: seq,
            duplicate: false,
        };
        if let Some(key) = idempotency_key.map(str::trim).filter(|k| !k.is_empty()) {
            data.idempotency.insert((sid, key.to_string()), receipt.clone());
        }
        Ok(receipt)
    }

    /// Append a Ghost event to the session journal & live broadcast channel.
    /// Rejects writes from an outdated generation (e.g. after `reset_session`).
    pub async fn append_ghost_event(
        &self,
        raw_session_id: &str,
        turn_id: &str,
        generation: u64,
        event: GhostEvent,
    ) -> Option<JournalEvent> {
        let event = redact_ghost_event(event);
        let sid = sanitize_session_id(raw_session_id);
        let is_terminal = matches!(event, GhostEvent::Done { .. } | GhostEvent::Error { .. });
        let mut data = self.inner.lock().await;
        let session = data.sessions.get_mut(&sid)?;
        if session.generation != generation {
            return None;
        }
        session.last_seq += 1;
        let seq = session.last_seq;
        let now = now_ms();
        session.updated_ms = now;
        if is_terminal && session.active_turn_id.as_deref() == Some(turn_id) {
            session.active_turn_id = None;
        }
        let rec = JournalEvent {
            seq,
            ts_ms: now,
            turn_id: turn_id.to_string(),
            generation,
            payload: JournalPayload::Ghost { event },
        };
        append_jsonl(&self.events_path(&sid), &rec);
        if is_terminal {
            Self::persist_sessions(&self.root, &data.sessions);
        }
        let tx = Self::channel_for(&mut data, &sid);
        let _ = tx.send(rec.clone());
        Some(rec)
    }

    /// Mark a turn finished if the channel closed before a terminal event.
    pub async fn finish_turn(&self, raw_session_id: &str, turn_id: &str, generation: u64) {
        let sid = sanitize_session_id(raw_session_id);
        let mut data = self.inner.lock().await;
        if let Some(session) = data.sessions.get_mut(&sid) {
            if session.generation == generation && session.active_turn_id.as_deref() == Some(turn_id) {
                session.active_turn_id = None;
                session.updated_ms = now_ms();
                Self::persist_sessions(&self.root, &data.sessions);
            }
        }
    }

    /// Bump generation and clear stored journal events so stale writes are rejected.
    pub async fn reset_session(&self, raw_session_id: &str) -> Option<SessionRecord> {
        let sid = sanitize_session_id(raw_session_id);
        let mut data = self.inner.lock().await;
        let session = data.sessions.get_mut(&sid)?;
        session.generation = session.generation.wrapping_add(1);
        session.active_turn_id = None;
        session.message_count = 0;
        session.updated_ms = now_ms();
        let cloned = session.clone();
        let _ = fs::remove_file(self.events_path(&sid));
        Self::persist_sessions(&self.root, &data.sessions);
        Some(cloned)
    }

    /// Subscribe to live events for `session_id` AND return any durable events
    /// with `seq > after` (for gap-free reload reconnect).
    pub async fn subscribe_after(
        &self,
        raw_session_id: &str,
        after: u64,
    ) -> (Vec<JournalEvent>, broadcast::Receiver<JournalEvent>, bool) {
        let sid = sanitize_session_id(raw_session_id);
        let mut data = self.inner.lock().await;
        let rx = Self::channel_for(&mut data, &sid).subscribe();
        let running = data
            .sessions
            .get(&sid)
            .is_some_and(|s| s.active_turn_id.is_some());
        drop(data);
        let replay = read_jsonl_after(&self.events_path(&sid), after);
        (replay, rx, running)
    }

    /// Reconstruct compact display history (`user`, `assistant`, `tool`, `error`)
    /// from the durable event journal so a reloaded or resumed pane restores its
    /// transcript cleanly.
    pub fn load_history_entries(&self, raw_session_id: &str, max_rows: usize) -> Vec<HistoryEntry> {
        let events = read_jsonl_after(&self.events_path(raw_session_id), 0);
        let mut rows: Vec<HistoryEntry> = Vec::new();
        for ev in events {
            match ev.payload {
                JournalPayload::UserMessage { text } => {
                    rows.push(HistoryEntry {
                        kind: "user".into(),
                        text,
                    });
                }
                JournalPayload::Ghost { event } => match event {
                    GhostEvent::TextDelta { text } => {
                        if rows.last().is_some_and(|r| r.kind == "assistant") {
                            if let Some(last) = rows.last_mut() {
                                last.text.push_str(&text);
                            }
                        } else {
                            rows.push(HistoryEntry {
                                kind: "assistant".into(),
                                text,
                            });
                        }
                    }
                    GhostEvent::ToolStart { name, .. } => {
                        rows.push(HistoryEntry {
                            kind: "tool".into(),
                            text: name,
                        });
                    }
                    GhostEvent::Error { message } => {
                        rows.push(HistoryEntry {
                            kind: "error".into(),
                            text: message,
                        });
                    }
                    _ => {}
                },
            }
        }
        if rows.len() > max_rows {
            rows.split_off(rows.len() - max_rows)
        } else {
            rows
        }
    }

    /// Reconstruct clean `user`/`assistant` message turns for hydrating a fresh
    /// `GhostSession` after a sidecar restart.
    pub fn load_conversation_messages(&self, raw_session_id: &str) -> Vec<serde_json::Value> {
        self.load_history_entries(raw_session_id, 60)
            .into_iter()
            .filter(|e| e.kind == "user" || e.kind == "assistant")
            .filter(|e| !e.text.trim().is_empty())
            .map(|e| serde_json::json!({ "role": e.kind, "content": e.text }))
            .collect()
    }
}

fn rand_u16() -> u16 {
    let mut b = [0u8; 2];
    let _ = getrandom::getrandom(&mut b);
    u16::from_le_bytes(b)
}

fn atomic_write_json<T: Serialize>(path: &Path, val: &T) {
    let Ok(bytes) = serde_json::to_vec_pretty(val) else { return };
    let tmp = path.with_extension("json.tmp");
    if fs::write(&tmp, bytes).is_ok() {
        let _ = fs::rename(&tmp, path);
    }
}

fn append_jsonl<T: Serialize>(path: &Path, val: &T) {
    let Ok(line) = serde_json::to_string(val) else { return };
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{line}");
    }
}

fn read_jsonl_after(path: &Path, after: u64) -> Vec<JournalEvent> {
    let Ok(f) = fs::File::open(path) else {
        return Vec::new();
    };
    let reader = BufReader::new(f);
    let mut out = Vec::new();
    for line in reader.lines().map_while(Result::ok) {
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(ev) = serde_json::from_str::<JournalEvent>(&line) {
            if ev.seq > after {
                out.push(ev);
            }
        }
    }
    out
}

fn redact_ghost_event(event: GhostEvent) -> GhostEvent {
    match event {
        GhostEvent::TextDelta { text } => GhostEvent::TextDelta {
            text: crate::util::redact_secrets(&text),
        },
        GhostEvent::ThinkingDelta { id, text } => GhostEvent::ThinkingDelta {
            id,
            text: crate::util::redact_secrets(&text),
        },
        GhostEvent::ToolResult { id, name, input, output } => GhostEvent::ToolResult {
            id,
            name,
            input,
            output: crate::util::redact_secrets(&output),
        },
        GhostEvent::Error { message } => GhostEvent::Error {
            message: crate::util::redact_secrets(&message),
        },
        GhostEvent::Status { text } => GhostEvent::Status {
            text: crate::util::redact_secrets(&text),
        },
        GhostEvent::Watercooler { summary, tool_calls, reason } => GhostEvent::Watercooler {
            summary: crate::util::redact_secrets(&summary),
            tool_calls,
            reason: reason.map(|r| crate::util::redact_secrets(&r)),
        },
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store(tag: &str) -> (GhostStore, PathBuf) {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-fixtures")
            .join(format!("ghost-store-{tag}-{}-{}", std::process::id(), now_ms()));
        let _ = fs::remove_dir_all(&dir);
        (GhostStore::open(dir.clone()), dir)
    }

    #[tokio::test]
    async fn workspaces_deduplicate_pin_and_forget_cleanly() {
        let (store, dir) = temp_store("ws");
        let a = store.touch_workspace(r"C:\Users\kordl\Code\DeepBlueDynamics\dbd-site\").await.unwrap();
        let b = store.touch_workspace("c:/users/kordl/code/deepbluedynamics/dbd-site").await.unwrap();

        let other = store.touch_workspace(r"C:\Users\kordl\Code\DeepBlueDynamics\hyperia").await.unwrap();
        assert_ne!(a.id, other.id);

        store.set_workspace_pinned(&a.id, true).await.unwrap();
        let list = store.list_workspaces(Some(&other.display_path)).await;
        assert_eq!(list.len(), 2);
        assert_eq!(list[0]["id"], a.id, "pinned workspace must sort first");
        assert_eq!(list[1]["current"], true);

        assert!(store.forget_workspace(&a.id).await);
        let after_forget = store.list_workspaces(None).await;
        assert_eq!(after_forget.len(), 1);
        assert_eq!(after_forget[0]["id"], other.id);
        let _ = fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn single_writer_idempotency_replay_and_generation_guard() {
        let (store, dir) = temp_store("turns");
        let sess = store.create_session("/workspace/dbd-site", Some("Build check")).await;

        let r1 = store
            .begin_turn(&sess.id, None, "hello", "ollama", "gemma4:12b", Some(0), Some("req-1"))
            .await
            .unwrap();
        assert!(!r1.duplicate);

        // Identical idempotency key returns the same receipt without error.
        let r1_dup = store
            .begin_turn(&sess.id, None, "hello", "ollama", "gemma4:12b", Some(0), Some("req-1"))
            .await
            .unwrap();
        assert!(r1_dup.duplicate);
        assert_eq!(r1_dup.turn_id, r1.turn_id);

        // Concurrent second writer with a different key is rejected with Busy.
        let busy = store
            .begin_turn(&sess.id, None, "second", "ollama", "gemma4:12b", Some(0), Some("req-2"))
            .await;
        assert!(matches!(busy, Err(TurnBeginError::Busy(_))));

        // Append events and verify replay from cursor `after=1`.
        let e2 = store
            .append_ghost_event(
                &sess.id,
                &r1.turn_id,
                r1.generation,
                GhostEvent::TextDelta { text: "hi ".into() },
            )
            .await
            .unwrap();
        let e3 = store
            .append_ghost_event(
                &sess.id,
                &r1.turn_id,
                r1.generation,
                GhostEvent::TextDelta { text: "there".into() },
            )
            .await
            .unwrap();
        let _e4 = store
            .append_ghost_event(
                &sess.id,
                &r1.turn_id,
                r1.generation,
                GhostEvent::Done {
                    stop_reason: "end_turn".into(),
                    turns: 1,
                },
            )
            .await
            .unwrap();
        assert_eq!(e2.seq, 2);
        assert_eq!(e3.seq, 3);

        let (replay, _rx, running) = store.subscribe_after(&sess.id, 1).await;
        assert!(!running);
        assert_eq!(replay.len(), 3);
        assert_eq!(replay[0].seq, 2);

        // Reconstruct history & conversation messages across a fresh store reload.
        let reloaded = GhostStore::open(dir.clone());
        let hist = reloaded.load_history_entries(&sess.id, 50);
        assert_eq!(hist.len(), 2);
        assert_eq!(hist[0], HistoryEntry { kind: "user".into(), text: "hello".into() });
        assert_eq!(hist[1], HistoryEntry { kind: "assistant".into(), text: "hi there".into() });

        // Reset bumps generation; late write with old generation is rejected.
        let reset = reloaded.reset_session(&sess.id).await.unwrap();
        assert_eq!(reset.generation, 1);
        assert!(
            reloaded
                .append_ghost_event(&sess.id, &r1.turn_id, 0, GhostEvent::TextDelta { text: "late".into() })
                .await
                .is_none()
        );
        let stale = reloaded
            .begin_turn(&sess.id, None, "after reset", "ollama", "gemma4:12b", Some(0), None)
            .await;
        assert!(matches!(stale, Err(TurnBeginError::StaleGeneration { expected: 0, actual: 1 })));

        let _ = fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn journal_redacts_secrets_in_user_turns_and_ghost_events() {
        let (store, dir) = temp_store("redact");
        let sess = store.ensure_session("sec", Some("/ws/sec"), None).await;
        let rec = store
            .begin_turn(
                &sess.id,
                Some("/ws/sec"),
                "use key sk-ant-api03-secretvalue12345 please",
                "ollama",
                "glm-5.3-flash:cloud",
                None,
                None,
            )
            .await
            .unwrap();
        store
            .append_ghost_event(
                &sess.id,
                &rec.turn_id,
                rec.generation,
                GhostEvent::TextDelta {
                    text: "Header: Bearer topsecret_token_987654".into(),
                },
            )
            .await
            .unwrap();
        store
            .append_ghost_event(
                &sess.id,
                &rec.turn_id,
                rec.generation,
                GhostEvent::ToolResult {
                    id: "t1".into(),
                    name: "web_fetch".into(),
                    input: serde_json::json!({}),
                    output: "token=hyp_agent_deadbeef01234567".into(),
                },
            )
            .await
            .unwrap();

        let disk = std::fs::read_to_string(dir.join("events").join(format!("{}.jsonl", sess.id))).unwrap();
        assert!(!disk.contains("secretvalue12345"), "user API key leaked on disk: {disk}");
        assert!(!disk.contains("topsecret_token_987654"), "bearer token leaked on disk: {disk}");
        assert!(!disk.contains("deadbeef01234567"), "hyperia token leaked on disk: {disk}");
        assert!(disk.contains("sk-ant-[REDACTED]"));
        assert!(disk.contains("Bearer [REDACTED]"));
        assert!(disk.contains("hyp_agent_[REDACTED]"));
        let _ = fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn multi_workspace_session_rehomes_empty_and_retains_all_visited_folders() {
        let dir = std::env::temp_dir().join(format!("hyperia-multiws-{}", now_ms()));
        let store = GhostStore::open(dir.clone());

        // Start in hertz by mistake, then move to trawl before running any turn -> cleanly re-homes to trawl
        let s0 = store.create_session("/ws/hertz", Some("Whippet")).await;
        let s1 = store.ensure_session(&s0.id, Some("/ws/trawl"), None).await;
        let hertz_id = workspace_id_for(&normalize_workspace_key("/ws/hertz"));
        let trawl_id = workspace_id_for(&normalize_workspace_key("/ws/trawl"));
        let dbd_id = workspace_id_for(&normalize_workspace_key("/ws/DeepBlueDynamics"));
        assert_eq!(s1.workspace_id, trawl_id);
        assert_eq!(store.list_sessions(Some(&hertz_id), None).await.len(), 0);
        assert_eq!(store.list_sessions(Some(&trawl_id), None).await.len(), 1);

        // Run a turn in trawl, then scout DeepBlueDynamics -> session carries BOTH workspace IDs
        let rec = store
            .begin_turn(&s0.id, Some("/ws/trawl"), "kickoff trawl", "ollama", "glm-5.3-flash:cloud", None, None)
            .await
            .unwrap();
        let _ = store.finish_turn(&s0.id, &rec.turn_id, rec.generation).await;
        let s2 = store.ensure_session(&s0.id, Some("/ws/DeepBlueDynamics"), None).await;
        assert_eq!(s2.id, s0.id);
        assert!(s2.touches_workspace(&trawl_id));
        assert!(s2.touches_workspace(&dbd_id));
        assert_eq!(store.list_sessions(Some(&trawl_id), None).await.len(), 1);
        assert_eq!(store.list_sessions(Some(&dbd_id), None).await.len(), 1);

        let _ = fs::remove_dir_all(dir);
    }
}
