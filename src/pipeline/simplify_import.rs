//! Simplify Job Tracker CSV (`Simplify_Tracked_Jobs_YYYY-MM-DD.csv`) -> `applications.csv`.
//!
//! Idempotent reconciliation: new applications are appended, existing `applications.csv` rows
//! preserve user notes/metadata while syncing newer or progressed statuses from Simplify,
//! re-importing the same export is a no-op, and matching `postings.csv` rows are marked `applied`.

use crate::models::{Application, Posting, SimplifyCsvRow};
use crate::pipeline::normalize::{company_match_key, normalize_company, normalize_title, title_match_key, url_match_key};
use crate::storage::{
    read_applications, read_postings, write_applications, write_postings, APPLICATIONS_FILE,
    POSTINGS_FILE,
};
use anyhow::{bail, Context, Result};
use chrono::NaiveDate;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const SIMPLIFY_EXPORT_PREFIX: &str = "Simplify_Tracked_Jobs_";

#[derive(Debug, Clone, Default, Serialize)]
pub struct ImportSummary {
    pub source_file: String,
    pub total_rows: usize,
    pub added_applications: usize,
    pub updated_applications: usize,
    pub skipped_duplicates: usize,
    pub marked_postings_applied: usize,
}

fn is_simplify_export_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with(&SIMPLIFY_EXPORT_PREFIX.to_ascii_lowercase()) && lower.ends_with(".csv")
}

/// Newest `Simplify_Tracked_Jobs_*.csv` in `downloads_dir` (including browser duplicates like
/// `Simplify_Tracked_Jobs_2026-12-09 (1).csv`) by modified time, ties broken by file name
/// descending.
pub fn find_newest_simplify_csv(downloads_dir: &Path) -> Option<PathBuf> {
    fs::read_dir(downloads_dir)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let name = path.file_name()?.to_str()?.to_string();
            if !is_simplify_export_name(&name) {
                return None;
            }
            let meta = fs::metadata(&path).ok()?;
            if !meta.is_file() {
                return None;
            }
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            Some((modified, name, path))
        })
        .max_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)))
        .map(|(_, _, path)| path)
}

pub fn import_simplify_csv(csv_path: &Path, data_dir: &Path) -> Result<ImportSummary> {
    let bytes = fs::read(csv_path)
        .with_context(|| format!("Failed to read Simplify export {}", csv_path.display()))?;
    import_simplify_bytes(&bytes, &csv_path.display().to_string(), data_dir)
}

pub fn import_simplify_bytes(
    csv_bytes: &[u8],
    source_label: &str,
    data_dir: &Path,
) -> Result<ImportSummary> {
    let _lock = crate::storage::DataDirLock::acquire(data_dir)?;
    let rows = parse_simplify_rows(csv_bytes)
        .with_context(|| format!("Failed to parse Simplify export {source_label}"))?;

    let apps_existed = data_dir.join(APPLICATIONS_FILE).exists();
    let mut apps = read_applications(data_dir)?;
    let mut index = MatchIndex::from_applications(&apps);

    let mut summary = ImportSummary {
        source_file: source_label.to_string(),
        ..Default::default()
    };

    for row in &rows {
        if row.company_name.trim().is_empty() && row.job_title.trim().is_empty() {
            continue;
        }
        summary.total_rows += 1;
        if is_unsubmitted_status(&row.status) {
            // Bookmarked-but-not-applied jobs never belong in applications.csv.
            continue;
        }
        let app = map_row(row);
        let key = MatchKey::new(&app.company, &app.role, &app.job_url, &app.date_applied);
        if let Some(existing_idx) = index.find_match(&key) {
            if maybe_update_status(&mut apps[existing_idx], &app) {
                summary.updated_applications += 1;
            } else {
                summary.skipped_duplicates += 1;
            }
            continue;
        }
        let idx = apps.len();
        index.insert(idx, key);
        apps.push(app);
        summary.added_applications += 1;
    }

    if summary.added_applications > 0 || summary.updated_applications > 0 || !apps_existed {
        write_applications(data_dir, &apps)?;
    }

    if data_dir.join(POSTINGS_FILE).exists() {
        let mut postings = read_postings(data_dir)?;
        // Duplicates may have a less specific Simplify title than the saved
        // application. Only the reconciled role can mark other postings applied.
        let marked = index.mark_applied(&mut postings);
        if marked > 0 {
            write_postings(data_dir, &postings)?;
        }
        summary.marked_postings_applied = marked;
    }

    Ok(summary)
}

fn parse_simplify_rows(csv_bytes: &[u8]) -> Result<Vec<SimplifyCsvRow>> {
    let bytes = csv_bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(csv_bytes);
    let mut rdr = csv::ReaderBuilder::new()
        .flexible(true)
        .trim(csv::Trim::None)
        .from_reader(bytes);
    let headers: csv::StringRecord = rdr
        .headers()
        .context("Failed to read CSV header row")?
        .iter()
        .map(str::trim)
        .collect();
    for required in ["Job Title", "Company Name"] {
        if !headers.iter().any(|h| h == required) {
            bail!(
                "not a Simplify tracked-jobs export: missing `{required}` column (found: {})",
                headers.iter().collect::<Vec<_>>().join(", ")
            );
        }
    }
    rdr.set_headers(headers);

    let mut rows = Vec::new();
    for (idx, record) in rdr.deserialize::<SimplifyCsvRow>().enumerate() {
        rows.push(record.with_context(|| format!("Failed to parse CSV row {}", idx + 2))?);
    }
    Ok(rows)
}

fn is_unsubmitted_status(status: &str) -> bool {
    let s = status.trim().to_ascii_lowercase().replace([' ', '-'], "_");
    matches!(
        s.as_str(),
        "saved" | "bookmarked" | "wishlist" | "interested" | "not_applied"
    )
}

/// `APPLIED` -> `Applied`, `IN_REVIEW` -> `In Review`, `SCREENING` -> `Screening`.
/// A blank status means the job is tracked as applied.
fn title_case_status(status: &str) -> String {
    let words: Vec<String> = status
        .split(['_', '-', ' '])
        .filter(|w| !w.is_empty())
        .map(|w| {
            let lower = w.to_lowercase();
            let mut chars = lower.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().chain(chars).collect(),
                None => String::new(),
            }
        })
        .collect();
    if words.is_empty() {
        "Applied".to_string()
    } else {
        words.join(" ")
    }
}

fn status_rank(status: &str) -> u8 {
    let s = status
        .trim()
        .to_ascii_lowercase()
        .replace(['_', '-'], " ");
    let collapsed: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    match collapsed.as_str() {
        "" => 0,
        "applied" | "submitted" => 1,
        "in review" | "under review" | "screening" | "screen" | "online assessment" | "oa"
        | "assessment" => 2,
        "interviewing" | "interview" | "phone screen" | "technical screen" | "onsite"
        | "final round" | "final" => 3,
        "offer" | "accepted" | "rejected" | "withdrawn" | "ghosted" | "declined" | "closed" => 4,
        _ => 2,
    }
}

/// Sync a newer or progressed status from Simplify into an existing application row while
/// preserving all other user-maintained fields (notes, next steps, sources, titles, URLs).
fn maybe_update_status(existing: &mut Application, incoming: &Application) -> bool {
    let incoming_status = incoming.current_status.trim();
    if incoming_status.is_empty() {
        return false;
    }
    let existing_status = existing.current_status.trim();
    if existing_status.eq_ignore_ascii_case(incoming_status) {
        return false;
    }

    let should_update = if existing_status.is_empty() {
        true
    } else {
        let existing_date = parse_applied_date(&existing.last_update_date);
        let incoming_date = parse_applied_date(&incoming.last_update_date);
        match (existing_date, incoming_date) {
            (Some(ed), Some(id)) => {
                if id > ed {
                    true
                } else if id == ed {
                    status_rank(incoming_status) > status_rank(existing_status)
                } else {
                    false
                }
            }
            (None, Some(_)) => status_rank(incoming_status) >= status_rank(existing_status),
            (_, None) => status_rank(incoming_status) > status_rank(existing_status),
        }
    };

    if !should_update {
        return false;
    }

    existing.current_status = incoming_status.to_string();
    let incoming_date_str = incoming.last_update_date.trim();
    if !incoming_date_str.is_empty() {
        existing.last_update_date = incoming_date_str.to_string();
    }
    true
}

fn map_row(row: &SimplifyCsvRow) -> Application {
    Application {
        company: row.company_name.trim().to_string(),
        role: row.job_title.trim().to_string(),
        location: row.location.trim().to_string(),
        date_applied: row.applied_date.trim().to_string(),
        current_status: title_case_status(&row.status),
        last_update_date: row.status_date.trim().to_string(),
        next_step_or_deadline: String::new(),
        sources: "Simplify".to_string(),
        job_url: row.job_url.trim().to_string(),
        notes: row.notes.trim().to_string(),
    }
}

/// Extract a stable Simplify click-redirect ID (`simplify.jobs/jobs/click/<uuid>`) when
/// present. Unlike cross-source posting matching, Simplify exports and `applications.csv` share
/// this exact per-listing UUID, so it is a reliable 1:1 duplicate key during import.
fn simplify_click_key(raw_url: &str) -> Option<String> {
    let trimmed = raw_url.trim();
    let lower = trimmed.to_ascii_lowercase();
    let idx = lower.find("simplify.jobs/jobs/click/")?;
    let after = &lower[idx + "simplify.jobs/jobs/click/".len()..];
    let id = after.split(['?', '#', '/']).next()?.trim();
    if id.len() >= 8 {
        Some(format!("simplify-click:{id}"))
    } else {
        None
    }
}

fn parse_applied_date(raw: &str) -> Option<NaiveDate> {
    let s = raw.trim();
    let head = s.get(..10).unwrap_or(s);
    NaiveDate::parse_from_str(head, "%Y-%m-%d")
        .or_else(|_| NaiveDate::parse_from_str(s, "%m/%d/%Y"))
        .ok()
}

/// Strip parenthetical qualifiers like `(Charter)` or `(S&P Global)`.
fn strip_parens(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut depth = 0u32;
    for ch in s.chars() {
        match ch {
            '(' => {
                depth += 1;
                out.push(' ');
            }
            ')' => {
                depth = depth.saturating_sub(1);
                out.push(' ');
            }
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    out
}

const COMPANY_QUALIFIERS: &[&str] = &[
    "the",
    "technologies",
    "technology",
    "software",
    "industries",
    "semiconductor",
    "systems",
    "solutions",
    "group",
    "care",
    "automation",
    "trading",
    "institute",
    "capital",
    "mobility",
    "automotive",
    "enterprises",
    "reinsurance",
    "insurance",
    "financial",
    "company",
    "hamilton",
    "home",
    "comfort",
    "rent",
    "a",
    "car",
    "mission",
    "division",
    "careers",
    "page",
    "international",
    "southern",
    "california",
    "ww",
    "global",
    "usa",
    "us",
];

fn core_company_tokens(raw: &str) -> Vec<String> {
    let cleaned = normalize_company(&strip_parens(raw));
    let filtered: Vec<String> = cleaned
        .split_whitespace()
        .filter(|t| !COMPANY_QUALIFIERS.contains(t))
        .map(|s| s.to_string())
        .collect();
    if filtered.is_empty() {
        cleaned.split_whitespace().map(|s| s.to_string()).collect()
    } else {
        filtered
    }
}

const ACRONYM_STOPWORDS: &[&str] = &["of", "and", "the", "for", "in", "at", "by", "co", "company", "inc", "llc", "ltd", "corp", "corporation"];

/// Compute uppercase-style initials (lowercased) of a multi-word company name
/// (e.g. `Reinsurance Group of America` -> `Some("rga")`, `International Business Machines` -> `Some("ibm")`).
fn company_acronym(raw: &str) -> Option<String> {
    let cleaned = normalize_company(&strip_parens(raw));
    let words: Vec<&str> = cleaned
        .split_whitespace()
        .filter(|w| !ACRONYM_STOPWORDS.contains(w))
        .collect();
    if words.len() < 3 || words.len() > 6 {
        return None;
    }
    let acronym: String = words
        .iter()
        .filter_map(|w| w.chars().next())
        .filter(|c| c.is_ascii_alphabetic())
        .collect();
    (acronym.len() >= 3).then_some(acronym)
}

fn is_year_digits(digits: &str) -> bool {
    digits.len() == 4
        && digits
            .parse::<u32>()
            .is_ok_and(|y| (2020..=2035).contains(&y))
}

/// Extract a requisition ID token from a Workday/Phenom/ATS URL (e.g. `J28414` from
/// `..._J28414-1` or `jobSeqNo=RGORGOUSJ28414EXTERNALENUS`, `R3002570` from `..._R3002570`,
/// or full `R2026-2684` when a year prefix is followed by a multi-digit sequence number).
fn extract_req_id(raw_url: &str) -> Option<String> {
    let u = raw_url.trim();
    if u.is_empty() {
        return None;
    }
    // 1. Workday / slug suffix like `_J28414-1`, `_R3002570`, `_JR111861`, `_R2026-2684`
    if let Some(after_job) = u.rsplit('/').next() {
        let base = after_job.split(['?', '#']).next().unwrap_or("");
        if let Some((_, suffix)) = base.rsplit_once('_') {
            let mut parts = suffix.split('-');
            let head = parts.next().unwrap_or("");
            let tail = parts.next();
            let extra = parts.next();
            if extra.is_none() && is_req_id_token(head) {
                let b = head.as_bytes();
                let alpha_end = b.iter().take_while(|c| c.is_ascii_alphabetic()).count();
                let digits = &head[alpha_end..];
                if let Some(t) = tail {
                    if !t.is_empty() && t.bytes().all(|c| c.is_ascii_digit()) {
                        // Keep multi-digit sequence suffixes intact (e.g. R2026-2684 vs R2026-2591)
                        if t.len() >= 2 {
                            return Some(format!("{}-{t}", head.to_ascii_uppercase()));
                        }
                        // Single-digit `-1`/`-2` is Workday's repost/location suffix; only strip when head isn't a bare year
                        if !is_year_digits(digits) {
                            return Some(head.to_ascii_uppercase());
                        }
                    }
                } else if !is_year_digits(digits) {
                    return Some(head.to_ascii_uppercase());
                }
            }
        }
    }
    // 2. Phenom `jobSeqNo=RGORGOUSJ28414EXTERNALENUS` (look for embedded `[A-Z]{1,3}\d{4,7}`)
    if let Some(idx) = u.to_ascii_lowercase().find("jobseqno=") {
        let val = &u[idx + "jobseqno=".len()..];
        let val = val.split(['&', '#']).next().unwrap_or("");
        let bytes = val.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i].is_ascii_digit() {
                let d_start = i;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                let d_len = i - d_start;
                let digits = &val[d_start..i];
                if (4..=7).contains(&d_len)
                    && !is_year_digits(digits)
                    && d_start >= 1
                    && bytes[d_start - 1].is_ascii_alphabetic()
                {
                    let prefix_start = if d_start >= 2 && bytes[d_start - 2..d_start].eq_ignore_ascii_case(b"jr") {
                        d_start - 2
                    } else {
                        d_start - 1
                    };
                    return Some(val[prefix_start..i].to_ascii_uppercase());
                }
            } else {
                i += 1;
            }
        }
    }
    None
}

fn is_req_id_token(s: &str) -> bool {
    let b = s.as_bytes();
    let alpha_end = b.iter().take_while(|c| c.is_ascii_alphabetic()).count();
    let digits = b.len().saturating_sub(alpha_end);
    (1..=3).contains(&alpha_end)
        && (4..=8).contains(&digits)
        && b[alpha_end..].iter().all(|c| c.is_ascii_digit())
}

/// True when two company names clearly refer to the same organization despite cleaned
/// parentheticals (`Spectrum` vs `Spectrum (Charter)`), spacing (`EquipmentShare` vs `Equipment
/// Share`), division qualifiers (`Hadrian` vs `Hadrian Automation`, `W.W. Grainger` vs
/// `Grainger`), or exact acronyms (`RGA` vs `Reinsurance Group of America`).
fn companies_related(a: &MatchKey, b: &MatchKey) -> bool {
    if a.company.is_empty() || b.company.is_empty() {
        return false;
    }
    if a.company == b.company
        || (!a.company_no_parens.is_empty() && a.company_no_parens == b.company_no_parens)
        || (!a.core_joined.is_empty() && a.core_joined == b.core_joined)
    {
        return true;
    }
    if a.acronym.as_deref().is_some_and(|ac| ac == b.brand || ac == b.core_joined)
        || b.acronym.as_deref().is_some_and(|ac| ac == a.brand || ac == a.core_joined)
    {
        return true;
    }
    false
}

fn is_generic_swe_key(title_key: &str) -> bool {
    matches!(
        title_key,
        "engineer software"
            | "developer software"
            | "engineer"
            | "intern"
            | "engineer generalist software"
            | "developer generalist software"
    )
}

fn is_swe_compatible_title(title_key: &str) -> bool {
    title_key.split_whitespace().any(|t| {
        matches!(
            t,
            "software"
                | "developer"
                | "engineer"
                | "computer"
                | "full"
                | "stack"
                | "backend"
                | "frontend"
                | "systems"
                | "ai"
                | "data"
                | "platform"
                | "cloud"
                | "security"
                | "embedded"
                | "mobile"
                | "automation"
                | "web"
                | "forward"
                | "deployed"
                | "technology"
                | "tech"
                | "program"
                | "internship"
                | "intern"
                | "generalist"
        )
    })
}

/// Space-stripped equality (`SWE Core AI` == `Software Engineer Intern - CoreAI`).
fn titles_equivalent_ignoring_spacing(a: &MatchKey, b: &MatchKey) -> bool {
    if a.title == b.title {
        return true;
    }
    let compact_a = a.title_norm.replace(' ', "");
    let compact_b = b.title_norm.replace(' ', "");
    !compact_a.is_empty() && compact_a == compact_b
}

/// Compatible role check used ONLY when company AND applied date (±2 days) already match.
/// Keeps genuinely distinct same-day specialty applications (e.g. Backend vs iOS) separate.
fn roles_compatible_same_day(a: &MatchKey, b: &MatchKey) -> bool {
    if a.title == b.title {
        return true;
    }
    if (is_generic_swe_key(&a.title) && is_swe_compatible_title(&b.title))
        || (is_generic_swe_key(&b.title) && is_swe_compatible_title(&a.title))
    {
        return true;
    }
    // Shared boilerplate like "software engineer" is not evidence that
    // two different specialties (e.g. iOS and backend) are the same role.
    let set_a: HashSet<&str> = a.title.split_whitespace().collect();
    let set_b: HashSet<&str> = b.title.split_whitespace().collect();
    // A single extra character in a long specialty token (e.g. SysfEng vs
    // SysEng) is a common transcription error in hand-cleaned rows.
    let diff_a: Vec<_> = set_a.difference(&set_b).copied().collect();
    let diff_b: Vec<_> = set_b.difference(&set_a).copied().collect();
    if let ([a], [b]) = (diff_a.as_slice(), diff_b.as_slice()) {
        if a.len().min(b.len()) >= 6 && strsim::levenshtein(a, b) == 1 {
            return true;
        }
    }
    let jaccard = set_a.intersection(&set_b).count() as f64 / set_a.union(&set_b).count() as f64;
    jaccard >= 0.25
        && set_a.intersection(&set_b).any(|t| {
            !matches!(
                *t,
                "software" | "engineer" | "developer" | "intern" | "summer" | "fall"
            )
        })
}

/// Role identity: a specific job URL (including Simplify's unique click UUID during import, while
/// still rejecting `https://example.com/` and `N/A`) and/or normalized `(company, title)` with
/// cleaned-name + same-day (±2d) reconciliation for manually tidied `applications.csv` entries.
#[derive(Clone)]
pub(crate) struct MatchKey {
    url: Option<String>,
    simplify_click: Option<String>,
    req_id: Option<String>,
    company: String,
    company_no_parens: String,
    brand: String,
    core_joined: String,
    acronym: Option<String>,
    title: String,
    title_norm: String,
    applied_date: Option<NaiveDate>,
}

impl MatchKey {
    pub(crate) fn new(company: &str, title: &str, url: &str, applied_date: &str) -> Self {
        let core_joined = core_company_tokens(company).join("");
        let stripped_co = strip_parens(company);
        Self {
            url: url_match_key(url),
            simplify_click: simplify_click_key(url),
            req_id: extract_req_id(url),
            company: company_match_key(company),
            company_no_parens: company_match_key(&stripped_co),
            brand: normalize_company(&stripped_co),
            core_joined,
            acronym: company_acronym(company),
            title: title_match_key(company, title),
            title_norm: normalize_title(title),
            applied_date: parse_applied_date(applied_date),
        }
    }
}

#[derive(Default)]
pub(crate) struct MatchIndex {
    urls: HashMap<String, usize>,
    simplify_clicks: HashMap<String, usize>,
    roles: HashMap<(String, String), usize>,
    entries: Vec<MatchKey>,
}

impl MatchIndex {
    pub(crate) fn from_applications(apps: &[Application]) -> Self {
        let mut index = Self::default();
        for (idx, a) in apps.iter().enumerate() {
            index.insert(
                idx,
                MatchKey::new(&a.company, &a.role, &a.job_url, &a.date_applied),
            );
        }
        index
    }

    pub(crate) fn mark_applied(&self, postings: &mut [Posting]) -> usize {
        let mut marked = 0;
        for p in postings {
            if crate::storage::merge::is_sticky_posting_status(&p.status) {
                continue;
            }
            if self.matches_posting(&MatchKey::new(&p.company, &p.title, &p.url, "")) {
                p.status = "applied".to_string();
                marked += 1;
            }
        }
        marked
    }

    pub(crate) fn insert(&mut self, idx: usize, key: MatchKey) {
        if let Some(u) = &key.url {
            self.urls.entry(u.clone()).or_insert(idx);
        }
        if let Some(c) = &key.simplify_click {
            self.simplify_clicks.entry(c.clone()).or_insert(idx);
        }
        if !key.company.is_empty() {
            self.roles
                .entry((key.company.clone(), key.title.clone()))
                .or_insert(idx);
        }
        self.entries.push(key);
    }

    pub(crate) fn find_match(&self, key: &MatchKey) -> Option<usize> {
        if let Some(idx) = key.url.as_ref().and_then(|u| self.urls.get(u)).copied() {
            return Some(idx);
        }
        if let Some(idx) = key
            .simplify_click
            .as_ref()
            .and_then(|c| self.simplify_clicks.get(c))
            .copied()
        {
            return Some(idx);
        }
        if !key.company.is_empty() {
            if let Some(idx) = self
                .roles
                .get(&(key.company.clone(), key.title.clone()))
                .copied()
            {
                return Some(idx);
            }
        }
        self.entries.iter().position(|existing| {
            if !companies_related(existing, key) {
                // A shortened brand such as Apex for Apex Space is only safe
                // with corroborating date and role, never on a posting alone.
                return existing.applied_date.is_some()
                    && existing.applied_date == key.applied_date
                    && existing.title == key.title
                    && !is_generic_swe_key(&key.title)
                    && [(&existing.brand, &key.brand), (&key.brand, &existing.brand)]
                        .iter()
                        .any(|(full, short)| {
                            short.len() >= 4
                                && full
                                    .rsplit_once(' ')
                                    .is_some_and(|(base, _)| base == *short)
                        });
            }
            if titles_equivalent_ignoring_spacing(existing, key) {
                return true;
            }
            // If both rows share a related company AND were applied within ±2 days, reconcile
            // generic Simplify titles ("Software Engineer Intern") with fuller user-edited titles.
            if let (Some(d1), Some(d2)) = (existing.applied_date, key.applied_date) {
                if (d1 - d2).num_days().abs() <= 2 && roles_compatible_same_day(existing, key) {
                    return true;
                }
            }
            false
        })
    }

    /// Stricter matching when flipping `postings.csv` rows to `applied` (no date-based fuzzy
    /// merging since postings don't have an applied date).
    pub(crate) fn matches_posting(&self, key: &MatchKey) -> bool {
        if key.url.as_ref().is_some_and(|u| self.urls.contains_key(u))
            || key
                .simplify_click
                .as_ref()
                .is_some_and(|c| self.simplify_clicks.contains_key(c))
        {
            return true;
        }
        if !key.company.is_empty()
            && self
                .roles
                .contains_key(&(key.company.clone(), key.title.clone()))
        {
            return true;
        }
        self.entries.iter().any(|existing| {
            companies_related(existing, key)
                && (existing.title == key.title
                    || (existing.req_id.is_some() && existing.req_id == key.req_id))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Posting;
    use std::fs::File;
    use std::time::Duration;

    const HEADER: &str = "Job Title,Company Name,Location,Job URL,Applied Date,Status,Status Date,Archived,Date Archived,Notes,job_type\n";

    fn export(rows: &[&str]) -> String {
        let mut s = HEADER.to_string();
        for r in rows {
            s.push_str(r);
            s.push('\n');
        }
        s
    }

    fn sample_export() -> String {
        export(&[
            "Software Engineer Intern,Acme,\"San Francisco, CA\",https://job-boards.greenhouse.io/acme/jobs/1,2026-11-01,APPLIED,2026-11-01,No,,,Internship",
            "SWE Intern - Summer 2027,Beta Inc.,Remote,https://simplify.jobs/jobs/click/11111111-2222-3333-4444-555555555555,2026-11-02,IN_REVIEW,2026-11-05,No,,\"referral, from Jo\",Internship",
            "Backend Engineer Intern,Gamma,\"New York, NY\",https://example.com/,2026-11-03,REJECTED,2026-11-20,No,,,Internship",
            "Frontend Engineer Intern,Delta,\"Chicago, IL\",https://example.com/,2026-11-04,SCREENING,2026-11-21,No,,,Internship",
            "Data Engineer Intern,Epsilon,Austin,N/A,2026-11-05,SAVED,2026-11-05,No,,,Internship",
        ])
    }

    fn read_apps(dir: &Path) -> Vec<Application> {
        read_applications(dir).unwrap()
    }

    #[test]
    fn imports_and_maps_columns() {
        let dir = tempfile::tempdir().unwrap();
        let s = import_simplify_bytes(sample_export().as_bytes(), "test.csv", dir.path()).unwrap();
        assert_eq!(s.source_file, "test.csv");
        assert_eq!(s.total_rows, 5);
        assert_eq!(s.added_applications, 4, "SAVED row is not an application");
        assert_eq!(s.skipped_duplicates, 0);
        assert_eq!(s.marked_postings_applied, 0);

        let apps = read_apps(dir.path());
        assert_eq!(apps.len(), 4);
        let a = &apps[0];
        assert_eq!(a.company, "Acme");
        assert_eq!(a.role, "Software Engineer Intern");
        assert_eq!(a.location, "San Francisco, CA");
        assert_eq!(a.date_applied, "2026-11-01");
        assert_eq!(a.current_status, "Applied");
        assert_eq!(a.last_update_date, "2026-11-01");
        assert_eq!(a.next_step_or_deadline, "");
        assert_eq!(a.sources, "Simplify");
        assert_eq!(a.job_url, "https://job-boards.greenhouse.io/acme/jobs/1");
        assert_eq!(apps[1].current_status, "In Review");
        assert_eq!(apps[1].notes, "referral, from Jo");
        assert_eq!(apps[2].current_status, "Rejected");
        assert_eq!(apps[3].current_status, "Screening");
        // Distinct jobs sharing the `https://example.com/` placeholder are NOT duplicates.
        assert_eq!(apps[2].company, "Gamma");
        assert_eq!(apps[3].company, "Delta");
    }

    #[test]
    fn import_is_idempotent_and_preserves_existing_rows() {
        let dir = tempfile::tempdir().unwrap();
        let existing = vec![Application {
            company: "Acme, Inc.".into(),
            role: "SWE Intern".into(),
            location: "SF".into(),
            date_applied: "2026-10-30".into(),
            current_status: "Interviewing".into(),
            last_update_date: "2026-11-15".into(),
            next_step_or_deadline: "Onsite 12/15".into(),
            sources: "Company site".into(),
            job_url: "N/A".into(),
            notes: "Recruiter: keep this note".into(),
        }];
        write_applications(dir.path(), &existing).unwrap();

        let first = import_simplify_bytes(sample_export().as_bytes(), "a.csv", dir.path()).unwrap();
        assert_eq!(first.added_applications, 3);
        assert_eq!(
            first.skipped_duplicates, 1,
            "Acme SWE matched by normalized company+title"
        );

        let after_first = fs::read(dir.path().join(APPLICATIONS_FILE)).unwrap();
        let second =
            import_simplify_bytes(sample_export().as_bytes(), "a.csv", dir.path()).unwrap();
        assert_eq!(second.added_applications, 0);
        assert_eq!(second.skipped_duplicates, 4);
        assert_eq!(
            fs::read(dir.path().join(APPLICATIONS_FILE)).unwrap(),
            after_first,
            "re-import must not touch applications.csv"
        );

        let apps = read_apps(dir.path());
        assert_eq!(apps.len(), 4);
        assert_eq!(
            apps[0], existing[0],
            "existing notes/status preserved verbatim"
        );
    }

    #[test]
    fn duplicate_detection_by_canonical_url() {
        let dir = tempfile::tempdir().unwrap();
        let existing = vec![Application {
            company: "Acme Holdings".into(),
            role: "Platform Intern".into(),
            current_status: "Applied".into(),
            last_update_date: "2026-11-01".into(),
            job_url: "https://boards.greenhouse.io/acme/jobs/1".into(),
            ..Default::default()
        }];
        write_applications(dir.path(), &existing).unwrap();
        let csv = export(&["Software Engineer Intern,Acme,SF,https://job-boards.greenhouse.io/acme/jobs/1?gh_src=simplify,2026-11-01,APPLIED,2026-11-01,No,,,Internship"]);
        let s = import_simplify_bytes(csv.as_bytes(), "b.csv", dir.path()).unwrap();
        assert_eq!(s.added_applications, 0);
        assert_eq!(s.updated_applications, 0);
        assert_eq!(s.skipped_duplicates, 1);
    }

    #[test]
    fn reordered_titles_are_duplicates_but_different_roles_are_not() {
        let dir = tempfile::tempdir().unwrap();
        let existing = vec![
            Application {
                company: "NVIDIA".into(),
                role: "NVIDIA 2027 Internships: Software Engineering".into(),
                current_status: "Applied".into(),
                last_update_date: "2026-11-01".into(),
                ..Default::default()
            },
            Application {
                company: "Acme".into(),
                role: "2027 Summer Intern: Engineering - Software".into(),
                current_status: "Applied".into(),
                last_update_date: "2026-11-01".into(),
                ..Default::default()
            },
        ];
        write_applications(dir.path(), &existing).unwrap();
        let csv = export(&[
            "Software Engineer Intern,NVIDIA Corporation,SF,https://example.com/,2026-11-01,APPLIED,2026-11-01,No,,,Internship",
            "Software Engineer Intern,Acme,SF,https://example.com/,2026-11-01,APPLIED,2026-11-01,No,,,Internship",
            // Same company, extra specialty token -> NOT silently treated as a duplicate.
            "Software Engineer Intern - Generalist,Acme,SF,https://example.com/,2026-11-01,APPLIED,2026-11-01,No,,,Internship",
        ]);
        let s = import_simplify_bytes(csv.as_bytes(), "r.csv", dir.path()).unwrap();
        assert_eq!(s.skipped_duplicates, 2);
        assert_eq!(s.updated_applications, 0);
        assert_eq!(s.added_applications, 1);
    }

    #[test]
    fn marks_matching_postings_applied() {
        let dir = tempfile::tempdir().unwrap();
        let postings = vec![
            Posting {
                id: "p1".into(),
                company: "Acme".into(),
                title: "Software Engineer Intern - Summer 2027".into(),
                url: "https://boards.greenhouse.io/acme/jobs/1".into(),
                ..Default::default()
            },
            Posting {
                id: "p2".into(),
                company: "Beta".into(),
                title: "Software Engineering Intern".into(),
                url: "https://jobs.lever.co/beta/x".into(),
                ..Default::default()
            },
            Posting {
                id: "p3".into(),
                company: "Gamma".into(),
                title: "Data Engineer Intern".into(),
                ..Default::default()
            },
            Posting {
                id: "p4".into(),
                company: "Epsilon".into(),
                title: "Data Engineer Intern".into(),
                ..Default::default()
            },
        ];
        write_postings(dir.path(), &postings).unwrap();

        let s = import_simplify_bytes(sample_export().as_bytes(), "c.csv", dir.path()).unwrap();
        assert_eq!(s.marked_postings_applied, 2);
        let after = read_postings(dir.path()).unwrap();
        assert_eq!(after[0].status, "applied", "URL match");
        assert_eq!(
            after[1].status, "applied",
            "company + alias-normalized title match"
        );
        assert_eq!(after[2].status, "new", "same company, different role");
        assert_eq!(
            after[3].status, "new",
            "SAVED (not applied) never marks postings"
        );

        // Already-present applications still sync postings on re-import.
        let mut reset = after.clone();
        reset[0].status = "new".into();
        write_postings(dir.path(), &reset).unwrap();
        let again = import_simplify_bytes(sample_export().as_bytes(), "c.csv", dir.path()).unwrap();
        assert_eq!(again.added_applications, 0);
        assert_eq!(again.marked_postings_applied, 1);
        assert_eq!(read_postings(dir.path()).unwrap()[0].status, "applied");
    }

    #[test]
    fn handles_bom_header_whitespace_and_writes_empty_file_once() {
        let dir = tempfile::tempdir().unwrap();
        let csv = format!(
            "\u{feff}Job Title , Company Name,Location,Job URL,Applied Date,Status,Status Date,Archived,Date Archived,Notes,job_type\n{}\n",
            "Software Engineer Intern,Acme,SF,N/A,2026-11-01,APPLIED,2026-11-01,No,,,Internship"
        );
        let s = import_simplify_bytes(csv.as_bytes(), "bom.csv", dir.path()).unwrap();
        assert_eq!(s.added_applications, 1);
        assert_eq!(read_apps(dir.path())[0].company, "Acme");

        let empty_dir = tempfile::tempdir().unwrap();
        let s = import_simplify_bytes(HEADER.as_bytes(), "empty.csv", empty_dir.path()).unwrap();
        assert_eq!(s.total_rows, 0);
        assert!(
            empty_dir.path().join(APPLICATIONS_FILE).exists(),
            "created with headers"
        );
    }

    #[test]
    fn rejects_non_simplify_csv() {
        let dir = tempfile::tempdir().unwrap();
        let err = import_simplify_bytes(b"foo,bar\n1,2\n", "x.csv", dir.path()).unwrap_err();
        assert!(format!("{err:#}").contains("Job Title"));
        assert!(!dir.path().join(APPLICATIONS_FILE).exists());
    }

    #[test]
    fn import_from_path() {
        let downloads = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let path = downloads
            .path()
            .join("Simplify_Tracked_Jobs_2026-12-09.csv");
        fs::write(&path, sample_export()).unwrap();
        let s = import_simplify_csv(&path, data.path()).unwrap();
        assert_eq!(s.added_applications, 4);
        assert!(s
            .source_file
            .ends_with("Simplify_Tracked_Jobs_2026-12-09.csv"));
        assert!(import_simplify_csv(&downloads.path().join("missing.csv"), data.path()).is_err());
    }

    #[test]
    fn finds_newest_export_by_mtime_then_name() {
        let dir = tempfile::tempdir().unwrap();
        let base = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let touch = |name: &str, offset_secs: u64| {
            let p = dir.path().join(name);
            fs::write(&p, HEADER).unwrap();
            File::options()
                .write(true)
                .open(&p)
                .unwrap()
                .set_modified(base + Duration::from_secs(offset_secs))
                .unwrap();
            p
        };
        assert_eq!(find_newest_simplify_csv(dir.path()), None);

        touch("Simplify_Tracked_Jobs_2026-12-01.csv", 100);
        let newest = touch("Simplify_Tracked_Jobs_2026-11-01.csv", 200);
        touch("other.csv", 999);
        touch("Simplify_Tracked_Jobs_2026-12-09.txt", 999);
        fs::create_dir(dir.path().join("Simplify_Tracked_Jobs_dir.csv")).unwrap();
        assert_eq!(find_newest_simplify_csv(dir.path()), Some(newest));

        // Same mtime -> file name descending wins.
        touch("Simplify_Tracked_Jobs_2026-12-09.csv", 300);
        let tie = touch("Simplify_Tracked_Jobs_2026-12-09 (1).csv", 300);
        let winner = find_newest_simplify_csv(dir.path()).unwrap();
        assert_eq!(
            winner,
            dir.path().join("Simplify_Tracked_Jobs_2026-12-09.csv")
        );
        assert_ne!(winner, tie);

        assert_eq!(find_newest_simplify_csv(&dir.path().join("nope")), None);
    }

    /// Opt-in check against real local data. Originals are copied into a tempdir and never
    /// mutated; only counts are printed.
    /// `JOB_HUNT_REAL_SIMPLIFY_CSV=<export.csv> JOB_HUNT_REAL_DATA_DIR=<data_dir>
    ///  cargo test --lib real_export -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn real_export_import_is_idempotent() {
        let Ok(csv_path) = std::env::var("JOB_HUNT_REAL_SIMPLIFY_CSV") else {
            return;
        };
        let tmp = tempfile::tempdir().unwrap();
        if let Ok(data_dir) = std::env::var("JOB_HUNT_REAL_DATA_DIR") {
            for f in [APPLICATIONS_FILE, POSTINGS_FILE] {
                let src = Path::new(&data_dir).join(f);
                if src.exists() {
                    fs::copy(&src, tmp.path().join(f)).unwrap();
                }
            }
        }
        let before = read_applications(tmp.path()).unwrap();
        let first = import_simplify_csv(Path::new(&csv_path), tmp.path()).unwrap();
        let after_first = read_applications(tmp.path()).unwrap();
        let second = import_simplify_csv(Path::new(&csv_path), tmp.path()).unwrap();
        eprintln!(
            "existing={} first(added={}, updated={}, dupes={}, total={}) second(added={}, updated={}, dupes={})",
            before.len(),
            first.added_applications,
            first.updated_applications,
            first.skipped_duplicates,
            first.total_rows,
            second.added_applications,
            second.updated_applications,
            second.skipped_duplicates
        );
        assert_eq!(second.added_applications, 0);
        assert_eq!(second.updated_applications, 0);
        assert_eq!(after_first.len(), before.len() + first.added_applications);
        assert_eq!(read_applications(tmp.path()).unwrap(), after_first);
    }

    #[test]
    fn matches_simplify_click_uuid_cleaned_companies_and_same_day_generic_titles() {
        let dir = tempfile::tempdir().unwrap();
        let existing = vec![
            Application {
                company: "C3 AI".into(),
                role: "Software Engineer Intern (Summer 2027)".into(),
                date_applied: "2026-11-30".into(),
                current_status: "Applied".into(),
                last_update_date: "2026-11-30".into(),
                job_url: "https://simplify.jobs/jobs/click/53349dba-052e-4660-9999-111111111111"
                    .into(),
                ..Default::default()
            },
            Application {
                company: "Spectrum (Charter)".into(),
                role: "2027 Summer Intern: Software Engineer - P&T".into(),
                date_applied: "2026-11-13".into(),
                current_status: "Rejected".into(),
                last_update_date: "2026-11-15".into(),
                job_url: "https://example.com/".into(),
                ..Default::default()
            },
            Application {
                company: "Microsoft".into(),
                role: "Software Engineer Intern - CoreAI".into(),
                date_applied: "2026-09-01".into(),
                current_status: "Rejected".into(),
                last_update_date: "2026-08-04".into(),
                job_url: "https://example.com/".into(),
                ..Default::default()
            },
            Application {
                company: "Capital One".into(),
                role: "Technology Internship Program (Summer 2027)".into(),
                date_applied: "2026-08-03".into(),
                current_status: "Rejected".into(),
                last_update_date: "2026-08-03".into(),
                job_url: "https://example.com/".into(),
                ..Default::default()
            },
            Application {
                company: "Stripe".into(),
                role: "Backend Engineer Intern".into(),
                date_applied: "2026-12-01".into(),
                current_status: "Applied".into(),
                last_update_date: "2026-12-01".into(),
                job_url: "https://example.com/".into(),
                ..Default::default()
            },
        ];
        write_applications(dir.path(), &existing).unwrap();
        let csv = export(&[
            "SWE Intern,C3.ai,SF,https://simplify.jobs/jobs/click/53349dba-052e-4660-9999-111111111111,2026-11-30,APPLIED,2026-11-30,No,,,Internship",
            "Software Engineer Intern,Spectrum,St. Louis,https://example.com/,2026-11-13,REJECTED,2026-11-15,No,,,Internship",
            "SWE Core AI,microsoft,Redmond,https://example.com/,2026-08-04,REJECTED,2026-08-04,No,,,Internship",
            "Software Engineer Intern,capital one,McLean,https://example.com/,2026-08-03,REJECTED,2026-08-03,No,,,Internship",
            // Genuinely distinct specialty on the same day at Stripe must NOT be dropped:
            "iOS Mobile Engineer Intern,Stripe,SF,https://example.com/,2026-12-01,APPLIED,2026-12-01,No,,,Internship",
        ]);
        let s = import_simplify_bytes(csv.as_bytes(), "real_patterns.csv", dir.path()).unwrap();
        assert_eq!(s.skipped_duplicates, 4);
        assert_eq!(s.added_applications, 1);
    }

    #[test]
    fn import_keeps_distinct_specialties_companies_and_skips() {
        let dir = tempfile::tempdir().unwrap();
        let csv = export(&[
            "Backend Software Engineer Intern,Acme,SF,N/A,2026-12-01,APPLIED,,,,,Internship",
            "iOS Software Engineer Intern,Acme,SF,N/A,2026-12-01,APPLIED,,,,,Internship",
            "Software Engineer Intern,Sierra,SF,N/A,2026-12-01,APPLIED,,,,,Internship",
            "Software Engineer Intern,Sierra Space,SF,N/A,2026-12-08,APPLIED,,,,,Internship",
            "Software Engineer Intern,Shield AI,SF,N/A,2026-12-01,APPLIED,,,,,Internship",
        ]);
        let postings = vec![
            Posting {
                company: "Shield".into(),
                title: "SWE Intern".into(),
                ..Default::default()
            },
            Posting {
                company: "Acme".into(),
                title: "Backend SWE Intern".into(),
                status: "skipped".into(),
                ..Default::default()
            },
        ];
        write_postings(dir.path(), &postings).unwrap();
        let s = import_simplify_bytes(csv.as_bytes(), "distinct.csv", dir.path()).unwrap();
        assert_eq!(s.added_applications, 5);
        assert_eq!(s.marked_postings_applied, 0);
        assert_eq!(read_postings(dir.path()).unwrap(), postings);
    }

    #[test]
    fn generic_export_does_not_hide_a_different_opening_after_reconciliation() {
        let dir = tempfile::tempdir().unwrap();
        let app = Application {
            company: "Acme".into(),
            role: "Full Stack Web Development Co-op".into(),
            date_applied: "2026-08-21".into(),
            ..Default::default()
        };
        write_applications(dir.path(), &[app]).unwrap();
        let posting = Posting {
            company: "Acme".into(),
            title: "Software Engineering Intern (Summer 2027)".into(),
            ..Default::default()
        };
        write_postings(dir.path(), &[posting]).unwrap();
        let csv = export(&["SWE Intern,Acme,SF,N/A,2026-08-21,APPLIED,,,,,Internship"]);
        let summary = import_simplify_bytes(csv.as_bytes(), "tracker.csv", dir.path()).unwrap();
        assert_eq!(summary.added_applications, 0);
        assert_eq!(summary.marked_postings_applied, 0);
        assert_eq!(read_postings(dir.path()).unwrap()[0].status, "new");
    }

    #[test]
    fn updates_existing_statuses_when_newer_or_progressed_and_preserves_other_fields() {
        let dir = tempfile::tempdir().unwrap();
        let existing = vec![
            // Newer Simplify date overrides Interviewing -> Rejected while preserving notes.
            Application {
                company: "Paylocity".into(),
                role: "Tech Operations Intern".into(),
                location: "Schaumburg, IL".into(),
                date_applied: "2026-11-19".into(),
                current_status: "Interviewing".into(),
                last_update_date: "2026-12-09".into(),
                next_step_or_deadline: "Final round".into(),
                sources: "Simplify / Email".into(),
                job_url: "https://2000recruiting.paylocity.com/Recruiting/Jobs/Details/49365".into(),
                notes: "Keep this user note".into(),
            },
            // Newer Simplify date overrides Applied -> Rejected (matched via Simplify click UUID).
            Application {
                company: "Niantic Spatial".into(),
                role: "Software Engineering Intern (Summer 2027)".into(),
                date_applied: "2026-10-15".into(),
                current_status: "Applied".into(),
                last_update_date: "2026-10-15".into(),
                job_url: "https://simplify.jobs/jobs/click/8db764f7-caf2-46e5-88d8-976776e63ec3"
                    .into(),
                ..Default::default()
            },
            // Same-day progression (Applied -> Rejected) updates.
            Application {
                company: "Viam".into(),
                role: "Software Engineer Intern".into(),
                date_applied: "2026-09-09".into(),
                current_status: "Applied".into(),
                last_update_date: "2026-12-16".into(),
                job_url: "https://example.com/".into(),
                ..Default::default()
            },
            // Same-day regression (Interviewing -> Applied) must NOT overwrite.
            Application {
                company: "SameDayCo".into(),
                role: "SWE Intern".into(),
                date_applied: "2026-12-16".into(),
                current_status: "Interviewing".into(),
                last_update_date: "2026-12-16".into(),
                job_url: "https://example.com/".into(),
                ..Default::default()
            },
            // Older Simplify date must NOT overwrite newer email/manual status.
            Application {
                company: "StaleCo".into(),
                role: "SWE Intern".into(),
                date_applied: "2026-11-01".into(),
                current_status: "Interviewing".into(),
                last_update_date: "2026-12-10".into(),
                job_url: "https://example.com/".into(),
                ..Default::default()
            },
            // Same status with older Simplify date must NOT overwrite last_update_date.
            Application {
                company: "Centene".into(),
                role: "Technology Summer 2027 Intern (Undergraduate)".into(),
                date_applied: "2026-10-19".into(),
                current_status: "Rejected".into(),
                last_update_date: "2026-11-26".into(),
                job_url: "https://simplify.jobs/jobs/click/76558865-7d58-4b69-9db8-d7742e15906a"
                    .into(),
                notes: "Recruiter interview".into(),
                ..Default::default()
            },
        ];
        write_applications(dir.path(), &existing).unwrap();

        let csv = export(&[
            "Tech Operations Intern,Paylocity,Schaumburg IL,https://2000recruiting.paylocity.com/Recruiting/Jobs/Details/49365,2026-11-26,REJECTED,2026-12-16,No,,,Internship",
            "Software Engineer Intern,Niantic Spatial,SF,https://simplify.jobs/jobs/click/8db764f7-caf2-46e5-88d8-976776e63ec3,2026-10-15,REJECTED,2026-12-16,No,,,Internship",
            "Software Engineer Intern,viam,N/A,https://example.com/,2026-09-09,REJECTED,2026-12-16,No,,,Internship",
            "SWE Intern,SameDayCo,SF,https://example.com/,2026-12-16,APPLIED,2026-12-16,No,,,Internship",
            "SWE Intern,StaleCo,SF,https://example.com/,2026-11-01,APPLIED,2026-11-01,No,,,Internship",
            "Technology Summer 2027 Intern,Centene,Remote,https://simplify.jobs/jobs/click/76558865-7d58-4b69-9db8-d7742e15906a,2026-10-19,REJECTED,2026-11-10,No,,,Full-time",
        ]);

        let first = import_simplify_bytes(csv.as_bytes(), "sync.csv", dir.path()).unwrap();
        assert_eq!(first.added_applications, 0);
        assert_eq!(first.updated_applications, 3);
        assert_eq!(first.skipped_duplicates, 3);

        let apps = read_apps(dir.path());
        assert_eq!(apps[0].current_status, "Rejected");
        assert_eq!(apps[0].last_update_date, "2026-12-16");
        assert_eq!(apps[0].notes, "Keep this user note");
        assert_eq!(apps[0].next_step_or_deadline, "Final round");
        assert_eq!(apps[0].sources, "Simplify / Email");

        assert_eq!(apps[1].current_status, "Rejected");
        assert_eq!(apps[1].last_update_date, "2026-12-16");

        assert_eq!(apps[2].current_status, "Rejected");
        assert_eq!(apps[2].last_update_date, "2026-12-16");

        assert_eq!(apps[3].current_status, "Interviewing");
        assert_eq!(apps[3].last_update_date, "2026-12-16");

        assert_eq!(apps[4].current_status, "Interviewing");
        assert_eq!(apps[4].last_update_date, "2026-12-10");

        assert_eq!(apps[5].current_status, "Rejected");
        assert_eq!(apps[5].last_update_date, "2026-11-26");
        assert_eq!(apps[5].notes, "Recruiter interview");

        // Re-importing the exact same export is a no-op and does not touch the file.
        let bytes_after_first = fs::read(dir.path().join(APPLICATIONS_FILE)).unwrap();
        let second = import_simplify_bytes(csv.as_bytes(), "sync.csv", dir.path()).unwrap();
        assert_eq!(second.added_applications, 0);
        assert_eq!(second.updated_applications, 0);
        assert_eq!(second.skipped_duplicates, 6);
        assert_eq!(
            fs::read(dir.path().join(APPLICATIONS_FILE)).unwrap(),
            bytes_after_first
        );
    }

    #[test]
    fn matches_company_acronyms_and_phenom_workday_req_ids() {
        let app = Application {
            company: "RGA".into(),
            role: "Summer Intern- Global Technology".into(),
            location: "N/A".into(),
            date_applied: "2026-12-09".into(),
            current_status: "Applied".into(),
            last_update_date: "2026-12-09".into(),
            next_step_or_deadline: String::new(),
            sources: "Simplify".into(),
            job_url: "https://www.rgarecareers.com/us/en/apply?jobSeqNo=RGORGOUSJ28414EXTERNALENUS&step=4".into(),
            notes: String::new(),
        };
        let index = MatchIndex::from_applications(&[app]);

        // Full company name + Workday URL with same req ID J28414
        let p_full = MatchKey::new(
            "Reinsurance Group of America",
            "Summer Intern - Global Technology",
            "https://rgare.wd1.myworkdayjobs.com/Careers/job/United-States-Creve-Coeur-MO-CityPlace/Summer-Intern---Global-Technology_J28414-1",
            "",
        );
        assert!(index.matches_posting(&p_full));

        // Qualifier company name + shortener URL
        let p_qual = MatchKey::new(
            "RGA Reinsurance Company",
            "Global Technology Intern",
            "https://go.vansh.nyc/1Tr",
            "",
        );
        assert!(index.matches_posting(&p_qual));

        // Same company + same Phenom/Workday req ID even with slightly different title
        let p_req = MatchKey::new(
            "Reinsurance Group of America",
            "Technology Internship",
            "https://rgare.wd1.myworkdayjobs.com/Careers/job/Creve-Coeur/Technology-Internship_J28414-1",
            "",
        );
        assert!(index.matches_posting(&p_req));

        // Different company with same req ID must NOT match
        let p_other_co = MatchKey::new(
            "Acme Corp",
            "Technology Internship",
            "https://acme.wd1.myworkdayjobs.com/Careers/job/Remote/Technology-Internship_J28414-1",
            "",
        );
        assert!(!index.matches_posting(&p_other_co));

        // Year-prefixed hyphenated req IDs (e.g. R2026-2684 vs R2026-2591) must stay distinct,
        // and bare season/year suffixes like _S2027 must never extract as a req ID.
        assert_eq!(
            extract_req_id("https://qts.wd5.myworkdayjobs.com/QTS/job/Ashburn/Product-Intern_R2026-2684").as_deref(),
            Some("R2026-2684")
        );
        assert_eq!(
            extract_req_id("https://qts.wd5.myworkdayjobs.com/QTS/job/Ashburn/DevOps-Intern_R2026-2591").as_deref(),
            Some("R2026-2591")
        );
        assert_eq!(
            extract_req_id("https://acme.wd5.myworkdayjobs.com/Acme/job/Remote/SWE-Intern_S2027"),
            None
        );
    }

    #[test]
    fn status_title_casing() {
        assert_eq!(title_case_status("APPLIED"), "Applied");
        assert_eq!(title_case_status("IN_REVIEW"), "In Review");
        assert_eq!(title_case_status("SCREEN"), "Screen");
        assert_eq!(title_case_status("REJECTED"), "Rejected");
        assert_eq!(title_case_status("OFFER"), "Offer");
        assert_eq!(title_case_status("INTERVIEWING"), "Interviewing");
        assert_eq!(title_case_status("GHOSTED"), "Ghosted");
        assert_eq!(title_case_status(" "), "Applied");
        assert!(is_unsubmitted_status("SAVED"));
        assert!(!is_unsubmitted_status("APPLIED"));
    }
}
