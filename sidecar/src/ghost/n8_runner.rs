//! Nemesis8 (`n8`) `run`-mode backend for Hyperia Ghost.
//!
//! When Ghost's configured provider is `n8:<provider>` (e.g. `n8:antigravity`,
//! `n8:codex`, `n8:grok`, `n8:opencode2`), Ghost delegates the user's request
//! to `n8 [--danger] --provider <provider> [--model <model>] run <prompt>`
//! inside an explicitly resolved workspace directory.
//!
//! Safety & isolation:
//! - `--danger` is NEVER passed unless the user explicitly enables
//!   `config.agent.n8_danger` via the TUI config checkbox.
//! - Target workspace is explicitly selected from the request (`workspace`),
//!   falling back to `config.agent.n8_workspace`, then the user's home dir —
//!   never whatever arbitrary CWD the sidecar happened to launch in.
//! - Each run owns its own `AtomicBool` cancellation flag scoped to its
//!   `session_id` in [`ReplyHub`], so stopping one Ghost pane never cancels
//!   another pane's active n8 turn.
//!
//! The container agent uses its own Hyperia MCP connection to act directly in
//! Hyperia, and delivers its answer back into the active Ghost SSE stream via
//! the `ghost_reply` MCP tool (`POST /api/ghost/reply`), hidden from terminal
//! pasting. If the agent prints its final answer to stdout without calling
//! `ghost_reply`, cleaned stdout is streamed as a fallback.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{mpsc, Mutex};

use super::types::GhostEvent;

static RUN_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_run_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = RUN_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("gh_{nanos:x}_{seq}")
}

struct RunEntry {
    session_id: String,
    tx: mpsc::UnboundedSender<GhostEvent>,
    replied: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
}

/// Active `run_id -> RunEntry` registry for `ghost_reply` deliveries and
/// per-session cancellation (so stopping one Ghost pane never cancels others).
#[derive(Clone, Default)]
pub struct ReplyHub {
    runs: Arc<Mutex<HashMap<String, RunEntry>>>,
}

impl ReplyHub {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn register(
        &self,
        run_id: &str,
        session_id: &str,
        tx: mpsc::UnboundedSender<GhostEvent>,
        replied: Arc<AtomicBool>,
        stop: Arc<AtomicBool>,
    ) {
        self.runs.lock().await.insert(
            run_id.to_string(),
            RunEntry {
                session_id: session_id.to_string(),
                tx,
                replied,
                stop,
            },
        );
    }

    pub async fn unregister(&self, run_id: &str) {
        self.runs.lock().await.remove(run_id);
    }

    /// Deliver a reply chunk directly into the active Ghost SSE stream for `run_id`.
    /// Returns `true` if the run was active and received the text.
    pub async fn deliver(&self, run_id: &str, text: String) -> bool {
        let guard = self.runs.lock().await;
        if let Some(entry) = guard.get(run_id) {
            entry.replied.store(true, Ordering::Relaxed);
            return entry.tx.send(GhostEvent::TextDelta { text }).is_ok();
        }
        false
    }

    /// Cancel ONLY the active n8 run(s) belonging to `session_id`.
    /// Returns how many runs were signaled.
    pub async fn request_stop_for_session(&self, session_id: &str) -> usize {
        let guard = self.runs.lock().await;
        let mut count = 0;
        for entry in guard.values() {
            if entry.session_id == session_id {
                entry.stop.store(true, Ordering::Relaxed);
                count += 1;
            }
        }
        count
    }

    /// Returns true if `session_id` currently has an active n8 turn.
    pub async fn is_session_running(&self, session_id: &str) -> bool {
        let guard = self.runs.lock().await;
        guard.values().any(|entry| entry.session_id == session_id)
    }
}

/// Build the `n8` CLI argument list for a Ghost run turn.
/// `--danger` is ONLY included when `danger == true` (opt-in via TUI checkbox).
pub fn build_n8_run_args(provider: &str, model: &str, prompt: &str, danger: bool) -> Vec<String> {
    let mut args = Vec::new();
    if danger {
        args.push("--danger".to_string());
    }
    args.push("--provider".to_string());
    args.push(provider.to_string());
    let m = model.trim();
    if !m.is_empty() && !m.eq_ignore_ascii_case("default") {
        args.push("--model".to_string());
        args.push(m.to_string());
    }
    args.push("run".to_string());
    args.push(prompt.to_string());
    args
}

/// Explicitly resolve and validate the target workspace directory for an n8 run.
/// Priority:
///   1. Explicit `req_workspace` from the requesting pane (errors if invalid)
///   2. Explicit `cfg_workspace` from `config.agent.n8_workspace` (errors if invalid)
///   3. User home directory (`USERPROFILE` / `HOME`)
/// Never silently inherits an arbitrary sidecar process CWD when a user home exists.
pub fn resolve_workspace(req_workspace: Option<&str>, cfg_workspace: &str) -> Result<PathBuf, String> {
    if let Some(raw) = req_workspace.map(str::trim).filter(|s| !s.is_empty()) {
        let p = PathBuf::from(raw);
        if p.is_dir() {
            return Ok(p);
        }
        return Err(format!(
            "Target workspace '{}' does not exist or is not a directory.",
            raw
        ));
    }
    let cfg = cfg_workspace.trim();
    if !cfg.is_empty() {
        let p = PathBuf::from(cfg);
        if p.is_dir() {
            return Ok(p);
        }
        return Err(format!(
            "Configured n8 workspace '{}' does not exist or is not a directory.",
            cfg
        ));
    }
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .filter(|p| p.is_dir());
    if let Some(h) = home {
        return Ok(h);
    }
    std::env::current_dir().map_err(|e| format!("Could not resolve target workspace directory: {e}"))
}

/// Wrap the user's message with the Ghost `run_id` reply instruction and target workspace context.
pub fn build_ghost_run_prompt(run_id: &str, workspace: &std::path::Path, user_message: &str) -> String {
    let ws = workspace.to_string_lossy();
    format!(
        "[Hyperia Ghost run_id={run_id}]\n\
         You are answering a request from the Hyperia Ghost chat pane.\n\
         Target workspace: {ws}\n\
         Use your Hyperia MCP tools directly to inspect or act inside Hyperia.\n\
         Send your reply back to the Ghost chat pane by calling the `ghost_reply` MCP tool \
         with `run_id` = \"{run_id}\" and `text` = your concise answer (do NOT paste your answer into a terminal).\n\n\
         User request:\n\
         {user_message}"
    )
}

/// Strip Nemesis8 container boot/log noise from stdout when falling back to stdout text.
pub fn clean_n8_stdout(lines: &[String]) -> String {
    let mut out = Vec::new();
    for raw in lines {
        let t = raw.trim();
        if t.is_empty() {
            if !out.is_empty() && out.last().map(|s: &String| !s.is_empty()).unwrap_or(false) {
                out.push(String::new());
            }
            continue;
        }
        if t.starts_with("[nemesis8-entry]")
            || (t.contains(" INFO nemesis8") || t.contains(" WARN nemesis8") || t.contains(" ERROR nemesis8"))
        {
            continue;
        }
        out.push(raw.clone());
    }
    while out.last().map(|s| s.is_empty()).unwrap_or(false) {
        out.pop();
    }
    out.join("\n").trim().to_string()
}

/// Spawn `n8 [--danger] --provider <prov> [--model <m>] run <prompt>` inside the
/// resolved workspace directory and stream status milestones + `ghost_reply`
/// deliveries (or cleaned stdout fallback).
#[allow(clippy::too_many_arguments)]
pub fn run_n8_turn(
    hub: ReplyHub,
    session_id: String,
    provider: String,
    model: String,
    user_message: String,
    danger: bool,
    req_workspace: Option<String>,
    cfg_workspace: String,
) -> mpsc::UnboundedReceiver<GhostEvent> {
    let (tx, rx) = mpsc::unbounded_channel();

    tokio::spawn(async move {
        let prov = provider.trim().to_string();
        if !crate::n8::safe_id(&prov) {
            let _ = tx.send(GhostEvent::Error {
                message: format!("Invalid Nemesis8 provider '{}'.", prov),
            });
            let _ = tx.send(GhostEvent::Done {
                stop_reason: "error".into(),
                turns: 0,
            });
            return;
        }

        let Some(n8_bin) = crate::n8::locate_n8() else {
            let _ = tx.send(GhostEvent::Error {
                message: "Nemesis8 (n8) is not installed on this host. Install it from https://deepbluedynamics.com/nemesis8 or run /provider to use Ollama.".into(),
            });
            let _ = tx.send(GhostEvent::Done {
                stop_reason: "error".into(),
                turns: 0,
            });
            return;
        };

        let workspace_dir = match resolve_workspace(req_workspace.as_deref(), &cfg_workspace) {
            Ok(dir) => dir,
            Err(msg) => {
                let _ = tx.send(GhostEvent::Error { message: msg });
                let _ = tx.send(GhostEvent::Done {
                    stop_reason: "error".into(),
                    turns: 0,
                });
                return;
            }
        };

        let run_id = next_run_id();
        let replied = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::new(AtomicBool::new(false));
        hub.register(&run_id, &session_id, tx.clone(), replied.clone(), stop_flag.clone())
            .await;

        let mode_note = if danger { " [--danger]" } else { "" };
        let prompt = build_ghost_run_prompt(&run_id, &workspace_dir, &user_message);

        // Phase 5 live N8 Gateway Contract v1 cutover: when the local nemesis8
        // gateway advertises `/v1/capabilities` with `isolated_runs: true`,
        // dispatch via typed `/v1/runs` with confirmed cancellation; otherwise
        // fall back transparently to the validated `n8` CLI runner.
        let gw_base = std::env::var("NEMESIS8_GATEWAY_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "http://127.0.0.1:9801".into());
        let gw_token = std::env::var("NEMESIS8_GATEWAY_TOKEN")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let gw_client = crate::n8::N8GatewayV1Client::new(gw_base, gw_token);
        let v1_ready = tokio::time::timeout(
            std::time::Duration::from_millis(450),
            gw_client.capabilities(),
        )
        .await
        .ok()
        .and_then(|r| r.ok())
        .map(|caps| caps.isolated_runs)
        .unwrap_or(false);

        if v1_ready {
            let _ = tx.send(GhostEvent::Status {
                text: format!("Submitting n8 v1 run ({prov}{mode_note})…"),
            });
            let submit = crate::n8::N8V1RunSubmit {
                run_id: run_id.clone(),
                workspace: workspace_dir.to_string_lossy().to_string(),
                provider: prov.clone(),
                model: {
                    let m = model.trim();
                    if m.is_empty() || m.eq_ignore_ascii_case("default") {
                        None
                    } else {
                        Some(m.to_string())
                    }
                },
                prompt: prompt.clone(),
                danger,
            };
            if let Ok((_, mut snap)) = gw_client.submit_run(&submit).await {
                let mut terminal_state = snap.state.to_ascii_lowercase();
                for _ in 0..900 {
                    if stop_flag.load(Ordering::Relaxed) {
                        let _ = gw_client.cancel_run(&run_id).await;
                        hub.unregister(&run_id).await;
                        let _ = tx.send(GhostEvent::Done {
                            stop_reason: "cancelled".into(),
                            turns: 1,
                        });
                        return;
                    }
                    if matches!(
                        terminal_state.as_str(),
                        "completed" | "succeeded" | "failed" | "cancelled" | "error" | "unknown"
                    ) {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(350)).await;
                    if let Ok(next) = gw_client.get_run(&run_id).await {
                        snap = next;
                        terminal_state = snap.state.to_ascii_lowercase();
                    }
                }
                hub.unregister(&run_id).await;
                if !replied.load(Ordering::Relaxed) {
                    if let Some(text) = snap
                        .result
                        .as_ref()
                        .and_then(|r| r["text"].as_str().or_else(|| r["reply"].as_str()).or_else(|| r.as_str()))
                        .filter(|s| !s.trim().is_empty())
                    {
                        let _ = tx.send(GhostEvent::TextDelta { text: text.to_string() });
                    }
                }
                let stop_reason = if matches!(terminal_state.as_str(), "failed" | "error") {
                    "error"
                } else if terminal_state == "cancelled" {
                    "cancelled"
                } else {
                    "end_turn"
                };
                let _ = tx.send(GhostEvent::Done {
                    stop_reason: stop_reason.into(),
                    turns: 1,
                });
                return;
            }
        }

        let _ = tx.send(GhostEvent::Status {
            text: format!("Launching n8 ({prov}{mode_note})…"),
        });

        let args = build_n8_run_args(&prov, &model, &prompt, danger);
        let mut cmd = tokio::process::Command::new(&n8_bin);
        cmd.current_dir(&workspace_dir)
            .args(&args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                hub.unregister(&run_id).await;
                let _ = tx.send(GhostEvent::Error {
                    message: format!("Failed to launch n8 ({prov}): {e}"),
                });
                let _ = tx.send(GhostEvent::Done {
                    stop_reason: "error".into(),
                    turns: 0,
                });
                return;
            }
        };

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let captured_out: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let captured_err: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

        let tx_out = tx.clone();
        let out_buf = captured_out.clone();
        let prov_out = prov.clone();
        let out_task = tokio::spawn(async move {
            let Some(stdout) = stdout else { return };
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if line.contains("[nemesis8-entry] launching ") {
                    let _ = tx_out.send(GhostEvent::Status {
                        text: format!("n8 ({prov_out}) working…"),
                    });
                } else if line.contains("container created") {
                    let _ = tx_out.send(GhostEvent::Status {
                        text: format!("Starting n8 ({prov_out}) container…"),
                    });
                }
                let mut g = out_buf.lock().await;
                if g.len() < 400 {
                    g.push(line);
                }
            }
        });

        let err_buf = captured_err.clone();
        let err_task = tokio::spawn(async move {
            let Some(stderr) = stderr else { return };
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let mut g = err_buf.lock().await;
                if g.len() < 200 {
                    g.push(line);
                }
            }
        });

        // Wait for child exit while honoring ONLY this session's stop flag.
        let mut stopped = false;
        let status = loop {
            match child.try_wait() {
                Ok(Some(st)) => break Ok(st),
                Ok(None) => {
                    if stop_flag.load(Ordering::Relaxed) {
                        stopped = true;
                        let _ = child.kill().await;
                        break child.wait().await;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(120)).await;
                }
                Err(e) => break Err(e),
            }
        };

        let _ = out_task.await;
        let _ = err_task.await;
        hub.unregister(&run_id).await;

        if stopped {
            let _ = tx.send(GhostEvent::Done {
                stop_reason: "stopped".into(),
                turns: 1,
            });
            return;
        }

        let did_reply = replied.load(Ordering::Relaxed);
        let out_lines = captured_out.lock().await.clone();
        let err_lines = captured_err.lock().await.clone();
        let cleaned = clean_n8_stdout(&out_lines);

        match status {
            Ok(st) if st.success() => {
                if !did_reply {
                    if !cleaned.is_empty() {
                        let _ = tx.send(GhostEvent::TextDelta { text: cleaned });
                    } else {
                        let _ = tx.send(GhostEvent::TextDelta {
                            text: format!("n8 ({prov}) completed with no text output."),
                        });
                    }
                }
                let _ = tx.send(GhostEvent::Done {
                    stop_reason: "end_turn".into(),
                    turns: 1,
                });
            }
            Ok(st) => {
                if !did_reply {
                    let detail = err_lines
                        .iter()
                        .rev()
                        .find(|l| !l.trim().is_empty())
                        .cloned()
                        .or_else(|| (!cleaned.is_empty()).then_some(cleaned))
                        .unwrap_or_else(|| format!("exit code {:?}", st.code()));
                    let _ = tx.send(GhostEvent::Error {
                        message: format!(
                            "n8 ({prov}) failed: {detail} — check `n8 build --{prov}` or sign in with `n8 --provider {prov} interactive`."
                        ),
                    });
                }
                let _ = tx.send(GhostEvent::Done {
                    stop_reason: "error".into(),
                    turns: 1,
                });
            }
            Err(e) => {
                let _ = tx.send(GhostEvent::Error {
                    message: format!("n8 ({prov}) wait error: {e}"),
                });
                let _ = tx.send(GhostEvent::Done {
                    stop_reason: "error".into(),
                    turns: 1,
                });
            }
        }
    });

    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_n8_run_args_respects_danger_flag_and_model() {
        assert_eq!(
            build_n8_run_args("antigravity", "default", "hi", false),
            vec!["--provider", "antigravity", "run", "hi"]
        );
        assert_eq!(
            build_n8_run_args("antigravity", "gemini-helium-low", "hi", false),
            vec!["--provider", "antigravity", "--model", "gemini-helium-low", "run", "hi"]
        );
        assert_eq!(
            build_n8_run_args("antigravity", "gemini-helium-low", "hi", true),
            vec!["--danger", "--provider", "antigravity", "--model", "gemini-helium-low", "run", "hi"]
        );
    }

    #[test]
    fn resolve_workspace_selects_explicit_and_rejects_missing() {
        let tmp = std::env::temp_dir();
        let tmp_str = tmp.to_string_lossy().to_string();
        assert_eq!(resolve_workspace(Some(&tmp_str), "").unwrap(), tmp);
        assert_eq!(resolve_workspace(None, &tmp_str).unwrap(), tmp);
        assert!(resolve_workspace(Some("/definitely/nonexistent/hyperia_ws_12345"), "").is_err());
        assert!(resolve_workspace(None, "/definitely/nonexistent/hyperia_ws_12345").is_err());
        assert!(resolve_workspace(None, "").unwrap().is_dir());
    }

    #[test]
    fn clean_n8_stdout_strips_entry_logs_and_keeps_answer() {
        let raw: Vec<String> = vec![
            "2026-12-19T23:53:39Z  INFO nemesis8: integration: Hyperia connected".into(),
            "[nemesis8-entry] launching agy".into(),
            "Split Scientific Wombat horizontally.".into(),
            "".into(),
            "- Top: Scientific Wombat".into(),
        ];
        assert_eq!(
            clean_n8_stdout(&raw),
            "Split Scientific Wombat horizontally.\n\n- Top: Scientific Wombat"
        );
    }

    #[tokio::test]
    async fn reply_hub_isolates_cancellation_per_session() {
        let hub = ReplyHub::new();
        let (tx1, mut rx1) = mpsc::unbounded_channel();
        let (tx2, _rx2) = mpsc::unbounded_channel();
        let replied1 = Arc::new(AtomicBool::new(false));
        let replied2 = Arc::new(AtomicBool::new(false));
        let stop1 = Arc::new(AtomicBool::new(false));
        let stop2 = Arc::new(AtomicBool::new(false));

        hub.register("gh_test1", "pane-a", tx1, replied1.clone(), stop1.clone()).await;
        hub.register("gh_test2", "pane-b", tx2, replied2.clone(), stop2.clone()).await;

        assert!(hub.is_session_running("pane-a").await);
        assert!(hub.is_session_running("pane-b").await);
        assert!(!hub.is_session_running("pane-c").await);

        // Stopping pane-a MUST NOT stop pane-b.
        assert_eq!(hub.request_stop_for_session("pane-a").await, 1);
        assert!(stop1.load(Ordering::Relaxed));
        assert!(!stop2.load(Ordering::Relaxed));

        assert!(hub.deliver("gh_test1", "Done splitting.".into()).await);
        assert!(replied1.load(Ordering::Relaxed));
        assert!(!hub.deliver("gh_unknown", "Nope".into()).await);

        let ev = rx1.recv().await.unwrap();
        match ev {
            GhostEvent::TextDelta { text } => assert_eq!(text, "Done splitting."),
            other => panic!("unexpected event: {other:?}"),
        }
        hub.unregister("gh_test1").await;
        assert!(!hub.is_session_running("pane-a").await);
        assert!(hub.is_session_running("pane-b").await);
        assert!(!hub.deliver("gh_test1", "Late".into()).await);
        hub.unregister("gh_test2").await;
    }
}
