//! Safe, bounded HTTP fetcher & site/link crawler for Hyperia's local web archive.
//!
//! Safety guarantees:
//! - Only `http://` and `https://` URLs without embedded credentials.
//! - SSRF guard rejects loopback, RFC1918 private, link-local, cloud-metadata
//!   (`169.254.169.254`), and unspecified IPs — both on literal hosts AND after
//!   DNS resolution AND on every redirect hop (`allow_local` is only permitted
//!   for explicit single-URL `!save`, never for `!crawl`).
//! - Bounded depth (default 1, max 3), page limit (default 25, max 100),
//!   max HTML body size (2 MiB), per-request timeout (12s), and cancellable via
//!   an `AtomicBool` so `Esc` stops only the crawl without stopping Ghost.

use std::collections::{HashSet, VecDeque};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use reqwest::Url;
use serde::Serialize;

pub const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
pub const DEFAULT_CRAWL_DEPTH: usize = 1;
pub const MAX_CRAWL_DEPTH: usize = 3;
pub const DEFAULT_CRAWL_LIMIT: usize = 25;
pub const MAX_CRAWL_LIMIT: usize = 100;
const MAX_REDIRECTS: usize = 5;

#[derive(Debug, Clone)]
pub struct FetchedPage {
    pub final_url: String,
    pub html: String,
    pub status: u16,
}

#[derive(Debug, Clone, Serialize)]
pub struct CrawlProgress {
    pub job_id: String,
    pub root_url: String,
    pub status: String, // "running" | "done" | "cancelled" | "error"
    pub backend: String, // "grubcrawler" | "direct_http"
    pub crawled: usize,
    pub saved: usize,
    pub unchanged: usize,
    pub errors: usize,
    pub limit: usize,
    pub depth: usize,
    pub outbound_links: bool,
    pub current_url: String,
    pub recent_titles: Vec<String>,
    pub saved_ids: Vec<String>,
    pub error_message: Option<String>,
}

/// Extracted page returned by an optional external `grubcrawler` service.
#[derive(Debug, Clone)]
pub struct GrubFetchedPage {
    pub final_url: String,
    pub title: String,
    pub markdown: String,
    pub links: Vec<String>,
}

/// Resolve an optional external Grub Crawler URL from env (`GRUBCRAWLER_URL` / `GRUB_URL`)
/// or `config.agent.services.grubcrawler.url`.
pub fn resolve_grubcrawler_url() -> Option<String> {
    if let Ok(u) = std::env::var("GRUBCRAWLER_URL").or_else(|_| std::env::var("GRUB_URL")) {
        let t = u.trim().trim_end_matches('/');
        if !t.is_empty() {
            return Some(t.to_string());
        }
    }
    let cfg = crate::ghost::api::read_shared_config();
    let svc = &cfg["config"]["agent"]["services"];
    svc["grubcrawler"]["url"]
        .as_str()
        .or_else(|| svc["grub"]["url"].as_str())
        .map(|s| s.trim().trim_end_matches('/'))
        .filter(|s| !s.is_empty())
        .map(String::from)
}

/// Try fetching & extracting a single URL through an external `grubcrawler` service.
/// Returns `None` on any transport/non-2xx failure so callers fall back cleanly to
/// Hyperia's built-in SSRF-guarded `direct_http` + `grub-md` pipeline.
pub async fn try_fetch_via_grubcrawler(
    grub_base_url: &str,
    target_url: &str,
    allow_local: bool,
) -> Option<GrubFetchedPage> {
    // Still enforce Hyperia's SSRF guard on the target URL before delegating.
    let parsed = validate_url_syntax(target_url, allow_local).ok()?;
    verify_host_ips(&parsed, allow_local).await.ok()?;

    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(18))
        .build()
        .ok()?;
    let endpoint = format!("{}/fetch", grub_base_url.trim_end_matches('/'));
    let resp = client
        .post(&endpoint)
        .json(&serde_json::json!({ "url": parsed.as_str(), "format": "markdown" }))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: serde_json::Value = resp.json().await.ok()?;
    let final_url = body["final_url"]
        .as_str()
        .or_else(|| body["url"].as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(parsed.as_str())
        .to_string();
    let markdown = if let Some(md) = body["markdown"]
        .as_str()
        .or_else(|| body["clean_markdown"].as_str())
        .filter(|s| !s.trim().is_empty())
    {
        md.to_string()
    } else if let Some(html) = body["html"].as_str().filter(|s| !s.trim().is_empty()) {
        grub_md::extract(html, &final_url).clean_markdown
    } else {
        return None;
    };
    let title = body["title"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("")
        .to_string();
    let links: Vec<String> = body["links"]
        .as_array()
        .or_else(|| body["urls"].as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().or_else(|| v["url"].as_str()).map(String::from))
                .collect()
        })
        .unwrap_or_default();
    Some(GrubFetchedPage {
        final_url,
        title,
        markdown,
        links,
    })
}
/// True when an IP address is loopback, private (RFC1918 / ULA), link-local
/// (including cloud metadata 169.254.169.254), unspecified, or multicast.
pub fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_v4(v4),
        IpAddr::V6(v6) => is_blocked_v6(v6),
    }
}

fn is_blocked_v4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_broadcast()
        || v4.is_multicast()
        // CGNAT 100.64.0.0/10
        || (o[0] == 100 && (o[1] & 0b1100_0000) == 64)
        // Reserved / benchmark 198.18.0.0/15
        || (o[0] == 198 && (o[1] == 18 || o[1] == 19))
}

fn is_blocked_v6(v6: Ipv6Addr) -> bool {
    if let Some(v4) = v6.to_ipv4_mapped() {
        return is_blocked_v4(v4);
    }
    let seg0 = v6.segments()[0];
    v6.is_loopback()
        || v6.is_unspecified()
        || v6.is_multicast()
        // ULA fc00::/7
        || (seg0 & 0xfe00) == 0xfc00
        // Link-local fe80::/10
        || (seg0 & 0xffc0) == 0xfe80
}

/// Validate scheme, lack of embedded credentials, and literal host SSRF rules.
pub fn validate_url_syntax(raw: &str, allow_local: bool) -> Result<Url, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("URL is empty.".into());
    }
    let candidate = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };
    let parsed = Url::parse(&candidate).map_err(|e| format!("Invalid URL '{trimmed}': {e}"))?;
    match parsed.scheme() {
        "http" | "https" => {}
        other => return Err(format!("Unsupported URL scheme '{other}' (only http/https allowed).")),
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("URLs with embedded credentials are not allowed.".into());
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| "URL is missing a hostname.".to_string())?
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if host.is_empty() {
        return Err("URL is missing a hostname.".into());
    }

    if !allow_local {
        if host == "localhost"
            || host.ends_with(".localhost")
            || host.ends_with(".local")
            || host.ends_with(".internal")
            || host == "metadata.google.internal"
        {
            return Err(format!("Blocked local/private host '{host}' (SSRF guard)."));
        }
        let ip_candidate = host.trim_start_matches('[').trim_end_matches(']');
        if let Ok(ip) = ip_candidate.parse::<IpAddr>() {
            if is_blocked_ip(ip) {
                return Err(format!("Blocked private/loopback IP '{ip}' (SSRF guard)."));
            }
        }
    }

    Ok(parsed)
}

/// Resolve DNS for `url` and verify every resolved IP passes the SSRF guard.
async fn verify_host_ips(url: &Url, allow_local: bool) -> Result<(), String> {
    if allow_local {
        return Ok(());
    }
    let host = url
        .host_str()
        .ok_or_else(|| "URL is missing a hostname.".to_string())?;
    let port = url.port_or_known_default().unwrap_or(443);
    let addrs = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| format!("DNS lookup failed for '{host}': {e}"))?;
    let mut saw_any = false;
    for sa in addrs {
        saw_any = true;
        if is_blocked_ip(sa.ip()) {
            return Err(format!(
                "Blocked '{host}' because it resolves to private/loopback IP {} (SSRF guard).",
                sa.ip()
            ));
        }
    }
    if !saw_any {
        return Err(format!("DNS lookup returned no addresses for '{host}'."));
    }
    Ok(())
}

/// Canonicalize a URL for deduplication (strips `#fragment`, lowercases scheme/host).
pub fn canonicalize_url(raw: &str) -> String {
    let Ok(mut u) = Url::parse(raw.trim()) else {
        return raw.trim().to_string();
    };
    u.set_fragment(None);
    let mut s = u.to_string();
    if u.path() == "/" && u.query().is_none() && s.ends_with('/') {
        s.pop();
    }
    s
}

/// Build an HTTP client that disables automatic redirects so every hop is
/// explicitly checked against the SSRF guard.
pub fn build_safe_client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(12))
        .user_agent("Hyperia/0.21 (+https://deepbluedynamics.com)")
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

/// Fetch one HTML/text page safely, validating every redirect hop against SSRF.
pub async fn fetch_page(
    client: &reqwest::Client,
    raw_url: &str,
    allow_local: bool,
) -> Result<FetchedPage, String> {
    let mut current = validate_url_syntax(raw_url, allow_local)?;

    for _hop in 0..=MAX_REDIRECTS {
        verify_host_ips(&current, allow_local).await?;
        let resp = client
            .get(current.clone())
            .header("Accept", "text/html,application/xhtml+xml,text/plain;q=0.8,*/*;q=0.2")
            .send()
            .await
            .map_err(|e| format!("Fetch failed for {}: {e}", current))?;

        let status = resp.status();
        if status.is_redirection() {
            let loc = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| format!("Redirect without Location header from {}", current))?;
            let next = current
                .join(loc)
                .map_err(|e| format!("Invalid redirect URL '{loc}': {e}"))?;
            current = validate_url_syntax(next.as_str(), allow_local)?;
            continue;
        }

        if !status.is_success() {
            return Err(format!("HTTP {} for {}", status.as_u16(), current));
        }

        let ct = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !ct.is_empty()
            && !ct.contains("text/html")
            && !ct.contains("application/xhtml")
            && !ct.contains("text/plain")
        {
            return Err(format!("Skipped non-HTML content-type '{ct}' at {}", current));
        }

        let mut bytes: Vec<u8> = Vec::new();
        let mut resp = resp;
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| format!("Stream read failed for {}: {e}", current))?
        {
            let remaining = MAX_BODY_BYTES.saturating_sub(bytes.len());
            if remaining == 0 {
                break;
            }
            bytes.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
        }

        let html = String::from_utf8_lossy(&bytes).into_owned();
        return Ok(FetchedPage {
            final_url: canonicalize_url(current.as_str()),
            html,
            status: status.as_u16(),
        });
    }

    Err(format!("Too many redirects fetching {raw_url}"))
}

/// Filter & prioritize candidate links discovered on a crawled page.
pub fn select_next_links(
    root_url: &Url,
    page_urls: &[String],
    outbound_links: bool,
    seen: &HashSet<String>,
) -> Vec<String> {
    let root_host = root_url
        .host_str()
        .unwrap_or("")
        .to_ascii_lowercase();
    let mut out = Vec::new();
    let mut local_seen = HashSet::new();

    for raw in page_urls {
        let Ok(u) = validate_url_syntax(raw, false) else {
            continue;
        };
        let canon = canonicalize_url(u.as_str());
        if seen.contains(&canon) || !local_seen.insert(canon.clone()) {
            continue;
        }
        // Skip obvious binary assets
        let path_lc = u.path().to_ascii_lowercase();
        if [
            ".png", ".jpg", ".jpeg", ".gif", ".webp", ".svg", ".ico", ".pdf", ".zip", ".tar",
            ".gz", ".mp4", ".mp3", ".woff", ".woff2", ".css", ".js",
        ]
        .iter()
        .any(|ext| path_lc.ends_with(ext))
        {
            continue;
        }

        let host = u.host_str().unwrap_or("").to_ascii_lowercase();
        if outbound_links {
            // For link aggregators (e.g. news.ycombinator.com), prefer external article
            // links rather than login/vote/reply chrome on the aggregator itself.
            if host == root_host {
                continue;
            }
            out.push(canon);
        } else if host == root_host {
            out.push(canon);
        }
    }
    out
}

/// BFS queue helper used by `WebIndexStore::start_crawl`.
pub struct CrawlFrontier {
    pub queue: VecDeque<(String, usize)>,
    pub visited: HashSet<String>,
    pub cancel: Arc<AtomicBool>,
}

impl CrawlFrontier {
    pub fn new(root_canon: String, cancel: Arc<AtomicBool>) -> Self {
        let mut queue = VecDeque::new();
        let mut visited = HashSet::new();
        visited.insert(root_canon.clone());
        queue.push_back((root_canon, 0));
        Self {
            queue,
            visited,
            cancel,
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssrf_guard_blocks_loopback_private_metadata_and_bad_schemes() {
        assert!(validate_url_syntax("http://127.0.0.1:9800/api/status", false).is_err());
        assert!(validate_url_syntax("http://localhost:11434/api/tags", false).is_err());
        assert!(validate_url_syntax("http://169.254.169.254/latest/meta-data/", false).is_err());
        assert!(validate_url_syntax("http://10.0.0.5/secret", false).is_err());
        assert!(validate_url_syntax("http://192.168.1.1/admin", false).is_err());
        assert!(validate_url_syntax("http://[::1]:8080/", false).is_err());
        assert!(validate_url_syntax("file:///etc/passwd", false).is_err());
        assert!(validate_url_syntax("https://user:pass@example.com/", false).is_err());

        // Public URL passes
        assert!(validate_url_syntax("https://news.ycombinator.com/", false).is_ok());
        // Local URL passes ONLY when allow_local = true
        assert!(validate_url_syntax("http://127.0.0.1:3000/", true).is_ok());
    }

    #[test]
    fn ip_classifier_catches_ipv4_mapped_and_ula_ipv6() {
        assert!(is_blocked_ip("169.254.169.254".parse().unwrap()));
        assert!(is_blocked_ip("172.16.0.1".parse().unwrap()));
        assert!(is_blocked_ip("100.64.0.1".parse().unwrap()));
        assert!(is_blocked_ip("fc00::1".parse().unwrap()));
        assert!(is_blocked_ip("fe80::1".parse().unwrap()));
        assert!(is_blocked_ip("::ffff:127.0.0.1".parse().unwrap()));
        assert!(!is_blocked_ip("1.1.1.1".parse().unwrap()));
        assert!(!is_blocked_ip("93.184.216.34".parse().unwrap()));
    }

    #[test]
    fn select_next_links_respects_same_host_vs_outbound_and_skips_assets() {
        let root = Url::parse("https://news.ycombinator.com/").unwrap();
        let links = vec![
            "https://news.ycombinator.com/newest".to_string(),
            "https://rust-lang.org/blog/post".to_string(),
            "https://rust-lang.org/logo.png".to_string(),
            "http://127.0.0.1/internal".to_string(),
        ];
        let seen = HashSet::new();

        let outbound = select_next_links(&root, &links, true, &seen);
        assert_eq!(outbound, vec!["https://rust-lang.org/blog/post"]);

        let same = select_next_links(&root, &links, false, &seen);
        assert_eq!(same, vec!["https://news.ycombinator.com/newest"]);
    }
}
