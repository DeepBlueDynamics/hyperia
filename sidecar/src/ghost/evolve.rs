//! Phase 5 — Directory-Scoped Evolving Toolbox (`Hyperia-Evolve` + Saved Workspace Apps).
//!
//! Every saved directory accumulates its own revision-pinned toolbox across sessions
//! without retraining the model, keyed strictly on `(owner_id, host_id, workspace_id)`:
//!
//! 1. **Evolved Rust Compute Functions (`fn_<name>`):**
//!    Pure, deterministic UTF-8/JSON transforms compiled & executed inside a private,
//!    isolated `evolve-mcp` stdio JSON-RPC worker (zero host fs, network, or credentials).
//!    Host owns durable publication, regression replay, expected-base conflict checks,
//!    revision pinning (`@vN`), rollback, and cross-project pinned import (`Share with…`).
//!
//! 2. **Saved Workspace Apps with Declarative Manifests:**
//!    Reusable TUI/WebPane apps (`tui_inline | tui_float | tui_pane | web_pane | web_split | sticky`)
//!    with `default_position` and named read-only broker `requires: [...]` feeds so Ghost
//!    can author/evolve them when online and Ollaya can zero-arg route + hydrate them offline.
//!
//! 3. **Exportable Scoped Project MCP Server Descriptor:**
//!    Generates a version-pinned MCP server descriptor for Nemesis8 containers working in
//!    that directory so sibling agents reuse approved `fn_*` tools without host secrets.
//!
//! Discovery uses Hyperia's in-tree Lume BM25 engine (zero permission authority).

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use futures::future::BoxFuture;
use lume::bm25::{Bm25Index, Bm25Params, SearchVariant, Section};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

use super::ollaya::AppCatalogEntry;
use super::store::normalize_workspace_key;
use super::types::ToolDef;

pub const GLOBAL_WORKSPACE_KEY: &str = "global";
const MAX_REVISION_HISTORY: usize = 5;

fn now_ts() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Host-owned scope key: `(owner_id, host_id, workspace_id)`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ToolboxScope {
    pub owner_id: String,
    pub host_id: String,
    pub workspace_id: String,
}

impl ToolboxScope {
    pub fn for_workspace(workspace_path: &str) -> Self {
        let owner_id = std::env::var("USER")
            .or_else(|_| std::env::var("USERNAME"))
            .unwrap_or_else(|_| "local".into());
        let host_id = std::env::var("COMPUTERNAME")
            .or_else(|_| std::env::var("HOSTNAME"))
            .unwrap_or_else(|_| "localhost".into());
        let trimmed = workspace_path.trim();
        let workspace_id = if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(GLOBAL_WORKSPACE_KEY) {
            GLOBAL_WORKSPACE_KEY.to_string()
        } else {
            // Canonicalize on host when path exists (resolves symlinks & Windows junctions).
            let resolved = std::fs::canonicalize(trimmed)
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|_| trimmed.to_string());
            normalize_workspace_key(&resolved)
        };
        Self { owner_id, host_id, workspace_id }
    }

    pub fn global() -> Self {
        Self::for_workspace(GLOBAL_WORKSPACE_KEY)
    }

    pub fn file_slug(&self) -> String {
        if self.workspace_id == GLOBAL_WORKSPACE_KEY {
            return "global".into();
        }
        let mut h = DefaultHasher::new();
        self.owner_id.hash(&mut h);
        self.host_id.hash(&mut h);
        self.workspace_id.hash(&mut h);
        format!("ws-{:016x}", h.finish())
    }
}

/// Synthetic regression test case stored with an evolved Rust function.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegressionCase {
    pub input: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_exact: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_contains: Option<String>,
}

/// Historical revision kept for clean rollback on bad edits.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FnRevisionSnapshot {
    pub rev: u64,
    pub description: String,
    pub source: String,
    pub cases: Vec<RegressionCase>,
    pub saved_ts: u64,
}

/// Approved directory-scoped evolved Rust function (`fn_<name>`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvolvedFn {
    pub name: String,
    pub description: String,
    pub source: String,
    pub approved_rev: u64,
    #[serde(default)]
    pub cases: Vec<RegressionCase>,
    #[serde(default)]
    pub provenance: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub created_ts: u64,
    pub updated_ts: u64,
    #[serde(default)]
    pub previous_revisions: Vec<FnRevisionSnapshot>,
}

/// Saved workspace app with declarative surface & Ollaya offline hydration manifest.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedApp {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub examples: Vec<String>,
    /// `"tui_inline" | "tui_float" | "tui_pane" | "web_pane" | "web_split" | "sticky"`
    #[serde(default = "default_app_kind")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_position: Option<String>,
    #[serde(default)]
    pub srcdoc: String,
    #[serde(default)]
    pub lines: Vec<String>,
    #[serde(default)]
    pub exposes: Vec<String>,
    #[serde(default)]
    pub permits: Vec<String>,
    #[serde(default)]
    pub agent_readable: bool,
    /// Named read-only host broker feeds hydrated automatically when launched.
    #[serde(default)]
    pub requires: Vec<String>,
    pub approved_rev: u64,
    #[serde(default)]
    pub provenance: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub created_ts: u64,
    pub updated_ts: u64,
}

impl SavedApp {
    pub fn to_ollaya_entry(&self) -> AppCatalogEntry {
        AppCatalogEntry {
            id: self.id.clone(),
            name: self.name.clone(),
            description: self.description.clone(),
            examples: self.examples.clone(),
            surface: self.kind.clone(),
            requires: self.requires.clone(),
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_app_kind() -> String {
    "web_pane".into()
}

/// Normalize an app surface/kind into the refactored Phase 3/5 vocabulary.
/// HTML apps NEVER default to top-stacked inline over chat.
pub fn normalize_app_kind(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
        "tui_inline" | "inline_tui" | "chat_tui" => "tui_inline".into(),
        "tui_float" | "float_tui" | "floating_tui" => "tui_float".into(),
        "tui_pane" | "standalone_tui" => "tui_pane".into(),
        "web_split" | "split" => "web_split".into(),
        "sticky" | "float" | "floating" => "sticky".into(),
        _ => "web_pane".into(),
    }
}

/// Validate and normalize an evolved function name: must start with `fn_` and contain
/// only lowercase ASCII letters, digits, and underscores (3..=64 chars).
pub fn normalize_fn_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    let with_prefix = if trimmed.starts_with("fn_") {
        trimmed
    } else {
        format!("fn_{trimmed}")
    };
    if with_prefix.len() < 4 || with_prefix.len() > 64 {
        return Err("Function name must be 4..=64 characters (including 'fn_' prefix).".into());
    }
    if !with_prefix
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    {
        return Err("Function name may only contain lowercase letters, digits, and '_'.".into());
    }
    Ok(with_prefix)
}

/// Validate and normalize a saved app id slug.
pub fn normalize_app_id(raw: &str) -> Result<String, String> {
    let mut slug = String::new();
    for ch in raw.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            slug.push(ch);
        } else if ch.is_whitespace() && !slug.ends_with('_') {
            slug.push('_');
        }
    }
    let slug = slug.trim_matches(['_', '-']).to_string();
    if slug.is_empty() || slug.len() > 64 {
        return Err("App id must be 1..=64 alphanumeric/'_'/'-' characters.".into());
    }
    Ok(slug)
}

/// On-disk catalog for one workspace (or `"global"`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorkspaceCatalog {
    pub workspace_id: String,
    #[serde(default)]
    pub owner_id: String,
    #[serde(default)]
    pub host_id: String,
    #[serde(default)]
    pub generation: u64,
    #[serde(default)]
    pub functions: HashMap<String, EvolvedFn>,
    #[serde(default)]
    pub apps: HashMap<String, SavedApp>,
}

/// Concise summary returned on `change_directory` or `toolbox_ls`.
#[derive(Debug, Clone, Serialize)]
pub struct ToolboxSummary {
    pub workspace_id: String,
    pub generation: u64,
    pub functions: Vec<FnSummary>,
    pub apps: Vec<AppSummary>,
    pub global_functions: Vec<FnSummary>,
    pub global_apps: Vec<AppSummary>,
    pub evolve_worker_available: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct FnSummary {
    pub name: String,
    pub rev: u64,
    pub description: String,
    pub cases: usize,
    pub enabled: bool,
    pub scope: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AppSummary {
    pub id: String,
    pub name: String,
    pub rev: u64,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_position: Option<String>,
    pub description: String,
    pub requires: Vec<String>,
    pub enabled: bool,
    pub scope: String,
}

/// Ranked discovery hit returned by `ToolboxStore::search` (Lume BM25).
#[derive(Debug, Clone, Serialize)]
pub struct SearchHit {
    pub kind: String,
    pub id: String,
    pub name: String,
    pub rev: u64,
    pub scope: String,
    pub description: String,
    pub score: f64,
}

/// Draft parameters for creating or updating an evolved directory Rust function.
#[derive(Debug, Clone, Deserialize)]
pub struct PublishFnRequest {
    pub name: String,
    #[serde(default)]
    pub base_rev: u64,
    pub description: String,
    pub source: String,
    #[serde(default)]
    pub cases: Vec<RegressionCase>,
    #[serde(default)]
    pub provenance: String,
}

/// Draft parameters for saving/updating a workspace app manifest.
#[derive(Debug, Clone, Deserialize)]
pub struct SaveAppRequest {
    #[serde(default)]
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub examples: Vec<String>,
    #[serde(default = "default_app_kind")]
    pub kind: String,
    #[serde(default)]
    pub default_position: Option<String>,
    #[serde(default)]
    pub srcdoc: String,
    #[serde(default)]
    pub lines: Vec<String>,
    #[serde(default)]
    pub exposes: Vec<String>,
    #[serde(default)]
    pub permits: Vec<String>,
    #[serde(default)]
    pub agent_readable: bool,
    #[serde(default)]
    pub requires: Vec<String>,
    #[serde(default)]
    pub provenance: String,
}

/// Result of a compile/test/invoke operation against an isolated worker.
#[derive(Debug, Clone, Serialize)]
pub struct WorkerExecResult {
    pub ok: bool,
    pub output: String,
    pub worker_rev: Option<u64>,
}

/// Pluggable isolated runner for `fn_*` compilation, test replay, and execution.
/// Production uses [`StdioEvolveRunner`] (spawning private `evolve-mcp` stdio
/// workers with stripped env & bounded timeouts); unit tests inject deterministic
/// mock runners to verify every publication/isolation/regression invariant.
pub trait EvolveRunner: Send + Sync {
    fn is_available(&self) -> bool;

    fn compile_and_test<'a>(
        &'a self,
        scope: &'a ToolboxScope,
        name: &'a str,
        description: &'a str,
        source: &'a str,
        cases: &'a [RegressionCase],
    ) -> BoxFuture<'a, Result<WorkerExecResult, String>>;

    fn invoke<'a>(
        &'a self,
        scope: &'a ToolboxScope,
        f: &'a EvolvedFn,
        input: &'a str,
    ) -> BoxFuture<'a, Result<String, String>>;

    fn remove<'a>(
        &'a self,
        scope: &'a ToolboxScope,
        name: &'a str,
    ) -> BoxFuture<'a, Result<(), String>>;
}
/// Locate the `evolve-mcp` binary from `HYPERIA_EVOLVE_MCP_BIN` or PATH.
pub fn locate_evolve_mcp() -> Option<PathBuf> {
    if let Ok(raw) = std::env::var("HYPERIA_EVOLVE_MCP_BIN") {
        let p = PathBuf::from(raw.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    let exe_name = if cfg!(windows) { "evolve-mcp.exe" } else { "evolve-mcp" };
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let cand = dir.join(exe_name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

struct LiveStdioWorker {
    _child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
    loaded_revs: HashMap<String, u64>,
}

impl LiveStdioWorker {
    async fn spawn(bin: &Path, scratch_dir: &Path) -> Result<Self, String> {
        let _ = std::fs::create_dir_all(scratch_dir);
        let mut cmd = Command::new(bin);
        // Strip inherited host secrets/tokens — isolated compute worker only.
        cmd.env_clear();
        for keep in ["PATH", "HOME", "USERPROFILE", "TEMP", "TMP", "SYSTEMROOT", "RUSTUP_HOME", "CARGO_HOME"] {
            if let Ok(v) = std::env::var(keep) {
                cmd.env(keep, v);
            }
        }
        cmd.env("EVOLVE_DATA_DIR", scratch_dir);
        cmd.current_dir(scratch_dir);
        cmd.stdin(std::process::Stdio::piped());
        cmd.stdout(std::process::Stdio::piped());
        cmd.stderr(std::process::Stdio::null());
        cmd.kill_on_drop(true);

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to spawn evolve-mcp worker: {e}"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "evolve-mcp missing stdin".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "evolve-mcp missing stdout".to_string())?;

        let mut worker = Self {
            _child: child,
            stdin,
            stdout: BufReader::new(stdout),
            next_id: 1,
            loaded_revs: HashMap::new(),
        };
        // MCP JSON-RPC initialize handshake (bounded 5s startup).
        let _ = worker
            .rpc(
                "initialize",
                json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": {},
                    "clientInfo": { "name": "hyperia-sidecar", "version": env!("CARGO_PKG_VERSION") }
                }),
                Duration::from_secs(5),
            )
            .await?;
        let notif = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }))
        .unwrap_or_default();
        let _ = worker.stdin.write_all(format!("{notif}\n").as_bytes()).await;
        let _ = worker.stdin.flush().await;
        Ok(worker)
    }

    async fn rpc(&mut self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let line = serde_json::to_string(&req).map_err(|e| e.to_string())?;
        self.stdin
            .write_all(format!("{line}\n").as_bytes())
            .await
            .map_err(|e| format!("worker stdin write failed: {e}"))?;
        self.stdin
            .flush()
            .await
            .map_err(|e| format!("worker stdin flush failed: {e}"))?;

        let read_fut = async {
            let mut buf = String::new();
            loop {
                buf.clear();
                let n = self
                    .stdout
                    .read_line(&mut buf)
                    .await
                    .map_err(|e| format!("worker stdout read failed: {e}"))?;
                if n == 0 {
                    return Err("evolve-mcp worker exited unexpectedly".into());
                }
                let trimmed = buf.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                if v.get("id").and_then(|x| x.as_u64()) != Some(id) {
                    continue;
                }
                if let Some(err) = v.get("error") {
                    return Err(format!("worker RPC error: {err}"));
                }
                return Ok(v.get("result").cloned().unwrap_or(Value::Null));
            }
        };
        tokio::time::timeout(timeout, read_fut)
            .await
            .map_err(|_| format!("evolve-mcp worker timed out after {}s", timeout.as_secs()))?
    }

    async fn call_tool(&mut self, name: &str, arguments: Value, timeout: Duration) -> Result<String, String> {
        let res = self
            .rpc(
                "tools/call",
                json!({ "name": name, "arguments": arguments }),
                timeout,
            )
            .await?;
        let is_err = res["isError"].as_bool().unwrap_or(false);
        let text = res["content"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|c| c["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_else(|| res.to_string());
        if is_err {
            Err(text)
        } else {
            Ok(text)
        }
    }
}

/// Pooled stdio runner: one isolated `evolve-mcp` worker per workspace scope.
pub struct StdioEvolveRunner {
    scratch_root: PathBuf,
    workers: tokio::sync::Mutex<HashMap<String, LiveStdioWorker>>,
}

impl StdioEvolveRunner {
    pub fn new(scratch_root: PathBuf) -> Self {
        Self {
            scratch_root,
            workers: tokio::sync::Mutex::new(HashMap::new()),
        }
    }

    async fn ensure_worker<'a>(
        pool: &'a mut HashMap<String, LiveStdioWorker>,
        scratch_root: &Path,
        scope: &ToolboxScope,
    ) -> Result<(String, &'a mut LiveStdioWorker), String> {
        let bin = locate_evolve_mcp().ok_or_else(|| {
            "evolve-mcp worker binary not found (install evolve-mcp on PATH or set HYPERIA_EVOLVE_MCP_BIN)"
                .to_string()
        })?;
        let key = scope.file_slug();
        if !pool.contains_key(&key) {
            let dir = scratch_root.join(&key);
            let worker = LiveStdioWorker::spawn(&bin, &dir).await?;
            pool.insert(key.clone(), worker);
        }
        let w = pool.get_mut(&key).unwrap();
        Ok((key, w))
    }
}

impl EvolveRunner for StdioEvolveRunner {
    fn is_available(&self) -> bool {
        locate_evolve_mcp().is_some()
    }

    fn compile_and_test<'a>(
        &'a self,
        scope: &'a ToolboxScope,
        name: &'a str,
        description: &'a str,
        source: &'a str,
        cases: &'a [RegressionCase],
    ) -> BoxFuture<'a, Result<WorkerExecResult, String>> {
        Box::pin(async move {
            let short_name = name.strip_prefix("fn_").unwrap_or(name).to_string();
            let worker_cases: Vec<Value> = cases
                .iter()
                .map(|c| {
                    let mut m = serde_json::Map::new();
                    m.insert("input".into(), json!(c.input));
                    if let Some(ex) = &c.expected_exact {
                        m.insert("expected".into(), json!(ex));
                    } else if let Some(sub) = &c.expected_contains {
                        m.insert("contains".into(), json!(sub));
                    }
                    Value::Object(m)
                })
                .collect();
            let mut pool = self.workers.lock().await;
            let (key, w) = Self::ensure_worker(&mut pool, &self.scratch_root, scope).await?;
            let res = async {
                let out = w
                    .call_tool(
                        "evolve_tool",
                        json!({
                            "name": short_name,
                            "base": 0,
                            "description": description,
                            "body": source,
                            "cases": worker_cases,
                        }),
                        Duration::from_secs(30),
                    )
                    .await?;
                let _ = w.rpc("tools/list", json!({}), Duration::from_secs(5)).await?;
                Ok(WorkerExecResult { ok: true, output: out, worker_rev: None })
            }
            .await;
            if res.is_err() {
                pool.remove(&key);
            }
            res
        })
    }

    fn invoke<'a>(
        &'a self,
        scope: &'a ToolboxScope,
        f: &'a EvolvedFn,
        input: &'a str,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            let fn_name = f.name.clone();
            let short_name = f.name.strip_prefix("fn_").unwrap_or(&f.name).to_string();
            let desc = f.description.clone();
            let src = f.source.clone();
            let rev = f.approved_rev;
            let input_owned = input.to_string();
            let mut pool = self.workers.lock().await;
            let (key, w) = Self::ensure_worker(&mut pool, &self.scratch_root, scope).await?;
            let res = async {
                if w.loaded_revs.get(&fn_name).copied() != Some(rev) {
                    let _ = w
                        .call_tool(
                            "evolve_tool",
                            json!({
                                "name": short_name,
                                "base": 0,
                                "description": desc,
                                "body": src,
                                "cases": [],
                            }),
                            Duration::from_secs(30),
                        )
                        .await?;
                    let _ = w.rpc("tools/list", json!({}), Duration::from_secs(5)).await?;
                    w.loaded_revs.insert(fn_name.clone(), rev);
                }
                w.call_tool(&fn_name, json!({ "input": input_owned }), Duration::from_secs(15))
                    .await
            }
            .await;
            if res.is_err() {
                pool.remove(&key);
            }
            res
        })
    }

    fn remove<'a>(
        &'a self,
        scope: &'a ToolboxScope,
        name: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let short_name = name.strip_prefix("fn_").unwrap_or(name).to_string();
            let fn_name = name.to_string();
            if !self.is_available() {
                return Ok(());
            }
            let mut pool = self.workers.lock().await;
            if let Ok((key, w)) = Self::ensure_worker(&mut pool, &self.scratch_root, scope).await {
                let res = async {
                    let _ = w
                        .call_tool("evolve_remove", json!({ "name": short_name }), Duration::from_secs(10))
                        .await;
                    let _ = w.rpc("tools/list", json!({}), Duration::from_secs(5)).await;
                    w.loaded_revs.remove(&fn_name);
                    Ok::<(), String>(())
                }
                .await;
                if res.is_err() {
                    pool.remove(&key);
                }
            }
            Ok(())
        })
    }
}

/// Host-owned directory-scoped toolbox store + isolated Evolve runner.
#[derive(Clone)]
pub struct ToolboxStore {
    root: PathBuf,
    cache: Arc<Mutex<HashMap<String, WorkspaceCatalog>>>,
    runner: Arc<dyn EvolveRunner>,
}

impl ToolboxStore {
    pub fn open_default() -> Self {
        let root = crate::fsnav::home_dir()
            .join(".hyperia")
            .join("ghost")
            .join("toolbox");
        Self::open_at(root)
    }

    pub fn open_at(root: PathBuf) -> Self {
        let scratch = root.join("worker_scratch");
        Self::with_runner(root, Arc::new(StdioEvolveRunner::new(scratch)))
    }

    pub fn with_runner(root: PathBuf, runner: Arc<dyn EvolveRunner>) -> Self {
        let _ = std::fs::create_dir_all(root.join("workspaces"));
        Self {
            root,
            cache: Arc::new(Mutex::new(HashMap::new())),
            runner,
        }
    }

    pub fn evolve_worker_available(&self) -> bool {
        self.runner.is_available()
    }

    fn catalog_path(&self, scope: &ToolboxScope) -> PathBuf {
        let slug = scope.file_slug();
        if slug == "global" {
            self.root.join("global.json")
        } else {
            self.root.join("workspaces").join(format!("{slug}.json"))
        }
    }

    /// Always reads fresh from disk if not cached (or reloads if needed), ensuring
    /// cross-session persistence across process restarts.
    pub fn load_catalog(&self, scope: &ToolboxScope) -> WorkspaceCatalog {
        let slug = scope.file_slug();
        if let Some(cat) = self.cache.lock().unwrap().get(&slug).cloned() {
            return cat;
        }
        let path = self.catalog_path(scope);
        let cat = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<WorkspaceCatalog>(&s).ok())
            .unwrap_or_else(|| WorkspaceCatalog {
                workspace_id: scope.workspace_id.clone(),
                owner_id: scope.owner_id.clone(),
                host_id: scope.host_id.clone(),
                generation: 0,
                functions: HashMap::new(),
                apps: HashMap::new(),
            });
        self.cache.lock().unwrap().insert(slug, cat.clone());
        cat
    }

    /// Invalidate cached snapshot for `scope` (forces reload from disk on next read).
    pub fn invalidate(&self, scope: &ToolboxScope) {
        self.cache.lock().unwrap().remove(&scope.file_slug());
    }

    fn save_catalog(&self, scope: &ToolboxScope, cat: &WorkspaceCatalog) -> Result<(), String> {
        let path = self.catalog_path(scope);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("mkdir failed: {e}"))?;
        }
        let tmp = path.with_extension("json.tmp");
        let bytes = serde_json::to_vec_pretty(cat).map_err(|e| format!("serialize failed: {e}"))?;
        std::fs::write(&tmp, &bytes).map_err(|e| format!("write tmp failed: {e}"))?;
        std::fs::rename(&tmp, &path).map_err(|e| format!("atomic rename failed: {e}"))?;
        self.cache.lock().unwrap().insert(scope.file_slug(), cat.clone());
        Ok(())
    }

    /// Current catalog generation for `workspace_path` (detects sibling tab changes).
    pub fn generation(&self, workspace_path: &str) -> u64 {
        let scope = ToolboxScope::for_workspace(workspace_path);
        self.load_catalog(&scope).generation
    }

    /// Summarize approved directory + global functions & apps (used on `change_directory` & `toolbox_ls`).
    pub fn summary(&self, workspace_path: &str) -> ToolboxSummary {
        let ws_scope = ToolboxScope::for_workspace(workspace_path);
        let ws_cat = self.load_catalog(&ws_scope);
        let global_cat = if ws_scope.workspace_id == GLOBAL_WORKSPACE_KEY {
            WorkspaceCatalog::default()
        } else {
            self.load_catalog(&ToolboxScope::global())
        };

        let to_fn_summaries = |cat: &WorkspaceCatalog, scope_label: &str| -> Vec<FnSummary> {
            let mut list: Vec<FnSummary> = cat
                .functions
                .values()
                .map(|f| FnSummary {
                    name: f.name.clone(),
                    rev: f.approved_rev,
                    description: f.description.clone(),
                    cases: f.cases.len(),
                    enabled: f.enabled,
                    scope: scope_label.into(),
                })
                .collect();
            list.sort_by(|a, b| a.name.cmp(&b.name));
            list
        };
        let to_app_summaries = |cat: &WorkspaceCatalog, scope_label: &str| -> Vec<AppSummary> {
            let mut list: Vec<AppSummary> = cat
                .apps
                .values()
                .map(|a| AppSummary {
                    id: a.id.clone(),
                    name: a.name.clone(),
                    rev: a.approved_rev,
                    kind: a.kind.clone(),
                    default_position: a.default_position.clone(),
                    description: a.description.clone(),
                    requires: a.requires.clone(),
                    enabled: a.enabled,
                    scope: scope_label.into(),
                })
                .collect();
            list.sort_by(|a, b| a.id.cmp(&b.id));
            list
        };

        ToolboxSummary {
            workspace_id: ws_scope.workspace_id,
            generation: ws_cat.generation,
            functions: to_fn_summaries(&ws_cat, "workspace"),
            apps: to_app_summaries(&ws_cat, "workspace"),
            global_functions: to_fn_summaries(&global_cat, "global"),
            global_apps: to_app_summaries(&global_cat, "global"),
            evolve_worker_available: self.evolve_worker_available(),
        }
    }

    /// Build `ToolDef` schemas for all enabled `fn_*` tools visible to `workspace_path`
    /// (workspace functions take precedence over global functions of the same name).
    pub fn tool_defs_for_workspace(&self, workspace_path: &str) -> Vec<ToolDef> {
        let ws_scope = ToolboxScope::for_workspace(workspace_path);
        let ws_cat = self.load_catalog(&ws_scope);
        let mut combined: HashMap<String, (&EvolvedFn, &str)> = HashMap::new();
        let global_cat = if ws_scope.workspace_id != GLOBAL_WORKSPACE_KEY {
            Some(self.load_catalog(&ToolboxScope::global()))
        } else {
            None
        };
        if let Some(ref gc) = global_cat {
            for (k, f) in &gc.functions {
                if f.enabled {
                    combined.insert(k.clone(), (f, "global"));
                }
            }
        }
        for (k, f) in &ws_cat.functions {
            if f.enabled {
                combined.insert(k.clone(), (f, "workspace"));
            }
        }
        let mut defs: Vec<ToolDef> = combined
            .into_values()
            .map(|(f, scope_lbl)| ToolDef {
                name: f.name.clone(),
                description: format!(
                    "[{} evolved fn @v{}] {}",
                    scope_lbl, f.approved_rev, f.description
                ),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "input": { "type": "string", "description": "UTF-8 input payload for this pure transform function." },
                        "expected_rev": { "type": "integer", "description": format!("Optional revision pin (current approved rev: {}). Stale revisions are rejected.", f.approved_rev) }
                    },
                    "required": ["input"]
                }),
            })
            .collect();
        defs.sort_by(|a, b| a.name.cmp(&b.name));
        defs
    }

    /// Publish (create `base_rev == 0`) or update (`base_rev == current.approved_rev`)
    /// a directory-scoped Rust function. Replays all saved regression cases alongside
    /// new cases in the isolated worker; a failed build/test preserves the previous
    /// approved revision untouched.
    pub async fn publish_fn(
        &self,
        workspace_path: &str,
        req: PublishFnRequest,
    ) -> Result<(EvolvedFn, u64), String> {
        let name = normalize_fn_name(&req.name)?;
        let desc = req.description.trim().to_string();
        if desc.is_empty() {
            return Err("Function description is required.".into());
        }
        if req.source.trim().is_empty() {
            return Err("Function Rust source body is required.".into());
        }
        let scope = ToolboxScope::for_workspace(workspace_path);
        let mut cat = self.load_catalog(&scope);

        // Enforce expected-base concurrency guard BEFORE compiling.
        let existing = cat.functions.get(&name).cloned();
        let (next_rev, merged_cases) = match &existing {
            None => {
                if req.base_rev != 0 {
                    return Err(format!(
                        "Stale base_rev {}: function '{}' does not exist yet (use base_rev=0 to create).",
                        req.base_rev, name
                    ));
                }
                (1u64, req.cases.clone())
            }
            Some(prev) => {
                if req.base_rev != prev.approved_rev {
                    return Err(format!(
                        "Stale base_rev {} for '{}': current approved_rev is {}. Inspect and retry against rev {}.",
                        req.base_rev, name, prev.approved_rev, prev.approved_rev
                    ));
                }
                // Replay ALL previously saved regression cases + any new ones.
                let mut all_cases = prev.cases.clone();
                for nc in &req.cases {
                    if !all_cases.contains(nc) {
                        all_cases.push(nc.clone());
                    }
                }
                (prev.approved_rev + 1, all_cases)
            }
        };

        // Compile & verify all regression cases inside the isolated worker first.
        let exec = self
            .runner
            .compile_and_test(&scope, &name, &desc, &req.source, &merged_cases)
            .await?;
        if !exec.ok {
            return Err(format!(
                "Worker build/tests failed for '{}'; previous revision preserved: {}",
                name, exec.output
            ));
        }

        // Re-check expected base at commit time against fresh disk state.
        self.invalidate(&scope);
        cat = self.load_catalog(&scope);
        let commit_rev = cat.functions.get(&name).map(|f| f.approved_rev).unwrap_or(0);
        if commit_rev != req.base_rev {
            return Err(format!(
                "Concurrent edit detected for '{}': expected base_rev {} but catalog is now at rev {}.",
                name, req.base_rev, commit_rev
            ));
        }

        let ts = now_ts();
        let mut prev_history = existing
            .as_ref()
            .map(|e| e.previous_revisions.clone())
            .unwrap_or_default();
        if let Some(prev) = existing {
            prev_history.push(FnRevisionSnapshot {
                rev: prev.approved_rev,
                description: prev.description,
                source: prev.source,
                cases: prev.cases,
                saved_ts: prev.updated_ts,
            });
            if prev_history.len() > MAX_REVISION_HISTORY {
                let drop_n = prev_history.len() - MAX_REVISION_HISTORY;
                prev_history.drain(0..drop_n);
            }
        }

        let entry = EvolvedFn {
            name: name.clone(),
            description: desc,
            source: req.source,
            approved_rev: next_rev,
            cases: merged_cases,
            provenance: if req.provenance.trim().is_empty() {
                "ghost".into()
            } else {
                req.provenance.trim().to_string()
            },
            enabled: true,
            created_ts: cat
                .functions
                .get(&name)
                .map(|f| f.created_ts)
                .unwrap_or(ts),
            updated_ts: ts,
            previous_revisions: prev_history,
        };
        cat.functions.insert(name, entry.clone());
        cat.generation += 1;
        let gen = cat.generation;
        self.save_catalog(&scope, &cat)?;
        Ok((entry, gen))
    }

    /// Invoke an approved `fn_*` tool with optional revision pin (`expected_rev`).
    /// Rejects stale revisions instead of silently executing changed code.
    pub async fn invoke_fn(
        &self,
        workspace_path: &str,
        raw_name: &str,
        input: &str,
        expected_rev: Option<u64>,
    ) -> Result<(String, u64, String), String> {
        let name = normalize_fn_name(raw_name)?;
        let ws_scope = ToolboxScope::for_workspace(workspace_path);
        let ws_cat = self.load_catalog(&ws_scope);
        let (target_scope, func, scope_lbl) = if let Some(f) = ws_cat.functions.get(&name) {
            (ws_scope, f.clone(), "workspace")
        } else if ws_scope.workspace_id != GLOBAL_WORKSPACE_KEY {
            let g_scope = ToolboxScope::global();
            let g_cat = self.load_catalog(&g_scope);
            match g_cat.functions.get(&name) {
                Some(f) => (g_scope, f.clone(), "global"),
                None => {
                    return Err(format!(
                        "Unknown evolved function '{}' in workspace '{}'.",
                        name, ws_scope.workspace_id
                    ));
                }
            }
        } else {
            return Err(format!("Unknown evolved function '{}'.", name));
        };

        if !func.enabled {
            return Err(format!("Evolved function '{}' is disabled.", name));
        }
        if let Some(pin) = expected_rev {
            if pin != func.approved_rev {
                return Err(format!(
                    "Stale revision pin for '{}': requested @v{} but approved revision is @v{}.",
                    name, pin, func.approved_rev
                ));
            }
        }
        let out = self.runner.invoke(&target_scope, &func, input).await?;
        Ok((out, func.approved_rev, scope_lbl.to_string()))
    }

    /// Roll back an evolved function to its immediately previous saved revision.
    pub async fn rollback_fn(
        &self,
        workspace_path: &str,
        raw_name: &str,
    ) -> Result<(EvolvedFn, u64), String> {
        let name = normalize_fn_name(raw_name)?;
        let scope = ToolboxScope::for_workspace(workspace_path);
        let mut cat = self.load_catalog(&scope);
        let current = cat
            .functions
            .get(&name)
            .cloned()
            .ok_or_else(|| format!("Function '{}' not found in workspace.", name))?;
        let mut prev_hist = current.previous_revisions.clone();
        let snap = prev_hist
            .pop()
            .ok_or_else(|| format!("Function '{}' has no earlier revision to roll back to.", name))?;

        let exec = self
            .runner
            .compile_and_test(&scope, &name, &snap.description, &snap.source, &snap.cases)
            .await?;
        if !exec.ok {
            return Err(format!("Rollback rebuild failed for '{}': {}", name, exec.output));
        }

        let restored = EvolvedFn {
            name: name.clone(),
            description: snap.description,
            source: snap.source,
            approved_rev: current.approved_rev + 1,
            cases: snap.cases,
            provenance: format!("rollback:v{}", snap.rev),
            enabled: true,
            created_ts: current.created_ts,
            updated_ts: now_ts(),
            previous_revisions: prev_hist,
        };
        cat.functions.insert(name, restored.clone());
        cat.generation += 1;
        let gen = cat.generation;
        self.save_catalog(&scope, &cat)?;
        Ok((restored, gen))
    }

    /// Remove an evolved function from `workspace_path` and bump catalog generation
    /// so sibling tabs invalidate immediately.
    pub async fn delete_fn(&self, workspace_path: &str, raw_name: &str) -> Result<u64, String> {
        let name = normalize_fn_name(raw_name)?;
        let scope = ToolboxScope::for_workspace(workspace_path);
        let mut cat = self.load_catalog(&scope);
        if cat.functions.remove(&name).is_none() {
            return Err(format!("Function '{}' not found in workspace.", name));
        }
        let _ = self.runner.remove(&scope, &name).await;
        cat.generation += 1;
        let gen = cat.generation;
        self.save_catalog(&scope, &cat)?;
        Ok(gen)
    }

    /// Save or update a declarative workspace app manifest.
    pub fn save_app(
        &self,
        workspace_path: &str,
        req: SaveAppRequest,
    ) -> Result<(SavedApp, u64), String> {
        let name = req.name.trim().to_string();
        if name.is_empty() {
            return Err("App name is required.".into());
        }
        let id = if req.id.trim().is_empty() {
            normalize_app_id(&name)?
        } else {
            normalize_app_id(&req.id)?
        };
        let kind = normalize_app_kind(&req.kind);
        if matches!(kind.as_str(), "web_pane" | "web_split" | "sticky") && req.srcdoc.trim().is_empty() {
            return Err(format!("App kind '{}' requires non-empty 'srcdoc'.", kind));
        }
        if matches!(kind.as_str(), "tui_inline" | "tui_float" | "tui_pane")
            && req.lines.is_empty()
            && req.srcdoc.trim().is_empty()
        {
            return Err(format!("TUI app kind '{}' requires non-empty 'lines'.", kind));
        }

        let scope = ToolboxScope::for_workspace(workspace_path);
        let mut cat = self.load_catalog(&scope);
        let ts = now_ts();
        let prev = cat.apps.get(&id);
        let next_rev = prev.map(|a| a.approved_rev + 1).unwrap_or(1);
        let app = SavedApp {
            id: id.clone(),
            name,
            description: req.description.trim().to_string(),
            examples: req.examples,
            kind,
            default_position: req.default_position.filter(|s| !s.trim().is_empty()),
            srcdoc: req.srcdoc,
            lines: req.lines,
            exposes: req.exposes,
            permits: req.permits,
            agent_readable: req.agent_readable,
            requires: req.requires,
            approved_rev: next_rev,
            provenance: if req.provenance.trim().is_empty() {
                "ghost".into()
            } else {
                req.provenance
            },
            enabled: true,
            created_ts: prev.map(|a| a.created_ts).unwrap_or(ts),
            updated_ts: ts,
        };
        cat.apps.insert(id, app.clone());
        cat.generation += 1;
        let gen = cat.generation;
        self.save_catalog(&scope, &cat)?;
        Ok((app, gen))
    }

    pub fn delete_app(&self, workspace_path: &str, app_id: &str) -> Result<u64, String> {
        let id = normalize_app_id(app_id)?;
        let scope = ToolboxScope::for_workspace(workspace_path);
        let mut cat = self.load_catalog(&scope);
        if cat.apps.remove(&id).is_none() {
            return Err(format!("Saved app '{}' not found in this workspace.", id));
        }
        cat.generation += 1;
        let gen = cat.generation;
        self.save_catalog(&scope, &cat)?;
        Ok(gen)
    }

    pub fn get_app(&self, workspace_path: &str, app_id: &str) -> Option<(SavedApp, &'static str)> {
        let id = normalize_app_id(app_id).ok()?;
        let scope = ToolboxScope::for_workspace(workspace_path);
        let ws_cat = self.load_catalog(&scope);
        if let Some(a) = ws_cat.apps.get(&id).filter(|a| a.enabled) {
            return Some((a.clone(), "workspace"));
        }
        let gl_cat = self.load_catalog(&ToolboxScope::global());
        if let Some(a) = gl_cat.apps.get(&id).filter(|a| a.enabled) {
            return Some((a.clone(), "global"));
        }
        None
    }

    pub fn ollaya_catalog(&self, workspace_path: &str) -> Vec<AppCatalogEntry> {
        let scope = ToolboxScope::for_workspace(workspace_path);
        let ws_cat = self.load_catalog(&scope);
        let gl_cat = self.load_catalog(&ToolboxScope::global());
        let mut by_id: HashMap<String, AppCatalogEntry> = HashMap::new();
        for a in gl_cat.apps.values() {
            if a.enabled {
                by_id.insert(a.id.clone(), a.to_ollaya_entry());
            }
        }
        for a in ws_cat.apps.values() {
            if a.enabled {
                by_id.insert(a.id.clone(), a.to_ollaya_entry());
            }
        }
        let mut list: Vec<AppCatalogEntry> = by_id.into_values().collect();
        list.sort_by(|a, b| a.id.cmp(&b.id));
        list
    }

    /// Share / promote a pinned copy of an evolved function or saved app from
    /// `source_workspace` into `target_workspace` (or `"global"`). Rebuilds the
    /// function in the target scope so copies stay completely independent.
    pub async fn share_item(
        &self,
        source_workspace: &str,
        target_workspace: &str,
        kind: &str,
        name_or_id: &str,
    ) -> Result<Value, String> {
        let src_scope = ToolboxScope::for_workspace(source_workspace);
        let src_cat = self.load_catalog(&src_scope);
        match kind.trim().to_ascii_lowercase().as_str() {
            "rust_fn" | "fn" | "function" => {
                let fn_name = normalize_fn_name(name_or_id)?;
                let orig = src_cat
                    .functions
                    .get(&fn_name)
                    .cloned()
                    .ok_or_else(|| format!("Function '{}' not found in source workspace.", fn_name))?;
                let tgt_scope = ToolboxScope::for_workspace(target_workspace);
                let tgt_cat = self.load_catalog(&tgt_scope);
                let base_rev = tgt_cat
                    .functions
                    .get(&fn_name)
                    .map(|f| f.approved_rev)
                    .unwrap_or(0);
                let (imported, gen) = self
                    .publish_fn(
                        target_workspace,
                        PublishFnRequest {
                            name: orig.name.clone(),
                            base_rev,
                            description: orig.description.clone(),
                            source: orig.source.clone(),
                            cases: orig.cases.clone(),
                            provenance: format!(
                                "imported:{}@v{}",
                                src_scope.workspace_id, orig.approved_rev
                            ),
                        },
                    )
                    .await?;
                Ok(json!({
                    "ok": true,
                    "kind": "rust_fn",
                    "name": imported.name,
                    "target_workspace": tgt_scope.workspace_id,
                    "approved_rev": imported.approved_rev,
                    "generation": gen,
                    "source_preview": imported.source,
                    "cases": imported.cases,
                }))
            }
            "app" => {
                let app_id = normalize_app_id(name_or_id)?;
                let orig = src_cat
                    .apps
                    .get(&app_id)
                    .cloned()
                    .ok_or_else(|| format!("Saved app '{}' not found in source workspace.", app_id))?;
                let (imported, gen) = self.save_app(
                    target_workspace,
                    SaveAppRequest {
                        id: orig.id.clone(),
                        name: orig.name.clone(),
                        description: orig.description.clone(),
                        examples: orig.examples.clone(),
                        kind: orig.kind.clone(),
                        default_position: orig.default_position.clone(),
                        srcdoc: orig.srcdoc.clone(),
                        lines: orig.lines.clone(),
                        exposes: orig.exposes.clone(),
                        permits: orig.permits.clone(),
                        agent_readable: orig.agent_readable,
                        requires: orig.requires.clone(),
                        provenance: format!(
                            "imported:{}@v{}",
                            src_scope.workspace_id, orig.approved_rev
                        ),
                    },
                )?;
                Ok(json!({
                    "ok": true,
                    "kind": "app",
                    "id": imported.id,
                    "target_workspace": ToolboxScope::for_workspace(target_workspace).workspace_id,
                    "approved_rev": imported.approved_rev,
                    "generation": gen,
                }))
            }
            other => Err(format!("Unsupported share kind '{other}' (expected 'rust_fn' or 'app').")),
        }
    }

    /// Search approved workspace + global functions & apps via in-tree Lume BM25
    /// (discovery only — zero permission authority).
    pub fn search(&self, workspace_path: &str, query: &str, limit: usize) -> Vec<SearchHit> {
        let q = query.trim();
        let summary = self.summary(workspace_path);
        struct Candidate {
            kind: String,
            id: String,
            name: String,
            rev: u64,
            scope: String,
            description: String,
            corpus: String,
        }
        let mut cands = Vec::new();
        for f in summary.functions.into_iter().chain(summary.global_functions) {
            if !f.enabled {
                continue;
            }
            let corpus = format!("{} {} rust function transform", f.name, f.description);
            cands.push(Candidate {
                kind: "rust_fn".into(),
                id: f.name.clone(),
                name: f.name,
                rev: f.rev,
                scope: f.scope,
                description: f.description,
                corpus,
            });
        }
        for a in summary.apps.into_iter().chain(summary.global_apps) {
            if !a.enabled {
                continue;
            }
            let corpus = format!(
                "{} {} {} {} {}",
                a.id,
                a.name,
                a.description,
                a.kind,
                a.requires.join(" ")
            );
            cands.push(Candidate {
                kind: "app".into(),
                id: a.id,
                name: a.name,
                rev: a.rev,
                scope: a.scope,
                description: a.description,
                corpus,
            });
        }
        if cands.is_empty() {
            return Vec::new();
        }
        if q.is_empty() {
            return cands
                .into_iter()
                .take(limit.max(1))
                .map(|c| SearchHit {
                    kind: c.kind,
                    id: c.id,
                    name: c.name,
                    rev: c.rev,
                    scope: c.scope,
                    description: c.description,
                    score: 1.0,
                })
                .collect();
        }

        let sections: Vec<Section> = cands
            .iter()
            .enumerate()
            .map(|(i, c)| Section {
                title: c.name.clone(),
                body: c.corpus.clone(),
                line_number: i,
                filename: None,
            })
            .collect();
        let idx = Bm25Index::build(sections, None);
        let results = idx.search(q, SearchVariant::Plus, &Bm25Params::default(), None);
        let mut hits: Vec<SearchHit> = results
            .into_iter()
            .take(limit.max(1))
            .filter_map(|h| {
                cands.get(h.section_index).map(|c| SearchHit {
                    kind: c.kind.clone(),
                    id: c.id.clone(),
                    name: c.name.clone(),
                    rev: c.rev,
                    scope: c.scope.clone(),
                    description: c.description.clone(),
                    score: h.score,
                })
            })
            .collect();
        // Substring fallback if BM25 tokenization missed a partial snake_case identifier.
        if hits.is_empty() {
            let ql = q.to_ascii_lowercase();
            for c in cands {
                if c.name.to_ascii_lowercase().contains(&ql)
                    || c.id.to_ascii_lowercase().contains(&ql)
                    || c.description.to_ascii_lowercase().contains(&ql)
                {
                    hits.push(SearchHit {
                        kind: c.kind,
                        id: c.id,
                        name: c.name,
                        rev: c.rev,
                        scope: c.scope,
                        description: c.description,
                        score: 0.5,
                    });
                }
            }
            hits.truncate(limit.max(1));
        }
        hits
    }

    /// Generate a scoped, version-pinned Project MCP Server descriptor for Nemesis8
    /// containers working in `workspace_path` (zero host secrets embedded).
    pub fn export_project_mcp(&self, workspace_path: &str, sidecar_port: u16) -> Value {
        let scope = ToolboxScope::for_workspace(workspace_path);
        let cat = self.load_catalog(&scope);
        let mut tools: Vec<Value> = cat
            .functions
            .values()
            .filter(|f| f.enabled)
            .map(|f| {
                json!({
                    "name": f.name,
                    "approved_rev": f.approved_rev,
                    "description": f.description,
                    "invoke_endpoint": format!("http://127.0.0.1:{sidecar_port}/api/toolbox/invoke"),
                    "input_schema": {
                        "type": "object",
                        "properties": {
                            "input": { "type": "string" }
                        },
                        "required": ["input"]
                    }
                })
            })
            .collect();
        tools.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));

        let slug = scope.file_slug();
        let server_name = format!("hyperia-project-{slug}");
        let export_dir = self.root.join("exports");
        let _ = std::fs::create_dir_all(&export_dir);
        let manifest_path = export_dir.join(format!("{server_name}.mcp.json"));

        let descriptor = json!({
            "schema": "hyperia.project_mcp.v1",
            "server_name": server_name,
            "workspace_id": scope.workspace_id,
            "generation": cat.generation,
            "transport": "http-broker",
            "broker_url": format!("http://127.0.0.1:{sidecar_port}/api/toolbox/invoke"),
            "requires_hyperia_bearer": true,
            "host_secrets_embedded": false,
            "tools": tools,
            "nemesis8_hint": format!(
                "Mount via Nemesis8 gateway for workspace '{}': register '{}' pointing at Hyperia's scoped toolbox broker with a per-instance token.",
                scope.workspace_id, server_name
            )
        });
        let _ = std::fs::write(
            &manifest_path,
            serde_json::to_vec_pretty(&descriptor).unwrap_or_default(),
        );
        json!({
            "ok": true,
            "manifest_path": manifest_path.to_string_lossy(),
            "descriptor": descriptor,
        })
    }
}

// ---------------------------------------------------------------------------
// Axum HTTP handlers for `/api/toolbox/*`
// ---------------------------------------------------------------------------

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;

#[derive(Debug, Default, Deserialize)]
pub struct ToolboxQuery {
    #[serde(default)]
    pub workspace: Option<String>,
    #[serde(default)]
    pub q: Option<String>,
}

async fn require_toolbox_auth(
    state: &crate::AppState,
    headers: &HeaderMap,
) -> Result<(), (StatusCode, Json<Value>)> {
    let caller = state
        .bridge
        .resolve_caller(crate::bearer_token(headers).as_deref())
        .await;
    if caller.is_anonymous() {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "Hyperia authentication token required for /api/toolbox/* mutations." })),
        ));
    }
    Ok(())
}

fn resolve_req_workspace(raw: Option<&str>) -> String {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| crate::fsnav::home_dir().to_string_lossy().to_string())
}

/// GET /api/toolbox?workspace=...&q=... — list or search the directory's evolving toolbox.
pub async fn get_toolbox(
    State(state): State<crate::AppState>,
    Query(q): Query<ToolboxQuery>,
) -> Json<Value> {
    let ws = resolve_req_workspace(q.workspace.as_deref());
    if let Some(term) = q.q.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let hits = state.toolbox.search(&ws, term, 25);
        return Json(json!({
            "ok": true,
            "workspace": ws,
            "backend": "lume_bm25",
            "hits": hits,
        }));
    }
    let summary = state.toolbox.summary(&ws);
    Json(json!({
        "ok": true,
        "toolbox": summary,
    }))
}

/// POST /api/toolbox/publish — publish/update a directory-scoped `fn_*` tool.
pub async fn post_toolbox_publish(
    State(state): State<crate::AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    if let Err(e) = require_toolbox_auth(&state, &headers).await {
        return e;
    }
    let ws = resolve_req_workspace(body["workspace"].as_str());
    let Ok(req) = serde_json::from_value::<PublishFnRequest>(body) else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": "Invalid publish payload" })));
    };
    match state.toolbox.publish_fn(&ws, req).await {
        Ok((f, gen)) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "function": f, "generation": gen, "tools_changed": true })),
        ),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))),
    }
}

/// POST /api/toolbox/invoke — revision-pinned execution of an approved `fn_*` tool.
pub async fn post_toolbox_invoke(
    State(state): State<crate::AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    if let Err(e) = require_toolbox_auth(&state, &headers).await {
        return e;
    }
    let ws = resolve_req_workspace(body["workspace"].as_str());
    let name = body["name"].as_str().unwrap_or("");
    let input = body["input"].as_str().unwrap_or("");
    let expected_rev = body["expected_rev"].as_u64();
    match state.toolbox.invoke_fn(&ws, name, input, expected_rev).await {
        Ok((out, rev, scope)) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "name": name, "rev": rev, "scope": scope, "output": out })),
        ),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))),
    }
}

/// POST /api/toolbox/rollback — roll back a directory-scoped `fn_*` tool.
pub async fn post_toolbox_rollback(
    State(state): State<crate::AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    if let Err(e) = require_toolbox_auth(&state, &headers).await {
        return e;
    }
    let ws = resolve_req_workspace(body["workspace"].as_str());
    let name = body["name"].as_str().unwrap_or("");
    match state.toolbox.rollback_fn(&ws, name).await {
        Ok((f, gen)) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "function": f, "generation": gen, "tools_changed": true })),
        ),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))),
    }
}

/// POST /api/toolbox/delete — remove a `fn_*` tool or saved workspace app.
pub async fn post_toolbox_delete(
    State(state): State<crate::AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    if let Err(e) = require_toolbox_auth(&state, &headers).await {
        return e;
    }
    let ws = resolve_req_workspace(body["workspace"].as_str());
    let kind = body["kind"].as_str().unwrap_or("rust_fn");
    let name = body["name"].as_str().or_else(|| body["id"].as_str()).unwrap_or("");
    let res = if kind.eq_ignore_ascii_case("app") {
        state.toolbox.delete_app(&ws, name)
    } else {
        state.toolbox.delete_fn(&ws, name).await
    };
    match res {
        Ok(gen) => (StatusCode::OK, Json(json!({ "ok": true, "deleted": name, "generation": gen, "tools_changed": true }))),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))),
    }
}

/// POST /api/toolbox/apps/save — save/update a declarative workspace app manifest.
pub async fn post_toolbox_save_app(
    State(state): State<crate::AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    if let Err(e) = require_toolbox_auth(&state, &headers).await {
        return e;
    }
    let ws = resolve_req_workspace(body["workspace"].as_str());
    let Ok(req) = serde_json::from_value::<SaveAppRequest>(body) else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": "Invalid app manifest payload" })));
    };
    match state.toolbox.save_app(&ws, req) {
        Ok((app, gen)) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "app": app, "generation": gen, "tools_changed": true })),
        ),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))),
    }
}

/// POST /api/toolbox/share — import a pinned copy of a `fn_*` or `app` into another workspace or `global`.
pub async fn post_toolbox_share(
    State(state): State<crate::AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    if let Err(e) = require_toolbox_auth(&state, &headers).await {
        return e;
    }
    let src_ws = resolve_req_workspace(body["workspace"].as_str());
    let tgt_ws = body["target_workspace"].as_str().unwrap_or("");
    if tgt_ws.trim().is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": "target_workspace is required" })));
    }
    let kind = body["kind"].as_str().unwrap_or("rust_fn");
    let name = body["name"].as_str().or_else(|| body["id"].as_str()).unwrap_or("");
    match state.toolbox.share_item(&src_ws, tgt_ws, kind, name).await {
        Ok(v) => (StatusCode::OK, Json(v)),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))),
    }
}

/// POST /api/toolbox/export-mcp — export version-pinned Project MCP Server descriptor for Nemesis8.
pub async fn post_toolbox_export_mcp(
    State(state): State<crate::AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    if let Err(e) = require_toolbox_auth(&state, &headers).await {
        return e;
    }
    let ws = resolve_req_workspace(body["workspace"].as_str());
    (StatusCode::OK, Json(state.toolbox.export_project_mcp(&ws, state.http_port)))
}

/// POST /api/toolbox/ollaya-dispatch — zero-arg Ollaya app selection + deterministic
/// host feed hydration for offline or fast-path workspace app launch.
pub async fn post_toolbox_ollaya_dispatch(
    State(state): State<crate::AppState>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let ws = resolve_req_workspace(body["workspace"].as_str());
    let utterance = body["utterance"].as_str().unwrap_or("").trim();
    let explicit_app_id = body["app_id"].as_str().map(str::trim).filter(|s| !s.is_empty());

    let (matched_id, decision_backend, decision_reason) = if let Some(id) = explicit_app_id {
        (Some(id.to_string()), "direct_launch".to_string(), format!("Direct launch of saved app '{id}'."))
    } else {
        let catalog = state.toolbox.ollaya_catalog(&ws);
        let decision = super::ollaya::route_utterance(
            utterance,
            &catalog,
            body["endpoint_override"].as_str(),
        )
        .await;
        (decision.matched_id, decision.backend, decision.reason)
    };

    let Some(app_id) = matched_id else {
        return (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "matched": false,
                "backend": decision_backend,
                "reason": decision_reason,
            })),
        );
    };

    let Some((app, scope)) = state.toolbox.get_app(&ws, &app_id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({
                "ok": false,
                "matched": false,
                "backend": decision_backend,
                "error": format!("Matched app '{}' not found in workspace toolbox.", app_id),
            })),
        );
    };

    let hydrated = super::ollaya::hydrate_named_feeds(&state, &app.requires).await;
    let mut data_map = HashMap::new();
    if let Some(obj) = hydrated.as_object() {
        for (k, v) in obj {
            data_map.insert(k.clone(), v.clone());
        }
    }

    if matches!(app.kind.as_str(), "web_pane" | "web_split" | "sticky") {
        let mut exposes = app.exposes.clone();
        for k in data_map.keys() {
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
        let mount_id = state.widget_store.mount_with_options(
            app.name.clone(),
            &app.srcdoc,
            data_map,
            exposes,
            app.permits.clone(),
            surface,
            app.agent_readable,
        );
        return (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "matched": true,
                "backend": decision_backend,
                "reason": decision_reason,
                "scope": scope,
                "app": app,
                "mount_id": mount_id,
                "page_url": format!("/api/ghost/widget/{}/page", mount_id),
                "hydrated_data": hydrated,
            })),
        );
    }

    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "matched": true,
            "backend": decision_backend,
            "reason": decision_reason,
            "scope": scope,
            "app": app,
            "hydrated_data": hydrated,
        })),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic in-memory mock runner implementing pure compile/test/invoke
    /// semantics without requiring an external `evolve-mcp` binary in CI.
    struct MockEvolveRunner {
        fail_if_contains: Mutex<Option<String>>,
    }

    impl MockEvolveRunner {
        fn new() -> Self {
            Self { fail_if_contains: Mutex::new(None) }
        }
        fn eval_source(source: &str, input: &str) -> String {
            // Simple synthetic evaluator for tests:
            // - if source contains "EXTRACT_PORT", extract ":<digits>" from input
            // - if source contains "UPPER", uppercase input
            // - otherwise return "v:<source_len>:<input>"
            if source.contains("EXTRACT_PORT") {
                for tok in input.split(|c: char| !c.is_ascii_digit() && c != ':') {
                    if let Some((_, after)) = tok.split_once(':') {
                        let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
                        if !digits.is_empty() {
                            return digits;
                        }
                    }
                }
                return "none".into();
            }
            if source.contains("UPPER") {
                return input.to_ascii_uppercase();
            }
            format!("ok:{input}")
        }
    }

    impl EvolveRunner for MockEvolveRunner {
        fn is_available(&self) -> bool {
            true
        }

        fn compile_and_test<'a>(
            &'a self,
            _scope: &'a ToolboxScope,
            _name: &'a str,
            _description: &'a str,
            source: &'a str,
            cases: &'a [RegressionCase],
        ) -> BoxFuture<'a, Result<WorkerExecResult, String>> {
            Box::pin(async move {
                if source.contains("COMPILE_ERROR") {
                    return Ok(WorkerExecResult {
                        ok: false,
                        output: "rustc error: simulated compile failure".into(),
                        worker_rev: None,
                    });
                }
                if let Some(needle) = self.fail_if_contains.lock().unwrap().as_ref() {
                    if source.contains(needle) {
                        return Ok(WorkerExecResult {
                            ok: false,
                            output: format!("rejected by test hook: {needle}"),
                            worker_rev: None,
                        });
                    }
                }
                for (i, c) in cases.iter().enumerate() {
                    let got = Self::eval_source(source, &c.input);
                    if let Some(exp) = &c.expected_exact {
                        if &got != exp {
                            return Ok(WorkerExecResult {
                                ok: false,
                                output: format!("regression case {i} failed: expected '{exp}', got '{got}'"),
                                worker_rev: None,
                            });
                        }
                    }
                    if let Some(sub) = &c.expected_contains {
                        if !got.contains(sub) {
                            return Ok(WorkerExecResult {
                                ok: false,
                                output: format!("regression case {i} failed: '{got}' missing '{sub}'"),
                                worker_rev: None,
                            });
                        }
                    }
                }
                Ok(WorkerExecResult { ok: true, output: "compiled and passed".into(), worker_rev: Some(1) })
            })
        }

        fn invoke<'a>(
            &'a self,
            _scope: &'a ToolboxScope,
            f: &'a EvolvedFn,
            input: &'a str,
        ) -> BoxFuture<'a, Result<String, String>> {
            Box::pin(async move { Ok(Self::eval_source(&f.source, input)) })
        }

        fn remove<'a>(
            &'a self,
            _scope: &'a ToolboxScope,
            _name: &'a str,
        ) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async move { Ok(()) })
        }
    }

    fn temp_store(tag: &str) -> (ToolboxStore, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "hyperia_evolve_test_{}_{}_{}",
            tag,
            std::process::id(),
            now_ts()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let store = ToolboxStore::with_runner(dir.clone(), Arc::new(MockEvolveRunner::new()));
        (store, dir)
    }

    #[tokio::test]
    async fn cross_session_persistence_workspace_isolation_and_same_basename_separation() {
        let (store, root) = temp_store("isolation");
        let ws_a = root.join("proj_a").join("app");
        let ws_b = root.join("proj_b").join("app"); // identical basename "app"!
        std::fs::create_dir_all(&ws_a).unwrap();
        std::fs::create_dir_all(&ws_b).unwrap();
        let a_str = ws_a.to_string_lossy().to_string();
        let b_str = ws_b.to_string_lossy().to_string();

        // Process 1 creates fn_bind_conflict in ws_a
        let (f, gen) = store
            .publish_fn(
                &a_str,
                PublishFnRequest {
                    name: "bind_conflict".into(),
                    base_rev: 0,
                    description: "Extract conflicting port from bind error logs".into(),
                    source: "// EXTRACT_PORT".into(),
                    cases: vec![
                        RegressionCase {
                            input: "Error: bind 0.0.0.0:11434 address already in use".into(),
                            expected_exact: Some("11434".into()),
                            expected_contains: None,
                        },
                        RegressionCase {
                            input: "no port here".into(),
                            expected_exact: Some("none".into()),
                            expected_contains: None,
                        },
                    ],
                    provenance: "test".into(),
                },
            )
            .await
            .unwrap();
        assert_eq!(f.name, "fn_bind_conflict");
        assert_eq!(f.approved_rev, 1);
        assert_eq!(gen, 1);

        // Fresh ToolboxStore instance (simulating brand-new session / restart) reuses v1 in ws_a
        let store_fresh = ToolboxStore::with_runner(root.clone(), Arc::new(MockEvolveRunner::new()));
        let (out, rev, scope_lbl) = store_fresh
            .invoke_fn(&a_str, "fn_bind_conflict", "localhost:9800/api", Some(1))
            .await
            .unwrap();
        assert_eq!(out, "9800");
        assert_eq!(rev, 1);
        assert_eq!(scope_lbl, "workspace");

        // Stale revision pin MUST be rejected
        let stale = store_fresh
            .invoke_fn(&a_str, "fn_bind_conflict", "localhost:9800", Some(99))
            .await
            .unwrap_err();
        assert!(stale.contains("Stale revision pin"));

        // Different directory with the SAME basename MUST NOT discover or invoke ws_a's tool
        assert!(store_fresh.tool_defs_for_workspace(&b_str).is_empty());
        assert!(store_fresh
            .invoke_fn(&b_str, "fn_bind_conflict", "localhost:9800", None)
            .await
            .is_err());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn stale_edit_failed_regression_rollback_removal_and_pinned_share() {
        let (store, root) = temp_store("lifecycle");
        let ws_a = root.join("alpha");
        let ws_b = root.join("beta");
        std::fs::create_dir_all(&ws_a).unwrap();
        std::fs::create_dir_all(&ws_b).unwrap();
        let a = ws_a.to_string_lossy().to_string();
        let b = ws_b.to_string_lossy().to_string();

        // Publish v1
        store
            .publish_fn(
                &a,
                PublishFnRequest {
                    name: "fn_port".into(),
                    base_rev: 0,
                    description: "Extract port".into(),
                    source: "// EXTRACT_PORT".into(),
                    cases: vec![RegressionCase {
                        input: "http://127.0.0.1:11435".into(),
                        expected_exact: Some("11435".into()),
                        expected_contains: None,
                    }],
                    provenance: "test".into(),
                },
            )
            .await
            .unwrap();

        // Stale base_rev=0 edit rejected
        let err = store
            .publish_fn(
                &a,
                PublishFnRequest {
                    name: "fn_port".into(),
                    base_rev: 0,
                    description: "Overwrite".into(),
                    source: "// EXTRACT_PORT".into(),
                    cases: vec![],
                    provenance: "test".into(),
                },
            )
            .await
            .unwrap_err();
        assert!(err.contains("Stale base_rev"));

        // Failed regression replay (changing to UPPER breaks saved 11435 case) leaves v1 intact!
        let fail = store
            .publish_fn(
                &a,
                PublishFnRequest {
                    name: "fn_port".into(),
                    base_rev: 1,
                    description: "Broken edit".into(),
                    source: "// UPPER".into(),
                    cases: vec![],
                    provenance: "test".into(),
                },
            )
            .await
            .unwrap_err();
        assert!(fail.contains("regression case 0 failed"));
        let (still_v1, rev, _) = store.invoke_fn(&a, "fn_port", "host:11435", Some(1)).await.unwrap();
        assert_eq!(still_v1, "11435");
        assert_eq!(rev, 1);

        // Valid v2 update passes saved regression cases and bumps rev + generation
        let (v2, gen2) = store
            .publish_fn(
                &a,
                PublishFnRequest {
                    name: "fn_port".into(),
                    base_rev: 1,
                    description: "Extract port v2".into(),
                    source: "// EXTRACT_PORT v2".into(),
                    cases: vec![RegressionCase {
                        input: "bind :8090".into(),
                        expected_exact: Some("8090".into()),
                        expected_contains: None,
                    }],
                    provenance: "test".into(),
                },
            )
            .await
            .unwrap();
        assert_eq!(v2.approved_rev, 2);
        assert_eq!(v2.cases.len(), 2);
        assert_eq!(gen2, 2);

        // Rollback restores v1 source cleanly at rev 3
        let (rb, gen3) = store.rollback_fn(&a, "fn_port").await.unwrap();
        assert_eq!(rb.approved_rev, 3);
        assert_eq!(rb.description, "Extract port");
        assert_eq!(gen3, 3);

        // Share pinned copy into ws_b (independent lineage — deleting in ws_a leaves ws_b intact!)
        let shared = store.share_item(&a, &b, "rust_fn", "fn_port").await.unwrap();
        assert_eq!(shared["approved_rev"], 1);

        // Removal in ws_a bumps generation & clears ws_a while ws_b keeps its pinned copy
        let gen4 = store.delete_fn(&a, "fn_port").await.unwrap();
        assert_eq!(gen4, 4);
        assert!(store.tool_defs_for_workspace(&a).is_empty());
        let (b_out, b_rev, _) = store.invoke_fn(&b, "fn_port", "host:11435", Some(1)).await.unwrap();
        assert_eq!(b_out, "11435");
        assert_eq!(b_rev, 1);

        // Export project MCP descriptor for ws_b (zero host secrets)
        let exported = store.export_project_mcp(&b, 9800);
        assert_eq!(exported["ok"], true);
        assert_eq!(exported["descriptor"]["host_secrets_embedded"], false);
        assert_eq!(exported["descriptor"]["tools"].as_array().unwrap().len(), 1);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn saved_workspace_apps_search_and_ollaya_catalog() {
        let (store, root) = temp_store("apps");
        let ws = root.join("workspace_one");
        std::fs::create_dir_all(&ws).unwrap();
        let ws_str = ws.to_string_lossy().to_string();

        let (app, gen) = store
            .save_app(
                &ws_str,
                SaveAppRequest {
                    id: String::new(),
                    name: "Top Right Clock".into(),
                    description: "Live ticking clock and date badge in the top-right corner".into(),
                    examples: vec!["show clock".into(), "put a clock in top right".into()],
                    kind: "tui_float".into(),
                    default_position: Some("top-right".into()),
                    srcdoc: String::new(),
                    lines: vec!["{{time_12}}".into(), "{{date}}".into()],
                    exposes: vec![],
                    permits: vec![],
                    agent_readable: false,
                    requires: vec!["panes.status".into()],
                    provenance: "test".into(),
                },
            )
            .unwrap();
        assert_eq!(app.id, "top_right_clock");
        assert_eq!(app.kind, "tui_float");
        assert_eq!(app.default_position.as_deref(), Some("top-right"));
        assert_eq!(gen, 1);

        // Discovery via Lume BM25
        let hits = store.search(&ws_str, "ticking clock", 5);
        assert!(!hits.is_empty());
        assert_eq!(hits[0].id, "top_right_clock");

        // Ollaya zero-arg catalog includes the saved workspace app
        let cat = store.ollaya_catalog(&ws_str);
        assert_eq!(cat.len(), 1);
        assert_eq!(cat[0].id, "top_right_clock");
        assert_eq!(cat[0].requires, vec!["panes.status"]);

        let _ = std::fs::remove_dir_all(&root);
    }
}
