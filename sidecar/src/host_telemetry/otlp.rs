//! OTLP/HTTP JSON receiver for Claude Code's OpenTelemetry.
//!
//! Hyperia injects OTEL_EXPORTER_OTLP_ENDPOINT=http://127.0.0.1:<port>/otel
//! and OTEL_RESOURCE_ATTRIBUTES=hyperia.pane=<uid> into every pane, so a
//! Claude in a pane exports here. Same open-on-loopback posture as
//! /api/telemetry/event. Mapping:
//!   api_request            → local Tokens (not forwarded: n8 token schema TBD)
//!   tool_result (file edit) → local Edit + n8 `edit` event
//! Everything else is ignored, and prompt or tool content is never logged.

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use serde_json::{json, Map, Value};

use crate::dashboard::DashboardState;
use crate::telemetry::{FileOp, MetricSample, TelemetryEvent};

const EDIT_TOOLS: [&str; 4] = ["Edit", "Write", "MultiEdit", "NotebookEdit"];
const READ_TOOLS: [&str; 1] = ["Read"];

/// One mapped OTLP record: what to record locally, and what (if anything) to
/// forward to n8.
#[derive(Debug)]
pub(crate) struct Mapped {
    pub pane: String,
    pub local: TelemetryEvent,
    pub forward: Option<Value>,
}

/// OTLP AnyValue → plain JSON. intValue arrives as a string in the JSON encoding.
fn any_value(v: &Value) -> Value {
    if let Some(s) = v.get("stringValue") {
        return s.clone();
    }
    if let Some(i) = v.get("intValue") {
        return match i {
            Value::String(s) => s.parse::<i64>().map(Value::from).unwrap_or(Value::Null),
            other => other.clone(),
        };
    }
    for k in ["doubleValue", "boolValue"] {
        if let Some(x) = v.get(k) {
            return x.clone();
        }
    }
    Value::Null
}

fn attrs(list: Option<&Value>) -> Map<String, Value> {
    let mut out = Map::new();
    for kv in list.and_then(Value::as_array).into_iter().flatten() {
        if let (Some(k), Some(v)) = (kv.get("key").and_then(Value::as_str), kv.get("value")) {
            out.insert(k.to_string(), any_value(v));
        }
    }
    out
}

fn num(m: &Map<String, Value>, k: &str) -> u64 {
    match m.get(k) {
        Some(Value::Number(n)) => n.as_u64().or_else(|| n.as_f64().map(|f| f.max(0.0) as u64)).unwrap_or(0),
        Some(Value::String(s)) => s.trim().parse::<f64>().map(|f| f.max(0.0) as u64).unwrap_or(0),
        _ => 0,
    }
}

fn text<'a>(m: &'a Map<String, Value>, k: &str) -> Option<&'a str> {
    m.get(k).and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// Event name: `event.name` attribute, the record's eventName, or its body;
/// with any `claude_code.` prefix removed.
fn event_name(rec: &Value, a: &Map<String, Value>) -> String {
    let raw = text(a, "event.name")
        .map(str::to_string)
        .or_else(|| rec.get("eventName").and_then(Value::as_str).map(str::to_string))
        .or_else(|| rec.get("body").map(any_value).and_then(|v| v.as_str().map(str::to_string)))
        .unwrap_or_default();
    raw.strip_prefix("claude_code.").unwrap_or(&raw).to_string()
}

/// The file a tool call targeted, from its parameters (a JSON string when
/// OTEL_LOG_TOOL_DETAILS=1) or its input.
fn tool_path(a: &Map<String, Value>) -> Option<String> {
    for key in ["tool_parameters", "tool_input"] {
        let parsed = match a.get(key) {
            Some(Value::String(s)) => serde_json::from_str::<Value>(s).ok(),
            Some(v @ Value::Object(_)) => Some(v.clone()),
            _ => None,
        };
        if let Some(p) = parsed {
            for f in ["file_path", "notebook_path", "path"] {
                if let Some(s) = p.get(f).and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    return Some(s.to_string());
                }
            }
        }
    }
    None
}

/// Extract the file path from a mapped telemetry event.
fn path_of(ev: &TelemetryEvent) -> Option<&str> {
    match ev {
        TelemetryEvent::Edit { path, .. } | TelemetryEvent::FileOp { path, .. } => Some(path),
        _ => None,
    }
}

fn truthy(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s.eq_ignore_ascii_case("true"),
        None => true, // older exporters omit it on success
        _ => false,
    }
}

pub(crate) fn map_logs(body: &Value) -> Vec<Mapped> {
    let mut out = Vec::new();
    for rl in body.get("resourceLogs").and_then(Value::as_array).into_iter().flatten() {
        let res = attrs(rl.get("resource").and_then(|r| r.get("attributes")));
        let Some(pane) = text(&res, "hyperia.pane").map(str::to_string) else { continue };
        for sl in rl.get("scopeLogs").and_then(Value::as_array).into_iter().flatten() {
            for rec in sl.get("logRecords").and_then(Value::as_array).into_iter().flatten() {
                let a = attrs(rec.get("attributes"));
                match event_name(rec, &a).as_str() {
                    "api_request" => out.push(Mapped {
                        pane: pane.clone(),
                        local: TelemetryEvent::Tokens {
                            input: num(&a, "input_tokens"),
                            output: num(&a, "output_tokens"),
                            cache: num(&a, "cache_read_tokens") + num(&a, "cache_creation_tokens"),
                            model: text(&a, "model").unwrap_or("").to_string(),
                        },
                        forward: None,
                    }),
                    "tool_result" => {
                        let Some(tool) = text(&a, "tool_name") else { continue };
                        if !truthy(a.get("success")) {
                            continue;
                        }
                        let Some(path) = tool_path(&a) else { continue };
                        if READ_TOOLS.contains(&tool) {
                            out.push(Mapped {
                                pane: pane.clone(),
                                local: TelemetryEvent::FileOp {
                                    path: path.clone(),
                                    op: FileOp::Read,
                                    bytes: None,
                                },
                                forward: Some(json!({"kind": "fs", "path": path, "kind_detail": "read"})),
                            });
                        } else if EDIT_TOOLS.contains(&tool) {
                            let tool = format!("claude_code:{tool}");
                            out.push(Mapped {
                                pane: pane.clone(),
                                local: TelemetryEvent::Edit {
                                    path: path.clone(),
                                    tool: tool.clone(),
                                    lines_added: 0,
                                    lines_removed: 0,
                                    substitutions: 0,
                                    regions: Vec::new(),
                                    bytes_before: None,
                                    bytes_after: None,
                                },
                                forward: Some(json!({"kind": "edit", "tool": tool, "path": path,
                                    "lines_added": 0, "lines_removed": 0, "substitutions": 0, "regions": []})),
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    out
}

/// OTLP over http/protobuf isn't supported: we inject http/json.
fn check_json(headers: &HeaderMap) -> Result<(), (StatusCode, String)> {
    let ct = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("").to_ascii_lowercase();
    if ct.is_empty() || ct.contains("json") {
        Ok(())
    } else {
        Err((
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            format!("Hyperia's OTLP receiver takes http/json only (got {ct}); set OTEL_EXPORTER_OTLP_PROTOCOL=http/json"),
        ))
    }
}

/// POST /otel/v1/logs
pub async fn post_logs(State(state): State<DashboardState>, headers: HeaderMap, body: Bytes) -> (StatusCode, String) {
    if let Err(e) = check_json(&headers) {
        return e;
    }
    let Ok(v) = serde_json::from_slice::<Value>(&body) else {
        return (StatusCode::BAD_REQUEST, "Bad OTLP JSON".into());
    };
    for m in map_logs(&v) {
        if let Some(path) = path_of(&m.local) {
            crate::host_telemetry::note_otel_file(&m.pane, path);
        }
        if let Some(f) = m.forward {
            crate::host_telemetry::forward::enqueue(&m.pane, f);
        }
        state.telemetry.record(&m.pane, m.local);
    }
    (StatusCode::OK, "{}".into())
}

/// POST /otel/v1/metrics — accepted so the exporter stays healthy.
// TODO: claude_code.lines_of_code.count (type=added|removed) could feed
// per-pane line totals once its temporality (delta vs cumulative) is pinned;
// it has no file path, so it must not be turned into per-file edits.
fn dp_value(dp: &Value) -> Option<f64> {
    if let Some(v) = dp.get("asDouble") {
        if let Some(f) = v.as_f64() {
            return Some(f);
        }
        if let Some(s) = v.as_str() {
            if let Ok(f) = s.trim().parse::<f64>() {
                return Some(f);
            }
        }
    }
    if let Some(v) = dp.get("asInt") {
        if let Some(i) = v.as_i64() {
            return Some(i as f64);
        }
        if let Some(f) = v.as_f64() {
            return Some(f);
        }
        if let Some(s) = v.as_str() {
            if let Ok(f) = s.trim().parse::<f64>() {
                return Some(f);
            }
        }
    }
    None
}

fn dp_ts_ms(dp: &Value) -> u64 {
    let raw = dp.get("timeUnixNano").or_else(|| dp.get("startTimeUnixNano"));
    let nanos: Option<u128> = match raw {
        Some(Value::String(s)) => s.trim().parse::<u128>().ok(),
        Some(Value::Number(n)) => n.as_u64().map(|v| v as u128),
        _ => None,
    };
    if let Some(ns) = nanos {
        return (ns / 1_000_000) as u64;
    }
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn stringify_attrs(m: &Map<String, Value>) -> std::collections::HashMap<String, String> {
    m.iter()
        .filter_map(|(k, v)| match v {
            Value::String(s) => Some((k.clone(), s.clone())),
            Value::Number(n) => Some((k.clone(), n.to_string())),
            Value::Bool(b) => Some((k.clone(), b.to_string())),
            _ => None,
        })
        .collect()
}

/// Parse OTLP HTTP/JSON `resourceMetrics` into numeric `MetricSample` rows
/// (gauges, sums, histograms) preserving `service.name`, `hyperia.pane`, and
/// datapoint attributes.
pub(crate) fn map_metrics(body: &Value) -> Vec<MetricSample> {
    let mut out = Vec::new();
    for rm in body.get("resourceMetrics").and_then(Value::as_array).into_iter().flatten() {
        let res = attrs(rm.get("resource").and_then(|r| r.get("attributes")));
        let service = text(&res, "service.name")
            .or_else(|| text(&res, "container.name"))
            .unwrap_or("unknown")
            .to_string();
        let pane_uid = text(&res, "hyperia.pane").unwrap_or("").to_string();
        for sm in rm.get("scopeMetrics").and_then(Value::as_array).into_iter().flatten() {
            for metric in sm.get("metrics").and_then(Value::as_array).into_iter().flatten() {
                let Some(name) = metric.get("name").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
                    continue;
                };
                let unit = metric.get("unit").and_then(Value::as_str).unwrap_or("").to_string();
                for (kind, key) in [("gauge", "gauge"), ("sum", "sum")] {
                    if let Some(dps) = metric.get(key).and_then(|g| g.get("dataPoints")).and_then(Value::as_array) {
                        for dp in dps {
                            let Some(value) = dp_value(dp) else { continue };
                            let da = attrs(dp.get("attributes"));
                            out.push(MetricSample {
                                ts_ms: dp_ts_ms(dp),
                                name: name.to_string(),
                                unit: unit.clone(),
                                kind: kind.to_string(),
                                value,
                                service: service.clone(),
                                pane_uid: pane_uid.clone(),
                                attrs: stringify_attrs(&da),
                            });
                        }
                    }
                }
                if let Some(dps) = metric.get("histogram").and_then(|h| h.get("dataPoints")).and_then(Value::as_array) {
                    for dp in dps {
                        let sum = dp.get("sum").and_then(Value::as_f64);
                        let count = match dp.get("count") {
                            Some(Value::Number(n)) => n.as_u64(),
                            Some(Value::String(s)) => s.trim().parse::<u64>().ok(),
                            _ => None,
                        };
                        let value = match (sum, count) {
                            (Some(s), Some(c)) if c > 0 => s / c as f64,
                            (Some(s), _) => s,
                            (None, Some(c)) => c as f64,
                            (None, None) => continue,
                        };
                        let da = attrs(dp.get("attributes"));
                        out.push(MetricSample {
                            ts_ms: dp_ts_ms(dp),
                            name: name.to_string(),
                            unit: unit.clone(),
                            kind: "histogram".to_string(),
                            value,
                            service: service.clone(),
                            pane_uid: pane_uid.clone(),
                            attrs: stringify_attrs(&da),
                        });
                    }
                }
            }
        }
    }
    out
}

/// POST /otel/v1/metrics — ingest OTLP/HTTP JSON metrics into `TelemetryStore`.
pub async fn post_metrics(
    State(state): State<DashboardState>,
    headers: HeaderMap,
    body: Bytes,
) -> (StatusCode, String) {
    if let Err(e) = check_json(&headers) {
        return e;
    }
    let Ok(v) = serde_json::from_slice::<Value>(&body) else {
        return (StatusCode::BAD_REQUEST, "Bad OTLP metrics JSON".into());
    };
    let samples = map_metrics(&v);
    crate::lume_cli::append_ti_metrics_disk(&samples);
    let ingested = state.telemetry.record_metrics(samples);
    (StatusCode::OK, json!({"ingested": ingested}).to_string())
}

/// Extract span duration metrics and durable trace rows from an OTLP/HTTP JSON
/// `ExportTraceServiceRequest` (`resourceSpans`).
pub fn map_traces(v: &Value) -> (Vec<Value>, Vec<crate::telemetry::MetricSample>) {
    let mut rows = Vec::new();
    let mut samples = Vec::new();
    let Some(rspans) = v.get("resourceSpans").and_then(|x| x.as_array()) else {
        return (rows, samples);
    };
    for rs in rspans {
        let ra = attrs(rs.get("resource").and_then(|r| r.get("attributes")));
        let service = text(&ra, "service.name").unwrap_or("unknown").to_string();
        let pane_uid = text(&ra, "hyperia.pane_uid")
            .or_else(|| text(&ra, "pane.uid"))
            .unwrap_or("")
            .to_string();
        let Some(sspans) = rs.get("scopeSpans").and_then(|x| x.as_array()) else {
            continue;
        };
        for ss in sspans {
            let Some(spans) = ss.get("spans").and_then(|x| x.as_array()) else {
                continue;
            };
            for sp in spans {
                let name = sp.get("name").and_then(|x| x.as_str()).unwrap_or("span").to_string();
                let trace_id = sp.get("traceId").and_then(|x| x.as_str()).unwrap_or("").to_string();
                let span_id = sp.get("spanId").and_then(|x| x.as_str()).unwrap_or("").to_string();
                let parent_id = sp.get("parentSpanId").and_then(|x| x.as_str()).unwrap_or("").to_string();
                let parse_u64 = |v: Option<&Value>| -> u64 {
                    v.and_then(|x| x.as_u64().or_else(|| x.as_str().and_then(|s| s.parse().ok())))
                        .unwrap_or(0)
                };
                let start_ns = parse_u64(sp.get("startTimeUnixNano"));
                let end_ns = parse_u64(sp.get("endTimeUnixNano"));
                let dur_ms = if end_ns >= start_ns && start_ns > 0 {
                    (end_ns - start_ns) as f64 / 1_000_000.0
                } else {
                    0.0
                };
                let ts_ms = if end_ns > 0 {
                    end_ns / 1_000_000
                } else if start_ns > 0 {
                    start_ns / 1_000_000
                } else {
                    crate::ghost::ferricula::now_ms()
                };
                let sa = attrs(sp.get("attributes"));
                let mut str_attrs = stringify_attrs(&sa);
                str_attrs.insert("span.name".into(), name.clone());
                if !trace_id.is_empty() {
                    str_attrs.insert("trace_id".into(), trace_id.clone());
                }
                let status_code = sp
                    .get("status")
                    .and_then(|s| s.get("code"))
                    .and_then(|c| c.as_i64().or_else(|| c.as_str().and_then(|s| s.parse().ok())))
                    .unwrap_or(0);

                rows.push(json!({
                    "ts_ms": ts_ms,
                    "service": service,
                    "pane_uid": pane_uid,
                    "trace_id": trace_id,
                    "span_id": span_id,
                    "parent_span_id": parent_id,
                    "name": name,
                    "duration_ms": dur_ms,
                    "status_code": status_code,
                    "attrs": str_attrs,
                }));
                samples.push(crate::telemetry::MetricSample {
                    ts_ms,
                    name: "otel.span.duration_ms".into(),
                    unit: "ms".into(),
                    kind: "gauge".into(),
                    value: dur_ms,
                    service: service.clone(),
                    pane_uid: pane_uid.clone(),
                    attrs: str_attrs,
                });
            }
        }
    }
    (rows, samples)
}

fn append_otel_traces_disk(rows: &[Value]) {
    if rows.is_empty() {
        return;
    }
    let dir = crate::fsnav::home_dir().join(".hyperia").join("telemetry");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let path = dir.join("otel-traces.jsonl");
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        use std::io::Write;
        for row in rows {
            if let Ok(line) = serde_json::to_string(row) {
                let _ = writeln!(file, "{}", crate::util::redact_secrets(&line));
            }
        }
    }
}

/// POST /otel/v1/traces — ingest OTLP/HTTP JSON traces into durable JSONL + `TelemetryStore`.
pub async fn post_traces(
    State(state): State<DashboardState>,
    headers: HeaderMap,
    body: Bytes,
) -> (StatusCode, String) {
    if let Err(e) = check_json(&headers) {
        return e;
    }
    let Ok(v) = serde_json::from_slice::<Value>(&body) else {
        return (StatusCode::BAD_REQUEST, "Bad OTLP traces JSON".into());
    };
    let (rows, samples) = map_traces(&v);
    append_otel_traces_disk(&rows);
    crate::lume_cli::append_ti_metrics_disk(&samples);
    let ingested = state.telemetry.record_metrics(samples);
    (StatusCode::OK, json!({"ingested": ingested, "spans": rows.len()}).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_traces_extracts_span_duration_and_service() {
        let payload = json!({
            "resourceSpans": [{
                "resource": { "attributes": [kv("service.name", json!({"stringValue": "ferricula-steve"}))] },
                "scopeSpans": [{
                    "spans": [{
                        "traceId": "abcd1234",
                        "spanId": "ef56",
                        "name": "steve.talk",
                        "startTimeUnixNano": "1700000000000000000",
                        "endTimeUnixNano": "1700000000250000000",
                        "attributes": [kv("totem.state", json!({"stringValue": "absent"}))]
                    }]
                }]
            }]
        });
        let (rows, samples) = map_traces(&payload);
        assert_eq!(rows.len(), 1);
        assert_eq!(samples.len(), 1);
        assert_eq!(samples[0].service, "ferricula-steve");
        assert_eq!(samples[0].name, "otel.span.duration_ms");
        assert!((samples[0].value - 250.0).abs() < 0.01);
        assert_eq!(samples[0].attrs.get("totem.state").map(String::as_str), Some("absent"));
    }

    fn kv(k: &str, v: Value) -> Value {
        json!({"key": k, "value": v})
    }

    fn logs(pane: Option<&str>, records: Vec<Value>) -> Value {
        let mut res = vec![kv("service.name", json!({"stringValue": "claude-code"}))];
        if let Some(p) = pane {
            res.push(kv("hyperia.pane", json!({"stringValue": p})));
        }
        json!({"resourceLogs": [{"resource": {"attributes": res},
            "scopeLogs": [{"scope": {"name": "com.anthropic.claude_code.events"}, "logRecords": records}]}]})
    }

    #[test]
    fn api_request_becomes_local_tokens_only() {
        let rec = json!({"body": {"stringValue": "claude_code.api_request"}, "attributes": [
            kv("event.name", json!({"stringValue": "api_request"})),
            kv("model", json!({"stringValue": "claude-opus-5-5"})),
            kv("input_tokens", json!({"intValue": "1200"})),
            kv("output_tokens", json!({"intValue": 300})),
            kv("cache_read_tokens", json!({"stringValue": "50"})),
            kv("cache_creation_tokens", json!({"doubleValue": 7.0})),
        ]});
        let m = map_logs(&logs(Some("p1"), vec![rec]));
        assert_eq!(m.len(), 1);
        assert!(m[0].forward.is_none(), "tokens are not forwarded yet");
        match &m[0].local {
            TelemetryEvent::Tokens { input, output, cache, model } => {
                assert_eq!((*input, *output, *cache, model.as_str()), (1200, 300, 57, "claude-opus-5-5"));
            }
            other => panic!("expected Tokens, got {other:?}"),
        }
    }

    #[test]
    fn edit_tool_result_maps_path_from_tool_parameters_and_forwards() {
        let params = json!({"file_path": "C:\\work\\src\\main.rs", "old_string": "a"}).to_string();
        let rec = json!({"attributes": [
            kv("event.name", json!({"stringValue": "claude_code.tool_result"})),
            kv("tool_name", json!({"stringValue": "Edit"})),
            kv("success", json!({"stringValue": "true"})),
            kv("tool_parameters", json!({"stringValue": params})),
        ]});
        let m = map_logs(&logs(Some("p2"), vec![rec]));
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].pane, "p2");
        let f = m[0].forward.as_ref().unwrap();
        assert_eq!(f["kind"], "edit");
        assert_eq!(f["tool"], "claude_code:Edit");
        assert_eq!(f["path"], "C:\\work\\src\\main.rs");
        assert!(matches!(&m[0].local, TelemetryEvent::Edit { path, .. } if path == "C:\\work\\src\\main.rs"));
    }

    #[test]
    fn non_edit_tools_failures_and_pathless_results_are_ignored() {
        let mk = |tool: &str, success: &str, params: Option<&str>| {
            let mut a = vec![
                kv("event.name", json!({"stringValue": "tool_result"})),
                kv("tool_name", json!({"stringValue": tool})),
                kv("success", json!({"stringValue": success})),
            ];
            if let Some(p) = params {
                a.push(kv("tool_parameters", json!({"stringValue": p})));
            }
            json!({"attributes": a})
        };
        let recs = vec![
            mk("Bash", "true", Some(r#"{"command":"ls"}"#)),
            mk("Write", "false", Some(r#"{"file_path":"/x"}"#)),
            mk("Write", "true", None),
        ];
        assert!(map_logs(&logs(Some("p"), recs)).is_empty());
    }

    #[test]
    fn read_tool_result_maps_to_fileop_read() {
        let params = json!({"file_path": "C:\\work\\src\\main.rs"}).to_string();
        let rec = json!({"attributes": [
            kv("event.name", json!({"stringValue": "claude_code.tool_result"})),
            kv("tool_name", json!({"stringValue": "Read"})),
            kv("success", json!({"stringValue": "true"})),
            kv("tool_parameters", json!({"stringValue": params})),
        ]});
        let m = map_logs(&logs(Some("p3"), vec![rec]));
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].pane, "p3");
        let f = m[0].forward.as_ref().unwrap();
        assert_eq!(f["kind"], "fs");
        assert_eq!(f["kind_detail"], "read");
        assert_eq!(f["path"], "C:\\work\\src\\main.rs");
        assert!(matches!(&m[0].local, TelemetryEvent::FileOp { path, op: FileOp::Read, bytes: None } if path == "C:\\work\\src\\main.rs"));
    }

    #[test]
    fn records_without_a_pane_are_dropped() {
        let rec = json!({"attributes": [kv("event.name", json!({"stringValue": "api_request"})),
            kv("input_tokens", json!({"intValue": "5"}))]});
        assert!(map_logs(&logs(None, vec![rec])).is_empty());
    }

    #[test]
    fn protobuf_is_refused_json_accepted() {
        let mut h = HeaderMap::new();
        h.insert(header::CONTENT_TYPE, "application/x-protobuf".parse().unwrap());
        assert_eq!(check_json(&h).unwrap_err().0, StatusCode::UNSUPPORTED_MEDIA_TYPE);
        h.insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
        assert!(check_json(&h).is_ok());
    }

    #[test]
    fn otlp_metrics_ingests_gauge_sum_and_histogram() {
        let payload = json!({
            "resourceMetrics": [{
                "resource": {
                    "attributes": [
                        kv("service.name", json!({"stringValue": "claude-code"})),
                        kv("hyperia.pane", json!({"stringValue": "pane-m1"}))
                    ]
                },
                "scopeMetrics": [{
                    "metrics": [
                        {
                            "name": "cpu.utilization",
                            "unit": "%",
                            "gauge": {
                                "dataPoints": [
                                    {"timeUnixNano": "1700000000000000000", "asDouble": 42.5},
                                    {"timeUnixNano": "1700000005000000000", "asDouble": 55.0}
                                ]
                            }
                        },
                        {
                            "name": "claude_code.lines_of_code.count",
                            "unit": "1",
                            "sum": {
                                "dataPoints": [
                                    {
                                        "timeUnixNano": "1700000001000000000",
                                        "asInt": "128",
                                        "attributes": [kv("type", json!({"stringValue": "added"}))]
                                    }
                                ]
                            }
                        },
                        {
                            "name": "http.request.duration",
                            "unit": "ms",
                            "histogram": {
                                "dataPoints": [
                                    {"timeUnixNano": "1700000002000000000", "sum": 300.0, "count": "3"}
                                ]
                            }
                        }
                    ]
                }]
            }]
        });
        let samples = map_metrics(&payload);
        assert_eq!(samples.len(), 4);
        assert_eq!(samples[0].service, "claude-code");
        assert_eq!(samples[0].pane_uid, "pane-m1");
        assert_eq!(samples[0].ts_ms, 1_700_000_000_000);
        assert!((samples[0].value - 42.5).abs() < 1e-6);
        assert_eq!(samples[2].name, "claude_code.lines_of_code.count");
        assert!((samples[2].value - 128.0).abs() < 1e-6);
        assert_eq!(samples[2].attrs.get("type").map(String::as_str), Some("added"));
        assert_eq!(samples[3].kind, "histogram");
        assert!((samples[3].value - 100.0).abs() < 1e-6);
        let store = crate::telemetry::TelemetryStore::new();
        assert_eq!(store.record_metrics(samples), 4);
        let q = store.query_metrics(&crate::telemetry::MetricQuery {
            name: Some("cpu".into()),
            ..Default::default()
        });
        assert_eq!(q.matched, 2);
        assert_eq!(q.series.len(), 1);
        assert!((q.series[0].latest - 55.0).abs() < 1e-6);
        assert_eq!(q.series[0].series, vec![42.5, 55.0]);
    }
    #[allow(dead_code)]
    fn _eof_placeholder() {
    }
}
