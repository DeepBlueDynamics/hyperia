//! Host bridge to the prebuilt `@deepbluedynamics/lume` (`0.16.3+`) CLI binary.
//!
//! Electron resolves the unpacked platform binary from
//! `@deepbluedynamics/lume-<platform>-<arch>/bin/lume[.exe]` and passes its
//! absolute path via `HYPERIA_LUME_BIN`. If unset, we fall back to `lume` on
//! `PATH`. Keeping Lume out-of-process avoids compiling Arrow/DataFusion into
//! `hyperia-sidecar` while unlocking Lume TI columnar SQL, dense vector search,
//! and OTLP telemetry storage.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;
use tokio::process::Command;

const CMD_TIMEOUT: Duration = Duration::from_secs(12);

#[derive(Debug, Clone, Serialize)]
pub struct LumeCliStatus {
    pub available: bool,
    pub binary_path: Option<String>,
    pub version: Option<String>,
    pub ti_store: String,
    pub source: &'static str,
}

/// Default host Lume TI store root (`~/.hyperia/lume/ti`).
pub fn default_ti_store() -> PathBuf {
    if let Ok(p) = std::env::var("HYPERIA_LUME_TI_STORE") {
        let trimmed = p.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join(".hyperia").join("lume").join("ti")
}

/// Resolve the `lume` executable path and whether it came from `HYPERIA_LUME_BIN`
/// or `PATH`.
pub fn resolve_binary() -> Option<(PathBuf, &'static str)> {
    if let Ok(env_path) = std::env::var("HYPERIA_LUME_BIN") {
        let trimmed = env_path.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.is_file() {
                return Some((p, "env"));
            }
        }
    }
    let exe_name = if cfg!(windows) { "lume.exe" } else { "lume" };
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(exe_name);
            if candidate.is_file() {
                return Some((candidate, "path"));
            }
        }
    }
    None
}

/// Validate that a SQL string is strictly read-only (a single SELECT / WITH /
/// SHOW / EXPLAIN statement with no statement-chaining or mutating keywords).
pub fn validate_readonly_sql(sql: &str) -> Result<String, String> {
    let trimmed = sql.trim().trim_end_matches(';').trim();
    if trimmed.is_empty() {
        return Err("SQL query is empty".into());
    }
    if trimmed.len() > 4096 {
        return Err("SQL query exceeds 4096 character limit".into());
    }
    // Reject any embedded semicolons outside string literals.
    let mut in_single = false;
    let mut in_double = false;
    for ch in trimmed.chars() {
        match ch {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            ';' if !in_single && !in_double => {
                return Err("Multiple SQL statements are not permitted".into());
            }
            _ => {}
        }
    }
    let upper = trimmed.to_ascii_uppercase();
    let allowed_prefix = upper.starts_with("SELECT ")
        || upper.starts_with("SELECT\n")
        || upper.starts_with("SELECT\t")
        || upper.starts_with("WITH ")
        || upper.starts_with("WITH\n")
        || upper.starts_with("SHOW ")
        || upper.starts_with("EXPLAIN ");
    if !allowed_prefix {
        return Err("Only read-only SELECT/WITH/SHOW/EXPLAIN queries are permitted".into());
    }
    // Token-boundary check against mutating or file-access verbs.
    let forbidden = [
        "INSERT", "UPDATE", "DELETE", "DROP", "ALTER", "CREATE", "TRUNCATE",
        "REPLACE", "COPY", "ATTACH", "DETACH", "PRAGMA", "VACUUM", "GRANT", "REVOKE",
    ];
    for word in upper.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
        if forbidden.contains(&word) {
            return Err(format!("Disallowed SQL keyword: {word}"));
        }
    }
    Ok(trimmed.to_string())
}

async fn run_lume(args: &[&str]) -> Result<String, String> {
    let (bin, _) = resolve_binary()
        .ok_or_else(|| "lume binary unavailable (install @deepbluedynamics/lume or set HYPERIA_LUME_BIN)".to_string())?;
    let mut cmd = Command::new(&bin);
    cmd.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    let output = tokio::time::timeout(CMD_TIMEOUT, cmd.output())
        .await
        .map_err(|_| format!("lume timed out after {}s", CMD_TIMEOUT.as_secs()))?
        .map_err(|e| format!("failed to spawn lume: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let msg = if !stderr.is_empty() { stderr } else { stdout };
        return Err(format!("lume exited {}: {}", output.status, msg));
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

/// Probe whether the `@deepbluedynamics/lume` binary is available and report its version.
pub async fn probe_status() -> LumeCliStatus {
    let ti_store = default_ti_store().to_string_lossy().to_string();
    let Some((bin, source)) = resolve_binary() else {
        return LumeCliStatus {
            available: false,
            binary_path: None,
            version: None,
            ti_store,
            source: "none",
        };
    };
    let version = run_lume(&["--version"])
        .await
        .ok()
        .and_then(|s| s.lines().next().map(|l| l.trim().to_string()))
        .filter(|s| !s.is_empty());
    LumeCliStatus {
        available: version.is_some(),
        binary_path: Some(bin.to_string_lossy().to_string()),
        version,
        ti_store,
        source,
    }
}

/// Append ingested OTLP metric samples to `~/.hyperia/lume/ti/metrics.jsonl`
/// so host telemetry survives sidecar restarts and can be queried alongside RAM.
pub fn append_ti_metrics_disk(samples: &[crate::telemetry::MetricSample]) {
    append_ti_metrics_disk_at(samples, &default_ti_store());
}

/// Append ingested OTLP metric samples to `<store>/metrics.jsonl`.
pub fn append_ti_metrics_disk_at(samples: &[crate::telemetry::MetricSample], dir: &Path) {
    if samples.is_empty() {
        return;
    }
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let path = dir.join("metrics.jsonl");
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        use std::io::Write;
        for s in samples {
            if let Ok(line) = serde_json::to_string(s) {
                let _ = writeln!(file, "{line}");
            }
        }
    }
}

/// Read the most recent persisted metric samples from `~/.hyperia/lume/ti/metrics.jsonl`.
pub fn read_ti_metrics_disk(limit: usize, store: Option<&Path>) -> Vec<serde_json::Value> {
    let root = store.map(PathBuf::from).unwrap_or_else(default_ti_store);
    let path = root.join("metrics.jsonl");
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let mut rows: Vec<serde_json::Value> = raw
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .collect();
    if rows.len() > limit {
        rows = rows.split_off(rows.len() - limit);
    }
    rows
}

/// Run a validated read-only Lume TI SQL query against `store` (defaulting to
/// `~/.hyperia/lume/ti`) and return parsed JSON rows. Falls back cleanly to
/// persisted `metrics.jsonl` rows when the Lume binary is absent.
pub async fn ti_query(sql: &str, store: Option<&Path>) -> Result<serde_json::Value, String> {
    let safe_sql = validate_readonly_sql(sql)?;
    let root = store.map(PathBuf::from).unwrap_or_else(default_ti_store);
    if resolve_binary().is_some() && root.exists() {
        let root_str = root.to_string_lossy().to_string();
        if let Ok(stdout) = run_lume(&["ti", "query", &safe_sql, "--store", &root_str, "--json"]).await {
            return serde_json::from_str::<serde_json::Value>(stdout.trim())
                .or_else(|_| Ok(serde_json::json!({ "raw": stdout.trim() })));
        }
    }
    let rows = read_ti_metrics_disk(200, Some(&root));
    Ok(serde_json::json!({
        "rows": rows,
        "backend": "disk_jsonl_fallback",
        "store": root.to_string_lossy(),
    }))
}
pub async fn get_lume_status() -> axum::Json<LumeCliStatus> {
    axum::Json(probe_status().await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readonly_sql_accepts_select_and_rejects_mutations() {
        assert!(validate_readonly_sql("SELECT metric, value FROM metrics LIMIT 10").is_ok());
        assert!(validate_readonly_sql("  WITH t AS (SELECT 1) SELECT * FROM t; ").is_ok());
        assert!(validate_readonly_sql("DROP TABLE metrics").is_err());
        assert!(validate_readonly_sql("SELECT 1; DELETE FROM metrics").is_err());
        assert!(validate_readonly_sql("INSERT INTO metrics VALUES (1)").is_err());
        assert!(validate_readonly_sql("COPY metrics TO '/tmp/x'").is_err());
        assert!(validate_readonly_sql("").is_err());
    }

    #[tokio::test]
    async fn probe_status_returns_valid_struct() {
        let st = probe_status().await;
        assert!(!st.ti_store.is_empty());
        if st.available {
            assert!(st.version.as_deref().unwrap_or("").contains("lume"));
            assert!(st.binary_path.is_some());
        }
    }

    #[test]
    fn ti_metrics_disk_round_trip_preserves_latest_rows() {
        let dir = std::env::temp_dir().join(format!(
            "hyperia-lume-ti-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let samples = vec![
            crate::telemetry::MetricSample {
                ts_ms: 1000,
                name: "cpu.utilization".into(),
                unit: "%".into(),
                kind: "gauge".into(),
                value: 42.5,
                service: "test-agent".into(),
                pane_uid: "pane-1".into(),
                attrs: std::collections::HashMap::new(),
            },
            crate::telemetry::MetricSample {
                ts_ms: 2000,
                name: "cpu.utilization".into(),
                unit: "%".into(),
                kind: "gauge".into(),
                value: 71.0,
                service: "test-agent".into(),
                pane_uid: "pane-1".into(),
                attrs: std::collections::HashMap::new(),
            },
        ];
        append_ti_metrics_disk_at(&samples, &dir);
        let rows = read_ti_metrics_disk(10, Some(&dir));
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["name"], "cpu.utilization");
        assert_eq!(rows[1]["value"], 71.0);
        let latest_only = read_ti_metrics_disk(1, Some(&dir));
        assert_eq!(latest_only.len(), 1);
        assert_eq!(latest_only[0]["value"], 71.0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
