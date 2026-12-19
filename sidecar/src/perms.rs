//! Per-pane access permissions (the cross-pane consent ledger).
//!
//! When one caller wants to drive a pane it does not own, Hyperia raises a
//! consent prompt *in the target pane*. The human there allows or denies,
//! picks a scope ("just this pane" / "any pane") and a duration. Grants are
//! remembered until they expire or the relevant pane closes.
//!
//! This is only the cross-pane tier. Home-pane refusal (an agent can't drive
//! the pane it's running in) and owned-pane free access are handled elsewhere;
//! this module is purely the request/grant bookkeeping + the test surface.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

/// Sentinel "pane" key for create-capability grants/denials (create has no
/// real pane target). Kept out-of-band so it can't collide with a real uid.
pub const CREATE_KEY: &str = "__create__";

/// Consent action for a sticky run awaiting approval (main.rs resolves it).
pub const STICKY_RUN_ACTION: &str = "sticky_run";

/// Consent action for opening one page in the default browser (browser_open.rs).
pub const OPEN_BROWSER_ACTION: &str = "open_browser";

/// A pending consent prompt awaiting a human decision.
#[derive(Clone)]
pub struct PermRequest {
    pub id: String,
    /// Friendly identity of the caller (e.g. "Maximus 🤖", or an external label).
    pub requester: String,
    /// Pane uid the caller lives in, if it's an in-Hyperia agent ("" if external).
    pub requester_pane: String,
    /// For drive: the pane being asked for. For create: a focused-pane hint (display only).
    pub target_pane: String,
    /// "drive" (default) or "create_pane" / "create_tab" / "create_window" /
    /// "create_web" / "create_sticky" — drives prompt text + grant type.
    pub action: String,
    /// Caller-supplied rationale (from request_access purpose=). Shown on the
    /// consent prompt + audited so the human knows WHY. "" if none given.
    pub purpose: String,
    /// Key a drive/message grant or denial is remembered under: the stable
    /// `pane:<uid>` slot for a verified-bound agent, else `requester`.
    pub grant_key: String,
}

/// A granted permission. `expires_at == None` means "always" — it lives until
/// revoked or the pane closes.
#[derive(Clone)]
struct Grant {
    requester: String,
    /// "any" = caller may drive any pane; "pane" = only `pane`.
    scope: String,
    pane: String,
    expires_at: Option<Instant>,
}

impl Grant {
    fn live(&self, now: Instant) -> bool {
        self.expires_at.map_or(true, |t| t > now)
    }
}

/// A per-agent create-capability grant. `once` = consume on next create;
/// otherwise `expires_at` (None = always) bounds it.
#[derive(Clone)]
struct CreateGrant {
    agent: String,
    expires_at: Option<Instant>,
    once: bool,
}

/// Outcome of an authorization check for driving a pane.
pub enum AuthDecision {
    /// Proceed.
    Allow,
    /// Caller IS this pane — can't drive its own terminal.
    RefuseHome,
    /// Anonymous caller under enforcement — needs an identity first.
    SoftWall,
    /// The user recently denied this caller for this pane — report it, don't re-prompt.
    Denied,
    /// Identified but not owner/granted — raise a consent prompt.
    NeedConsent,
}

pub struct PermStore {
    // None is a revoked session; links are registered only from the durable identity store.
    parents: std::sync::RwLock<HashMap<String, Option<(String, Option<u64>)>>>,
    /// Agent principal -> pane uid of its verified, live binding. Refreshed from the
    /// BindingStore on each authorization (docs/mcp-session-identity.md).
    slots: std::sync::RwLock<HashMap<String, String>>,
    pending: Mutex<HashMap<String, PermRequest>>,
    grants: Mutex<Vec<Grant>>,
    /// pane uid → access token. Minted lazily on first request, stable for the
    /// pane's lifetime, revoked when the pane closes. The human copies one from
    /// the pane menu and hands it to an external agent, which presents it in its
    /// MCP Authorization header to be recognised as that pane.
    tokens: Mutex<HashMap<String, String>>,
    /// pane uid → owner label. Stamped when an identified caller creates the
    /// pane (split/new-tab); owners may drive their own panes freely.
    owners: Mutex<HashMap<String, String>>,
    /// (requester, pane) → time the user denied it. A denial reports back and
    /// suppresses re-prompts for a cooldown window, so a "no" actually sticks.
    /// Create denials use the `CREATE_KEY` sentinel as the pane.
    denials: Mutex<HashMap<(String, String), Instant>>,
    /// Per-agent create-capability grants (capability="create", no pane scope).
    create_grants: Mutex<Vec<CreateGrant>>,
    /// Per-agent capability grants for the non-create/non-drive gated actions:
    /// identity label → set of capability names ("files", "settings", "web_eval",
    /// "manage", ...). Persisted (perms.json) like all durable grants.
    cap_grants: Mutex<HashMap<String, std::collections::HashSet<String>>>,
    /// Master enforcement switch. ON by default — every boot comes up gated
    /// (home-refusal / ownership / grants / consent / soft-wall). Durable
    /// grants + pane tokens persist across restarts (perms.json); timed and
    /// one-shot grants stay ephemeral. Runtime-toggleable for debugging;
    /// resets to ON on restart.
    enforce: AtomicBool,
    next_id: AtomicU64,
    persist_path: Option<std::path::PathBuf>,
}

// ---------------------------------------------------------------------------
// Persistence — pane tokens/owners and durable grants survive sidecar
// restarts. The documented pane-token lifecycle is "stable for the pane's
// LIFETIME, revoked when the pane closes" — panes (and their uids) survive a
// sidecar restart via session reattach, so the old restart-wipe was the bug:
// every restart stranded the whole container fleet on "No identity" and
// re-consent storms. Timed and one-shot grants stay ephemeral by design;
// denial cooldowns and the enforce switch still reset every boot.
// ---------------------------------------------------------------------------

fn perms_path() -> std::path::PathBuf {
    crate::fsnav::home_dir().join(".hyperia").join("perms.json")
}

fn load_persisted() -> (
    HashMap<String, String>,
    HashMap<String, String>,
    Vec<Grant>,
    Vec<CreateGrant>,
    HashMap<String, std::collections::HashSet<String>>,
) {
    let mut tokens = HashMap::new();
    let mut owners = HashMap::new();
    let mut grants = Vec::new();
    let mut create_grants = Vec::new();
    let mut cap_grants: HashMap<String, std::collections::HashSet<String>> = HashMap::new();
    let mut schema = crate::identity::PERMS_SCHEMA_VERSION;
    let mut existed = false;
    if let Ok(data) = std::fs::read_to_string(perms_path()) {
        existed = true;
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&data) {
            schema = v["schema"].as_u64().unwrap_or(0);
            if let Some(m) = v["tokens"].as_object() {
                for (k, val) in m {
                    if let Some(s) = val.as_str() {
                        tokens.insert(k.clone(), s.to_string());
                    }
                }
            }
            if let Some(m) = v["owners"].as_object() {
                for (k, val) in m {
                    if let Some(s) = val.as_str() {
                        owners.insert(k.clone(), s.to_string());
                    }
                }
            }
            if let Some(arr) = v["grants"].as_array() {
                for g in arr {
                    let (Some(requester), Some(scope), Some(pane)) =
                        (g["requester"].as_str(), g["scope"].as_str(), g["pane"].as_str())
                    else {
                        continue;
                    };
                    grants.push(Grant {
                        requester: requester.to_string(),
                        scope: scope.to_string(),
                        pane: pane.to_string(),
                        expires_at: None,
                    });
                }
            }
            if let Some(arr) = v["create_grants"].as_array() {
                for a in arr {
                    if let Some(agent) = a.as_str() {
                        create_grants.push(CreateGrant {
                            agent: agent.to_string(),
                            expires_at: None,
                            once: false,
                        });
                    }
                }
            }
            if let Some(m) = v["cap_grants"].as_object() {
                for (agent, caps) in m {
                    if let Some(arr) = caps.as_array() {
                        let set: std::collections::HashSet<String> =
                            arr.iter().filter_map(|c| c.as_str().map(String::from)).collect();
                        if !set.is_empty() {
                            cap_grants.insert(agent.clone(), set);
                        }
                    }
                }
            }
        }
    }
    if schema < crate::identity::PERMS_SCHEMA_VERSION {
        let names = crate::identity::IdentityStore::registered_names_from_disk();
        let mut migrated = false;
        owners.retain(|_, owner| match crate::identity::cutover_requester(owner, &names) {
            crate::identity::RequesterCutover::Key(key) => {
                if key != *owner {
                    migrated = true;
                }
                *owner = key;
                true
            }
            crate::identity::RequesterCutover::Invalidate => {
                migrated = true;
                false
            }
        });
        grants.retain_mut(|grant| match crate::identity::cutover_requester(&grant.requester, &names) {
            crate::identity::RequesterCutover::Key(key) => {
                if key != grant.requester {
                    migrated = true;
                }
                grant.requester = key;
                true
            }
            crate::identity::RequesterCutover::Invalidate => {
                migrated = true;
                false
            }
        });
        grants.sort_by(|a, b| {
            (&a.requester, &a.scope, &a.pane).cmp(&(&b.requester, &b.scope, &b.pane))
        });
        grants.dedup_by(|a, b| a.requester == b.requester && a.scope == b.scope && a.pane == b.pane);
        create_grants.retain_mut(|grant| match crate::identity::cutover_requester(&grant.agent, &names) {
            crate::identity::RequesterCutover::Key(key) => {
                if key != grant.agent {
                    migrated = true;
                }
                grant.agent = key;
                true
            }
            crate::identity::RequesterCutover::Invalidate => {
                migrated = true;
                false
            }
        });
        create_grants.sort_by(|a, b| a.agent.cmp(&b.agent));
        create_grants.dedup_by(|a, b| a.agent == b.agent);
        let mut merged_caps: HashMap<String, std::collections::HashSet<String>> = HashMap::new();
        for (agent, caps) in cap_grants.drain() {
            match crate::identity::cutover_requester(&agent, &names) {
                crate::identity::RequesterCutover::Key(key) => {
                    if key != agent {
                        migrated = true;
                    }
                    merged_caps.entry(key).or_default().extend(caps);
                }
                crate::identity::RequesterCutover::Invalidate => migrated = true,
            }
        }
        cap_grants = merged_caps;
        if existed {
            let _ = migrated;
            let owners_json: serde_json::Map<String, serde_json::Value> = owners
                .iter()
                .map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone())))
                .collect();
            let tokens_json: serde_json::Map<String, serde_json::Value> = tokens
                .iter()
                .map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone())))
                .collect();
            let grants_json: Vec<serde_json::Value> = grants
                .iter()
                .map(|g| serde_json::json!({"requester": g.requester, "scope": g.scope, "pane": g.pane}))
                .collect();
            let create_json: Vec<serde_json::Value> =
                create_grants.iter().map(|g| serde_json::Value::String(g.agent.clone())).collect();
            let caps_json: serde_json::Map<String, serde_json::Value> = cap_grants
                .iter()
                .map(|(agent, caps)| {
                    (
                        agent.clone(),
                        serde_json::Value::Array(
                            caps.iter().map(|c| serde_json::Value::String(c.clone())).collect(),
                        ),
                    )
                })
                .collect();
            let doc = serde_json::json!({
                "schema": crate::identity::PERMS_SCHEMA_VERSION,
                "tokens": tokens_json,
                "owners": owners_json,
                "grants": grants_json,
                "create_grants": create_json,
                "cap_grants": caps_json,
            });
            let _ = crate::util::write_json_file_atomic(&perms_path(), &doc);
        }
    }
    (tokens, owners, grants, create_grants, cap_grants)
}

#[cfg(test)]
#[path = "message_acl_tests.rs"]
mod message_acl_tests;

impl Default for PermStore {
    fn default() -> Self {
        let (tokens, owners, grants, create_grants, cap_grants) = load_persisted();
        Self {
            parents: std::sync::RwLock::default(),
            slots: std::sync::RwLock::default(),
            pending: Mutex::default(),
            grants: Mutex::new(grants),
            tokens: Mutex::new(tokens),
            owners: Mutex::new(owners),
            denials: Mutex::default(),
            create_grants: Mutex::new(create_grants),
            cap_grants: Mutex::new(cap_grants),
            enforce: AtomicBool::new(true), // gated out of the box
            next_id: AtomicU64::default(),
            persist_path: Some(perms_path()),
        }
    }
}

impl PermStore {
    #[cfg(test)]
    pub(crate) fn for_tests() -> Self {
        Self {
            parents: std::sync::RwLock::default(),
            slots: std::sync::RwLock::default(),
            pending: Mutex::default(), grants: Mutex::default(), tokens: Mutex::default(),
            owners: Mutex::default(), denials: Mutex::default(), create_grants: Mutex::default(),
            cap_grants: Mutex::default(), enforce: AtomicBool::new(true),
            next_id: AtomicU64::default(), persist_path: None,
        }
    }
    pub fn set_parent(&self, child: &str, parent: &str) {
        self.set_parent_until(child, parent, None);
    }

    pub fn set_parent_until(&self, child: &str, parent: &str, expires_ms: Option<u64>) {
        self.parents.write().unwrap().insert(child.into(), Some((parent.into(), expires_ms)));
    }

    pub fn remove_parent(&self, child: &str) {
        self.parents.write().unwrap().insert(child.into(), None);
    }

    /// Record (or clear) the pane an agent is bound to. Callers pass only a
    /// BindingStore-verified live pane, never a caller-supplied id.
    pub fn set_slot(&self, requester: &str, pane: Option<&str>) {
        let mut slots = self.slots.write().unwrap();
        match pane.filter(|p| !p.is_empty() && requester.starts_with("agent:")) {
            Some(pane) => { slots.insert(requester.into(), pane.into()); }
            None => { slots.remove(requester); }
        }
    }

    /// Stable `pane:<uid>` key for a bound agent. A revoked child has no grant
    /// keys, so it gets no slot either.
    pub fn slot_key(&self, requester: &str) -> Option<String> {
        if self.grant_keys(requester).is_empty() { return None; }
        self.slots.read().unwrap().get(requester).map(|pane| format!("pane:{pane}"))
    }

    /// Pane uid of the requester's slot, for prompt text.
    pub fn slot_pane(&self, requester: &str) -> Option<String> {
        self.slot_key(requester).map(|key| key["pane:".len()..].to_string())
    }

    /// Where a new drive/message grant or denial for `requester` is remembered.
    pub fn grant_key_for(&self, requester: &str) -> String {
        self.slot_key(requester).unwrap_or_else(|| requester.to_string())
    }

    /// Keys whose drive/message grants apply: own, parent's, and the verified pane
    /// slot. Capability and create grants never widen to the slot.
    fn drive_grant_keys(&self, requester: &str) -> Vec<String> {
        let mut keys = self.grant_keys(requester);
        if let Some(slot) = self.slot_key(requester) {
            if !keys.contains(&slot) { keys.push(slot); }
        }
        keys
    }

    fn grant_keys(&self, requester: &str) -> Vec<String> {
        match self.parents.read().unwrap().get(requester) {
            Some(Some((parent, deadline))) => {
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default().as_millis() as u64;
                if deadline.is_some_and(|deadline| now >= deadline) { Vec::new() }
                else { vec![requester.into(), parent.clone()] }
            },
            Some(None) => Vec::new(),
            None if requester.starts_with("agent:mcp-session/") => Vec::new(),
            None => vec![requester.into()],
        }
    }

    /// Write-through persistence: durable state only (tokens, owners,
    /// non-expiring grants). Best-effort — a failed write never breaks the
    /// in-memory truth.
    async fn save(&self) {
        let Some(path) = &self.persist_path else { return; };
        let tokens: serde_json::Map<String, serde_json::Value> = self
            .tokens
            .lock()
            .await
            .iter()
            .map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone())))
            .collect();
        let owners: serde_json::Map<String, serde_json::Value> = self
            .owners
            .lock()
            .await
            .iter()
            .map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone())))
            .collect();
        let grants: Vec<serde_json::Value> = self
            .grants
            .lock()
            .await
            .iter()
            .filter(|g| g.expires_at.is_none())
            .map(|g| serde_json::json!({"requester": g.requester, "scope": g.scope, "pane": g.pane}))
            .collect();
        let create_grants: Vec<serde_json::Value> = self
            .create_grants
            .lock()
            .await
            .iter()
            .filter(|g| !g.once && g.expires_at.is_none())
            .map(|g| serde_json::Value::String(g.agent.clone()))
            .collect();
        let cap_grants: serde_json::Map<String, serde_json::Value> = self
            .cap_grants
            .lock()
            .await
            .iter()
            .map(|(agent, caps)| {
                (
                    agent.clone(),
                    serde_json::Value::Array(caps.iter().map(|c| serde_json::Value::String(c.clone())).collect()),
                )
            })
            .collect();
        let doc = serde_json::json!({
            "schema": crate::identity::PERMS_SCHEMA_VERSION,
            "tokens": tokens,
            "owners": owners,
            "grants": grants,
            "create_grants": create_grants,
            "cap_grants": cap_grants,
        });
        if let Err(e) = crate::util::write_json_file_atomic(path, &doc) {
            tracing::warn!("perms persist failed: {e}");
        }
    }

    /// Register a pending request and return it (with a freshly-minted id).
    pub async fn create_request(
        &self,
        requester: &str,
        requester_pane: &str,
        target_pane: &str,
        action: &str,
        purpose: &str,
    ) -> PermRequest {
        let n = self.next_id.fetch_add(1, Ordering::Relaxed);
        let req = PermRequest {
            id: format!("perm-{:x}-{}-{n}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos(), std::process::id()),
            requester: requester.to_string(),
            requester_pane: requester_pane.to_string(),
            target_pane: target_pane.to_string(),
            action: action.to_string(),
            purpose: purpose.to_string(),
            grant_key: if action == "drive" || action.starts_with("message:") {
                self.grant_key_for(requester)
            } else {
                requester.to_string()
            },
        };
        self.pending.lock().await.insert(req.id.clone(), req.clone());
        req
    }

    /// Resolve a pending request. On "allow", records a grant. Returns the
    /// request that was resolved (so the caller can notify the right pane), or
    /// None if the id was unknown.
    pub async fn pending_action_target(&self, requester: &str, action: &str, target: &str) -> Option<PermRequest> {
        self.pending.lock().await.values()
            .find(|r| r.requester == requester && r.action == action && r.target_pane == target).cloned()
    }

    pub async fn pending_request(&self, id: &str) -> Option<PermRequest> {
        self.pending.lock().await.get(id).cloned()
    }

    pub async fn respond(
        &self,
        id: &str,
        allow: bool,
        scope: &str,
        duration_secs: Option<u64>,
    ) -> Option<PermRequest> {
        let req = self.pending.lock().await.remove(id)?;
        let is_create = req.action.starts_with("create");
        let is_cap = req.action.starts_with("cap:");
        let message_recipient = req.action.strip_prefix("message:");
        let is_bind = req.action.starts_with("bind:");
        // A sticky run approval arms that run only; it must never become a drive grant.
        let is_sticky_run = req.action == STICKY_RUN_ACTION;
        // One page, once: an approval must never become a grant of any kind.
        let is_open_browser = req.action == OPEN_BROWSER_ACTION;
        // Denials/grants key: create on the sentinel, cap on its action string,
        // drive on the target pane.
        let key = if is_create {
            CREATE_KEY.to_string()
        } else if is_cap || message_recipient.is_some() || is_bind || is_sticky_run || is_open_browser {
            req.action.clone()
        } else {
            req.target_pane.clone()
        };
        if allow {
            if is_bind || is_sticky_run || is_open_browser {
                // Consumed by its own service (mailbox / sticky engine / browser open). No grant.
            } else if is_cap {
                let cap = req.action.strip_prefix("cap:").unwrap_or("");
                self.grant_cap(&req.requester, cap).await;
            } else if is_create {
                // For create, `scope == "once"` flags a one-shot; else duration
                // (None == always).
                let once = scope == "once";
                self.grant_create(&req.requester, once, duration_secs).await;
            } else {
                // 0 / None == "always" (no expiry).
                let expires_at = duration_secs
                    .filter(|s| *s > 0)
                    .map(|s| Instant::now() + Duration::from_secs(s));
                // Message consent grants only this recipient, never terminal control.
                let scope = if message_recipient.is_some() {
                    "message"
                } else {
                    match scope {
                        "any" => "any",
                        "tab" => "tab",
                        _ => "pane",
                    }
                };
                self.grants.lock().await.push(Grant {
                    requester: req.grant_key.clone(),
                    scope: scope.into(),
                    pane: message_recipient.unwrap_or(&req.target_pane).to_string(),
                    expires_at,
                });
            }
            // A fresh allow clears any prior denial for this pair.
            let mut denials = self.denials.lock().await;
            denials.remove(&(req.grant_key.clone(), key.clone()));
            denials.remove(&(req.requester.clone(), key));
            drop(denials);
            self.save().await;
        } else {
            // Remember the "no" so the caller is told (not silently re-prompted).
            self.denials.lock().await.insert((req.grant_key.clone(), key), Instant::now());
        }
        Some(req)
    }

    /// Record a create-capability grant for `agent`.
    pub async fn grant_create(&self, agent: &str, once: bool, secs: Option<u64>) {
        let expires_at = if once {
            None
        } else {
            secs.filter(|s| *s > 0).map(|s| Instant::now() + Duration::from_secs(s))
        };
        self.create_grants.lock().await.push(CreateGrant {
            agent: agent.to_string(),
            expires_at,
            once,
        });
        self.save().await;
    }

    /// Grant `agent` a named capability ("files", "settings", "web_eval", ...).
    pub async fn grant_cap(&self, agent: &str, cap: &str) {
        if agent.is_empty() || cap.is_empty() {
            return;
        }
        self.cap_grants
            .lock()
            .await
            .entry(agent.to_string())
            .or_default()
            .insert(cap.to_string());
        self.save().await;
    }

    /// Does `agent` hold capability `cap`?
    pub async fn has_cap(&self, agent: &str, cap: &str) -> bool {
        let keys = self.grant_keys(agent);
        let grants = self.cap_grants.lock().await;
        keys.iter().any(|key| grants.get(key).is_some_and(|set| set.contains(cap)))
    }

    /// Is there already a pending capability prompt for this (requester, cap)?
    pub async fn has_pending_cap(&self, requester: &str, cap: &str) -> bool {
        let action = format!("cap:{cap}");
        self.pending
            .lock()
            .await
            .values()
            .any(|r| r.requester == requester && r.action == action)
    }

    /// Does `agent` currently hold a create grant? Prunes expired grants and
    /// consumes a one-shot ("Just once") as a side effect.
    pub async fn has_create(&self, agent: &str) -> bool {
        let keys = self.grant_keys(agent);
        let now = Instant::now();
        let mut grants = self.create_grants.lock().await;
        grants.retain(|g| g.expires_at.map_or(true, |t| t > now));
        if let Some(pos) = keys.iter().find_map(|key| grants.iter().position(|g| &g.agent == key)) {
            let consumed_once = grants[pos].once;
            if consumed_once {
                grants.remove(pos);
                drop(grants);
                self.save().await;
            }
            true
        } else {
            false
        }
    }

    /// Live (scope, pane) grant pairs for `requester`. Lets the bridge resolve
    /// tab-scoped grants (it can map a pane → tab; the store can't).
    pub async fn grants_for(&self, requester: &str) -> Vec<(String, String)> {
        let keys = self.drive_grant_keys(requester);
        let now = Instant::now();
        let mut grants = self.grants.lock().await;
        grants.retain(|g| g.live(now));
        grants
            .iter()
            .filter(|g| keys.contains(&g.requester) && g.scope != "message")
            .map(|g| (g.scope.clone(), g.pane.clone()))
            .collect()
    }

    /// Message grants are recipient-scoped and cannot authorize terminal writes.
    pub async fn has_message_grant(&self, requester: &str, recipient: &str) -> bool {
        let keys = self.drive_grant_keys(requester);
        let now = Instant::now();
        let mut grants = self.grants.lock().await;
        grants.retain(|g| g.live(now));
        grants.iter().any(|g| keys.contains(&g.requester) && g.scope == "message" && g.pane == recipient)
    }

    /// Find one exact pending capability without conflating it with drive access.
    pub async fn pending_action_for(&self, requester: &str, action: &str) -> Option<PermRequest> {
        self.pending.lock().await.values()
            .find(|r| r.requester == requester && r.action == action).cloned()
    }

    /// Is there already a pending prompt for this (requester, pane)? Used to
    /// dedupe so retries don't stack duplicate consent prompts.
    pub async fn has_pending(&self, requester: &str, target_pane: &str) -> bool {
        self.pending
            .lock()
            .await
            .values()
            .any(|r| r.requester == requester && r.target_pane == target_pane && r.action == "drive")
    }

    /// Is there already a pending CREATE prompt for this requester? (Create
    /// requests' target_pane is a varying focus hint, so dedupe by action.)
    pub async fn has_pending_create(&self, requester: &str) -> bool {
        self.pending_create_for(requester).await.is_some()
    }

    /// The pending CREATE request for this requester, if any — used to RE-RAISE
    /// its toast on retry (the renderer's toast collapses after 45s, so a
    /// silent dedupe left the human with nothing to click while the agent
    /// waited forever).
    pub async fn pending_create_for(&self, requester: &str) -> Option<PermRequest> {
        self.pending
            .lock()
            .await
            .values()
            .find(|r| r.requester == requester && r.action.starts_with("create"))
            .cloned()
    }

    /// Did the user recently deny this (requester, pane)? Cooldown-limited
    /// (prunes as it checks) so a denial reports back but doesn't block forever.
    pub async fn recently_denied(&self, requester: &str, target_pane: &str) -> bool {
        const COOLDOWN: Duration = Duration::from_secs(300);
        let now = Instant::now();
        let mut denials = self.denials.lock().await;
        denials.retain(|_, t| now.duration_since(*t) < COOLDOWN);
        std::iter::once(requester.to_string()).chain(self.slot_key(requester))
            .any(|key| denials.contains_key(&(key, target_pane.to_string())))
    }

    /// Clear a denial for a given requester and pane (used for reauth/re-prompt).
    pub async fn clear_denial(&self, requester: &str, target_pane: &str) {
        let mut denials = self.denials.lock().await;
        for key in std::iter::once(requester.to_string()).chain(self.slot_key(requester)) {
            denials.remove(&(key, target_pane.to_string()));
        }
    }

    /// Return the pane's access token, minting (and caching) one on first ask.
    /// Stable for the pane's lifetime so a copied token keeps working.
    pub async fn token_for(&self, pane: &str) -> String {
        // Fast path: already minted.
        if let Some(t) = self.tokens.lock().await.get(pane) {
            return t.clone();
        }
        // Generate WITHOUT holding the lock — random_token may do network I/O
        // (CSPRNG base + best-effort sdrrand mix). 16 bytes = 128-bit token.
        let token = format!("hyp_{}", crate::util::random_token(16).await);
        // Insert, but honour a concurrent mint for the same pane (first wins).
        let out = self.tokens.lock().await.entry(pane.to_string()).or_insert(token).clone();
        self.save().await;
        out
    }

    /// Flip the master enforcement switch.
    pub fn set_enforce(&self, on: bool) {
        self.enforce.store(on, Ordering::Relaxed);
    }
    /// Is drive-gating active?
    pub fn enforced(&self) -> bool {
        self.enforce.load(Ordering::Relaxed)
    }

    /// Record that `owner` created `pane` (so it may drive it freely).
    pub async fn stamp_owner(&self, pane: &str, owner: &str) {
        if pane.is_empty() || owner.is_empty() {
            return;
        }
        self.owners.lock().await.insert(pane.to_string(), owner.to_string());
        self.save().await;
    }
    /// Who owns this pane, if anyone?
    pub async fn owner_of(&self, pane: &str) -> Option<String> {
        self.owners.lock().await.get(pane).cloned()
    }

    /// Register a pane's token, minted + injected into the pane's PTY env by the
    /// Electron main process at spawn. Makes `pane_for_token` resolve an in-pane
    /// agent's Authorization header → this pane, and makes `token_for` / the
    /// "Copy access token" menu return the same token the agent already holds.
    pub async fn set_pane_token(&self, pane: &str, token: &str) {
        if pane.is_empty() || token.is_empty() {
            return;
        }
        {
            let mut tokens = self.tokens.lock().await;
            if let Some((other_pane, _)) = tokens.iter().find(|(p, t)| p.as_str() != pane && t.as_str() == token) {
                tracing::error!(
                    target: "identity",
                    "Refusing duplicate pane token for {pane}: token is already registered to pane {other_pane}"
                );
                return;
            }
            tokens.insert(pane.to_string(), token.to_string());
        }
        self.save().await;
    }

    pub async fn has_pane_token(&self, pane: &str) -> bool {
        self.tokens.lock().await.contains_key(pane)
    }

    /// Reverse lookup: which pane does this token identify? (For #58's header
    /// validation.) None if the token is unknown/revoked.
    pub async fn pane_for_token(&self, token: &str) -> Option<String> {
        self.tokens
            .lock()
            .await
            .iter()
            .find(|(_, t)| t.as_str() == token)
            .map(|(p, _)| p.clone())
    }

    /// Drop everything tied to a pane that just closed: pending prompts aimed
    /// at it (or originating from it), pane-scoped grants for it, and its token.
    /// Returns the dropped prompts so the caller can tell the UI to close them
    /// (a silently dropped prompt left its toast on screen, unanswerable).
    pub async fn cleanup_pane(&self, uid: &str) -> Vec<PermRequest> {
        let dropped: Vec<PermRequest> = {
            let mut pending = self.pending.lock().await;
            let ids: Vec<String> = pending.iter()
                .filter(|(_, r)| r.target_pane == uid || r.requester_pane == uid)
                .map(|(id, _)| id.clone()).collect();
            ids.iter().filter_map(|id| pending.remove(id)).collect()
        };
        self.grants
            .lock()
            .await
            .retain(|g| !(((g.scope == "pane" || g.scope == "tab") && g.pane == uid)
                || (g.scope == "message" && g.pane == format!("pane:{uid}"))
                // A pane's slot ends with it; its uid never returns.
                || g.requester == format!("pane:{uid}")));
        self.slots.write().unwrap().retain(|_, pane| pane != uid);
        self.tokens.lock().await.remove(uid);
        self.owners.lock().await.remove(uid);
        self.denials.lock().await.retain(|(_, p), _| p != uid);
        self.save().await;
        dropped
    }

    /// JSON snapshot for debugging / the test surface.
    pub async fn snapshot(&self) -> serde_json::Value {
        let now = Instant::now();
        let pending: Vec<_> = self
            .pending
            .lock()
            .await
            .values()
            .map(|r| {
                serde_json::json!({
                    "id": r.id,
                    "requester": r.requester,
                    "requesterPane": r.requester_pane,
                    "targetPane": r.target_pane,
                    "purpose": r.purpose,
                })
            })
            .collect();
        let grants: Vec<_> = self
            .grants
            .lock()
            .await
            .iter()
            .map(|g| {
                serde_json::json!({
                    "requester": g.requester,
                    "scope": g.scope,
                    "pane": g.pane,
                    "expiresInSecs": g.expires_at.map(|t| t.saturating_duration_since(now).as_secs()),
                })
            })
            .collect();
        let owners: Vec<_> = self
            .owners
            .lock()
            .await
            .iter()
            .map(|(p, o)| serde_json::json!({ "pane": p, "owner": o }))
            .collect();
        let create_grants: Vec<_> = {
            let now = Instant::now();
            self.create_grants
                .lock()
                .await
                .iter()
                .filter(|g| g.expires_at.map_or(true, |t| t > now))
                .map(|g| {
                    serde_json::json!({
                        "agent": g.agent,
                        "once": g.once,
                        "expiresInSecs": g.expires_at.map(|t| t.saturating_duration_since(now).as_secs()),
                    })
                })
                .collect()
        };
        serde_json::json!({
            "enforce": self.enforced(),
            "pending": pending,
            "grants": grants,
            "owners": owners,
            "createGrants": create_grants,
        })
    }
}

#[cfg(test)]
mod pane_close_tests {
    use super::*;

    #[tokio::test]
    async fn approving_a_sticky_run_grants_no_pane_access() {
        let perms = PermStore::for_tests();
        let req = perms.create_request("agent:latin-flea", "", "pane-target", STICKY_RUN_ACTION, "Send sticky").await;
        assert!(perms.respond(&req.id, true, "any", None).await.is_some());
        let snap = perms.snapshot().await;
        assert!(snap["grants"].as_array().unwrap().is_empty(), "sticky_run must not create a drive grant: {snap}");
    }

    #[tokio::test]
    async fn approving_a_browser_open_grants_nothing_and_a_denial_cools_down() {
        let perms = PermStore::for_tests();
        let req = perms.create_request("agent:latin-flea", "", "browser:example.com", OPEN_BROWSER_ACTION, "").await;
        assert!(perms.respond(&req.id, true, "any", None).await.is_some());
        let snap = perms.snapshot().await;
        assert!(snap["grants"].as_array().unwrap().is_empty(), "open_browser must not create a grant: {snap}");
        assert!(snap["createGrants"].as_array().unwrap().is_empty());
        assert!(!perms.has_cap("agent:latin-flea", OPEN_BROWSER_ACTION).await);
        assert!(!perms.recently_denied("agent:latin-flea", OPEN_BROWSER_ACTION).await);

        let again = perms.create_request("agent:latin-flea", "", "browser:example.com", OPEN_BROWSER_ACTION, "").await;
        assert!(perms.respond(&again.id, false, "pane", None).await.is_some());
        assert!(perms.recently_denied("agent:latin-flea", OPEN_BROWSER_ACTION).await);
        // The "no" is about browser pages only.
        assert!(!perms.recently_denied("agent:latin-flea", "browser:example.com").await);
    }

    #[tokio::test]
    async fn closing_a_pane_returns_and_removes_prompts_aimed_at_or_from_it() {
        let perms = PermStore::for_tests();
        let to_pane = perms.create_request("agent:a", "", "pane-closed", "drive", "").await;
        let from_pane = perms.create_request("pane:pane-closed", "pane-closed", "pane-other", "drive", "").await;
        let unrelated = perms.create_request("agent:b", "", "pane-other", "cap:manage", "").await;
        let mut dropped: Vec<String> = perms.cleanup_pane("pane-closed").await.into_iter().map(|r| r.id).collect();
        dropped.sort();
        let mut expected = vec![to_pane.id.clone(), from_pane.id.clone()];
        expected.sort();
        assert_eq!(dropped, expected);
        assert!(perms.pending_request(&to_pane.id).await.is_none());
        assert!(perms.pending_request(&from_pane.id).await.is_none());
        assert!(perms.pending_request(&unrelated.id).await.is_some());
    }

    #[tokio::test]
    async fn set_pane_token_rejects_duplicate_token_on_second_pane() {
        let perms = PermStore::for_tests();
        perms.set_pane_token("pane-alpha", "hyp_pane_shared").await;
        perms.set_pane_token("pane-beta", "hyp_pane_shared").await;
        assert_eq!(perms.pane_for_token("hyp_pane_shared").await.as_deref(), Some("pane-alpha"));
        assert!(!perms.has_pane_token("pane-beta").await);
    }
}
