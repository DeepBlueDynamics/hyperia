//! Continuous background telemetry watcher for Ferricula / Steve.
//!
//! When Steve is configured (`mode != off` and non-empty URL), polls `/status`,
//! `/identity`, and `/dream/latest` on a fast interval (default 2000ms, override
//! via `HYPERIA_STEVE_POLL_MS`) and emits full diff/snapshot records into:
//! - `~/.hyperia/telemetry/steve-events.jsonl` (durable append-only experiment log)
//! - `TelemetryStore` (live `!monitor` / Control Deck sparklines)
//! - `~/.hyperia/lume/ti/metrics.jsonl` (persistent Lume TI history)
//!
//! Silent (zero HTTP traffic) whenever Steve's mode is `off` or URL is empty.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::ghost::ferricula::{
    append_steve_event, extract_memory_count, fetch_steve_full_snapshot, load_ferricula_config,
    now_ms, SteveSnapshot,
};
use crate::telemetry::{MetricSample, TelemetryStore};

#[derive(Debug, Default, Clone)]
pub struct SteveDiffState {
    pub initialized: bool,
    pub reachable: bool,
    pub memory_count: Option<u64>,
    pub identity: Value,
    pub status: Value,
    pub life: Value,
    pub latest_dream: Value,
    pub last_heartbeat_ms: u64,
}

#[derive(Debug, Clone)]
pub struct SteveDelta {
    pub changed: bool,
    pub reasons: Vec<String>,
    pub memory_delta: Option<i64>,
    pub identity_changed: bool,
    pub life_changed: bool,
    pub dream_changed: bool,
    pub status_changed: bool,
    pub reachability_changed: bool,
}

/// Pure diff function comparing a newly polled `SteveSnapshot` against the
/// previous watcher state. Mutates `prev` to the latest state and returns what
/// changed so every transition (memory creation/deletion, identity/totem shift,
/// inner life / urge / meditation change, dream consolidation, disconnect/recovery)
/// is captured cleanly.
pub fn diff_snapshot(prev: &mut SteveDiffState, snap: &SteveSnapshot) -> SteveDelta {
    let mut reasons: Vec<String> = Vec::new();
    let mut memory_delta: Option<i64> = None;
    let mut identity_changed = false;
    let mut life_changed = false;
    let mut dream_changed = false;
    let mut status_changed = false;
    let mut reachability_changed = false;

    if !prev.initialized {
        prev.initialized = true;
        prev.reachable = snap.reachable;
        prev.memory_count = snap.memory_count;
        prev.identity = snap.identity.clone();
        prev.status = snap.status.clone();
        prev.life = snap.life.clone();
        prev.latest_dream = snap.latest_dream.clone();
        prev.last_heartbeat_ms = snap.ts_ms;
        return SteveDelta {
            changed: true,
            reasons: vec!["baseline_captured".into()],
            memory_delta: None,
            identity_changed: false,
            life_changed: false,
            dream_changed: false,
            status_changed: false,
            reachability_changed: false,
        };
    }

    if prev.reachable != snap.reachable {
        reachability_changed = true;
        reasons.push(if snap.reachable {
            "steve_online".into()
        } else {
            "steve_offline".into()
        });
    }

    if snap.reachable {
        if let (Some(old_c), Some(new_c)) = (prev.memory_count, snap.memory_count) {
            if old_c != new_c {
                let d = (new_c as i64) - (old_c as i64);
                memory_delta = Some(d);
                reasons.push(format!("memory_count:{old_c}->{new_c} ({d:+})"));
            }
        } else if prev.memory_count != snap.memory_count {
            reasons.push(format!(
                "memory_count:{:?}->{:?}",
                prev.memory_count, snap.memory_count
            ));
        }

        if prev.identity != snap.identity {
            identity_changed = true;
            reasons.push("identity_changed".into());
        }
        if prev.life != snap.life {
            life_changed = true;
            reasons.push("life_changed".into());
        }
        if prev.latest_dream != snap.latest_dream {
            dream_changed = true;
            reasons.push("dream_changed".into());
        }
        if prev.status != snap.status && memory_delta.is_none() {
            status_changed = true;
            reasons.push("status_changed".into());
        }

        prev.memory_count = snap.memory_count;
        prev.identity = snap.identity.clone();
        prev.status = snap.status.clone();
        prev.life = snap.life.clone();
        prev.latest_dream = snap.latest_dream.clone();
    }
    prev.reachable = snap.reachable;

    SteveDelta {
        changed: !reasons.is_empty(),
        reasons,
        memory_delta,
        identity_changed,
        life_changed,
        dream_changed,
        status_changed,
        reachability_changed,
    }
}

fn poll_interval() -> Duration {
    let ms = std::env::var("HYPERIA_STEVE_POLL_MS")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(2000)
        .clamp(500, 60_000);
    Duration::from_millis(ms)
}

/// Spawn the background Steve watcher task on the Tokio runtime.
pub fn spawn(telemetry: TelemetryStore) {
    tokio::spawn(async move {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(2))
            .timeout(Duration::from_secs(6))
            .build()
            .unwrap_or_default();
        let interval = poll_interval();
        let mut state = SteveDiffState::default();

        loop {
            let cfg = load_ferricula_config();
            if cfg.mode.allows_talk() && !cfg.url.is_empty() {
                let t0 = Instant::now();
                let snap = fetch_steve_full_snapshot(&client, &cfg).await;
                let latency_ms = t0.elapsed().as_millis() as f64;
                let delta = diff_snapshot(&mut state, &snap);
                let ts = snap.ts_ms;

                let mut samples = Vec::new();
                samples.push(MetricSample {
                    ts_ms: ts,
                    name: "steve.status.latency_ms".into(),
                    unit: "ms".into(),
                    kind: "gauge".into(),
                    value: latency_ms,
                    service: "ferricula:steve".into(),
                    pane_uid: String::new(),
                    attrs: HashMap::new(),
                });
                samples.push(MetricSample {
                    ts_ms: ts,
                    name: "steve.reachable".into(),
                    unit: "bool".into(),
                    kind: "gauge".into(),
                    value: if snap.reachable { 1.0 } else { 0.0 },
                    service: "ferricula:steve".into(),
                    pane_uid: String::new(),
                    attrs: HashMap::new(),
                });
                if let Some(mc) = snap.memory_count {
                    samples.push(MetricSample {
                        ts_ms: ts,
                        name: "steve.status.memory_count".into(),
                        unit: "rows".into(),
                        kind: "gauge".into(),
                        value: mc as f64,
                        service: "ferricula:steve".into(),
                        pane_uid: String::new(),
                        attrs: HashMap::new(),
                    });
                }
                if let Some(md) = delta.memory_delta {
                    samples.push(MetricSample {
                        ts_ms: ts,
                        name: "steve.status.memory_delta".into(),
                        unit: "rows".into(),
                        kind: "sum".into(),
                        value: md as f64,
                        service: "ferricula:steve".into(),
                        pane_uid: String::new(),
                        attrs: HashMap::new(),
                    });
                }
                if delta.identity_changed {
                    samples.push(MetricSample {
                        ts_ms: ts,
                        name: "steve.identity.changed".into(),
                        unit: "events".into(),
                        kind: "sum".into(),
                        value: 1.0,
                        service: "ferricula:steve".into(),
                        pane_uid: String::new(),
                        attrs: HashMap::new(),
                    });
                }
                if delta.life_changed {
                    samples.push(MetricSample {
                        ts_ms: ts,
                        name: "steve.life.changed".into(),
                        unit: "events".into(),
                        kind: "sum".into(),
                        value: 1.0,
                        service: "ferricula:steve".into(),
                        pane_uid: String::new(),
                        attrs: HashMap::new(),
                    });
                }
                if delta.dream_changed {
                    samples.push(MetricSample {
                        ts_ms: ts,
                        name: "steve.dream.changed".into(),
                        unit: "events".into(),
                        kind: "sum".into(),
                        value: 1.0,
                        service: "ferricula:steve".into(),
                        pane_uid: String::new(),
                        attrs: HashMap::new(),
                    });
                }

                crate::lume_cli::append_ti_metrics_disk(&samples);
                telemetry.record_metrics(samples);

                let heartbeat_due = ts.saturating_sub(state.last_heartbeat_ms) >= 30_000;
                if delta.changed || heartbeat_due {
                    if heartbeat_due {
                        state.last_heartbeat_ms = ts;
                    }
                    let op = if delta.changed { "watcher_delta" } else { "watcher_heartbeat" };
                    append_steve_event(&json!({
                        "ts_ms": ts,
                        "op": op,
                        "reachable": snap.reachable,
                        "http_status": snap.http_status,
                        "latency_ms": latency_ms as u64,
                        "memory_count": snap.memory_count,
                        "memory_delta": delta.memory_delta,
                        "reasons": delta.reasons,
                        "identity_changed": delta.identity_changed,
                        "life_changed": delta.life_changed,
                        "dream_changed": delta.dream_changed,
                        "status_changed": delta.status_changed,
                        "identity": snap.identity,
                        "status": snap.status,
                        "life": snap.life,
                        "latest_dream": snap.latest_dream,
                    }));
                }
            } else if state.initialized {
                // Reset baseline cleanly if user turns Steve off and later re-enables.
                state = SteveDiffState::default();
            }

            tokio::time::sleep(interval).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_snap(ts: u64, mem: Option<u64>, identity: Value, dream: Value) -> SteveSnapshot {
        SteveSnapshot {
            ts_ms: ts,
            reachable: true,
            http_status: 200,
            memory_count: mem,
            identity,
            status: json!({ "rows": mem }),
            life: json!({ "meditating": false }),
            latest_dream: dream,
            error: None,
        }
    }

    #[test]
    fn watcher_detects_totem_identity_shift_and_memory_delta() {
        let mut st = SteveDiffState::default();
        let s1 = mk_snap(1000, Some(10), json!({"name": "Steve", "totem": "present"}), json!({"id": 1}));
        let d1 = diff_snapshot(&mut st, &s1);
        assert!(d1.changed);
        assert_eq!(d1.reasons, vec!["baseline_captured"]);

        // Identical poll -> no delta.
        let s2 = mk_snap(3000, Some(10), json!({"name": "Steve", "totem": "present"}), json!({"id": 1}));
        let d2 = diff_snapshot(&mut st, &s2);
        assert!(!d2.changed);

        // Totem disappears + Steve writes 2 new memories + dream updates.
        let s3 = mk_snap(5000, Some(12), json!({"name": "Steve", "totem": "willed_back"}), json!({"id": 2}));
        let d3 = diff_snapshot(&mut st, &s3);
        assert!(d3.changed);
        assert_eq!(d3.memory_delta, Some(2));
        assert!(d3.identity_changed);
        assert!(d3.dream_changed);
        assert!(d3.reasons.iter().any(|r| r.contains("memory_count:10->12")));
        assert!(d3.reasons.iter().any(|r| r == "identity_changed"));
    }

    #[test]
    fn extract_memory_count_handles_json_and_kv_status() {
        assert_eq!(extract_memory_count(&json!({"memory_count": 42})), Some(42));
        assert_eq!(extract_memory_count(&json!({"rows": 17})), Some(17));
        assert_eq!(extract_memory_count(&json!({"raw": "ok\nrows=99 mode=rw\n"})), Some(99));
    }
}
