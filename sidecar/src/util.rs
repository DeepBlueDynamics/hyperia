//! Small shared helpers.

use std::path::PathBuf;

/// Truncate a string to at most `max_bytes`, snapping DOWN to the nearest UTF-8
/// char boundary. Plain `&s[..n]` panics with "byte index N is not a char
/// boundary" when `n` lands in the middle of a multi-byte character — and
/// terminal output / agent text is full of those (emoji, box-drawing, accents).
/// Use this anywhere a byte-bounded prefix is taken for a log line, summary, or
/// classifier snippet, so a stray Unicode char can never panic (and crash the
/// whole sidecar).
pub fn safe_prefix(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Resolve the shared Hyperia config file (`hyperia.json`).
///
/// Electron owns the authoritative path because it supports XDG config dirs
/// and a dev-only repo-local override. When Electron spawns the sidecar it
/// injects that resolved path as `HYPERIA_CONFIG_PATH`; use it first so config
/// writes hit the file Electron watches.
///
/// `~/.hyperia` remains correct for sidecar-private data such as logs, assets,
/// agents, snapshots, and tool scripts. This helper is only for the shared
/// `hyperia.json`.
pub fn shared_config_path() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("HYPERIA_CONFIG_PATH") {
        let trimmed = path.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }

    if let Ok(mock_home) = std::env::var("HYPERIA_MOCK_HOME") {
        return Some(
            PathBuf::from(mock_home)
                .join(".hyperia")
                .join("hyperia.json"),
        );
    }

    if cfg!(test) {
        return None;
    }

    if cfg!(windows) {
        let home = std::env::var("USERPROFILE").ok()?;
        return Some(PathBuf::from(home).join(".hyperia").join("hyperia.json"));
    }

    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        let trimmed = xdg.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed).join("Hyperia").join("hyperia.json"));
        }
    }

    let home = std::env::var("HOME").ok()?;
    let electron_path = PathBuf::from(&home)
        .join(".config")
        .join("Hyperia")
        .join("hyperia.json");
    let legacy_path = PathBuf::from(&home).join(".hyperia").join("hyperia.json");
    if !electron_path.exists() && legacy_path.exists() {
        return Some(legacy_path);
    }

    Some(electron_path)
}

pub fn read_shared_config() -> std::io::Result<serde_json::Value> {
    let path = shared_config_path().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "could not resolve config path",
        )
    })?;
    let content = std::fs::read_to_string(path)?;
    serde_json::from_str(&content)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

pub fn write_shared_config_atomic(cfg: &serde_json::Value) -> std::io::Result<()> {
    let path = shared_config_path().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "could not resolve config path",
        )
    })?;
    write_json_file_atomic(&path, cfg)
}

pub fn write_json_file_atomic(
    path: &std::path::Path,
    cfg: &serde_json::Value,
) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let data = serde_json::to_string_pretty(cfg)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = path.with_extension(format!(
        "{}.tmp.{}.{}",
        path.extension().and_then(|e| e.to_str()).unwrap_or("json"),
        std::process::id(),
        stamp
    ));

    std::fs::write(&tmp, data.as_bytes())?;
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(first_err) => {
            if path.exists() {
                let _ = std::fs::remove_file(path);
                match std::fs::rename(&tmp, path) {
                    Ok(()) => Ok(()),
                    Err(second_err) => {
                        let _ = std::fs::remove_file(&tmp);
                        Err(second_err)
                    }
                }
            } else {
                let _ = std::fs::remove_file(&tmp);
                Err(first_err)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Access-token randomness.
//
// Tokens gate pane/agent control, so they must be unguessable. The OS CSPRNG
// (`getrandom`) is the reliable, cryptographically-strong base — always
// available. Optionally, if the user explicitly configures an sdrrand relay
// (`HYPERIA_SDRRAND_URL` or `config.sdrrand.url`), we XOR-mix true-random
// entropy from it. Off by default so token minting never stalls on a dead host.
// ---------------------------------------------------------------------------

/// Generate a hex-encoded random token of `n_bytes` of entropy (2*n_bytes
/// chars). CSPRNG base + optional configured sdrrand mix.
pub async fn random_token(n_bytes: usize) -> String {
    let mut buf = vec![0u8; n_bytes];
    if getrandom::getrandom(&mut buf).is_err() {
        // getrandom failing is near-impossible on a real OS; degrade to a
        // time-seeded fill rather than panic so token minting never aborts.
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        for (i, b) in buf.iter_mut().enumerate() {
            *b = ((t >> ((i % 16) * 8)) as u8) ^ (i as u8).wrapping_mul(31);
        }
    }
    if let Some(sdr) = fetch_sdrrand(n_bytes).await {
        for (b, s) in buf.iter_mut().zip(sdr.iter()) {
            *b ^= *s;
        }
    }
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

/// Resolve the optional sdrrand relay base URL. Precedence:
///   1. `HYPERIA_SDRRAND_URL` env var
///   2. `config.sdrrand.url` in the shared Hyperia config (e.g. a local box
///      running your own radio, like "http://192.168.1.50:8088")
///   3. "off" (default: OS CSPRNG alone — never stalls on a remote relay)
fn sdrrand_base_url() -> String {
    if let Ok(u) = std::env::var("HYPERIA_SDRRAND_URL") {
        let u = u.trim();
        if !u.is_empty() {
            return u.trim_end_matches('/').to_string();
        }
    }
    if let Some(u) = read_config_str(&["config", "sdrrand", "url"]) {
        let u = u.trim();
        if !u.is_empty() {
            return u.trim_end_matches('/').to_string();
        }
    }
    "off".to_string()
}

/// Read a string value from the shared Hyperia config by dot-path keys.
fn read_config_str(path: &[&str]) -> Option<String> {
    let v = read_shared_config().ok()?;
    let mut cur = &v;
    for k in path {
        cur = cur.get(*k)?;
    }
    cur.as_str().map(|s| s.to_string())
}

/// Best-effort fetch of `n` true-random bytes from the sdrrand relay (local or
/// public, per config). Short timeout; returns None on any failure (disabled,
/// unreachable, drained pool, bad body) so the caller falls back to the CSPRNG
/// base alone.
async fn fetch_sdrrand(n: usize) -> Option<Vec<u8>> {
    let base = sdrrand_base_url();
    if base.eq_ignore_ascii_case("off")
        || base.eq_ignore_ascii_case("none")
        || base.eq_ignore_ascii_case("disabled")
    {
        return None;
    }
    let url = format!("{base}/api/entropy?bytes={n}&format=hex");
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(2))
        .build()
        .ok()?;
    let hex = client.get(&url).send().await.ok()?.text().await.ok()?;
    let hex = hex.trim();
    if hex.len() < n * 2 {
        return None; // pool couldn't fulfil the request
    }
    let bytes = hex.as_bytes();
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let pair = std::str::from_utf8(&bytes[i * 2..i * 2 + 2]).ok()?;
        out.push(u8::from_str_radix(pair, 16).ok()?);
    }
    Some(out)
}

/// Redact common API keys, Hyperia tokens, GitHub tokens, and Bearer secrets
/// before persisting logs, transcripts, or diagnostic exports (H08).
pub fn redact_secrets(text: &str) -> String {
    const PREFIXES: &[&str] = &[
        "hyp_agent_",
        "hyp_pane_",
        "hyp_sys_",
        "sk-ant-",
        "sk-proj-",
        "github_pat_",
        "ghp_",
        "gho_",
        "AIza",
        "xai-",
        "sk-",
    ];
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        // Handle "Bearer <token>" case-insensitively.
        // Handle "Bearer <token>" case-insensitively on raw bytes so multi-byte
        // UTF-8 chars (like '…' or emoji) at i+7 can never trigger a slice panic.
        if bytes.len().saturating_sub(i) >= 7
            && bytes[i..i + 7].eq_ignore_ascii_case(b"bearer ")
        {
            out.push_str(&text[i..i + 7]);
            i += 7;
            let start = i;
            while i < bytes.len() && is_token_byte(bytes[i]) {
                i += 1;
            }
            if i - start >= 8 {
                out.push_str("[REDACTED]");
            } else {
                out.push_str(&text[start..i]);
            }
            continue;
        }
        if text.is_char_boundary(i) {
            if let Some(prefix) = PREFIXES.iter().find(|p| text[i..].starts_with(*p)) {
                let start = i + prefix.len();
                let mut end = start;
                while end < bytes.len() && is_token_byte(bytes[end]) {
                    end += 1;
                }
                if end - start >= 8 {
                    out.push_str(prefix);
                    out.push_str("[REDACTED]");
                    i = end;
                    continue;
                }
            }
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')
}

/// Run one environment-sensitive test in a fresh process. The parent never
/// mutates its environment, and fixture cleanup still runs if the child panics.
pub(crate) fn isolated_test(name: &str) -> bool {
    const CHILD: &str = "HYPERIA_ISOLATED_TEST";
    if std::env::var(CHILD).as_deref() == Ok(name) {
        return true;
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-fixtures")
        .join(format!("isolated-{}-{stamp}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", name, "--nocapture", "--test-threads=1"])
        .env(CHILD, name)
        .env("HOME", &dir)
        .env("USERPROFILE", &dir)
        .env("HYPERIA_CONFIG_PATH", dir.join("nested/hyperia.json"))
        .env("HYPERIA_PORT", "0");
    for key in [
        "HYPERIA_MOCK_HOME", "OLLAMA_HOST", "MAXIMUS_MODEL", "MAXIMUS_DISABLED",
        "ANTHROPIC_API_KEY", "ANTHROPIC_TOKEN", "OPENAI_API_KEY", "OPENAI_TOKEN",
        "GEMINI_API_KEY", "GEMINI_TOKEN", "XAI_API_KEY", "GROK_API_KEY",
    ] {
        command.env_remove(key);
    }
    let output = command.output();
    let _ = std::fs::remove_dir_all(&dir);
    let output = output.expect("isolated test should start");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed; 0 failed"),
        "isolated test {name} did not pass exactly one test:\n{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_config_path_prefers_explicit_env() {
        if !isolated_test("util::tests::shared_config_path_prefers_explicit_env") {
            return;
        }
        let explicit = shared_config_path().unwrap();

        std::env::set_var("HYPERIA_CONFIG_PATH", &explicit);
        std::env::set_var("HYPERIA_MOCK_HOME", explicit.parent().unwrap().join("ignored"));

        assert_eq!(shared_config_path().as_deref(), Some(explicit.as_path()));
    }

    #[test]
    fn shared_config_writer_creates_parent_and_round_trips_json() {
        if !isolated_test("util::tests::shared_config_writer_creates_parent_and_round_trips_json") {
            return;
        }
        let path = shared_config_path().unwrap();
        assert!(!path.parent().unwrap().exists());
        let value = serde_json::json!({"config": {"fontSize": 18}});

        std::env::set_var("HYPERIA_CONFIG_PATH", &path);
        std::env::remove_var("HYPERIA_MOCK_HOME");

        write_shared_config_atomic(&value).expect("write should succeed");
        assert_eq!(read_shared_config().expect("read should succeed"), value);
    }

    #[test]
    fn redact_secrets_masks_tokens_and_preserves_normal_text() {
        let raw = "Authorization: Bearer supersecret_token_12345 key=sk-ant-api03-abcdef1234567890 tok=hyp_agent_deadbeef01234567 ok=sk-short";
        let clean = redact_secrets(raw);
        assert!(clean.contains("Bearer [REDACTED]"), "got: {clean}");
        assert!(clean.contains("sk-ant-[REDACTED]"), "got: {clean}");
        assert!(clean.contains("hyp_agent_[REDACTED]"), "got: {clean}");
        assert!(!clean.contains("supersecret_token_12345"));
        assert!(!clean.contains("abcdef1234567890"));
        assert!(!clean.contains("deadbeef01234567"));
        assert!(clean.contains("ok=sk-short"));
        assert!(clean.contains("ok=sk-short"));

        // Regression: multi-byte UTF-8 ('…', '—', emoji) at i+7 must never panic.
        let status = "Loading glm-5.3-flash:cloud into Ollama… 🧠 ⚙ — Bearer tok_1234567890…";
        let clean_status = redact_secrets(status);
        assert!(clean_status.starts_with("Loading glm-5.3-flash:cloud into Ollama… 🧠 ⚙ — Bearer [REDACTED]…"), "got: {clean_status}");
    }
}
