//! Regional internship sources for St. Louis, Kansas City, Chicago and remote roles: USAJobs,
//! Jooble, TheirStack and Built In.
//!
//! Every source is rate-limit resilient. HTTP 429, 402 and quota replies end that source's
//! requests for the run and return `SourceStatus::Partial` with a warning naming the limit,
//! keeping whatever was fetched before the limit. They never fail the scan.
//!
//! The keyed sources (USAJobs, Jooble, TheirStack) take their keys as arguments and are skipped
//! silently (no `SourceResult` at all) when a key is missing. Keys never appear in errors.
//!
//! All four are search results, not complete employer lists: a posting dropping out of them is
//! not evidence that the role closed.

use crate::http::HttpClient;
use crate::models::{RawPosting, SourceResult, SourceStatus};
use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, Days, NaiveDate, Utc};
use reqwest::header::{
    HeaderMap, HeaderName, HeaderValue, ACCEPT, AUTHORIZATION, HOST, USER_AGENT,
};
use scraper::{ElementRef, Html, Selector};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Instant;

// ---------------------------------------------------------------------------
// Shared plumbing
// ---------------------------------------------------------------------------

/// One HTTP reply, as the injectable `send` functions return it.
#[derive(Debug, Clone)]
pub struct Reply {
    pub status: u16,
    pub body: String,
}

impl Reply {
    fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// Keys for the keyed regional APIs. Missing or blank keys skip that source.
#[derive(Debug, Clone, Default)]
pub struct RegionalApiKeys {
    pub usajobs_api_key: Option<String>,
    pub usajobs_email: Option<String>,
    pub jooble_api_key: Option<String>,
    pub theirstack_api_key: Option<String>,
}

impl RegionalApiKeys {
    /// Read `USAJOBS_API_KEY`, `USAJOBS_EMAIL`, `JOOBLE_API_KEY` and `THEIRSTACK_API_KEY`.
    pub fn from_env() -> Self {
        let var = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
        Self {
            usajobs_api_key: var("USAJOBS_API_KEY"),
            usajobs_email: var("USAJOBS_EMAIL"),
            jooble_api_key: var("JOOBLE_API_KEY"),
            theirstack_api_key: var("THEIRSTACK_API_KEY"),
        }
    }
}

/// Postings and per-source telemetry from every configured regional source.
#[derive(Debug, Default)]
pub struct RegionalScanBundle {
    pub postings: Vec<RawPosting>,
    pub results: Vec<SourceResult>,
}

/// Run all four regional sources concurrently. `cache_dir` holds the TheirStack 24-hour cache.
pub async fn fetch_regional_sources(
    http: &HttpClient,
    keys: &RegionalApiKeys,
    cache_dir: &Path,
) -> RegionalScanBundle {
    let (usajobs, jooble, theirstack, builtin) = tokio::join!(
        fetch_usajobs(
            http,
            keys.usajobs_api_key.as_deref(),
            keys.usajobs_email.as_deref()
        ),
        fetch_jooble(http, keys.jooble_api_key.as_deref()),
        fetch_theirstack(http, keys.theirstack_api_key.as_deref(), cache_dir),
        fetch_builtin(http),
    );
    let mut bundle = RegionalScanBundle::default();
    for (postings, result) in [usajobs, jooble, theirstack, Some(builtin)]
        .into_iter()
        .flatten()
    {
        bundle.postings.extend(postings);
        bundle.results.push(result);
    }
    bundle
}

fn configured(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|v| !v.is_empty())
}

/// Replace every occurrence of a secret (an API key in a URL, for instance) in an error message.
fn redact(message: &str, secret: &str) -> String {
    if secret.is_empty() {
        message.to_string()
    } else {
        message.replace(secret, "<redacted>")
    }
}

/// HTTP 429 and 402, or a refusal whose body talks about limits or quotas.
fn is_rate_limited(reply: &Reply) -> bool {
    if matches!(reply.status, 402 | 429) {
        return true;
    }
    if reply.ok() {
        return false;
    }
    let body = reply.body.to_ascii_lowercase();
    [
        "rate limit",
        "quota",
        "too many requests",
        "limit exceeded",
        "exceeded the limit",
        "credits",
    ]
    .iter()
    .any(|needle| body.contains(needle))
}

/// String (or number) field as a trimmed string; empty when absent.
fn text(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn non_empty(s: String) -> Option<String> {
    Some(s).filter(|s| !s.is_empty())
}

fn iso_date(s: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(s.get(..10)?, "%Y-%m-%d").ok()
}

fn push_unique(list: &mut Vec<String>, item: Option<String>) {
    if let Some(item) = item {
        if !list.contains(&item) {
            list.push(item);
        }
    }
}

fn collapse_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn base_posting(
    source: &str,
    id: Option<String>,
    company: String,
    title: String,
    url: String,
) -> RawPosting {
    RawPosting {
        source: source.to_string(),
        source_id: id,
        company,
        title,
        url,
        active: true,
        is_visible: true,
        ..Default::default()
    }
}

/// Collects one source's rows and request outcomes across several queries.
struct Run {
    name: &'static str,
    /// Human-readable name for warnings, e.g. `USAJobs`.
    label: &'static str,
    started: Instant,
    postings: Vec<RawPosting>,
    seen: HashSet<String>,
    fetched: usize,
    succeeded: usize,
    last_status: Option<u16>,
    /// Rate limits and partial-coverage notes: the run is incomplete but has not failed.
    warnings: Vec<String>,
    errors: Vec<String>,
}

impl Run {
    fn new(name: &'static str) -> Self {
        let label = match name {
            USAJOBS_SOURCE => "USAJobs",
            JOOBLE_SOURCE => "Jooble",
            THEIRSTACK_SOURCE => "TheirStack",
            BUILTIN_SOURCE => "Built In",
            other => other,
        };
        Self {
            name,
            label,
            started: Instant::now(),
            postings: Vec::new(),
            seen: HashSet::new(),
            fetched: 0,
            succeeded: 0,
            last_status: None,
            warnings: Vec::new(),
            errors: Vec::new(),
        }
    }

    /// Keep rows not already seen in an earlier query (by source id, else URL).
    fn add(&mut self, raw_count: usize, rows: Vec<RawPosting>) {
        self.fetched += raw_count;
        self.succeeded += 1;
        for row in rows {
            let key = row.source_id.clone().unwrap_or_else(|| row.url.clone());
            if self.seen.insert(key) {
                self.postings.push(row);
            }
        }
    }

    fn warn(&mut self, message: impl Into<String>) {
        self.warnings
            .push(format!("[{}] {}", self.name, message.into()));
    }

    fn error(&mut self, message: impl Into<String>) {
        self.errors
            .push(format!("[{}] {}", self.name, message.into()));
    }

    fn rate_limited(&mut self, reply: &Reply, what: &str, skipped: usize) {
        self.last_status = Some(reply.status);
        let kind = if reply.status == 402 {
            "credit"
        } else {
            "rate"
        };
        let skipped = if skipped > 0 {
            format!("; skipped {skipped} remaining {what}")
        } else {
            String::new()
        };
        self.warn(format!(
            "{} {kind} limit reached (HTTP {}){skipped}; kept {} postings fetched before the limit",
            self.label,
            reply.status,
            self.postings.len()
        ));
    }

    /// Every request failed for a reason other than a rate limit: `Failed`. Rate limits, or
    /// errors after some successes: `Partial`. Otherwise `Ok`.
    fn finish(self) -> (Vec<RawPosting>, SourceResult) {
        let ms = self.started.elapsed().as_millis() as u64;
        let kept = self.postings.len();
        let mut result =
            if self.succeeded == 0 && self.warnings.is_empty() && !self.errors.is_empty() {
                SourceResult::failed(self.name, self.last_status, ms, self.errors.join("; "))
            } else {
                let mut ok = SourceResult::ok(self.name, self.last_status, self.fetched, kept, ms);
                ok.warnings = self.warnings;
                ok.warnings.extend(self.errors);
                if !ok.warnings.is_empty() {
                    ok.status = SourceStatus::Partial;
                }
                ok
            };
        result.kept_count = kept;
        (self.postings, result)
    }
}

async fn send_get(http: &HttpClient, url: &str, headers: HeaderMap) -> Result<Reply> {
    let r = http.get_text_with_headers(url, headers).await?;
    Ok(Reply {
        status: r.status,
        body: r.body,
    })
}

async fn send_post(
    http: &HttpClient,
    url: &str,
    body: &Value,
    headers: HeaderMap,
) -> Result<Reply> {
    let r = http.post_json_with_headers(url, body, headers).await?;
    Ok(Reply {
        status: r.status,
        body: r.body,
    })
}

// ---------------------------------------------------------------------------
// USAJobs
// ---------------------------------------------------------------------------

const USAJOBS_SOURCE: &str = "usajobs";
const USAJOBS_URL: &str = "https://data.usajobs.gov/api/search";
/// Search areas: `LocationName` (with a 50-mile radius), or `None` for remote-eligible jobs.
const USAJOBS_AREAS: &[Option<&str>] = &[
    Some("St. Louis, Missouri"),
    Some("Kansas City, Missouri"),
    Some("Chicago, Illinois"),
    None,
];
/// Locations listed first when a posting names many duty stations.
const TARGET_METROS: &[&str] = &[
    "st. louis",
    "saint louis",
    "kansas city",
    "overland park",
    "chicago",
    "remote",
];
const MAX_USAJOBS_LOCATIONS: usize = 8;

/// The scan's USAJobs queries, as query-string pairs. USAJobs keyword search matches any word,
/// so the location queries are backed by one nationwide query for student-hiring-path jobs in
/// the IT (2210), computer science (1550) and computer engineering (0854) series.
fn usajobs_queries() -> Vec<Vec<(&'static str, &'static str)>> {
    let mut queries = Vec::new();
    for area in USAJOBS_AREAS {
        let place: Vec<(&str, &str)> = match area {
            Some(name) => vec![("LocationName", *name), ("Radius", "50")],
            None => vec![("RemoteIndicator", "True")],
        };
        for keyword in [
            vec![("Keyword", "software intern")],
            vec![
                ("Keyword", "computer science intern"),
                ("HiringPath", "student"),
            ],
        ] {
            let mut q = keyword;
            q.extend(place.iter().copied());
            q.push(("ResultsPerPage", "50"));
            queries.push(q);
        }
    }
    queries.push(vec![
        ("HiringPath", "student"),
        ("JobCategoryCode", "2210;1550;0854"),
        ("ResultsPerPage", "50"),
    ]);
    queries
}

/// Order duty stations so target metros come first, then cap a list that can run to hundreds.
fn usajobs_locations(descriptor: &Value) -> Vec<String> {
    let mut all: Vec<String> = Vec::new();
    for loc in descriptor
        .get("PositionLocation")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        push_unique(&mut all, non_empty(text(loc, "LocationName")));
    }
    let (mut local, others): (Vec<String>, Vec<String>) = all.into_iter().partition(|l| {
        let low = l.to_ascii_lowercase();
        TARGET_METROS.iter().any(|m| low.contains(m))
    });
    local.extend(others);
    local.truncate(MAX_USAJOBS_LOCATIONS);
    if local.is_empty() {
        push_unique(
            &mut local,
            non_empty(text(descriptor, "PositionLocationDisplay")),
        );
    }
    local
}

/// Returns the postings and the number of result items in the response.
pub fn parse_usajobs_json(body: &str) -> Result<(Vec<RawPosting>, usize)> {
    let root: Value = serde_json::from_str(body).context("usajobs: response is not valid JSON")?;
    let items = root
        .pointer("/SearchResult/SearchResultItems")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            anyhow!("SCHEMA WARNING [usajobs]: missing `SearchResult.SearchResultItems`")
        })?;
    let postings: Vec<RawPosting> = items
        .iter()
        .filter_map(|item| {
            let d = item.get("MatchedObjectDescriptor")?;
            let title = non_empty(text(d, "PositionTitle"))?;
            let url = non_empty(text(d, "PositionURI"))
                .or_else(|| {
                    d.pointer("/ApplyURI/0")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })?
                .replace("usajobs.gov:443/", "usajobs.gov/");
            let company = non_empty(text(d, "OrganizationName"))
                .or_else(|| non_empty(text(d, "DepartmentName")))?;
            let id = non_empty(text(item, "MatchedObjectId"))
                .or_else(|| non_empty(text(d, "PositionID")));
            let mut p = base_posting(USAJOBS_SOURCE, id, company, title, url);
            p.locations = usajobs_locations(d);
            let details = d.pointer("/UserArea/Details");
            p.remote = details
                .and_then(|v| v.get("RemoteIndicator"))
                .and_then(Value::as_bool)
                .filter(|&remote| remote);
            let student_path = details
                .and_then(|v| v.get("HiringPath"))
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .any(|h| h.eq_ignore_ascii_case("student"));
            p.source_is_internship = student_path;
            p.posted = iso_date(&text(d, "PublicationStartDate"));
            p.category = d
                .pointer("/JobCategory/0/Name")
                .and_then(Value::as_str)
                .map(str::to_string)
                .filter(|s| !s.is_empty());
            Some(p)
        })
        .collect();
    if !items.is_empty() && postings.is_empty() {
        return Err(anyhow!(
            "SCHEMA WARNING [usajobs]: {} results but none had a title, URL and agency",
            items.len()
        ));
    }
    Ok((postings, items.len()))
}

/// USAJobs search for student and intern software/IT roles. Skipped (`None`) without a key and
/// the email address USAJobs requires as the User-Agent.
pub async fn fetch_usajobs(
    http: &HttpClient,
    api_key: Option<&str>,
    email: Option<&str>,
) -> Option<(Vec<RawPosting>, SourceResult)> {
    let (key, email) = (configured(api_key)?, configured(email)?);
    let mut headers = HeaderMap::new();
    headers.insert(HOST, HeaderValue::from_static("data.usajobs.gov"));
    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
    let (Ok(agent), Ok(auth)) = (HeaderValue::from_str(email), HeaderValue::from_str(key)) else {
        let mut run = Run::new(USAJOBS_SOURCE);
        run.error(
            "USAJOBS_API_KEY or USAJOBS_EMAIL contains characters not allowed in an HTTP header",
        );
        return Some(run.finish());
    };
    headers.insert(USER_AGENT, agent);
    headers.insert(HeaderName::from_static("authorization-key"), auth);
    Some(
        usajobs_with(key, async |url: &str| {
            send_get(http, url, headers.clone()).await
        })
        .await,
    )
}

async fn usajobs_with(
    key: &str,
    mut send: impl AsyncFnMut(&str) -> Result<Reply>,
) -> (Vec<RawPosting>, SourceResult) {
    let mut run = Run::new(USAJOBS_SOURCE);
    let queries = usajobs_queries();
    let total = queries.len();
    for (i, query) in queries.into_iter().enumerate() {
        let url = match url::Url::parse_with_params(USAJOBS_URL, &query) {
            Ok(url) => url.to_string(),
            Err(e) => {
                run.error(format!("bad query {query:?}: {e}"));
                continue;
            }
        };
        let label = query
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("&");
        match send(&url).await {
            Ok(reply) if is_rate_limited(&reply) => {
                run.rate_limited(&reply, "queries", total - i - 1);
                break;
            }
            Ok(reply) if reply.ok() => {
                run.last_status = Some(reply.status);
                match parse_usajobs_json(&reply.body) {
                    Ok((rows, raw)) => run.add(raw, rows),
                    Err(e) => run.error(format!("{label}: {e:#}")),
                }
            }
            Ok(reply) => {
                run.last_status = Some(reply.status);
                run.error(format!("HTTP {} for {label}", reply.status));
            }
            Err(e) => run.error(redact(&format!("{label}: {e:#}"), key)),
        }
    }
    run.finish()
}

// ---------------------------------------------------------------------------
// Jooble
// ---------------------------------------------------------------------------

const JOOBLE_SOURCE: &str = "jooble";
/// The location of the nationwide remote search.
const JOOBLE_REMOTE_LOCATION: &str = "Remote";
/// Jooble allows about 100 requests a day, so a scan runs only these focused searches.
pub const JOOBLE_QUERIES: &[(&str, &str)] = &[
    ("software engineer intern", "St. Louis, MO"),
    ("software engineer intern", "Kansas City, MO"),
    ("software engineer intern", "Chicago, IL"),
    ("software developer intern", JOOBLE_REMOTE_LOCATION),
];
pub const JOOBLE_MAX_REQUESTS_PER_SCAN: usize = 6;
const _: () = assert!(JOOBLE_QUERIES.len() <= JOOBLE_MAX_REQUESTS_PER_SCAN);
/// Search radius in km around a metro search's city, one of the steps Jooble accepts (0, 4, 8,
/// 16, 26, 40, 80). Without it Jooble pads a city's results with far-away places (McLean, VA
/// for St. Louis). The `Remote` search has no place to measure from, so it goes without.
const JOOBLE_RADIUS_KM: &str = "80";

/// The request body for one search.
fn jooble_query(keywords: &str, location: &str) -> Value {
    let mut body = json!({"keywords": keywords, "location": location, "page": "1"});
    if location != JOOBLE_REMOTE_LOCATION {
        body["radius"] = json!(JOOBLE_RADIUS_KM);
    }
    body
}

/// Returns the postings and the number of jobs in the response.
pub fn parse_jooble_json(body: &str) -> Result<(Vec<RawPosting>, usize)> {
    let root: Value = serde_json::from_str(body).context("jooble: response is not valid JSON")?;
    let jobs = root
        .get("jobs")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("SCHEMA WARNING [jooble]: missing `jobs` array"))?;
    let postings: Vec<RawPosting> = jobs
        .iter()
        .filter_map(|j| {
            let title = non_empty(collapse_whitespace(&text(j, "title")))?;
            let url = non_empty(text(j, "link"))?;
            let company = non_empty(text(j, "company"))?;
            let mut p = base_posting(JOOBLE_SOURCE, non_empty(text(j, "id")), company, title, url);
            push_unique(&mut p.locations, non_empty(text(j, "location")));
            p.remote = p
                .locations
                .iter()
                .any(|l| l.to_ascii_lowercase().contains("remote"))
                .then_some(true);
            p.source_is_internship = text(j, "type").to_ascii_lowercase().contains("intern");
            p.updated = iso_date(&text(j, "updated"));
            Some(p)
        })
        .collect();
    Ok((postings, jobs.len()))
}

/// Jooble keyword search for the regional metros. Skipped (`None`) without a key.
pub async fn fetch_jooble(
    http: &HttpClient,
    api_key: Option<&str>,
) -> Option<(Vec<RawPosting>, SourceResult)> {
    let key = configured(api_key)?;
    let url = format!("https://jooble.org/api/{key}");
    Some(
        jooble_with(key, async |body: &Value| {
            send_post(http, &url, body, HeaderMap::new()).await
        })
        .await,
    )
}

async fn jooble_with(
    key: &str,
    mut send: impl AsyncFnMut(&Value) -> Result<Reply>,
) -> (Vec<RawPosting>, SourceResult) {
    let mut run = Run::new(JOOBLE_SOURCE);
    for (i, (keywords, location)) in JOOBLE_QUERIES.iter().enumerate() {
        let body = jooble_query(keywords, location);
        let label = format!("\"{keywords}\" in {location}");
        match send(&body).await {
            Ok(reply) if is_rate_limited(&reply) || reply.status == 403 => {
                run.rate_limited(&reply, "searches", JOOBLE_QUERIES.len() - i - 1);
                break;
            }
            Ok(reply) if reply.ok() => {
                run.last_status = Some(reply.status);
                match parse_jooble_json(&reply.body) {
                    Ok((rows, raw)) => run.add(raw, rows),
                    Err(e) => run.error(redact(&format!("{label}: {e:#}"), key)),
                }
            }
            Ok(reply) => {
                run.last_status = Some(reply.status);
                run.error(format!("HTTP {} for {label}", reply.status));
            }
            Err(e) => run.error(redact(&format!("{label}: {e:#}"), key)),
        }
    }
    run.finish()
}

// ---------------------------------------------------------------------------
// TheirStack
// ---------------------------------------------------------------------------

const THEIRSTACK_SOURCE: &str = "theirstack";
const THEIRSTACK_URL: &str = "https://api.theirstack.com/v1/jobs/search";
pub const THEIRSTACK_CACHE_FILE: &str = "theirstack_regional.json";
/// TheirStack bills one credit per returned job (350 a month on the free plan), so one search
/// a day at most: every scan within a day reuses the cached reply.
const THEIRSTACK_CACHE_HOURS: i64 = 24;
const THEIRSTACK_LIMIT: u32 = 25;

/// The single regional search TheirStack runs.
pub fn theirstack_query() -> Value {
    json!({
        "limit": THEIRSTACK_LIMIT,
        "posted_at_max_age_days": 21,
        "job_country_code_or": ["US"],
        "job_location_pattern_or": ["St\\. Louis", "Saint Louis", "Kansas City", "Overland Park", "Chicago"],
        "job_title_or": [
            "Software Engineer Intern",
            "Software Developer Intern",
            "SWE Intern",
            "Software Engineering Intern",
            "Full Stack Intern",
            "Backend Intern",
            "Frontend Intern",
            "Forward Deployed Intern",
            "Application Developer Intern",
            "Technology Intern"
        ]
    })
}

pub fn theirstack_cache_path(cache_dir: &Path) -> PathBuf {
    cache_dir.join(THEIRSTACK_CACHE_FILE)
}

#[derive(Debug, Serialize, Deserialize)]
struct TheirStackCache {
    fetched_at: DateTime<Utc>,
    /// The search that produced `body`; a different search makes the cache stale.
    query: Value,
    body: Value,
}

impl TheirStackCache {
    fn read(path: &Path, query: &Value) -> Option<Self> {
        let cache: Self = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
        (cache.query == *query).then_some(cache)
    }

    fn is_fresh(&self, now: DateTime<Utc>) -> bool {
        let age = now.signed_duration_since(self.fetched_at);
        age >= -chrono::Duration::minutes(5)
            && age < chrono::Duration::hours(THEIRSTACK_CACHE_HOURS)
    }
}

/// Returns the postings and the number of jobs in the response.
pub fn parse_theirstack_json(body: &str) -> Result<(Vec<RawPosting>, usize)> {
    let root: Value =
        serde_json::from_str(body).context("theirstack: response is not valid JSON")?;
    let jobs = root
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("SCHEMA WARNING [theirstack]: missing `data` array"))?;
    let postings: Vec<RawPosting> = jobs
        .iter()
        .filter_map(|j| {
            let title = non_empty(text(j, "job_title"))?;
            let url = non_empty(text(j, "final_url")).or_else(|| non_empty(text(j, "url")))?;
            let company = non_empty(text(j, "company")).or_else(|| {
                j.get("company_object")
                    .and_then(|c| non_empty(text(c, "name")))
            })?;
            let mut p = base_posting(
                THEIRSTACK_SOURCE,
                non_empty(text(j, "id")),
                company,
                title,
                url,
            );
            push_unique(
                &mut p.locations,
                non_empty(text(j, "short_location")).or_else(|| non_empty(text(j, "location"))),
            );
            p.remote = match j.get("remote").and_then(Value::as_bool) {
                Some(true) => Some(true),
                Some(false) if j.get("hybrid").and_then(Value::as_bool) != Some(true) => {
                    Some(false)
                }
                _ => None,
            };
            p.posted = iso_date(&text(j, "date_posted"));
            Some(p)
        })
        .collect();
    if !jobs.is_empty() && postings.is_empty() {
        return Err(anyhow!(
            "SCHEMA WARNING [theirstack]: {} jobs but none had a title, URL and company",
            jobs.len()
        ));
    }
    Ok((postings, jobs.len()))
}

/// One TheirStack search a day for regional internships, cached in `cache_dir`. Skipped
/// (`None`) without a key.
pub async fn fetch_theirstack(
    http: &HttpClient,
    api_key: Option<&str>,
    cache_dir: &Path,
) -> Option<(Vec<RawPosting>, SourceResult)> {
    let key = configured(api_key)?;
    let mut headers = HeaderMap::new();
    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
    match HeaderValue::from_str(&format!("Bearer {key}")) {
        Ok(mut auth) => {
            auth.set_sensitive(true);
            headers.insert(AUTHORIZATION, auth);
        }
        Err(_) => {
            let mut run = Run::new(THEIRSTACK_SOURCE);
            run.error("THEIRSTACK_API_KEY contains characters not allowed in an HTTP header");
            return Some(run.finish());
        }
    }
    Some(
        theirstack_with(
            key,
            &theirstack_cache_path(cache_dir),
            Utc::now(),
            async |body: &Value| send_post(http, THEIRSTACK_URL, body, headers.clone()).await,
        )
        .await,
    )
}

async fn theirstack_with(
    key: &str,
    cache_path: &Path,
    now: DateTime<Utc>,
    mut send: impl AsyncFnMut(&Value) -> Result<Reply>,
) -> (Vec<RawPosting>, SourceResult) {
    let mut run = Run::new(THEIRSTACK_SOURCE);
    let query = theirstack_query();
    let cached = TheirStackCache::read(cache_path, &query);

    if let Some(cache) = cached.as_ref().filter(|c| c.is_fresh(now)) {
        if let Ok((rows, raw)) = parse_theirstack_json(&cache.body.to_string()) {
            run.add(raw, rows);
            return run.finish();
        }
    }

    // Serve the last good reply when today's search cannot run.
    let fall_back = |run: &mut Run, cached: Option<TheirStackCache>| {
        if let Some(cache) = cached {
            if let Ok((rows, raw)) = parse_theirstack_json(&cache.body.to_string()) {
                run.add(raw, rows);
                run.warn(format!(
                    "serving {} cached postings from {}",
                    run.postings.len(),
                    cache.fetched_at.format("%Y-%m-%d %H:%M UTC")
                ));
            }
        }
    };

    match send(&query).await {
        Ok(reply) if is_rate_limited(&reply) => {
            run.last_status = Some(reply.status);
            run.warn(format!(
                "TheirStack rate/credit limit reached (HTTP {}) — skipping until it resets",
                reply.status
            ));
            fall_back(&mut run, cached);
        }
        Ok(reply) if reply.ok() => {
            run.last_status = Some(reply.status);
            match parse_theirstack_json(&reply.body) {
                Ok((rows, raw)) => {
                    run.add(raw, rows);
                    let body: Value = serde_json::from_str(&reply.body).unwrap_or(Value::Null);
                    let cache = TheirStackCache {
                        fetched_at: now,
                        query,
                        body,
                    };
                    if let Err(e) = crate::storage::write_json_atomic(cache_path, &cache) {
                        run.warn(format!("could not write the 24h cache, the next scan will spend credits again: {e:#}"));
                    }
                }
                Err(e) => {
                    run.error(format!("{e:#}"));
                    fall_back(&mut run, cached);
                }
            }
        }
        Ok(reply) => {
            run.last_status = Some(reply.status);
            run.error(format!("HTTP {} from {THEIRSTACK_URL}", reply.status));
            fall_back(&mut run, cached);
        }
        Err(e) => {
            run.error(redact(&format!("{e:#}"), key));
            fall_back(&mut run, cached);
        }
    }
    run.finish()
}

// ---------------------------------------------------------------------------
// Built In
// ---------------------------------------------------------------------------

const BUILTIN_SOURCE: &str = "builtin";
/// Internship-filtered developer and engineering boards: `(site, path)`. The filter must be in
/// the path: Built In ignores an `?experience=internship` query string.
pub const BUILTIN_BOARDS: &[(&str, &str)] = &[
    (
        "https://www.builtinchicago.org",
        "/jobs/dev-engineering/internship",
    ),
    (
        "https://builtin.com",
        "/jobs/remote/dev-engineering/internship",
    ),
];
pub const BUILTIN_MAX_PAGES: usize = 3;

/// One parsed Built In listing page.
#[derive(Debug, Default)]
pub struct BuiltinPage {
    pub postings: Vec<RawPosting>,
    /// The page links to a following page.
    pub has_next: bool,
}

fn selector(css: &str) -> Selector {
    Selector::parse(css).expect("static CSS selector")
}

fn element_text(el: ElementRef<'_>) -> String {
    collapse_whitespace(&el.text().collect::<String>())
}

/// "3 Months Ago", "Reposted 19 Days Ago", "Yesterday", "An Hour Ago". Returns the date and
/// whether it is a repost date rather than the original posting date.
fn builtin_age(label: &str, today: NaiveDate) -> Option<(NaiveDate, bool)> {
    let low = label.trim().to_ascii_lowercase();
    let reposted = low.starts_with("reposted");
    let rest = low
        .trim_start_matches("reposted")
        .trim_start_matches("posted")
        .trim();
    if rest.contains("today") || rest.contains("just now") {
        return Some((today, reposted));
    }
    if rest.contains("yesterday") {
        return Some((today.pred_opt()?, reposted));
    }
    let mut words = rest.split_whitespace();
    let count: u64 = match words.next()? {
        "a" | "an" | "one" => 1,
        n => n.parse().ok()?,
    };
    let unit = words.next()?;
    let days =
        if unit.starts_with("minute") || unit.starts_with("hour") || unit.starts_with("second") {
            0
        } else if unit.starts_with("day") {
            count
        } else if unit.starts_with("week") {
            count * 7
        } else if unit.starts_with("month") {
            count * 30
        } else if unit.starts_with("year") {
            count * 365
        } else {
            return None;
        };
    Some((today.checked_sub_days(Days::new(days))?, reposted))
}

/// The attribute block (icon plus value) that holds an icon such as `fa-location-dot`.
fn icon_block<'a>(card: ElementRef<'a>, icon: &str) -> Option<ElementRef<'a>> {
    let icon = card.select(&selector(&format!("i.{icon}"))).next()?;
    // <div block><div icon-wrapper><i/></div><span>value</span></div>
    let wrapper = ElementRef::wrap(icon.parent()?)?;
    ElementRef::wrap(wrapper.parent()?)
}

fn builtin_card(card: ElementRef<'_>, site: &url::Url, today: NaiveDate) -> Option<RawPosting> {
    let link = card
        .select(&selector(r#"a[data-id="job-card-title"]"#))
        .next()?;
    let title = non_empty(element_text(link))?;
    let url = site.join(link.value().attr("href")?).ok()?.to_string();
    let company = non_empty(
        card.select(&selector(r#"[data-id="company-title"]"#))
            .next()
            .map(element_text)
            .unwrap_or_default(),
    )?;
    let id = link
        .value()
        .attr("data-builtin-track-job-id")
        .map(str::to_string)
        .or_else(|| {
            card.value()
                .id()
                .and_then(|id| id.strip_prefix("job-card-"))
                .map(str::to_string)
        })
        .or_else(|| url.rsplit('/').next().map(str::to_string))
        .filter(|id| !id.is_empty());
    let mut p = base_posting(BUILTIN_SOURCE, id, company, title, url);
    p.source_is_internship = true;

    if let Some(block) = icon_block(card, "fa-location-dot") {
        if let Some(value) = block.select(&selector("span")).next() {
            match value.value().attr("data-bs-title") {
                // "3 Locations" with the list in a tooltip.
                Some(tooltip) => {
                    let fragment = Html::parse_fragment(tooltip);
                    for div in fragment.select(&selector("div")) {
                        push_unique(&mut p.locations, non_empty(element_text(div)));
                    }
                }
                None => push_unique(&mut p.locations, non_empty(element_text(value))),
            }
        }
    }
    if let Some(block) = icon_block(card, "fa-house-building") {
        let workplace = block
            .select(&selector("span"))
            .next()
            .map(element_text)
            .unwrap_or_default()
            .to_ascii_lowercase();
        if workplace.contains("remote") {
            p.remote = Some(true);
        } else if workplace.contains("office") || workplace.contains("hybrid") {
            p.remote = Some(false);
        }
    }
    if let Some(clock) = card.select(&selector("i.fa-clock")).next() {
        let label = clock
            .parent()
            .and_then(ElementRef::wrap)
            .map(element_text)
            .unwrap_or_default();
        match builtin_age(&label, today) {
            Some((date, true)) => p.updated = Some(date),
            Some((date, false)) => p.posted = Some(date),
            None => {}
        }
    }
    Some(p)
}

/// Every `JobPosting` object anywhere in a JSON-LD document (top level, arrays, `@graph`).
fn json_ld_job_postings<'a>(value: &'a Value, out: &mut Vec<&'a Value>) {
    match value {
        Value::Array(items) => items.iter().for_each(|v| json_ld_job_postings(v, out)),
        Value::Object(map) => {
            let is_posting = match map.get("@type") {
                Some(Value::String(t)) => t == "JobPosting",
                Some(Value::Array(types)) => types.iter().any(|t| t == "JobPosting"),
                _ => false,
            };
            if is_posting {
                out.push(value);
            } else if let Some(graph) = map.get("@graph") {
                json_ld_job_postings(graph, out);
            }
        }
        _ => {}
    }
}

fn json_ld_posting(job: &Value, site: &url::Url) -> Option<RawPosting> {
    let title = non_empty(collapse_whitespace(&text(job, "title")))?;
    let url = site.join(&non_empty(text(job, "url"))?).ok()?.to_string();
    let org = job.get("hiringOrganization")?;
    let company = non_empty(text(org, "name")).or_else(|| org.as_str().map(str::to_string))?;
    let id = job
        .get("identifier")
        .and_then(|i| non_empty(text(i, "value")).or_else(|| i.as_str().map(str::to_string)))
        .or_else(|| url.rsplit('/').next().map(str::to_string));
    let mut p = base_posting(BUILTIN_SOURCE, id, company, title, url);
    p.source_is_internship = true;
    let places = match job.get("jobLocation") {
        Some(Value::Array(list)) => list.iter().collect(),
        Some(one) => vec![one],
        None => Vec::new(),
    };
    for place in places {
        let address = place.get("address").unwrap_or(place);
        let joined = ["addressLocality", "addressRegion", "addressCountry"]
            .iter()
            .filter_map(|k| non_empty(text(address, k)))
            .collect::<Vec<_>>()
            .join(", ");
        push_unique(&mut p.locations, non_empty(joined));
    }
    if text(job, "jobLocationType").eq_ignore_ascii_case("TELECOMMUTE") {
        p.remote = Some(true);
    }
    p.posted = iso_date(&text(job, "datePosted"));
    Some(p)
}

/// Parse one Built In listing page: server-rendered job cards plus any JSON-LD `JobPosting`
/// blocks. An `ItemList` that promises jobs the page did not yield is reported as drift.
pub fn parse_builtin_html(page_url: &str, html: &str, today: NaiveDate) -> Result<BuiltinPage> {
    let site =
        url::Url::parse(page_url).with_context(|| format!("builtin: bad page URL {page_url}"))?;
    let doc = Html::parse_document(html);
    let mut page = BuiltinPage::default();
    let mut seen = HashSet::new();
    for card in doc.select(&selector(r#"div[data-id="job-card"]"#)) {
        if let Some(p) = builtin_card(card, &site, today) {
            if seen.insert(p.url.clone()) {
                page.postings.push(p);
            }
        }
    }
    let mut listed = 0;
    for script in doc.select(&selector(r#"script[type="application/ld+json"]"#)) {
        let Ok(value) = serde_json::from_str::<Value>(&script.text().collect::<String>()) else {
            continue;
        };
        let mut jobs = Vec::new();
        json_ld_job_postings(&value, &mut jobs);
        for job in jobs {
            if let Some(p) = json_ld_posting(job, &site) {
                if seen.insert(p.url.clone()) {
                    page.postings.push(p);
                }
            }
        }
        let lists = value
            .get("@graph")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .chain(std::iter::once(&value));
        for list in lists.filter(|v| v.get("@type").and_then(Value::as_str) == Some("ItemList")) {
            listed += list
                .get("numberOfItems")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize;
        }
    }
    if listed > 0 && page.postings.is_empty() {
        return Err(anyhow!(
            "SCHEMA WARNING [builtin]: page lists {listed} jobs but no job card or JobPosting parsed"
        ));
    }
    page.has_next = doc
        .select(&selector(r#"a[aria-label="Go to Next Page"]"#))
        .next()
        .is_some();
    Ok(page)
}

fn builtin_page_url(site: &str, path: &str, page: usize) -> String {
    if page <= 1 {
        format!("{site}{path}")
    } else {
        format!("{site}{path}?page={page}")
    }
}

/// Built In Chicago and Built In remote internship boards, up to [`BUILTIN_MAX_PAGES`] pages
/// each. Needs no key.
pub async fn fetch_builtin(http: &HttpClient) -> (Vec<RawPosting>, SourceResult) {
    builtin_with(chrono::Local::now().date_naive(), async |url: &str| {
        send_get(http, url, HeaderMap::new()).await
    })
    .await
}

async fn builtin_with(
    today: NaiveDate,
    mut send: impl AsyncFnMut(&str) -> Result<Reply>,
) -> (Vec<RawPosting>, SourceResult) {
    let mut run = Run::new(BUILTIN_SOURCE);
    'boards: for (site, path) in BUILTIN_BOARDS {
        for page in 1..=BUILTIN_MAX_PAGES {
            let url = builtin_page_url(site, path, page);
            match send(&url).await {
                Ok(reply) if is_rate_limited(&reply) || reply.status == 403 => {
                    let remaining = BUILTIN_MAX_PAGES - page;
                    run.rate_limited(&reply, "pages on this board", remaining);
                    // A block on one Built In site usually covers the other one too.
                    break 'boards;
                }
                Ok(reply) if reply.ok() => {
                    run.last_status = Some(reply.status);
                    match parse_builtin_html(&url, &reply.body, today) {
                        Ok(parsed) => {
                            let count = parsed.postings.len();
                            run.add(count, parsed.postings);
                            if !parsed.has_next || count == 0 {
                                break;
                            }
                        }
                        Err(e) => {
                            run.error(format!("{url}: {e:#}"));
                            break;
                        }
                    }
                }
                Ok(reply) => {
                    run.last_status = Some(reply.status);
                    run.error(format!("HTTP {} from {url}", reply.status));
                    break;
                }
                Err(e) => {
                    run.error(format!("{e:#}"));
                    break;
                }
            }
        }
    }
    run.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn day(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    fn reply(status: u16, body: &str) -> Result<Reply> {
        Ok(Reply {
            status,
            body: body.to_string(),
        })
    }

    // ---------------- USAJobs ----------------

    const USAJOBS_BODY: &str = r#"{"LanguageCode":"EN","SearchParameters":{},"SearchResult":{
      "SearchResultCount":3,"SearchResultCountAll":3,"SearchResultItems":[
        {"MatchedObjectId":"893069100","MatchedObjectDescriptor":{
          "PositionID":"K-27-DHA-1","PositionTitle":"Student Trainee (Information Technology)",
          "PositionURI":"https://www.usajobs.gov:443/job/893069100","ApplyURI":["https://www.usajobs.gov:443/job/893069100"],
          "PositionLocationDisplay":"Multiple Locations",
          "PositionLocation":[{"LocationName":"Denver, Colorado"},{"LocationName":"St. Louis, Missouri"},{"LocationName":"Denver, Colorado"}],
          "OrganizationName":"Defense Finance and Accounting Service","DepartmentName":"Department of Defense",
          "JobCategory":[{"Name":"Information Technology Management","Code":"2210"}],
          "PublicationStartDate":"2026-12-02T00:00:00.0000",
          "UserArea":{"Details":{"HiringPath":["student","public"],"RemoteIndicator":false}}}},
        {"MatchedObjectId":"893069101","MatchedObjectDescriptor":{
          "PositionTitle":"IT Specialist (Intern)","PositionURI":"https://www.usajobs.gov:443/job/893069101",
          "PositionLocationDisplay":"Anywhere in the U.S. (remote job)","PositionLocation":[],
          "OrganizationName":"","DepartmentName":"Department of the Treasury",
          "PublicationStartDate":"2026-11-20T09:21:39.9000",
          "UserArea":{"Details":{"HiringPath":["public"],"RemoteIndicator":true}}}},
        {"MatchedObjectId":"893069102","MatchedObjectDescriptor":{"PositionTitle":""}}
      ]}}"#;

    #[test]
    fn usajobs_parser() {
        let (p, raw) = parse_usajobs_json(USAJOBS_BODY).unwrap();
        assert_eq!((raw, p.len()), (3, 2));
        assert_eq!(p[0].source, "usajobs");
        assert_eq!(p[0].source_id.as_deref(), Some("893069100"));
        assert_eq!(p[0].company, "Defense Finance and Accounting Service");
        assert_eq!(p[0].url, "https://www.usajobs.gov/job/893069100");
        // Target metros first, duplicates dropped.
        assert_eq!(
            p[0].locations,
            vec!["St. Louis, Missouri", "Denver, Colorado"]
        );
        assert_eq!(p[0].posted, Some(day(2026, 12, 2)));
        assert_eq!(
            p[0].category.as_deref(),
            Some("Information Technology Management")
        );
        assert!(p[0].source_is_internship && p[0].active && p[0].is_visible);
        assert_eq!(p[0].remote, None);
        // Agency falls back to the department; the display string stands in for no locations.
        assert_eq!(p[1].company, "Department of the Treasury");
        assert_eq!(p[1].locations, vec!["Anywhere in the U.S. (remote job)"]);
        assert_eq!(p[1].remote, Some(true));
        assert!(!p[1].source_is_internship);
    }

    #[test]
    fn usajobs_caps_long_duty_station_lists_with_metros_first() {
        let mut locations: Vec<Value> = (0..20)
            .map(|i| json!({"LocationName": format!("Town {i}, Idaho")}))
            .collect();
        locations.push(json!({"LocationName": "Kansas City, Missouri"}));
        let d = json!({"PositionLocation": locations});
        let picked = usajobs_locations(&d);
        assert_eq!(picked.len(), MAX_USAJOBS_LOCATIONS);
        assert_eq!(picked[0], "Kansas City, Missouri");
    }

    #[test]
    fn usajobs_schema_drift() {
        assert!(parse_usajobs_json(r#"{"SearchResult":{}}"#)
            .unwrap_err()
            .to_string()
            .contains("SCHEMA WARNING"));
        assert!(parse_usajobs_json("<html>").is_err());
        let renamed =
            r#"{"SearchResult":{"SearchResultItems":[{"MatchedObjectDescriptor":{"Title":"x"}}]}}"#;
        assert!(parse_usajobs_json(renamed).is_err());
        let empty = r#"{"SearchResult":{"SearchResultItems":[]}}"#;
        assert!(parse_usajobs_json(empty).unwrap().0.is_empty());
    }

    #[test]
    fn usajobs_queries_cover_each_metro_and_remote() {
        let queries = usajobs_queries();
        assert_eq!(queries.len(), USAJOBS_AREAS.len() * 2 + 1);
        for q in &queries {
            assert!(q.contains(&("ResultsPerPage", "50")));
        }
        for metro in [
            "St. Louis, Missouri",
            "Kansas City, Missouri",
            "Chicago, Illinois",
        ] {
            assert_eq!(
                queries
                    .iter()
                    .filter(|q| q.contains(&("LocationName", metro)))
                    .count(),
                2
            );
        }
        assert_eq!(
            queries
                .iter()
                .filter(|q| q.contains(&("RemoteIndicator", "True")))
                .count(),
            2
        );
        assert!(queries.iter().all(|q| q
            .iter()
            .any(|(k, v)| (*k == "Keyword" && v.contains("intern"))
                || (*k == "HiringPath" && *v == "student"))));
    }

    #[tokio::test]
    async fn usajobs_unconfigured_is_silently_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let http = HttpClient::new(Default::default(), dir.path().into()).unwrap();
        assert!(fetch_usajobs(&http, None, Some("me@example.com"))
            .await
            .is_none());
        assert!(fetch_usajobs(&http, Some("key"), Some("  "))
            .await
            .is_none());
        assert!(fetch_jooble(&http, Some("")).await.is_none());
        assert!(fetch_theirstack(&http, None, dir.path()).await.is_none());
    }

    #[tokio::test]
    async fn usajobs_rate_limit_keeps_earlier_results_and_stops() {
        let calls = RefCell::new(Vec::new());
        let (postings, result) = usajobs_with("SECRET", async |url: &str| {
            calls.borrow_mut().push(url.to_string());
            match calls.borrow().len() {
                1 => reply(200, USAJOBS_BODY),
                2 => reply(200, USAJOBS_BODY), // Same jobs again: deduplicated.
                _ => reply(429, "Too Many Requests"),
            }
        })
        .await;
        assert_eq!(calls.borrow().len(), 3, "stops at the first 429");
        assert!(calls.borrow()[0]
            .starts_with("https://data.usajobs.gov/api/search?Keyword=software+intern"));
        assert_eq!(postings.len(), 2);
        assert_eq!(result.status, SourceStatus::Partial);
        assert_eq!(result.http_status, Some(429));
        assert_eq!(result.kept_count, 2);
        assert!(
            result.warnings[0].contains("rate limit reached (HTTP 429)"),
            "{:?}",
            result.warnings
        );
        assert!(result.warnings[0].contains("skipped 6 remaining queries"));
        assert!(result.error.is_none());
    }

    #[tokio::test]
    async fn usajobs_total_outage_fails_and_partial_outage_warns() {
        let (_, result) = usajobs_with("SECRET", async |_: &str| -> Result<Reply> {
            Err(anyhow!("connection refused for key SECRET"))
        })
        .await;
        assert_eq!(result.status, SourceStatus::Failed);
        let err = result.error.unwrap();
        assert!(
            !err.contains("SECRET") && err.contains("<redacted>"),
            "{err}"
        );

        let n = RefCell::new(0);
        let (postings, result) = usajobs_with("k", async |_: &str| {
            *n.borrow_mut() += 1;
            if *n.borrow() == 1 {
                reply(503, "")
            } else {
                reply(200, USAJOBS_BODY)
            }
        })
        .await;
        assert_eq!(postings.len(), 2);
        assert_eq!(result.status, SourceStatus::Partial);
        assert!(result.warnings[0].contains("HTTP 503"));
    }

    // ---------------- Jooble ----------------

    const JOOBLE_BODY: &str = r#"{"totalCount":3,"jobs":[
      {"title":"Software Engineer Intern","location":"St. Louis, MO","snippet":"...","salary":"","source":"indeed",
       "type":"Internship","link":"https://jooble.org/desc/-1?ckey=x","company":"World Wide Technology",
       "updated":"2026-12-28T00:00:00.0000000","id":-1234567890123456789},
      {"title":"Software Developer Intern (Remote)","location":"Remote","type":"","link":"https://jooble.org/desc/22",
       "company":"Acme","updated":"2026-12-20T00:00:00.0000000","id":"22"},
      {"title":"No company","location":"Chicago, IL","link":"https://jooble.org/desc/33","company":"","id":33}
    ]}"#;

    #[test]
    fn jooble_parser() {
        let (p, raw) = parse_jooble_json(JOOBLE_BODY).unwrap();
        assert_eq!((raw, p.len()), (3, 2));
        assert_eq!(p[0].source, "jooble");
        assert_eq!(p[0].source_id.as_deref(), Some("-1234567890123456789"));
        assert_eq!(p[0].company, "World Wide Technology");
        assert_eq!(p[0].locations, vec!["St. Louis, MO"]);
        assert_eq!(p[0].updated, Some(day(2026, 12, 28)));
        assert!(p[0].source_is_internship);
        assert_eq!(p[0].remote, None);
        assert_eq!(p[1].source_id.as_deref(), Some("22"));
        assert_eq!(p[1].remote, Some(true));
        assert!(parse_jooble_json(r#"{"totalCount":0}"#)
            .unwrap_err()
            .to_string()
            .contains("SCHEMA WARNING"));
    }

    #[test]
    fn jooble_stays_inside_its_daily_budget() {
        assert!((3..=4).contains(&JOOBLE_QUERIES.len()));
        for metro in ["St. Louis, MO", "Kansas City, MO", "Chicago, IL"] {
            assert!(
                JOOBLE_QUERIES.iter().any(|(_, loc)| *loc == metro),
                "{metro}"
            );
        }
    }

    #[tokio::test]
    async fn jooble_deduplicates_and_stops_on_quota() {
        let bodies = RefCell::new(Vec::new());
        let (postings, result) = jooble_with("KEY123", async |body: &Value| {
            bodies.borrow_mut().push(body.clone());
            match bodies.borrow().len() {
                1 | 2 => reply(200, JOOBLE_BODY),
                _ => reply(
                    403,
                    r#"{"message":"You have exceeded the limit of requests"}"#,
                ),
            }
        })
        .await;
        assert_eq!(
            bodies.borrow().len(),
            3,
            "no requests after the quota reply"
        );
        // Metro searches stay inside an 80 km (~50 mi) radius, covering suburbs without letting
        // Jooble pad results with far-away states; the remote search has no place to measure from.
        assert_eq!(
            bodies.borrow()[0],
            json!({"keywords": "software engineer intern", "location": "St. Louis, MO", "page": "1", "radius": "80"})
        );
        assert!(bodies
            .borrow()
            .iter()
            .all(|b| b["radius"] == "80" && b["location"] != "Remote"));
        assert_eq!(
            jooble_query("software developer intern", "Remote"),
            json!({"keywords": "software developer intern", "location": "Remote", "page": "1"})
        );
        assert_eq!(
            postings.len(),
            2,
            "rows repeated across searches are kept once"
        );
        assert_eq!(result.status, SourceStatus::Partial);
        assert_eq!((result.fetched_count, result.kept_count), (6, 2));
        assert!(
            result.warnings[0].contains("skipped 1 remaining searches"),
            "{:?}",
            result.warnings
        );
    }

    #[tokio::test]
    async fn jooble_rate_limit_on_first_search_is_partial_not_failed() {
        let (postings, result) = jooble_with("KEY123", async |_: &Value| reply(429, "")).await;
        assert!(postings.is_empty());
        assert_eq!(result.status, SourceStatus::Partial);
        assert!(result.error.is_none());

        let (_, result) = jooble_with("KEY123", async |_: &Value| -> Result<Reply> {
            Err(anyhow!(
                "HTTP POST failed for https://jooble.org/api/KEY123"
            ))
        })
        .await;
        assert_eq!(result.status, SourceStatus::Failed);
        assert!(!result.error.unwrap().contains("KEY123"));
    }

    // ---------------- TheirStack ----------------

    const THEIRSTACK_BODY: &str = r#"{"metadata":{"total_results":2},"data":[
      {"id":101,"job_title":"Software Engineer Intern","url":"https://www.linkedin.com/jobs/view/1",
       "final_url":"https://boards.greenhouse.io/acme/jobs/1","date_posted":"2026-12-22","company":"Acme",
       "location":"St. Louis, Missouri, United States","short_location":"St. Louis, MO","remote":false,"hybrid":false},
      {"id":102,"job_title":"Backend Intern","url":"https://example.test/2","date_posted":"2026-12-21",
       "company_object":{"name":"Beta Corp"},"location":"Chicago, IL","remote":true},
      {"id":103,"job_title":"","url":"https://example.test/3","company":"Gamma"}
    ]}"#;

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-30T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn theirstack_parser() {
        let (p, raw) = parse_theirstack_json(THEIRSTACK_BODY).unwrap();
        assert_eq!((raw, p.len()), (3, 2));
        assert_eq!(p[0].source, "theirstack");
        assert_eq!(p[0].source_id.as_deref(), Some("101"));
        assert_eq!(p[0].url, "https://boards.greenhouse.io/acme/jobs/1");
        assert_eq!(p[0].locations, vec!["St. Louis, MO"]);
        assert_eq!(p[0].remote, Some(false));
        assert_eq!(p[0].posted, Some(day(2026, 12, 22)));
        assert_eq!(p[1].company, "Beta Corp");
        assert_eq!(p[1].url, "https://example.test/2");
        assert_eq!(p[1].remote, Some(true));
        assert!(parse_theirstack_json(r#"{"error":"x"}"#)
            .unwrap_err()
            .to_string()
            .contains("SCHEMA WARNING"));
    }

    #[test]
    fn theirstack_query_is_one_small_regional_search() {
        let q = theirstack_query();
        assert_eq!(q["limit"], 25);
        assert_eq!(q["posted_at_max_age_days"], 21);
        assert_eq!(q["job_country_code_or"], json!(["US"]));
        assert!(q["job_location_pattern_or"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p == "St\\. Louis"));
        assert_eq!(q["job_title_or"].as_array().unwrap().len(), 10);
    }

    #[tokio::test]
    async fn theirstack_caches_for_24_hours_and_spends_no_credits_meanwhile() {
        let dir = tempfile::tempdir().unwrap();
        let path = theirstack_cache_path(dir.path());
        let calls = RefCell::new(0);
        let send = async |_: &Value| {
            *calls.borrow_mut() += 1;
            reply(200, THEIRSTACK_BODY)
        };
        let (p, r) = theirstack_with("k", &path, now(), send).await;
        assert_eq!(
            (p.len(), r.status, *calls.borrow()),
            (2, SourceStatus::Ok, 1)
        );
        assert!(path.ends_with("theirstack_regional.json") && path.exists());

        // Later the same day: served from the cache without a request.
        let later = now() + chrono::Duration::hours(23);
        let (p, r) = theirstack_with("k", &path, later, async |_: &Value| -> Result<Reply> {
            panic!("a fresh cache must not spend credits")
        })
        .await;
        assert_eq!((p.len(), r.status), (2, SourceStatus::Ok));
        assert_eq!(r.http_status, None);

        // A day later the cache is stale and one new search runs.
        let next_day = now() + chrono::Duration::hours(25);
        let (_, r) = theirstack_with("k", &path, next_day, async |_: &Value| {
            *calls.borrow_mut() += 1;
            reply(200, r#"{"data":[]}"#)
        })
        .await;
        assert_eq!((r.status, *calls.borrow()), (SourceStatus::Ok, 2));
        let cache: TheirStackCache =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(cache.fetched_at, next_day);
    }

    #[tokio::test]
    async fn theirstack_changed_search_invalidates_the_cache() {
        let dir = tempfile::tempdir().unwrap();
        let path = theirstack_cache_path(dir.path());
        let old = TheirStackCache {
            fetched_at: now(),
            query: json!({"limit": 5}),
            body: serde_json::from_str(THEIRSTACK_BODY).unwrap(),
        };
        crate::storage::write_json_atomic(&path, &old).unwrap();
        let calls = RefCell::new(0);
        let (_, r) = theirstack_with("k", &path, now(), async |_: &Value| {
            *calls.borrow_mut() += 1;
            reply(200, r#"{"data":[]}"#)
        })
        .await;
        assert_eq!((*calls.borrow(), r.status), (1, SourceStatus::Ok));
    }

    #[tokio::test]
    async fn theirstack_credit_and_rate_limits_are_partial_and_reuse_stale_cache() {
        let dir = tempfile::tempdir().unwrap();
        let path = theirstack_cache_path(dir.path());

        // No cache yet: 402 yields nothing, but never a failure.
        let (p, r) = theirstack_with("k", &path, now(), async |_: &Value| {
            reply(402, r#"{"detail":"Not enough credits"}"#)
        })
        .await;
        assert!(p.is_empty());
        assert_eq!(
            (r.status, r.http_status),
            (SourceStatus::Partial, Some(402))
        );
        assert!(
            r.warnings[0].contains("TheirStack rate/credit limit reached (HTTP 402)"),
            "{:?}",
            r.warnings
        );
        assert!(r.error.is_none());
        assert!(!path.exists());

        // A two-day-old cache is served when rate limited.
        let stale = TheirStackCache {
            fetched_at: now() - chrono::Duration::hours(48),
            query: theirstack_query(),
            body: serde_json::from_str(THEIRSTACK_BODY).unwrap(),
        };
        crate::storage::write_json_atomic(&path, &stale).unwrap();
        let (p, r) =
            theirstack_with("k", &path, now(), async |_: &Value| reply(429, "slow down")).await;
        assert_eq!(p.len(), 2);
        assert_eq!(r.status, SourceStatus::Partial);
        assert!(r.warnings.iter().any(|w| w.contains("HTTP 429")));
        assert!(
            r.warnings
                .iter()
                .any(|w| w.contains("serving 2 cached postings from 2026-12-28")),
            "{:?}",
            r.warnings
        );

        // A server error falls back to the stale cache too; without one it fails.
        let (p, r) = theirstack_with("k", &path, now(), async |_: &Value| reply(500, "")).await;
        assert_eq!((p.len(), r.status), (2, SourceStatus::Partial));
        std::fs::remove_file(&path).unwrap();
        let (_, r) =
            theirstack_with("k", &path, now(), async |_: &Value| reply(401, "bad key")).await;
        assert_eq!(r.status, SourceStatus::Failed);
    }

    // ---------------- Built In ----------------

    /// Two cards in Built In's server-rendered markup (Dec 2026), trimmed.
    const BUILTIN_HTML: &str = r##"<html><head>
    <script type="application/ld&#x2B;json">
        {"@context":"https://schema.org","@graph":[{"@type":"CollectionPage","name":"Internship Jobs"},
        {"@type":"ItemList","name":"Top Internship Software Engineer Jobs in Chicago, IL","numberOfItems":2,"itemListElement":[]}]}
    </script></head><body>
    <div id="job-card-11477234" data-id="job-card" class="job-bounded-responsive"><div id="main" class="row">
      <div class="left-side-tile-item-2"><a href="/company/frb" data-id="company-title" class="font-barlow"><span>Federal Reserve Bank of Chicago</span></a></div>
      <div class="left-side-tile-item-3"><h2><a href="/job/summer-2027-intern-computer-science/11477234" data-id="job-card-title" data-builtin-track-job-id="11477234">Summer 2027 Intern-Computer   Science</a></h2></div>
      <div class="bounded-attribute-section"><div class="d-flex align-items-start gap-sm position-relative"><span class="fs-xs fw-bold"><i class="fa-regular fa-clock fs-xs"></i>3 Months Ago</span></div>
        <div class="d-flex gap-md"><div class="d-flex align-items-start gap-sm"><div class="d-flex h-lg"><i class="fa-regular fa-house-building fs-xs"></i></div>
          <span class="font-barlow text-gray-04">Hybrid</span></div></div>
        <div class="d-flex align-items-start gap-sm"><div class="d-flex h-lg"><i class="fa-regular fa-location-dot fs-xs"></i></div>
          <div><span class="font-barlow text-gray-04">Chicago, IL, USA</span></div></div>
        <div class="d-flex align-items-start gap-sm"><div class="d-flex h-lg"><i class="fa-regular fa-trophy fs-xs"></i></div><span class="font-barlow">Internship</span></div>
      </div></div>
      <div id="drop-data-11477234" class="collapse"><div class="mb-md">Fintech</div></div>
    </div>
    <div id="job-card-13351876" data-id="job-card"><div id="main" class="row">
      <a href="/company/first-horizon" data-id="company-title"><span>First Horizon Bank</span></a>
      <h2><a href="https://builtin.com/job/information-technology-intern/13351876" data-id="job-card-title" data-builtin-track-job-id="13351876">Information Technology Intern</a></h2>
      <div class="d-flex align-items-start gap-sm position-relative"><span class="fs-xs"><i class="fa-regular fa-clock fs-xs"></i>Reposted 19 Days Ago</span></div>
      <div class="d-flex align-items-start gap-sm"><div class="d-flex"><i class="fa-regular fa-house-building fs-xs"></i></div><span class="font-barlow">In-Office or Remote</span></div>
      <div class="d-flex align-items-start gap-sm"><div class="d-flex"><i class="fa-regular fa-location-dot fs-xs"></i></div>
        <div><span class="font-barlow text-decoration-underline" data-bs-toggle="tooltip" data-bs-html="true" aria-label="Job locations" data-bs-title="&lt;div class=&#x27;text-truncate&#x27;&gt;NC, USA&lt;/div&gt;&lt;div class=&#x27;text-truncate&#x27;&gt;Memphis, TN, USA&lt;/div&gt;&lt;div class=&#x27;text-truncate&#x27;&gt;Birmingham, AL, USA&lt;/div&gt;">3 Locations
        </span></div></div>
    </div></div>
    <nav><ul><li><a href="/jobs/dev-engineering/internship?page=2" aria-label="Go to Next Page" class="page-link">next</a></li></ul></nav>
    </body></html>"##;

    #[test]
    fn builtin_cards() {
        let today = day(2026, 12, 30);
        let page = parse_builtin_html(
            "https://www.builtinchicago.org/jobs/dev-engineering/internship",
            BUILTIN_HTML,
            today,
        )
        .unwrap();
        assert!(page.has_next);
        let p = &page.postings;
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].source, "builtin");
        assert_eq!(p[0].source_id.as_deref(), Some("11477234"));
        assert_eq!(p[0].company, "Federal Reserve Bank of Chicago");
        assert_eq!(p[0].title, "Summer 2027 Intern-Computer Science");
        assert_eq!(
            p[0].url,
            "https://www.builtinchicago.org/job/summer-2027-intern-computer-science/11477234"
        );
        assert_eq!(p[0].locations, vec!["Chicago, IL, USA"]);
        assert_eq!(p[0].remote, Some(false));
        assert_eq!(p[0].posted, Some(day(2026, 10, 1)));
        assert!(p[0].source_is_internship && p[0].active && p[0].is_visible);

        assert_eq!(
            p[1].url,
            "https://builtin.com/job/information-technology-intern/13351876"
        );
        assert_eq!(
            p[1].locations,
            vec!["NC, USA", "Memphis, TN, USA", "Birmingham, AL, USA"]
        );
        assert_eq!(p[1].remote, Some(true));
        assert_eq!((p[1].posted, p[1].updated), (None, Some(day(2026, 12, 11))));
    }

    #[test]
    fn builtin_json_ld_job_postings_and_drift() {
        let html = r#"<html><head><script type="application/ld+json">[{"@context":"https://schema.org","@type":"JobPosting",
            "title":"Backend Intern","url":"/job/backend-intern/77","datePosted":"2026-12-20",
            "hiringOrganization":{"@type":"Organization","name":"Sprout Social"},
            "identifier":{"@type":"PropertyValue","value":"77"},
            "jobLocation":[{"@type":"Place","address":{"addressLocality":"Chicago","addressRegion":"IL","addressCountry":"US"}}],
            "jobLocationType":"TELECOMMUTE"}]</script></head><body></body></html>"#;
        let page = parse_builtin_html(
            "https://www.builtinchicago.org/jobs",
            html,
            day(2026, 12, 30),
        )
        .unwrap();
        assert!(!page.has_next);
        let p = &page.postings[0];
        assert_eq!(
            (p.company.as_str(), p.source_id.as_deref()),
            ("Sprout Social", Some("77"))
        );
        assert_eq!(
            p.url,
            "https://www.builtinchicago.org/job/backend-intern/77"
        );
        assert_eq!(p.locations, vec!["Chicago, IL, US"]);
        assert_eq!(p.remote, Some(true));
        assert_eq!(p.posted, Some(day(2026, 12, 20)));

        // The page promises jobs but the card markup changed.
        let drifted = BUILTIN_HTML.replace("data-id=\"job-card\"", "data-id=\"job-tile\"");
        let err = parse_builtin_html("https://builtin.com/jobs", &drifted, day(2026, 12, 30))
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("SCHEMA WARNING [builtin]: page lists 2 jobs"),
            "{err}"
        );
        // An empty results page is fine.
        assert!(parse_builtin_html(
            "https://builtin.com/jobs",
            "<html></html>",
            day(2026, 12, 30)
        )
        .unwrap()
        .postings
        .is_empty());
    }

    #[test]
    fn builtin_relative_dates() {
        let today = day(2026, 12, 30);
        for (label, expected) in [
            ("15 Hours Ago", Some((today, false))),
            ("An Hour Ago", Some((today, false))),
            ("Yesterday", Some((day(2026, 12, 29), false))),
            ("Reposted Yesterday", Some((day(2026, 12, 29), true))),
            ("2 Days Ago", Some((day(2026, 12, 28), false))),
            ("Reposted 19 Days Ago", Some((day(2026, 12, 11), true))),
            ("One Month Ago", Some((day(2026, 11, 30), false))),
            ("2 Weeks Ago", Some((day(2026, 12, 16), false))),
            ("Saved", None),
        ] {
            assert_eq!(builtin_age(label, today), expected, "{label}");
        }
    }

    #[tokio::test]
    async fn builtin_follows_pages_up_to_the_cap_and_stops_on_a_block() {
        let urls = RefCell::new(Vec::new());
        let (postings, result) = builtin_with(day(2026, 12, 30), async |url: &str| {
            urls.borrow_mut().push(url.to_string());
            // Every page links onward, so only the page cap stops the walk.
            reply(
                200,
                &BUILTIN_HTML.replace("11477234", &format!("{}", 1000 + urls.borrow().len())),
            )
        })
        .await;
        let urls = urls.into_inner();
        assert_eq!(urls.len(), BUILTIN_BOARDS.len() * BUILTIN_MAX_PAGES);
        assert_eq!(
            urls[0],
            "https://www.builtinchicago.org/jobs/dev-engineering/internship"
        );
        assert_eq!(
            urls[1],
            "https://www.builtinchicago.org/jobs/dev-engineering/internship?page=2"
        );
        assert_eq!(
            urls[3],
            "https://builtin.com/jobs/remote/dev-engineering/internship"
        );
        assert_eq!(result.status, SourceStatus::Ok);
        // The repeated second card is kept once.
        assert_eq!(postings.len(), 6 + 1);

        let calls = RefCell::new(0);
        let (postings, result) = builtin_with(day(2026, 12, 30), async |_: &str| {
            *calls.borrow_mut() += 1;
            if *calls.borrow() == 1 {
                reply(200, BUILTIN_HTML)
            } else {
                reply(429, "")
            }
        })
        .await;
        assert_eq!(*calls.borrow(), 2, "a block stops both boards");
        assert_eq!(postings.len(), 2);
        assert_eq!(result.status, SourceStatus::Partial);
        assert!(result.warnings[0].contains("HTTP 429"));
    }

    #[test]
    fn rate_limit_detection() {
        let r = |status: u16, body: &str| Reply {
            status,
            body: body.into(),
        };
        assert!(is_rate_limited(&r(429, "")));
        assert!(is_rate_limited(&r(402, "")));
        assert!(is_rate_limited(&r(400, "Daily quota exceeded")));
        assert!(!is_rate_limited(&r(
            200,
            "quota fine print in a job description"
        )));
        assert!(!is_rate_limited(&r(404, "not found")));
        assert_eq!(
            redact("https://jooble.org/api/abc123 failed", "abc123"),
            "https://jooble.org/api/<redacted> failed"
        );
    }

    /// Live smoke test of the keyless and free sources. Spends no TheirStack credits.
    /// `cargo test --lib live_regional_sources -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "hits Built In and, when USAJOBS_API_KEY/USAJOBS_EMAIL are set, USAJobs"]
    async fn live_regional_sources() {
        let dir = tempfile::tempdir().unwrap();
        let http = HttpClient::new(Default::default(), dir.path().into()).unwrap();
        let keys = RegionalApiKeys::from_env();
        let (b, br) = fetch_builtin(&http).await;
        eprintln!(
            "builtin: {:?} {} postings {:?}",
            br.status,
            b.len(),
            br.warnings
        );
        for p in b.iter().take(4) {
            eprintln!(
                "  {} | {} | {:?} | posted {:?} updated {:?} remote {:?}",
                p.title, p.company, p.locations, p.posted, p.updated, p.remote
            );
        }
        assert!(b
            .iter()
            .all(|p| !p.company.is_empty() && !p.locations.is_empty()));
        assert!(br.status != SourceStatus::Failed, "{:?}", br.error);
        assert!(!b.is_empty());
        if let Some((u, ur)) = fetch_usajobs(
            &http,
            keys.usajobs_api_key.as_deref(),
            keys.usajobs_email.as_deref(),
        )
        .await
        {
            eprintln!(
                "usajobs: {:?} {} postings {:?}",
                ur.status,
                u.len(),
                ur.warnings
            );
            for p in u.iter().take(4) {
                eprintln!(
                    "  {} | {} | {:?} | student {}",
                    p.title, p.company, p.locations, p.source_is_internship
                );
            }
            assert!(ur.status != SourceStatus::Failed, "{:?}", ur.error);
        }
    }
}
