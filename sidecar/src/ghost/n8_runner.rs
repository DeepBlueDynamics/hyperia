//! Nemesis8 (`n8`) `run`-mode backend for Hyperia Ghost.
//!
//! When Ghost's configured provider is `n8:<provider>` (e.g. `n8:antigravity`,
//! `n8:codex`, `n8:grok`, `n8:opencode2`), Ghost delegates the user's request
//! to `n8 --danger --provider <provider> [--model <model>] run <prompt>`.
//!
//! The container agent uses its own Hyperia MCP connection to act directly in
//! Hyperia, and delivers its answer back into the active Ghost SSE stream via
//! the `ghost_reply` MCP tool (`POST /api/ghost/reply`), hidden from terminal
//! pasting. If the agent prints its final answer to stdout without calling
//! `ghost_reply`, cleaned stdout is streamed as a fallback.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

static RUN_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_run_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = RUN_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("gh_{nanos:x}_{seq}")
}

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{mpsc, Mutex};

use super::types::GhostEvent;

/// Active `run_id -> SSE sender` registry for `ghost_reply` deliveries.
#[derive(Clone, Default)]
pub struct ReplyHub {
    channels: Arc<Mutex<HashMap<String, (mpsc::UnboundedSender<GhostEvent>, Arc<AtomicBool>)>>>,
}

impl ReplyHub {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn register(
        &self,
        run_id: &str,
        tx: mpsc::UnboundedSender<GhostEvent>,
        replied: Arc<AtomicBool>,
    ) {
        self.channels
            .lock()
            .await
            .insert(run_id.to_string(), (tx, replied));
    }

    pub async fn unregister(&self, run_id: &str) {
        self.channels.lock().await.remove(run_id);
    }

    /// Deliver a reply chunk directly into the active Ghost SSE stream for `run_id`.
    /// Returns `true` if the run was active and received the text.
    pub async fn deliver(&self, run_id: &str, text: String) -> bool {
        let guard = self.channels.lock().await;
        if let Some((tx, replied)) = guard.get(run_id) {
            replied.store(true, Ordering::Relaxed);
            return tx.send(GhostEvent::TextDelta { text }).is_ok();
        }
        false
    }
}

/// Build the `n8` CLI argument list for a Ghost run turn.
pub fn build_n8_run_args(provider: &str, model: &str, prompt: &str) -> Vec<String> {
    let mut args = vec![
        "--danger".to_string(),
        "--provider".to_string(),
        provider.to_string(),
    ];
    let m = model.trim();
    if !m.is_empty() && !m.eq_ignore_ascii_case("default") {
        args.push("--model".to_string());
        args.push(m.to_string());
    }
    args.push("run".to_string());
    args.push(prompt.to_string());
    args
}

/// Wrap the user's message with the Ghost `run_id` reply instruction.
pub fn build_ghost_run_prompt(run_id: &str, user_message: &str) -> String {
    format!(
        "[Hyperia Ghost run_id={run_id}]\n\
         You are answering a request from the Hyperia Ghost chat pane.\n\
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

/// Spawn `n8 --danger --provider <prov> [--model <m>] run <prompt>` and stream
/// status milestones + `ghost_reply` deliveries (or cleaned stdout fallback).
pub fn run_n8_turn(
    hub: ReplyHub,
    provider: String,
    model: String,
    user_message: String,
    stop_requested: Arc<AtomicBool>,
) -> mpsc::UnboundedReceiver<GhostEvent> {
    let (tx, rx) = mpsc::unbounded_channel();
    stop_requested.store(false, Ordering::Relaxed);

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

        let run_id = next_run_id();
        let replied = Arc::new(AtomicBool::new(false));
        hub.register(&run_id, tx.clone(), replied.clone()).await;

        let _ = tx.send(GhostEvent::Status {
            text: format!("Launching n8 ({prov})…"),
        });

        let prompt = build_ghost_run_prompt(&run_id, &user_message);
        let args = build_n8_run_args(&prov, &model, &prompt);

        let mut cmd = tokio::process::Command::new(&n8_bin);
        cmd.args(&args)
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

        // Wait for child exit while honoring Esc stop requests.
        let mut stopped = false;
        let status = loop {
            match child.try_wait() {
                Ok(Some(st)) => break Ok(st),
                Ok(None) => {
                    if stop_requested.load(Ordering::Relaxed) {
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
    fn build_n8_run_args_omits_default_model() {
        assert_eq!(
            build_n8_run_args("antigravity", "default", "hi"),
            vec!["--danger", "--provider", "antigravity", "run", "hi"]
        );
        assert_eq!(
            build_n8_run_args("antigravity", "gemini-helium-low", "hi"),
            vec!["--danger", "--provider", "antigravity", "--model", "gemini-helium-low", "run", "hi"]
        );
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
    async fn reply_hub_delivers_to_active_run_only() {
        let hub = ReplyHub::new();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let replied = Arc::new(AtomicBool::new(false));
        hub.register("gh_test1", tx, replied.clone()).await;

        assert!(hub.deliver("gh_test1", "Done splitting.".into()).await);
        assert!(replied.load(Ordering::Relaxed));
        assert!(!hub.deliver("gh_unknown", "Nope".into()).await);

        let ev = rx.recv().await.unwrap();
        match ev {
            GhostEvent::TextDelta { text } => assert_eq!(text, "Done splitting."),
            other => panic!("unexpected event: {other:?}"),
        }
        hub.unregister("gh_test1").await;
        assert!(!hub.deliver("gh_test1", "Late".into()).await);
    }
}
