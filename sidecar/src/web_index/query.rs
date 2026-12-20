//! Powermark & timewarp query parser for Hyperia's local web archive.
//!
//! Clean Rust implementation of the high-value search DSL without legacy quirks:
//! - Quote-aware tokenizer (preserves `"quoted phrases"` and `field:"quoted value"`).
//! - Extracts bare `http://` / `https://` URLs BEFORE splitting `field:value` on `:`.
//! - Multi-valued `#tag` filters (AND semantics).
//! - `@collection` filter, `~doc_id` lookup, `field:value` filters (`domain`, `host`,
//!   `site`, `url`, `title`, `source`, `bookmarked`, `collection`, `workspace`, `tag`).
//! - `^field=asc|desc` explicit sort order (never silently overwritten).
//! - `_start=N` and `_rows=N` pagination.
//! - `+timeword` rolling windows, timezone-aware calendar anchors, and explicit
//!   `+<ISO_START>_<ISO_END>` ranges (returns a typed error on malformed ISO ranges
//!   instead of silently falling back).

use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SortField {
    Relevance,
    SavedAt,
    Title,
    Domain,
    Bookmarked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SortDir {
    Asc,
    Desc,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TimeRange {
    pub raw: String,
    pub start_ms: i64,
    pub end_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ParsedQuery {
    pub free_text: String,
    pub urls: Vec<String>,
    pub tags: Vec<String>,
    pub collection: Option<String>,
    pub doc_id: Option<String>,
    pub domain: Option<String>,
    pub title_contains: Option<String>,
    pub source: Option<String>,
    pub workspace: Option<String>,
    pub bookmarked: Option<bool>,
    pub time_range: Option<TimeRange>,
    pub sort_field: SortField,
    pub sort_dir: SortDir,
    pub explicit_sort: bool,
    pub start: usize,
    pub rows: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryParseError {
    pub message: String,
}

impl std::fmt::Display for QueryParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for QueryParseError {}

/// Quote-aware tokenizer that keeps `field:"quoted value"` and `"quoted phrase"` intact.
fn tokenize(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = input.chars().peekable();

    while let Some(c) = chars.next() {
        match c {
            '\\' if in_quotes => {
                if let Some(next) = chars.next() {
                    cur.push(next);
                }
            }
            '"' => {
                in_quotes = !in_quotes;
                cur.push('"');
            }
            c if c.is_whitespace() && !in_quotes => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(c),
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

fn unquote(s: &str) -> String {
    let trimmed = s.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        trimmed[1..trimmed.len() - 1].to_string()
    } else {
        trimmed.to_string()
    }
}

fn is_bare_url(tok: &str) -> bool {
    let lower = tok.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// Parse a powermark + timewarp query string.
/// `now_ms` is UTC epoch milliseconds; `tz_offset_mins` is local timezone offset
/// in minutes east of UTC (e.g. `-300` for EST, `0` for UTC).
pub fn parse_query(
    input: &str,
    now_ms: i64,
    tz_offset_mins: i32,
) -> Result<ParsedQuery, QueryParseError> {
    let mut q = ParsedQuery {
        free_text: String::new(),
        urls: Vec::new(),
        tags: Vec::new(),
        collection: None,
        doc_id: None,
        domain: None,
        title_contains: None,
        source: None,
        workspace: None,
        bookmarked: None,
        time_range: None,
        sort_field: SortField::SavedAt,
        sort_dir: SortDir::Desc,
        explicit_sort: false,
        start: 0,
        rows: 20,
    };

    let mut free_terms: Vec<String> = Vec::new();

    for raw_tok in tokenize(input) {
        let tok = raw_tok.trim();
        if tok.is_empty() {
            continue;
        }

        // 1. Extract bare URLs BEFORE splitting `field:value` on `:`.
        let unq = unquote(tok);
        if is_bare_url(&unq) {
            q.urls.push(unq);
            continue;
        }

        // 2. `#tag` (multi-value)
        if let Some(rest) = tok.strip_prefix('#') {
            let tag = unquote(rest).trim().to_ascii_lowercase();
            if !tag.is_empty() && !q.tags.contains(&tag) {
                q.tags.push(tag);
            }
            continue;
        }

        // 3. `@collection`
        if let Some(rest) = tok.strip_prefix('@') {
            let col = unquote(rest).trim().to_ascii_lowercase();
            if !col.is_empty() {
                q.collection = Some(col);
            }
            continue;
        }

        // 4. `~doc_id`
        if let Some(rest) = tok.strip_prefix('~') {
            let id = unquote(rest).trim().to_ascii_lowercase();
            if !id.is_empty() {
                q.doc_id = Some(id);
            }
            continue;
        }

        // 5. `+timeword`
        if let Some(rest) = tok.strip_prefix('+') {
            let tw = unquote(rest).trim().to_string();
            if !tw.is_empty() {
                let range = parse_timeword(&tw, now_ms, tz_offset_mins)?;
                q.time_range = Some(range);
            }
            continue;
        }

        // 6. `^field=asc|desc` or `^field`
        if let Some(rest) = tok.strip_prefix('^') {
            let (field_raw, dir_raw) = match rest.split_once('=') {
                Some((f, d)) => (f.trim().to_ascii_lowercase(), Some(d.trim().to_ascii_lowercase())),
                None => (rest.trim().to_ascii_lowercase(), None),
            };
            let field = match field_raw.as_str() {
                "saved" | "saved_at" | "updated" | "updated_at" | "date" | "time" => SortField::SavedAt,
                "title" | "name" => SortField::Title,
                "domain" | "host" | "site" => SortField::Domain,
                "score" | "rel" | "relevance" => SortField::Relevance,
                "bookmarked" | "star" | "starred" => SortField::Bookmarked,
                other => {
                    return Err(QueryParseError {
                        message: format!(
                            "Unknown sort field '^{other}'. Valid fields: saved_at, title, domain, score, bookmarked."
                        ),
                    });
                }
            };
            let dir = match dir_raw.as_deref() {
                None | Some("") | Some("desc") => SortDir::Desc,
                Some("asc") => SortDir::Asc,
                Some(other) => {
                    return Err(QueryParseError {
                        message: format!("Invalid sort direction '{other}' for '^{field_raw}'. Use asc or desc."),
                    });
                }
            };
            q.sort_field = field;
            q.sort_dir = dir;
            q.explicit_sort = true;
            continue;
        }

        // 7. `_start=N` / `_rows=N`
        if let Some(rest) = tok.strip_prefix("_start=") {
            let n = rest.parse::<usize>().map_err(|_| QueryParseError {
                message: format!("Invalid _start value '{rest}' (expected non-negative integer)."),
            })?;
            q.start = n;
            continue;
        }
        if let Some(rest) = tok.strip_prefix("_rows=") {
            let n = rest.parse::<usize>().map_err(|_| QueryParseError {
                message: format!("Invalid _rows value '{rest}' (expected positive integer)."),
            })?;
            q.rows = n.clamp(1, 200);
            continue;
        }

        // 8. `field:value` / `field:"quoted value"` (only when field name is valid ASCII ident)
        if !tok.starts_with('"') {
            if let Some((field_raw, val_raw)) = tok.split_once(':') {
                let field_lc = field_raw.to_ascii_lowercase();
                if !field_lc.is_empty()
                    && field_lc.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                {
                    let val = unquote(val_raw);
                    match field_lc.as_str() {
                        "domain" | "host" | "site" => {
                            if !val.is_empty() {
                                q.domain = Some(val.to_ascii_lowercase());
                            }
                            continue;
                        }
                        "url" => {
                            if !val.is_empty() {
                                q.urls.push(val);
                            }
                            continue;
                        }
                        "title" => {
                            if !val.is_empty() {
                                q.title_contains = Some(val.to_ascii_lowercase());
                            }
                            continue;
                        }
                        "source" => {
                            if !val.is_empty() {
                                q.source = Some(val.to_ascii_lowercase());
                            }
                            continue;
                        }
                        "collection" | "spool" => {
                            if !val.is_empty() {
                                q.collection = Some(val.to_ascii_lowercase());
                            }
                            continue;
                        }
                        "workspace" | "dir" => {
                            if !val.is_empty() {
                                q.workspace = Some(val);
                            }
                            continue;
                        }
                        "tag" | "tags" => {
                            for part in val.split(',') {
                                let t = part.trim().to_ascii_lowercase();
                                if !t.is_empty() && !q.tags.contains(&t) {
                                    q.tags.push(t);
                                }
                            }
                            continue;
                        }
                        "bookmarked" | "bookmark" | "starred" | "star" => {
                            match val.to_ascii_lowercase().as_str() {
                                "true" | "1" | "yes" => q.bookmarked = Some(true),
                                "false" | "0" | "no" => q.bookmarked = Some(false),
                                other => {
                                    return Err(QueryParseError {
                                        message: format!(
                                            "Invalid boolean '{other}' for '{field_lc}:' (use true or false)."
                                        ),
                                    });
                                }
                            }
                            continue;
                        }
                        _ => {}
                    }
                }
            }
        }

        // 9. Everything else becomes free-text BM25 query terms.
        let clean = unquote(tok);
        if !clean.is_empty() {
            free_terms.push(clean);
        }
    }

    q.free_text = free_terms.join(" ");
    if !q.explicit_sort && !q.free_text.is_empty() {
        q.sort_field = SortField::Relevance;
        q.sort_dir = SortDir::Desc;
    }

    Ok(q)
}

// ---------------------------------------------------------------------------
// Timewarp: rolling windows, calendar anchors, and explicit ISO ranges
// ---------------------------------------------------------------------------

const MS_PER_HOUR: i64 = 3_600_000;
const MS_PER_DAY: i64 = 86_400_000;

/// Howard Hinnant civil-date conversion: days since 1970-01-01 -> (year, month 1..12, day 1..31).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365; // [0, 399]
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let y = y + if m <= 2 { 1 } else { 0 };
    (y, m as u32, d as u32)
}

/// Howard Hinnant civil-date conversion: (year, month 1..12, day 1..31) -> days since 1970-01-01.
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = m as u64;
    let d = d as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

fn is_leap_year(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0)
}

fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => if is_leap_year(y) { 29 } else { 28 },
        _ => 30,
    }
}

/// Local midnight (00:00:00.000 in `tz_offset_mins`) converted back to UTC epoch ms.
fn local_midnight_utc_ms(days: i64, tz_offset_mins: i32) -> i64 {
    days * MS_PER_DAY - (tz_offset_mins as i64) * 60_000
}

/// Parse an ISO-8601 date (`YYYY-MM-DD`) or UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`).
/// When `end_of_day` is true and only a date is supplied, returns 23:59:59.999 of that date.
fn parse_iso_instant(s: &str, tz_offset_mins: i32, end_of_day: bool) -> Result<i64, QueryParseError> {
    let s = s.trim();
    let (date_part, time_part) = match s.split_once('T').or_else(|| s.split_once('t')) {
        Some((d, t)) => (d, Some(t)),
        None => (s, None),
    };
    let parts: Vec<&str> = date_part.split('-').collect();
    if parts.len() != 3 || parts[0].len() != 4 || parts[1].len() != 2 || parts[2].len() != 2 {
        return Err(QueryParseError {
            message: format!("Invalid ISO date '{s}'. Expected YYYY-MM-DD or YYYY-MM-DDTHH:MM:SSZ."),
        });
    }
    let y: i64 = parts[0].parse().map_err(|_| QueryParseError {
        message: format!("Invalid year in ISO date '{s}'."),
    })?;
    let m: u32 = parts[1].parse().map_err(|_| QueryParseError {
        message: format!("Invalid month in ISO date '{s}'."),
    })?;
    let d: u32 = parts[2].parse().map_err(|_| QueryParseError {
        message: format!("Invalid day in ISO date '{s}'."),
    })?;
    if !(1..=12).contains(&m) || d == 0 || d > days_in_month(y, m) {
        return Err(QueryParseError {
            message: format!("Out-of-range calendar date '{s}'."),
        });
    }
    let days = days_from_civil(y, m, d);

    let Some(tp) = time_part else {
        let base = local_midnight_utc_ms(days, tz_offset_mins);
        return Ok(if end_of_day { base + MS_PER_DAY - 1 } else { base });
    };

    let (hms, explicit_tz_mins) = if let Some(stripped) = tp.strip_suffix('Z').or_else(|| tp.strip_suffix('z')) {
        (stripped, 0i32)
    } else {
        (tp, tz_offset_mins)
    };
    let hms_clean = hms.split('.').next().unwrap_or(hms);
    let tparts: Vec<&str> = hms_clean.split(':').collect();
    if tparts.len() != 3 {
        return Err(QueryParseError {
            message: format!("Invalid ISO time in '{s}'. Expected HH:MM:SS."),
        });
    }
    let hh: i64 = tparts[0].parse().map_err(|_| QueryParseError {
        message: format!("Invalid hour in '{s}'."),
    })?;
    let mm: i64 = tparts[1].parse().map_err(|_| QueryParseError {
        message: format!("Invalid minute in '{s}'."),
    })?;
    let ss: i64 = tparts[2].parse().map_err(|_| QueryParseError {
        message: format!("Invalid second in '{s}'."),
    })?;
    if !(0..24).contains(&hh) || !(0..60).contains(&mm) || !(0..60).contains(&ss) {
        return Err(QueryParseError {
            message: format!("Out-of-range time in '{s}'."),
        });
    }
    let ms = days * MS_PER_DAY + (hh * 3600 + mm * 60 + ss) * 1000 - (explicit_tz_mins as i64) * 60_000;
    Ok(ms)
}

pub fn parse_timeword(raw: &str, now_ms: i64, tz_offset_mins: i32) -> Result<TimeRange, QueryParseError> {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();

    // Explicit ISO range: `<ISO_START>_<ISO_END>` (detect by leading 4 digits + `-`)
    if trimmed.len() >= 10
        && trimmed.as_bytes()[0..4].iter().all(|b| b.is_ascii_digit())
        && trimmed.as_bytes()[4] == b'-'
    {
        let Some((left, right)) = trimmed.split_once('_') else {
            return Err(QueryParseError {
                message: format!(
                    "Malformed ISO range '+{trimmed}'. Expected '+YYYY-MM-DD_YYYY-MM-DD'."
                ),
            });
        };
        let start_ms = parse_iso_instant(left, tz_offset_mins, false)?;
        let end_ms = parse_iso_instant(right, tz_offset_mins, true)?;
        if end_ms < start_ms {
            return Err(QueryParseError {
                message: format!("ISO range '+{trimmed}' has end before start."),
            });
        }
        return Ok(TimeRange {
            raw: trimmed.to_string(),
            start_ms,
            end_ms,
        });
    }

    let tz_ms = (tz_offset_mins as i64) * 60_000;
    let local_now_ms = now_ms + tz_ms;
    let local_days = local_now_ms.div_euclid(MS_PER_DAY);
    let (year, month, _day) = civil_from_days(local_days);

    let (start_ms, end_ms) = match lower.as_str() {
        "alltime" | "all_time" | "all" => (0, now_ms),
        "lasthour" | "last_hour" => (now_ms - MS_PER_HOUR, now_ms),
        "lastday" | "last_day" => (now_ms - MS_PER_DAY, now_ms),
        "lastweek" | "last_week" => (now_ms - 7 * MS_PER_DAY, now_ms),
        "lastmonth" | "last_month" => (now_ms - 30 * MS_PER_DAY, now_ms),
        "today" => (local_midnight_utc_ms(local_days, tz_offset_mins), now_ms),
        "yesterday" => (
            local_midnight_utc_ms(local_days - 1, tz_offset_mins),
            local_midnight_utc_ms(local_days, tz_offset_mins) - 1,
        ),
        "daybeforeyesterday" | "day_before_yesterday" => (
            local_midnight_utc_ms(local_days - 2, tz_offset_mins),
            local_midnight_utc_ms(local_days - 1, tz_offset_mins) - 1,
        ),
        "thisweek" | "this_week" => {
            // 1970-01-01 was Thursday (3 if Mon=0). Monday-start week:
            let dow_mon0 = (local_days + 3).rem_euclid(7);
            (local_midnight_utc_ms(local_days - dow_mon0, tz_offset_mins), now_ms)
        }
        "thismonth" | "this_month" => {
            let first = days_from_civil(year, month, 1);
            (local_midnight_utc_ms(first, tz_offset_mins), now_ms)
        }
        "thisyear" | "this_year" => {
            let first = days_from_civil(year, 1, 1);
            (local_midnight_utc_ms(first, tz_offset_mins), now_ms)
        }
        "lastyear" | "last_year" => {
            let first = days_from_civil(year - 1, 1, 1);
            let next_first = days_from_civil(year, 1, 1);
            (
                local_midnight_utc_ms(first, tz_offset_mins),
                local_midnight_utc_ms(next_first, tz_offset_mins) - 1,
            )
        }
        other => {
            // Rolling `+last<N>[h|d|w|m]` (bare `+last<N>` defaults to hours)
            let suffix = other
                .strip_prefix("last_")
                .or_else(|| other.strip_prefix("last"))
                .ok_or_else(|| QueryParseError {
                    message: format!(
                        "Unknown timeword '+{trimmed}'. Try +today, +yesterday, +thisweek, +thismonth, +last24h, +last7d, +lastweek, or +YYYY-MM-DD_YYYY-MM-DD."
                    ),
                })?;
            let (num_str, unit) = if let Some(s) = suffix.strip_suffix('h') {
                (s, 'h')
            } else if let Some(s) = suffix.strip_suffix('d') {
                (s, 'd')
            } else if let Some(s) = suffix.strip_suffix('w') {
                (s, 'w')
            } else if let Some(s) = suffix.strip_suffix('m') {
                (s, 'm')
            } else {
                (suffix, 'h')
            };
            let n: i64 = num_str.parse().map_err(|_| QueryParseError {
                message: format!("Invalid rolling timeword '+{trimmed}'."),
            })?;
            if n <= 0 || n > 10_000 {
                return Err(QueryParseError {
                    message: format!("Out-of-range rolling window '+{trimmed}'."),
                });
            }
            let delta = match unit {
                'h' => n * MS_PER_HOUR,
                'd' => n * MS_PER_DAY,
                'w' => n * 7 * MS_PER_DAY,
                'm' => n * 30 * MS_PER_DAY,
                _ => n * MS_PER_HOUR,
            };
            (now_ms.saturating_sub(delta), now_ms)
        }
    };

    Ok(TimeRange {
        raw: trimmed.to_string(),
        start_ms,
        end_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc_ms(y: i64, m: u32, d: u32, hh: i64, mm: i64, ss: i64) -> i64 {
        days_from_civil(y, m, d) * MS_PER_DAY + (hh * 3600 + mm * 60 + ss) * 1000
    }

    #[test]
    fn preserves_bare_urls_with_colons_and_parses_all_powermarks() {
        let now = utc_ms(2026, 12, 20, 15, 30, 0);
        let q = parse_query(
            r#"rust threads https://news.ycombinator.com/item?id=123 #rust #HN @reading ~a1b2c3d4 domain:news.ycombinator.com title:"Show HN" bookmarked:true +today ^saved_at=asc _start=10 _rows=25"#,
            now,
            0,
        )
        .unwrap();

        assert_eq!(q.free_text, "rust threads");
        assert_eq!(q.urls, vec!["https://news.ycombinator.com/item?id=123"]);
        assert_eq!(q.tags, vec!["rust", "hn"]);
        assert_eq!(q.collection.as_deref(), Some("reading"));
        assert_eq!(q.doc_id.as_deref(), Some("a1b2c3d4"));
        assert_eq!(q.domain.as_deref(), Some("news.ycombinator.com"));
        assert_eq!(q.title_contains.as_deref(), Some("show hn"));
        assert_eq!(q.bookmarked, Some(true));
        assert_eq!(q.sort_field, SortField::SavedAt);
        assert_eq!(q.sort_dir, SortDir::Asc);
        assert!(q.explicit_sort);
        assert_eq!(q.start, 10);
        assert_eq!(q.rows, 25);

        let tr = q.time_range.unwrap();
        assert_eq!(tr.start_ms, utc_ms(2026, 12, 20, 0, 0, 0));
        assert_eq!(tr.end_ms, now);
    }

    #[test]
    fn calendar_boundaries_handle_sunday_month_and_year_rollover() {
        // 2026-12-20 is a Sunday. Monday of that week is 2026-12-14.
        let now = utc_ms(2026, 12, 20, 18, 0, 0);
        let wk = parse_timeword("thisweek", now, 0).unwrap();
        assert_eq!(wk.start_ms, utc_ms(2026, 12, 14, 0, 0, 0));

        // Timezone aware: 2026-01-01 02:00 UTC is still 2025-12-31 21:00 in UTC-5 (-300m).
        let ny_eve = utc_ms(2026, 1, 1, 2, 0, 0);
        let ty = parse_timeword("thisyear", ny_eve, -300).unwrap();
        assert_eq!(ty.start_ms, utc_ms(2025, 1, 1, 5, 0, 0));
        let ly = parse_timeword("lastyear", ny_eve, -300).unwrap();
        assert_eq!(ly.start_ms, utc_ms(2024, 1, 1, 5, 0, 0));
        assert_eq!(ly.end_ms, utc_ms(2025, 1, 1, 5, 0, 0) - 1);
    }

    #[test]
    fn rolling_windows_and_explicit_iso_ranges() {
        let now = utc_ms(2026, 6, 15, 12, 0, 0);
        let r3d = parse_timeword("last3d", now, 0).unwrap();
        assert_eq!(r3d.start_ms, now - 3 * MS_PER_DAY);

        let r6h = parse_timeword("last6", now, 0).unwrap();
        assert_eq!(r6h.start_ms, now - 6 * MS_PER_HOUR);

        let iso = parse_timeword("2026-02-01_2026-02-28", now, 0).unwrap();
        assert_eq!(iso.start_ms, utc_ms(2026, 2, 1, 0, 0, 0));
        assert_eq!(iso.end_ms, utc_ms(2026, 2, 28, 23, 59, 59) + 999);
    }

    #[test]
    fn malformed_iso_range_returns_typed_error_instead_of_fallback() {
        let now = utc_ms(2026, 6, 15, 12, 0, 0);
        assert!(parse_query("+2026-02-30_2026-03-01", now, 0).is_err());
        assert!(parse_query("+2026-05-10_2026-05-01", now, 0).is_err());
        assert!(parse_query("+2026-05-10", now, 0).is_err());
        assert!(parse_query("+not_a_real_word", now, 0).is_err());
    }
}
