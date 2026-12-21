//! Ollaya local zero-parameter app router & parameter-free host data feed hydrator.
//!
//! Two-speed architecture (System 2 -> System 1):
//! - While Ollama / Cloud is online, Ghost writes & refines structured workspace
//!   apps with declarative read-only data manifests (`requires: [feed_name, ...]`).
//! - When Ollama is offline (or in `fast_path` mode), Ollaya acts purely as a
//!   zero-parameter intent classifier: given the user's utterance and the current
//!   directory's saved app catalog, it chooses ONE existing `app_id` or `"none"`.
//! - Hyperia's host harness then deterministically hydrates whatever named
//!   read-only data feeds are locally available and mounts the app — Ollaya never
//!   generates parameters, shell commands, or code, and never touches host secrets.

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::AppState;
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppCatalogEntry {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub examples: Vec<String>,
    #[serde(default)]
    pub surface: String,
    #[serde(default)]
    pub requires: Vec<String>,
}

/// Request body for `POST /api/ollaya/route`.
#[derive(Debug, Clone, Deserialize)]
pub struct RouteRequest {
    pub utterance: String,
    #[serde(default)]
    pub catalog: Vec<AppCatalogEntry>,
    /// Optional explicit Ollaya base URL override (used by tests/fixtures).
    #[serde(default)]
    pub endpoint_override: Option<String>,
}

/// Outcome of routing an utterance through Ollaya.
#[derive(Debug, Clone, Serialize)]
pub struct RouteDecision {
    pub ok: bool,
    pub backend: String, // "ollaya" | "off" | "unavailable"
    pub mode: String,
    pub matched_id: Option<String>,
    pub confidence: Option<f64>,
    pub reason: String,
}

/// Request body for `POST /api/ollaya/hydrate`.
#[derive(Debug, Clone, Deserialize)]
pub struct HydrateRequest {
    #[serde(default)]
    pub feeds: Vec<String>,
}

/// Resolve Ollaya `(url, mode)` from env (`OLLAYA_URL`) or `config.agent.services.ollaya`.
pub fn resolve_ollaya_config() -> (String, String) {
    let cfg = super::api::read_shared_config();
    let oy = &cfg["config"]["agent"]["services"]["ollaya"];
    let url = std::env::var("OLLAYA_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| oy["url"].as_str().map(String::from).filter(|s| !s.trim().is_empty()))
        .unwrap_or_else(|| "http://127.0.0.1:11435".into())
        .trim()
        .trim_end_matches('/')
        .to_string();
    let mode = oy["mode"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("offline_router")
        .to_ascii_lowercase();
    (url, mode)
}

/// Route an utterance against a strict allowlist of catalog entries via Ollaya.
/// Always validates that any returned `app_id` exists verbatim in `catalog`;
/// unknown IDs or `"none"` become `matched_id: None`.
pub async fn route_utterance(
    utterance: &str,
    catalog: &[AppCatalogEntry],
    endpoint_override: Option<&str>,
) -> RouteDecision {
    let (cfg_url, mode) = resolve_ollaya_config();
    let base_url = endpoint_override
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or(cfg_url);

    if endpoint_override.is_none() && mode == "off" {
        return RouteDecision {
            ok: true,
            backend: "off".into(),
            mode,
            matched_id: None,
            confidence: None,
            reason: "Ollaya routing is turned off in /services.".into(),
        };
    }
    if base_url.is_empty() {
        return RouteDecision {
            ok: true,
            backend: "unavailable".into(),
            mode,
            matched_id: None,
            confidence: None,
            reason: "Ollaya URL is not configured (set it in /services).".into(),
        };
    }
    if catalog.is_empty() || utterance.trim().is_empty() {
        return RouteDecision {
            ok: true,
            backend: "ollaya".into(),
            mode,
            matched_id: None,
            confidence: None,
            reason: "Empty utterance or workspace app catalog.".into(),
        };
    }

    let client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(2))
        .timeout(std::time::Duration::from_secs(6))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());

    let choices: Vec<Value> = catalog
        .iter()
        .map(|e| {
            json!({
                "id": e.id,
                "name": e.name,
                "description": e.description,
                "examples": e.examples,
            })
        })
        .collect();

    let resp = client
        .post(format!("{base_url}/route"))
        .json(&json!({
            "utterance": utterance.trim(),
            "choices": choices,
            "allow_none": true,
        }))
        .send()
        .await;

    let Ok(resp) = resp else {
        return RouteDecision {
            ok: false,
            backend: "unavailable".into(),
            mode,
            matched_id: None,
            confidence: None,
            reason: format!("Ollaya unreachable at {base_url}."),
        };
    };
    if !resp.status().is_success() {
        return RouteDecision {
            ok: false,
            backend: "unavailable".into(),
            mode,
            matched_id: None,
            confidence: None,
            reason: format!("Ollaya returned HTTP {}.", resp.status().as_u16()),
        };
    }

    let body: Value = resp.json().await.unwrap_or(Value::Null);
    let raw_choice = body["id"]
        .as_str()
        .or_else(|| body["choice"].as_str())
        .or_else(|| body["app_id"].as_str())
        .map(str::trim)
        .unwrap_or("");
    let confidence = body["confidence"].as_f64();

    // Strict allowlist check: Ollaya can ONLY select an ID present in `catalog`.
    if raw_choice.is_empty() || raw_choice.eq_ignore_ascii_case("none") {
        return RouteDecision {
            ok: true,
            backend: "ollaya".into(),
            mode,
            matched_id: None,
            confidence,
            reason: "Ollaya abstained (no matching saved app).".into(),
        };
    }

    if let Some(entry) = catalog.iter().find(|c| c.id == raw_choice) {
        RouteDecision {
            ok: true,
            backend: "ollaya".into(),
            mode,
            matched_id: Some(entry.id.clone()),
            confidence,
            reason: format!("Matched saved app '{}' via Ollaya.", entry.name),
        }
    } else {
        RouteDecision {
            ok: true,
            backend: "ollaya".into(),
            mode,
            matched_id: None,
            confidence,
            reason: format!("Rejected unknown choice '{}' (not in catalog allowlist).", raw_choice),
        }
    }
}

/// Deterministically hydrate named, parameter-free read-only host data feeds for
/// a saved workspace app. Unavailable feeds degrade cleanly to `{available: false}`.
pub async fn hydrate_named_feeds(state: &AppState, feeds: &[String]) -> Value {
    let mut out = serde_json::Map::new();
    for raw in feeds {
        let name = raw.trim().to_ascii_lowercase();
        if name.is_empty() {
            continue;
        }
        let val = match name.as_str() {
            "telemetry.summary" => {
                let metrics = state.telemetry.query_metrics(&crate::telemetry::MetricQuery::default());
                json!({
                    "available": true,
                    "backend": "telemetry_store",
                    "metrics": metrics,
                })
            }
            "lume.status" => {
                let st = crate::lume_cli::probe_status().await;
                json!({
                    "available": st.available,
                    "backend": "lume_cli",
                    "version": st.version,
                    "source": st.source,
                })
            }
            "web_index.bookmarks" => match state.web_index.search("bookmarked:true _rows=25", None, 0).await {
                Ok(res) => json!({
                    "available": true,
                    "backend": res.backend,
                    "total": res.total,
                    "hits": res.hits,
                }),
                Err(e) => json!({ "available": false, "error": e }),
            },
            "web_index.recent" => match state.web_index.search("_rows=25", None, 0).await {
                Ok(res) => json!({
                    "available": true,
                    "backend": res.backend,
                    "total": res.total,
                    "hits": res.hits,
                }),
                Err(e) => json!({ "available": false, "error": e }),
            },
            "services.status" => {
                let Json(sv) = super::api::get_agent_services().await;
                json!({
                    "available": true,
                    "backend": "host_probe",
                    "services": sv["services"],
                })
            }
            _ => json!({
                "available": false,
                "error": format!("Unknown or unsupported host feed '{name}'."),
            }),
        };
        out.insert(name, val);
    }
    Value::Object(out)
}

async fn require_authenticated(state: &AppState, headers: &HeaderMap) -> Result<(), (StatusCode, Json<Value>)> {
    let caller = state
        .bridge
        .resolve_caller(crate::bearer_token(headers).as_deref())
        .await;
    if caller.is_anonymous() {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "ok": false,
                "error": "Hyperia authentication token required for /api/ollaya/* routes."
            })),
        ));
    }
    Ok(())
}

/// POST /api/ollaya/route — zero-arg app selection via Ollaya (requires Hyperia token).
pub async fn post_ollaya_route(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<RouteRequest>,
) -> (StatusCode, Json<Value>) {
    if let Err(resp) = require_authenticated(&state, &headers).await {
        return resp;
    }
    let decision = route_utterance(
        &req.utterance,
        &req.catalog,
        req.endpoint_override.as_deref(),
    )
    .await;
    (
        StatusCode::OK,
        Json(serde_json::to_value(decision).unwrap_or_else(|_| json!({ "ok": false }))),
    )
}

/// POST /api/ollaya/hydrate — deterministic read-only feed hydration (requires Hyperia token).
pub async fn post_ollaya_hydrate(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<HydrateRequest>,
) -> (StatusCode, Json<Value>) {
    if let Err(resp) = require_authenticated(&state, &headers).await {
        return resp;
    }
    let data = hydrate_named_feeds(&state, &req.feeds).await;
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "backend": "hyperia_harness",
            "data": data,
        })),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::post, Router};

    fn sample_catalog() -> Vec<AppCatalogEntry> {
        vec![
            AppCatalogEntry {
                id: "live_ops_monitor".into(),
                name: "Hyperia Live Ops Monitor".into(),
                description: "CPU, memory, and turn latency charts".into(),
                examples: vec!["show ops monitor".into(), "check cpu".into()],
                surface: "pane".into(),
                requires: vec!["telemetry.summary".into(), "lume.status".into()],
            },
            AppCatalogEntry {
                id: "bookmarks_view".into(),
                name: "Saved Bookmarks".into(),
                description: "Browse saved webpages".into(),
                examples: vec!["show bookmarks".into()],
                surface: "pane".into(),
                requires: vec!["web_index.bookmarks".into()],
            },
        ]
    }

    #[tokio::test]
    async fn ollaya_router_selects_allowlisted_app_and_rejects_invented_ids() {
        let app = Router::new().route(
            "/route",
            post(|Json(body): Json<Value>| async move {
                let u = body["utterance"].as_str().unwrap_or("").to_lowercase();
                if u.contains("cpu") {
                    Json(json!({"id": "live_ops_monitor", "confidence": 0.94}))
                } else if u.contains("evil") {
                    Json(json!({"id": "shell_exec_rm_rf", "confidence": 0.99}))
                } else {
                    Json(json!({"id": "none", "confidence": 0.88}))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let base = format!("http://{addr}");

        let cat = sample_catalog();
        let hit = route_utterance("check cpu usage", &cat, Some(&base)).await;
        assert_eq!(hit.backend, "ollaya");
        assert_eq!(hit.matched_id.as_deref(), Some("live_ops_monitor"));

        let abstain = route_utterance("bake a sourdough loaf", &cat, Some(&base)).await;
        assert_eq!(abstain.backend, "ollaya");
        assert_eq!(abstain.matched_id, None);

        // Invented ID not in catalog MUST be rejected.
        let rejected = route_utterance("run evil command", &cat, Some(&base)).await;
        assert_eq!(rejected.backend, "ollaya");
        assert_eq!(rejected.matched_id, None);
        assert!(rejected.reason.contains("not in catalog allowlist"));
    }
}
