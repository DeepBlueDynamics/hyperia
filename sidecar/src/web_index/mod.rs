//! Local web archive, ★ Bookmarks, bounded `!crawl`, and Lume BM25 search.
//!
//! Persisted cleanly under Hyperia app data (`~/.hyperia/web_index/`), never
//! inside a project repository:
//! - `catalog.json` — lightweight metadata for every saved & crawled page
//!   (written atomically via temp file + rename).
//! - `pages/<id>.md` — clean reader-mode Markdown extracted via in-tree `grub-md`.
//!
//! Search combines our powermark + timewarp DSL (`query.rs`) with vendored
//! `lume::bm25::Bm25Index` for instant offline ranking.

pub mod crawl;
pub mod query;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::{Path as AxumPath, Query as AxumQuery, State};
use axum::http::StatusCode;
use axum::Json;
use lume::bm25::{Bm25Index, Bm25Params, SearchVariant, Section};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::AppState;
use crawl::{
    build_safe_client, canonicalize_url, fetch_page, resolve_grubcrawler_url, select_next_links,
    try_fetch_via_grubcrawler, validate_url_syntax, CrawlFrontier, CrawlProgress,
    DEFAULT_CRAWL_DEPTH, DEFAULT_CRAWL_LIMIT, MAX_CRAWL_DEPTH, MAX_CRAWL_LIMIT,
};

use query::{parse_query, SortDir, SortField};
fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Deterministic 128-bit FNV-1a hex digest (zero extra crate deps, identical across
/// `--no-default-features` and `--release`).
pub fn fnv1a_128_hex(bytes: &[u8]) -> String {
    const OFFSET_BASIS: u128 = 0x6c62272e07bb0142_62b821756295c58d;
    const PRIME: u128 = 0x0000000001000000_000000000000013b;
    let mut h = OFFSET_BASIS;
    for &b in bytes {
        h ^= b as u128;
        h = h.wrapping_mul(PRIME);
    }
    format!("{h:032x}")
}

/// Deterministic 8-char doc ID (`~<id>`) derived from canonical URL.
pub fn doc_id_for_url(canon_url: &str) -> String {
    fnv1a_128_hex(canon_url.as_bytes())[..8].to_string()
}

fn extract_domain(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
        .unwrap_or_default()
}

fn make_snippet(markdown: &str, max_chars: usize) -> String {
    let flat = markdown
        .lines()
        .map(|l| l.trim().trim_start_matches('#').trim())
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let mut out = String::new();
    for ch in flat.chars().take(max_chars) {
        out.push(ch);
    }
    if flat.chars().count() > max_chars {
        out.push('…');
    }
    out
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedPageRecord {
    pub id: String,
    pub url: String,
    pub domain: String,
    pub title: String,
    pub saved_at_ms: i64,
    pub updated_at_ms: i64,
    pub bookmarked: bool,
    pub source: String, // "save" | "crawl"
    pub tags: Vec<String>,
    pub collection: Option<String>,
    pub workspace_id: Option<String>,
    pub content_hash: String,
    pub snippet: String,
    pub link_count: usize,
    pub word_count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct SearchHit {
    #[serde(flatten)]
    pub record: SavedPageRecord,
    pub score: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SearchResponse {
    pub ok: bool,
    pub backend: String,
    pub query: String,
    pub total: usize,
    pub start: usize,
    pub rows: usize,
    pub hits: Vec<SearchHit>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SaveOutcome {
    pub record: SavedPageRecord,
    pub unchanged: bool,
    pub created: bool,
    pub backend: String,
}
#[derive(Default, Serialize, Deserialize)]
struct CatalogDisk {
    version: u32,
    pages: Vec<SavedPageRecord>,
}

struct CrawlJobHandle {
    progress: CrawlProgress,
    cancel: Arc<AtomicBool>,
}

#[derive(Clone)]
pub struct WebIndexStore {
    root_dir: PathBuf,
    records: Arc<Mutex<HashMap<String, SavedPageRecord>>>,
    jobs: Arc<Mutex<HashMap<String, CrawlJobHandle>>>,
}

impl WebIndexStore {
    pub fn new() -> Self {
        let home = std::env::var("USERPROFILE")
            .ok()
            .or_else(|| std::env::var("HOME").ok())
            .unwrap_or_else(|| ".".into());
        Self::new_at(PathBuf::from(home).join(".hyperia").join("web_index"))
    }

    pub fn new_at(root_dir: PathBuf) -> Self {
        let mut map = HashMap::new();
        let catalog_path = root_dir.join("catalog.json");
        if let Ok(raw) = std::fs::read_to_string(&catalog_path) {
            if let Ok(disk) = serde_json::from_str::<CatalogDisk>(&raw) {
                for rec in disk.pages {
                    map.insert(rec.id.clone(), rec);
                }
            }
        }
        Self {
            root_dir,
            records: Arc::new(Mutex::new(map)),
            jobs: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn catalog_path(&self) -> PathBuf {
        self.root_dir.join("catalog.json")
    }

    fn page_md_path(&self, id: &str) -> PathBuf {
        self.root_dir.join("pages").join(format!("{id}.md"))
    }

    fn persist_catalog_sync(root_dir: &Path, pages: &[SavedPageRecord]) -> Result<(), String> {
        std::fs::create_dir_all(root_dir.join("pages"))
            .map_err(|e| format!("Failed creating web_index dir: {e}"))?;
        let disk = CatalogDisk {
            version: 1,
            pages: pages.to_vec(),
        };
        let json = serde_json::to_string_pretty(&disk)
            .map_err(|e| format!("Failed serializing catalog: {e}"))?;
        let path = root_dir.join("catalog.json");
        let tmp = root_dir.join("catalog.json.tmp");
        std::fs::write(&tmp, json).map_err(|e| format!("Failed writing catalog tmp: {e}"))?;
        std::fs::rename(&tmp, &path).map_err(|e| format!("Failed renaming catalog: {e}"))?;
        Ok(())
    }

    /// Upsert an already-extracted page into the local archive with content-hash dedup.
    #[allow(clippy::too_many_arguments)]
    pub async fn upsert_extracted(
        &self,
        url: &str,
        title: &str,
        markdown: &str,
        link_count: usize,
        bookmarked: bool,
        source: &str,
        tags: &[String],
        collection: Option<String>,
        workspace_id: Option<String>,
    ) -> Result<SaveOutcome, String> {
        let canon = canonicalize_url(url);
        let id = doc_id_for_url(&canon);
        let content_hash = fnv1a_128_hex(markdown.as_bytes());
        let now = now_epoch_ms();
        let clean_title = if title.trim().is_empty() {
            extract_domain(&canon)
        } else {
            title.trim().to_string()
        };
        let word_count = markdown.split_whitespace().count();
        let snippet = make_snippet(markdown, 220);

        let mut guard = self.records.lock().await;
        let existing = guard.get(&id).cloned();
        let created = existing.is_none();
        let content_unchanged = existing
            .as_ref()
            .map(|r| r.content_hash == content_hash)
            .unwrap_or(false);

        let mut merged_tags: Vec<String> = existing
            .as_ref()
            .map(|r| r.tags.clone())
            .unwrap_or_default();
        for t in tags {
            let norm = t.trim().trim_start_matches('#').to_ascii_lowercase();
            if !norm.is_empty() && !merged_tags.contains(&norm) {
                merged_tags.push(norm);
            }
        }

        let merged_bookmarked = bookmarked || existing.as_ref().map(|r| r.bookmarked).unwrap_or(false);
        let merged_collection = collection
            .map(|c| c.trim().trim_start_matches('@').to_ascii_lowercase())
            .filter(|c| !c.is_empty())
            .or_else(|| existing.as_ref().and_then(|r| r.collection.clone()));
        let merged_workspace = workspace_id
            .filter(|w| !w.trim().is_empty())
            .or_else(|| existing.as_ref().and_then(|r| r.workspace_id.clone()));
        let saved_at_ms = existing.as_ref().map(|r| r.saved_at_ms).unwrap_or(now);

        let record = SavedPageRecord {
            id: id.clone(),
            url: canon.clone(),
            domain: extract_domain(&canon),
            title: clean_title,
            saved_at_ms,
            updated_at_ms: now,
            bookmarked: merged_bookmarked,
            source: if merged_bookmarked && source == "save" {
                "save".to_string()
            } else {
                existing
                    .as_ref()
                    .map(|r| r.source.clone())
                    .unwrap_or_else(|| source.to_string())
            },
            tags: merged_tags,
            collection: merged_collection,
            workspace_id: merged_workspace,
            content_hash,
            snippet,
            link_count,
            word_count,
        };

        let meta_changed = existing
            .as_ref()
            .map(|r| {
                r.bookmarked != record.bookmarked
                    || r.tags != record.tags
                    || r.collection != record.collection
                    || r.title != record.title
            })
            .unwrap_or(true);

        if !content_unchanged {
            let md_path = self.page_md_path(&id);
            if let Some(parent) = md_path.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("Failed creating pages dir: {e}"))?;
            }
            std::fs::write(&md_path, markdown)
                .map_err(|e| format!("Failed writing page markdown: {e}"))?;
        }

        if !content_unchanged || meta_changed {
            guard.insert(id.clone(), record.clone());
            let snapshot: Vec<SavedPageRecord> = guard.values().cloned().collect();
            Self::persist_catalog_sync(&self.root_dir, &snapshot)?;
        }

        Ok(SaveOutcome {
            record,
            unchanged: content_unchanged && !meta_changed,
            created,
            backend: "direct_http".to_string(),
        })
    }

    /// Fetch a URL over HTTP (SSRF-guarded), run `grub_md::extract`, and persist.
    /// Fetch a URL via optional `grubcrawler` (falling back cleanly to SSRF-guarded
    /// built-in HTTP + `grub_md::extract`) and persist.
    #[allow(clippy::too_many_arguments)]
    pub async fn fetch_and_save(
        &self,
        raw_url: &str,
        bookmarked: bool,
        source: &str,
        tags: &[String],
        collection: Option<String>,
        workspace_id: Option<String>,
        allow_local: bool,
    ) -> Result<(SaveOutcome, Vec<String>), String> {
        if let Some(grub_url) = resolve_grubcrawler_url() {
            if let Some(grub_page) = try_fetch_via_grubcrawler(&grub_url, raw_url, allow_local).await {
                let mut outcome = self
                    .upsert_extracted(
                        &grub_page.final_url,
                        &grub_page.title,
                        &grub_page.markdown,
                        grub_page.links.len(),
                        bookmarked,
                        source,
                        tags,
                        collection,
                        workspace_id,
                    )
                    .await?;
                outcome.backend = "grubcrawler".to_string();
                return Ok((outcome, grub_page.links));
            }
        }
        let client = build_safe_client();
        let fetched = fetch_page(&client, raw_url, allow_local).await?;
        let extracted = grub_md::extract(&fetched.html, &fetched.final_url);
        let mut outcome = self
            .upsert_extracted(
                &fetched.final_url,
                &extracted.title,
                &extracted.clean_markdown,
                extracted.links.len(),
                bookmarked,
                source,
                tags,
                collection,
                workspace_id,
            )
            .await?;
        outcome.backend = "direct_http".to_string();
        Ok((outcome, extracted.urls))
    }
    /// Find a record by exact/prefix `~id` or canonical URL.
    pub async fn find_record(&self, id_or_url: &str) -> Option<SavedPageRecord> {
        let key = id_or_url.trim().trim_start_matches('~');
        let key_lc = key.to_ascii_lowercase();
        let canon = canonicalize_url(key);
        let guard = self.records.lock().await;
        if let Some(r) = guard.get(&key_lc) {
            return Some(r.clone());
        }
        guard
            .values()
            .find(|r| {
                r.id.starts_with(&key_lc)
                    || r.url.eq_ignore_ascii_case(&canon)
                    || r.url.eq_ignore_ascii_case(key)
            })
            .cloned()
    }

    /// Read full clean Markdown body for a saved page.
    pub async fn read_markdown(&self, id_or_url: &str) -> Option<(SavedPageRecord, String)> {
        let rec = self.find_record(id_or_url).await?;
        let md = std::fs::read_to_string(self.page_md_path(&rec.id)).unwrap_or_default();
        Some((rec, md))
    }

    /// Toggle or explicitly set ★ Bookmarked on an existing record.
    pub async fn set_bookmark(
        &self,
        id_or_url: &str,
        bookmarked: Option<bool>,
    ) -> Result<SavedPageRecord, String> {
        let Some(found) = self.find_record(id_or_url).await else {
            return Err(format!("No saved page matching '{id_or_url}'."));
        };
        let mut guard = self.records.lock().await;
        let rec = guard
            .get_mut(&found.id)
            .ok_or_else(|| format!("No saved page matching '{id_or_url}'."))?;
        rec.bookmarked = bookmarked.unwrap_or(!rec.bookmarked);
        rec.updated_at_ms = now_epoch_ms();
        let updated = rec.clone();
        let snapshot: Vec<SavedPageRecord> = guard.values().cloned().collect();
        Self::persist_catalog_sync(&self.root_dir, &snapshot)?;
        Ok(updated)
    }

    /// Add/remove `#tags` or update `@collection` on an existing saved page.
    pub async fn update_tags(
        &self,
        id_or_url: &str,
        add: &[String],
        remove: &[String],
        collection: Option<String>,
    ) -> Result<SavedPageRecord, String> {
        let Some(found) = self.find_record(id_or_url).await else {
            return Err(format!("No saved page matching '{id_or_url}'."));
        };
        let mut guard = self.records.lock().await;
        let rec = guard
            .get_mut(&found.id)
            .ok_or_else(|| format!("No saved page matching '{id_or_url}'."))?;
        for t in add {
            let norm = t.trim().trim_start_matches('#').to_ascii_lowercase();
            if !norm.is_empty() && !rec.tags.contains(&norm) {
                rec.tags.push(norm);
            }
        }
        for t in remove {
            let norm = t.trim().trim_start_matches('#').to_ascii_lowercase();
            rec.tags.retain(|x| x != &norm);
        }
        if let Some(col) = collection {
            let norm = col.trim().trim_start_matches('@').to_ascii_lowercase();
            rec.collection = if norm.is_empty() { None } else { Some(norm) };
        }
        rec.updated_at_ms = now_epoch_ms();
        let updated = rec.clone();
        let snapshot: Vec<SavedPageRecord> = guard.values().cloned().collect();
        Self::persist_catalog_sync(&self.root_dir, &snapshot)?;
        Ok(updated)
    }

    /// Delete a saved/crawled page from catalog and disk.
    pub async fn delete_item(&self, id_or_url: &str) -> Result<SavedPageRecord, String> {
        let Some(found) = self.find_record(id_or_url).await else {
            return Err(format!("No saved page matching '{id_or_url}'."));
        };
        let mut guard = self.records.lock().await;
        let removed = guard
            .remove(&found.id)
            .ok_or_else(|| format!("No saved page matching '{id_or_url}'."))?;
        let _ = std::fs::remove_file(self.page_md_path(&removed.id));
        let snapshot: Vec<SavedPageRecord> = guard.values().cloned().collect();
        Self::persist_catalog_sync(&self.root_dir, &snapshot)?;
        Ok(removed)
    }

    /// Search saved & crawled pages using Powermark + Timewarp + local Lume BM25.
    pub async fn search(
        &self,
        raw_query: &str,
        now_ms: Option<i64>,
        tz_offset_mins: i32,
    ) -> Result<SearchResponse, String> {
        let now = now_ms.unwrap_or_else(now_epoch_ms);
        let parsed = parse_query(raw_query, now, tz_offset_mins).map_err(|e| e.message)?;

        let all_records: Vec<SavedPageRecord> = {
            let guard = self.records.lock().await;
            guard.values().cloned().collect()
        };

        // 1. Metadata & timewarp filtering
        let filtered: Vec<SavedPageRecord> = all_records
            .into_iter()
            .filter(|rec| {
                if let Some(want_bm) = parsed.bookmarked {
                    if rec.bookmarked != want_bm {
                        return false;
                    }
                }
                if let Some(ref want_id) = parsed.doc_id {
                    if !rec.id.starts_with(want_id) {
                        return false;
                    }
                }
                if let Some(ref want_col) = parsed.collection {
                    if rec.collection.as_deref() != Some(want_col.as_str()) {
                        return false;
                    }
                }
                if let Some(ref want_dom) = parsed.domain {
                    if !rec.domain.contains(want_dom) {
                        return false;
                    }
                }
                if let Some(ref want_src) = parsed.source {
                    if !rec.source.eq_ignore_ascii_case(want_src) {
                        return false;
                    }
                }
                if let Some(ref want_ws) = parsed.workspace {
                    let ws = rec.workspace_id.as_deref().unwrap_or("");
                    if !ws.to_ascii_lowercase().contains(&want_ws.to_ascii_lowercase()) {
                        return false;
                    }
                }
                if let Some(ref want_title) = parsed.title_contains {
                    if !rec.title.to_ascii_lowercase().contains(want_title) {
                        return false;
                    }
                }
                for want_url in &parsed.urls {
                    let canon = canonicalize_url(want_url).to_ascii_lowercase();
                    if !rec.url.to_ascii_lowercase().contains(&canon)
                        && !rec.url.to_ascii_lowercase().contains(&want_url.to_ascii_lowercase())
                    {
                        return false;
                    }
                }
                for want_tag in &parsed.tags {
                    if !rec.tags.iter().any(|t| t == want_tag) {
                        return false;
                    }
                }
                if let Some(ref tr) = parsed.time_range {
                    let ts = rec.updated_at_ms.max(rec.saved_at_ms);
                    if ts < tr.start_ms || ts > tr.end_ms {
                        return false;
                    }
                }
                true
            })
            .collect();

        // 2. Local Lume BM25 scoring when free-text query is present
        let mut scored: Vec<SearchHit> = if !parsed.free_text.is_empty() && !filtered.is_empty() {
            let sections: Vec<Section> = filtered
                .iter()
                .enumerate()
                .map(|(i, rec)| {
                    let body = std::fs::read_to_string(self.page_md_path(&rec.id))
                        .unwrap_or_else(|_| rec.snippet.clone());
                    let combined = format!(
                        "{}\n{}\n{}\n{}",
                        rec.title,
                        rec.tags.join(" "),
                        rec.url,
                        body
                    );
                    Section {
                        title: rec.title.clone(),
                        body: combined,
                        line_number: i,
                        filename: Some(rec.id.clone()),
                    }
                })
                .collect();
            let index = Bm25Index::build(sections, None);
            let hits = index.search(
                &parsed.free_text,
                SearchVariant::Plus,
                &Bm25Params::default(),
                None,
            );
            hits.into_iter()
                .filter_map(|h| {
                    filtered.get(h.section_index).map(|rec| SearchHit {
                        record: rec.clone(),
                        score: h.score,
                    })
                })
                .collect()
        } else {
            filtered
                .into_iter()
                .map(|rec| SearchHit {
                    record: rec,
                    score: 1.0,
                })
                .collect()
        };

        // 3. Explicit / default sort
        scored.sort_by(|a, b| {
            let ord = match parsed.sort_field {
                SortField::Relevance => a
                    .score
                    .partial_cmp(&b.score)
                    .unwrap_or(std::cmp::Ordering::Equal),
                SortField::SavedAt => a.record.updated_at_ms.cmp(&b.record.updated_at_ms),
                SortField::Title => a
                    .record
                    .title
                    .to_ascii_lowercase()
                    .cmp(&b.record.title.to_ascii_lowercase()),
                SortField::Domain => a.record.domain.cmp(&b.record.domain),
                SortField::Bookmarked => a.record.bookmarked.cmp(&b.record.bookmarked),
            };
            let directed = match parsed.sort_dir {
                SortDir::Asc => ord,
                SortDir::Desc => ord.reverse(),
            };
            directed.then_with(|| b.record.updated_at_ms.cmp(&a.record.updated_at_ms))
        });

        let total = scored.len();
        let hits: Vec<SearchHit> = scored
            .into_iter()
            .skip(parsed.start)
            .take(parsed.rows)
            .collect();

        Ok(SearchResponse {
            ok: true,
            backend: "lume_bm25".to_string(),
            query: raw_query.to_string(),
            total,
            start: parsed.start,
            rows: parsed.rows,
            hits,
        })
    }

    /// Start a bounded background crawl job (`!crawl` / `web_crawl`), returning the
    /// initial job progress immediately (or call `await_crawl` for synchronous callers).
    #[allow(clippy::too_many_arguments)]
    pub async fn start_crawl(
        &self,
        raw_url: &str,
        depth: usize,
        limit: usize,
        outbound_links: bool,
        tags: Vec<String>,
        collection: Option<String>,
        workspace_id: Option<String>,
        bookmark_root: bool,
    ) -> Result<CrawlProgress, String> {
        let root_parsed = validate_url_syntax(raw_url, false)?;
        let root_canon = canonicalize_url(root_parsed.as_str());
        let clamped_depth = depth.min(MAX_CRAWL_DEPTH);
        let clamped_limit = limit.clamp(1, MAX_CRAWL_LIMIT);

        let job_id = format!(
            "crawl_{:x}",
            now_epoch_ms() ^ (fnv1a_128_hex(root_canon.as_bytes()).as_bytes()[0] as i64)
        );
        let cancel = Arc::new(AtomicBool::new(false));
        let grub_base = resolve_grubcrawler_url();
        let initial_backend = if grub_base.is_some() {
            "grubcrawler".to_string()
        } else {
            "direct_http".to_string()
        };
        let initial = CrawlProgress {
            job_id: job_id.clone(),
            root_url: root_canon.clone(),
            status: "running".to_string(),
            backend: initial_backend,
            crawled: 0,
            saved: 0,
            unchanged: 0,
            errors: 0,
            limit: clamped_limit,
            depth: clamped_depth,
            outbound_links,
            current_url: root_canon.clone(),
            recent_titles: Vec::new(),
            saved_ids: Vec::new(),
            error_message: None,
        };
        {
            let mut jobs = self.jobs.lock().await;
            // Keep job table bounded
            if jobs.len() > 32 {
                let done_keys: Vec<String> = jobs
                    .iter()
                    .filter(|(_, h)| h.progress.status != "running")
                    .map(|(k, _)| k.clone())
                    .take(16)
                    .collect();
                for k in done_keys {
                    jobs.remove(&k);
                }
            }
            jobs.insert(
                job_id.clone(),
                CrawlJobHandle {
                    progress: initial.clone(),
                    cancel: cancel.clone(),
                },
            );
        }

        let store = self.clone();
        let jid = job_id.clone();
        tokio::spawn(async move {
            let client = build_safe_client();
            let mut frontier = CrawlFrontier::new(root_canon.clone(), cancel.clone());
            let mut processed = 0usize;

            while let Some((url, cur_depth)) = frontier.queue.pop_front() {
                if frontier.is_cancelled() || processed >= clamped_limit {
                    break;
                }
                {
                    let mut jobs = store.jobs.lock().await;
                    if let Some(h) = jobs.get_mut(&jid) {
                        h.progress.current_url = url.clone();
                    }
                }

                let is_root = processed == 0;
                let fetched_any: Result<(String, String, String, Vec<String>, &'static str), String> =
                    if let Some(ref gb) = grub_base {
                        if let Some(gp) = try_fetch_via_grubcrawler(gb, &url, false).await {
                            Ok((gp.final_url, gp.title, gp.markdown, gp.links, "grubcrawler"))
                        } else {
                            fetch_page(&client, &url, false).await.map(|f| {
                                let ex = grub_md::extract(&f.html, &f.final_url);
                                (f.final_url, ex.title, ex.clean_markdown, ex.urls, "direct_http")
                            })
                        }
                    } else {
                        fetch_page(&client, &url, false).await.map(|f| {
                            let ex = grub_md::extract(&f.html, &f.final_url);
                            (f.final_url, ex.title, ex.clean_markdown, ex.urls, "direct_http")
                        })
                    };
                match fetched_any {
                    Ok((final_url, title, markdown, extracted_urls, used_backend)) => {
                        {
                            let mut jobs = store.jobs.lock().await;
                            if let Some(h) = jobs.get_mut(&jid) {
                                h.progress.backend = used_backend.to_string();
                            }
                        }
                        let res = store
                            .upsert_extracted(
                                &final_url,
                                &title,
                                &markdown,
                                extracted_urls.len(),
                                is_root && bookmark_root,
                                "crawl",
                                &tags,
                                collection.clone(),
                                workspace_id.clone(),
                            )
                            .await;
                        processed += 1;
                        match res {
                            Ok(outcome) => {
                                let mut jobs = store.jobs.lock().await;
                                if let Some(h) = jobs.get_mut(&jid) {
                                    h.progress.crawled = processed;
                                    if outcome.unchanged {
                                        h.progress.unchanged += 1;
                                    } else {
                                        h.progress.saved += 1;
                                    }
                                    h.progress.saved_ids.push(outcome.record.id.clone());
                                    if h.progress.recent_titles.len() < 10 {
                                        h.progress.recent_titles.push(format!(
                                            "{} (~{})",
                                            outcome.record.title, outcome.record.id
                                        ));
                                    }
                                }
                            }
                            Err(_) => {
                                let mut jobs = store.jobs.lock().await;
                                if let Some(h) = jobs.get_mut(&jid) {
                                    h.progress.crawled = processed;
                                    h.progress.errors += 1;
                                }
                            }
                        }

                        if cur_depth < clamped_depth && processed < clamped_limit {
                            let next_links = select_next_links(
                                &root_parsed,
                                &extracted_urls,
                                outbound_links,
                                &frontier.visited,
                            );
                            for link in next_links {
                                if frontier.visited.len() >= clamped_limit * 3 {
                                    break;
                                }
                                if frontier.visited.insert(link.clone()) {
                                    frontier.queue.push_back((link, cur_depth + 1));
                                }
                            }
                        }
                    }
                    Err(err_msg) => {
                        processed += 1;
                        let mut jobs = store.jobs.lock().await;
                        if let Some(h) = jobs.get_mut(&jid) {
                            h.progress.crawled = processed;
                            h.progress.errors += 1;
                            if is_root {
                                h.progress.error_message = Some(err_msg);
                            }
                        }
                    }
                }

                // Polite spacing between fetches so we don't hammer hosts
                if !frontier.is_cancelled() && !frontier.queue.is_empty() && processed < clamped_limit {
                    tokio::time::sleep(std::time::Duration::from_millis(120)).await;
                }
            }

            let mut jobs = store.jobs.lock().await;
            if let Some(h) = jobs.get_mut(&jid) {
                h.progress.status = if frontier.is_cancelled() {
                    "cancelled".to_string()
                } else if h.progress.saved == 0 && h.progress.unchanged == 0 && h.progress.errors > 0 {
                    "error".to_string()
                } else {
                    "done".to_string()
                };
            }
        });

        Ok(initial)
    }

    pub async fn crawl_status(&self, job_id: &str) -> Option<CrawlProgress> {
        let jobs = self.jobs.lock().await;
        jobs.get(job_id).map(|h| h.progress.clone())
    }

    pub async fn cancel_crawl(&self, job_id: &str) -> Option<CrawlProgress> {
        let mut jobs = self.jobs.lock().await;
        let h = jobs.get_mut(job_id)?;
        h.cancel.store(true, Ordering::Relaxed);
        if h.progress.status == "running" {
            h.progress.status = "cancelled".to_string();
        }
        Some(h.progress.clone())
    }
}

// ---------------------------------------------------------------------------
// HTTP Route Handlers (/api/web-index/*)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub(crate) struct ListParams {
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    bookmarked: Option<bool>,
    #[serde(default)]
    collection: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    tz_offset_mins: Option<i32>,
}

pub(crate) async fn get_list(
    State(state): State<AppState>,
    AxumQuery(params): AxumQuery<ListParams>,
) -> (StatusCode, Json<serde_json::Value>) {
    let mut parts: Vec<String> = Vec::new();
    if let Some(q) = params.q.as_deref() {
        let t = q.trim();
        if !t.is_empty() {
            parts.push(t.to_string());
        }
    }
    if let Some(bm) = params.bookmarked {
        parts.push(format!("bookmarked:{bm}"));
    }
    if let Some(col) = params.collection.as_deref() {
        let c = col.trim().trim_start_matches('@');
        if !c.is_empty() {
            parts.push(format!("@{c}"));
        }
    }
    if let Some(lim) = params.limit {
        parts.push(format!("_rows={}", lim.clamp(1, 200)));
    }
    let query_str = parts.join(" ");
    match state
        .web_index
        .search(&query_str, None, params.tz_offset_mins.unwrap_or(0))
        .await
    {
        Ok(res) => (StatusCode::OK, Json(serde_json::to_value(res).unwrap_or_default())),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": e })),
        ),
    }
}

#[derive(Deserialize)]
pub(crate) struct SearchParams {
    #[serde(default)]
    q: String,
    #[serde(default)]
    tz_offset_mins: Option<i32>,
}

pub(crate) async fn get_search(
    State(state): State<AppState>,
    AxumQuery(params): AxumQuery<SearchParams>,
) -> (StatusCode, Json<serde_json::Value>) {
    match state
        .web_index
        .search(&params.q, None, params.tz_offset_mins.unwrap_or(0))
        .await
    {
        Ok(res) => (StatusCode::OK, Json(serde_json::to_value(res).unwrap_or_default())),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": e })),
        ),
    }
}

#[derive(Deserialize)]
pub(crate) struct CheckParams {
    url: String,
}

pub(crate) async fn get_check(
    State(state): State<AppState>,
    AxumQuery(params): AxumQuery<CheckParams>,
) -> Json<serde_json::Value> {
    if let Some(rec) = state.web_index.find_record(&params.url).await {
        Json(serde_json::json!({
            "ok": true,
            "saved": true,
            "bookmarked": rec.bookmarked,
            "id": rec.id,
            "title": rec.title,
            "tags": rec.tags,
            "collection": rec.collection,
        }))
    } else {
        Json(serde_json::json!({
            "ok": true,
            "saved": false,
            "bookmarked": false,
        }))
    }
}

#[derive(Deserialize)]
pub(crate) struct SaveRequest {
    #[serde(default)]
    url: String,
    #[serde(default)]
    html: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    pane: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    collection: Option<String>,
    #[serde(default)]
    workspace: Option<String>,
    #[serde(default)]
    bookmark: Option<bool>,
    #[serde(default)]
    allow_local: bool,
}

pub(crate) async fn post_save(
    State(state): State<AppState>,
    Json(req): Json<SaveRequest>,
) -> (StatusCode, Json<serde_json::Value>) {
    let bookmarked = req.bookmark.unwrap_or(true);

    // 1. Direct HTML supplied by caller (e.g. from a WebPane DOM capture)
    if let Some(html) = req.html.as_deref() {
        if req.url.trim().is_empty() {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "ok": false, "error": "url is required when supplying html" })),
            );
        }
        let extracted = grub_md::extract(html, &req.url);
        let title = req
            .title
            .as_deref()
            .filter(|t| !t.trim().is_empty())
            .unwrap_or(&extracted.title);
        return match state
            .web_index
            .upsert_extracted(
                &req.url,
                title,
                &extracted.clean_markdown,
                extracted.links.len(),
                bookmarked,
                "save",
                &req.tags,
                req.collection,
                req.workspace,
            )
            .await
        {
            Ok(outcome) => (
                StatusCode::OK,
                Json(serde_json::json!({
                    "ok": true,
                    "backend": "webpane_html",
                    "created": outcome.created,
                    "unchanged": outcome.unchanged,
                    "record": outcome.record,
                })),
            ),
            Err(e) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "ok": false, "error": e })),
            ),
        };
    }

    // 2. Capture from an open WebPane (either explicit `pane` or matching active web pane when `url` is empty)
    if req.pane.is_some() || req.url.trim().is_empty() {
        let resolved_uid = state
            .bridge
            .resolve_web_pane_uid(None, None, req.pane.as_deref())
            .await
            .ok();

        if let Some(uid) = resolved_uid {
            let cmd = serde_json::json!({ "type": "WebPaneContent", "uid": uid });
            if let Ok(raw) = state.bridge.send_command(cmd).await {
                let dom_res: serde_json::Value =
                    serde_json::from_str(&raw).unwrap_or(serde_json::Value::Null);
                if dom_res.get("success").and_then(|v| v.as_bool()) == Some(true) {
                    let page_url = dom_res["url"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&req.url)
                        .to_string();
                    let html = dom_res["html"].as_str().unwrap_or("");
                    if !page_url.is_empty() && !html.is_empty() {
                        let extracted = grub_md::extract(html, &page_url);
                        let title = req
                            .title
                            .as_deref()
                            .filter(|t| !t.trim().is_empty())
                            .or_else(|| dom_res["title"].as_str().filter(|t| !t.trim().is_empty()))
                            .unwrap_or(&extracted.title);
                        return match state
                            .web_index
                            .upsert_extracted(
                                &page_url,
                                title,
                                &extracted.clean_markdown,
                                extracted.links.len(),
                                bookmarked,
                                "save",
                                &req.tags,
                                req.collection,
                                req.workspace,
                            )
                            .await
                        {
                            Ok(outcome) => (
                                StatusCode::OK,
                                Json(serde_json::json!({
                                    "ok": true,
                                    "captured_from": "web_pane",
                                    "backend": "webpane",
                                    "created": outcome.created,
                                    "unchanged": outcome.unchanged,
                                    "record": outcome.record,
                                })),
                            ),
                            Err(e) => (
                                StatusCode::INTERNAL_SERVER_ERROR,
                                Json(serde_json::json!({ "ok": false, "error": e })),
                            ),
                        };
                    }
                }
            }
        }
        if req.url.trim().is_empty() {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "ok": false,
                    "error": "No URL provided and no open WebPane found to capture. Pass a URL like `!save https://example.com #tag`."
                })),
            );
        }
    }

    // 3. Direct SSRF-guarded HTTP fetch -> grub_md::extract -> persist
    match state
        .web_index
        .fetch_and_save(
            &req.url,
            bookmarked,
            "save",
            &req.tags,
            req.collection,
            req.workspace,
            req.allow_local,
        )
        .await
    {
        Ok((outcome, _urls)) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "ok": true,
                "captured_from": if outcome.backend == "grubcrawler" { "grubcrawler" } else { "http" },
                "backend": outcome.backend,
                "created": outcome.created,
                "unchanged": outcome.unchanged,
                "record": outcome.record,
            })),
        ),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": e })),
        ),
    }
}

#[derive(Deserialize)]
pub(crate) struct BookmarkRequest {
    id_or_url: String,
    #[serde(default)]
    bookmarked: Option<bool>,
}

pub(crate) async fn post_bookmark(
    State(state): State<AppState>,
    Json(req): Json<BookmarkRequest>,
) -> (StatusCode, Json<serde_json::Value>) {
    match state.web_index.set_bookmark(&req.id_or_url, req.bookmarked).await {
        Ok(rec) => (
            StatusCode::OK,
            Json(serde_json::json!({ "ok": true, "record": rec })),
        ),
        Err(e) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "ok": false, "error": e })),
        ),
    }
}

#[derive(Deserialize)]
pub(crate) struct TagRequest {
    id_or_url: String,
    #[serde(default)]
    add: Vec<String>,
    #[serde(default)]
    remove: Vec<String>,
    #[serde(default)]
    collection: Option<String>,
}

pub(crate) async fn post_tag(
    State(state): State<AppState>,
    Json(req): Json<TagRequest>,
) -> (StatusCode, Json<serde_json::Value>) {
    match state
        .web_index
        .update_tags(&req.id_or_url, &req.add, &req.remove, req.collection)
        .await
    {
        Ok(rec) => (
            StatusCode::OK,
            Json(serde_json::json!({ "ok": true, "record": rec })),
        ),
        Err(e) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "ok": false, "error": e })),
        ),
    }
}

pub(crate) async fn get_item(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> (StatusCode, Json<serde_json::Value>) {
    match state.web_index.read_markdown(&id).await {
        Some((rec, markdown)) => (
            StatusCode::OK,
            Json(serde_json::json!({ "ok": true, "record": rec, "markdown": markdown })),
        ),
        None => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "ok": false, "error": format!("No saved page '{id}'.") })),
        ),
    }
}

pub(crate) async fn delete_item(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> (StatusCode, Json<serde_json::Value>) {
    match state.web_index.delete_item(&id).await {
        Ok(rec) => (
            StatusCode::OK,
            Json(serde_json::json!({ "ok": true, "deleted": rec })),
        ),
        Err(e) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "ok": false, "error": e })),
        ),
    }
}

#[derive(Deserialize)]
pub(crate) struct CrawlRequest {
    url: String,
    #[serde(default)]
    depth: Option<usize>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    outbound_links: bool,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    collection: Option<String>,
    #[serde(default)]
    workspace: Option<String>,
    #[serde(default)]
    bookmark_root: bool,
    /// When true (used by Ghost tool `web_crawl`), waits up to 45s for the
    /// bounded crawl to complete before returning the final summary.
    #[serde(default)]
    wait: bool,
}

pub(crate) async fn post_crawl(
    State(state): State<AppState>,
    Json(req): Json<CrawlRequest>,
) -> (StatusCode, Json<serde_json::Value>) {
    let depth = req.depth.unwrap_or(DEFAULT_CRAWL_DEPTH);
    let limit = req.limit.unwrap_or(DEFAULT_CRAWL_LIMIT);
    match state
        .web_index
        .start_crawl(
            &req.url,
            depth,
            limit,
            req.outbound_links,
            req.tags,
            req.collection,
            req.workspace,
            req.bookmark_root,
        )
        .await
    {
        Ok(mut progress) => {
            if req.wait {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(45);
                while progress.status == "running" && std::time::Instant::now() < deadline {
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    if let Some(next) = state.web_index.crawl_status(&progress.job_id).await {
                        progress = next;
                    } else {
                        break;
                    }
                }
            }
            (
                StatusCode::OK,
                Json(serde_json::json!({ "ok": true, "job": progress })),
            )
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": e })),
        ),
    }
}

pub(crate) async fn get_crawl_status(
    State(state): State<AppState>,
    AxumPath(job_id): AxumPath<String>,
) -> (StatusCode, Json<serde_json::Value>) {
    match state.web_index.crawl_status(&job_id).await {
        Some(progress) => (
            StatusCode::OK,
            Json(serde_json::json!({ "ok": true, "job": progress })),
        ),
        None => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "ok": false, "error": format!("Unknown crawl job '{job_id}'.") })),
        ),
    }
}

pub(crate) async fn post_crawl_cancel(
    State(state): State<AppState>,
    AxumPath(job_id): AxumPath<String>,
) -> (StatusCode, Json<serde_json::Value>) {
    match state.web_index.cancel_crawl(&job_id).await {
        Some(progress) => (
            StatusCode::OK,
            Json(serde_json::json!({ "ok": true, "job": progress })),
        ),
        None => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "ok": false, "error": format!("Unknown crawl job '{job_id}'.") })),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store(tag: &str) -> WebIndexStore {
        let dir = std::env::temp_dir().join(format!(
            "hyperia_web_index_test_{}_{}",
            tag,
            now_epoch_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        WebIndexStore::new_at(dir)
    }

    #[tokio::test]
    async fn save_dedup_bookmark_toggle_and_lume_bm25_search() {
        let store = temp_store("bm25");

        let out1 = store
            .upsert_extracted(
                "https://news.ycombinator.com/item?id=999",
                "Show HN: Hyperia Local Lume Search",
                "# Hyperia Local Lume Search\nFast offline BM25 search with Rust and powermarks.",
                4,
                true,
                "save",
                &["rust".into(), "hn".into()],
                Some("reading".into()),
                Some("C:\\code\\hyperia".into()),
            )
            .await
            .unwrap();
        assert!(out1.created);
        assert!(!out1.unchanged);
        assert!(out1.record.bookmarked);

        // Content-hash dedup: identical save reports unchanged
        let out_dup = store
            .upsert_extracted(
                "https://news.ycombinator.com/item?id=999",
                "Show HN: Hyperia Local Lume Search",
                "# Hyperia Local Lume Search\nFast offline BM25 search with Rust and powermarks.",
                4,
                true,
                "save",
                &["rust".into()],
                None,
                None,
            )
            .await
            .unwrap();
        assert!(!out_dup.created);
        assert!(out_dup.unchanged);

        // Crawled-only page (not bookmarked)
        let out2 = store
            .upsert_extracted(
                "https://docs.rs/lume/latest",
                "Lume Crate Docs",
                "# Lume\nBM25 ranking engine for local knowledge archives.",
                10,
                false,
                "crawl",
                &["rust".into(), "docs".into()],
                Some("docs".into()),
                None,
            )
            .await
            .unwrap();
        assert!(!out2.record.bookmarked);

        // BM25 search across all pages
        let res_all = store.search("BM25 #rust", None, 0).await.unwrap();
        assert_eq!(res_all.total, 2);

        // Filter to ★ Bookmarked only
        let res_bm = store.search("bookmarked:true #rust", None, 0).await.unwrap();
        assert_eq!(res_bm.total, 1);
        assert_eq!(res_bm.hits[0].record.id, out1.record.id);

        // Toggle bookmark on crawled page -> becomes ★ Bookmarked
        let toggled = store.set_bookmark(&out2.record.id, None).await.unwrap();
        assert!(toggled.bookmarked);
        let res_bm2 = store.search("bookmarked:true", None, 0).await.unwrap();
        assert_eq!(res_bm2.total, 2);

        // Persistence across reload
        let reloaded = WebIndexStore::new_at(store.root_dir.clone());
        let found = reloaded.find_record(&out1.record.id).await.unwrap();
        assert_eq!(found.title, "Show HN: Hyperia Local Lume Search");
        assert!(found.bookmarked);

        let _ = std::fs::remove_dir_all(&store.root_dir);
    }
}
