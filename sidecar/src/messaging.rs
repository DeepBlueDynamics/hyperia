//! Authenticated mailbox boundary shared by HTTP, MCP and pane notifications.
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::OnceLock;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde::{Deserialize, Serialize};
use crate::{AppState, bridge::Bridge, identity::CallerIdentity};
use crate::msgbus::mailbox::{self, BindingStore, MailboxError, Principal, ProofOfResidency};

pub type ApiError = (StatusCode, Json<serde_json::Value>);

pub struct MailContext {
    pub bindings: BindingStore,
    pub history: mailbox::AgentPaneHistory,
    pub messages: PathBuf,
    pub reads: PathBuf,
}

static MAIL: OnceLock<Result<MailContext, String>> = OnceLock::new();

pub fn context() -> Result<&'static MailContext, ApiError> {
    MAIL.get_or_init(|| {
        let root = crate::fsnav::home_dir().join(".hyperia");
        Ok(MailContext {
            bindings: BindingStore::new(root.join("agent-bindings.json")).map_err(|e| e.to_string())?,
            history: mailbox::AgentPaneHistory::new(root.join("agent-pane-history.json")).map_err(|e| e.to_string())?,
            messages: root.join("logs/messages.jsonl"),
            reads: root.join("logs/message-reads.jsonl"),
        })
    }).as_ref().map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e))
}

pub fn error(status: StatusCode, message: impl ToString) -> ApiError {
    (status, Json(serde_json::json!({"ok": false, "error": message.to_string()})))
}

pub fn mailbox_error(e: MailboxError) -> ApiError {
    let status = match &e {
        MailboxError::Unauthorized => StatusCode::UNAUTHORIZED,
        MailboxError::Forbidden(_) => StatusCode::FORBIDDEN,
        MailboxError::NotFound(_) => StatusCode::NOT_FOUND,
        MailboxError::Conflict(_) => StatusCode::CONFLICT,
        MailboxError::Validation(_) => StatusCode::BAD_REQUEST,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    error(status, e)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MailActor {
    pub principal: Principal,
    pub label: String,
    pub pane: Option<String>,
    /// Authentication label used by the consent ledger, never a user-supplied name.
    pub requester: String,
    /// For a per-session MCP child: its registered parent agent, whose mailbox
    /// (and pane binding) the child also reads. Sends still go out as the child.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<Principal>,
}

impl MailActor {
    /// Mailbox view: own mail, delegated pane mail, and the parent agent's mail.
    pub fn reader(&self) -> mailbox::Reader<'_> {
        mailbox::Reader::new(&self.principal, self.pane.as_deref()).with_parent(self.parent.as_ref())
    }
}

pub async fn actor(bridge: &Bridge, headers: &HeaderMap) -> Result<MailActor, ApiError> {
    let id = bridge.resolve_caller(crate::bearer_token(headers).as_deref()).await;
    actor_from_identity(bridge, &id).await
}

pub async fn actor_from_identity(bridge: &Bridge, id: &CallerIdentity) -> Result<MailActor, ApiError> {
    if id.is_anonymous() { return Err(error(StatusCode::UNAUTHORIZED, "Authentication required for messaging.")); }
    actor_in(bridge, context()?, id).await
}

/// `actor_from_identity` against an explicit mail store (tests use fixtures).
pub(crate) async fn actor_in(bridge: &Bridge, store: &MailContext, id: &CallerIdentity) -> Result<MailActor, ApiError> {
    let requester = id.principal_key();
    match id {
        CallerIdentity::Anonymous => Err(error(StatusCode::UNAUTHORIZED, "Authentication required for messaging.")),
        CallerIdentity::System => Ok(MailActor { principal: Principal::System, label: "Hyperia".into(), pane: None, requester, parent: None }),
        CallerIdentity::Agent { name, .. } => {
            // Resolve before taking the session lock (it locks the agent list).
            let parent = bridge.identity().session_parent(name).await.map(Principal::Agent);
            let (principal, pane) = {
                let sessions = bridge.sessions().await;
                let active = |pane: &str| sessions.contains_key(pane);
                let (principal, own_pane) = store.bindings
                    .mailbox_identity(&Principal::Agent(name.clone()), active).map_err(mailbox_error)?;
                // A child has no binding of its own; it inherits its parent's
                // pane for pane-mailbox delegation while that pane is live.
                let pane = match (own_pane, &parent) {
                    (Some(pane), _) => Some(pane),
                    (None, Some(parent)) => store.bindings.mailbox_identity(parent, active).map_err(mailbox_error)?.1,
                    (None, None) => None,
                };
                (principal, pane)
            };
            // Only a verified, live binding (own or parent's) becomes the consent slot.
            bridge.perms().set_slot(&requester, pane.as_deref());
            Ok(MailActor { principal, label: id.label(), pane, requester, parent })
        }
        CallerIdentity::Pane { pane, .. } => {
            // pane_display_name also locks the session table. Drop this guard
            // before awaiting it so pane-token mailbox calls cannot self-deadlock.
            let (principal, _) = {
                let sessions = bridge.sessions().await;
                store.bindings.mailbox_identity(
                    &Principal::Pane(pane.clone()), |pane| sessions.contains_key(pane),
                ).map_err(mailbox_error)?
            };
            let label = bridge.pane_display_name(pane).await.unwrap_or_else(|| pane.clone());
            Ok(MailActor { principal, label, pane: Some(pane.clone()), requester, parent: None })
        }
    }
}

/// Refresh an agent's consent slot from the verified binding store before a drive
/// check. Non-agents and store failures leave the slot cleared (fail closed).
pub async fn refresh_slot(bridge: &Bridge, id: &CallerIdentity) {
    if !matches!(id, CallerIdentity::Agent { .. }) { return; }
    let pane = match context() {
        Ok(store) => actor_in(bridge, store, id).await.ok().and_then(|actor| actor.pane),
        Err(_) => None,
    };
    bridge.perms().set_slot(&id.principal_key(), pane.as_deref());
}

/// Grant key for a message recipient. An agent with a verified live binding is
/// addressed as its pane, so `agent:X` and `pane:<X's pane>` share one grant.
pub fn recipient_grant_key(recipient: &Principal, bound_pane: Option<&str>) -> String {
    match (recipient, bound_pane) {
        (Principal::Agent(_) | Principal::Pane(_), Some(pane)) => format!("pane:{pane}"),
        _ => recipient.to_key(),
    }
}

/// Pure formatter for ACL / held-input requester display names.
///
/// Leads with the Hyperia pane name when bound (the name the human sees on the
/// pane), and explicitly identifies `nemesis8` or external agents so ACL toasts
/// are never cryptic container/agent IDs.
pub fn format_requester_prompt_name(requester: &str, label: &str, pane_name: Option<&str>) -> String {
    if !requester.starts_with("agent:") {
        return label.to_string();
    }
    let is_n8 = label.starts_with("nemesis8/")
        || label.starts_with("n8-")
        || requester.starts_with("agent:nemesis8/");
    let short = label
        .strip_prefix("nemesis8/")
        .unwrap_or_else(|| label.rsplit('/').next().unwrap_or(label));
    match pane_name.map(str::trim).filter(|s| !s.is_empty()) {
        Some(pane) if is_n8 => format!("{pane} (nemesis8 agent {short})"),
        Some(pane) => format!("{pane} (agent {short})"),
        None if is_n8 => format!("{short} (nemesis8 agent)"),
        None => format!("{label} (external agent)"),
    }
}

/// Prompt name for a requester: leads with its bound Hyperia pane name when
/// attached, and labels nemesis8 / external agents clearly when unbound.
pub async fn requester_prompt_name(bridge: &Bridge, requester: &str, label: &str) -> String {
    let mut slot = bridge.perms().slot_pane(requester);
    if slot.is_none() {
        if let Some(agent_name) = requester.strip_prefix("agent:") {
            let parent = bridge.identity().session_parent(agent_name).await;
            if let Ok(store) = context() {
                let bound = store
                    .bindings
                    .pane_for_agent(agent_name)
                    .or_else(|| parent.as_deref().and_then(|p| store.bindings.pane_for_agent(p)));
                if let Some(pane) = bound {
                    if bridge.sessions().await.contains_key(&pane) {
                        slot = Some(pane);
                    }
                }
            }
        }
    }
    let pane_name = match slot {
        Some(pane) => Some(bridge.pane_display_name(&pane).await.unwrap_or(pane)),
        None => None,
    };
    format_requester_prompt_name(requester, label, pane_name.as_deref())
}

/// Pure formatter for a recipient label shown in approval toasts: when a target
/// pane has a bound agent (e.g. `nemesis8/n8-wily-mole`), clarifies who is
/// inside the pane (`Scientific Wombat 🥦 (nemesis8 agent n8-wily-mole)`).
pub fn format_pane_recipient_label(
    recipient_label: &str,
    target_pane: Option<&str>,
    bound_agent: Option<&str>,
) -> Option<String> {
    let pane_name = Some(recipient_label.trim())
        .filter(|l| !l.is_empty() && target_pane != Some(*l));
    if let Some(agent) = bound_agent.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(format_requester_prompt_name(&format!("agent:{agent}"), agent, pane_name));
    }
    pane_name.map(str::to_string)
}

/// Async recipient prompt label for mail approval toasts: resolves any bound
/// agent on `target_pane` (or direct `Principal::Agent` recipient) so the human
/// sees both the Hyperia pane name and the nemesis8/external agent inside it.
pub async fn recipient_prompt_label(
    bridge: &Bridge,
    recipient: &Principal,
    recipient_label: &str,
    target_pane: Option<&str>,
) -> Option<String> {
    match recipient {
        Principal::Agent(agent) => {
            let pane_name = match target_pane {
                Some(p) => bridge.pane_display_name(p).await,
                None => None,
            };
            Some(format_requester_prompt_name(&format!("agent:{agent}"), agent, pane_name.as_deref()))
        }
        Principal::Pane(pane) => {
            let bound = context().ok().and_then(|s| s.bindings.agent_for_pane(pane));
            let display = match bridge.pane_display_name(pane).await {
                Some(n) if !n.trim().is_empty() => n,
                _ => recipient_label.to_string(),
            };
            format_pane_recipient_label(&display, target_pane.or(Some(pane.as_str())), bound.as_deref())
        }
        Principal::System => Some("Hyperia".into()),
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SendRequest {
    pub window: Option<u32>,
    pub tab: Option<String>,
    pub pane: Option<String>,
    pub to_label: Option<String>,
    #[serde(default)]
    pub subject: String,
    pub body: String,
    pub idempotency_key: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PreparedMessage {
    pub sender: MailActor,
    pub recipient: Principal,
    pub recipient_label: String,
    pub target_pane: Option<String>,
    pub subject: String,
    pub body: String,
    pub idempotency_key: Option<String>,
}

fn normalized_name(s: &str) -> String {
    s.trim().trim_end_matches(|c: char| !c.is_alphanumeric()).to_lowercase()
}

/// Resolve exactly one explicit target. Ambiguous names/prefixes fail closed.
pub async fn resolve_target(bridge: &Bridge, req: &SendRequest) -> Result<String, ApiError> {
    let sessions = bridge.sessions().await;
    let pane_arg = req.pane.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let mut candidates = Vec::new();
    for (uid, session) in sessions.iter() {
        if req.window.is_some_and(|w| w != session.window_id) { continue; }
        if let Some(tab) = &req.tab {
            if session.tab_name != *tab && session.root_tab_uid != *tab { continue; }
        } else if pane_arg.is_none() && !session.tab_active {
            continue;
        }
        if let Some(pane) = pane_arg {
            if uid != pane && !(pane.len() >= 4 && uid.starts_with(pane))
                && normalized_name(&session.shell_name) != normalized_name(pane) {
                continue;
            }
        } else if !session.pane_active {
            continue;
        }
        candidates.push(uid.clone());
    }
    match candidates.len() {
        1 => Ok(candidates.remove(0)),
        0 => Err(error(StatusCode::NOT_FOUND, "No active pane at that address.")),
        _ => Err(error(StatusCode::CONFLICT, "Ambiguous pane address; use its full pane ID.")),
    }
}

pub async fn prepare(bridge: &Bridge, headers: &HeaderMap, req: SendRequest) -> Result<PreparedMessage, ApiError> {
    let sender = actor(bridge, headers).await?;
    if req.body.trim().is_empty() || req.body.chars().count() > mailbox::MAX_BODY_CHARS {
        return Err(error(StatusCode::BAD_REQUEST, "Message body must contain 1–16384 characters."));
    }
    if req.subject.chars().count() > 512 || req.idempotency_key.as_ref().is_some_and(|s| s.is_empty() || s.len() > 128) {
        return Err(error(StatusCode::BAD_REQUEST, "Subject or idempotency key exceeds its limit."));
    }
    let has_pane = req.window.is_some() || req.tab.is_some() || req.pane.is_some();
    if has_pane && req.to_label.is_some() {
        return Err(error(StatusCode::BAD_REQUEST, "Use either a pane address or a registered agent name."));
    }
    let store = context()?;
    let (recipient, recipient_label, target_pane) = if has_pane {
        let pane = resolve_target(bridge, &req).await?;
        // Preserve the explicit address: pane mail belongs to the pane even if
        // its agent binding changes before delivery or before the next read.
        let principal = Principal::Pane(pane.clone());
        let label = bridge.pane_display_name(&pane).await.unwrap_or_else(|| pane.clone());
        (principal, label, Some(pane))
    } else {
        let name = req.to_label.as_deref().map(str::trim).filter(|s| !s.is_empty())
            .ok_or_else(|| error(StatusCode::BAD_REQUEST, "An explicit recipient is required."))?;
        // Parent labels remain parent mailboxes; child aliases resolve to an
        // immutable child principal before storage or permission checks.
        let (name, label) = bridge.identity().mail_address(name).await
            .ok_or_else(|| error(StatusCode::NOT_FOUND, "Unknown registered agent or MCP session address."))?;
        let pane = store.bindings.pane_for_agent(&name);
        let pane = match pane {
            Some(pane) if bridge.sessions().await.contains_key(&pane) => Some(pane),
            _ => None,
        };
        (Principal::Agent(name), label, pane)
    };
    Ok(PreparedMessage {
        sender, recipient, recipient_label, target_pane,
        subject: req.subject.trim().into(), body: req.body, idempotency_key: req.idempotency_key,
    })
}

/// Check whether a target pane can actually read pane-addressed mail: true when
/// the pane is running a recognized agent (`accepts_direct_input`) OR has a
/// verified bound agent in `BindingStore`. Returns `(deliverable, class_summary)`.
pub async fn pane_mail_deliverability(bridge: &Bridge, pane: &str) -> (bool, String) {
    let bound = context()
        .ok()
        .and_then(|store| store.bindings.agent_for_pane(pane));
    let candidate = bridge.classification_for(pane).await;
    match (candidate, bound) {
        (Some(c), Some(agent)) => (true, format!("bound agent:{agent} ({})", c.classification.summary)),
        (Some(c), None) => (c.classification.accepts_direct_input(), c.classification.summary),
        (None, Some(agent)) => (true, format!("bound agent:{agent}")),
        (None, None) => (false, "pane not active".into()),
    }
}

/// Called only after the shared operation executor verifies message authorization.
pub async fn store_approved(bridge: &Bridge, msg: &PreparedMessage) -> Result<String, ApiError> {
    store_approved_in(bridge, context()?, msg).await
}

/// Canonical registered agent name for Hyperia's built-in Ghost agent.
pub const GHOST_AGENT_NAME: &str = "Ghost 👻";

/// Bound registered agent identity for `pane` (e.g. `nemesis8/rune`), if any.
pub fn agent_for_pane(pane: &str) -> Option<String> {
    context().ok().and_then(|s| s.bindings.agent_for_pane(pane))
}

/// Current unread count in built-in Ghost's mailbox (0 if mail store is uninitialized).
pub fn ghost_unread_count() -> usize {
    let Ok(store) = context() else { return 0 };
    ghost_unread_count_in(store)
}

/// Pane-scoped unread count for a specific Ghost pane (`pane_id`).
/// Counts pane-addressed unread mail for `pane_id`, and includes global
/// `Ghost 👻` mail ONLY if `Ghost 👻` is currently bound to `pane_id` (or
/// unbound). Prevents a fresh Ghost pane in a new directory from inheriting
/// stale unread counts owned by another bound Ghost pane.
pub fn ghost_unread_count_for_pane(pane_id: Option<&str>) -> usize {
    let Ok(store) = context() else { return 0 };
    ghost_unread_count_for_pane_in(store, pane_id)
}

pub(crate) fn ghost_unread_count_for_pane_in(store: &MailContext, pane_id: Option<&str>) -> usize {
    let Some(uid) = pane_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return ghost_unread_count_in(store);
    };
    let pane_unread = mailbox::inbox(
        &store.messages,
        &store.reads,
        &Principal::Pane(uid.to_string()),
        None,
        true,
        200,
    )
    .map(|v| v.len())
    .unwrap_or(0);
    let ghost_bound_pane = store.bindings.pane_for_agent(GHOST_AGENT_NAME);
    let include_agent = match ghost_bound_pane.as_deref() {
        Some(bound) => bound == uid,
        None => false,
    };
    if include_agent {
        pane_unread + ghost_unread_count_in(store)
    } else {
        pane_unread
    }
}

pub(crate) fn ghost_unread_count_in(store: &MailContext) -> usize {
    mailbox::inbox(
        &store.messages,
        &store.reads,
        &Principal::Agent(GHOST_AGENT_NAME.into()),
        None,
        true,
        200,
    )
    .map(|v| v.len())
    .unwrap_or(0)
}

/// Push a live `GhostMailbox` event over the Electron WS bridge so Ghost's TUI
/// updates its mailbox count badge immediately and auto-activates on new mail.
pub(crate) async fn notify_ghost_mailbox_in(
    bridge: &Bridge,
    store: &MailContext,
    incoming: Option<(&str, &str, &str)>,
) {
    let bound_pane = store.bindings.pane_for_agent(GHOST_AGENT_NAME);
    notify_ghost_mailbox_for_pane_in(bridge, store, bound_pane.as_deref(), incoming).await;
}

pub(crate) async fn notify_ghost_mailbox_for_pane_in(
    bridge: &Bridge,
    store: &MailContext,
    target_pane: Option<&str>,
    incoming: Option<(&str, &str, &str)>,
) {
    let unread = if target_pane.is_some() {
        ghost_unread_count_for_pane_in(store, target_pane)
    } else {
        ghost_unread_count_in(store)
    };
    let mut event = serde_json::json!({
        "type": "GhostMailbox",
        "unread": unread,
        "incoming": incoming.is_some(),
    });
    if let Some(p) = target_pane.map(str::trim).filter(|s| !s.is_empty()) {
        event["targetPane"] = serde_json::json!(p);
    }
    if let Some((msg_id, from, subject)) = incoming {
        event["messageId"] = serde_json::json!(msg_id);
        event["from"] = serde_json::json!(from);
        event["subject"] = serde_json::json!(subject);
    }
    let _ = bridge.notify(event).await;
}

/// `store_approved` against an explicit mail store (tests use fixtures).
pub(crate) async fn store_approved_in(
    bridge: &Bridge,
    store: &MailContext,
    msg: &PreparedMessage,
) -> Result<String, ApiError> {
    let id = mailbox::send_message(&store.messages, mailbox::SendParams {
        from: &msg.sender.principal, to: &msg.recipient,
        subject: &msg.subject, body: &msg.body,
        to_pane_hint: msg.target_pane.as_deref(), from_pane_hint: msg.sender.pane.as_deref(),
        to_label: Some(&msg.recipient_label), from_label: Some(&msg.sender.label),
        idempotency_key: msg.idempotency_key.as_deref(),
    }).map_err(mailbox_error)?;
    if let Some(pane) = &msg.target_pane {
        if msg.sender.pane.as_ref() != Some(pane) {
            bridge.arm_msg_notify(pane).await;
        }
    }
    if msg.recipient == Principal::Agent(GHOST_AGENT_NAME.into())
        && msg.sender.principal != msg.recipient
    {
        // System delivery receipts (e.g. "Delivery approval outcome") update
        // the unread badge count without auto-waking Ghost into a self-loop.
        let wake_info = if msg.sender.principal == Principal::System {
            None
        } else {
            Some((id.as_str(), msg.sender.label.as_str(), msg.subject.as_str()))
        };
        let bound_pane = msg
            .target_pane
            .clone()
            .or_else(|| store.bindings.pane_for_agent(GHOST_AGENT_NAME));
        notify_ghost_mailbox_for_pane_in(bridge, store, bound_pane.as_deref(), wake_info).await;
    } else if let Principal::Pane(ref uid) = msg.recipient {
        let is_ghost_pane = bridge
            .sessions()
            .await
            .get(uid)
            .map(|s| s.name == "hyperia-ghost")
            .unwrap_or(false);
        if is_ghost_pane && msg.sender.pane.as_deref() != Some(uid.as_str()) {
            let wake_info = if msg.sender.principal == Principal::System {
                None
            } else {
                Some((id.as_str(), msg.sender.label.as_str(), msg.subject.as_str()))
            };
            notify_ghost_mailbox_for_pane_in(bridge, store, Some(uid.as_str()), wake_info).await;
        }
    }
    Ok(id)
}

/// Resolve a canonical requester (`agent:<name>` or `pane:<uid>`) to its active
/// bound pane, if any. Returns `None` cleanly if the mail store is uninitialized
/// or the pane is no longer open.
pub async fn bound_pane_for_requester(bridge: &Bridge, requester: &str) -> Option<String> {
    let store = context().ok()?;
    bound_pane_for_requester_in(bridge, store, requester).await
}

pub(crate) async fn bound_pane_for_requester_in(
    bridge: &Bridge,
    store: &MailContext,
    requester: &str,
) -> Option<String> {
    let sessions = bridge.sessions().await;
    if let Some(uid) = requester.strip_prefix("pane:") {
        return sessions.contains_key(uid).then(|| uid.to_string());
    }
    let name = requester.strip_prefix("agent:")?;
    let parent = bridge.identity().session_parent(name).await;
    let pane = store
        .bindings
        .pane_for_agent(name)
        .or_else(|| parent.as_deref().and_then(|p| store.bindings.pane_for_agent(p)))?;
    sessions.contains_key(&pane).then_some(pane)
}

/// Unread count for a pane's badge. Only registered agents are ever bound
/// (a child's pane_bind binds its parent), so the principal here is never a
/// child and needs no parent view; a child reading its parent's mail writes an
/// `onBehalfOf` receipt, which clears the parent's count too.
/// Unread count for a pane plus its newest unread message (inbox is newest-first).
pub async fn unread_for_pane(bridge: &Bridge, pane: &str) -> Result<(usize, Option<mailbox::MessageEnvelope>), ApiError> {
    let store = context()?;
    let (principal, _) = {
        let sessions = bridge.sessions().await;
        store.bindings.mailbox_identity(
            &Principal::Pane(pane.into()), |pane| sessions.contains_key(pane),
        ).map_err(mailbox_error)?
    };
    let unread = mailbox::inbox(&store.messages, &store.reads, &principal, Some(pane), true, 2000)
        .map_err(mailbox_error)?;
    Ok((unread.len(), unread.into_iter().next()))
}

fn limit(params: &HashMap<String, String>) -> usize {
    params.get("limit").and_then(|s| s.parse().ok()).unwrap_or(100).clamp(1, 2000)
}

pub async fn inbox(
    State(state): State<AppState>, headers: HeaderMap, Query(params): Query<HashMap<String, String>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let who = actor(&state.bridge, &headers).await?;
    let store = context()?;
    let unread = params.get("unread_only").is_some_and(|s| s == "1" || s == "true");
    let results = mailbox::inbox_as(&store.messages, &store.reads, &who.reader(), unread, limit(&params))
        .map_err(mailbox_error)?;
    if let Some(pane) = who.pane.as_deref() {
        state.bridge.clear_msg_notify_delivered(pane).await;
    }
    Ok(Json(serde_json::json!({"ok": true, "me": who.label, "principal": who.principal.to_key(), "pane": who.pane, "parent_mailbox": who.parent.as_ref().map(Principal::to_key), "binding_required": matches!(who.principal, Principal::Agent(_)) && who.pane.is_none(), "binding_hint": if matches!(who.principal, Principal::Agent(_)) && who.pane.is_none() { Some("Call pane_bind with your current pane ID; provide its credential or approve the association. Pane-addressed mail requires this verified binding.") } else { None }, "count": results.len(), "results": results})))
}

pub async fn search(
    State(state): State<AppState>, headers: HeaderMap, Query(params): Query<HashMap<String, String>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let who = actor(&state.bridge, &headers).await?;
    let store = context()?;
    let scope = match params.get("box").map(String::as_str) {
        Some("sent") => mailbox::SearchScope::Sent,
        Some("received") => mailbox::SearchScope::Received,
        _ => mailbox::SearchScope::All,
    };
    let results = mailbox::search_as(&store.messages, &store.reads, &who.reader(),
        scope, params.get("q").map(String::as_str), limit(&params)).map_err(mailbox_error)?;
    Ok(Json(serde_json::json!({"ok": true, "me": who.label, "count": results.len(), "results": results})))
}

#[derive(Deserialize)]
pub struct ReadRequest { pub id: String }

pub async fn read(
    State(state): State<AppState>, headers: HeaderMap, Json(req): Json<ReadRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let who = actor(&state.bridge, &headers).await?;
    let store = context()?;
    let receipt = mailbox::acknowledge_as(&store.reads, &store.messages, &req.id, &who.reader())
        .map_err(mailbox_error)?;
    if who.principal == Principal::Agent(GHOST_AGENT_NAME.into()) {
        notify_ghost_mailbox_in(&state.bridge, store, None).await;
    }
    Ok(Json(serde_json::json!({"ok": true, "receipt": receipt})))
}

#[derive(Deserialize)]
pub struct CheckRequest {
    pub limit: Option<usize>,
    pub ack_ids: Option<Vec<String>>,
}

pub async fn check(
    State(state): State<AppState>, headers: HeaderMap, Json(req): Json<CheckRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let who = actor(&state.bridge, &headers).await?;
    let store = context()?;
    let page = mailbox::check_inbox_as_capped(
        &store.messages,
        &store.reads,
        &who.reader(),
        req.limit.unwrap_or(mailbox::DEFAULT_CHECK_LIMIT).clamp(1, 200),
        mailbox::MAX_CHECK_CHARS,
        req.ack_ids.as_deref(),
    )
    .map_err(mailbox_error)?;
    if let Some(pane) = who.pane.as_deref() {
        state.bridge.clear_msg_notify_delivered(pane).await;
    }
    if who.principal == Principal::Agent(GHOST_AGENT_NAME.into()) {
        notify_ghost_mailbox_in(&state.bridge, store, None).await;
    }
    let mut out = serde_json::json!({
        "ok": true,
        "me": who.label,
        "principal": who.principal.to_key(),
        "pane": who.pane,
        "parent_mailbox": who.parent.as_ref().map(Principal::to_key),
        "binding_required": matches!(who.principal, Principal::Agent(_)) && who.pane.is_none(),
        "binding_hint": if matches!(who.principal, Principal::Agent(_)) && who.pane.is_none() { Some("Call pane_bind with your current pane ID; provide its credential or approve the association. Pane-addressed mail requires this verified binding.") } else { None },
        "count": page.messages.len(),
        "total_unread": page.total_unread,
        "remaining_unread": page.remaining_unread,
        "truncated": page.truncated,
        "results": page.messages
    });
    if page.truncated {
        out["truncation_hint"] = serde_json::json!(format!(
            "Showing newest {} of {} unread messages (capped to protect context). {} older unread message(s) remain unacknowledged — call msg_check again or msg_inbox to browse.",
            page.messages.len(),
            page.total_unread,
            page.remaining_unread
        ));
    }
    Ok(Json(out))
}

pub async fn approve_binding(bridge: &Bridge, req: &crate::perms::PermRequest) -> Result<(), ApiError> {
    approve_binding_in(bridge, context()?, req).await
}

/// `approve_binding` against an explicit mail store (tests use fixtures).
pub(crate) async fn approve_binding_in(bridge: &Bridge, store: &MailContext, req: &crate::perms::PermRequest) -> Result<(), ApiError> {
    let name = req.action.strip_prefix("bind:").ok_or_else(|| error(StatusCode::BAD_REQUEST, "Not a binding request."))?;
    // The requester is the agent itself or, for pane_bind from a per-session
    // MCP child, one of that agent's live children.
    let requester_ok = req.requester == format!("agent:{name}") || match req.requester.strip_prefix("agent:") {
        Some(child) => bridge.identity().session_parent(child).await.as_deref() == Some(name),
        None => false,
    };
    let pane_is_active = bridge.sessions().await.contains_key(&req.target_pane);
    if !requester_ok || !pane_is_active
        || !bridge.identity().list().await.iter().any(|agent| agent.name == name) {
        return Err(error(StatusCode::CONFLICT, "Binding target or requester changed; submit a new binding request."));
    }
    let _ = record_binding_displacements(bridge, store, name, &req.target_pane).await;
    store.bindings.verify_and_bind(name, &req.target_pane, ProofOfResidency::System, |_, _| false)
        .map_err(mailbox_error)?;
    let _ = reclaim_on_bind(bridge, store, name, &req.target_pane, true).await;
    bridge.arm_msg_notify(&req.target_pane).await;
    Ok(())
}

/// Outcome of automatic reconnect continuity when an agent binds to a new pane.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReclaimOutcome {
    pub reclaimed_pane_name: Option<String>,
    pub reclaimed_mail_count: usize,
}

/// Called right before `unbind_pane(uid)` on `SessionExit`: if a registered
/// agent was bound to the closing pane, remember its friendly pane name (for
/// #330 reclaim on reconnect) and park the closed pane UUID if it still has
/// unread pane-addressed mail (for bug-log #6).
pub(crate) fn park_closed_pane_in(store: &MailContext, uid: &str, pane_name: &str) {
    let Some(agent) = store.bindings.agent_for_pane(uid) else {
        return;
    };
    let unread_count = mailbox::inbox(
        &store.messages,
        &store.reads,
        &Principal::Pane(uid.to_string()),
        None,
        true,
        200,
    )
    .map(|v| v.len())
    .unwrap_or(0);
    if let Err(e) = store.history.park_closed_pane(&agent, uid, pane_name, unread_count > 0) {
        tracing::warn!("Failed to park closed pane {uid} for agent:{agent}: {e}");
    } else if unread_count > 0 {
        tracing::info!(
            target: "identity",
            "Parked {unread_count} unread pane message(s) from closed pane {uid} ({pane_name}) for agent:{agent}"
        );
    }
}

/// Reconnect continuity on `pane_bind` / binding approval / pane registration:
/// 1) Reclaim the agent's previous Hyperia pane codename onto `new_pane` (#330)
///    when `reclaim_name` is true and no other live pane currently holds it.
/// 2) Migrate any unread mail left parked on the agent's closed pane(s) into
///    `agent`'s canonical mailbox (bug-log #6), idempotently.
pub(crate) async fn reclaim_on_bind(
    bridge: &Bridge,
    store: &MailContext,
    agent: &str,
    new_pane: &str,
    reclaim_name: bool,
) -> ReclaimOutcome {
    let mut outcome = ReclaimOutcome::default();
    let memory = store.history.get(agent);

    // 1. Reclaim the agent's previous friendly pane codename if free.
    let mut effective_pane_name = bridge.pane_display_name(new_pane).await.unwrap_or_default();
    if reclaim_name {
        if let Some(ref mem) = memory {
            let old_name = mem.last_pane_name.trim();
            if !old_name.is_empty()
                && mem.last_pane_uid != new_pane
                && normalized_name(old_name) != normalized_name(&effective_pane_name)
            {
                let taken_elsewhere = {
                    let sessions = bridge.sessions().await;
                    let wanted = normalized_name(old_name);
                    sessions.iter().any(|(uid, info)| {
                        uid != new_pane && normalized_name(&info.shell_name) == wanted
                    })
                };
                if !taken_elsewhere {
                    if let Some(info) = bridge.sessions().await.get_mut(new_pane) {
                        info.shell_name = old_name.to_string();
                    }
                    crate::bridge::update_pane_name_cache(new_pane, old_name);
                    let _ = bridge
                        .notify(serde_json::json!({
                            "type": "RenamePane",
                            "uid": new_pane,
                            "name": old_name,
                            "preserveManual": true,
                        }))
                        .await;
                    effective_pane_name = old_name.to_string();
                    outcome.reclaimed_pane_name = Some(old_name.to_string());
                }
            }
        }
    }

    // 2. Migrate any unread pane-addressed mail parked on this agent's closed panes.
    if let Some(ref mem) = memory {
        let target_principal = Principal::Agent(agent.to_string());
        for old_uid in &mem.parked_pane_uids {
            if old_uid == new_pane {
                continue;
            }
            match mailbox::reclaim_pane_mail(
                &store.messages,
                &store.reads,
                old_uid,
                &target_principal,
                new_pane,
                agent,
            ) {
                Ok(n) => {
                    outcome.reclaimed_mail_count += n;
                    let _ = store.history.clear_parked_pane(agent, old_uid);
                }
                Err(e) => {
                    tracing::warn!("Failed to reclaim parked mail from {old_uid} for agent:{agent}: {e}");
                }
            }
        }
    }

    // Always record the active pane so the next disconnect remembers it.
    let _ = store.history.record_pane(agent, new_pane, &effective_pane_name);

    if outcome.reclaimed_pane_name.is_some() || outcome.reclaimed_mail_count > 0 {
        tracing::info!(
            target: "identity",
            "Reconnect continuity for agent:{agent} on pane {new_pane}: reclaimed_name={:?}, reclaimed_mail={}",
            outcome.reclaimed_pane_name,
            outcome.reclaimed_mail_count
        );
        crate::audit::record(serde_json::json!({
            "ts": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0),
            "identity": format!("agent:{agent}"),
            "kind": "agent",
            "path": "/api/pane/bind-agent",
            "event": "reconnect_reclaimed",
            "pane": new_pane,
            "reclaimed_pane_name": outcome.reclaimed_pane_name,
            "reclaimed_mail_count": outcome.reclaimed_mail_count,
            "status": 200,
        }));
    }

    outcome
}

/// Inspect active bindings that will be displaced when `agent` binds to `pane`,
/// log + audit any live displacement so crossed identities are never silent.
async fn record_binding_displacements(
    bridge: &Bridge,
    store: &MailContext,
    agent: &str,
    pane: &str,
) -> Vec<serde_json::Value> {
    let sessions = bridge.sessions().await;
    let mut displaced = Vec::new();
    if let Some(prev_agent) = store.bindings.agent_for_pane(pane) {
        if prev_agent != agent {
            displaced.push(serde_json::json!({"agent": prev_agent, "pane": pane, "reason": "pane_rebound"}));
        }
    }
    if let Some(prev_pane) = store.bindings.pane_for_agent(agent) {
        if prev_pane != pane && sessions.contains_key(&prev_pane) {
            displaced.push(serde_json::json!({"agent": agent, "pane": prev_pane, "reason": "agent_moved_pane"}));
        }
    }
    if !displaced.is_empty() {
        tracing::warn!(
            target: "identity",
            "Binding agent:{agent} to pane {pane} displaced active binding(s): {:?}",
            displaced
        );
        crate::audit::record(serde_json::json!({
            "ts": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0),
            "identity": format!("agent:{agent}"),
            "kind": "agent",
            "path": "/api/pane/bind-agent",
            "event": "binding_replaced",
            "new_pane": pane,
            "replaced": displaced,
            "status": 200,
        }));
    }
    displaced
}

#[derive(Deserialize)]
pub struct BindRequest {
    pub pane: String,
    pub agent: Option<String>,
    pub pane_token: Option<String>,
    /// Default true: reclaim this agent's previous Hyperia pane codename onto
    /// the newly bound pane when that name is not already held by another pane.
    #[serde(default)]
    pub reclaim_name: Option<bool>,
}

pub async fn bind(
    State(state): State<AppState>, headers: HeaderMap, Json(req): Json<BindRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let caller = state.bridge.resolve_caller(crate::bearer_token(&headers).as_deref()).await;
    if caller.is_anonymous() { return Err(error(StatusCode::UNAUTHORIZED, "Authentication required.")); }
    bind_in(&state.bridge, context()?, &caller, req).await
}

/// Which registered agent a bind from `caller` targets, and the child session
/// it came from. A per-session MCP child (`mcp-session/…`) is not a registered
/// agent and has no binding of its own: pane_bind from it binds its PARENT,
/// under the same residency and active-pane checks.
async fn bind_target(bridge: &Bridge, caller: &CallerIdentity, requested: Option<&str>) -> Result<(String, Option<String>), ApiError> {
    let forbidden = || error(StatusCode::FORBIDDEN, "Only the agent itself or Hyperia can establish this binding.");
    match caller {
        CallerIdentity::System => Ok((requested.ok_or_else(|| error(StatusCode::BAD_REQUEST, "Agent is required."))?.to_owned(), None)),
        CallerIdentity::Agent { name, .. } => match bridge.identity().session_parent(name).await {
            Some(parent) if requested.is_none_or(|s| s == name || s == parent) => Ok((parent, Some(name.clone()))),
            None if requested.is_none_or(|s| s == name) => Ok((name.clone(), None)),
            _ => Err(forbidden()),
        },
        CallerIdentity::Anonymous => Err(error(StatusCode::UNAUTHORIZED, "Authentication required.")),
        CallerIdentity::Pane { .. } => Err(forbidden()),
    }
}

/// `bind` against an explicit mail store (tests use fixtures).
pub(crate) async fn bind_in(
    bridge: &Bridge, store: &MailContext, caller: &CallerIdentity, req: BindRequest,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (agent, session) = bind_target(bridge, caller, req.agent.as_deref()).await?;
    let name = agent.as_str();
    let pane_is_active = bridge.sessions().await.contains_key(&req.pane);
    if !pane_is_active
        || !bridge.identity().list().await.iter().any(|a| a.name == name) {
        return Err(error(StatusCode::NOT_FOUND, "Active pane and registered agent are required."));
    }
    let token = req.pane_token.as_deref().unwrap_or("");
    let verified = !token.is_empty() && bridge.perms().pane_for_token(token).await.as_deref() == Some(&req.pane);
    if !caller.is_system() && !verified {
        if req.pane_token.is_some() {
            return Err(error(StatusCode::FORBIDDEN, "The pane credential is invalid."));
        }
        if store.bindings.pane_for_agent(name).as_deref() == Some(&req.pane) {
            return Ok(Json(serde_json::json!({"ok": true, "agent": name, "session": session, "pane": req.pane, "state": "bound"})));
        }
        let action = format!("bind:{name}");
        let requester_key = caller.principal_key();
        if bridge.perms().recently_denied(&requester_key, &action).await {
            return Err(error(StatusCode::FORBIDDEN, "Mailbox binding was denied."));
        }
        let pending = match bridge.perms().pending_action_for(&requester_key, &action).await {
            Some(pending) if pending.target_pane == req.pane => pending,
            Some(_) => return Err(error(StatusCode::CONFLICT, "Another binding request is pending for this identity.")),
            None => {
                let pending = bridge.perms().create_request(&requester_key, "", &req.pane, &action,
                    "Associate this authenticated agent's inbox with the addressed pane so it can receive pane mail and radio calls.").await;
                let requester_name = requester_prompt_name(bridge, &requester_key, name).await;
                bridge.notify(serde_json::json!({
                    "type": "PermissionRequest", "id": pending.id, "requester": pending.requester,
                    "requesterName": requester_name, "requesterPane": "", "targetPane": req.pane,
                    "action": action, "purpose": pending.purpose,
                })).await.map_err(|e| error(StatusCode::SERVICE_UNAVAILABLE, e))?;
                pending
            }
        };
        return Ok(Json(serde_json::json!({"ok": true, "agent": name, "session": session, "state": "awaiting_approval", "request_id": pending.id,
            "message": "Mailbox binding is awaiting approval — the prompt is already visible in Hyperia. Approval applies the binding automatically and notifies you if you are running in Hyperia; no need to ask the user unless you verify the prompt was unseen or expired."})));
    }
    let displaced = record_binding_displacements(bridge, store, name, &req.pane).await;
    let proof = if caller.is_system() { ProofOfResidency::System } else { ProofOfResidency::PaneToken(token) };
    let binding = store.bindings.verify_and_bind(name, &req.pane, proof, |_, _| verified).map_err(mailbox_error)?;
    let reclaim = reclaim_on_bind(bridge, store, name, &req.pane, req.reclaim_name.unwrap_or(true)).await;
    bridge.arm_msg_notify(&req.pane).await;
    let mut out = serde_json::json!({"ok": true, "agent": name, "session": session, "binding": binding});
    if !displaced.is_empty() {
        out["replaced_binding"] = serde_json::Value::Array(displaced);
    }
    if let Some(reclaimed_name) = reclaim.reclaimed_pane_name {
        out["reclaimed_pane_name"] = serde_json::Value::String(reclaimed_name);
    }
    if reclaim.reclaimed_mail_count > 0 {
        out["reclaimed_mail_count"] = serde_json::json!(reclaim.reclaimed_mail_count);
    }
    Ok(Json(out))
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::SessionInfo;
    use crate::screen::ScreenBuffer;
    use std::time::Duration;

    #[tokio::test]
    async fn pane_token_actor_completes_without_relocking_sessions() {
        let bridge = Bridge::new();
        let pane = "messaging-pane-token-deadlock-regression";
        bridge.sessions().await.insert(pane.into(), SessionInfo {
            out_meter: Default::default(),
            name: "shell".into(),
            shell_name: "Mailbox regression".into(),
            tab_name: "test".into(),
            description: String::new(),
            rows: 24,
            cols: 80,
            pid: 1,
            root_tab_uid: "messaging-test-tab".into(),
            window_id: 1,
            split_label: "a".into(),
            tab_order: 0,
            tab_active: true,
            pane_active: true,
            screen: ScreenBuffer::new(24, 80, 1000),
            bsp_x: 0.0,
            bsp_y: 0.0,
            bsp_w: 100.0,
            bsp_h: 100.0,
            cwd: String::new(),
            last_user_activity: None,
            last_output_at: None,
            title: String::new(),
            shell_state: "idle".into(),
            shell_app: None,
            shell_last_exit: None,
            shell_has_integration: false,
        });
        let token = bridge.perms().token_for(pane).await;
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        );

        // Exercise the real pane-token resolution used by check/inbox/send,
        // then actor_from_identity's pane branch and its display-name lookup.
        let who = tokio::time::timeout(Duration::from_secs(2), actor(&bridge, &headers))
            .await.expect("pane-token mailbox actor deadlocked")
            .expect("pane-token caller should be authorized");
        assert_eq!(who.principal, Principal::Pane(pane.into()));
        assert_eq!(who.pane.as_deref(), Some(pane));
        assert_eq!(who.label, "Mailbox regression");
        assert_eq!(who.requester, format!("pane:{pane}"));

        // A successful call must also leave the shared session table usable.
        drop(tokio::time::timeout(Duration::from_secs(2), bridge.sessions())
            .await.expect("mailbox actor retained the session lock"));
    }

    #[test]
    fn format_requester_prompt_name_labels_nemesis8_and_bound_panes() {
        assert_eq!(
            format_requester_prompt_name("agent:nemesis8/n8-merry-eel", "nemesis8/n8-merry-eel", None),
            "n8-merry-eel (nemesis8 agent)"
        );
        assert_eq!(
            format_requester_prompt_name("agent:nemesis8/n8-merry-eel", "nemesis8/n8-merry-eel", Some("Joint Angelfish")),
            "Joint Angelfish (nemesis8 agent n8-merry-eel)"
        );
        assert_eq!(
            format_requester_prompt_name("agent:hertz-radio", "hertz-radio", None),
            "hertz-radio (external agent)"
        );
        assert_eq!(
            format_requester_prompt_name("agent:host-claude", "host-claude", Some("Eldest Dog")),
            "Eldest Dog (agent host-claude)"
        );
        // Non-agent callers (pane tokens, System) pass through unchanged.
        assert_eq!(
            format_requester_prompt_name("pane:abc", "Joint Angelfish", None),
            "Joint Angelfish"
        );
        assert_eq!(
            format_pane_recipient_label("Scientific Wombat 🥦", Some("3356b515"), Some("nemesis8/n8-wily-mole")),
            Some("Scientific Wombat 🥦 (nemesis8 agent n8-wily-mole)".into())
        );
        assert_eq!(
            format_pane_recipient_label("Plain Shell", Some("abc"), None),
            Some("Plain Shell".into())
        );
        assert_eq!(format_pane_recipient_label("abc", Some("abc"), None), None);
    }
}
