//! Public 2027 internship trackers hosted on GitHub: Simplify, vanshb03, ApplyGuy, speedyapply,
//! Jobright (six daily lists), 2027 cyber jobs, Zapply and Notify.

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
const CYBERJOBS_URL: &str =
    "https://raw.githubusercontent.com/HackedRico/2027-cyber-jobs/main/listings.json";
const ZAPPLY_URL: &str =
    "https://raw.githubusercontent.com/zapplyjobs/Internships-2027/main/README.md";
const NOTIFY_URL: &str = "https://raw.githubusercontent.com/notify-careers/summer-2027-tech-internships-us/main/README.md";

/// Jobright's daily internship lists as `(source name, README URL)`. They share one table layout
/// and each keeps only its newest ~100 rows.
pub const JOBRIGHT_FEEDS: &[(&str, &str)] = &[
    (
        "jobright",
        "https://raw.githubusercontent.com/jobright-ai/2026-Software-Engineer-Internship/master/README.md",
    ),
    (
        "jobright_data",
        "https://raw.githubusercontent.com/jobright-ai/2026-Data-Analysis-Internship/master/README.md",
    ),
    (
        "jobright_eng",
        "https://raw.githubusercontent.com/jobright-ai/2026-Engineer-Internship/master/README.md",
    ),
    (
        "jobright_ba",
        "https://raw.githubusercontent.com/jobright-ai/2026-Business-Analyst-Internship/master/README.md",
    ),
    (
        "jobright_consultant",
        "https://raw.githubusercontent.com/jobright-ai/2026-Consultant-Internship/master/README.md",
    ),
    (
        "jobright_sales",
        "https://raw.githubusercontent.com/jobright-ai/2026-Sales-Internship/master/README.md",
    ),
];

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

/// Parse relative ages such as `23m`, `1h`, `0d`, `4d`, `2w`, `1mo` into a date. `m` is minutes,
/// `mo` is months.
fn parse_age(age: &str, today: NaiveDate) -> Option<NaiveDate> {
    static AGE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(\d{1,4})\s*(mo|m|h|d|w|y)\+?$").unwrap());
    let lower = age.trim().to_ascii_lowercase();
    let caps = AGE.captures(&lower)?;
    let n: u64 = caps[1].parse().ok()?;
    let days = match &caps[2] {
        "m" | "h" => 0,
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

/// One of Jobright's daily lists (see [`JOBRIGHT_FEEDS`]); `source_name` tags the rows and warnings.
pub fn parse_jobright_markdown(
    body: &str,
    source_name: &str,
    today: NaiveDate,
) -> Result<(Vec<RawPosting>, Vec<String>)> {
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
            source: source_name.to_string(),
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
        warnings.push(format!(
            "SCHEMA WARNING [{source_name}]: no markdown table rows with >= 5 columns found in README"
        ));
    } else if postings.is_empty() {
        warnings.push(format!(
            "SCHEMA WARNING [{source_name}]: {data_rows} table rows but none had a company, title and job link"
        ));
    }
    Ok((postings, warnings))
}

/// Collapse runs of whitespace, including the non-breaking spaces some trackers paste into titles.
fn squash_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// True when a title names its own cycle with a season word or a year.
fn title_names_cycle(title: &str) -> bool {
    static CYCLE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(spring|summer|fall|autumn|winter|20\d{2})\b").unwrap()
    });
    CYCLE.is_match(title)
}

/// HackedRico/2027-cyber-jobs `listings.json`: a flat array of security, cloud and solutions roles
/// at intern, new-grad and early-career levels. Only `type: intern` rows are kept. The tracker
/// clears `url` when it closes a role, so a row without a link is not a live posting.
pub fn parse_cyberjobs_json(body: &str) -> Result<(Vec<RawPosting>, Vec<String>)> {
    let root: Value =
        serde_json::from_str(body).context("cyberjobs: listings.json is not valid JSON")?;
    let items = root.as_array().ok_or_else(|| {
        anyhow!("SCHEMA WARNING [cyberjobs]: expected a top-level JSON array of listings")
    })?;

    let mut warnings = Vec::new();
    for key in ["company", "role", "type", "url"] {
        let missing = items.iter().filter(|i| i.get(key).is_none()).count();
        // A few odd rows are normal; a majority means the schema moved.
        if missing * 2 > items.len() {
            warnings.push(format!(
                "SCHEMA WARNING [cyberjobs]: missing key `{key}` in {missing} of {} listings",
                items.len()
            ));
        }
    }
    let is_intern = |item: &&Value| str_field(item, "type").eq_ignore_ascii_case("intern");
    if warnings.is_empty() && !items.is_empty() && !items.iter().any(|i| is_intern(&i)) {
        warnings.push(format!(
            "SCHEMA WARNING [cyberjobs]: none of {} listings has `type` = `intern`",
            items.len()
        ));
    }

    let postings = items
        .iter()
        .filter(is_intern)
        .filter_map(|item| {
            let company = squash_whitespace(&str_field(item, "company"));
            let title = squash_whitespace(&str_field(item, "role"));
            let url = str_field(item, "url");
            if company.is_empty() || title.is_empty() || url.is_empty() {
                return None;
            }
            // The tracker only covers the 2027 cycle. A season or year in the title wins.
            let seasons = if title_names_cycle(&title) {
                Vec::new()
            } else {
                vec!["2027".to_string()]
            };
            Some(RawPosting {
                source: "cyberjobs".to_string(),
                company,
                title,
                locations: str_field(item, "location")
                    .split(';')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect(),
                seasons,
                category: Some(str_field(item, "category")).filter(|s| !s.is_empty()),
                posted: NaiveDate::parse_from_str(&str_field(item, "date_added"), "%Y-%m-%d").ok(),
                url,
                active: !item.get("closed").and_then(Value::as_bool).unwrap_or(false),
                is_visible: true,
                source_is_internship: true,
                ..Default::default()
            })
        })
        .collect();

    Ok((postings, warnings))
}

/// Visible text of a markdown table cell, with backslash escapes such as `\[Summer 2027\]` removed.
fn md_text(cell: &str) -> String {
    unescape_md_punct(&clean_cell(cell))
}

/// The apply link in a cell: the last link target that is not an image. A button such as
/// `[<img src="images/apply.png">](https://employer.test/job)` or
/// `[![Apply](https://img.shields.io/x.svg)](https://employer.test/job)` yields the employer URL.
fn apply_link(cell: &str) -> Option<String> {
    static LINK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"\]\((https?://[^)\s]+)\)|href\s*=\s*["'](https?://[^"']+)["']"#).unwrap()
    });
    static IMAGE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\.(png|jpe?g|gif|svg|webp)([?#]|$)|//img\.shields\.io/").unwrap()
    });
    LINK.captures_iter(cell)
        .filter_map(|c| c.get(1).or_else(|| c.get(2)))
        .map(|m| html_escape::decode_html_entities(m.as_str()).into_owned())
        .filter(|url| !IMAGE.is_match(url))
        .last()
}

/// Section name from a collapsible header such as
/// `<summary><h3>💻 <strong>Software Engineering</strong></h3></summary>`.
fn summary_heading(line: &str) -> Option<String> {
    static SUMMARY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)<summary>(.*?)</summary>").unwrap());
    let text = clean_cell(&SUMMARY.captures(line)?[1]);
    let text = text.trim_start_matches(|c: char| !c.is_alphanumeric()).trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// Zapply's internship README: one 100-row table of roles under two weeks old per collapsible
/// section (Software Engineering, Data Science & AI, Hardware & Engineering, ...).
pub fn parse_zapply_markdown(body: &str, today: NaiveDate) -> Result<(Vec<RawPosting>, Vec<String>)> {
    let mut postings = Vec::new();
    let mut previous_company = String::new();
    let mut category: Option<String> = None;
    let mut data_rows = 0usize;

    // | Company | Role | Location | Posted | Visa | **Apply** |
    for line in body.lines() {
        if !line.trim_start().starts_with('|') {
            if let Some(heading) = summary_heading(line) {
                category = Some(heading);
                previous_company.clear();
            }
            continue;
        }
        let Some(cells) = table_row_cells(line) else {
            continue;
        };
        data_rows += 1;

        // "↳" continues the last company named above. Track it even for closed rows.
        let first = md_text(&cells[0]);
        let company = if first.contains('↳') {
            previous_company.clone()
        } else {
            if !first.is_empty() {
                previous_company = first.clone();
            }
            first
        };
        if line.contains('🔒') {
            continue;
        }
        let title = md_text(&cells[1]);
        let Some(url) = cells[3..].iter().rev().find_map(|c| apply_link(c)) else {
            continue;
        };
        if company.is_empty() || title.is_empty() {
            continue;
        }
        // Ages read `23m`, `1h`, `2d`, `1w`, or `First seen 44m` for roles without a posting date.
        let posted = cells[3..].iter().find_map(|c| {
            let age = clean_cell(c).to_ascii_lowercase();
            parse_age(age.trim_start_matches("first seen").trim(), today)
        });
        postings.push(RawPosting {
            source: "zapply".to_string(),
            company,
            title,
            locations: cell_locations(&cells[2])
                .into_iter()
                .map(|loc| unescape_md_punct(&loc))
                .collect(),
            // Every term is listed, including spring and fall co-ops. Titles name the season.
            seasons: Vec::new(),
            category: category.clone(),
            posted,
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
            "SCHEMA WARNING [zapply]: no markdown table rows with >= 5 columns found in README"
                .to_string(),
        );
    } else if postings.is_empty() {
        warnings.push(format!(
            "SCHEMA WARNING [zapply]: {data_rows} table rows but none had a company, role and apply link"
        ));
    } else if postings.iter().all(|p| p.posted.is_none()) {
        warnings.push(format!(
            "SCHEMA WARNING [zapply]: none of {} postings had a readable age (e.g. `2d`)",
            postings.len()
        ));
    }
    Ok((postings, warnings))
}

/// Category for one of Notify's `## ` sections, in the vocabulary of the role filter's gates.
fn notify_category(heading: &str) -> Option<&'static str> {
    let lower = heading.to_ascii_lowercase();
    if lower.contains("cyber") {
        Some("Cybersecurity")
    } else if lower.contains("software") {
        Some("Software")
    } else if lower.contains("product") {
        Some("Product")
    } else {
        None
    }
}

/// `Dec 14` (the latest such day not in the future) or `2026-12-14`.
fn parse_posted_date(text: &str, today: NaiveDate) -> Option<NaiveDate> {
    parse_month_day(text, today).or_else(|| NaiveDate::parse_from_str(text, "%Y-%m-%d").ok())
}

/// Notify's Summer 2027 US tech internships README: one table per `## ` category section.
pub fn parse_notify_markdown(body: &str, today: NaiveDate) -> Result<(Vec<RawPosting>, Vec<String>)> {
    static REMOTE_SUMMARY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?is)<summary>[^<]*\bremote\b[^<]*</summary>").unwrap());
    let mut postings = Vec::new();
    let mut previous_company = String::new();
    let mut category: Option<&'static str> = None;
    let mut data_rows = 0usize;

    // ## Cybersecurity & IT
    // | Company | Role | Location | Apply | Date Posted |
    for line in body.lines() {
        if let Some(heading) = line.strip_prefix("## ") {
            category = notify_category(&clean_cell(heading));
            previous_company.clear();
            continue;
        }
        let Some(cells) = table_row_cells(line) else {
            continue;
        };
        data_rows += 1;

        let first = md_text(&cells[0]);
        let company = if first.contains('↳') {
            previous_company.clone()
        } else {
            if !first.is_empty() {
                previous_company = first.clone();
            }
            first
        };
        if line.contains('🔒') {
            continue;
        }
        // Anchor on the apply link, so a stray unescaped `|` in a title cannot shift the columns.
        let Some((apply_at, url)) = cells
            .iter()
            .enumerate()
            .skip(3)
            .find_map(|(i, c)| apply_link(c).map(|url| (i, url)))
        else {
            continue;
        };
        let title = md_text(&cells[1..apply_at - 1].join(" | "));
        if company.is_empty() || title.is_empty() {
            continue;
        }
        let location_cell = &cells[apply_at - 1];
        postings.push(RawPosting {
            source: "notify".to_string(),
            company,
            title,
            // `<details><summary>4 locations (remote)</summary>A<br>B</details>` or `A · B`.
            locations: cell_locations(location_cell)
                .iter()
                .flat_map(|loc| loc.split('·'))
                .map(|loc| unescape_md_punct(loc.trim()))
                .filter(|loc| !loc.is_empty())
                .collect(),
            remote: REMOTE_SUMMARY.is_match(location_cell).then_some(true),
            // The list only carries Summer 2027 US roles. A season in the title still wins.
            seasons: vec!["Summer 2027".to_string()],
            category: category.map(str::to_string),
            posted: cells
                .last()
                .and_then(|c| parse_posted_date(&clean_cell(c), today)),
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
            "SCHEMA WARNING [notify]: no markdown table rows with >= 5 columns found in README"
                .to_string(),
        );
    } else if postings.is_empty() {
        warnings.push(format!(
            "SCHEMA WARNING [notify]: {data_rows} table rows but none had a company, role and apply link"
        ));
    } else {
        if postings.iter().all(|p| p.posted.is_none()) {
            warnings.push(format!(
                "SCHEMA WARNING [notify]: none of {} postings had a readable Date Posted",
                postings.len()
            ));
        }
        if postings.iter().all(|p| p.category.is_none()) {
            warnings.push(format!(
                "SCHEMA WARNING [notify]: none of {} postings sat under a known `## ` category section",
                postings.len()
            ));
        }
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

/// Fetch the selected `(source name, URL)` pairs from [`JOBRIGHT_FEEDS`] concurrently, in order.
pub async fn fetch_jobright_feeds(
    http: &HttpClient,
    feeds: &[(&str, &str)],
) -> Vec<(Vec<RawPosting>, SourceResult)> {
    let today = chrono::Local::now().date_naive();
    futures::future::join_all(feeds.iter().map(|&(source, url)| {
        fetch_list(http, source, url, move |b| {
            parse_jobright_markdown(b, source, today)
        })
    }))
    .await
}

pub async fn fetch_cyberjobs(http: &HttpClient) -> (Vec<RawPosting>, SourceResult) {
    fetch_list(http, "cyberjobs", CYBERJOBS_URL, parse_cyberjobs_json).await
}

pub async fn fetch_zapply(http: &HttpClient) -> (Vec<RawPosting>, SourceResult) {
    let today = chrono::Local::now().date_naive();
    fetch_list(http, "zapply", ZAPPLY_URL, |b| parse_zapply_markdown(b, today)).await
}

pub async fn fetch_notify(http: &HttpClient) -> (Vec<RawPosting>, SourceResult) {
    let today = chrono::Local::now().date_naive();
    fetch_list(http, "notify", NOTIFY_URL, |b| parse_notify_markdown(b, today)).await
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
        let (p, w) =
            parse_jobright_markdown(&format!("{JOBRIGHT_HEADER}\n{rows}"), "jobright", today)
                .unwrap();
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
            let (p, w) = parse_jobright_markdown(&body, "jobright", today).unwrap();
            assert!(p.is_empty());
            assert_eq!(w.len(), 1);
            assert!(w[0].starts_with("SCHEMA WARNING [jobright]"), "{w:?}");
            assert!(w[0].contains(expected), "{w:?}");
        }
    }

    // Rows below are copied from the live feeds on 2026-12-18 unless marked otherwise.

    #[test]
    fn every_jobright_list_is_tagged_with_its_own_source() {
        let names: Vec<&str> = JOBRIGHT_FEEDS.iter().map(|(name, _)| *name).collect();
        assert_eq!(
            names,
            [
                "jobright",
                "jobright_data",
                "jobright_eng",
                "jobright_ba",
                "jobright_consultant",
                "jobright_sales",
            ]
        );
        for (_, url) in JOBRIGHT_FEEDS {
            assert!(
                url.starts_with("https://raw.githubusercontent.com/jobright-ai/2026-")
                    && url.ends_with("-Internship/master/README.md"),
                "{url}"
            );
        }

        // One real row from each of the five extra lists.
        let today = day(2026, 12, 18);
        for (source, row, company, title) in [
            (
                "jobright_data",
                "| **[Point72](https://www.point72.com)** | **[Summer 2027 Quantitative Research Internship](https://jobright.ai/jobs/info/6a51f30a78e364789ca5ed0f?utm_campaign=1066&utm_source=git)** | New York, NY, United States | On Site | Dec 18 |",
                "Point72",
                "Summer 2027 Quantitative Research Internship",
            ),
            (
                "jobright_eng",
                "| **[NOVEC](https://novec.com)** | **[Intern - (Engineering) Operations & Metering](https://jobright.ai/jobs/info/6b254a778adab3bec5607ed1?utm_campaign=1048&utm_source=git)** | Manassas, VA, United States | On Site | Dec 18 |",
                "NOVEC",
                "Intern - (Engineering) Operations & Metering",
            ),
            (
                "jobright_ba",
                "| **[Electronic Arts (EA)](https://www.ea.com)** | **[Business & Technology Efficiency Intern](https://jobright.ai/jobs/info/6aee3b37c7498922fe0ca84a?utm_campaign=1067&utm_source=git)** | Austin, TX, United States | Hybrid | Dec 17 |",
                "Electronic Arts (EA)",
                "Business & Technology Efficiency Intern",
            ),
            (
                "jobright_consultant",
                "| **[Vertiv](https://www.Vertiv.com)** | **[Global Services Intern (Summer 2027)](https://jobright.ai/jobs/info/6a96ea52d13b4819f39ddb75?utm_campaign=1063&utm_source=git)** | Westerville, OH, United States | On Site | Dec 18 |",
                "Vertiv",
                "Global Services Intern (Summer 2027)",
            ),
            (
                "jobright_sales",
                "| **[Design Ready Controls](http://designreadycontrols.com)** | **[Inside Sales Intern](https://jobright.ai/jobs/info/6b2548beb389ac6326abf981?utm_campaign=1051&utm_source=git)** | Minneapolis, MN, United States | On Site | Dec 18 |",
                "Design Ready Controls",
                "Inside Sales Intern",
            ),
        ] {
            let body = format!("{JOBRIGHT_HEADER}\n{row}");
            let (p, w) = parse_jobright_markdown(&body, source, today).unwrap();
            assert!(w.is_empty(), "{source}: {w:?}");
            assert_eq!(p.len(), 1, "{source}");
            assert_eq!(p[0].source, source);
            assert_eq!((p[0].company.as_str(), p[0].title.as_str()), (company, title));
            assert!(p[0].source_id.as_deref().is_some_and(|id| id.len() == 24));
            assert!(p[0].posted.is_some() && p[0].source_is_internship);
        }

        // Drift warnings name the list that drifted.
        let (_, w) = parse_jobright_markdown("# moved", "jobright_sales", today).unwrap();
        assert!(w[0].starts_with("SCHEMA WARNING [jobright_sales]"), "{w:?}");
    }

    #[test]
    fn age_minutes_and_months_are_distinct() {
        let today = day(2026, 12, 18);
        assert_eq!(parse_age("23m", today), Some(today));
        assert_eq!(parse_age("59 m", today), Some(today));
        assert_eq!(parse_age("1h", today), Some(today));
        assert_eq!(parse_age("2d", today), Some(day(2026, 12, 16)));
        assert_eq!(parse_age("1w", today), Some(day(2026, 12, 11)));
        assert_eq!(parse_age("1mo", today), Some(day(2026, 11, 18)));
        assert_eq!(parse_age("1min", today), None);
    }

    const CYBERJOBS: &str = r#"[
        {"company": "Palo Alto Networks", "role": "Intern - GRC Engineer", "location": "CA (US)", "type": "intern", "category": "GRC & Risk", "clearance": false, "url": "", "source": "Workday", "date_added": "2026-07-12", "closed": true, "closed_date": "2026-12-04"},
        {"company": "Appian", "role": "Information Security Engineer Intern", "location": "McLean, VA", "type": "intern", "category": "Security Engineering", "clearance": false, "url": "https://job-boards.greenhouse.io/appian/jobs/8088496", "source": "Greenhouse", "date_added": "2026-07-27"},
        {"company": "Tanium", "role": "Software Engineering Intern – Summer 2027", "location": "Durham, NC; Emeryville, CA", "type": "intern", "category": "Engineering @ Security Co", "clearance": false, "url": "https://job-boards.greenhouse.io/tanium/jobs/8181017", "source": "Greenhouse", "date_added": "2026-09-10"},
        {"company": "Applied Intuition", "role": "Cybersecurity Software Engineer - New Grad (December 2027)", "location": "Sunnyvale, CA", "type": "newgrad", "category": "Security Engineering", "clearance": false, "url": "https://jobs.ashbyhq.com/applied/a561fff8-aa38-4a5d-8b29-66c191f7328e", "source": "Ashby", "date_added": "2026-09-05"},
        {"company": "Praetorian", "role": "Offensive Security Engineer", "location": "Austin, TX", "type": "earlycareer", "category": "Offensive Security", "clearance": false, "url": "https://www.praetorian.com/careers/?gh_jid=6324471003#job-opening", "source": "Greenhouse", "date_added": "2026-07-12"},
        {"company": "Synthetic Cloud", "role": "Cloud Engineering Intern", "location": "Remote", "type": "INTERN", "category": "Cloud Engineering", "url": "https://jobs.lever.co/synthetic/1", "date_added": "not a date", "closed": true}
    ]"#;

    #[test]
    fn parses_cyberjobs_interns_only() {
        let (p, w) = parse_cyberjobs_json(CYBERJOBS).unwrap();
        assert!(w.is_empty(), "{w:?}");
        let rows: Vec<_> = p.iter().map(|p| p.company.as_str()).collect();
        // The closed row without a URL, the new-grad role and the early-career role are dropped.
        assert_eq!(rows, ["Appian", "Tanium", "Synthetic Cloud"]);
        assert!(p.iter().all(|p| p.source == "cyberjobs"
            && p.is_visible
            && p.source_is_internship
            && p.remote.is_none()));

        let appian = &p[0];
        assert_eq!(appian.title, "Information Security Engineer Intern");
        assert_eq!(appian.url, "https://job-boards.greenhouse.io/appian/jobs/8088496");
        assert_eq!(appian.locations, ["McLean, VA"]);
        assert_eq!(appian.category.as_deref(), Some("Security Engineering"));
        assert_eq!(appian.posted, Some(day(2026, 7, 27)));
        // No season in the title, so the tracker's 2027 cycle applies.
        assert_eq!(appian.seasons, ["2027"]);
        assert!(appian.active);

        let tanium = &p[1];
        assert_eq!(tanium.title, "Software Engineering Intern – Summer 2027");
        assert_eq!(tanium.locations, ["Durham, NC", "Emeryville, CA"]);
        assert!(tanium.seasons.is_empty(), "the title names its season");

        // Synthetic: a closed row that kept its URL stays inactive; a bad date is dropped.
        let closed = &p[2];
        assert!(!closed.active);
        assert!(closed.posted.is_none());
    }

    #[test]
    fn cyberjobs_rows_pass_the_posting_filter() {
        let (p, _) = parse_cyberjobs_json(CYBERJOBS).unwrap();
        let filters = crate::config::FiltersConfig::default();
        let kept: Vec<_> = p
            .iter()
            .filter_map(|p| crate::pipeline::filter::filter_posting(p, &filters).map(|m| (p, m)))
            .map(|(p, m)| (p.company.as_str(), m.normalized_seasons))
            .collect();
        assert_eq!(
            kept,
            [
                ("Appian", vec!["2027".to_string()]),
                ("Tanium", vec!["Summer 2027".to_string()]),
            ]
        );
    }

    #[test]
    fn cyberjobs_drift_warns() {
        assert!(parse_cyberjobs_json(r#"{"listings":[]}"#).is_err());
        assert!(parse_cyberjobs_json("<html>").is_err());
        let (p, w) = parse_cyberjobs_json("[]").unwrap();
        assert!(p.is_empty() && w.is_empty());

        // Renamed keys.
        let (p, w) =
            parse_cyberjobs_json(r#"[{"employer":"A","title":"Intern","level":"intern","link":"https://x.test"}]"#)
                .unwrap();
        assert!(p.is_empty());
        assert_eq!(w.len(), 4, "{w:?}");
        assert!(w.iter().all(|m| m.starts_with("SCHEMA WARNING [cyberjobs]: missing key")));

        // Renamed level values.
        let (p, w) = parse_cyberjobs_json(
            r#"[{"company":"A","role":"Security Intern","type":"internship","url":"https://x.test"}]"#,
        )
        .unwrap();
        assert!(p.is_empty());
        assert_eq!(
            w,
            ["SCHEMA WARNING [cyberjobs]: none of 1 listings has `type` = `intern`"]
        );
    }

    const ZAPPLY: &str = r#"
<img src="images/int-listings.png" alt="Fresh 2027 job listings (under 2 weeks).">

<details>
<summary><h3>💻 <strong>Software Engineering</strong></h3></summary>

| Company | Role | Location | Posted | Visa | **Apply** |
|---------|------|----------|--------|------|----------|
| **Copart** | Software Engineer Intern | Dallas, TX - Headquarters | 13m | ✅ Sponsor | [<img src="images/apply.png" width="100" alt="Apply">](https://copart.wd12.myworkdayjobs.com/Copart/job/Dallas-TX---Headquarters/Software-Engineer-Intern_JR113397?utm_source=zapply) |
| **Boston Dynamics** | Software Intern, Controls — Logistics Robotics, Stretch Team | Waltham | First seen 44m | ✅ Sponsor | [<img src="images/apply.png" width="100" alt="Apply">](https://bostondynamics.wd1.myworkdayjobs.com/Boston_Dynamics/job/Waltham-Office-POST/Software-Intern--Controls---Logistics-Robotics--Stretch-Team_R3549?utm_source=zapply) |
| ↳ | Software Intern, AI/ML — Logistics Robotics, Stretch Team | Waltham | First seen 2d | ✅ Sponsor | [<img src="images/apply.png" width="100" alt="Apply">](https://bostondynamics.wd1.myworkdayjobs.com/Boston_Dynamics/job/Waltham-Office-POST/Software-Intern--AI-ML---Logistics-Robotics--Stretch-Team_R3547?utm_source=zapply) |
| **Braze** | Application Security Intern | New York City | 1h | ✅ Sponsor | [<img src="images/apply.png" width="100" alt="Apply">](https://job-boards.greenhouse.io/braze/jobs/8494675?utm_source=zapply) |
| **Figure AI** | Embedded Software Engineering Intern \[Summer 2027\] | San Jose, CA | 1d | ✅ Sponsor | [<img src="images/apply.png" width="100" alt="Apply">](https://job-boards.greenhouse.io/figureai/jobs/4736969006?utm_source=zapply) |
| **Closed Co** | Software Engineer Intern | Austin, TX | 3d |  | 🔒 |
| ↳ | Backend Intern | Austin, TX | 1w |  | [![Apply](https://img.shields.io/badge/Apply-blue.svg)](https://closed.test/jobs/2) |
| **Badge Co** | Platform Intern | Remote | 1w |  | [![Apply](https://img.shields.io/badge/Apply-blue.svg)](https://badge.test/jobs/1?a=1&amp;b=2) |
| **Image Only** | Cloud Intern | Remote | 1w |  | <img src="https://cdn.test/apply.png"> |
</details>

<details>
<summary><h3>⚙️ <strong>Hardware & Engineering</strong></h3></summary>

| Company | Role | Location | Posted | Visa | **Apply** |
|---------|------|----------|--------|------|----------|
| ↳ | Orphaned continuation | Austin, TX | 1d |  | [<img src="images/apply.png">](https://orphan.test/1) |
| **Planet** | Intern, Geometric Software Engineer | San Francisco, CA | 22h | ✅ Sponsor | [<img src="images/apply.png" width="100" alt="Apply">](https://job-boards.greenhouse.io/planetlabs/jobs/8458485?utm_source=zapply) |
</details>
"#;

    #[test]
    fn parses_zapply_sections() {
        let today = day(2026, 12, 18);
        let (p, w) = parse_zapply_markdown(ZAPPLY, today).unwrap();
        assert!(w.is_empty(), "{w:?}");
        let rows: Vec<_> = p.iter().map(|p| (p.company.as_str(), p.title.as_str())).collect();
        assert_eq!(
            rows,
            [
                ("Copart", "Software Engineer Intern"),
                ("Boston Dynamics", "Software Intern, Controls — Logistics Robotics, Stretch Team"),
                ("Boston Dynamics", "Software Intern, AI/ML — Logistics Robotics, Stretch Team"),
                ("Braze", "Application Security Intern"),
                ("Figure AI", "Embedded Software Engineering Intern [Summer 2027]"),
                // Synthetic: the 🔒 row is skipped but its company carries to the next `↳` row.
                ("Closed Co", "Backend Intern"),
                ("Badge Co", "Platform Intern"),
                ("Planet", "Intern, Geometric Software Engineer"),
            ]
        );
        assert!(p.iter().all(|p| p.source == "zapply"
            && p.active
            && p.is_visible
            && p.source_is_internship
            && p.seasons.is_empty()));

        let copart = &p[0];
        assert_eq!(
            copart.url,
            "https://copart.wd12.myworkdayjobs.com/Copart/job/Dallas-TX---Headquarters/Software-Engineer-Intern_JR113397?utm_source=zapply"
        );
        assert_eq!(copart.locations, ["Dallas, TX - Headquarters"]);
        assert_eq!(copart.posted, Some(today), "13 minutes old");
        assert_eq!(copart.category.as_deref(), Some("Software Engineering"));
        assert_eq!(p[1].posted, Some(today), "First seen 44m");
        assert_eq!(p[2].posted, Some(day(2026, 12, 16)), "First seen 2d");
        assert_eq!(p[3].posted, Some(today), "1h");
        // Badge images are never taken for the apply link.
        assert_eq!(p[5].url, "https://closed.test/jobs/2");
        assert_eq!(p[6].url, "https://badge.test/jobs/1?a=1&b=2");
        assert_eq!(p[6].posted, Some(day(2026, 12, 11)));
        // A new section resets the company and the category.
        assert_eq!(p[7].category.as_deref(), Some("Hardware & Engineering"));
        assert_eq!(
            crate::pipeline::normalize::canonicalize_url(&p[7].url).0,
            "https://boards.greenhouse.io/planetlabs/jobs/8458485",
            "the `utm_source=zapply` tag does not split duplicates"
        );
    }

    #[test]
    fn apply_links_skip_images() {
        for (cell, url) in [
            (r#"[<img src="images/apply.png" alt="Apply">](https://a.test/1)"#, Some("https://a.test/1")),
            ("[![Apply](https://img.shields.io/badge/x.svg)](https://a.test/2)", Some("https://a.test/2")),
            (r#"<a href="https://a.test/3"><img src="https://cdn.test/apply.PNG?v=2"/></a>"#, Some("https://a.test/3")),
            ("[Apply](https://a.test/4)", Some("https://a.test/4")),
            ("![Apply](https://cdn.test/apply.png)", None),
            ("🔒", None),
            ("", None),
        ] {
            assert_eq!(apply_link(cell).as_deref(), url, "{cell}");
        }
    }

    #[test]
    fn zapply_drift_warns() {
        let today = day(2026, 12, 18);
        let header = "| Company | Role | Location | Posted | Visa | **Apply** |\n|---|---|---|---|---|---|";
        for (body, expected) in [
            ("# moved\nsee our site".to_string(), "no markdown table rows"),
            (header.to_string(), "no markdown table rows"),
            (
                format!("{header}\n| **Acme** | Intern | NYC | 1d | | Apply on our site |"),
                "1 table rows but none had",
            ),
            (
                format!("{header}\n| **Acme** | Intern | NYC | yesterday | | [Apply](https://a.test/1) |"),
                "none of 1 postings had a readable age",
            ),
        ] {
            let (_, w) = parse_zapply_markdown(&body, today).unwrap();
            assert_eq!(w.len(), 1, "{w:?}");
            assert!(w[0].starts_with("SCHEMA WARNING [zapply]"), "{w:?}");
            assert!(w[0].contains(expected), "{w:?}");
        }
    }

    const NOTIFY: &str = r#"# Summer 2027 Tech Internships (US)

## Browse 1,516 roles by category

- [Software Engineering](#software-engineering) (720)

## Software Engineering

| Company | Role | Location | Apply | Date Posted |
|---|---|---|---|---|
| **Freddie Mac** | Software Engineering and Data Intern - Summer 2027 | McLean, VA | [Apply](https://freddiemac.wd5.myworkdayjobs.com/External/job/McLean-VA/Software-Engineering-and-Data-Intern---Summer-2027_JR17892) | Dec 14 |
| **Two Six Technologies** | Summer Research Intern | Arlington, VA · Dayton, OH | [Apply](https://job-boards.greenhouse.io/twosixtechnologies/jobs/6288562004) | Dec 14 |
| **Motorola Solutions** | Software Engineer Cybersecurity Services - 2027 Summer Internship | <details><summary>3 locations (remote)</summary>Houston, TX<br>Des Moines, IA<br>Newark, NJ</details> | [Apply](https://motorolasolutions.wd5.myworkdayjobs.com/Careers/job/Missouri-US-Offsite/Software-Engineer-Cybersecurity-Services---2027-Summer-Internship_R70364-1) | Dec 11 |
| **T-Mobile** | Summer 2027 Software Engineering Intern | <details><summary>4 locations</summary>Atlanta, GA<br>Bellevue, WA<br>Overland Park, KS<br>Frisco, TX</details> | [Apply](https://tmobile.wd1.myworkdayjobs.com/External/job/Atlanta-Georgia/Summer-2027-Software-Engineering-Intern_REQ383437) | Nov 23 |
| ↳ | Summer 2027 Database Platform Engineering Site Reliability Engineering \| SRE\| Internship | Atlanta, GA | [Apply](https://tmobile.wd1.myworkdayjobs.com/External/job/Atlanta-Georgia/Summer-2027-Database-Platform-Engineering-Site-Reliability-Engineering---SRE--Internship_REQ380920) | Nov 23 |
| **Lifeway** | Summer Internship | Front-End Engineer | Remote | [Apply](https://hq-lifeway.icims.com/jobs/27216/job) | 2026-11-22 |
| **Closed Co** | Software Intern | Austin, TX | 🔒 | Nov 1 |

## Cybersecurity & IT

| Company | Role | Location | Apply | Date Posted |
|---|---|---|---|---|
| ↳ | Orphaned continuation | Austin, TX | [Apply](https://orphan.test/1) | Dec 13 |
| **School Specialty, LLC** | IT Internship (Technical Support Focus) Summer 2027 (Onsite- Greenville WI) | Greenville, WI | [Apply](https://secure3.saashr.com/ta/6057880.careers?ShowJob=621276058) | Dec 13 |

## Product Management & UX Design

| Company | Role | Location | Apply | Date Posted |
|---|---|---|---|---|
| **Hyundai Motor America** | GDC - CMF Design Intern (Internship - Summer 2027) | El Segundo, CA | [Apply](https://careers-americas.hyundai.com/hatci/job/El-Segundo-GDC-CMF-Design-Intern-%28Internship-Summer-2027%29-CA-90245/1458245200/) | Dec 14 |

## How this list works

Every Apply link goes to the employer's own posting.
"#;

    #[test]
    fn parses_notify_sections() {
        let today = day(2026, 12, 18);
        let (p, w) = parse_notify_markdown(NOTIFY, today).unwrap();
        assert!(w.is_empty(), "{w:?}");
        let rows: Vec<_> = p
            .iter()
            .map(|p| (p.company.as_str(), p.category.as_deref().unwrap_or("")))
            .collect();
        assert_eq!(
            rows,
            [
                ("Freddie Mac", "Software"),
                ("Two Six Technologies", "Software"),
                ("Motorola Solutions", "Software"),
                ("T-Mobile", "Software"),
                ("T-Mobile", "Software"),
                ("Lifeway", "Software"),
                ("School Specialty, LLC", "Cybersecurity"),
                ("Hyundai Motor America", "Product"),
            ]
        );
        assert!(p.iter().all(|p| p.source == "notify"
            && p.active
            && p.is_visible
            && p.source_is_internship
            && p.seasons == ["Summer 2027"]
            && p.posted.is_some()));

        assert_eq!(p[0].title, "Software Engineering and Data Intern - Summer 2027");
        assert_eq!(p[0].locations, ["McLean, VA"]);
        assert_eq!(p[0].posted, Some(day(2026, 12, 14)));
        assert_eq!(p[0].remote, None);
        assert_eq!(p[1].locations, ["Arlington, VA", "Dayton, OH"]);
        assert_eq!(p[2].locations, ["Houston, TX", "Des Moines, IA", "Newark, NJ"]);
        assert_eq!(p[2].remote, Some(true), "`(remote)` in the summary");
        assert_eq!(p[3].locations.len(), 4);
        assert_eq!(p[3].remote, None);
        assert_eq!(
            p[4].title,
            "Summer 2027 Database Platform Engineering Site Reliability Engineering | SRE| Internship"
        );
        assert_eq!(p[4].posted, Some(day(2026, 11, 23)));
        // Synthetic: an unescaped `|` splits the title cell; the apply link anchors the columns.
        assert_eq!(p[5].title, "Summer Internship | Front-End Engineer");
        assert_eq!(p[5].locations, ["Remote"]);
        assert_eq!(p[5].url, "https://hq-lifeway.icims.com/jobs/27216/job");
        assert_eq!(p[5].posted, Some(day(2026, 11, 22)), "ISO date");
        assert_eq!(
            p[7].url,
            "https://careers-americas.hyundai.com/hatci/job/El-Segundo-GDC-CMF-Design-Intern-%28Internship-Summer-2027%29-CA-90245/1458245200/"
        );
    }

    #[test]
    fn notify_categories_drive_the_role_filter() {
        let (p, _) = parse_notify_markdown(NOTIFY, day(2026, 12, 18)).unwrap();
        let filters = crate::config::FiltersConfig::default();
        let kept: Vec<_> = p
            .iter()
            .filter(|p| crate::pipeline::filter::filter_posting(p, &filters).is_some())
            .map(|p| p.company.as_str())
            .collect();
        // The research role, the IT help-desk role and the Product design role are dropped.
        assert!(kept.contains(&"Freddie Mac") && kept.contains(&"T-Mobile"), "{kept:?}");
        for dropped in ["Two Six Technologies", "School Specialty, LLC", "Hyundai Motor America"] {
            assert!(!kept.contains(&dropped), "{dropped} in {kept:?}");
        }
    }

    #[test]
    fn notify_drift_warns() {
        let today = day(2026, 12, 18);
        let header = "| Company | Role | Location | Apply | Date Posted |\n|---|---|---|---|---|";
        for (body, expected) in [
            ("# moved\nsee our site".to_string(), "no markdown table rows"),
            (format!("## Software Engineering\n{header}"), "no markdown table rows"),
            (
                format!("## Software Engineering\n{header}\n| **Acme** | Intern | NYC | Apply on site | Dec 1 |"),
                "1 table rows but none had",
            ),
            (
                format!("## Software Engineering\n{header}\n| **Acme** | Intern | NYC | [Apply](https://a.test/1) | last week |"),
                "none of 1 postings had a readable Date Posted",
            ),
            (
                format!("## Engineering Roles\n{header}\n| **Acme** | Intern | NYC | [Apply](https://a.test/1) | Dec 1 |"),
                "none of 1 postings sat under a known",
            ),
        ] {
            let (_, w) = parse_notify_markdown(&body, today).unwrap();
            assert_eq!(w.len(), 1, "{w:?}");
            assert!(w[0].starts_with("SCHEMA WARNING [notify]"), "{w:?}");
            assert!(w[0].contains(expected), "{w:?}");
        }
    }
}
