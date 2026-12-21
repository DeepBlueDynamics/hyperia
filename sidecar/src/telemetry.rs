//! Per-pane telemetry collection: file ops, network traffic, token counts.
//!
//! Data is kept in memory and queryable at window / tab / pane granularity.
//! The bridge pushes events here; the dashboard and MCP tools read them.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Event types
// ---------------------------------------------------------------------------

// Liberal-in-what-we-accept: every variant carries lowercase/short aliases so a
// producer sending "in"/"Out"/"rx"/"write" parses instead of 400ing (an exact-
// casing mismatch caused a 7.5k-reject storm from the n8 pusher on 2026-08-20 —
// never again). Serialization stays canonical.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum TelemetryEvent {
    #[serde(alias = "fileop", alias = "file_op", alias = "file")]
    FileOp {
        path: String,
        op: FileOp,
        bytes: Option<u64>,
    },
    #[serde(alias = "network", alias = "net")]
    Network {
        direction: NetDirection,
        host: String,
        bytes: u64,
    },
    #[serde(alias = "tokens", alias = "token")]
    Tokens {
        input: u64,
        output: u64,
        cache: u64,
        model: String,
    },
    /// One successful file edit from an agent's edit tool (n8 nuts_edit/replace/write).
    #[serde(alias = "edit")]
    Edit {
        path: String,
        #[serde(default)]
        tool: String,
        #[serde(default)]
        lines_added: u64,
        #[serde(default)]
        lines_removed: u64,
        #[serde(default)]
        substitutions: u64,
        #[serde(default)]
        regions: Vec<EditRegion>,
        bytes_before: Option<u64>,
        bytes_after: Option<u64>,
    },
}

/// 1-based, inclusive line range touched by an edit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EditRegion {
    pub start_line: u64,
    pub end_line: u64,
}

/// Producers cap regions at 20; enforce it here too so one event can't bloat the rings.
pub const MAX_EDIT_REGIONS: usize = 20;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum FileOp {
    #[serde(alias = "create")]
    Create,
    #[serde(alias = "write")]
    Write,
    #[serde(alias = "delete")]
    Delete,
    #[serde(alias = "rename")]
    Rename,
    #[serde(alias = "read")]
    Read,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum NetDirection {
    #[serde(alias = "In", alias = "in", alias = "inbound", alias = "rx", alias = "Rx", alias = "RX")]
    Inbound,
    #[serde(alias = "Out", alias = "out", alias = "outbound", alias = "tx", alias = "Tx", alias = "TX")]
    Outbound,
}

// ---------------------------------------------------------------------------
// Per-pane accumulator
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize)]
pub struct PaneMetrics {
    pub file_creates: u64,
    pub file_writes: u64,
    pub file_deletes: u64,
    pub file_renames: u64,
    pub file_reads: u64,
    pub file_bytes_written: u64,
    pub file_edits: u64,
    pub lines_added: u64,
    pub lines_removed: u64,
    /// Most recent edit, for a per-pane "editing X, lines a–b, +N −M" line.
    pub last_edit: Option<TelemetryEvent>,
    pub net_inbound_bytes: u64,
    pub net_outbound_bytes: u64,
    pub net_hosts: Vec<String>,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub tokens_cache: u64,
    pub events: Vec<TelemetryEvent>,
}

impl PaneMetrics {
    fn record(&mut self, event: TelemetryEvent) {
        match &event {
            TelemetryEvent::FileOp { op, bytes, .. } => {
                match op {
                    FileOp::Create => self.file_creates += 1,
                    FileOp::Write => {
                        self.file_writes += 1;
                        self.file_bytes_written += bytes.unwrap_or(0);
                    }
                    FileOp::Delete => self.file_deletes += 1,
                    FileOp::Rename => self.file_renames += 1,
                    FileOp::Read => self.file_reads += 1,
                }
            }
            TelemetryEvent::Network { direction, host, bytes } => {
                match direction {
                    NetDirection::Inbound => self.net_inbound_bytes += *bytes,
                    NetDirection::Outbound => self.net_outbound_bytes += *bytes,
                }
                if !self.net_hosts.contains(host) {
                    self.net_hosts.push(host.clone());
                }
            }
            TelemetryEvent::Tokens { input, output, cache, .. } => {
                self.tokens_in += input;
                self.tokens_out += output;
                self.tokens_cache += cache;
            }
            TelemetryEvent::Edit { lines_added, lines_removed, .. } => {
                self.file_edits += 1;
                self.lines_added += lines_added;
                self.lines_removed += lines_removed;
                self.last_edit = Some(event.clone());
            }
        }
        // Bounded per-pane history (was unbounded — leak).
        if self.events.len() >= 100 {
            self.events.remove(0);
        }
        self.events.push(event);
    }
}

/// One event with the context the LIVE STREAM needs: when + which pane.
/// (Per-pane `events` vectors lack both, so the window rollup couldn't build
/// an ordered cross-pane feed — the dashboard's stream card sat empty.)
#[derive(Debug, Clone)]
pub struct RecordedEvent {
    pub ts_ms: u64,
    pub pane_uid: String,
    pub event: TelemetryEvent,
}

// ---------------------------------------------------------------------------
// Store
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize)]
pub struct WindowMetrics {
    /// Pane UID → metrics
    pub panes: HashMap<String, PaneMetrics>,
    pub enabled: bool,
    /// Cross-pane recent-events ring (cap 200) feeding the live stream.
    #[serde(skip)]
    pub recent: std::collections::VecDeque<RecordedEvent>,
    /// FileOp-only ring (cap FILE_RING). Kept separate because the Network tick flood
    /// evicts rare FileOps from `recent` within minutes — the dashboard's file
    /// matrix reads this and survives page reloads.
    #[serde(skip)]
    pub recent_files: std::collections::VecDeque<RecordedEvent>,
}

struct JournalWriter {
    path: std::path::PathBuf,
    file: Option<std::fs::File>,
    line_count: usize,
}

impl JournalWriter {
    fn open(path: std::path::PathBuf, line_count: usize) -> Self {
        Self {
            path,
            file: None,
            line_count,
        }
    }

    fn append_line(&mut self, line: &str) {
        use std::io::Write;
        if self.file.is_none() {
            if let Some(dir) = self.path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            self.file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
                .ok();
        }
        if let Some(f) = &mut self.file {
            if writeln!(f, "{line}").is_ok() {
                self.line_count += 1;
            } else {
                // Reopen on next write if handle failed.
                self.file = None;
            }
        }
        if self.line_count >= JOURNAL_MAX * 2 {
            self.compact();
        }
    }

    fn compact(&mut self) {
        self.file = None;
        let Ok(text) = std::fs::read_to_string(&self.path) else {
            self.line_count = 0;
            return;
        };
        let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        let keep_count = JOURNAL_MAX / 2;
        if lines.len() <= keep_count {
            self.line_count = lines.len();
            return;
        }
        let kept = &lines[lines.len() - keep_count..];
        let body = kept.join("\n") + "\n";
        let tmp = self.path.with_extension("jsonl.tmp");
        if std::fs::write(&tmp, body).is_ok() && std::fs::rename(&tmp, &self.path).is_ok() {
            self.line_count = kept.len();
        } else {
            let _ = std::fs::remove_file(&tmp);
            self.line_count = lines.len();
        }
    }
}

#[derive(Clone)]
pub struct TelemetryStore {
    inner: Arc<Mutex<WindowMetrics>>,
    /// Path → last pane that touched it (any file event). Outlives the event
    /// rings so the dashboard editor can open what agents worked on.
    touched: Arc<Mutex<HashMap<String, String>>>,
    /// File events journal (jsonl), so a sidecar restart doesn't empty the
    /// dashboard's file view. None in tests. Separate mutex so disk I/O never
    /// blocks `inner` lock holders.
    journal: Option<Arc<Mutex<JournalWriter>>>,
    /// OTLP numeric metric samples ring (cap MAX_METRIC_SAMPLES).
    metrics: Arc<Mutex<std::collections::VecDeque<MetricSample>>>,
}

const MAX_METRIC_SAMPLES: usize = 4000;

/// One numeric metric datapoint ingested via OTLP `/otel/v1/metrics` or local probes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MetricSample {
    pub ts_ms: u64,
    pub name: String,
    #[serde(default)]
    pub unit: String,
    #[serde(default)]
    pub kind: String,
    pub value: f64,
    #[serde(default)]
    pub service: String,
    #[serde(default)]
    pub pane_uid: String,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub attrs: HashMap<String, String>,
}

/// Filter parameters for querying stored numeric metrics.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct MetricQuery {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub service: Option<String>,
    #[serde(default)]
    pub pane: Option<String>,
    #[serde(default)]
    pub since_ms: Option<u64>,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MetricSeriesSummary {
    pub name: String,
    pub unit: String,
    pub service: String,
    pub count: usize,
    pub latest: f64,
    pub min: f64,
    pub max: f64,
    pub avg: f64,
    pub latest_ts_ms: u64,
    /// Up to the last 32 numeric values in chronological order (sparkline-ready).
    pub series: Vec<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MetricQueryResult {
    pub total_stored: usize,
    pub matched: usize,
    pub series: Vec<MetricSeriesSummary>,
    pub samples: Vec<MetricSample>,
}

const MAX_TOUCHED: usize = 5000;
/// File events kept in memory (and reloaded from the journal at start).
const FILE_RING: usize = 1500;
/// Journal lines kept on disk; trimmed to half at start when over.
const JOURNAL_MAX: usize = 20_000;

impl TelemetryStore {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(WindowMetrics {
                panes: HashMap::new(),
                enabled: true,
                recent: std::collections::VecDeque::new(),
                recent_files: std::collections::VecDeque::new(),
            })),
            touched: Arc::new(Mutex::new(HashMap::new())),
            journal: None,
            metrics: Arc::new(Mutex::new(std::collections::VecDeque::new())),
        }
    }

    /// A store that journals file events to `path` and reloads them now.
    pub fn persistent(path: std::path::PathBuf) -> Self {
        let mut s = Self::new();
        let line_count = s.load_journal(&path);
        s.journal = Some(Arc::new(Mutex::new(JournalWriter::open(path, line_count))));
        s
    }

    fn load_journal(&mut self, path: &std::path::Path) -> usize {
        let Ok(text) = std::fs::read_to_string(path) else { return 0 };
        let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        let mut store = self.inner.lock().unwrap();
        let mut touched = self.touched.lock().unwrap();
        for line in &lines {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
            let (Some(ts_ms), Some(pane)) = (v["ts"].as_u64(), v["pane_uid"].as_str()) else { continue };
            let Ok(event) = serde_json::from_value::<TelemetryEvent>(v["event"].clone()) else { continue };
            if let TelemetryEvent::FileOp { path, .. } | TelemetryEvent::Edit { path, .. } = &event {
                touched.insert(path.clone(), pane.to_string());
            }
            if store.recent_files.len() >= FILE_RING {
                store.recent_files.pop_front();
            }
            store.recent_files.push_back(RecordedEvent { ts_ms, pane_uid: pane.to_string(), event });
        }
        if touched.len() > MAX_TOUCHED {
            touched.clear();
        }
        if lines.len() > JOURNAL_MAX {
            let kept = &lines[lines.len() - JOURNAL_MAX / 2..];
            let keep = kept.join("\n") + "\n";
            let _ = std::fs::write(path, keep);
            return kept.len();
        }
        lines.len()
    }

    fn journal_line(&self, line: &str) {
        let Some(writer) = &self.journal else { return };
        if let Ok(mut w) = writer.lock() {
            w.append_line(line);
        }
    }

    /// Record an event for a pane.
    pub fn record(&self, pane_uid: &str, mut event: TelemetryEvent) {
        if let TelemetryEvent::Edit { regions, .. } = &mut event {
            regions.truncate(MAX_EDIT_REGIONS);
        }
        let mut store = self.inner.lock().unwrap();
        if !store.enabled {
            return;
        }
        if let TelemetryEvent::FileOp { path, .. } | TelemetryEvent::Edit { path, .. } = &event {
            let mut t = self.touched.lock().unwrap();
            if t.len() >= MAX_TOUCHED && !t.contains_key(path) {
                t.clear();
            }
            t.insert(path.clone(), pane_uid.to_string());
        }
        // Feed the cross-pane live-stream ring (with time + pane context).
        let ts_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        if store.recent.len() >= 200 {
            store.recent.pop_front();
        }
        store.recent.push_back(RecordedEvent {
            ts_ms,
            pane_uid: pane_uid.to_string(),
            event: event.clone(),
        });
        let journal_payload = if matches!(event, TelemetryEvent::FileOp { .. } | TelemetryEvent::Edit { .. }) {
            if store.recent_files.len() >= FILE_RING {
                store.recent_files.pop_front();
            }
            store.recent_files.push_back(RecordedEvent {
                ts_ms,
                pane_uid: pane_uid.to_string(),
                event: event.clone(),
            });
            self.journal.as_ref().map(|_| {
                serde_json::json!({"ts": ts_ms, "pane_uid": pane_uid, "event": &event}).to_string()
            })
        } else {
            None
        };
        store
            .panes
            .entry(pane_uid.to_string())
            .or_default()
            .record(event);
        drop(store);
        if let Some(line) = journal_payload {
            self.journal_line(&line);
        }
    }
    /// Toggle collection on/off. Returns new state.
    pub fn set_enabled(&self, enabled: bool) -> bool {
        let mut store = self.inner.lock().unwrap();
        store.enabled = enabled;
        enabled
    }

    /// The pane that last touched `path`, if any agent file event named it.
    pub fn toucher(&self, path: &str) -> Option<String> {
        self.touched.lock().unwrap().get(path).cloned()
    }

    pub fn is_enabled(&self) -> bool {
        self.inner.lock().unwrap().enabled
    }

    /// Snapshot of a single pane.
    pub fn pane_snapshot(&self, pane_uid: &str) -> Option<PaneMetrics> {
        let store = self.inner.lock().unwrap();
        store.panes.get(pane_uid).cloned()
    }

    /// Aggregate across all panes (window-level).
    pub fn window_snapshot(&self) -> WindowMetrics {
        self.inner.lock().unwrap().clone()
    }

    /// Reset all counters.
    pub fn reset(&self) {
        let mut store = self.inner.lock().unwrap();
        store.panes.clear();
        store.recent.clear();
        store.recent_files.clear();
        drop(store);
        self.metrics.lock().unwrap().clear();
    }

    /// Record a batch of numeric OTLP metric samples.
    pub fn record_metrics(&self, samples: Vec<MetricSample>) -> usize {
        if samples.is_empty() || !self.is_enabled() {
            return 0;
        }
        let mut ring = self.metrics.lock().unwrap();
        let n = samples.len();
        for s in samples {
            if ring.len() >= MAX_METRIC_SAMPLES {
                ring.pop_front();
            }
            ring.push_back(s);
        }
        n
    }

    /// Query stored numeric metrics with optional name/service/pane/time filters
    /// and return both aggregated sparkline-ready series and raw samples.
    pub fn query_metrics(&self, q: &MetricQuery) -> MetricQueryResult {
        let ring = self.metrics.lock().unwrap();
        let total_stored = ring.len();
        let name_q = q.name.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(|s| s.to_ascii_lowercase());
        let svc_q = q.service.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(|s| s.to_ascii_lowercase());
        let pane_q = q.pane.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let limit = q.limit.unwrap_or(200).clamp(1, 1000);

        let matched_all: Vec<&MetricSample> = ring
            .iter()
            .filter(|s| {
                if let Some(since) = q.since_ms {
                    if s.ts_ms < since {
                        return false;
                    }
                }
                if let Some(ref nf) = name_q {
                    if !s.name.to_ascii_lowercase().contains(nf.as_str()) {
                        return false;
                    }
                }
                if let Some(ref sf) = svc_q {
                    if !s.service.to_ascii_lowercase().contains(sf.as_str()) {
                        return false;
                    }
                }
                if let Some(pf) = pane_q {
                    if s.pane_uid != pf && !s.pane_uid.starts_with(pf) {
                        return false;
                    }
                }
                true
            })
            .collect();

        let matched = matched_all.len();
        let mut grouped: HashMap<(String, String), Vec<&MetricSample>> = HashMap::new();
        for s in &matched_all {
            grouped.entry((s.name.clone(), s.service.clone())).or_default().push(*s);
        }
        let mut series: Vec<MetricSeriesSummary> = grouped
            .into_iter()
            .map(|((name, service), pts)| {
                let mut min = f64::INFINITY;
                let mut max = f64::NEG_INFINITY;
                let mut sum = 0.0;
                for p in &pts {
                    if p.value < min { min = p.value; }
                    if p.value > max { max = p.value; }
                    sum += p.value;
                }
                let latest_pt = pts.last().unwrap();
                let count = pts.len();
                let tail_start = count.saturating_sub(32);
                let vals: Vec<f64> = pts[tail_start..].iter().map(|p| p.value).collect();
                MetricSeriesSummary {
                    name,
                    unit: latest_pt.unit.clone(),
                    service,
                    count,
                    latest: latest_pt.value,
                    min: if min.is_finite() { min } else { 0.0 },
                    max: if max.is_finite() { max } else { 0.0 },
                    avg: if count > 0 { sum / count as f64 } else { 0.0 },
                    latest_ts_ms: latest_pt.ts_ms,
                    series: vals,
                }
            })
            .collect();
        series.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.service.cmp(&b.service)));

        let sample_start = matched.saturating_sub(limit);
        let samples: Vec<MetricSample> = matched_all[sample_start..].iter().map(|s| (*s).clone()).collect();

        MetricQueryResult {
            total_stored,
            matched,
            series,
            samples,
        }
    }


    /// JSON snapshot at requested level.
    pub fn snapshot_json(&self, level: &str, pane_uid: Option<&str>) -> serde_json::Value {
        let store = self.inner.lock().unwrap();
        match level {
            "pane" => {
                if let Some(uid) = pane_uid {
                    serde_json::to_value(store.panes.get(uid)).unwrap_or(serde_json::json!(null))
                } else {
                    serde_json::to_value(&store.panes).unwrap_or(serde_json::json!({}))
                }
            }
            "window" => {
                // Aggregate across all panes
                let mut agg = PaneMetrics::default();
                for pm in store.panes.values() {
                    agg.file_creates += pm.file_creates;
                    agg.file_writes += pm.file_writes;
                    agg.file_deletes += pm.file_deletes;
                    agg.file_renames += pm.file_renames;
                    agg.file_reads += pm.file_reads;
                    agg.file_bytes_written += pm.file_bytes_written;
                    agg.file_edits += pm.file_edits;
                    agg.lines_added += pm.lines_added;
                    agg.lines_removed += pm.lines_removed;
                    agg.net_inbound_bytes += pm.net_inbound_bytes;
                    agg.net_outbound_bytes += pm.net_outbound_bytes;
                    agg.tokens_in += pm.tokens_in;
                    agg.tokens_out += pm.tokens_out;
                    agg.tokens_cache += pm.tokens_cache;
                    // Hosts were never merged — window-level net_hosts sat empty.
                    for h in &pm.net_hosts {
                        if !h.is_empty() && !agg.net_hosts.contains(h) {
                            agg.net_hosts.push(h.clone());
                        }
                    }
                }
                let mut out = serde_json::to_value(&agg).unwrap_or(serde_json::json!({}));
                // Live stream: the cross-pane ring, flattened with ts + pane_uid.
                let events: Vec<serde_json::Value> = store
                    .recent
                    .iter()
                    .map(|re| {
                        let mut ev = serde_json::to_value(&re.event).unwrap_or(serde_json::json!({}));
                        if let Some(obj) = ev.as_object_mut() {
                            obj.insert("ts".into(), serde_json::json!(re.ts_ms));
                            obj.insert("pane_uid".into(), serde_json::json!(re.pane_uid));
                        }
                        ev
                    })
                    .collect();
                let file_events: Vec<serde_json::Value> = store
                    .recent_files
                    .iter()
                    .map(|re| {
                        let mut ev = serde_json::to_value(&re.event).unwrap_or(serde_json::json!({}));
                        if let Some(obj) = ev.as_object_mut() {
                            obj.insert("ts".into(), serde_json::json!(re.ts_ms));
                            obj.insert("pane_uid".into(), serde_json::json!(re.pane_uid));
                        }
                        ev
                    })
                    .collect();
                if let Some(obj) = out.as_object_mut() {
                    obj.insert("events".into(), serde_json::Value::Array(events));
                    obj.insert("file_events".into(), serde_json::Value::Array(file_events));
                }
                out
            }
            _ => serde_json::json!({"error": "level must be 'pane' or 'window'"}),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_event_parses_and_accumulates() {
        let body = r#"{"kind":"Edit","path":"/workspace/a.py","tool":"nuts_edit","lines_added":12,"lines_removed":3,"substitutions":0,"regions":[{"start_line":40,"end_line":61}],"bytes_before":8193,"bytes_after":8410}"#;
        let ev: TelemetryEvent = serde_json::from_str(body).unwrap();
        let store = TelemetryStore::new();
        store.record("p1", ev);
        let pm = store.pane_snapshot("p1").unwrap();
        assert_eq!((pm.file_edits, pm.lines_added, pm.lines_removed), (1, 12, 3));
        assert!(matches!(pm.last_edit, Some(TelemetryEvent::Edit { .. })));
        assert_eq!(store.window_snapshot().recent_files.len(), 1);
    }

    #[test]
    fn edit_minimal_body_and_region_cap() {
        let regions: Vec<String> = (1..=30).map(|i| format!(r#"{{"start_line":{i},"end_line":{i}}}"#)).collect();
        let body = format!(r#"{{"kind":"edit","path":"x","regions":[{}]}}"#, regions.join(","));
        let store = TelemetryStore::new();
        store.record("p", serde_json::from_str(&body).unwrap());
        match store.pane_snapshot("p").unwrap().last_edit {
            Some(TelemetryEvent::Edit { regions, .. }) => assert_eq!(regions.len(), MAX_EDIT_REGIONS),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn edit_parses_inside_the_ingest_envelope() {
        // Mirrors post_telemetry_event's flattened {pane_uid, ...event} body.
        #[derive(serde::Deserialize)]
        struct Envelope {
            pane_uid: String,
            #[serde(flatten)]
            event: TelemetryEvent,
        }
        let body = r#"{"pane_uid":"abc","kind":"Edit","path":"f","tool":"nuts_replace","substitutions":4,"regions":[{"start_line":1,"end_line":2}]}"#;
        let env: Envelope = serde_json::from_str(body).unwrap();
        assert_eq!(env.pane_uid, "abc");
        assert!(matches!(env.event, TelemetryEvent::Edit { substitutions: 4, .. }));
    }

    #[test]
    fn journal_survives_a_restart() {
        let p = std::env::temp_dir().join(format!("telem-journal-{}.jsonl", std::process::id()));
        let _ = std::fs::remove_file(&p);
        let a = TelemetryStore::persistent(p.clone());
        a.record("pane-1", TelemetryEvent::FileOp { path: "C:/w/a.rs".into(), op: FileOp::Write, bytes: Some(3) });
        a.record("pane-1", TelemetryEvent::Network { direction: NetDirection::Inbound, host: "h".into(), bytes: 1 });
        let b = TelemetryStore::persistent(p.clone());
        let _ = std::fs::remove_file(&p);
        assert_eq!(b.toucher("C:/w/a.rs").as_deref(), Some("pane-1"));
        let snap = b.snapshot_json("window", None);
        assert_eq!(snap["file_events"].as_array().map(|v| v.len()), Some(1));
    }

}
