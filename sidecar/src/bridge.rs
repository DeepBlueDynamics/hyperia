use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket};
use axum::extract::{State, WebSocketUpgrade};
use axum::response::IntoResponse;
use futures::{SinkExt, StreamExt};
use tokio::sync::{mpsc, oneshot, Mutex};

use crate::screen::ScreenBuffer;
use crate::AppState;
#[path = "pane_class.rs"]
pub(crate) mod pane_class;

pub use pane_class::{
    ClassEvidence, Classification, DeliveryCandidate, FocusFacts, InputDisposition, NoticeDisposition,
    PaneClass,
};

/// Command never left the sidecar (callers may retry these two safely).
const NO_CLIENT: &str = "No Electron client connected";
const NOT_SENT_DISCONNECTED: &str = "Electron disconnected";
/// Command was handed to the socket but the link died before a reply: outcome unknown.
const LINK_LOST: &str = "Electron link lost before reply";
const SEND_COMMAND_TIMEOUT: Duration = Duration::from_secs(10);
/// Electron heartbeats every 5s; three missed beats means the link is wedged.
pub const ELECTRON_SILENCE_LIMIT: Duration = Duration::from_secs(15);
const WATCHDOG_TICK: Duration = Duration::from_secs(1);

/// Last time the socket reader finished handling a message from Electron.
/// Stamped AFTER handling, so a reader stuck inside a handler reads as silent.
#[derive(Debug)]
pub struct LinkWatch {
    last_progress: std::time::Instant,
}

impl LinkWatch {
    pub fn new(now: std::time::Instant) -> Self {
        Self { last_progress: now }
    }

    pub fn touch(&mut self, now: std::time::Instant) {
        self.last_progress = self.last_progress.max(now);
    }

    pub fn silent_for(&self, now: std::time::Instant) -> Duration {
        now.saturating_duration_since(self.last_progress)
    }

    pub fn is_stale(&self, now: std::time::Instant, limit: Duration) -> bool {
        self.silent_for(now) > limit
    }
}


// ---------------------------------------------------------------------------
// Session info tracked per Electron PTY session
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ShellAppInfo {
    pub name: String,
    pub path: String,
    pub cmdline: String,
    pub pid: u32,
}

/// Recent PTY output rate: bytes and newlines in one-second buckets, for the
/// dashboard's activity meter.
#[derive(Clone, Debug, Default)]
pub struct OutMeter {
    buckets: [(u64, u64, u64); OUT_METER_SECS], // (unix sec, bytes, lines)
}

const OUT_METER_SECS: usize = 8;

impl OutMeter {
    pub fn record(&mut self, bytes: &[u8]) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        self.record_at(now, bytes.len() as u64, bytes.iter().filter(|&&b| b == b'\n').count() as u64);
    }

    fn record_at(&mut self, sec: u64, bytes: u64, lines: u64) {
        let b = &mut self.buckets[(sec as usize) % OUT_METER_SECS];
        if b.0 != sec {
            *b = (sec, 0, 0);
        }
        b.1 += bytes;
        b.2 += lines;
    }

    /// (bytes/s, lines/s) averaged over the last `window` whole seconds.
    pub fn rate(&self, window: u64) -> (f64, f64) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        self.rate_at(now, window)
    }

    fn rate_at(&self, now: u64, window: u64) -> (f64, f64) {
        let window = window.clamp(1, OUT_METER_SECS as u64 - 1);
        // Whole seconds before the current, still-filling one.
        let (mut bytes, mut lines) = (0, 0);
        for &(sec, b, l) in &self.buckets {
            if sec < now && now - sec <= window {
                bytes += b;
                lines += l;
            }
        }
        (bytes as f64 / window as f64, lines as f64 / window as f64)
    }
}

pub struct SessionInfo {
    pub out_meter: OutMeter,
    pub name: String,
    /// Friendly, layout-stable pane name (e.g. "Suspicious Marlin 🧄"),
    /// generated per-pane in the renderer and pushed via `SessionName`.
    /// Distinct from `name` (the shell binary path) and `title` (overloaded
    /// with OSC/custom titles). This is the stable human handle for a pane.
    pub shell_name: String,
    pub tab_name: String,
    pub description: String,
    pub rows: u16,
    pub cols: u16,
    pub pid: u32,
    pub root_tab_uid: String,
    pub window_id: u32,
    pub split_label: String,
    pub tab_order: u32,
    pub tab_active: bool,
    pub pane_active: bool,
    pub screen: ScreenBuffer,
    /// BSP bounding box in 0–100 percentage units
    pub bsp_x: f32,
    pub bsp_y: f32,
    pub bsp_w: f32,
    pub bsp_h: f32,
    pub cwd: String,
    pub last_user_activity: Option<std::time::Instant>,
    /// When this pane last emitted PTY output. A truly-idle prompt (agent waiting
    /// for input, shell at a prompt) emits nothing — xterm's cursor blink is
    /// client-side — so this goes stale; a thinking/streaming agent keeps emitting
    /// bytes and stays fresh. The pulse idle-gate keys off staleness here instead
    /// of screen-scraping, which false-flagged a working agent as idle.
    pub last_output_at: Option<std::time::Instant>,
    pub title: String,
    pub shell_state: String,
    pub shell_app: Option<ShellAppInfo>,
    pub shell_last_exit: Option<i32>,
    pub shell_has_integration: bool,
}

/// Match a pane's friendly `name` (e.g. "Suspicious Marlin 🧄") against an
/// agent-supplied target. Case-insensitive and tolerant of a missing trailing
/// emoji / whitespace, so "suspicious marlin" resolves the same pane. An empty
/// target never matches (so it can't accidentally hit an unnamed pane).
fn name_matches(name: &str, target: &str) -> bool {
    if target.trim().is_empty() {
        return false;
    }
    let norm =
        |s: &str| s.trim().trim_end_matches(|c: char| !c.is_alphanumeric()).to_lowercase();
    norm(name) == norm(target)
}

// ---------------------------------------------------------------------------
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScreenView {
    /// Bottom `min(rows, cols)` lines — avoids dumping 120+ lines from tall narrow panes.
    Square,
    /// Full visible terminal viewport height.
    Full,
}

impl ScreenView {
    pub fn parse(raw: Option<&str>) -> Self {
        match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("full") => Self::Full,
            _ => Self::Square,
        }
    }
}

/// Deterministically slice a visible terminal screen from the bottom up:
/// trims trailing blank cursor-padding rows first so tall vertical panes return
/// the bottom `min(rows, cols)` lines (or explicit `lines` tail) of actual output.
pub fn slice_screen_lines(
    screen: &str,
    rows: u16,
    cols: u16,
    view: ScreenView,
    lines: Option<usize>,
) -> String {
    let mut content: Vec<&str> = screen.lines().collect();
    while content.last().is_some_and(|l| l.trim().is_empty()) {
        content.pop();
    }
    if content.is_empty() {
        return String::new();
    }
    let total = content.len();
    if let Some(n) = lines {
        let target = n.clamp(1, 2000);
        if total > target {
            let slice = &content[total - target..];
            return format!(
                "[Screen: showing bottom {target} of {total} lines ({cols}x{rows}). Pass view=\"full\" or scrollback=true for more.]\n{}",
                slice.join("\n")
            );
        }
        return content.join("\n");
    }
    match view {
        ScreenView::Full => content.join("\n"),
        ScreenView::Square => {
            let target = (rows.min(cols).max(1)) as usize;
            if total > target {
                let slice = &content[total - target..];
                format!(
                    "[Screen: bottom {target} of {total} lines (square view for {cols}x{rows} pane). Pass view=\"full\", lines=N, or scrollback=true for more.]\n{}",
                    slice.join("\n")
                )
            } else {
                content.join("\n")
            }
        }
    }
}

// Bridge: shared state between WebSocket handler, chat.rs, and mcp.rs
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct Bridge {
    inner: Arc<BridgeInner>,
}

/// A capped, edge-triggered self-poke an agent armed for its OWN pane: when the
/// pane next goes running->idle, deliver `keys` to it. Can't run away — it fires
/// once per running->idle edge, at most `max_fires` times, throttled to one fire
/// per CALLBACK_COOLDOWN_SECS, and expires (<=1h).
#[derive(Clone)]
struct IdleCallback {
    #[allow(dead_code)]
    id: String,
    pane: String,
    keys: String,
    expires_at: std::time::Instant,
    max_fires: u32,
    fires: u32,
    running_seen: bool,
    /// When this callback last fired — a stop-start pane (builds pause output
    /// >=10s mid-work) produces idle edges as little as ~12s apart, which used
    /// to burn all 5 fires in a minute, each poke typing into the composer.
    last_fire: Option<std::time::Instant>,
    #[allow(dead_code)]
    creator: String,
}

/// A pending "you've got mail" notice for a pane, delivered idle-gated by the
/// idle monitor. Separate from IdleCallback/Pulse so a message notice never
/// clobbers the pane's own pane_on_idle callback or trips the poke rate-limiter,
/// and many messages collapse into ONE notice (the count is recomputed at fire
/// time from the bus, so it self-heals if the recipient already read them).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MsgNotify {
    /// Notice is armed and waiting to be delivered next time the pane is idle.
    pub pending: bool,
    /// A notice has been delivered to this pane, and the agent has NOT run
    /// msg_check or msg_inbox since. While true, no further notices are sent (epic #162 bug R).
    pub delivered: bool,
    pub armed_at: std::time::Instant,
    pub last_fire: Option<std::time::Instant>,
}

/// The mailbox notice typed into an agent pane. Count-free so it stays accurate
/// once queued (epic #162 bug R); names the newest unread sender and its UTC time.
/// The newest unread message, as the notice shows it.
pub struct NoticeMail<'a> {
    pub from_name: &'a str,
    pub from_pane: &'a str,
    pub ts_ms: u64,
    pub subject: &'a str,
}

/// One line, like an email header: who, when, subject, and how to read it.
pub fn mail_notice_text(latest: Option<NoticeMail>, unread: usize) -> String {
    let more = if unread > 1 { format!(" ({unread} unread)") } else { String::new() };
    let Some(m) = latest else {
        return format!("[Hyperia mail] New message{more}. Run msg_check to read.");
    };
    let who = match (m.from_name.is_empty(), m.from_pane.is_empty()) {
        (false, false) => format!("{} (pane {})", m.from_name, m.from_pane.get(..8).unwrap_or(m.from_pane)),
        (false, true) => m.from_name.to_string(),
        (true, false) => format!("pane {}", m.from_pane.get(..8).unwrap_or(m.from_pane)),
        (true, true) => "unknown sender".to_string(),
    };
    // "2026-10-04T18:45:42Z" -> "2026-10-04 18:45Z"
    let when = crate::workspace::epoch_to_rfc3339(m.ts_ms / 1000);
    let when = format!("{} {}Z", when.get(..10).unwrap_or(&when), when.get(11..16).unwrap_or(""));
    let subject: String = m.subject.split_whitespace().collect::<Vec<_>>().join(" ");
    let subject = if subject.is_empty() {
        "(no subject)".to_string()
    } else if subject.chars().count() > 80 {
        format!("{}…", subject.chars().take(79).collect::<String>())
    } else {
        subject
    };
    format!("[Hyperia mail] From: {who} · {when} · Subject: {subject}{more} — run msg_check to read.")
}

/// Mailbox-aware wrapper around [`mail_notice_text`] for live pane delivery
/// (bug-log #12): names the pane mailbox and hints `pane_bind` when no agent
/// is bound to that pane (e.g. a host Claude token shadowing the pane token).
pub fn mail_notice_for_pane(
    latest: Option<NoticeMail>,
    unread: usize,
    pane_uid: &str,
    pane_name: Option<&str>,
    has_bound_agent: bool,
) -> String {
    let base = mail_notice_text(latest, unread);
    let short = pane_uid.get(..8).unwrap_or(pane_uid);
    let target = match pane_name.map(str::trim).filter(|s| !s.is_empty()) {
        Some(n) if !short.is_empty() => format!("{n} ({short})"),
        Some(n) => n.to_string(),
        None if !short.is_empty() => format!("pane {short}"),
        None => String::new(),
    };
    let with_target = if target.is_empty() {
        base
    } else if let Some(rest) = base.strip_prefix("[Hyperia mail]") {
        format!("[Hyperia mail for {target}]{rest}")
    } else {
        base
    };
    if !has_bound_agent && !short.is_empty() {
        format!("{with_target} (If msg_check misses it, your token is unbound — call pane_bind with pane \"{short}\".)")
    } else {
        with_target
    }
}

impl MsgNotify {
    pub fn new(now: std::time::Instant) -> Self {
        Self {
            pending: true,
            delivered: false,
            armed_at: now,
            last_fire: None,
        }
    }

    /// Arm this entry on arrival of a new message.
    ///
    /// Every arrival arms a notice; the cooldown only merges bursts. Returns true.
    pub fn arm(&mut self, now: std::time::Instant) -> bool {
        // Every new message gets a notice, even if the last one wasn't read yet.
        self.pending = true;
        self.armed_at = now;
        true
    }

    /// Mark that the agent has interacted with its mailbox (msg_check / msg_inbox).
    /// Clears the delivered flag so future mail can arm a new notice.
    pub fn on_mailbox_checked(&mut self) {
        self.delivered = false;
    }

    /// Check if a notice is currently eligible to fire.
    pub fn can_fire(&self, now: std::time::Instant, cooldown_secs: u64) -> bool {
        if !self.pending {
            return false;
        }
        match self.last_fire {
            Some(last) => now.saturating_duration_since(last).as_secs() >= cooldown_secs,
            None => true,
        }
    }

    /// Record that a notice was delivered to the pane.
    pub fn record_fire(&mut self, now: std::time::Instant) {
        self.pending = false;
        self.delivered = true;
        self.last_fire = Some(now);
    }
}

/// Min seconds between two message-notice fires for a pane. Short: it only merges
/// a burst into one notice (which names the newest message and the unread count).
const MSG_NOTIFY_COOLDOWN_SECS: u64 = 5;
/// Focus protects a pane only this long after the human last clicked or typed
/// there. Must match FOCUS_IDLE_RELEASE_MS in app/bridge.ts.
const FOCUS_IDLE_RELEASE: std::time::Duration = std::time::Duration::from_secs(5 * 60);
/// Retire completed notice bookkeeping after this interval. Pending notices survive
/// focus delays; closing the pane removes its entry.
const MSG_NOTIFY_TTL_SECS: u64 = 3600;

/// Minimum seconds between two fires of the same idle callback. An edge that
/// lands inside the cooldown is NOT consumed (running_seen stays set) — if the
/// pane is still idle once the cooldown clears, the poke fires then.
const CALLBACK_COOLDOWN_SECS: u64 = 60;

/// Idle-poke rate escalation. The per-callback fire cap is defeated by
/// re-arming (registering replaces the pane's callback, fires reset to 0), so
/// the RATE is tracked per PANE across re-arms: within a rolling window the
/// agent is first WARNED inside the poke text (told to reschedule with longer
/// horizons), and if it keeps burning pokes it is cut off for an hour — the
/// final poke says so, and re-arms are refused until the block clears.
const RATE_WINDOW_SECS: u64 = 600;
const RATE_WARN_AT: usize = 3;
const RATE_BLOCK_AT: usize = 5;
const RATE_BLOCK_SECS: u64 = 3600;

/// Wall-clock seconds since the unix epoch (for persisted pulse timing).
fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// serde default for `Pulse.submit` (older persisted pulses had no field → submit).
fn default_true() -> bool {
    true
}

/// A recurring prompt the sidecar re-injects into a pane on an interval — the
/// pane "pulse" watchdog. idle_only fires only when the pane looks idle/stalled;
/// otherwise it fires every interval (skipping human/dialog/working). Capped to
/// a max lifetime (<=1h) and optional max_fires. Persisted to disk and addressed
/// by window+tab so it survives pane/agent restarts and a Hyperia restart.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Pulse {
    id: String,
    window: u32,
    tab: String,
    target_label: String,
    /// Last resolved pane uid — re-bound each tick from window+tab. Not authoritative
    /// (a restart gives a new uid); recomputed, so default empty when loaded.
    #[serde(default)]
    pane: String,
    keys: String,
    interval_secs: u64,
    idle_only: bool,
    /// Whether to press Enter after typing (submit). false = type only, for review.
    #[serde(default = "default_true")]
    submit: bool,
    created_at_unix: u64,
    expires_at_unix: u64,
    max_fires: Option<u32>,
    fires: u32,
    paused: bool,
    last_fire_unix: u64,
    creator: String,
}

/// Where pulses persist (~/.hyperia/pulse/configs.json).
fn pulse_store_path() -> std::path::PathBuf {
    let home = std::env::var("USERPROFILE")
        .ok()
        .or_else(|| std::env::var("HOME").ok())
        .unwrap_or_else(|| ".".into());
    std::path::PathBuf::from(home)
        .join(".hyperia")
        .join("pulse")
        .join("configs.json")
}

/// Load persisted pulses, dropping any already past their lifetime (never resurrect
/// an expired pulse). The cached uid is cleared — re-resolved on the first tick.
fn load_pulses() -> Vec<Pulse> {
    let txt = match std::fs::read_to_string(pulse_store_path()) {
        Ok(t) => t,
        Err(_) => return Vec::new(),
    };
    let mut v: Vec<Pulse> = serde_json::from_str(&txt).unwrap_or_default();
    let now = now_unix();
    v.retain(|p| now < p.expires_at_unix);
    for p in v.iter_mut() {
        p.pane = String::new();
    }
    v
}

struct BridgeInner {
    /// Channel to send JSON messages downstream to Electron
    cmd_tx: Mutex<Option<mpsc::UnboundedSender<String>>>,
    /// Generation of the socket that owns `cmd_tx`; changed only under the
    /// `cmd_tx` lock so a late cleanup of an old socket can't wipe a newer one.
    conn_gen: AtomicU64,
    /// Pending request→response: seq → (socket generation, oneshot sender)
    pending: Mutex<HashMap<u64, (u64, oneshot::Sender<Result<String, String>>)>>,
    /// Monotonic sequence counter
    seq: AtomicU64,
    /// Registered PTY sessions (uid → info)
    sessions: Mutex<HashMap<String, SessionInfo>>,
    /// Last focused Hyperia window id.
    focused_window_id: Mutex<Option<u32>>,
    /// Whether a Hyperia window is the OS-foreground app (false → the human is in
    /// another app, e.g. Chrome). Set from the renderer's AppFocus messages.
    app_foreground: Mutex<bool>,
    /// Last AppFocus heartbeat (apps that send one every few seconds). Once seen,
    /// a missing heartbeat means Hyperia is NOT in front: a stale "in front" must
    /// never hold an agent's mail because a blur event was missed.
    app_focus_heartbeat: Mutex<Option<std::time::Instant>>,
    /// Serializes complete body/Enter transactions across legacy and retained transports.
    input_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    /// CREATE commands (Split/NewTab/OpenWebPane) held while the human decides on
    /// the create-consent prompt. Parity with held keys: approving EXECUTES the
    /// create instead of merely granting permission the agent must re-chase
    /// (before this, an approval after the ~8s inline wait did nothing).
    /// Key = requester label (one pending create per requester, matching the
    /// create-consent dedupe).
    held_creates: Mutex<HashMap<String, serde_json::Value>>,
    /// Create-consent decisions that arrived while the agent's request was
    /// STILL inside its inline wait — the human clicked before the 202/hold
    /// landed, so there was no held command to execute and no durable grant
    /// for the wait's authorize_create poll to see: the fast click used to
    /// cost the full 8s AND silently drop the command. (allow, when);
    /// consumed by the enforce_create poll, stale entries ignored.
    resolved_creates: Mutex<HashMap<String, (bool, std::time::Instant)>>,
    /// Capped, edge-triggered self idle-callbacks: when a pane goes running->idle,
    /// deliver the stored keys to it. Watched + fired by the idle-monitor task.
    idle_callbacks: Mutex<Vec<IdleCallback>>,
    /// Self-reported liveness: pane uid -> busy-until instant. A fresh entry means
    /// the agent (or its in-container monitor, e.g. nemesis8) says it's working —
    /// this OVERRIDES the screen heuristic and suppresses pokes. Lapses on TTL.
    liveness: Mutex<HashMap<String, std::time::Instant>>,
    /// Recurring pane pulses (the watchdog): re-inject a prompt on an interval,
    /// idle-gated or fixed. Watched + fired by the idle-monitor task.
    pulses: Mutex<Vec<Pulse>>,
    /// Per-pane idle-poke fire history (rolling RATE_WINDOW_SECS). Lives OUTSIDE
    /// IdleCallback because re-arming replaces the callback (fires reset to 0) —
    /// the rate must survive re-arms to catch a re-arm loop.
    idle_fire_log: Mutex<HashMap<String, Vec<std::time::Instant>>>,
    /// Panes whose idle pokes are suspended for rate abuse (pane -> unblock time).
    idle_blocked: Mutex<HashMap<String, std::time::Instant>>,
    /// Pending message-bus notices: pane uid -> state. Set when mail is addressed
    /// to a pane; the idle monitor delivers ONE coalesced "you've got mail" line
    /// the next time that pane is idle (never mid-turn), then clears it.
    msg_notify: Mutex<HashMap<String, MsgNotify>>,
    /// Per-session output subscribers: uid → list of senders waiting for PTY bytes
    output_subs: Mutex<HashMap<String, Vec<mpsc::UnboundedSender<Vec<u8>>>>>,
    /// Screen mirrors from the previous Electron link, by uid: (pid, screen).
    /// A pane that re-registers with the same pid gets its screen back instead
    /// of a blank one (an idle pane would otherwise read blank until it prints).
    parked_screens: Mutex<HashMap<String, (u32, ScreenBuffer)>>,
    /// Panes whose PID just changed on reconnect; stay blank until the new
    /// incarnation emits bytes instead of falling back to the prior PID's scrollback.
    replaced_incarnations: Mutex<std::collections::HashSet<String>>,
    /// Lume-backed per-shell log store (BM25 search + pickle-to-disk).
    lume: crate::lume_store::LumeStore,
    /// Cross-pane access consent ledger (pending prompts + active grants).
    perms: crate::perms::PermStore,
    /// Persistent external-agent identities (file-backed, survive restarts).
    identity: crate::identity::IdentityStore,
    /// OS pixel bounds per window id (from the renderer): {width,height,x,y}.
    /// Lets terminal_status report real window size + resize relative to it.
    window_bounds: Mutex<HashMap<u32, serde_json::Value>>,
    /// Agent TOKENS that bypass consent (Hyperia's OWN built-in agent — the
    /// ghost). Trust is by token, never by name (names are spoofable). The
    /// user configured this agent deliberately; prompting them to approve its
    /// every pane action is asking permission for the thing they just asked
    /// it to do. Populated at startup with the freshly-minted ghost token.
    trusted_agent_tokens: std::sync::Mutex<std::collections::HashSet<String>>,
}

impl Bridge {
    pub fn new() -> Self {
        Self::with_stores(crate::identity::IdentityStore::new(), crate::perms::PermStore::default())
    }

    pub(crate) fn with_stores(identity: crate::identity::IdentityStore, perms: crate::perms::PermStore) -> Self {
        for (child, parent, expires_ms) in identity.sessions.parent_pairs() {
            match parent {
                Some(parent) => perms.set_parent_until(&child, &parent, expires_ms),
                None => perms.remove_parent(&child),
            }
        }
        Self {
            inner: Arc::new(BridgeInner {
                cmd_tx: Mutex::new(None),
                conn_gen: AtomicU64::new(0),
                pending: Mutex::new(HashMap::new()),
                seq: AtomicU64::new(1),
                sessions: Mutex::new(HashMap::new()),
                focused_window_id: Mutex::new(None),
                // Unknown until the app says so: assume the human is elsewhere, so a
                // sidecar restart can't leave mail held behind a phantom focus.
                app_foreground: Mutex::new(false),
                app_focus_heartbeat: Mutex::new(None),
                input_locks: Mutex::new(HashMap::new()),
                held_creates: Mutex::new(HashMap::new()),
                resolved_creates: Mutex::new(HashMap::new()),
                idle_callbacks: Mutex::new(Vec::new()),
                liveness: Mutex::new(HashMap::new()),
                pulses: Mutex::new(load_pulses()),
                idle_fire_log: Mutex::new(HashMap::new()),
                idle_blocked: Mutex::new(HashMap::new()),
                msg_notify: Mutex::new(HashMap::new()),
                output_subs: Mutex::new(HashMap::new()),
                parked_screens: Mutex::new(HashMap::new()),
            replaced_incarnations: Mutex::new(std::collections::HashSet::new()),
                lume: crate::lume_store::LumeStore::new(),
                perms,
                identity,
                window_bounds: Mutex::new(HashMap::new()),
                trusted_agent_tokens: std::sync::Mutex::new(std::collections::HashSet::new()),
            }),
        }
    }

    /// Mark an agent TOKEN as consent-exempt (Hyperia's own built-in agent).
    pub fn trust_agent_token(&self, token: &str) {
        if token.is_empty() {
            return;
        }
        if let Ok(mut set) = self.inner.trusted_agent_tokens.lock() {
            set.insert(token.to_string());
        }
    }

    /// Is this caller a consent-exempt trusted agent (by token, never by name)?
    fn is_trusted_agent(&self, id: &crate::identity::CallerIdentity) -> bool {
        if let crate::identity::CallerIdentity::Agent { token, .. } = id {
            return self
                .inner
                .trusted_agent_tokens
                .lock()
                .map(|s| s.contains(token))
                .unwrap_or(false);
        }
        false
    }

    /// Access the lume store (per-shell log search, sticky search, persistence).
    pub fn lume(&self) -> crate::lume_store::LumeStore {
        self.inner.lume.clone()
    }

    /// Access the cross-pane permission ledger.
    pub fn perms(&self) -> &crate::perms::PermStore {
        &self.inner.perms
    }

    /// Access the persistent agent-identity store.
    pub fn identity(&self) -> &crate::identity::IdentityStore {
        &self.inner.identity
    }

    /// Resolve an `Authorization: Bearer` token to a caller identity. Checks
    /// persistent agent tokens first, then ephemeral pane tokens, else anonymous.
    pub async fn resolve_caller(&self, bearer: Option<&str>) -> crate::identity::CallerIdentity {
        use crate::identity::CallerIdentity;
        let token = match bearer {
            Some(t) if !t.trim().is_empty() => t.trim(),
            _ => return CallerIdentity::Anonymous,
        };
        if self.inner.identity.is_system(token) {
            return CallerIdentity::System;
        }
        if let Some(session) = self.inner.identity.sessions.by_token(token) {
            if session.parent_is_pane {
                return if self.inner.perms.has_pane_token(&session.parent).await {
                    CallerIdentity::Pane { pane: session.parent, token: token.into() }
                } else { CallerIdentity::Anonymous };
            }
        }
        if let Some(child) = self.inner.identity.resolve_child(token).await {
            return child;
        }
        if let Some(rec) = self.inner.identity.resolve(token).await {
            return CallerIdentity::Agent { name: rec.name, token: rec.token, label: None, scope: rec.scope };
        }
        if let Some(pane) = self.inner.perms.pane_for_token(token).await {
            return CallerIdentity::Pane { pane, token: token.to_string() };
        }
        CallerIdentity::Anonymous
    }

    /// Tab uid (root_tab_uid) a pane belongs to, if registered.
    pub async fn tab_of(&self, pane: &str) -> Option<String> {
        self.inner.sessions.lock().await.get(pane).map(|s| s.root_tab_uid.clone())
    }

    /// Tab-aware grant check: any-scope → every pane; pane-scope → that exact
    /// pane; tab-scope → any pane in the same tab as the grant's anchor pane.
    async fn caller_has_grant(&self, label: &str, target_pane: &str) -> bool {
        let grants = self.inner.perms.grants_for(label).await;
        if grants.is_empty() {
            return false;
        }
        let target_tab = self.tab_of(target_pane).await;
        for (scope, pane) in grants {
            match scope.as_str() {
                "any" => return true,
                "pane" => {
                    if pane == target_pane {
                        return true;
                    }
                }
                "tab" => {
                    if let Some(tt) = &target_tab {
                        if self.tab_of(&pane).await.as_deref() == Some(tt.as_str()) {
                            return true;
                        }
                    }
                }
                _ => {}
            }
        }
        false
    }

    /// Would `label` be allowed to drive `target_pane` by ownership or a live
    /// grant? Tab-aware — same logic `authorize_drive` uses — so the
    /// `/api/perms/check` endpoint can't diverge from real enforcement.
    pub async fn grant_allows(&self, label: &str, target_pane: &str) -> bool {
        let owned = self.inner.perms.owner_of(target_pane).await.as_deref() == Some(label);
        owned || self.caller_has_grant(label, target_pane).await
    }

    /// Decide whether `id` may drive `target_pane`. When enforcement is off this
    /// is always Allow (attribution-only). When on: a pane can't drive itself
    /// (RefuseHome); anonymous is SoftWalled; an identified caller that owns the
    /// pane or holds a live grant (pane/tab/any) is allowed; a recently-denied
    /// caller is told Denied (no re-prompt); otherwise NeedConsent.
    pub async fn authorize_drive(
        &self,
        id: &crate::identity::CallerIdentity,
        target_pane: &str,
    ) -> crate::perms::AuthDecision {
        use crate::identity::CallerIdentity;
        use crate::perms::AuthDecision;
        if !self.inner.perms.enforced() {
            return AuthDecision::Allow;
        }
        // Do NOT exempt trusted agents (Ghost) from driving other panes:
        // running shell commands in a user's open terminal pane bypasses
        // host_file_read/host_docker/host_exec gates, so Ghost must ask via
        // AgentToast before driving a pane it does not own.
        match id {
            CallerIdentity::System => AuthDecision::Allow,
            CallerIdentity::Pane { pane, .. } if pane == target_pane => AuthDecision::RefuseHome,
            CallerIdentity::Anonymous => AuthDecision::SoftWall,
            _ => {
                // Re-derive the verified pane slot so a rebound container keeps its grants.
                crate::messaging::refresh_slot(self, id).await;
                let label = id.principal_key();
                let owned =
                    self.inner.perms.owner_of(target_pane).await.as_deref() == Some(label.as_str());
                if owned || self.caller_has_grant(&label, target_pane).await {
                    AuthDecision::Allow
                } else if self.inner.perms.recently_denied(&label, target_pane).await {
                    AuthDecision::Denied
                } else {
                    AuthDecision::NeedConsent
                }
            }
        }
    }

    /// Decide whether `id` may CREATE a surface (pane/tab/window/web-pane/sticky).
    /// Create has no pane target, so it's gated on a per-agent create grant, not
    /// a pane/tab/any scope. System bypasses; anonymous is soft-walled; a live
    /// create grant allows (consuming a one-shot); a recent denial reports back.
    /// The denial/grant key is the sentinel pane `__create__`.
    pub async fn authorize_create(
        &self,
        id: &crate::identity::CallerIdentity,
    ) -> crate::perms::AuthDecision {
        use crate::identity::CallerIdentity;
        use crate::perms::AuthDecision;
        if !self.inner.perms.enforced() {
            return AuthDecision::Allow;
        }
        if self.is_trusted_agent(id) {
            return AuthDecision::Allow;
        }
        match id {
            CallerIdentity::System => AuthDecision::Allow,
            CallerIdentity::Anonymous => AuthDecision::SoftWall,
            _ => {
                let label = id.principal_key();
                if self.inner.perms.has_create(&label).await {
                    AuthDecision::Allow
                } else if self.inner.perms.recently_denied(&label, crate::perms::CREATE_KEY).await {
                    AuthDecision::Denied
                } else {
                    AuthDecision::NeedConsent
                }
            }
        }
    }

    /// Decide whether `id` may use a named capability (files / settings /
    /// web_eval / manage / ...). Mirrors authorize_create: system bypasses,
    /// anonymous is soft-walled, a held capability allows, a recent denial
    /// reports back, otherwise NeedConsent.
    pub async fn authorize_capability(
        &self,
        id: &crate::identity::CallerIdentity,
        cap: &str,
    ) -> crate::perms::AuthDecision {
        use crate::identity::CallerIdentity;
        use crate::perms::AuthDecision;
        if !self.inner.perms.enforced() {
            return AuthDecision::Allow;
        }
        let requires_explicit_consent = matches!(
            cap,
            "host_file_read"
                | "host_file_write"
                | "host_docker"
                | "host_exec"
                | "web_eval"
                | "web_raw_source"
        );
        if self.is_trusted_agent(id) && !requires_explicit_consent {
            return AuthDecision::Allow;
        }
        match id {
            CallerIdentity::System => AuthDecision::Allow,
            CallerIdentity::Anonymous => AuthDecision::SoftWall,
            _ => {
                let label = id.principal_key();
                if self.inner.perms.has_cap(&label, cap).await {
                    AuthDecision::Allow
                } else if self.inner.perms.recently_denied(&label, &format!("cap:{cap}")).await {
                    AuthDecision::Denied
                } else {
                    AuthDecision::NeedConsent
                }
            }
        }
    }

    /// The active pane of the focused window — context for the create toast.
    pub async fn focused_pane(&self) -> Option<String> {
        let focused = *self.inner.focused_window_id.lock().await;
        let sessions = self.inner.sessions.lock().await;
        sessions
            .iter()
            .find(|(_, s)| Some(s.window_id) == focused && s.pane_active)
            .map(|(uid, _)| uid.clone())
    }

    /// Record whether a Hyperia window is the OS-foreground app (false → the
    /// human is in another application).
    pub async fn set_app_foreground(&self, foreground: bool) {
        *self.inner.app_foreground.lock().await = foreground;
    }

    /// Hyperia is the OS-foreground app: the last report said so and, if the app
    /// sends heartbeats, one arrived recently.
    pub async fn hyperia_foreground(&self) -> bool {
        let fg = *self.inner.app_foreground.lock().await;
        let hb = *self.inner.app_focus_heartbeat.lock().await;
        fg && hb.is_none_or(|t| t.elapsed() < std::time::Duration::from_secs(8))
    }

    /// Where the human's keyboard is right now — the active pane of the focused
    /// window, how long since they touched it, and whether Hyperia is the
    /// foreground app. Lets a focus caller see if forcing would steal the view.
    pub async fn human_focus_report(&self) -> serde_json::Value {
        let focused_win = *self.inner.focused_window_id.lock().await;
        let app_foreground = self.hyperia_foreground().await;
        let sessions = self.inner.sessions.lock().await;
        let here = sessions
            .iter()
            .find(|(_, s)| Some(s.window_id) == focused_win && s.pane_active);
        match here {
            Some((uid, s)) => serde_json::json!({
                "hyperia_foreground": app_foreground,
                "window": s.window_id,
                "tab": s.tab_name,
                "pane": s.shell_name,
                "paneId": uid,
                "secs_since_active": s.last_user_activity.map(|t| t.elapsed().as_secs()),
            }),
            None => serde_json::json!({
                "hyperia_foreground": app_foreground,
                "note": "no active pane resolved for the focused window",
            }),
        }
    }

    /// Hold a CREATE command (Split/NewTab/OpenWebPane bridge json) pending the
    /// human's create-consent decision. Approval executes it (take_create);
    /// denial drops it. Overwrites any prior held create for the requester.
    pub async fn hold_create(&self, requester_label: &str, cmd: serde_json::Value) {
        self.inner.held_creates.lock().await.insert(requester_label.to_string(), cmd);
    }

    /// Take (remove + return) the held create command for a requester — called
    /// when the human resolves the create-consent prompt.
    pub async fn take_create(&self, requester_label: &str) -> Option<serde_json::Value> {
        self.inner.held_creates.lock().await.remove(requester_label)
    }

    /// Record the human's create decision for a requester whose command was NOT
    /// held yet — they clicked before the agent's inline wait gave up. The
    /// agent's in-flight enforce_create poll consumes it within 500ms.
    pub async fn resolve_create_early(&self, requester_label: &str, allow: bool) {
        self.inner
            .resolved_creates
            .lock()
            .await
            .insert(requester_label.to_string(), (allow, std::time::Instant::now()));
    }

    /// Consume a fresh (<60s) early create decision for this requester.
    pub async fn take_resolved_create(&self, requester_label: &str) -> Option<bool> {
        let mut m = self.inner.resolved_creates.lock().await;
        match m.remove(requester_label) {
            Some((allow, t)) if t.elapsed().as_secs() < 60 => Some(allow),
            _ => None,
        }
    }

    /// Arm a one-shot (capped) idle callback for a pane — the caller's OWN pane.
    /// Replaces any existing callback for that pane (one per pane). Lifetime is
    /// hard-capped at 1h and fires at 5. Returns (new id, replaced id) so the
    /// caller can be TOLD it replaced — an agent that saw only fresh ids
    /// concluded callbacks stack and panicked about phantom pokes. Refuses while
    /// the pane is rate-suspended.
    pub async fn register_idle_callback(
        &self,
        pane: &str,
        keys: &str,
        max_lifetime_secs: u64,
        max_fires: u32,
        creator: &str,
    ) -> Result<(String, Option<String>), String> {
        {
            let mut blocked = self.inner.idle_blocked.lock().await;
            blocked.retain(|_, until| std::time::Instant::now() < *until);
            if let Some(until) = blocked.get(pane) {
                let mins =
                    until.saturating_duration_since(std::time::Instant::now()).as_secs() / 60 + 1;
                return Err(format!(
                    "REFUSED: idle pokes for this pane are suspended (~{mins} min left) after {RATE_BLOCK_AT} fires inside {} minutes. When the block clears, re-arm pane_on_idle further out — fewer fires with a longer horizon — or, for a timed check, use sticky_note_run with target='pane' on your own pane (a human approves it once).",
                    RATE_WINDOW_SECS / 60
                ));
            }
        }
        let life = max_lifetime_secs.clamp(1, 3600);
        let fires_cap = max_fires.clamp(1, 5);
        let id = format!(
            "cb_{}",
            self.inner.seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let cb = IdleCallback {
            id: id.clone(),
            pane: pane.to_string(),
            keys: keys.to_string(),
            expires_at: std::time::Instant::now() + std::time::Duration::from_secs(life),
            max_fires: fires_cap,
            fires: 0,
            // The caller is active right now (it just made this call), so arm as
            // if we've already seen 'running' — the NEXT idle fires.
            running_seen: true,
            last_fire: None,
            creator: creator.to_string(),
        };
        let mut cbs = self.inner.idle_callbacks.lock().await;
        let replaced = cbs.iter().find(|c| c.pane == pane).map(|c| c.id.clone());
        cbs.retain(|c| c.pane != pane);
        cbs.push(cb);
        Ok((id, replaced))
    }

    /// Arm a coalesced, idle-gated "you've got mail" notice for a pane (called
    /// when a bus message is addressed to it).
    ///
    /// Coalescing policy (epic #162 bug R):
    /// At most ONE outstanding notice per pane. If a notice has already been
    /// delivered and the agent hasn't run msg_check/msg_inbox since, do NOT
    /// re-arm or send another notice. A later notice happens only after the agent
    /// has checked and new mail arrives.
    pub async fn arm_msg_notify(&self, pane: &str) {
        if pane.is_empty() {
            return;
        }
        let now = std::time::Instant::now();
        let mut m = self.inner.msg_notify.lock().await;
        let e = m.entry(pane.to_string()).or_insert_with(|| MsgNotify {
            pending: false,
            delivered: false,
            armed_at: now,
            last_fire: None,
        });
        e.arm(now);
    }

    /// Clear the delivered flag when an agent runs msg_check or msg_inbox.
    /// Allows a subsequent notice to be armed when NEW mail arrives (epic #162 bug R).
    pub async fn clear_msg_notify_delivered(&self, pane: &str) {
        if pane.is_empty() {
            return;
        }
        let mut m = self.inner.msg_notify.lock().await;
        if let Some(e) = m.get_mut(pane) {
            e.on_mailbox_checked();
        }
    }

    /// Record a self-reported liveness pulse. busy=true marks the pane busy until
    /// now+ttl (overrides the screen heuristic); busy=false clears it (let the
    /// screen decide, so a pending callback can fire). TTL clamped to a sane window.
    pub async fn set_liveness(&self, pane: &str, busy: bool, ttl_secs: u64) {
        let mut lv = self.inner.liveness.lock().await;
        if busy {
            let ttl = ttl_secs.clamp(1, 120);
            lv.insert(
                pane.to_string(),
                std::time::Instant::now() + std::time::Duration::from_secs(ttl),
            );
        } else {
            lv.remove(pane);
        }
    }

    /// Whether the pane has a non-expired self-reported busy pulse.
    async fn pane_self_busy(&self, pane: &str) -> bool {
        let lv = self.inner.liveness.lock().await;
        lv.get(pane).map(|t| *t > std::time::Instant::now()).unwrap_or(false)
    }

    /// Register a recurring pulse on a pane. Clamps interval (>=20s) and lifetime
    /// (<=1h). One pulse per PANE — re-setting the same pane replaces its pulse;
    /// other panes in the tab keep theirs. Returns the id.
    #[allow(clippy::too_many_arguments)]
    pub async fn register_pulse(
        &self,
        window: u32,
        tab: &str,
        pane: &str,
        target_label: &str,
        keys: &str,
        interval_secs: u64,
        idle_only: bool,
        submit: bool,
        max_lifetime_secs: u64,
        max_fires: Option<u32>,
        creator: &str,
    ) -> String {
        let interval = interval_secs.max(20);
        let life = max_lifetime_secs.clamp(1, 3600);
        let now = now_unix();
        let id = format!(
            "pulse_{}",
            self.inner.seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let p = Pulse {
            id: id.clone(),
            window,
            tab: tab.to_string(),
            target_label: target_label.to_string(),
            // Target the SPECIFIC pane it was set on (re-resolved to the tab's
            // active pane only if this one's session later dies — see the monitor).
            pane: pane.to_string(),
            keys: keys.to_string(),
            interval_secs: interval,
            idle_only,
            submit,
            created_at_unix: now,
            expires_at_unix: now + life,
            max_fires,
            fires: 0,
            paused: false,
            last_fire_unix: now, // wait one interval before the first fire
            creator: creator.to_string(),
        };
        {
            let mut pulses = self.inner.pulses.lock().await;
            // Replace only a pulse on THIS pane: same live uid, or same
            // (window, tab, display name) — the restart-stable identity a dead
            // pane's pulse re-binds through. Other panes' pulses are kept.
            pulses.retain(|x| {
                !(x.pane == pane
                    || (x.window == window && x.tab == tab && x.target_label == target_label))
            });
            pulses.push(p);
        }
        self.persist_pulses().await;
        id
    }

    /// Clear pulses AND idle callbacks by id (pulse_N / cb_N) or by (current)
    /// target pane uid. Returns how many removed. Accepting cb_ ids matters:
    /// an agent trying to kill its pane_on_idle pokes reaches for
    /// pane_pulse_clear first (observed live) — a cleared:0 dead-end left it
    /// convinced the pokes were uncancellable.
    pub async fn clear_pulse(&self, id_or_pane: &str) -> usize {
        let cleared_cbs = {
            let mut cbs = self.inner.idle_callbacks.lock().await;
            let before = cbs.len();
            cbs.retain(|c| c.id != id_or_pane && c.pane != id_or_pane);
            before - cbs.len()
        };
        let n = {
            let mut pulses = self.inner.pulses.lock().await;
            let before = pulses.len();
            pulses.retain(|p| p.id != id_or_pane && p.pane != id_or_pane);
            before - pulses.len()
        } + cleared_cbs;
        if n > 0 {
            self.persist_pulses().await;
        }
        n
    }

    /// Pause/resume a pulse by id. Returns true if found.
    pub async fn pause_pulse(&self, id: &str, paused: bool) -> bool {
        let found = {
            let mut pulses = self.inner.pulses.lock().await;
            if let Some(p) = pulses.iter_mut().find(|p| p.id == id) {
                p.paused = paused;
                true
            } else {
                false
            }
        };
        if found {
            self.persist_pulses().await;
        }
        found
    }

    /// Persist all pulses to disk (best-effort).
    async fn persist_pulses(&self) {
        let json = {
            let pulses = self.inner.pulses.lock().await;
            serde_json::to_string_pretty(&*pulses).unwrap_or_else(|_| "[]".to_string())
        };
        let path = pulse_store_path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&path, json);
    }

    /// Snapshot of active pulses for the status endpoint.
    pub async fn pulse_status(&self) -> serde_json::Value {
        let now = now_unix();
        let pulses = self.inner.pulses.lock().await;
        let list: Vec<serde_json::Value> = pulses
            .iter()
            .map(|p| {
                serde_json::json!({
                    "id": p.id,
                    "pane": p.pane,
                    "target": p.target_label,
                    "window": p.window,
                    "tab": p.tab,
                    "interval_secs": p.interval_secs,
                    "idle_only": p.idle_only,
                    "paused": p.paused,
                    "fires": p.fires,
                    "max_fires": p.max_fires,
                    "secs_until_expiry": p.expires_at_unix.saturating_sub(now),
                    "secs_since_fire": now.saturating_sub(p.last_fire_unix),
                    "creator": p.creator,
                })
            })
            .collect();
        serde_json::json!({ "pulses": list })
    }

    /// Whether the human touched this pane within the last 15s (don't poke over them).
    async fn user_active_recently(&self, uid: &str) -> bool {
        let sessions = self.inner.sessions.lock().await;
        sessions
            .get(uid)
            .and_then(|s| s.last_user_activity)
            .map(|t| t.elapsed().as_secs() < 15)
            .unwrap_or(false)
    }

    /// Classify a live pane and decide `pane_send` vs a mail notice.
    ///
    /// Does not write to the PTY and does not read or update held approvals.
    /// `None` when `uid` is not a registered session. Alt-screen stays `None`
    /// until the renderer reports the buffer type.
    pub async fn classification_for(&self, uid: &str) -> Option<DeliveryCandidate> {
        let (
            pid,
            shell_binary,
            shell_has_integration,
            shell_state,
            shell_app_name,
            shell_app_cmdline,
            window_id,
            pane_active,
            tab_active,
            last_user_activity,
        ) = {
            let sessions = self.inner.sessions.lock().await;
            let info = sessions.get(uid)?;
            (
                info.pid,
                info.name.clone(),
                info.shell_has_integration,
                info.shell_state.clone(),
                info.shell_app
                    .as_ref()
                    .map(|app| app.name.clone())
                    .unwrap_or_default(),
                info.shell_app
                    .as_ref()
                    .map(|app| app.cmdline.clone())
                    .unwrap_or_default(),
                info.window_id,
                info.pane_active,
                info.tab_active,
                info.last_user_activity,
            )
        };
        let obs = pane_class::observe_process_cached(pid).await;
        let evidence = ClassEvidence {
            pid,
            process_alive: obs.alive,
            shell_binary,
            foreground_name: obs.foreground_name,
            foreground_cmdline: obs.foreground_cmdline,
            foreground_chain: obs.foreground_chain,
            shell_has_integration,
            shell_state,
            shell_app_name,
            shell_app_cmdline,
            alt_screen: None,
            process_ambiguous: obs.ambiguous,
        };
        let classification = pane_class::classify(&evidence);
        let focused_window = *self.inner.focused_window_id.lock().await;
        let hyperia_foreground = self.hyperia_foreground().await;
        let actively_typed = last_user_activity
            .map(|t| t.elapsed().as_secs() < 15)
            .unwrap_or(false);
        // Clicked or typed in recently; a pane left selected while the human is away stops blocking.
        let present = last_user_activity.is_some_and(|t| t.elapsed() < FOCUS_IDLE_RELEASE);
        let focus = FocusFacts {
            // Same rule as main's paneProtected: the pane must be on the showing tab.
            pane_is_keyboard_focus: present && focused_window == Some(window_id) && pane_active && tab_active,
            hyperia_foreground,
            actively_typed,
        };
        Some(pane_class::decide(classification, focus))
    }

    /// True only for a supported agent confirmed by the shared foreground classifier.
    /// Attribution is prose; never prefix a shell command with it.
    pub async fn is_agent_pane(&self, uid: &str) -> bool {
        self.classification_for(uid).await
            .is_some_and(|candidate| candidate.classification.accepts_direct_input())
    }

    /// The friendly display name (shell_name) of a pane, for attribution headers.
    pub async fn pane_display_name(&self, uid: &str) -> Option<String> {
        let sessions = self.inner.sessions.lock().await;
        sessions
            .get(uid)
            .map(|s| s.shell_name.clone())
            .filter(|n| !n.is_empty())
    }

    /// True when no renderer windows are registered (no live sessions at all).
    /// Used by the zero-window recovery path: consent prompts render inside a
    /// Hyperia window, so with none open a create-consent request can never be
    /// approved and would deadlock (bug_1a03461105e).
    pub async fn has_no_windows(&self) -> bool {
        self.inner.sessions.lock().await.is_empty()
    }

    /// The (window_id, tab_name) a pane lives in — for restart-stable pulse
    /// addressing (a pulse re-binds to the tab's current active pane each tick).
    pub async fn pane_window_tab(&self, uid: &str) -> Option<(u32, String)> {
        let sessions = self.inner.sessions.lock().await;
        sessions.get(uid).map(|s| (s.window_id, s.tab_name.clone()))
    }

    /// Whether a live session exists for this uid.
    async fn has_session(&self, uid: &str) -> bool {
        self.inner.sessions.lock().await.contains_key(uid)
    }

    /// One idle-monitor tick: classify each watched pane and fire any callback
    /// whose pane just went running->idle. Edge-triggered, capped, expiring.
    pub async fn idle_monitor_tick(&self) {
        // Re-bind each active pulse to its tab's CURRENT active pane: an agent
        // restart gives a new uid, but the tab is stable. This keeps pulses alive
        // across pane/agent restarts and a Hyperia restart (window+tab persisted).
        let pulse_targets: Vec<(String, u32, String, String)> = {
            let pulses = self.inner.pulses.lock().await;
            pulses
                .iter()
                .filter(|p| !p.paused)
                .map(|p| (p.id.clone(), p.window, p.tab.clone(), p.target_label.clone()))
                .collect()
        };
        for (id, window, tab, target_label) in &pulse_targets {
            // Keep the SPECIFIC pane the pulse was set on while its session is
            // alive (so a split's pulse hits the right pane, not the tab's active
            // one). Only re-bind to the tab's active pane when the cached pane is
            // empty or its session has died (agent/Hyperia restart).
            let cached = {
                let pulses = self.inner.pulses.lock().await;
                pulses.iter().find(|p| &p.id == id).map(|p| p.pane.clone()).unwrap_or_default()
            };
            if !cached.is_empty() && self.has_session(&cached).await {
                continue;
            }
            if let Some(uid) = self
                .resolve_pane_uid(Some(*window), Some(tab.as_str()), Some(target_label.as_str()))
                .await
            {
                let mut pulses = self.inner.pulses.lock().await;
                if let Some(p) = pulses.iter_mut().find(|p| &p.id == id) {
                    p.pane = uid;
                }
            }
        }

        // Snapshot watched panes (don't hold the callbacks lock across awaits).
        let panes: Vec<String> = {
            let cbs = self.inner.idle_callbacks.lock().await;
            let pulses = self.inner.pulses.lock().await;
            let notif = self.inner.msg_notify.lock().await;
            let mut v: Vec<String> = cbs.iter().map(|c| c.pane.clone()).collect();
            v.extend(pulses.iter().filter(|p| !p.paused).map(|p| p.pane.clone()));
            v.extend(notif.iter().filter(|(_, n)| n.pending && !n.delivered).map(|(p, _)| p.clone()));
            v.sort();
            v.dedup();
            v
        };
        if panes.is_empty() {
            return;
        }

        // Classify each pane by whether it's safe to re-poke:
        //   running — self-reported busy, OR the view emitted PTY output recently
        //             (a thinking/streaming agent keeps producing bytes). Not idle.
        //   human   — the human was active in this pane recently. NEVER poke.
        //   idle    — no self-busy, no human, and the view has been SILENT for
        //             >= IDLE_STALE_SECS. A parked agent/shell prompt emits nothing
        //             (xterm's cursor blink is client-side), so it goes stale.
        // This replaces the old screen-text heuristic (classify_screen_kind), which
        // mis-read a working agent as "idle" and made the pulse false-fire.
        const IDLE_STALE_SECS: u64 = 10;
        let mut kinds: HashMap<String, String> = HashMap::new();
        for pane in &panes {
            let kind = if self.pane_self_busy(pane).await {
                "running".to_string()
            } else if self.user_active_recently(pane).await {
                "human".to_string()
            } else {
                let stale = {
                    let sessions = self.inner.sessions.lock().await;
                    sessions
                        .get(pane)
                        .and_then(|s| s.last_output_at)
                        .map(|t| t.elapsed().as_secs() >= IDLE_STALE_SECS)
                        .unwrap_or(false) // never seen output → don't assume idle
                };
                if stale { "idle".to_string() } else { "running".to_string() }
            };
            kinds.insert(pane.clone(), kind);
        }

        let now = std::time::Instant::now();
        // (pane, keys, Some(creator) => pulse [attribute] / None => callback [self], submit?)
        let mut to_fire: Vec<(String, String, Option<String>, bool)> = Vec::new();

        // Idle callbacks — edge-triggered (running->idle), one fire per edge.
        {
            let mut cbs = self.inner.idle_callbacks.lock().await;
            let mut fire_log = self.inner.idle_fire_log.lock().await;
            let mut blocked = self.inner.idle_blocked.lock().await;
            blocked.retain(|_, until| now < *until);
            for c in cbs.iter_mut() {
                match kinds.get(&c.pane).map(|s| s.as_str()).unwrap_or("unknown") {
                    "running" => c.running_seen = true,
                    "idle" => {
                        if blocked.contains_key(&c.pane) {
                            continue; // suspended — the block notice already said why
                        }
                        // Throttle: an edge inside the cooldown is deferred, not
                        // consumed — running_seen stays set, so a pane that is
                        // STILL idle once the cooldown clears gets its poke then.
                        let cooled = c
                            .last_fire
                            .map(|t| t.elapsed().as_secs() >= CALLBACK_COOLDOWN_SECS)
                            .unwrap_or(true);
                        if c.running_seen && cooled {
                            // Rate escalation across re-arms: warn inside the poke,
                            // then suspend the pane's idle pokes for an hour.
                            let log = fire_log.entry(c.pane.clone()).or_default();
                            log.retain(|t| t.elapsed().as_secs() < RATE_WINDOW_SECS);
                            log.push(now);
                            let n = log.len();
                            if n >= RATE_BLOCK_AT {
                                blocked.insert(
                                    c.pane.clone(),
                                    now + std::time::Duration::from_secs(RATE_BLOCK_SECS),
                                );
                                to_fire.push((
                                    c.pane.clone(),
                                    format!(
                                        "[Hyperia] Idle pokes for this pane hit {n} in {} minutes and are now SUSPENDED for 1 hour — this is the last one, and pane_on_idle re-arms will be refused until the block clears. When you are back, schedule further out instead of re-arming in a loop: fewer pokes with a longer horizon, or sticky_note_run with target='pane' on your own pane for a timed reminder (a human approves it once).",
                                        RATE_WINDOW_SECS / 60
                                    ),
                                    None,
                                    true,
                                ));
                                c.fires = c.max_fires; // consumed — retain() drops it below
                            } else {
                                let keys = if n >= RATE_WARN_AT {
                                    format!(
                                        "{}\n[Hyperia rate warning] This is idle poke {n} in {} minutes for this pane. Reschedule instead of re-arming hot — a longer horizon, fewer fires, or a sticky_note_run pane target on your own pane — because at {RATE_BLOCK_AT} pokes in the window, idle pokes are cut off for 1 hour.",
                                        c.keys,
                                        RATE_WINDOW_SECS / 60
                                    )
                                } else {
                                    c.keys.clone()
                                };
                                to_fire.push((c.pane.clone(), keys, None, true));
                                c.fires += 1;
                            }
                            c.running_seen = false;
                            c.last_fire = Some(now);
                        }
                    }
                    _ => {}
                }
            }
            cbs.retain(|c| now < c.expires_at && c.fires < c.max_fires);
        }

        // Pulses — interval-gated. idle_only fires only when idle; otherwise fires
        // when not human/dialog/running. Never fires while the human is active.
        let now_u = now_unix();
        let mut pulses_changed = false;
        {
            let mut pulses = self.inner.pulses.lock().await;
            let before = pulses.len();
            for p in pulses.iter_mut() {
                if p.paused || p.pane.is_empty() {
                    continue;
                }
                if now_u.saturating_sub(p.last_fire_unix) < p.interval_secs {
                    continue;
                }
                let kind = kinds.get(&p.pane).map(|s| s.as_str()).unwrap_or("unknown");
                let ok = if p.idle_only {
                    // idle-gated: only re-poke a stalled pane (silent >= 10s).
                    kind == "idle"
                } else {
                    // fixed-interval: fire every interval regardless of staleness,
                    // but still NEVER over the human (focus-never-steal hard rule).
                    kind != "human"
                };
                if ok {
                    to_fire.push((p.pane.clone(), p.keys.clone(), Some(p.creator.clone()), p.submit));
                    p.last_fire_unix = now_u;
                    p.fires += 1;
                    pulses_changed = true;
                }
            }
            pulses.retain(|p| {
                now_u < p.expires_at_unix && p.max_fires.map(|m| p.fires < m).unwrap_or(true)
            });
            if pulses.len() != before {
                pulses_changed = true;
            }
        }
        if pulses_changed {
            self.persist_pulses().await;
        }

        // Mail notices protect human focus but do not wait for agent output silence.
        // Mail notices protect human focus but do not wait for agent output silence.
        // Keep at most ONE outstanding notice per pane; rate-limit to ~60s (epic #162 bug R).
        let notify_candidates: Vec<(String, std::time::Instant)> = {
            let already: HashSet<String> = to_fire.iter().map(|(p, _, _, _)| p.clone()).collect();
            let notif = self.inner.msg_notify.lock().await;
            notif.iter().filter(|(pane, st)| !already.contains(*pane) && st.can_fire(now, MSG_NOTIFY_COOLDOWN_SECS))
                .map(|(pane, st)| (pane.clone(), st.armed_at)).collect()
        };
        for (pane, armed_at) in notify_candidates {
            let Some(candidate) = self.classification_for(&pane).await else { continue };
            let held_key = crate::held_input::mail_key(&pane);
            let released = crate::held_input::HELD.lock().await.released(&held_key, now);
            // Suppressed for focus: the window asks "Deliver now?" instead of waiting silently.
            let focus_held = candidate.focus_protected && matches!(candidate.notice, NoticeDisposition::Suppress { .. });
            if !matches!(candidate.notice, NoticeDisposition::Arm { .. }) && !(focus_held && released) {
                if focus_held {
                    self.hold_mail_notice(&pane, &held_key, now).await;
                }
                continue;
            }
            let (unread, latest) = match crate::messaging::unread_for_pane(self, &pane).await {
                Ok(found) => found,
                Err(_) => continue, // Do not consume a notice on storage failure.
            };
            let mut consumed = unread == 0;
            if unread > 0 {
                let pid = self.inner.sessions.lock().await.get(&pane).map(|s| s.pid).unwrap_or(0);
                let pane_name = self.pane_display_name(&pane).await;
                let has_bound_agent = crate::messaging::context()
                    .ok()
                    .and_then(|s| s.bindings.agent_for_pane(&pane))
                    .is_some();
                let sender_name = self.mail_sender_name(latest.as_ref()).await;
                let notice = mail_notice_for_pane(
                    latest.as_ref().map(|m| NoticeMail {
                        from_name: &sender_name,
                        from_pane: &m.from_pane,
                        ts_ms: m.ts,
                        subject: &m.subject,
                    }),
                    unread,
                    &pane,
                    pane_name.as_deref(),
                    has_bound_agent,
                );
                let response = self.guarded_input(&pane, serde_json::json!({
                    "type": "GuardedInput", "uid": pane, "pid": pid,
                    "text": notice, "submit": true, "agent": true, "released": released,
                })).await;
                let definitely_not_sent = matches!(&response, Err(error)
                    if error == NO_CLIENT || error == NOT_SENT_DISCONNECTED);
                if definitely_not_sent { continue; }
                let parsed = match &response {
                    Ok(body) => serde_json::from_str::<serde_json::Value>(body).map_err(|_| format!("non-JSON reply: {body:.200}")),
                    Err(error) => Err(error.clone()),
                };
                match parsed {
                    Ok(result) if result["state"] == "submitted" || result["state"] == "indeterminate" => consumed = true,
                    Ok(result) if result["state"] == "deferred" || result["state"] == "failed" => {},
                    other => {
                        // Unknown transport result may follow a successful write: never replay blindly.
                        consumed = true;
                        let detail = match other { Err(e) => e, Ok(v) => format!("unexpected reply: {v}") };
                        tracing::warn!("Mail notice outcome indeterminate for pane {pane}: {detail}");
                    }
                }
            }
            if consumed {
                self.clear_held_mail(&pane, &held_key).await;
                let mut notif = self.inner.msg_notify.lock().await;
                if let Some(st) = notif.get_mut(&pane) {
                    if st.armed_at == armed_at {
                        if unread > 0 {
                            st.record_fire(now);
                        } else {
                            st.pending = false;
                        }
                    }
                }
            }
        }
        {
            let mut notif = self.inner.msg_notify.lock().await;
            notif.retain(|_, st| st.pending || st.delivered || st.armed_at.elapsed().as_secs() < MSG_NOTIFY_TTL_SECS);
        }

        // Retire orphaned lock entries only when no transaction or waiter owns the Arc.
        let live: std::collections::HashSet<String> = self.inner.sessions.lock().await.keys().cloned().collect();
        self.inner.input_locks.lock().await.retain(|pane, lock| live.contains(pane) || Arc::strong_count(lock) > 1);

        // Internal pulses/callbacks share guarded input; never infer submission from screen text.
        for (pane, keys, from_creator, submit) in to_fire {
            let is_agent = self.is_agent_pane(&pane).await;
            let payload = match &from_creator {
                Some(creator) if is_agent => format!("[Hyperia auto-poke — automated re-nudge because this pane looked idle (armed by {creator}); NOT a person messaging you. Stop it: pane_pulse_clear this pane. Details: the Hyperia MCP server instructions.]
{keys}"),
                _ => keys,
            };
            let notice = self.deliver_keys(&pane, &payload, submit).await;
            if notice.starts_with("warning") {
                tracing::warn!(target: "pulse", "fire into {pane}: {notice}");
            }
        }
    }

    /// Fire-and-forget a JSON message to Electron (no seq, no response wait).
    /// Used for sidecar-initiated pushes the renderer handles out-of-band
    /// (e.g. permission prompts, which reply over HTTP rather than the WS).
    /// Display name for a mail's sender: its live pane name, else its label.
    async fn mail_sender_name(&self, latest: Option<&crate::msgbus::mailbox::MessageEnvelope>) -> String {
        let Some(m) = latest else { return String::new() };
        let name = match m.from_pane.as_str() {
            "" => None,
            uid => self.pane_display_name(uid).await,
        };
        name.unwrap_or_else(|| m.from_label.clone())
    }

    /// The human is in `pane` with unread mail: show the window's "Deliver now"
    /// toast once. Mail the agent already read closes it instead.
    async fn hold_mail_notice(&self, pane: &str, key: &str, now: std::time::Instant) {
        // Already showing: don't re-read the mailbox every tick.
        if crate::held_input::HELD.lock().await.contains(key) { return; }
        let (unread, latest) = match crate::messaging::unread_for_pane(self, pane).await {
            Ok(found) => found,
            Err(_) => return,
        };
        if unread == 0 {
            self.clear_held_mail(pane, key).await;
            return;
        }
        if !crate::held_input::HELD.lock().await.hold(key, pane, now) { return; }
        let from = self.mail_sender_name(latest.as_ref()).await;
        let subject = latest.as_ref().map(|m| m.subject.as_str()).unwrap_or_default();
        let count = if unread == 1 { "1 message".to_string() } else { format!("{unread} messages") };
        let preview = match crate::held_input::preview(subject) {
            s if s.is_empty() => count,
            s => format!("{count} · {s}"),
        };
        let sent = self.notify(serde_json::json!({
            "type": "InputHeld", "opId": key, "pane": pane, "kind": "mail",
            "from": if from.is_empty() { "Mail".to_string() } else { from }, "preview": preview,
        })).await;
        if sent.is_err() {
            crate::held_input::HELD.lock().await.forget(key);
        }
    }

    async fn clear_held_mail(&self, pane: &str, key: &str) {
        if crate::held_input::HELD.lock().await.forget(key) {
            let _ = self.notify(serde_json::json!({"type": "InputHeldCleared", "opId": key, "pane": pane})).await;
        }
    }

    pub async fn notify(&self, msg: serde_json::Value) -> Result<(), String> {
        let guard = self.inner.cmd_tx.lock().await;
        match guard.as_ref() {
            Some(sender) => sender
                .send(msg.to_string())
                .map_err(|_| "Electron disconnected".to_string()),
            None => Err("No Electron client connected".into()),
        }
    }

    #[cfg(test)]
    pub(crate) async fn test_notifications(&self) -> mpsc::UnboundedReceiver<String> {
        let (sender, receiver) = mpsc::unbounded_channel();
        *self.inner.cmd_tx.lock().await = Some(sender);
        receiver
    }

    /// Whether an Electron client is connected.
    #[allow(dead_code)]
    pub async fn is_connected(&self) -> bool {
        self.inner.cmd_tx.lock().await.is_some()
    }

    /// Get mutable access to sessions for direct updates.
    pub async fn sessions(&self) -> tokio::sync::MutexGuard<'_, HashMap<String, SessionInfo>> {
        self.inner.sessions.lock().await
    }

    /// Send a command to Electron and wait for the ToolResult response.
    /// Automatically assigns a sequence number. Times out after 10s.
    pub async fn send_command(&self, mut msg: serde_json::Value) -> Result<String, String> {
        let seq = self.inner.seq.fetch_add(1, Ordering::Relaxed);
        msg["seq"] = serde_json::json!(seq);

        let (tx, rx) = oneshot::channel();

        // Register + send under the cmd_tx lock so the entry is tagged with the
        // socket it actually went out on (a detach fails exactly those).
        {
            let guard = self.inner.cmd_tx.lock().await;
            let Some(sender) = guard.as_ref() else {
                return Err(NO_CLIENT.into());
            };
            let gen = self.inner.conn_gen.load(Ordering::SeqCst);
            self.inner.pending.lock().await.insert(seq, (gen, tx));
            if sender.send(msg.to_string()).is_err() {
                self.inner.pending.lock().await.remove(&seq);
                return Err(NOT_SENT_DISCONNECTED.into());
            }
        }

        match tokio::time::timeout(SEND_COMMAND_TIMEOUT, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(LINK_LOST.into()),
            Err(_) => {
                self.inner.pending.lock().await.remove(&seq);
                Err("Timeout waiting for Electron response".into())
            }
        }
    }

    /// Install a new Electron socket's outgoing channel; returns its generation.
    async fn attach_client(&self, sender: mpsc::UnboundedSender<String>) -> u64 {
        let mut guard = self.inner.cmd_tx.lock().await;
        let gen = self.inner.conn_gen.fetch_add(1, Ordering::SeqCst) + 1;
        *guard = Some(sender);
        gen
    }

    /// Fail every command still waiting on socket `gen`. Returns how many.
    async fn fail_pending(&self, gen: u64, reason: &str) -> usize {
        let mut pending = self.inner.pending.lock().await;
        let seqs: Vec<u64> = pending.iter().filter(|(_, (g, _))| *g == gen).map(|(s, _)| *s).collect();
        for seq in &seqs {
            if let Some((_, tx)) = pending.remove(seq) {
                let _ = tx.send(Err(reason.to_string()));
            }
        }
        seqs.len()
    }

    /// Read the vt100 screen buffer for a session uid.
    /// No round-trip to Electron — reads from the local ScreenBuffer fed by SessionData.
    /// Return (tab_name, pane_label, window_id) for a session uid, or None.
    /// Used by the HTTP handlers to add per-pane context to log lines so
    /// every PTY write/read is attributable to a specific tab and pane.
    pub async fn pane_address_for_log(&self, uid: &str) -> Option<(String, String, u32)> {
        let sessions = self.inner.sessions.lock().await;
        sessions.get(uid).map(|info| {
            let label = if info.split_label.is_empty() {
                // No split label = single-pane tab. Use a short paneId prefix
                // so the line is still parseable even when there's no letter.
                format!("[{}]", &uid[..uid.len().min(8)])
            } else {
                info.split_label.clone()
            };
            (info.tab_name.clone(), label, info.window_id)
        })
    }

    pub async fn get_screen_text_by_uid(&self, uid: &str) -> String {
        self.get_screen_view_by_uid(uid, ScreenView::Full, None).await
    }

    pub async fn get_screen_view_by_uid(
        &self,
        uid: &str,
        view: ScreenView,
        lines: Option<usize>,
    ) -> String {
        let (screen_text, rows, cols) = {
            let sessions = self.inner.sessions.lock().await;
            let Some(info) = sessions.get(uid) else {
                return "No screen data".into();
            };
            let dump = info.screen.screen_dump();
            let text = dump
                .lines
                .iter()
                .map(|l| l.text.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            (text, info.rows.max(1), info.cols.max(1))
        };
        let resolved = if !screen_text.trim().is_empty() {
            screen_text
        } else if !self.inner.replaced_incarnations.lock().await.contains(uid) {
            // Screen mirror is blank (e.g. sidecar restarted or vt100 reset while
            // the pane sat idle at a prompt — bug_1a28577a42e). Fall back to the
            // pane's captured scrollback tail unless a brand-new PID replaced it.
            let tail_rows = rows.max(24) as usize;
            if let Some((tail_lines, _total)) = self.inner.lume.tail_shell(uid, tail_rows).await {
                let tail = tail_lines.join("\n");
                if !tail.trim().is_empty() {
                    tail
                } else {
                    screen_text
                }
            } else {
                screen_text
            }
        } else {
            screen_text
        };
        slice_screen_lines(&resolved, rows, cols, view, lines)
    }

    /// Send keys to a session and collect PTY output until `quiet_ms` of silence.
    /// Subscribe to a pane's raw PTY byte stream: an unbounded receiver fed every
    /// SessionData chunk for `uid`. The dead sender is auto-pruned on the next
    /// chunk once the receiver drops. Powers the /ws/pane raw stream.
    pub async fn subscribe_output(&self, uid: &str) -> mpsc::UnboundedReceiver<Vec<u8>> {
        let (tx, rx) = mpsc::unbounded_channel::<Vec<u8>>();
        self.inner.output_subs.lock().await.entry(uid.to_string()).or_default().push(tx);
        rx
    }

    /// Serialize one complete input transaction, including any separated Enter.
    pub async fn lock_input(&self, pane: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = self.inner.input_locks.lock().await.entry(pane.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(()))).clone();
        lock.lock_owned().await
    }

    pub async fn guarded_input(&self, pane: &str, command: serde_json::Value) -> Result<String, String> {
        let _input = self.lock_input(pane).await;
        // A legacy transaction may have changed the foreground while this call waited.
        if command["control"] != true {
            let compatible = self.classification_for(pane).await.is_some_and(|candidate| {
                if command["agent"] == true { candidate.classification.accepts_direct_input() }
                else { candidate.classification.terminal_run_allowed() }
            });
            if !compatible {
                return Ok(serde_json::json!({"state":"failed","detail":"Foreground changed before the input transaction."}).to_string());
            }
        }
        self.send_command(command).await
    }

    /// Internal pulses and callbacks use the same guarded transaction as retained input.
    pub async fn deliver_keys(&self, pane: &str, payload: &str, submit: bool) -> String {
        let Some(candidate) = self.classification_for(pane).await else {
            return "warning: target pane closed".into();
        };
        let agent = candidate.classification.accepts_direct_input();
        if !agent && !candidate.classification.terminal_run_allowed() {
            return "warning: target is neither a supported agent nor a verified shell prompt".into();
        }
        let pid = self.inner.sessions.lock().await.get(pane).map(|s| s.pid).unwrap_or(0);
        let result = self.guarded_input(pane, serde_json::json!({
            "type": "GuardedInput", "uid": pane, "pid": pid,
            "text": payload, "submit": submit, "agent": agent,
        })).await;
        match result {
            Ok(body) => match serde_json::from_str::<serde_json::Value>(&body) {
                Ok(outcome) if outcome["state"] == "submitted" => "ok (transport accepted; recipient read unverified)".into(),
                Ok(outcome) => format!("warning: {}: {}", outcome["state"], outcome["detail"]),
                Err(_) => "warning: indeterminate input outcome; do not replay".into(),
            },
            Err(error) => format!("warning: indeterminate input outcome: {error}; do not replay"),
        }
    }

    /// Deliver a short `[Hyperia]` status notice directly into an active agent pane
    /// without touching the 1-shot `msg_notify` mail slot (so real mail is never
    /// hidden behind an approval notice) and without typing into a raw shell prompt.
    /// Returns `true` only when the PTY transport confirmed `submitted`.
    pub async fn deliver_agent_notice(&self, pane: &str, payload: &str) -> bool {
        if pane.is_empty() {
            return false;
        }
        let Some(candidate) = self.classification_for(pane).await else {
            return false;
        };
        if candidate.focus_protected {
            return false;
        }
        let has_bound_agent = crate::messaging::context()
            .ok()
            .and_then(|s| s.bindings.agent_for_pane(pane))
            .is_some();
        if !candidate.classification.accepts_direct_input() && !has_bound_agent {
            return false;
        }
        let pid = self.inner.sessions.lock().await.get(pane).map(|s| s.pid).unwrap_or(0);
        let result = self.guarded_input(pane, serde_json::json!({
            "type": "GuardedInput", "uid": pane, "pid": pid,
            "text": payload, "submit": true, "agent": true,
        })).await;
        match result {
            Ok(body) => serde_json::from_str::<serde_json::Value>(&body)
                .ok()
                .is_some_and(|v| v["state"] == "submitted"),
            Err(_) => false,
        }
    }

    /// Set description for a pane by uid.
    pub async fn set_description_by_uid(&self, uid: &str, description: &str) {
        let mut sessions = self.inner.sessions.lock().await;
        if let Some(info) = sessions.get_mut(uid) {
            info.description = description.to_string();
        }
    }

    pub async fn session_count(&self) -> usize {
        self.inner.sessions.lock().await.len()
    }

    pub async fn get_last_tab_activity(&self, target_uid: &str) -> Option<std::time::Duration> {
        let sessions = self.inner.sessions.lock().await;
        let target_root_tab_uid = sessions.get(target_uid).map(|s| s.root_tab_uid.clone())?;
        
        let mut most_recent: Option<std::time::Instant> = None;
        for info in sessions.values() {
            if info.root_tab_uid == target_root_tab_uid {
                if let Some(act) = info.last_user_activity {
                    most_recent = Some(most_recent.map_or(act, |m| m.max(act)));
                }
            }
        }
        
        most_recent.map(|inst| inst.elapsed())
    }

    /// Resolve a window/tab/pane address to its session uid.
    pub async fn resolve_pane_uid(
        &self,
        window: Option<u32>,
        tab: Option<&str>,
        pane: Option<&str>,
    ) -> Option<String> {
        let focused_window_id = *self.inner.focused_window_id.lock().await;
        let sessions = self.inner.sessions.lock().await;

        // A paneId (session uid) is globally unique — it IS the sessions map
        // key — so an exact match is the canonical, layout-stable handle and
        // must resolve regardless of which window/tab is active. Short-circuit
        // before the window→tab→pane narrowing below: without this, the lookup
        // is scoped to the default (active) tab, so a correct full paneId for a
        // pane in a *different* tab fails with "No pane at that address". (#78)
        if let Some(p) = pane {
            if sessions.contains_key(p) {
                return Some(p.to_string());
            }
            // A uid PREFIX (the pane-band copy emits an 8-char prefix) is just
            // as safe to resolve globally when it matches exactly one uid. If
            // ambiguous, fall through to the tab-scoped matching below.
            if p.len() >= 4 {
                let mut hits = sessions.keys().filter(|uid| uid.starts_with(p));
                if let Some(first) = hits.next() {
                    if hits.next().is_none() {
                        return Some(first.clone());
                    }
                }
            }
        }

        let mut windows_map: std::collections::BTreeMap<u32, Vec<(&String, &SessionInfo)>> =
            std::collections::BTreeMap::new();
        for (uid, info) in sessions.iter() {
            windows_map.entry(info.window_id).or_default().push((uid, info));
        }

        let (_, win_sessions) = if let Some(window_id) = window {
            windows_map.iter().find(|(id, _)| **id == window_id).map(|(id, s)| (*id, s.clone()))?
        } else {
            if let Some(focused_id) = focused_window_id {
                windows_map
                    .iter()
                    .find(|(id, _)| **id == focused_id)
                    .map(|(id, s)| (*id, s.clone()))
                    .or_else(|| windows_map.iter().next().map(|(id, s)| (*id, s.clone())))?
            } else {
                windows_map.iter().next().map(|(id, s)| (*id, s.clone()))?
            }
        };

        let mut tabs_map: std::collections::BTreeMap<String, Vec<(&String, &SessionInfo)>> =
            std::collections::BTreeMap::new();
        for (uid, info) in win_sessions {
            tabs_map.entry(info.root_tab_uid.clone()).or_default().push((uid, info));
        }

        let mut ordered_tabs: Vec<(String, Vec<(&String, &SessionInfo)>)> = tabs_map.into_iter().collect();
        ordered_tabs.sort_by_key(|(_, sessions)| sessions.first().map(|(_, info)| info.tab_order).unwrap_or(0));

        let (_, tab_sessions) = if let Some(tab_name) = tab {
            ordered_tabs
                .into_iter()
                .find(|(_, sessions)| sessions.first().map(|(_, info)| info.tab_name.as_str() == tab_name).unwrap_or(false))?
        } else {
            ordered_tabs
                .iter()
                .find(|(_, sessions)| sessions.first().map(|(_, info)| info.tab_active).unwrap_or(false))
                .cloned()
                .or_else(|| ordered_tabs.into_iter().next())?
        };

        let mut sorted_panes = tab_sessions;
        sorted_panes.sort_by_key(|(_, info)| {
            if info.split_label.is_empty() {
                '{'
            } else {
                info.split_label.chars().next().unwrap_or('{')
            }
        });

        if let Some(label) = pane {
            sorted_panes
                .into_iter()
                // Resolution order, stable identity first:
                //   1. exact session uid (paneId) — the immutable canonical key
                //   2. paneId PREFIX (>=4 chars). The pane-band "copy" produces
                //      an 8-char prefix (e.g. "dbccc3fe"), so agents paste a
                //      prefix, not the full UUID — accept it.
                //   3. friendly `name` (e.g. "Suspicious Marlin 🧄"), matched
                //      case-insensitively and tolerant of a missing trailing
                //      emoji/whitespace — the STABLE human handle.
                // Panes are addressed by NAME or paneId only. The positional
                // a/b/c split letter is intentionally NOT a match key — it shifts
                // when siblings open/close, so it's never exposed to agents.
                .find(|(uid, info)| {
                    uid.as_str() == label
                        || (label.len() >= 4 && uid.starts_with(label))
                        || name_matches(&info.shell_name, label)
                        || name_matches(&info.title, label)
                })
                .map(|(uid, _)| uid.clone())
        } else {
            sorted_panes
                .iter()
                .find(|(_, info)| info.pane_active)
                .map(|(uid, _)| (*uid).clone())
                .or_else(|| sorted_panes.first().map(|(uid, _)| (*uid).clone()))
        }
    }

    /// Resolve an address to a WEB pane's uid, with agent-grade errors. Unlike
    /// resolve_pane_uid this (a) never silently targets a terminal for a
    /// web-only op — that used to make the renderer go silent and the call
    /// time out ("Timeout waiting for page content"); (b) matches names
    /// GLOBALLY when the tab-scoped pass misses (web panes usually live in
    /// their own background tab, not the active one); (c) with no address at
    /// all, targets the unique web pane when exactly one is open.
    pub async fn resolve_web_pane_uid(
        &self,
        window: Option<u32>,
        tab: Option<&str>,
        pane: Option<&str>,
    ) -> Result<String, String> {
        fn is_web(info: &SessionInfo) -> bool {
            info.name == "web"
        }
        fn list_webs(webs: &[(String, String, String)]) -> String {
            webs.iter()
                .map(|(uid, name, url)| format!("\"{}\" (paneId {}, {})", name, &uid[..uid.len().min(8)], url))
                .collect::<Vec<_>>()
                .join("; ")
        }
        // Standard resolver first (paneId/prefix short-circuit, tab-scoped
        // names, active-pane default) — but only accept its answer if the
        // pane is actually a web pane.
        if let Some(uid) = self.resolve_pane_uid(window, tab, pane).await {
            let sessions = self.inner.sessions.lock().await;
            if sessions.get(&uid).map(is_web).unwrap_or(false) {
                return Ok(uid);
            }
        }
        let webs: Vec<(String, String, String)> = {
            let sessions = self.inner.sessions.lock().await;
            sessions
                .iter()
                .filter(|(_, i)| is_web(i))
                .map(|(uid, i)| (uid.clone(), i.shell_name.clone(), i.cwd.clone()))
                .collect()
        };
        if webs.is_empty() {
            return Err(
                "No web panes are open anywhere. open_web_pane first — its reply includes the paneId to use here."
                    .into(),
            );
        }
        if let Some(label) = pane {
            let sessions = self.inner.sessions.lock().await;
            let mut hits = webs.iter().filter(|(uid, name, _)| {
                uid == label
                    || (label.len() >= 4 && uid.starts_with(label))
                    || name_matches(name, label)
                    || sessions.get(uid).map(|i| name_matches(&i.title, label)).unwrap_or(false)
            });
            if let Some((uid, _, _)) = hits.next() {
                if hits.next().is_none() {
                    return Ok(uid.clone());
                }
                return Err(format!(
                    "'{label}' matches more than one web pane — use a paneId. Open web panes: {}",
                    list_webs(&webs)
                ));
            }
            return Err(format!(
                "No web pane matches '{label}'. Open web panes: {}",
                list_webs(&webs)
            ));
        }
        if webs.len() == 1 {
            return Ok(webs[0].0.clone());
        }
        Err(format!(
            "No pane addressed and the active pane isn't a web pane — pass pane=<paneId>. Open web panes: {}",
            list_webs(&webs)
        ))
    }

    /// Snapshot of current web-pane uids (for spotting a NEW one after open).
    pub async fn web_pane_uids(&self) -> std::collections::HashSet<String> {
        self.inner
            .sessions
            .lock()
            .await
            .iter()
            .filter(|(_, i)| i.name == "web")
            .map(|(uid, _)| uid.clone())
            .collect()
    }

    /// Wait (bounded) for a web pane that wasn't in `before` to register —
    /// the renderer creates the pane asynchronously after an OpenWebPane
    /// command, so the uid only exists once the layout sync lands (~1s).
    /// Prefers a new pane whose url matches; falls back to any new web pane.
    pub async fn await_new_web_pane(
        &self,
        before: &std::collections::HashSet<String>,
        url: &str,
        timeout_ms: u64,
    ) -> Option<(String, String)> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
        let mut fallback: Option<(String, String)> = None;
        loop {
            {
                let sessions = self.inner.sessions.lock().await;
                for (uid, info) in sessions.iter().filter(|(_, i)| i.name == "web") {
                    if before.contains(uid) {
                        continue;
                    }
                    if info.cwd == url {
                        return Some((uid.clone(), info.shell_name.clone()));
                    }
                    fallback = Some((uid.clone(), info.shell_name.clone()));
                }
            }
            if std::time::Instant::now() >= deadline {
                return fallback;
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    }

    /// Resolve a window/tab address to the first pane's session uid in that tab.
    pub async fn resolve_tab_uid(&self, window: Option<u32>, tab: Option<&str>) -> Option<String> {
        self.resolve_pane_uid(window, tab, None).await
    }

    /// Resolve a target window id (#119). An explicit `window` resolves only if
    /// it currently hosts sessions; an omitted window resolves to the focused
    /// window, else the lowest-id window. Returns `None` only when the explicit
    /// window doesn't exist, or when there are no windows at all.
    ///
    /// Used by new-tab/new-window style operations that target a WINDOW rather
    /// than a specific pane, so they land in the focused window by default
    /// instead of relying on the renderer's OS focus (which can diverge from the
    /// sidecar's tracked focus).
    pub async fn resolve_window_id(&self, window: Option<u32>) -> Option<u32> {
        let focused_window_id = *self.inner.focused_window_id.lock().await;
        let sessions = self.inner.sessions.lock().await;

        let mut ids: Vec<u32> = sessions.values().map(|i| i.window_id).collect();
        ids.sort_unstable();
        ids.dedup();

        if let Some(w) = window {
            // Explicit window: honor it only if it actually hosts sessions.
            return ids.into_iter().find(|id| *id == w);
        }
        // Omitted: prefer the focused window when it hosts sessions, else the
        // lowest-id window (BTreeMap/get_status order).
        if let Some(focused) = focused_window_id {
            if ids.contains(&focused) {
                return Some(focused);
            }
        }
        ids.into_iter().next()
    }

    /// Get status of all registered sessions, grouped by window and tab.
    pub async fn get_status(&self) -> serde_json::Value {
        use sysinfo::{Pid, ProcessesToUpdate, System};
        // Snapshot all processes once; reused for every pane's foreground detection.
        let mut sys = System::new();
        sys.refresh_processes(ProcessesToUpdate::All, true);

        let focused_window_id = *self.inner.focused_window_id.lock().await;
        let win_bounds = self.inner.window_bounds.lock().await.clone();
        let sessions = self.inner.sessions.lock().await;

        // Group sessions by window_id
        let mut windows_map: std::collections::BTreeMap<u32, Vec<(&String, &SessionInfo)>> =
            std::collections::BTreeMap::new();
        for (uid, info) in sessions.iter() {
            windows_map.entry(info.window_id).or_default().push((uid, info));
        }

        let mut windows = Vec::new();
        for (win_id, win_sessions) in &windows_map {
            // Group by root_tab_uid within this window
            let mut tabs_map: std::collections::BTreeMap<&str, Vec<(&String, &SessionInfo)>> =
                std::collections::BTreeMap::new();
            for (uid, info) in win_sessions {
                tabs_map.entry(&info.root_tab_uid).or_default().push((uid, info));
            }

            let mut tabs = Vec::new();
            let mut ordered_tabs: Vec<(&str, &Vec<(&String, &SessionInfo)>)> = tabs_map.iter().map(|(k, v)| (*k, v)).collect();
            ordered_tabs.sort_by_key(|(_, sessions)| sessions.first().map(|(_, info)| info.tab_order).unwrap_or(0));

            for (_root_uid, tab_sessions) in ordered_tabs {
                let mut sorted_panes = tab_sessions.clone();
                sorted_panes.sort_by_key(|(_, info)| {
                    if info.split_label.is_empty() {
                        '{'
                    } else {
                        info.split_label.chars().next().unwrap_or('{')
                    }
                });

                let tab_name = sorted_panes.first()
                    .map(|(_, info)| info.tab_name.as_str())
                    .unwrap_or("shell");

                let active = sorted_panes.first().map(|(_, info)| info.tab_active).unwrap_or(false);

                let tab_id = sorted_panes.first()
                    .map(|(_, info)| info.root_tab_uid.as_str())
                    .unwrap_or("");

                let panes: Vec<serde_json::Value> = sorted_panes
                    .iter()
                    .map(|(uid, info)| {
                        // Normalise shell path to just the binary name (e.g. /bin/bash → bash)
                        let shell = std::path::Path::new(&info.name)
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or(&info.name)
                            .trim_end_matches(".exe")
                            .to_string();
                        // Walk child process tree to find the foreground app.
                        let is_ghost_pane = info.name == "hyperia-ghost";
                        let process = if info.pid > 0 {
                            crate::process::foreground_process_with(&sys, info.pid)
                        } else if is_ghost_pane {
                            "hyperia-ghost".to_string()
                        } else {
                            String::new()
                        };
                        // `focused` = this pane is where the human's keyboard
                        // actually goes right now: the active pane of the
                        // focused window. `userActiveSecsAgo` = seconds since
                        // the human last typed in this pane (null if never /
                        // not tracked). Together they let an agent see "the
                        // human is in this pane and was just typing" before it
                        // sends keys.
                        let focused = focused_window_id == Some(*win_id) && info.pane_active;
                        let user_active_secs_ago = info
                            .last_user_activity
                            .map(|t| t.elapsed().as_secs());
                        let (out_bps, out_lps) = info.out_meter.rate(3);
                        // `name` = the friendly, layout-stable pane name
                        // (e.g. "Suspicious Marlin 🧄"). Fall back to `title`
                        // until the renderer's first `SessionName` arrives, so
                        // a freshly-registered pane is never nameless.
                        let friendly = if info.shell_name.is_empty() {
                            info.title.clone()
                        } else {
                            info.shell_name.clone()
                        };
                        let is_fallback_idle = (process.is_empty() || process.to_lowercase() == shell.to_lowercase()) && user_active_secs_ago.unwrap_or(999) > 15;
                        let state = if info.shell_has_integration { &info.shell_state } else if is_fallback_idle { "idle" } else { "running" };

                        let app_val = if state == "idle" && !is_ghost_pane {
                            serde_json::Value::Null
                        } else if let Some(ref app_info) = info.shell_app {
                            serde_json::to_value(app_info).unwrap_or(serde_json::Value::Null)
                        } else if is_ghost_pane {
                            serde_json::json!({
                                "name": "hyperia-ghost",
                                "path": "",
                                "cmdline": "Hyperia Ghost",
                                "pid": 0
                            })
                        } else {
                            if !process.is_empty() {
                                serde_json::json!({
                                    "name": process,
                                    "path": "",
                                    "cmdline": "",
                                    "pid": 0
                                })
                            } else {
                                serde_json::Value::Null
                            }
                        };

                        serde_json::json!({
                            "paneId": uid,
                            "name": friendly,
                            // What the pane holds: a shell or an embedded browser (#120).
                            "kind": if info.name == "web" { "web" } else { "terminal" },
                            "shell": shell,
                            "process": process,
                            "cols": info.cols,
                            "rows": info.rows,
                            "pid": info.pid,
                            "active": info.pane_active,
                            "focused": focused,
                            "userActiveSecsAgo": user_active_secs_ago,
                            // Output activity: rate over the last 3 s, and seconds
                            // since the last byte (null if never).
                            "outBps": out_bps.round(),
                            "outLps": (out_lps * 10.0).round() / 10.0,
                            "outSecsAgo": info.last_output_at.map(|t| (t.elapsed().as_millis() as f64 / 100.0).round() / 10.0),
                            "cwd": info.cwd,
                            "title": info.title,
                            "state": state,
                            "app": app_val,
                            "agent": crate::messaging::agent_for_pane(uid),
                            "lastExit": info.shell_last_exit,
                            // BSP bounding box in 0–100 % — lets tab_image
                            // draw the layout to scale.
                            // Split letter (a, b, …): with tabId it gives the pane its colour.
                            "splitLabel": info.split_label,
                            "bspX": info.bsp_x,
                            "bspY": info.bsp_y,
                            "bspW": info.bsp_w,
                            "bspH": info.bsp_h,
                        })
                    })
                    .collect();

                tabs.push(serde_json::json!({
                    "tabId": tab_id,
                    "name": tab_name,
                    "active": active,
                    "panes": panes,
                }));
            }

            let focused = focused_window_id.map(|id| id == *win_id).unwrap_or_else(|| windows.is_empty());
            let mut win_obj = serde_json::json!({
                "id": win_id,
                "focused": focused,
                "tabs": tabs,
            });
            // Real OS pixel size (from the renderer's WindowBounds reports), so
            // the agent can answer "how big is the window" and resize by it.
            // Keep the raw fields for resize math, but ALSO ship a pre-rendered
            // unambiguous `size` string — a small model reading raw width/height/
            // x/y tends to confuse the y-offset for the height. The string leaves
            // no room for that: it can just parrot it.
            if let Some(b) = win_bounds.get(win_id) {
                let w = b["width"].as_i64().unwrap_or(0);
                let h = b["height"].as_i64().unwrap_or(0);
                let x = b["x"].as_i64().unwrap_or(0);
                let y = b["y"].as_i64().unwrap_or(0);
                win_obj["width"] = b["width"].clone();
                win_obj["height"] = b["height"].clone();
                win_obj["x"] = b["x"].clone();
                win_obj["y"] = b["y"].clone();
                win_obj["size"] = serde_json::json!(format!(
                    "{w} px wide × {h} px tall, positioned at x={x} y={y}"
                ));
            }
            windows.push(win_obj);
        }

        serde_json::json!({ "version": env!("CARGO_PKG_VERSION"), "windows": windows })
    }

    /// Handle an incoming message from Electron.
    /// Clear the session table for a new Electron link, keeping each pane's
    /// screen so a pane that re-registers with the same pid gets it back.
    async fn park_sessions(&self) {
        let mut sessions = self.inner.sessions.lock().await;
        if sessions.is_empty() {
            return;
        }
        tracing::info!("Clearing {} stale sessions from previous connection", sessions.len());
        let parked: HashMap<String, (u32, ScreenBuffer)> =
            sessions.drain().map(|(uid, info)| (uid, (info.pid, info.screen))).collect();
        // Leftovers from the link before are dropped here.
        *self.inner.parked_screens.lock().await = parked;
    }

    async fn handle_message(&self, text: &str) {
        let msg: serde_json::Value = match serde_json::from_str(text) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("Bad message from Electron: {e}");
                return;
            }
        };

        let msg_type = msg["type"].as_str().unwrap_or("");

        match msg_type {
            "SessionRegister" => {
                let uid = msg["uid"].as_str().unwrap_or("").to_string();
                let name = msg["name"].as_str().unwrap_or("shell").to_string();
                let tab_name = msg["tabName"].as_str().unwrap_or(&name).to_string();
                let description = msg["description"].as_str().unwrap_or("").to_string();
                let rows = msg["rows"].as_u64().unwrap_or(24) as u16;
                let cols = msg["cols"].as_u64().unwrap_or(80) as u16;
                let pid = msg["pid"].as_u64().unwrap_or(0) as u32;
                let root_tab_uid = msg["rootTabUid"].as_str().unwrap_or(&uid).to_string();
                let window_id = msg["windowId"].as_u64().unwrap_or(0) as u32;
                let split_label = msg["splitLabel"].as_str().unwrap_or("").to_string();
                let tab_order = msg["tabOrder"].as_u64().unwrap_or(0) as u32;
                let tab_active = msg["tabActive"].as_bool().unwrap_or(false);
                let pane_active = msg["paneActive"].as_bool().unwrap_or(false);
                let title = msg["title"].as_str().unwrap_or("").to_string();
                let mut shell_name = msg["shellName"].as_str().unwrap_or("").to_string();
                // The app re-registers panes after a sidecar restart without their
                // names; use the one this pane last had.
                if shell_name.is_empty() {
                    shell_name = pane_names::get(&uid).unwrap_or_default();
                }
                tracing::info!("Session registered: {uid} ({tab_name}) {cols}x{rows} pid={pid} tab={root_tab_uid} win={window_id}");
                // Register the pane's injected identity token so an in-pane
                // agent's Authorization header resolves to this pane.
                let agent_token = msg["agentToken"].as_str().unwrap_or("");
                if !agent_token.is_empty() {
                    self.inner.perms.set_pane_token(&uid, agent_token).await;
                }
                let mut focused_window_id = self.inner.focused_window_id.lock().await;
                if focused_window_id.is_none() {
                    *focused_window_id = Some(window_id);
                }
                drop(focused_window_id);
                let (screen, pid_replaced) = match self.inner.parked_screens.lock().await.remove(&uid) {
                    Some((parked_pid, mut screen)) if parked_pid == pid && pid != 0 => {
                        screen.resize(rows, cols);
                        (screen, false)
                    }
                    Some((parked_pid, _)) if parked_pid != pid => {
                        (ScreenBuffer::new(rows, cols, 1000), true)
                    }
                    _ => (ScreenBuffer::new(rows, cols, 1000), false),
                };
                if pid_replaced {
                    self.inner.replaced_incarnations.lock().await.insert(uid.clone());
                    // A new PTY process replaced this pane incarnation: revoke
                    // any pane-owned MCP sessions from the previous process.
                    if let Err(e) = self.inner.identity.sessions.revoke_pane(&uid) {
                        tracing::warn!("Failed to revoke replaced pane MCP sessions for {uid}: {e}");
                    }
                } else {
                    self.inner.replaced_incarnations.lock().await.remove(&uid);
                }
                self.inner.sessions.lock().await.insert(
                    uid,
                    SessionInfo {
                        out_meter: Default::default(),
                        name,
                        shell_name,
                        tab_name,
                        description,
                        rows,
                        cols,
                        pid,
                        root_tab_uid,
                        window_id,
                        split_label,
                        tab_order,
                        tab_active,
                        pane_active,
                        screen,
                        // Honor the rect carried IN the register message (main
                        // sends the tracked session's current BSP). Hardcoding
                        // defaults here left any pane that (re)registered
                        // without a subsequent layout CHANGE stuck at
                        // 0,0,100x100 — tab-stream clients then stacked those
                        // panes over the whole monitor ("panes not appearing").
                        bsp_x: msg["bsp"]["x"].as_f64().unwrap_or(0.0) as f32,
                        bsp_y: msg["bsp"]["y"].as_f64().unwrap_or(0.0) as f32,
                        bsp_w: msg["bsp"]["width"].as_f64().unwrap_or(100.0) as f32,
                        bsp_h: msg["bsp"]["height"].as_f64().unwrap_or(100.0) as f32,
                        cwd: String::new(),
                        last_user_activity: None,
                        last_output_at: None,
                        title,
                        shell_state: "idle".to_string(),
                        shell_app: None,
                        shell_last_exit: None,
                        shell_has_integration: false,
                    },
                );
            }

            "SessionTabName" => {
                let uid = msg["uid"].as_str().unwrap_or("").to_string();
                let tab_name = msg["tabName"].as_str().unwrap_or("").to_string();
                let mut sessions = self.inner.sessions.lock().await;
                // Find the root_tab_uid for this session, then update ALL sessions in the tab group
                let root = sessions.get(&uid).map(|s| s.root_tab_uid.clone());
                if let Some(root_uid) = root {
                    for (sid, info) in sessions.iter_mut() {
                        if info.root_tab_uid == root_uid {
                            info.tab_name = tab_name.clone();
                            tracing::info!("Session {sid} tab name: {tab_name}");
                        }
                    }
                }
            }

            "SessionDescribe" => {
                let uid = msg["uid"].as_str().unwrap_or("");
                let description = msg["description"].as_str().unwrap_or("").to_string();
                if let Some(info) = self.inner.sessions.lock().await.get_mut(uid) {
                    info.description = description.clone();
                    tracing::info!("Session {uid} described: {description}");
                }
            }

            "SessionCwd" => {
                let uid = msg["uid"].as_str().unwrap_or("");
                let cwd = msg["cwd"].as_str().unwrap_or("").to_string();
                if let Some(info) = self.inner.sessions.lock().await.get_mut(uid) {
                    if info.cwd != cwd {
                        info.cwd = cwd.clone();
                        tracing::info!("Session {uid} cwd updated: {cwd}");
                    }
                }
            }

            "SessionShellState" => {
                let uid = msg["uid"].as_str().unwrap_or("");
                let state = msg["state"].as_str().unwrap_or("idle").to_string();
                let last_exit = msg["lastExit"].as_i64().map(|x| x as i32);
                let app = if msg["app"].is_null() {
                    None
                } else {
                    msg["app"].as_object().map(|obj| {
                        ShellAppInfo {
                            name: obj.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                            path: obj.get("path").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                            cmdline: obj.get("cmdline").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                            pid: obj.get("pid").and_then(|v| v.as_u64()).map(|p| p as u32).unwrap_or(0),
                        }
                    })
                };
                if let Some(info) = self.inner.sessions.lock().await.get_mut(uid) {
                    info.shell_has_integration = true;
                    info.shell_state = state.clone();
                    info.shell_app = app.clone();
                    info.shell_last_exit = last_exit;
                    tracing::info!("Session {uid} shell state updated: state={state}, app={app:?}, last_exit={last_exit:?}");
                }
            }

            "SessionTitle" => {
                let uid = msg["uid"].as_str().unwrap_or("");
                let title = msg["title"].as_str().unwrap_or("").to_string();
                if let Some(info) = self.inner.sessions.lock().await.get_mut(uid) {
                    if info.title != title {
                        info.title = title.clone();
                        tracing::info!("Session {uid} title updated: {title}");
                    }
                }
            }

            "SessionName" => {
                let uid = msg["uid"].as_str().unwrap_or("");
                let name = msg["name"].as_str().unwrap_or("").to_string();
                let changed = if let Some(info) = self.inner.sessions.lock().await.get_mut(uid) {
                    if info.shell_name != name {
                        info.shell_name = name.clone();
                        tracing::info!("Session {uid} name updated: {name}");
                        true
                    } else {
                        false
                    }
                } else {
                    true
                };
                if changed {
                    pane_names::set(uid, &name);
                }
                if !name.is_empty() {
                    if let Ok(mail) = crate::messaging::context() {
                        if let Some(agent) = mail.bindings.agent_for_pane(uid) {
                            let _ = mail.history.record_pane(&agent, uid, &name);
                        }
                    }
                }
            }

            "SessionLayout" => {
                let uid = msg["uid"].as_str().unwrap_or("");
                let root_tab_uid = msg["rootTabUid"].as_str().unwrap_or("").to_string();
                let split_label = msg["splitLabel"].as_str().unwrap_or("").to_string();
                let tab_order = msg["tabOrder"].as_u64().unwrap_or(0) as u32;
                let tab_active = msg["tabActive"].as_bool().unwrap_or(false);
                let bsp = &msg["bsp"];
                if let Some(info) = self.inner.sessions.lock().await.get_mut(uid) {
                    if !root_tab_uid.is_empty() {
                        info.root_tab_uid = root_tab_uid;
                    }
                    info.split_label = split_label;
                    info.tab_order = tab_order;
                    info.tab_active = tab_active;
                    if bsp.is_object() {
                        info.bsp_x = bsp["x"].as_f64().unwrap_or(0.0) as f32;
                        info.bsp_y = bsp["y"].as_f64().unwrap_or(0.0) as f32;
                        info.bsp_w = bsp["width"].as_f64().unwrap_or(100.0) as f32;
                        info.bsp_h = bsp["height"].as_f64().unwrap_or(100.0) as f32;
                    }
                }
            }

            "SessionActive" => {
                let uid = msg["uid"].as_str().unwrap_or("");
                let window_id = msg["windowId"].as_u64().unwrap_or(0) as u32;
                let mut sessions = self.inner.sessions.lock().await;
                for (_sid, info) in sessions.iter_mut() {
                    if info.window_id == window_id {
                        info.pane_active = false;
                    }
                }
                if let Some(info) = sessions.get_mut(uid) {
                    info.pane_active = true;
                }
            }

            "WindowBounds" => {
                let window_id = msg["windowId"].as_u64().unwrap_or(0) as u32;
                if window_id != 0 {
                    self.inner.window_bounds.lock().await.insert(
                        window_id,
                        serde_json::json!({
                            "width": msg["width"], "height": msg["height"],
                            "x": msg["x"], "y": msg["y"],
                        }),
                    );
                }
            }

            "WindowFocus" => {
                let window_id = msg["windowId"].as_u64().unwrap_or(0) as u32;
                *self.inner.focused_window_id.lock().await = Some(window_id);
            }

            "AppFocus" => {
                // Whether a Hyperia window is the OS-foreground app (false → the
                // human is in another application, e.g. Chrome).
                let fg = msg["foreground"].as_bool().unwrap_or(true);
                *self.inner.app_foreground.lock().await = fg;
                if msg["heartbeat"].as_bool() == Some(true) {
                    *self.inner.app_focus_heartbeat.lock().await = Some(std::time::Instant::now());
                }
            }

            "SessionData" => {
                let uid = msg["uid"].as_str().unwrap_or("");
                let is_mirror = msg["mirror"].as_bool().unwrap_or(false);
                if let Some(data_b64) = msg["data"].as_str() {
                    if let Ok(bytes) = base64::Engine::decode(
                        &base64::engine::general_purpose::STANDARD,
                        data_b64,
                    ) {
                        let mut sessions = self.inner.sessions.lock().await;
                        if let Some(info) = sessions.get_mut(uid) {
                            info.screen.process(&bytes);
                            info.last_output_at = Some(std::time::Instant::now());
                            info.out_meter.record(&bytes);
                        }
                        drop(sessions);
                        if !bytes.is_empty() {
                            self.inner.replaced_incarnations.lock().await.remove(uid);
                        }
                        // Append ANSI-stripped text to the lume per-shell log
                        // (skip mirrored Ghost TUI snapshots; Ghost has its own
                        // structured JSONL journal under ~/.hyperia/ghost/sessions/).
                        if !is_mirror {
                            self.inner.lume.append_shell_bytes(uid, &bytes).await;
                        }
                        let mut subs = self.inner.output_subs.lock().await;
                        if let Some(txs) = subs.get_mut(uid) {
                            txs.retain(|tx| tx.send(bytes.clone()).is_ok());
                        }
                    }
                }
            }

            "SessionExit" => {
                let uid = msg["uid"].as_str().unwrap_or("");
                tracing::info!("Session exited: {uid}");
                let closed_name = self.inner.sessions.lock().await.remove(uid)
                    .map(|s| s.shell_name)
                    .unwrap_or_default();
                // Revoke any cross-pane grants/prompts tied to the closed pane,
                // and close their prompts in the UI right away. The source OR
                // destination pane is gone, so there is nothing left to decide.
                for req in self.inner.perms.cleanup_pane(uid).await {
                    // Its page will never be answered now; don't keep it parked.
                    crate::browser_open::forget(&req.id);
                    let bridge = self.clone();
                    tokio::spawn(async move {
                        let _ = bridge.notify(serde_json::json!({
                            "type": "PermissionResolved", "id": req.id,
                            "targetPane": req.target_pane, "decision": "cancelled",
                        })).await;
                    });
                }
                // Revoke any pane-owned MCP sessions and drop stale agent↔pane
                // bindings so a closed pane never lingers or crosses identities.
                if let Err(e) = self.inner.identity.sessions.revoke_pane(uid) {
                    tracing::warn!("Failed to revoke MCP sessions for closed pane {uid}: {e}");
                }
                if let Ok(mail) = crate::messaging::context() {
                    crate::messaging::park_closed_pane_in(mail, uid, &closed_name);
                    if let Err(e) = mail.bindings.unbind_pane(uid) {
                        tracing::warn!("Failed to unbind closed pane {uid}: {e}");
                    }
                }
                // Drop a pending "you've got mail" notice for the closed pane
                // (it will never go idle again). The mail itself stays on the bus.
                self.inner.msg_notify.lock().await.remove(uid);
            }

            "Resize" => {
                let uid = msg["uid"].as_str().unwrap_or("");
                let rows = msg["rows"].as_u64().unwrap_or(24) as u16;
                let cols = msg["cols"].as_u64().unwrap_or(80) as u16;
                let mut sessions = self.inner.sessions.lock().await;
                if let Some(info) = sessions.get_mut(uid) {
                    info.rows = rows;
                    info.cols = cols;
                    info.screen.resize(rows, cols);
                }
            }

            "ToolResult" => {
                let seq = msg["seq"].as_u64().unwrap_or(0);
                let result = msg["result"].as_str().unwrap_or("").to_string();
                let waiter = self.inner.pending.lock().await.remove(&seq);
                if let Some((_, tx)) = waiter {
                    let _ = tx.send(Ok(result));
                }
            }

            "Heartbeat" => {
                // Ack first: Electron's watchdog reconnects if these stop, which
                // is how it notices this reader has stalled.
                let _ = self.notify(serde_json::json!({ "type": "HeartbeatAck" })).await;
                // Reconcile in BOTH directions. The renderer is the source of
                // truth for which panes exist, so every heartbeat carries its
                // full session-uid list.
                if let Some(uids) = msg["sessionUids"].as_array() {
                    let bridge_uids: std::collections::HashSet<String> = uids
                        .iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect();
                    let missing: Vec<String> = {
                        let mut sessions = self.inner.sessions.lock().await;
                        // (1) Prune sessions we still hold that the renderer dropped.
                        let stale: Vec<String> = sessions
                            .keys()
                            .filter(|uid| !bridge_uids.contains(*uid))
                            .cloned()
                            .collect();
                        for uid in &stale {
                            tracing::info!("Heartbeat reconcile: removing stale session {uid}");
                            sessions.remove(uid);
                        }
                        // (2) Find sessions the renderer tracks but we're missing
                        // (a registration lost to a crash / disconnect race).
                        // Without this the drift never self-heals — the pane stays
                        // invisible to terminal_status / hyper status / agents
                        // until it is recreated.
                        bridge_uids
                            .iter()
                            .filter(|uid| !sessions.contains_key(*uid))
                            .cloned()
                            .collect()
                    };
                    // (3) Ask the renderer to re-register anything we lack. Its
                    // SessionRegister rebuilds the entry; this converges in one
                    // heartbeat and can't loop (once present it is no longer
                    // "missing").
                    if !missing.is_empty() {
                        tracing::warn!(
                            "Heartbeat reconcile: {} session(s) tracked by renderer but missing here; requesting re-register: {:?}",
                            missing.len(),
                            missing
                        );
                        let _ = self
                            .notify(serde_json::json!({ "type": "ResyncSessions", "uids": missing }))
                            .await;
                    }
                }
            }

            "UserActivity" => {
                let uid = msg["uid"].as_str().unwrap_or("");
                let mut sessions = self.inner.sessions.lock().await;
                if let Some(info) = sessions.get_mut(uid) {
                    info.last_user_activity = Some(std::time::Instant::now());
                    tracing::info!("User activity registered for session {uid}");
                }
            }

            #[cfg(test)]
            "TestPanic" => panic!("test handler panic"),

            _ => {
                tracing::warn!("Unknown message type from Electron: {msg_type}");
            }
        }
    }

    /// Tear down socket `gen`: fail its pending commands and, if it is still the
    /// current socket, drop the client (send_command then fails fast) and sessions.
    async fn on_disconnect(&self, gen: u64, reason: &str) {
        let failed = self.fail_pending(gen, LINK_LOST).await;
        let current = {
            let mut guard = self.inner.cmd_tx.lock().await;
            let current = self.inner.conn_gen.load(Ordering::SeqCst) == gen;
            if current {
                *guard = None;
            }
            current
        };
        if current {
            // Park, not clear: the next link's re-registers get their screens back.
            self.park_sessions().await;
            tracing::info!("Electron disconnected ({reason}); {failed} pending command(s) failed, sessions parked");
        } else {
            // A newer socket already owns the bridge and re-registered its sessions.
            tracing::info!("Stale Electron socket closed ({reason}); {failed} pending command(s) failed");
        }
    }

    /// Handle one inbound frame without letting a handler panic kill the reader.
    async fn handle_message_guarded(&self, text: &str) {
        use futures::FutureExt;
        if let Err(panic) = std::panic::AssertUnwindSafe(self.handle_message(text)).catch_unwind().await {
            let what = panic
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "non-string panic".into());
            let kind = serde_json::from_str::<serde_json::Value>(text)
                .ok()
                .and_then(|v| v["type"].as_str().map(str::to_string))
                .unwrap_or_default();
            tracing::error!("Electron message handler panicked on {kind:?}: {what}");
        }
    }
}

// ---------------------------------------------------------------------------
// Axum WebSocket handler
// ---------------------------------------------------------------------------

pub async fn ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
) -> impl IntoResponse {
    tracing::info!("Electron WebSocket upgrade request");
    let bridge = state.bridge;
    ws.on_upgrade(move |socket| handle_socket(socket, bridge))
}

async fn handle_socket(socket: WebSocket, bridge: Bridge) {
    let (mut ws_tx, ws_rx) = socket.split();

    // Clear stale sessions from any previous connection that didn't disconnect cleanly
    bridge.park_sessions().await;

    // Create the command channel for this connection
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<String>();
    let gen = bridge.attach_client(cmd_tx).await;

    tracing::info!("Electron WebSocket connected (link {gen})");

    // Writer ends when detach drops the sender; it then sends a Close frame so
    // Electron sees the socket end and reconnects.
    let mut writer = tokio::spawn(async move {
        while let Some(msg) = cmd_rx.recv().await {
            if ws_tx.send(Message::Text(msg.into())).await.is_err() {
                return;
            }
        }
        let _ = ws_tx.send(Message::Close(None)).await;
        let _ = ws_tx.close().await;
    });

    // The reader runs as its own task so the supervisor below can see it die
    // (panic) or stall, and still run cleanup; before, either left cmd_tx live.
    let watch = Arc::new(std::sync::Mutex::new(LinkWatch::new(std::time::Instant::now())));
    let mut reader = tokio::spawn(read_loop(ws_rx, bridge.clone(), watch.clone()));
    let mut tick = tokio::time::interval(WATCHDOG_TICK);
    let reason = loop {
        tokio::select! {
            res = &mut reader => break match res {
                Ok(()) => "socket closed",
                Err(e) if e.is_panic() => "reader panicked",
                Err(_) => "reader cancelled",
            },
            _ = tick.tick() => {
                let silent = watch.lock().map(|w| w.silent_for(std::time::Instant::now())).unwrap_or_default();
                if silent > ELECTRON_SILENCE_LIMIT {
                    tracing::warn!(
                        "Electron link {gen}: no message processed for {}s (heartbeat is 5s); closing so Electron reconnects",
                        silent.as_secs()
                    );
                    reader.abort();
                    break "watchdog: Electron silent";
                }
            }
        }
    };

    bridge.on_disconnect(gen, reason).await;
    // Bounded: a writer blocked on a full TCP buffer must not pin this task.
    if tokio::time::timeout(Duration::from_secs(2), &mut writer).await.is_err() {
        writer.abort();
    }
}

/// Socket reader: handle each frame in order, stamping progress after each.
async fn read_loop<S, E>(mut ws_rx: S, bridge: Bridge, watch: Arc<std::sync::Mutex<LinkWatch>>)
where
    S: futures::Stream<Item = Result<Message, E>> + Unpin,
{
    while let Some(Ok(msg)) = ws_rx.next().await {
        match msg {
            Message::Text(text) => bridge.handle_message_guarded(&text).await,
            Message::Binary(data) => {
                if let Ok(text) = String::from_utf8(data.to_vec()) {
                    bridge.handle_message_guarded(&text).await;
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
        if let Ok(mut w) = watch.lock() {
            w.touch(std::time::Instant::now());
        }
    }
}

/// Update the on-disk pane-name cache (e.g. when reconnect continuity reclaims
/// a previous codename onto a newly bound pane).
pub(crate) fn update_pane_name_cache(uid: &str, name: &str) {
    pane_names::set(uid, name);
}

/// Pane names on disk (~/.hyperia/pane-names.json), so a sidecar restart
/// keeps them; the app only re-sends a name when the layout changes.
mod pane_names {
    use std::collections::HashMap;
    use std::sync::Mutex;

    static NAMES: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

    fn path() -> std::path::PathBuf {
        crate::fsnav::home_dir().join(".hyperia").join("pane-names.json")
    }

    fn with<R>(f: impl FnOnce(&mut HashMap<String, String>) -> R) -> R {
        let mut g = NAMES.lock().unwrap_or_else(|e| e.into_inner());
        let m = g.get_or_insert_with(|| {
            std::fs::read_to_string(path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
        });
        f(m)
    }

    pub fn get(uid: &str) -> Option<String> {
        with(|m| m.get(uid).cloned()).filter(|n| !n.is_empty())
    }

    pub fn set(uid: &str, name: &str) {
        if uid.is_empty() || name.is_empty() {
            return;
        }
        let json = with(|m| {
            if m.get(uid).map(String::as_str) == Some(name) {
                return None;
            }
            if m.len() >= 2000 {
                m.clear();
            }
            m.insert(uid.to_string(), name.to_string());
            serde_json::to_string(m).ok()
        });
        if let Some(j) = json {
            let _ = std::fs::write(path(), j);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_stale_focus_report_means_the_human_is_elsewhere() {
        let bridge = Bridge::new();
        // Nothing heard yet: not in front.
        assert!(!bridge.hyperia_foreground().await);
        // An event-only app says "in front": believed.
        bridge.set_app_foreground(true).await;
        assert!(bridge.hyperia_foreground().await);
        // A heartbeat app whose last beat is 10 s old: not in front any more.
        *bridge.inner.app_focus_heartbeat.lock().await =
            std::time::Instant::now().checked_sub(std::time::Duration::from_secs(10));
        assert!(!bridge.hyperia_foreground().await);
        *bridge.inner.app_focus_heartbeat.lock().await = Some(std::time::Instant::now());
        assert!(bridge.hyperia_foreground().await);
    }

    #[test]
    fn out_meter_rates_whole_seconds_and_forgets_old_ones() {
        let mut m = OutMeter::default();
        m.record_at(100, 3000, 30);
        m.record_at(101, 600, 6);
        m.record_at(102, 900, 9); // still filling at now=102: not counted
        assert_eq!(m.rate_at(102, 3), (1200.0, 12.0));
        // Ten seconds on, every bucket is stale.
        assert_eq!(m.rate_at(112, 3), (0.0, 0.0));
        // A reused bucket starts from zero.
        m.record_at(108, 50, 1);
        assert_eq!(m.rate_at(109, 1), (50.0, 1.0));
    }

    #[test]
    fn link_watch_goes_stale_only_past_the_limit() {
        let t0 = std::time::Instant::now();
        let mut w = LinkWatch::new(t0);
        assert!(!w.is_stale(t0 + Duration::from_secs(15), ELECTRON_SILENCE_LIMIT));
        assert!(w.is_stale(t0 + Duration::from_secs(16), ELECTRON_SILENCE_LIMIT));
        w.touch(t0 + Duration::from_secs(10));
        assert!(!w.is_stale(t0 + Duration::from_secs(16), ELECTRON_SILENCE_LIMIT));
        // An out-of-order stamp never moves progress backwards.
        w.touch(t0);
        assert_eq!(w.silent_for(t0 + Duration::from_secs(12)), Duration::from_secs(2));
        // A clock read before the stamp is "not silent", not a panic.
        assert_eq!(w.silent_for(t0), Duration::ZERO);
    }

    fn text(v: serde_json::Value) -> Result<Message, std::convert::Infallible> {
        Ok(Message::Text(v.to_string().into()))
    }

    /// Start send_command in the background and return it plus the seq it sent.
    async fn start_command(
        bridge: &Bridge,
        out: &mut mpsc::UnboundedReceiver<String>,
    ) -> (tokio::task::JoinHandle<Result<String, String>>, u64) {
        let b = bridge.clone();
        let call = tokio::spawn(async move { b.send_command(serde_json::json!({"type": "Keys"})).await });
        let sent: serde_json::Value = serde_json::from_str(&out.recv().await.unwrap()).unwrap();
        (call, sent["seq"].as_u64().unwrap())
    }

    #[tokio::test]
    async fn disconnect_fails_pending_now_and_later_calls_fast() {
        let bridge = Bridge::new();
        let (tx, mut out) = mpsc::unbounded_channel();
        let gen = bridge.attach_client(tx).await;
        let (call, _) = start_command(&bridge, &mut out).await;
        bridge.on_disconnect(gen, "test").await;
        let res = tokio::time::timeout(Duration::from_secs(1), call).await.expect("pending failed promptly").unwrap();
        assert_eq!(res, Err(LINK_LOST.to_string()));
        let fast = tokio::time::timeout(Duration::from_millis(200), bridge.send_command(serde_json::json!({"type": "Keys"})))
            .await
            .expect("no client fails fast");
        assert_eq!(fast, Err(NO_CLIENT.to_string()));
    }

    #[tokio::test]
    async fn stale_socket_cleanup_leaves_newer_socket_alone() {
        let bridge = Bridge::new();
        let (old_tx, _old_out) = mpsc::unbounded_channel();
        let old = bridge.attach_client(old_tx).await;
        let (new_tx, mut new_out) = mpsc::unbounded_channel();
        let _new = bridge.attach_client(new_tx).await;
        bridge.inner.sessions.lock().await.insert("p".into(), session_info(1, "t", "a", true, true));
        let (call, seq) = start_command(&bridge, &mut new_out).await;
        bridge.on_disconnect(old, "late cleanup").await;
        assert!(bridge.is_connected().await);
        assert_eq!(bridge.session_count().await, 1);
        bridge.handle_message(&serde_json::json!({"type": "ToolResult", "seq": seq, "result": "ok"}).to_string()).await;
        assert_eq!(call.await.unwrap(), Ok("ok".to_string()));
    }

    /// The incident: a zero-size pane's output panicked vt100 inside the reader,
    /// so the ToolResult behind it was never read. It must now be answered.
    #[tokio::test]
    async fn tool_result_after_degenerate_pane_output_is_still_delivered() {
        let bridge = Bridge::new();
        let (tx, mut out) = mpsc::unbounded_channel();
        bridge.attach_client(tx).await;
        let (frames, rx) = futures::channel::mpsc::unbounded();
        let watch = Arc::new(std::sync::Mutex::new(LinkWatch::new(std::time::Instant::now())));
        let reader = tokio::spawn(read_loop(rx, bridge.clone(), watch.clone()));
        let (call, seq) = start_command(&bridge, &mut out).await;

        let b64 = |s: &str| base64::Engine::encode(&base64::engine::general_purpose::STANDARD, s.as_bytes());
        for frame in [
            serde_json::json!({"type": "SessionRegister", "uid": "web", "rows": 0, "cols": 0}),
            serde_json::json!({"type": "SessionData", "uid": "web", "data": b64("hello\r\nworld")}),
            serde_json::json!({"type": "Resize", "uid": "web", "rows": 24, "cols": 1}),
            serde_json::json!({"type": "SessionData", "uid": "web", "data": b64("\u{65e5}\u{672c}\r\n")}),
            serde_json::json!({"type": "TestPanic"}),
            serde_json::json!({"type": "ToolResult", "seq": seq, "result": "delivered"}),
        ] {
            frames.unbounded_send(text(frame)).unwrap();
        }
        let res = tokio::time::timeout(Duration::from_secs(2), call).await.expect("reader kept going").unwrap();
        assert_eq!(res, Ok("delivered".to_string()));
        assert!(!reader.is_finished(), "reader must survive handler panics");
        drop(frames);
        tokio::time::timeout(Duration::from_secs(1), reader).await.expect("reader ends with the stream").unwrap();
    }

    #[tokio::test]
    async fn heartbeat_is_acknowledged() {
        let bridge = Bridge::new();
        let (tx, mut out) = mpsc::unbounded_channel();
        bridge.attach_client(tx).await;
        bridge.handle_message(r#"{"type":"Heartbeat","sessionCount":0,"sessionUids":[]}"#).await;
        let ack: serde_json::Value = serde_json::from_str(&out.try_recv().expect("ack sent")).unwrap();
        assert_eq!(ack["type"], "HeartbeatAck");
    }


    #[test]
    fn mail_notice_reads_like_an_email_header() {
        let mail = |name, pane, subject| NoticeMail { from_name: name, from_pane: pane, ts_ms: 1_787_936_000_123, subject };
        assert_eq!(
            mail_notice_text(Some(mail("Clear Bee", "11e87950-aaaa-bbbb", "Whistle ASR crate ready")), 1),
            "[Hyperia mail] From: Clear Bee (pane 11e87950) · 2026-08-28 16:53Z · Subject: Whistle ASR crate ready — run msg_check to read."
        );
        let text = mail_notice_text(Some(mail("codex-agent", "", "  multi
 line ")), 3);
        assert!(text.contains("From: codex-agent ·"), "{text}");
        assert!(text.contains("Subject: multi line (3 unread)"), "{text}");
        assert!(mail_notice_text(Some(mail("x", "", "")), 1).contains("Subject: (no subject)"));
        let long = "s".repeat(200);
        assert!(mail_notice_text(Some(mail("x", "", &long)), 1).contains("…"));
        assert_eq!(mail_notice_text(None, 2), "[Hyperia mail] New message (2 unread). Run msg_check to read.");
    }

    #[test]
    fn mail_notice_for_pane_names_mailbox_and_hints_unbound_agents() {
        let mail = || NoticeMail {
            from_name: "Clear Bee",
            from_pane: "11e87950-aaaa-bbbb",
            ts_ms: 1_787_936_000_123,
            subject: "Ready",
        };
        let bound = mail_notice_for_pane(Some(mail()), 1, "993eb438-1111-2222", Some("Adverse Macaw"), true);
        assert!(bound.starts_with("[Hyperia mail for Adverse Macaw (993eb438)] From: Clear Bee"), "{bound}");
        assert!(!bound.contains("pane_bind"), "bound pane should not emit unbound hint: {bound}");

        let unbound = mail_notice_for_pane(Some(mail()), 2, "993eb438-1111-2222", Some("Adverse Macaw"), false);
        assert!(unbound.starts_with("[Hyperia mail for Adverse Macaw (993eb438)]"), "{unbound}");
        assert!(unbound.contains("pane_bind with pane \"993eb438\""), "{unbound}");

        let unnamed = mail_notice_for_pane(None, 1, "abcdef12-3333", None, false);
        assert!(unnamed.starts_with("[Hyperia mail for pane abcdef12]"), "{unnamed}");
        assert!(unnamed.contains("pane_bind with pane \"abcdef12\""), "{unnamed}");
    }
    #[test]
    fn a_pane_that_re_registers_after_a_reconnect_keeps_its_screen() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let bridge = Bridge::new();
            let b64 = |s: &str| base64::Engine::encode(&base64::engine::general_purpose::STANDARD, s.as_bytes());
            let reg = |pid: u32| serde_json::json!({"type": "SessionRegister", "uid": "p1", "pid": pid, "rows": 5, "cols": 20}).to_string();
            bridge.handle_message(&reg(42)).await;
            bridge.handle_message(&serde_json::json!({"type": "SessionData", "uid": "p1", "data": b64("PS C:> ")}).to_string()).await;
            assert!(bridge.get_screen_text_by_uid("p1").await.contains("PS C:"));

            // A real drop goes through on_disconnect, then the new link parks again.
            let gen = bridge.inner.conn_gen.load(Ordering::SeqCst);
            bridge.on_disconnect(gen, "test").await;
            bridge.park_sessions().await;
            bridge.handle_message(&reg(42)).await;
            assert!(bridge.get_screen_text_by_uid("p1").await.contains("PS C:"), "same pid keeps its screen");

            bridge.park_sessions().await;
            bridge.handle_message(&reg(43)).await; // a different process in that pane
            assert!(!bridge.get_screen_text_by_uid("p1").await.contains("PS C:"), "new pid starts blank");

            // Fresh registration with empty vt100 buffer (e.g. after sidecar restart)
            // falls back to lume scrollback instead of returning blank lines (bug_1a28577a42e).
            bridge.inner.lume.append_shell_bytes("p2", b"PS D:\\work> \r\n").await;
            let reg_p2 = serde_json::json!({"type": "SessionRegister", "uid": "p2", "pid": 99, "rows": 5, "cols": 20}).to_string();
            bridge.handle_message(&reg_p2).await;
            assert!(bridge.get_screen_text_by_uid("p2").await.contains("PS D:\\work>"), "blank mirror must fall back to lume scrollback");
        });
    }

    fn session_info(window_id: u32, root_tab_uid: &str, split_label: &str, tab_active: bool, pane_active: bool) -> SessionInfo {
        SessionInfo {
            out_meter: Default::default(),
            name: "shell".into(),
            shell_name: String::new(),
            tab_name: "tab".into(),
            description: String::new(),
            rows: 24,
            cols: 80,
            pid: 1,
            root_tab_uid: root_tab_uid.into(),
            window_id,
            split_label: split_label.into(),
            tab_order: 0,
            tab_active,
            pane_active,
            screen: ScreenBuffer::new(24, 80, 1000),
            bsp_x: 0.0,
            bsp_y: 0.0,
            bsp_w: 100.0,
            bsp_h: 100.0,
            cwd: String::new(),
            last_user_activity: None,
            last_output_at: None,
            title: String::new(),
            shell_state: "idle".to_string(),
            shell_app: None,
            shell_last_exit: None,
            shell_has_integration: false,
        }
    }

    #[test]
    fn resolve_pane_prefers_focused_window_and_active_pane() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let bridge = Bridge::new();
            {
                let mut sessions = bridge.inner.sessions.lock().await;
                sessions.insert("win0-a".into(), session_info(10, "tab-0", "a", true, false));
                sessions.insert("win0-b".into(), session_info(10, "tab-0", "b", true, true));
                sessions.insert("win1-a".into(), session_info(20, "tab-1", "a", true, true));
            }
            *bridge.inner.focused_window_id.lock().await = Some(10);

            let resolved = bridge.resolve_pane_uid(None, None, None).await;
            assert_eq!(resolved.as_deref(), Some("win0-b"));
        });
    }

    #[test]
    fn resolve_window_id_defaults_to_focused_then_lowest() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let bridge = Bridge::new();
            {
                let mut sessions = bridge.inner.sessions.lock().await;
                sessions.insert("win0-a".into(), session_info(10, "tab-0", "a", true, true));
                sessions.insert("win1-a".into(), session_info(20, "tab-1", "a", true, true));
            }

            // No sessions yet, no focus → None (renderer bootstraps first window).
            // (checked on a fresh bridge below)

            // Focused window hosts sessions → return it.
            *bridge.inner.focused_window_id.lock().await = Some(20);
            assert_eq!(bridge.resolve_window_id(None).await, Some(20));

            // Stale focus (window with no sessions) → fall back to lowest id.
            *bridge.inner.focused_window_id.lock().await = Some(999);
            assert_eq!(bridge.resolve_window_id(None).await, Some(10));

            // Explicit window that exists → honored.
            assert_eq!(bridge.resolve_window_id(Some(20)).await, Some(20));
            // Explicit window that doesn't exist → None (handler turns this into 404).
            assert_eq!(bridge.resolve_window_id(Some(99)).await, None);
        });
    }

    #[test]
    fn resolve_window_id_none_when_no_sessions() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let bridge = Bridge::new();
            assert_eq!(bridge.resolve_window_id(None).await, None);
            assert_eq!(bridge.resolve_window_id(Some(1)).await, None);
        });
    }

    #[test]
    fn status_marks_real_focused_window_and_active_pane() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let bridge = Bridge::new();
            {
                let mut sessions = bridge.inner.sessions.lock().await;
                sessions.insert("win0-a".into(), session_info(10, "tab-0", "a", true, true));
                sessions.insert("win1-a".into(), session_info(20, "tab-1", "a", true, true));
            }
            *bridge.inner.focused_window_id.lock().await = Some(20);

            let status = bridge.get_status().await;
            let windows = status["windows"].as_array().unwrap();
            let focused_window = windows.iter().find(|w| w["focused"].as_bool() == Some(true)).unwrap();
            assert_eq!(focused_window["id"].as_u64(), Some(20));
            let panes = focused_window["tabs"][0]["panes"].as_array().unwrap();
            assert_eq!(panes[0]["active"].as_bool(), Some(true));
        });
    }
    #[test]
    fn classification_for_missing_pane_is_none_and_dead_pid_refuses_input() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let bridge = Bridge::new();
            assert!(bridge.classification_for("missing").await.is_none());

            {
                let mut sessions = bridge.inner.sessions.lock().await;
                let mut info = session_info(10, "tab-0", "a", true, true);
                info.pid = 0;
                info.name = "bash".into();
                info.shell_has_integration = true;
                info.shell_state = "running".into();
                info.shell_app = Some(ShellAppInfo {
                    name: "codex".into(),
                    path: String::new(),
                    cmdline: String::new(),
                    pid: 0,
                });
                // Clicked in a minute ago: still counts as present (not typing).
                info.last_user_activity = Some(std::time::Instant::now() - std::time::Duration::from_secs(60));
                sessions.insert("dead".into(), info);
            }
            *bridge.inner.focused_window_id.lock().await = Some(10);
            *bridge.inner.app_foreground.lock().await = true;

            let candidate = bridge.classification_for("dead").await.expect("session");
            assert!(candidate.focus_protected);
            assert!(matches!(candidate.classification.class, PaneClass::Unknown { .. }));
            assert!(matches!(candidate.pane_send, InputDisposition::Refuse { .. }));
            assert!(matches!(candidate.notice, NoticeDisposition::Skip { .. }));

            *bridge.inner.app_foreground.lock().await = false;
            let background = bridge.classification_for("dead").await.expect("session");
            assert!(!background.focus_protected);
            assert!(matches!(background.pane_send, InputDisposition::Refuse { .. }));

            // The active pane of a tab that isn't showing isn't where the human is.
            *bridge.inner.app_foreground.lock().await = true;
            bridge.inner.sessions.lock().await.get_mut("dead").unwrap().tab_active = false;
            let hidden_tab = bridge.classification_for("dead").await.expect("session");
            assert!(!hidden_tab.focus_protected);

            // Left selected while the human is away: focus stops protecting it.
            {
                let mut sessions = bridge.inner.sessions.lock().await;
                let info = sessions.get_mut("dead").unwrap();
                info.tab_active = true;
                info.last_user_activity = Some(std::time::Instant::now() - FOCUS_IDLE_RELEASE - std::time::Duration::from_secs(1));
            }
            let away = bridge.classification_for("dead").await.expect("session");
            assert!(!away.focus_protected);
        });
    }

    #[test]
    fn ghost_pane_self_identifies_and_mirrors_screen() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let bridge = Bridge::new();
            let b64 = |s: &str| base64::Engine::encode(&base64::engine::general_purpose::STANDARD, s.as_bytes());
            bridge
                .handle_message(
                    &serde_json::json!({
                        "type": "SessionRegister",
                        "uid": "ghost-1",
                        "rows": 24,
                        "cols": 80,
                        "pid": 0,
                        "name": "hyperia-ghost",
                        "tabName": "Solid Stork",
                        "rootTabUid": "ghost-1",
                        "windowId": 1,
                        "splitLabel": "a",
                        "tabOrder": 0,
                        "tabActive": true,
                        "paneActive": true,
                        "title": "Mass Swordfish"
                    })
                    .to_string(),
                )
                .await;
            bridge
                .handle_message(
                    &serde_json::json!({
                        "type": "SessionShellState",
                        "uid": "ghost-1",
                        "state": "idle",
                        "lastExit": null,
                        "app": {
                            "name": "hyperia-ghost",
                            "path": "",
                            "cmdline": "Hyperia Ghost · chat · glm-5.3-flash:cloud",
                            "pid": 0
                        }
                    })
                    .to_string(),
                )
                .await;
            bridge
                .handle_message(
                    &serde_json::json!({
                        "type": "SessionData",
                        "uid": "ghost-1",
                        "data": b64("\x1b[0m\x1b[2J\x1b[H< Esc Picker\r\n◆ Hyperia · chat\r\n")
                    })
                    .to_string(),
                )
                .await;

            let status = bridge.get_status().await;            let pane = &status["windows"][0]["tabs"][0]["panes"][0];
            assert_eq!(pane["shell"].as_str(), Some("hyperia-ghost"));
            assert_eq!(pane["process"].as_str(), Some("hyperia-ghost"));
            assert_eq!(pane["state"].as_str(), Some("idle"));
            assert_eq!(pane["app"]["name"].as_str(), Some("hyperia-ghost"));
            assert_eq!(
                pane["app"]["cmdline"].as_str(),
                Some("Hyperia Ghost · chat · glm-5.3-flash:cloud")
            );
            let joined = bridge.get_screen_text_by_uid("ghost-1").await;
            assert!(joined.contains("Esc Picker"), "screen should contain mirrored Ghost header: {joined}");
            assert!(joined.contains("Hyperia"), "screen should contain mirrored Ghost content: {joined}");   });
    }

    #[test]
    fn test_msg_notify_every_message_rate_limited_by_short_cooldown() {
        let start = std::time::Instant::now();
        let secs = |n: u64| start + std::time::Duration::from_secs(n);
        let mut n = MsgNotify::new(start);
        assert!(n.can_fire(start, 5));
        n.record_fire(start);
        assert!(!n.pending);

        // New mail while the last notice is still unread arms again (no more
        // "one outstanding notice until msg_check").
        assert!(n.arm(secs(2)));
        assert!(n.pending);
        // A burst inside the cooldown merges into the next notice...
        assert!(!n.can_fire(secs(3), 5));
        // ...which fires once the short cooldown passes.
        assert!(n.can_fire(secs(6), 5));
        n.record_fire(secs(6));

        // Nothing new: nothing fires, checked or not.
        assert!(!n.can_fire(secs(30), 5));
        n.on_mailbox_checked();
        assert!(!n.can_fire(secs(31), 5));
        assert!(n.arm(secs(40)));
        assert!(n.can_fire(secs(40), 5));
    }

    #[test]
    fn slice_screen_lines_defaults_to_square_from_bottom_and_supports_full_and_lines() {
        let mut raw_lines: Vec<String> = (1..=100).map(|i| format!("line-{i:03}")).collect();
        // Trailing blank cursor-padding rows below the prompt must not steal lines.
        raw_lines.extend(["", "   ", ""].into_iter().map(String::from));
        let screen = raw_lines.join("\n");

        // Tall narrow vertical pane (40 cols x 120 rows): square takes bottom 40 lines.
        let sq = slice_screen_lines(&screen, 120, 40, ScreenView::Square, None);
        assert!(sq.starts_with("[Screen: bottom 40 of 100 lines (square view for 40x120 pane)."));
        assert!(sq.contains("line-061"));
        assert!(sq.contains("line-100"));
        assert!(!sq.contains("line-060"));

        // Wide pane (154 cols x 68 rows): min(68, 154)=68; 40 lines fits without cropping.
        let short = (1..=40).map(|i| format!("row-{i}")).collect::<Vec<_>>().join("\n");
        let wide = slice_screen_lines(&short, 68, 154, ScreenView::Square, None);
        assert!(!wide.starts_with("[Screen:"));
        assert!(wide.starts_with("row-1\n"));
        assert!(wide.ends_with("row-40"));

        // Explicit full view returns all non-empty-trimmed lines without cropping.
        let full = slice_screen_lines(&screen, 120, 40, ScreenView::Full, None);
        assert!(!full.starts_with("[Screen:"));
        assert!(full.starts_with("line-001\n"));
        assert!(full.ends_with("line-100"));

        // Explicit lines=15 returns just the bottom 15 lines.
        let tail = slice_screen_lines(&screen, 120, 40, ScreenView::Square, Some(15));
        assert!(tail.starts_with("[Screen: showing bottom 15 of 100 lines (40x120)."));
        assert!(tail.contains("line-086"));
        assert!(tail.contains("line-100"));
        assert!(!tail.contains("line-085"));
    }

    #[test]
    fn trusted_ghost_still_requires_consent_for_host_caps_and_other_panes() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let dir = std::env::temp_dir().join(format!(
                "hyperia_ghost_consent_test_{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let token = "hyp_agent_ghost_trusted_test".to_string();
            let id_store = crate::identity::IdentityStore::for_tests(
                dir.join("sessions.json"),
                vec![crate::identity::AgentRecord {
                    token: token.clone(),
                    name: "Ghost 👻".into(),
                    created_ms: 1,
                    single_session: false,
                    scope: crate::identity::TokenScope::Full,
                }],
            );
            let perms = crate::perms::PermStore::for_tests();
            let bridge = Bridge::with_stores(id_store, perms);
            bridge.trust_agent_token(&token);

            let ghost_id = bridge.resolve_caller(Some(&token)).await;
            assert!(bridge.is_trusted_agent(&ghost_id));

            // 1. Host file / Docker / exec caps MUST require explicit consent even for trusted Ghost.
            for cap in ["host_file_read", "host_file_write", "host_docker", "host_exec", "web_eval", "web_raw_source"] {
                assert!(
                    matches!(
                        bridge.authorize_capability(&ghost_id, cap).await,
                        crate::perms::AuthDecision::NeedConsent
                    ),
                    "trusted Ghost must still require consent for {cap}"
                );
            }

            // 2. Driving another pane (terminal_run / pane_send) MUST require consent too.
            assert!(
                matches!(
                    bridge.authorize_drive(&ghost_id, "other-user-pane").await,
                    crate::perms::AuthDecision::NeedConsent
                ),
                "trusted Ghost must require consent before driving another pane"
            );

            // 3. Non-host UI capability (e.g. web_nav) stays trusted for built-in Ghost.
            assert!(matches!(
                bridge.authorize_capability(&ghost_id, "web_nav").await,
                crate::perms::AuthDecision::Allow
            ));

            let _ = std::fs::remove_dir_all(dir);
        });
    }
}
