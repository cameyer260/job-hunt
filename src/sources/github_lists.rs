//! Public 2027 internship trackers hosted on GitHub: Simplify, vanshb03, ApplyGuy, speedyapply,
//! Jobright.

use crate::http::HttpClient;
use crate::models::{RawPosting, SourceResult, SourceStatus};
use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, Datelike, Days, NaiveDate, Utc};
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;
use std::time::Instant;

const SIMPLIFY_URL: &str = "https://raw.githubusercontent.com/SimplifyJobs/Summer2027-Internships/dev/.github/scripts/listings.json";
const VANSHB03_URL: &str = "https://raw.githubusercontent.com/vanshb03/Summer2027-Internships/dev/.github/scripts/listings.json";
const APPLYGUY_URL: &str = "https://raw.githubusercontent.com/ApplyGuy/2027-Internships/main/data/internships.json";
const SPEEDYAPPLY_URL: &str =
    "https://raw.githubusercontent.com/speedyapply/2027-SWE-College-Jobs/main/README.md";
const JOBRIGHT_URL: &str =
    "https://raw.githubusercontent.com/jobright-ai/2026-Software-Engineer-Internship/master/README.md";

fn str_field(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn str_list(v: &Value, key: &str) -> Vec<String> {
    v.get(key)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn unix_date(v: &Value, key: &str) -> Option<NaiveDate> {
    let secs = v.get(key)?.as_i64().filter(|s| *s > 0)?;
    DateTime::<Utc>::from_timestamp(secs, 0).map(|d| d.date_naive())
}

/// vanshb03 publishes a single year-less `season` ("Summer", "Spring/Summer") instead of `terms`.
/// The repo tracks the 2027 cycle, so a bare season name is qualified with that year.
fn season_field_to_terms(season: &str) -> Vec<String> {
    season
        .split('/')
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("null"))
        .map(|s| {
            if ["summer", "fall", "winter", "spring"]
                .iter()
                .any(|n| s.eq_ignore_ascii_case(n))
            {
                format!("{s} 2027")
            } else {
                s.to_string()
            }
        })
        .collect()
}

pub fn parse_simplify_json(body: &str, source_name: &str) -> Result<(Vec<RawPosting>, Vec<String>)> {
    let root: Value = serde_json::from_str(body)
        .with_context(|| format!("{source_name}: listings.json is not valid JSON"))?;
    let items = root.as_array().ok_or_else(|| {
        anyhow!("SCHEMA WARNING [{source_name}]: expected a top-level JSON array of listings")
    })?;

    let mut warnings = Vec::new();
    if !items.is_empty() {
        for (label, keys) in [
            ("company_name", &["company_name"][..]),
            ("title", &["title"][..]),
            ("terms", &["terms", "season"][..]),
        ] {
            let missing = items
                .iter()
                .filter(|i| keys.iter().all(|k| i.get(k).is_none()))
                .count();
            // A few odd rows are normal; a majority means the schema moved.
            if missing * 2 > items.len() {
                warnings.push(format!(
                    "SCHEMA WARNING [{source_name}]: missing key `{label}` in {missing} of {} listings",
                    items.len()
                ));
            }
        }
    }

    let postings = items
        .iter()
        .filter_map(|item| {
            let company = str_field(item, "company_name");
            let title = str_field(item, "title");
            let url = str_field(item, "url");
            if company.is_empty() || title.is_empty() || url.is_empty() {
                return None;
            }
            let posted = unix_date(item, "date_posted");
            let season = str_field(item, "season");
            // This tracker republishes archived listings with a recent update
            // date. Never infer a 2027 cycle from a bare season on a pre-2026 job.
            if source_name == "vanshb03"
                && posted.is_some_and(|d| d.year() < 2026)
                && !title.contains("2027")
                && !season.contains("2027")
                && !str_list(item, "terms").iter().any(|t| t.contains("2027"))
            {
                return None;
            }
            let seasons = if item.get("terms").is_some() {
                str_list(item, "terms")
            } else {
                season_field_to_terms(&season)
            };
            Some(RawPosting {
                source: source_name.to_string(),
                source_id: Some(str_field(item, "id")).filter(|s| !s.is_empty()),
                company,
                title,
                locations: str_list(item, "locations"),
                remote: None,
                seasons,
                degrees: str_list(item, "degrees"),
                category: Some(str_field(item, "category")).filter(|s| !s.is_empty()),
                posted,
                updated: unix_date(item, "date_updated"),
                url,
                ats: None,
                active: item.get("active").and_then(Value::as_bool).unwrap_or(true),
                is_visible: item.get("is_visible").and_then(Value::as_bool).unwrap_or(true),
                source_is_internship: true,
            })
        })
        .collect();

    Ok((postings, warnings))
}

fn split_locations(raw: &str) -> Vec<String> {
    static SEP: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)</?\s*br\s*/?>|;|\||\n|•|\s/\s").unwrap());
    SEP.split(raw)
        .map(|s| s.trim().trim_matches(',').trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

pub fn parse_applyguy_json(body: &str) -> Result<(Vec<RawPosting>, Vec<String>)> {
    let root: Value =
        serde_json::from_str(body).context("applyguy: internships.json is not valid JSON")?;
    let jobs = root.get("jobs").and_then(Value::as_array).ok_or_else(|| {
        anyhow!("SCHEMA WARNING [applyguy]: missing top-level `jobs` array")
    })?;

    let postings: Vec<RawPosting> = jobs
        .iter()
        .filter_map(|job| {
            let company = str_field(job, "company");
            let title = str_field(job, "title");
            let url = Some(str_field(job, "listingUrl"))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| str_field(job, "url"));
            if company.is_empty() || title.is_empty() || url.is_empty() {
                return None;
            }
            let season = str_field(job, "season");
            Some(RawPosting {
                source: "applyguy".to_string(),
                source_id: Some(str_field(job, "id")).filter(|s| !s.is_empty()),
                company,
                title,
                locations: split_locations(&str_field(job, "location")),
                seasons: if season.is_empty() { Vec::new() } else { vec![season] },
                category: Some(str_field(job, "category")).filter(|s| !s.is_empty()),
                posted: NaiveDate::parse_from_str(&str_field(job, "posted"), "%Y-%m-%d").ok(),
                url,
                active: true,
                is_visible: true,
                source_is_internship: true,
                ..Default::default()
            })
        })
        .collect();

    let mut warnings = Vec::new();
    if postings.len() * 2 < jobs.len() {
        warnings.push(format!(
            "SCHEMA WARNING [applyguy]: {} of {} jobs lack `company`/`title`/`listingUrl`",
            jobs.len() - postings.len(),
            jobs.len()
        ));
    }
    Ok((postings, warnings))
}

pub fn parse_vanshb03_json(body: &str) -> Result<(Vec<RawPosting>, Vec<String>)> {
    parse_simplify_json(body, "vanshb03")
}

/// Strip HTML tags and markdown link syntax from a table cell.
fn clean_cell(cell: &str) -> String {
    static MD_LINK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\[([^\]]*)\]\([^)]*\)").unwrap());
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]*>").unwrap());
    let text = MD_LINK.replace_all(cell, "$1");
    let text = TAG.replace_all(&text, " ");
    let text = html_escape::decode_html_entities(&text).replace("**", "");
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn cell_locations(cell: &str) -> Vec<String> {
    static SUMMARY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?is)<summary>.*?</summary>").unwrap());
    let without_summary = SUMMARY.replace_all(cell, "");
    split_locations(&without_summary)
        .iter()
        .map(|s| clean_cell(s))
        .filter(|s| !s.is_empty())
        .collect()
}

fn cell_url(cell: &str) -> Option<String> {
    static HREF: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"href\s*=\s*["'](https?://[^"']+)["']"#).unwrap());
    static MD_URL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\]\((https?://[^)\s]+)\)").unwrap());
    HREF.captures(cell)
        .or_else(|| MD_URL.captures(cell))
        .map(|c| html_escape::decode_html_entities(&c[1]).into_owned())
}

/// Parse relative ages such as `0d`, `4d`, `2w`, `1mo` into a date.
fn parse_age(age: &str, today: NaiveDate) -> Option<NaiveDate> {
    static AGE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(\d{1,4})\s*(h|d|w|mo|y)\+?$").unwrap());
    let lower = age.trim().to_ascii_lowercase();
    let caps = AGE.captures(&lower)?;
    let n: u64 = caps[1].parse().ok()?;
    let days = match &caps[2] {
        "h" => 0,
        "d" => n,
        "w" => n * 7,
        "mo" => n * 30,
        _ => n * 365,
    };
    today.checked_sub_days(Days::new(days))
}

/// Cells of a markdown table row with at least five columns. `None` for any other line,
/// including the `Company` header and the divider below it.
fn table_row_cells(line: &str) -> Option<Vec<String>> {
    let line = line.trim();
    if !line.starts_with('|') {
        return None;
    }
    let unescaped = line.replace("\\|", "\u{1}");
    let inner = unescaped.strip_prefix('|').unwrap_or(&unescaped);
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    let cells: Vec<String> = inner
        .split('|')
        .map(|c| c.trim().replace('\u{1}', "|"))
        .collect();
    let is_divider = cells
        .iter()
        .all(|c| c.chars().all(|ch| matches!(ch, '-' | ':' | ' ')));
    if cells.len() < 5 || is_divider || clean_cell(&cells[0]).eq_ignore_ascii_case("company") {
        return None;
    }
    Some(cells)
}

pub fn parse_speedyapply_markdown(body: &str, today: NaiveDate) -> Result<(Vec<RawPosting>, Vec<String>)> {
    let mut postings = Vec::new();
    let mut previous_company = String::new();
    let mut data_rows = 0usize;

    for line in body.lines() {
        let Some(cells) = table_row_cells(line) else {
            continue;
        };
        let first = clean_cell(&cells[0]);
        data_rows += 1;

        // "↳" continues the company named on the row above. Track it even for closed rows.
        let company = if first.contains('↳') {
            previous_company.clone()
        } else {
            previous_company = first.clone();
            first
        };
        if line.contains('🔒') {
            continue;
        }
        let title = clean_cell(&cells[1]);
        // The apply column precedes the age column; a salary column may or may not exist.
        let Some(url) = cells[3..].iter().rev().find_map(|c| cell_url(c)) else {
            continue;
        };
        if company.is_empty() || title.is_empty() {
            continue;
        }
        postings.push(RawPosting {
            source: "speedyapply".to_string(),
            company,
            title,
            locations: cell_locations(&cells[2]),
            // This tracker also includes spring, winter and older roles.
            seasons: Vec::new(),
            posted: cells.last().and_then(|c| parse_age(&clean_cell(c), today)),
            url,
            active: true,
            is_visible: true,
            source_is_internship: true,
            ..Default::default()
        });
    }

    let mut warnings = Vec::new();
    if data_rows == 0 {
        warnings.push(
            "SCHEMA WARNING [speedyapply]: no markdown table rows with >= 5 columns found in README"
                .to_string(),
        );
    } else if postings.is_empty() {
        warnings.push(format!(
            "SCHEMA WARNING [speedyapply]: {data_rows} table rows but none had a company, title and apply link"
        ));
    }
    Ok((postings, warnings))
}

fn unescape_md_punct(text: &str) -> String {
    static ESCAPE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\\([[:punct:]])").unwrap());
    ESCAPE.replace_all(text, "$1").into_owned()
}

/// Visible text of a Jobright cell. The whole cell is usually one bold link whose text may hold
/// its own brackets (`**[Intern [Summer 2027]](https://...)**`) and escapes (`Developer \- Intern`).
fn jobright_text(cell: &str) -> String {
    static CELL_LINK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\**\[(.*)\]\(\S*\)\**$").unwrap());
    let text = clean_cell(&CELL_LINK.replace(cell, "$1"));
    unescape_md_punct(&text)
}

/// `None` when the work model is blank or unknown.
fn work_model_remote(work_model: &str) -> Option<bool> {
    match work_model.to_ascii_lowercase().as_str() {
        "remote" => Some(true),
        "on site" | "on-site" | "onsite" | "hybrid" => Some(false),
        _ => None,
    }
}

/// Resolve a year-less date such as `Dec 17` to its latest occurrence that is not in the future.
/// The feed's clock can run a day ahead of ours, so tomorrow's date means today, not last year.
fn parse_month_day(text: &str, today: NaiveDate) -> Option<NaiveDate> {
    let tomorrow = today.succ_opt()?;
    [tomorrow.year(), tomorrow.year() - 1]
        .iter()
        .filter_map(|year| NaiveDate::parse_from_str(&format!("{text} {year}"), "%B %d %Y").ok())
        .find(|date| *date <= tomorrow)
        .map(|date| date.min(today))
}

pub fn parse_jobright_markdown(body: &str, today: NaiveDate) -> Result<(Vec<RawPosting>, Vec<String>)> {
    static JOB_ID: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"jobright\.ai/jobs/info/([0-9A-Za-z]+)").unwrap());
    let mut postings = Vec::new();
    let mut previous_company = String::new();
    let mut data_rows = 0usize;

    // | Company | Job Title | Location | Work Model | Date Posted |
    for cells in body.lines().filter_map(table_row_cells) {
        data_rows += 1;

        // "↳" continues the last company named above.
        let first = jobright_text(&cells[0]);
        let company = if first.contains('↳') {
            previous_company.clone()
        } else {
            if !first.is_empty() {
                previous_company = first.clone();
            }
            first
        };
        let title = jobright_text(&cells[1]);
        let Some(url) = cell_url(&cells[1]) else {
            continue;
        };
        if company.is_empty() || title.is_empty() {
            continue;
        }
        postings.push(RawPosting {
            source: "jobright".to_string(),
            source_id: JOB_ID.captures(&url).map(|c| c[1].to_string()),
            company,
            title,
            locations: cell_locations(&cells[2])
                .into_iter()
                .map(|loc| unescape_md_punct(&loc))
                .collect(),
            remote: work_model_remote(&unescape_md_punct(&clean_cell(&cells[3]))),
            // The table has no season column. Titles name one when it is known.
            seasons: Vec::new(),
            posted: parse_month_day(&clean_cell(&cells[4]), today),
            url,
            active: true,
            is_visible: true,
            source_is_internship: true,
            ..Default::default()
        });
    }

    let mut warnings = Vec::new();
    if data_rows == 0 {
        warnings.push(
            "SCHEMA WARNING [jobright]: no markdown table rows with >= 5 columns found in README"
                .to_string(),
        );
    } else if postings.is_empty() {
        warnings.push(format!(
            "SCHEMA WARNING [jobright]: {data_rows} table rows but none had a company, title and job link"
        ));
    }
    Ok((postings, warnings))
}

async fn fetch_list(
    http: &HttpClient,
    source: &str,
    url: &str,
    parse: impl FnOnce(&str) -> Result<(Vec<RawPosting>, Vec<String>)>,
) -> (Vec<RawPosting>, SourceResult) {
    let start = Instant::now();
    let elapsed = || start.elapsed().as_millis() as u64;
    let resp = match http.get_cached(url).await {
        Ok(r) => r,
        Err(e) => {
            return (Vec::new(), SourceResult::failed(source, None, elapsed(), format!("{e:#}")))
        }
    };
    if !(200..300).contains(&resp.status) {
        let err = format!("HTTP {} from {url}", resp.status);
        return (Vec::new(), SourceResult::failed(source, Some(resp.status), elapsed(), err));
    }
    match parse(&resp.body) {
        Ok((postings, warnings)) => {
            let n = postings.len();
            let mut result = SourceResult::ok(source, Some(resp.status), n, n, elapsed());
            if !warnings.is_empty() {
                result.status = SourceStatus::Partial;
                result.warnings = warnings;
            }
            (postings, result)
        }
        Err(e) => (
            Vec::new(),
            SourceResult::failed(source, Some(resp.status), elapsed(), format!("{e:#}")),
        ),
    }
}

pub async fn fetch_simplify(http: &HttpClient) -> (Vec<RawPosting>, SourceResult) {
    fetch_list(http, "simplify", SIMPLIFY_URL, |b| parse_simplify_json(b, "simplify")).await
}

pub async fn fetch_applyguy(http: &HttpClient) -> (Vec<RawPosting>, SourceResult) {
    fetch_list(http, "applyguy", APPLYGUY_URL, parse_applyguy_json).await
}

pub async fn fetch_vanshb03(http: &HttpClient) -> (Vec<RawPosting>, SourceResult) {
    fetch_list(http, "vanshb03", VANSHB03_URL, parse_vanshb03_json).await
}

pub async fn fetch_speedyapply(http: &HttpClient) -> (Vec<RawPosting>, SourceResult) {
    let today = chrono::Local::now().date_naive();
    fetch_list(http, "speedyapply", SPEEDYAPPLY_URL, |b| {
        parse_speedyapply_markdown(b, today)
    })
    .await
}

pub async fn fetch_jobright(http: &HttpClient) -> (Vec<RawPosting>, SourceResult) {
    let today = chrono::Local::now().date_naive();
    fetch_list(http, "jobright", JOBRIGHT_URL, |b| parse_jobright_markdown(b, today)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    #[test]
    fn parses_simplify_listing() {
        let body = r#"[{"id":"a1","company_name":"Acme","title":"SWE Intern","locations":["Remote","SF"],
            "terms":["N/A"],"degrees":["Bachelor's"],"category":"Software","date_posted":1796860800,
            "date_updated":1796956228,"active":false,"is_visible":true,"url":"https://x.test/1"}]"#;
        let (p, w) = parse_simplify_json(body, "simplify").unwrap();
        assert!(w.is_empty());
        assert_eq!(p[0].source, "simplify");
        assert_eq!(p[0].seasons, vec!["N/A"]);
        assert_eq!(p[0].locations.len(), 2);
        assert_eq!(p[0].degrees, vec!["Bachelor's"]);
        assert_eq!(p[0].posted, Some(day(2026, 12, 10)));
        assert!(!p[0].active && p[0].is_visible && p[0].source_is_internship);
    }

    #[test]
    fn vanshb03_season_field_becomes_terms_without_warning() {
        let body = r#"[{"id":"v","company_name":"A","title":"Intern","locations":[],"season":"Summer",
            "url":"https://x.test/v","active":true,"is_visible":true},
            {"id":"w","company_name":"B","title":"Intern","season":"Spring/Summer","category":null,"url":"https://x.test/w"}]"#;
        let (p, w) = parse_vanshb03_json(body).unwrap();
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(p[0].source, "vanshb03");
        assert_eq!(p[0].seasons, vec!["Summer 2027"]);
        assert_eq!(p[1].seasons, vec!["Spring 2027", "Summer 2027"]);
    }

    #[test]
    fn simplify_schema_drift_warns() {
        let (p, w) = parse_simplify_json(r#"[{"company":"A","role":"x"}]"#, "simplify").unwrap();
        assert!(p.is_empty());
        assert_eq!(w.len(), 3);
        assert!(w.iter().all(|m| m.starts_with("SCHEMA WARNING [simplify]")));
        assert!(parse_simplify_json(r#"{"jobs":[]}"#, "simplify").is_err());
        assert!(parse_simplify_json("<html>", "simplify").is_err());
        assert!(parse_simplify_json("[]", "simplify").unwrap().1.is_empty());
    }

    #[test]
    fn parses_applyguy_and_prefers_listing_url() {
        let body = r#"{"updatedAt":"x","jobs":[
            {"id":"1","company":"A","title":"Intern","location":"Austin, TX; Remote","season":"Summer 2027",
             "posted":"2026-12-09","listingUrl":"https://ats.test/1","url":"https://applyguy.ai/1"},
            {"id":"2","company":"B","title":"Intern","location":"","season":"","posted":"bad",
             "listingUrl":"","url":"https://applyguy.ai/2"}]}"#;
        let (p, w) = parse_applyguy_json(body).unwrap();
        assert!(w.is_empty());
        assert_eq!(p[0].url, "https://ats.test/1");
        assert_eq!(p[0].locations, vec!["Austin, TX", "Remote"]);
        assert_eq!(p[0].posted, Some(day(2026, 12, 9)));
        assert_eq!(p[1].url, "https://applyguy.ai/2");
        assert!(p[1].locations.is_empty() && p[1].seasons.is_empty() && p[1].posted.is_none());
        assert!(p[1].active && p[1].is_visible && p[1].source_is_internship);
    }

    #[test]
    fn applyguy_drift() {
        assert!(parse_applyguy_json(r#"{"listings":[]}"#).is_err());
        let (_, w) = parse_applyguy_json(r#"{"jobs":[{"name":"x"}]}"#).unwrap();
        assert!(w[0].contains("SCHEMA WARNING"));
    }

    #[test]
    fn old_tracker_listings_need_explicit_cycle_evidence() {
        let json = r#"[
            {"company_name":"Old","title":"SWE Intern","url":"https://jobs.test/1","date_posted":1444003200,"date_updated":1794525009,"season":"Summer"},
            {"company_name":"Open","title":"Summer 2027 SWE Intern","url":"https://jobs.test/2","date_posted":1444003200,"season":"Summer"}
        ]"#;
        let (posts, _) = parse_vanshb03_json(json).unwrap();
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].company, "Open");
    }

    #[test]
    fn parses_speedyapply_tables() {
        let md = r#"
| Company | Position | Location | Salary | Posting | Age |
|---|---|---|---|---|---|
| <a href="https://www.amazon.com"><strong>Amazon</strong></a> | Software Engineering Intern | San Francisco, CA | $53/hr | <a href="https://www.amazon.jobs/jobs/10622150/apply"><img src="https://i.imgur.com/a.png" alt="Apply"/></a> | 4d |
| ↳ | Backend Intern | NYC</br>Remote<br>Austin, TX | $40/hr | <a href="https://a.test/2?x=1&amp;y=2"><img/></a> | 2w |
| <strong>Closed Co</strong> | Intern | SF | $1/hr | 🔒 | 1d |
| <strong>R&amp;D Inc</strong> | Intern | <details><summary>2 locations</summary>Boston, MA</br>Denver, CO</details> | <a href="https://r.test/3"><img/></a> | 1mo |
"#;
        let today = day(2026, 12, 10);
        let (p, w) = parse_speedyapply_markdown(md, today).unwrap();
        assert!(w.is_empty());
        assert_eq!(p.len(), 3);
        assert_eq!(p[0].company, "Amazon");
        assert_eq!(p[0].url, "https://www.amazon.jobs/jobs/10622150/apply");
        assert_eq!(p[0].posted, Some(day(2026, 12, 6)));
        assert!(p[0].seasons.is_empty());
        assert_eq!(p[1].company, "Amazon");
        assert_eq!(p[1].locations, vec!["NYC", "Remote", "Austin, TX"]);
        assert_eq!(p[1].url, "https://a.test/2?x=1&y=2");
        assert_eq!(p[1].posted, Some(day(2026, 11, 26)));
        // 5-column table without salary
        assert_eq!(p[2].company, "R&D Inc");
        assert_eq!(p[2].locations, vec!["Boston, MA", "Denver, CO"]);
        assert_eq!(p[2].posted, Some(day(2026, 11, 10)));
    }

    #[test]
    fn age_formats() {
        let today = day(2026, 12, 10);
        assert_eq!(parse_age("0d", today), Some(today));
        assert_eq!(parse_age("soon", today), None);
    }

    #[test]
    fn speedyapply_drift_warns() {
        let (p, w) = parse_speedyapply_markdown("# moved\nsee our site", day(2026, 12, 10)).unwrap();
        assert!(p.is_empty());
        assert!(w[0].contains("SCHEMA WARNING [speedyapply]"));
    }

    const JOBRIGHT_HEADER: &str = "| Company | Job Title | Location | Work Model | Date Posted |
| ----- | --------- |  --------- | ---- | ------- |";

    fn jobright(rows: &str, today: NaiveDate) -> Vec<RawPosting> {
        let (p, w) = parse_jobright_markdown(&format!("{JOBRIGHT_HEADER}\n{rows}"), today).unwrap();
        assert!(w.is_empty(), "{w:?}");
        p
    }

    #[test]
    fn parses_jobright_rows() {
        let p = jobright(
            "| **[Formlabs](http://www.formlabs.com)** | **[Print Pipeline Software Intern (Summer 2027)](https://jobright.ai/jobs/info/6b24247dd32cd76f641e643d?utm_campaign=1079&utm_source=git)** | Somerville, MA, United States | On Site | Dec 17 |",
            day(2026, 12, 17),
        );
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].source, "jobright");
        assert_eq!(p[0].source_id.as_deref(), Some("6b24247dd32cd76f641e643d"));
        assert_eq!(p[0].company, "Formlabs");
        assert_eq!(p[0].title, "Print Pipeline Software Intern (Summer 2027)");
        assert_eq!(p[0].locations, vec!["Somerville, MA, United States"]);
        assert_eq!(p[0].remote, Some(false));
        assert_eq!(p[0].posted, Some(day(2026, 12, 17)));
        assert!(p[0].seasons.is_empty());
        assert!(p[0].active && p[0].is_visible && p[0].source_is_internship);
        assert_eq!(
            crate::pipeline::normalize::canonicalize_url(&p[0].url).0,
            "https://jobright.ai/jobs/info/6b24247dd32cd76f641e643d"
        );
    }

    #[test]
    fn jobright_continuation_rows_inherit_the_last_named_company() {
        let p = jobright(
            "| ↳ | **[Orphan](https://jobright.ai/jobs/info/a0)** | Austin, TX | On Site | Dec 17 |
| **[IBM](http://www.ibm.com)** | **[One](https://jobright.ai/jobs/info/a1)** | Tucson, AZ | Hybrid | Dec 17 |
| ↳ | **[Two](https://jobright.ai/jobs/info/a2)** | Austin, TX | On Site | Dec 17 |
| ↳ | **[Three](https://jobright.ai/jobs/info/a3)** | Austin, TX | On Site | Dec 17 |
| | **[Nameless](https://jobright.ai/jobs/info/a4)** | Austin, TX | On Site | Dec 17 |
| ↳ | **[Four](https://jobright.ai/jobs/info/a5)** | Austin, TX | On Site | Dec 17 |
| **[Linkless Co](https://linkless.test)** | Closed role | Austin, TX | On Site | Dec 17 |
| ↳ | **[Five](https://jobright.ai/jobs/info/a6)** | Austin, TX | On Site | Dec 17 |",
            day(2026, 12, 17),
        );
        let rows: Vec<_> = p.iter().map(|p| (p.company.as_str(), p.title.as_str())).collect();
        assert_eq!(
            rows,
            [
                ("IBM", "One"),
                ("IBM", "Two"),
                ("IBM", "Three"),
                ("IBM", "Four"),
                ("Linkless Co", "Five"),
            ]
        );
    }

    #[test]
    fn jobright_titles_keep_brackets_and_drop_markdown_escapes() {
        let p = jobright(
            r"| **[Figure](https://www.figure.ai)** | **[Middleware Intern [Summer 2027]](https://jobright.ai/jobs/info/b1?utm_source=git)** | San Jose, CA | On Site | Dec 16 |
| **[R&amp;D Inc]()** | **[Front End Developer \- Internship \| Web](https://jobright.ai/jobs/info/b2)** | NYC; Austin, TX | On Site | Dec 16 |
| Plain Co | [2027] Intern] [Unbalanced](https://jobright.ai/jobs/info/b3) | NYC | On Site | Dec 16 |",
            day(2026, 12, 17),
        );
        assert_eq!(p[0].title, "Middleware Intern [Summer 2027]");
        assert_eq!(p[0].url, "https://jobright.ai/jobs/info/b1?utm_source=git");
        assert_eq!(p[1].company, "R&D Inc");
        assert_eq!(p[1].title, "Front End Developer - Internship | Web");
        assert_eq!(p[1].locations, vec!["NYC", "Austin, TX"]);
        assert_eq!(p[2].company, "Plain Co");
        assert_eq!(p[2].source_id.as_deref(), Some("b3"));
    }

    #[test]
    fn jobright_work_models() {
        for (text, remote) in [
            ("Remote", Some(true)),
            ("On Site", Some(false)),
            (r"On\-Site", Some(false)),
            ("Hybrid", Some(false)),
            ("", None),
            ("Flexible", None),
        ] {
            let row = format!("| Acme | [Intern](https://jobright.ai/jobs/info/c1) | United States | {text} | Dec 16 |");
            assert_eq!(jobright(&row, day(2026, 12, 17))[0].remote, remote, "{text}");
        }
        let escaped_loc = jobright(
            r"| Acme | [Intern](https://jobright.ai/jobs/info/c2) | Winston\-Salem, NC | On\-Site | Dec 16 |",
            day(2026, 12, 17),
        );
        assert_eq!(escaped_loc[0].locations, vec!["Winston-Salem, NC"]);
        assert_eq!(escaped_loc[0].remote, Some(false));
    }

    #[test]
    fn month_day_dates_resolve_to_the_latest_past_occurrence() {
        for (text, today, expected) in [
            ("Dec 17", day(2026, 12, 17), Some(day(2026, 12, 17))),
            ("Dec 7", day(2026, 12, 17), Some(day(2026, 12, 7))),
            ("December 07", day(2026, 12, 17), Some(day(2026, 12, 7))),
            // Across New Year.
            ("Dec 30", day(2027, 1, 2), Some(day(2026, 12, 30))),
            ("Jan 1", day(2027, 1, 2), Some(day(2027, 1, 1))),
            // One day ahead is clock skew. Anything later was last year.
            ("Dec 18", day(2026, 12, 17), Some(day(2026, 12, 17))),
            ("Jan 1", day(2026, 12, 31), Some(day(2026, 12, 31))),
            ("Dec 19", day(2026, 12, 17), Some(day(2025, 12, 19))),
            // Leap days only exist in leap years.
            ("Feb 29", day(2028, 3, 1), Some(day(2028, 2, 29))),
            ("Feb 29", day(2027, 3, 1), None),
            ("3d", day(2026, 12, 17), None),
            ("", day(2026, 12, 17), None),
        ] {
            assert_eq!(parse_month_day(text, today), expected, "{text} on {today}");
        }
    }

    #[test]
    fn jobright_drift_warns() {
        let today = day(2026, 12, 17);
        for (body, expected) in [
            ("# moved\nsee our site".to_string(), "no markdown table rows"),
            (JOBRIGHT_HEADER.to_string(), "no markdown table rows"),
            // A dropped column.
            (
                "| Acme | [Intern](https://jobright.ai/jobs/info/d1) | NYC | Dec 17 |".to_string(),
                "no markdown table rows",
            ),
            // Links moved out of the title column.
            (
                format!("{JOBRIGHT_HEADER}\n| Acme | Intern | NYC | On Site | Dec 17 |"),
                "1 table rows but none had",
            ),
        ] {
            let (p, w) = parse_jobright_markdown(&body, today).unwrap();
            assert!(p.is_empty());
            assert_eq!(w.len(), 1);
            assert!(w[0].starts_with("SCHEMA WARNING [jobright]"), "{w:?}");
            assert!(w[0].contains(expected), "{w:?}");
        }
    }
}
