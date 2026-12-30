//! Direct public ATS job-board APIs: Greenhouse, Lever, Ashby, Workday, SmartRecruiters, Rippling,
//! Gem and Oracle Cloud Recruiting (HCM Candidate Experience).
//!
//! Every posting's `source` is `ats:{company}`, matching its `SourceResult::source_name` so that
//! closed-role detection can tie a vanished posting back to the fetch that should have seen it.

use crate::http::HttpClient;
use crate::models::{RawPosting, SourceResult, SourceStatus};
use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, Days, NaiveDate, Utc};
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Every `ats` value [`fetch_company_ats`] understands.
pub const SUPPORTED_ATS: &[&str] = &[
    "greenhouse",
    "lever",
    "ashby",
    "workday",
    "smartrecruiters",
    "rippling",
    "gem",
    "oracle_hcm",
];

const WORKDAY_PAGE: usize = 20;
const SMARTRECRUITERS_PAGE: usize = 100;
/// Oracle's finder accepts up to 200, but 25 keeps each response small.
const ORACLE_PAGE: usize = 25;
/// Workday's `searchText` and Oracle's `keyword` searches for "intern" are fuzzy: they also
/// match "International", "Internal" and words in job descriptions, so one large employer can
/// return thousands of jobs (NVIDIA 1,008, JPMorgan 3,105). Both rank by relevance, with real
/// internships first. A ranked walk stops after this many pages and reports itself incomplete.
const RANKED_MAX_PAGES: usize = 20;
/// Three pages in a row (after the first) with no early-career titles mean the rest of the
/// ranking is relevance noise. Two is too few: NVIDIA lists a few interns after two quiet pages.
const RANKED_QUIET_PAGES_TO_STOP: usize = 3;

/// Waits before retrying a network error or HTTP 502/503/504.
const TRANSIENT_RETRY_DELAYS: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(3)];
/// Waits before retrying HTTP 429. Workday rate-limits per client IP across all tenants.
const RATE_LIMIT_RETRY_DELAYS: [Duration; 2] = [Duration::from_secs(5), Duration::from_secs(15)];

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

/// A location given either as a plain string or as an object with `name` / `label`.
fn place(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => non_empty(s.trim().to_string()),
        Value::Object(_) => ["name", "label", "location"]
            .iter()
            .find_map(|k| non_empty(text(v, k))),
        _ => None,
    }
}

fn push_unique(list: &mut Vec<String>, item: Option<String>) {
    if let Some(item) = item {
        if !list.contains(&item) {
            list.push(item);
        }
    }
}

fn iso_date(s: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(s.get(..10)?, "%Y-%m-%d").ok()
}

fn remote_from_locations(locations: &[String]) -> Option<bool> {
    locations
        .iter()
        .any(|l| l.to_ascii_lowercase().contains("remote"))
        .then_some(true)
}

fn is_intern_label(label: &str) -> bool {
    let l = label.to_ascii_lowercase();
    (l.contains("intern") && !l.contains("internal") && !l.contains("international"))
        || l.contains("co-op")
}

/// Internship, co-op, student and campus-program titles. Used only to find where Workday's and
/// Oracle's relevance-ranked keyword results stop containing early-career roles.
fn is_early_career_title(title: &str) -> bool {
    const WORDS: &[&str] = &[
        "intern",
        "interns",
        "internship",
        "internships",
        "co-op",
        "coop",
        "summer",
        "student",
        "students",
        "apprentice",
        "apprenticeship",
        "campus",
        "university",
        "graduate",
        "undergraduate",
    ];
    title
        .to_ascii_lowercase()
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .any(|word| WORDS.contains(&word))
}

fn base(company: &str, ats: &str, id: String, title: String, url: String) -> RawPosting {
    RawPosting {
        source: format!("ats:{company}"),
        source_id: non_empty(id),
        company: company.to_string(),
        title,
        url,
        ats: Some(ats.to_string()),
        active: true,
        is_visible: true,
        source_is_internship: false,
        ..Default::default()
    }
}

fn json_root(ats: &str, body: &str) -> Result<Value> {
    serde_json::from_str(body).with_context(|| format!("{ats}: response is not valid JSON"))
}

/// The job array, found either at the root or under one of `keys`.
fn job_array<'a>(ats: &str, root: &'a Value, keys: &[&str]) -> Result<&'a Vec<Value>> {
    root.as_array()
        .or_else(|| {
            keys.iter()
                .find_map(|k| root.get(k).and_then(Value::as_array))
        })
        .ok_or_else(|| {
            anyhow!(
                "SCHEMA WARNING [{ats}]: missing job array (`{}`)",
                keys.join("`/`")
            )
        })
}

/// Fail loudly when a non-empty response yields nothing usable.
fn require_some(ats: &str, total: usize, postings: Vec<RawPosting>) -> Result<Vec<RawPosting>> {
    if total > 0 && postings.is_empty() {
        return Err(anyhow!(
            "SCHEMA WARNING [{ats}]: {total} jobs returned but none had a title and URL"
        ));
    }
    Ok(postings)
}

pub fn parse_greenhouse_json(company: &str, _board: &str, body: &str) -> Result<Vec<RawPosting>> {
    let root = json_root("greenhouse", body)?;
    let jobs = root
        .get("jobs")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("SCHEMA WARNING [greenhouse]: missing `jobs` array"))?;
    let postings = jobs
        .iter()
        .filter_map(|j| {
            let title = non_empty(text(j, "title"))?;
            let url = non_empty(text(j, "absolute_url"))?;
            let mut p = base(company, "greenhouse", text(j, "id"), title, url);
            push_unique(&mut p.locations, j.get("location").and_then(place));
            p.remote = remote_from_locations(&p.locations);
            p.posted = iso_date(&text(j, "first_published"));
            p.updated = iso_date(&text(j, "updated_at"));
            Some(p)
        })
        .collect();
    require_some("greenhouse", jobs.len(), postings)
}

pub fn parse_lever_json(company: &str, _board: &str, body: &str) -> Result<Vec<RawPosting>> {
    let root = json_root("lever", body)?;
    let jobs = root
        .as_array()
        .ok_or_else(|| anyhow!("SCHEMA WARNING [lever]: expected a top-level array"))?;
    let postings = jobs
        .iter()
        .filter_map(|j| {
            let title = non_empty(text(j, "text"))?;
            let url = non_empty(text(j, "hostedUrl")).or_else(|| non_empty(text(j, "applyUrl")))?;
            let mut p = base(company, "lever", text(j, "id"), title, url);
            let cats = j.get("categories").cloned().unwrap_or_default();
            push_unique(&mut p.locations, non_empty(text(&cats, "location")));
            p.category = non_empty(text(&cats, "team"));
            p.source_is_internship = is_intern_label(&text(&cats, "commitment"));
            p.remote = match text(j, "workplaceType").to_ascii_lowercase().as_str() {
                "remote" => Some(true),
                "onsite" | "on-site" | "hybrid" => Some(false),
                _ => remote_from_locations(&p.locations),
            };
            p.posted = j
                .get("createdAt")
                .and_then(Value::as_i64)
                .and_then(DateTime::<Utc>::from_timestamp_millis)
                .map(|d| d.date_naive());
            Some(p)
        })
        .collect();
    require_some("lever", jobs.len(), postings)
}

pub fn parse_ashby_json(company: &str, _board: &str, body: &str) -> Result<Vec<RawPosting>> {
    let root = json_root("ashby", body)?;
    let jobs = root
        .get("jobs")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("SCHEMA WARNING [ashby]: missing `jobs` array"))?;
    let postings = jobs
        .iter()
        .filter_map(|j| {
            let title = non_empty(text(j, "title"))?;
            let url = non_empty(text(j, "jobUrl")).or_else(|| non_empty(text(j, "applyUrl")))?;
            let mut p = base(company, "ashby", text(j, "id"), title, url);
            push_unique(&mut p.locations, j.get("location").and_then(place));
            for extra in j
                .get("secondaryLocations")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                push_unique(&mut p.locations, place(extra));
            }
            p.remote = j
                .get("isRemote")
                .and_then(Value::as_bool)
                .or_else(|| remote_from_locations(&p.locations));
            p.source_is_internship = is_intern_label(&text(j, "employmentType"));
            p.posted = iso_date(&text(j, "publishedAt"));
            p.active = j.get("isListed").and_then(Value::as_bool).unwrap_or(true);
            Some(p)
        })
        .collect();
    require_some("ashby", jobs.len(), postings)
}

#[derive(Debug, PartialEq, Eq)]
struct WorkdayBoard {
    host: String,
    tenant: String,
    site: String,
}

impl WorkdayBoard {
    fn api_url(&self) -> String {
        format!(
            "https://{}/wday/cxs/{}/{}/jobs",
            self.host, self.tenant, self.site
        )
    }
}

/// Accepts tenant hosts with or without a wdN region, or the full `/wday/cxs/{tenant}/{site}/jobs` URL.
fn parse_workday_board(board: &str) -> Option<WorkdayBoard> {
    let trimmed = board.trim();
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    let path = without_scheme.split(['?', '#']).next()?;
    let mut parts = path.split('/').filter(|s| !s.is_empty());
    let host = parts.next()?.to_ascii_lowercase();
    if !host.ends_with(".myworkdayjobs.com") {
        return None;
    }
    let rest: Vec<&str> = parts.collect();
    let (tenant, site) = match rest.as_slice() {
        ["wday", "cxs", tenant, site, ..] => (tenant.to_string(), site.to_string()),
        [site] => (host.split('.').next()?.to_string(), site.to_string()),
        [.., site] => (host.split('.').next()?.to_string(), site.to_string()),
        [] => return None,
    };
    Some(WorkdayBoard { host, tenant, site })
}

/// "Posted Today" / "Posted Yesterday" / "Posted 5 Days Ago". "30+ Days Ago" has no known date.
fn workday_posted(label: &str, today: NaiveDate) -> Option<NaiveDate> {
    let l = label.to_ascii_lowercase();
    if l.contains("today") {
        return Some(today);
    }
    if l.contains("yesterday") {
        return today.pred_opt();
    }
    if l.contains('+') {
        return None;
    }
    let days: u64 = l.split_whitespace().find_map(|w| w.parse().ok())?;
    today.checked_sub_days(Days::new(days))
}

struct JobPage {
    rows: Vec<RawPosting>,
    count: usize,
    total: Option<usize>,
}

pub fn parse_workday_json(company: &str, board: &str, body: &str) -> Result<Vec<RawPosting>> {
    Ok(workday_page(company, board, body)?.rows)
}

fn workday_page(company: &str, board: &str, body: &str) -> Result<JobPage> {
    let wd = parse_workday_board(board)
        .ok_or_else(|| anyhow!("workday: unrecognized board `{board}`"))?;
    let root = json_root("workday", body)?;
    let jobs = root
        .get("jobPostings")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("SCHEMA WARNING [workday]: missing `jobPostings` array"))?;
    let today = chrono::Local::now().date_naive();
    let postings = jobs
        .iter()
        .filter_map(|j| {
            let title = non_empty(text(j, "title"))?;
            let external = non_empty(text(j, "externalPath"))?;
            let url = format!(
                "https://{}/{}/{}",
                wd.host,
                wd.site,
                external.trim_start_matches('/')
            );
            let mut p = base(company, "workday", external, title, url);
            push_unique(&mut p.locations, non_empty(text(j, "locationsText")));
            p.remote = remote_from_locations(&p.locations);
            p.posted = workday_posted(&text(j, "postedOn"), today);
            Some(p)
        })
        .collect();
    Ok(JobPage {
        rows: require_some("workday", jobs.len(), postings)?,
        count: jobs.len(),
        total: root["total"].as_u64().map(|n| n as usize),
    })
}

pub fn parse_smartrecruiters_json(
    company: &str,
    board: &str,
    body: &str,
) -> Result<Vec<RawPosting>> {
    Ok(smartrecruiters_page(company, board, body)?.rows)
}

fn smartrecruiters_page(company: &str, board: &str, body: &str) -> Result<JobPage> {
    let root = json_root("smartrecruiters", body)?;
    let jobs = root
        .get("content")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("SCHEMA WARNING [smartrecruiters]: missing `content` array"))?;
    let postings = jobs
        .iter()
        .filter_map(|j| {
            let id = non_empty(text(j, "id"))?;
            let title = non_empty(text(j, "name"))?;
            let url = format!("https://jobs.smartrecruiters.com/{board}/{id}");
            let mut p = base(company, "smartrecruiters", id, title, url);
            let loc = j.get("location").cloned().unwrap_or_default();
            let joined = ["city", "region", "country"]
                .iter()
                .filter_map(|k| non_empty(text(&loc, k)))
                .collect::<Vec<_>>()
                .join(", ");
            push_unique(&mut p.locations, non_empty(joined));
            p.remote = loc.get("remote").and_then(Value::as_bool);
            p.posted = iso_date(&text(j, "releasedDate"));
            Some(p)
        })
        .collect();
    Ok(JobPage {
        rows: require_some("smartrecruiters", jobs.len(), postings)?,
        count: jobs.len(),
        total: root["totalFound"].as_u64().map(|n| n as usize),
    })
}

pub fn parse_rippling_json(company: &str, board: &str, body: &str) -> Result<Vec<RawPosting>> {
    let root = json_root("rippling", body)?;
    let jobs = job_array("rippling", &root, &["items", "jobs"])?;
    // Rippling repeats a job once per work location; merge those rows.
    let mut postings: Vec<RawPosting> = Vec::new();
    let mut by_id: HashMap<String, usize> = HashMap::new();
    for j in jobs {
        let id = non_empty(text(j, "uuid")).unwrap_or_else(|| text(j, "id"));
        let Some(title) = non_empty(text(j, "name")).or_else(|| non_empty(text(j, "title"))) else {
            continue;
        };
        let location = j
            .get("workLocation")
            .and_then(place)
            .or_else(|| j.get("location").and_then(place));
        if let Some(&i) = by_id.get(&id) {
            push_unique(&mut postings[i].locations, location);
            continue;
        }
        let url = match non_empty(text(j, "url")) {
            Some(u) => u,
            None if !id.is_empty() => format!("https://ats.rippling.com/{board}/jobs/{id}"),
            None => continue,
        };
        let mut p = base(company, "rippling", id.clone(), title, url);
        push_unique(&mut p.locations, location);
        if !id.is_empty() {
            by_id.insert(id, postings.len());
        }
        postings.push(p);
    }
    for p in &mut postings {
        p.remote = remote_from_locations(&p.locations);
    }
    require_some("rippling", jobs.len(), postings)
}

pub fn parse_gem_json(company: &str, board: &str, body: &str) -> Result<Vec<RawPosting>> {
    let root = json_root("gem", body)?;
    let jobs = job_array("gem", &root, &["job_posts"])?;
    let postings = jobs
        .iter()
        .filter_map(|j| {
            let id = text(j, "id");
            let title = non_empty(text(j, "title"))?;
            let url = non_empty(text(j, "absolute_url"))
                .or_else(|| non_empty(text(j, "url")))
                .or_else(|| {
                    (!id.is_empty()).then(|| format!("https://jobs.gem.com/{board}/{id}"))
                })?;
            let mut p = base(company, "gem", id, title, url);
            push_unique(&mut p.locations, j.get("location").and_then(place));
            for extra in j
                .get("locations")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                push_unique(&mut p.locations, place(extra));
            }
            p.remote = match text(j, "location_type").as_str() {
                "remote" => Some(true),
                "hybrid" | "in_office" | "on_site" => Some(false),
                _ => remote_from_locations(&p.locations),
            };
            p.source_is_internship = is_intern_label(&text(j, "employment_type"));
            p.posted = iso_date(&text(j, "first_published_at"))
                .or_else(|| iso_date(&text(j, "created_at")));
            p.updated = iso_date(&text(j, "updated_at"));
            Some(p)
        })
        .collect();
    require_some("gem", jobs.len(), postings)
}

/// An Oracle Cloud Recruiting (Candidate Experience) site: the API host and its site number.
#[derive(Debug, PartialEq, Eq)]
struct OracleBoard {
    host: String,
    site: String,
}

impl OracleBoard {
    fn api_url(&self, offset: usize) -> String {
        format!(
            "https://{}/hcmRestApi/resources/latest/recruitingCEJobRequisitions?onlyData=true\
             &expand=requisitionList.secondaryLocations\
             &finder=findReqs;siteNumber={},limit={ORACLE_PAGE},offset={offset},keyword=intern",
            self.host, self.site
        )
    }

    fn job_url(&self, id: &str) -> String {
        format!(
            "https://{}/hcmUI/CandidateExperience/en/sites/{}/job/{id}",
            self.host, self.site
        )
    }
}

/// Accepts `<host>/<siteNumber>` (`ekgn.fa.us2.oraclecloud.com/CX_1`) or any Candidate Experience
/// URL with a `/sites/<siteNumber>` segment, including employer domains that front Oracle
/// (`https://careers.example.com/en/sites/CX_1/job/42`).
fn parse_oracle_hcm_board(board: &str) -> Option<OracleBoard> {
    let trimmed = board.trim();
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    let path = without_scheme.split(['?', '#']).next()?;
    let mut parts = path.split('/').filter(|s| !s.is_empty());
    let host = parts.next()?.to_ascii_lowercase();
    if !host.contains('.') || host.contains(char::is_whitespace) {
        return None;
    }
    let rest: Vec<&str> = parts.collect();
    let site = match rest.iter().position(|s| s.eq_ignore_ascii_case("sites")) {
        Some(i) => *rest.get(i + 1)?,
        None if rest.len() == 1 => rest[0],
        None => return None,
    };
    let valid = !site.is_empty()
        && site
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    valid.then(|| OracleBoard {
        host,
        site: site.to_string(),
    })
}

pub fn parse_oracle_hcm_json(company: &str, board: &str, body: &str) -> Result<Vec<RawPosting>> {
    Ok(oracle_page(company, board, body)?.rows)
}

fn oracle_page(company: &str, board: &str, body: &str) -> Result<JobPage> {
    let site = parse_oracle_hcm_board(board)
        .ok_or_else(|| anyhow!("oracle_hcm: unrecognized board `{board}`"))?;
    let root = json_root("oracle_hcm", body)?;
    let search = root
        .get("items")
        .and_then(Value::as_array)
        .and_then(|items| items.first())
        .ok_or_else(|| anyhow!("SCHEMA WARNING [oracle_hcm]: missing `items[0]` search result"))?;
    let jobs = search
        .get("requisitionList")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            anyhow!("SCHEMA WARNING [oracle_hcm]: missing `items[0].requisitionList` array")
        })?;
    let postings = jobs
        .iter()
        .filter_map(|j| {
            let id = non_empty(text(j, "Id"))?;
            let title = non_empty(text(j, "Title"))?;
            let url = site.job_url(&id);
            let mut p = base(company, "oracle_hcm", id, title, url);
            push_unique(&mut p.locations, non_empty(text(j, "PrimaryLocation")));
            for extra in j
                .get("secondaryLocations")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                push_unique(
                    &mut p.locations,
                    non_empty(text(extra, "Name")).or_else(|| place(extra)),
                );
            }
            let workplace = format!("{} {}", text(j, "WorkplaceType"), text(j, "WorkplaceTypeCode"))
                .to_ascii_lowercase();
            p.remote = if workplace.contains("remote") {
                Some(true)
            } else if ["on-site", "on_site", "onsite", "hybrid"]
                .iter()
                .any(|w| workplace.contains(w))
            {
                Some(false)
            } else {
                remote_from_locations(&p.locations)
            };
            p.posted = iso_date(&text(j, "PostedDate"));
            Some(p)
        })
        .collect();
    Ok(JobPage {
        rows: require_some("oracle_hcm", jobs.len(), postings)?,
        count: jobs.len(),
        total: search["TotalJobsCount"].as_u64().map(|n| n as usize),
    })
}

struct AtsError {
    http_status: Option<u16>,
    message: String,
    /// Network failures and gateway errors are retried. Configuration errors, which also have
    /// no HTTP status, are not.
    retryable: bool,
}

impl AtsError {
    fn new(http_status: Option<u16>, message: impl std::fmt::Display) -> Self {
        Self {
            http_status,
            message: format!("{message:#}"),
            retryable: matches!(http_status, Some(502..=504)),
        }
    }

    fn network(e: impl std::fmt::Display) -> Self {
        Self {
            retryable: true,
            ..Self::new(None, e)
        }
    }
}

struct AtsFetch {
    postings: Vec<RawPosting>,
    /// Non-empty when the result set is known to be incomplete.
    warnings: Vec<String>,
}

/// Network errors, HTTP 429 and gateway errors are worth retrying; anything else is final.
fn retry_delay(e: &AtsError, attempt: usize) -> Option<Duration> {
    match e.http_status {
        Some(429) => RATE_LIMIT_RETRY_DELAYS.get(attempt).copied(),
        None | Some(502..=504) if e.retryable => TRANSIENT_RETRY_DELAYS.get(attempt).copied(),
        _ => None,
    }
}

/// Run `request`, retrying transient failures and rate limits with backoff.
async fn with_retries<T>(
    mut request: impl AsyncFnMut() -> Result<T, AtsError>,
) -> Result<T, AtsError> {
    let mut attempt = 0;
    loop {
        match request().await {
            Err(e) => match retry_delay(&e, attempt) {
                Some(delay) => {
                    tokio::time::sleep(delay).await;
                    attempt += 1;
                }
                None => return Err(e),
            },
            ok => return ok,
        }
    }
}

fn http_error(status: u16, url: &str) -> AtsError {
    let reason = match status {
        429 => " (rate limited)",
        404 => " (board not found)",
        _ => "",
    };
    AtsError::new(Some(status), format!("HTTP {status}{reason} from {url}"))
}

async fn get_body(http: &HttpClient, url: &str) -> Result<String, AtsError> {
    with_retries(async || {
        let resp = http
            .get_cached(url)
            .await
            .map_err(AtsError::network)?;
        if !(200..300).contains(&resp.status) {
            return Err(http_error(resp.status, url));
        }
        Ok(resp.body)
    })
    .await
}

fn complete(parsed: Result<Vec<RawPosting>>) -> Result<AtsFetch, AtsError> {
    parsed
        .map(|postings| AtsFetch {
            postings,
            warnings: Vec::new(),
        })
        .map_err(|e| AtsError::new(Some(200), e))
}

/// Boards whose search API is paginated by offset.
enum PagedBoard {
    Workday { url: String },
    SmartRecruiters,
    Oracle(OracleBoard),
}

impl PagedBoard {
    fn new(ats: &str, board: &str) -> Result<Self, AtsError> {
        let unrecognized = || AtsError::new(None, format!("{ats}: unrecognized board `{board}`"));
        Ok(match ats {
            "workday" => PagedBoard::Workday {
                url: parse_workday_board(board).ok_or_else(unrecognized)?.api_url(),
            },
            "oracle_hcm" => PagedBoard::Oracle(parse_oracle_hcm_board(board).ok_or_else(unrecognized)?),
            _ => PagedBoard::SmartRecruiters,
        })
    }

    fn page_size(&self) -> usize {
        match self {
            PagedBoard::Workday { .. } => WORKDAY_PAGE,
            PagedBoard::SmartRecruiters => SMARTRECRUITERS_PAGE,
            PagedBoard::Oracle(_) => ORACLE_PAGE,
        }
    }

    async fn page(
        &self,
        http: &HttpClient,
        company: &str,
        board: &str,
        offset: usize,
    ) -> Result<JobPage, AtsError> {
        let page = match self {
            PagedBoard::Workday { url } => {
                let body = with_retries(async || {
                    let mut headers = HeaderMap::new();
                    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
                    let query = json!({"appliedFacets": {}, "limit": WORKDAY_PAGE, "offset": offset, "searchText": "intern"});
                    let r = http
                        .post_json_with_headers(url, &query, headers)
                        .await
                        .map_err(AtsError::network)?;
                    if !(200..300).contains(&r.status) {
                        return Err(http_error(r.status, url));
                    }
                    Ok(r.body)
                })
                .await?;
                workday_page(company, board, &body)
            }
            PagedBoard::SmartRecruiters => {
                let url = format!("https://api.smartrecruiters.com/v1/companies/{board}/postings?q=intern&limit={SMARTRECRUITERS_PAGE}&offset={offset}");
                smartrecruiters_page(company, board, &get_body(http, &url).await?)
            }
            PagedBoard::Oracle(site) => {
                oracle_page(company, board, &get_body(http, &site.api_url(offset)).await?)
            }
        };
        page.map_err(|e| AtsError::new(Some(200), e))
    }
}

#[derive(Debug, PartialEq, Eq)]
enum TailVerdict {
    Continue,
    /// Enough quiet pages in a row: the rest of the ranking holds no early-career roles.
    Exhausted,
    /// Still finding early-career titles at the page cap: the scan is incomplete.
    Capped,
}

/// Decides when to stop walking relevance-ranked `intern` search results (Workday, Oracle).
#[derive(Default)]
struct RelevanceTail {
    pages: usize,
    quiet: usize,
}

impl RelevanceTail {
    /// Record one page that the pager says is not the last, and whether it had any
    /// early-career titles. The first page never counts as quiet.
    fn after_page(&mut self, early_career: bool) -> TailVerdict {
        self.pages += 1;
        self.quiet = if early_career || self.pages == 1 {
            0
        } else {
            self.quiet + 1
        };
        if self.quiet >= RANKED_QUIET_PAGES_TO_STOP {
            TailVerdict::Exhausted
        } else if self.pages >= RANKED_MAX_PAGES {
            TailVerdict::Capped
        } else {
            TailVerdict::Continue
        }
    }
}

async fn fetch_paged_ats(
    http: &HttpClient,
    ats: &str,
    company: &str,
    board: &str,
) -> Result<AtsFetch, AtsError> {
    let paged = PagedBoard::new(ats, board)?;
    // SmartRecruiters' `q=intern` results are not ranked, so only the end of the list stops it.
    let ranked = matches!(paged, PagedBoard::Workday { .. } | PagedBoard::Oracle(_));
    let mut pages = super::pages::Pages::default();
    let mut recovered = 0;
    let mut tail = RelevanceTail::default();
    loop {
        let offset = pages.offset;
        match paged.page(http, company, board, offset).await {
            Ok(mut page) => {
                if pages.has_overlap(&page.rows, page.count) {
                    let shift = paged.page_size() / 2;
                    if let Ok(extra) = paged.page(http, company, board, offset.saturating_sub(shift)).await {
                        recovered += pages.recover_boundary(&mut page.rows, extra.rows);
                    }
                }
                let early_career = page.rows.iter().any(|r| is_early_career_title(&r.title));
                if !pages.push(page.rows, page.count, page.total) {
                    break;
                }
                if ranked {
                    match tail.after_page(early_career) {
                        TailVerdict::Continue => {}
                        // The remaining keyword matches are relevance noise, not internships.
                        TailVerdict::Exhausted => break,
                        TailVerdict::Capped => {
                            pages.interrupted(format!(
                                "stopped at the {RANKED_MAX_PAGES}-page cap; the fuzzy `intern` search still ranked early-career titles this deep"
                            ));
                            break;
                        }
                    }
                }
            }
            Err(e) if offset == 0 => return Err(e),
            Err(e) => {
                pages.interrupted(e.message);
                break;
            }
        }
    }
    if recovered > 0 {
        eprintln!("ATS {company}: recovered {recovered} distinct results at page boundaries");
    }
    Ok(AtsFetch {
        postings: pages.rows,
        warnings: pages.warnings,
    })
}

async fn fetch_board(
    http: &HttpClient,
    ats: &str,
    company: &str,
    board: &str,
) -> Result<AtsFetch, AtsError> {
    match ats {
        "greenhouse" => {
            let url = format!("https://boards-api.greenhouse.io/v1/boards/{board}/jobs");
            complete(parse_greenhouse_json(
                company,
                board,
                &get_body(http, &url).await?,
            ))
        }
        "lever" => {
            let url = format!("https://api.lever.co/v0/postings/{board}?mode=json");
            let body = match get_body(http, &url).await {
                Err(e) if e.http_status == Some(404) => {
                    // EU-hosted accounts live on a separate API host.
                    let eu = format!("https://api.eu.lever.co/v0/postings/{board}?mode=json");
                    get_body(http, &eu).await.map_err(|_| e)?
                }
                other => other?,
            };
            complete(parse_lever_json(company, board, &body))
        }
        "ashby" => {
            let url = format!("https://api.ashbyhq.com/posting-api/job-board/{board}");
            complete(parse_ashby_json(
                company,
                board,
                &get_body(http, &url).await?,
            ))
        }
        "workday" | "smartrecruiters" | "oracle_hcm" => {
            fetch_paged_ats(http, ats, company, board).await
        }
        "rippling" => {
            let url = format!("https://api.rippling.com/platform/api/ats/v1/board/{board}/jobs");
            complete(parse_rippling_json(
                company,
                board,
                &get_body(http, &url).await?,
            ))
        }
        "gem" => {
            let url = format!("https://api.gem.com/job_board/v0/{board}/job_posts");
            complete(parse_gem_json(company, board, &get_body(http, &url).await?))
        }
        other => Err(AtsError::new(None, format!("unsupported ATS `{other}`"))),
    }
}

pub async fn fetch_company_ats(
    http: &HttpClient,
    company: &str, ats: &str, board: &str,
) -> (Vec<RawPosting>, SourceResult) {
    let start = Instant::now();
    let name = format!("ats:{company}");
    let outcome = fetch_board(http, &ats.trim().to_ascii_lowercase(), company, board.trim()).await;
    let ms = start.elapsed().as_millis() as u64;
    match outcome {
        Ok(fetch) => {
            let n = fetch.postings.len();
            let mut result = SourceResult::ok(name, Some(200), n, n, ms);
            if !fetch.warnings.is_empty() {
                result.status = SourceStatus::Partial;
                result.warnings = fetch
                    .warnings
                    .into_iter()
                    .map(|w| format!("[{}] {w}", result.source_name))
                    .collect();
            }
            (fetch.postings, result)
        }
        Err(e) => (
            Vec::new(),
            SourceResult::failed(name, e.http_status, ms, e.message),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    #[test]
    fn greenhouse() {
        let body = r#"{"jobs":[{"id":42,"title":"SWE Intern","location":{"name":"Remote - US"},
            "absolute_url":"https://boards.greenhouse.io/acme/jobs/42","updated_at":"2026-12-01T10:00:00-05:00"}]}"#;
        let p = parse_greenhouse_json("Acme", "acme", body).unwrap();
        assert_eq!(p[0].source, "ats:Acme");
        assert_eq!(p[0].source_id.as_deref(), Some("42"));
        assert_eq!(p[0].ats.as_deref(), Some("greenhouse"));
        assert_eq!(p[0].remote, Some(true));
        assert_eq!(p[0].updated, Some(day(2026, 12, 1)));
        assert!(p[0].active && p[0].is_visible);
    }

    #[test]
    fn lever() {
        let body = r#"[{"id":"x","text":"Backend Intern","categories":{"location":"NYC","commitment":"Intern","team":"Eng"},
            "hostedUrl":"https://jobs.lever.co/acme/x","createdAt":1796860800000,"workplaceType":"hybrid"}]"#;
        let p = parse_lever_json("Acme", "acme", body).unwrap();
        assert_eq!(p[0].locations, vec!["NYC"]);
        assert_eq!(p[0].posted, Some(day(2026, 12, 10)));
        assert_eq!(p[0].remote, Some(false));
        assert!(p[0].source_is_internship);
    }

    #[test]
    fn ashby() {
        let body = r#"{"jobs":[{"id":"a","title":"FDE Intern","location":"San Francisco",
            "secondaryLocations":[{"location":"New York"}],"isRemote":false,
            "jobUrl":"https://jobs.ashbyhq.com/acme/a","publishedAt":"2026-11-30T00:00:00.000+00:00"}]}"#;
        let p = parse_ashby_json("Acme", "acme", body).unwrap();
        assert_eq!(p[0].locations, vec!["San Francisco", "New York"]);
        assert_eq!(p[0].remote, Some(false));
        assert_eq!(p[0].posted, Some(day(2026, 11, 30)));
    }

    #[test]
    fn workday_board_forms() {
        let expected = WorkdayBoard {
            host: "nvidia.wd5.myworkdayjobs.com".into(),
            tenant: "nvidia".into(),
            site: "External".into(),
        };
        for input in [
            "nvidia.wd5.myworkdayjobs.com/External",
            "https://nvidia.wd5.myworkdayjobs.com/en-US/External",
            "https://nvidia.wd5.myworkdayjobs.com/wday/cxs/nvidia/External/jobs",
        ] {
            assert_eq!(
                parse_workday_board(input).as_ref(),
                Some(&expected),
                "{input}"
            );
        }
        assert!(parse_workday_board("nvidia.wd5.myworkdayjobs.com").is_none());
        assert!(parse_workday_board("example.com/External").is_none());
    }

    #[test]
    fn workday() {
        let body = r#"{"total":1,"jobPostings":[{"title":"Software Intern","externalPath":"/job/Austin/Software-Intern_R1",
            "locationsText":"Austin, TX","postedOn":"Posted Today"}]}"#;
        let p =
            parse_workday_json("Nvidia", "nvidia.wd5.myworkdayjobs.com/External", body).unwrap();
        assert_eq!(
            p[0].url,
            "https://nvidia.wd5.myworkdayjobs.com/External/job/Austin/Software-Intern_R1"
        );
        assert_eq!(p[0].posted, Some(chrono::Local::now().date_naive()));
    }

    #[test]
    fn workday_relative_dates() {
        let today = day(2026, 12, 10);
        assert_eq!(
            workday_posted("Posted Yesterday", today),
            Some(day(2026, 12, 9))
        );
        assert_eq!(
            workday_posted("Posted 5 Days Ago", today),
            Some(day(2026, 12, 5))
        );
        assert_eq!(workday_posted("Posted 30+ Days Ago", today), None);
    }

    #[test]
    fn smartrecruiters() {
        let body = r#"{"totalFound":1,"content":[{"id":"744","name":"Intern","releasedDate":"2026-12-02T00:00:00.000Z",
            "location":{"city":"Chicago","region":"IL","country":"us","remote":false},"ref":"https://api.test"}]}"#;
        let p = parse_smartrecruiters_json("Acme", "Acme1", body).unwrap();
        assert_eq!(p[0].url, "https://jobs.smartrecruiters.com/Acme1/744");
        assert_eq!(p[0].locations, vec!["Chicago, IL, us"]);
        assert_eq!(p[0].remote, Some(false));
    }

    #[test]
    fn rippling_merges_per_location_rows_and_accepts_wrappers() {
        let body = r#"[{"uuid":"u1","name":"SWE Intern","url":"https://ats.rippling.com/a/jobs/u1","workLocation":{"label":"New York, NY"}},
            {"uuid":"u1","name":"SWE Intern","url":"https://ats.rippling.com/a/jobs/u1","workLocation":{"label":"Remote (US)"}}]"#;
        let p = parse_rippling_json("A", "a", body).unwrap();
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].locations, vec!["New York, NY", "Remote (US)"]);
        assert_eq!(p[0].remote, Some(true));

        let wrapped = r#"{"items":[{"id":"2","title":"Intern","location":"Austin"}]}"#;
        let p = parse_rippling_json("A", "a", wrapped).unwrap();
        assert_eq!(p[0].url, "https://ats.rippling.com/a/jobs/2");
    }

    #[test]
    fn gem_array_and_wrapper() {
        let body = r#"[{"id":"g1","title":"Intern","location":{"name":"San Francisco"},"location_type":"hybrid",
            "absolute_url":"https://jobs.gem.com/a/g1","created_at":"2026-03-02T22:19:39.236Z",
            "first_published_at":"2026-03-05T00:36:12.573Z","updated_at":"2026-03-30T22:20:48.131Z"}]"#;
        let p = parse_gem_json("A", "a", body).unwrap();
        assert_eq!(p[0].posted, Some(day(2026, 3, 5)));
        assert_eq!(p[0].updated, Some(day(2026, 3, 30)));

        let wrapped = r#"{"job_posts":[{"id":"g2","title":"Intern","locations":["Remote"],"url":"https://x.test/g2"}]}"#;
        assert_eq!(
            parse_gem_json("A", "a", wrapped).unwrap()[0].remote,
            Some(true)
        );
    }

    #[test]
    fn oracle_hcm_board_forms() {
        let expected = OracleBoard {
            host: "ekgn.fa.us2.oraclecloud.com".into(),
            site: "CX_1".into(),
        };
        for input in [
            "ekgn.fa.us2.oraclecloud.com/CX_1",
            " https://ekgn.fa.us2.oraclecloud.com/CX_1 ",
            "https://ekgn.fa.us2.oraclecloud.com/hcmUI/CandidateExperience/en/sites/CX_1",
            "https://EKGN.fa.us2.oraclecloud.com/hcmUI/CandidateExperience/en/sites/CX_1/job/210816694?utm=x",
            "https://ekgn.fa.us2.oraclecloud.com/hcmUI/CandidateExperience/en/sites/CX_1/requisitions#top",
        ] {
            assert_eq!(
                parse_oracle_hcm_board(input).as_ref(),
                Some(&expected),
                "{input}"
            );
        }
        // Employer domains that front Oracle Candidate Experience.
        assert_eq!(
            parse_oracle_hcm_board("https://careers.example.com/en/sites/CX_1001/job/7"),
            Some(OracleBoard {
                host: "careers.example.com".into(),
                site: "CX_1001".into()
            })
        );
        assert_eq!(
            parse_oracle_hcm_board("jpmc.fa.oraclecloud.com/CX_1001")
                .unwrap()
                .api_url(50),
            "https://jpmc.fa.oraclecloud.com/hcmRestApi/resources/latest/recruitingCEJobRequisitions\
             ?onlyData=true&expand=requisitionList.secondaryLocations\
             &finder=findReqs;siteNumber=CX_1001,limit=25,offset=50,keyword=intern"
        );
        for bad in [
            "",
            "ekgn.fa.us2.oraclecloud.com",
            "ekgn/CX_1",
            "https://ekgn.fa.us2.oraclecloud.com/hcmUI/CandidateExperience/en/sites/",
            "https://ekgn.fa.us2.oraclecloud.com/hcmUI/CandidateExperience/en",
            "ekgn.fa.us2.oraclecloud.com/CX 1",
        ] {
            assert!(parse_oracle_hcm_board(bad).is_none(), "{bad}");
        }
    }

    const ORACLE_BODY: &str = r#"{"items":[{"SearchId":1,"Keyword":"intern","TotalJobsCount":2,"SiteNumber":"CX_1",
        "requisitionList":[
          {"Id":"210816694","Title":"2027 Software Engineer Program - Summer Internship","PostedDate":"2026-12-28",
           "PrimaryLocation":"Chicago, IL, United States","WorkplaceType":"","WorkplaceTypeCode":"ORA_ON_SITE",
           "secondaryLocations":[{"RequisitionLocationId":1,"Name":"St. Louis, MO, United States"},
                                 {"RequisitionLocationId":2,"Name":"Chicago, IL, United States"}]},
          {"Id":"210816695","Title":"Data Engineering Intern","PostedDate":"2026-12-01","PrimaryLocation":"United States",
           "WorkplaceType":"Remote","WorkplaceTypeCode":"ORA_REMOTE","secondaryLocations":[]},
          {"Id":"","Title":"No id, skipped"}
        ]}],"count":1,"hasMore":false,"limit":25,"offset":0}"#;

    #[test]
    fn oracle_hcm_json() {
        let board = "https://ekgn.fa.us2.oraclecloud.com/hcmUI/CandidateExperience/en/sites/CX_1";
        let page = oracle_page("Acme Bank", board, ORACLE_BODY).unwrap();
        assert_eq!((page.count, page.total, page.rows.len()), (3, Some(2), 2));
        let p = &page.rows;
        assert_eq!(p[0].source, "ats:Acme Bank");
        assert_eq!(p[0].ats.as_deref(), Some("oracle_hcm"));
        assert_eq!(p[0].source_id.as_deref(), Some("210816694"));
        assert_eq!(
            p[0].url,
            "https://ekgn.fa.us2.oraclecloud.com/hcmUI/CandidateExperience/en/sites/CX_1/job/210816694"
        );
        assert_eq!(
            p[0].locations,
            vec!["Chicago, IL, United States", "St. Louis, MO, United States"]
        );
        assert_eq!(p[0].remote, Some(false));
        assert_eq!(p[0].posted, Some(day(2026, 12, 28)));
        assert!(p[0].active && p[0].is_visible);
        assert_eq!(p[1].remote, Some(true));
        assert_eq!(p[1].locations, vec!["United States"]);
        assert_eq!(
            parse_oracle_hcm_json("Acme Bank", board, ORACLE_BODY).unwrap().len(),
            2
        );
    }

    #[test]
    fn oracle_hcm_schema_drift_and_bad_board() {
        let board = "ekgn.fa.us2.oraclecloud.com/CX_1";
        for body in [r#"{"items":[]}"#, r#"{"items":[{"TotalJobsCount":3}]}"#] {
            let err = parse_oracle_hcm_json("A", board, body).unwrap_err();
            assert!(err.to_string().contains("SCHEMA WARNING"), "{err}");
        }
        let renamed = r#"{"items":[{"TotalJobsCount":1,"requisitionList":[{"JobId":"1","JobTitle":"x"}]}]}"#;
        assert!(parse_oracle_hcm_json("A", board, renamed).is_err());
        let empty = r#"{"items":[{"TotalJobsCount":0,"requisitionList":[]}]}"#;
        assert!(parse_oracle_hcm_json("A", board, empty).unwrap().is_empty());
        assert!(parse_oracle_hcm_json("A", "not-a-board", ORACLE_BODY).is_err());
        assert!(PagedBoard::new("oracle_hcm", "nope").is_err());
        assert!(PagedBoard::new("oracle_hcm", board).is_ok());
    }

    #[test]
    fn ranked_search_tail_stops_on_quiet_pages_or_cap() {
        // Boeing on Workday: three internships on page one, then relevance noise.
        let mut tail = RelevanceTail::default();
        for early in [true, false, false] {
            assert_eq!(tail.after_page(early), TailVerdict::Continue);
        }
        assert_eq!(tail.after_page(false), TailVerdict::Exhausted);

        // NVIDIA: nine pages of interns, two quiet pages, then a few more before the noise.
        let mut tail = RelevanceTail::default();
        let nvidia = [true, true, true, true, true, true, true, true, true, false, false, true, false, false];
        for (n, early) in nvidia.into_iter().enumerate() {
            assert_eq!(tail.after_page(early), TailVerdict::Continue, "page {}", n + 1);
        }
        assert_eq!(tail.after_page(false), TailVerdict::Exhausted);

        // A quiet first page never counts.
        let mut tail = RelevanceTail::default();
        for _ in 0..RANKED_QUIET_PAGES_TO_STOP {
            assert_eq!(tail.after_page(false), TailVerdict::Continue);
        }
        assert_eq!(tail.after_page(false), TailVerdict::Exhausted);

        // JPMorgan on Oracle: summer programs scattered through thousands of fuzzy matches.
        let mut tail = RelevanceTail::default();
        for n in 1..RANKED_MAX_PAGES {
            assert_eq!(tail.after_page(n % 2 == 1), TailVerdict::Continue, "page {n}");
        }
        assert_eq!(tail.after_page(true), TailVerdict::Capped);
    }

    #[test]
    fn early_career_titles() {
        for t in [
            "2027 Software Engineer Program - Summer Internship",
            "Software Engineer Intern",
            "Co-op, Embedded Systems",
            "Student Trainee (IT)",
            "Campus Hire - Technology Analyst",
        ] {
            assert!(is_early_career_title(t), "{t}");
        }
        for t in [
            "Lead Software Engineer - International Private Banking",
            "Internal Audit Manager",
            "Senior Analyst",
        ] {
            assert!(!is_early_career_title(t), "{t}");
        }
    }

    #[test]
    fn only_transient_failures_and_rate_limits_are_retried() {
        let rate_limited = AtsError::new(Some(429), "HTTP 429");
        assert_eq!(retry_delay(&rate_limited, 0), Some(RATE_LIMIT_RETRY_DELAYS[0]));
        assert_eq!(retry_delay(&rate_limited, 1), Some(RATE_LIMIT_RETRY_DELAYS[1]));
        assert_eq!(retry_delay(&rate_limited, 2), None);
        assert_eq!(
            retry_delay(&AtsError::network("connection reset"), 0),
            Some(TRANSIENT_RETRY_DELAYS[0])
        );
        assert!(retry_delay(&AtsError::new(Some(503), "HTTP 503"), 1).is_some());
        assert!(retry_delay(&AtsError::new(Some(404), "HTTP 404"), 0).is_none());
        assert!(retry_delay(&AtsError::new(Some(200), "SCHEMA WARNING"), 0).is_none());
        // Configuration mistakes have no HTTP status but are never retried.
        assert!(retry_delay(&AtsError::new(None, "unsupported ATS"), 0).is_none());
        assert!(http_error(429, "https://x.test").message.contains("rate limited"));
    }

    #[test]
    fn drift_and_malformed_bodies_error() {
        type Parser = fn(&str, &str, &str) -> Result<Vec<RawPosting>>;
        let parsers: [Parser; 8] = [
            parse_greenhouse_json,
            parse_lever_json,
            parse_ashby_json,
            parse_workday_json,
            parse_smartrecruiters_json,
            parse_rippling_json,
            parse_gem_json,
            parse_oracle_hcm_json,
        ];
        for parse in parsers {
            let board = "t.wd1.myworkdayjobs.com/s";
            let err = parse("A", board, r#"{"unexpected":true}"#).unwrap_err();
            assert!(err.to_string().contains("SCHEMA WARNING"), "{err}");
            assert!(parse("A", board, "<html>nope</html>").is_err());
        }
        let renamed = r#"{"jobs":[{"name":"renamed field"}]}"#;
        assert!(parse_greenhouse_json("A", "a", renamed).is_err());
        assert!(parse_greenhouse_json("A", "a", r#"{"jobs":[]}"#)
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn bad_ats_is_isolated() {
        let dir = tempfile::tempdir().unwrap();
        let http = HttpClient::new(Default::default(), dir.path().into()).unwrap();
        let (postings, result) = fetch_company_ats(&http, "Weird", "taleo", "weird").await;
        assert!(postings.is_empty());
        assert_eq!(result.source_name, "ats:Weird");
        assert_eq!(result.status, SourceStatus::Failed);
    }
}
