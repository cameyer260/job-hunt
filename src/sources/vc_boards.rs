//! VC portfolio job boards: Getro (`__NEXT_DATA__`), Consider (CSRF session), and SSR HTML.
//!
//! Fetch complete search results where supported. Partial boards protect previously saved roles.

use super::pages::Pages;
use crate::config::{ConsiderBoardConfig, GetroBoardConfig, SsrBoardConfig, VcBoardsConfig};
use crate::http::HttpClient;
use crate::models::{CompanyMeta, RawPosting, SourceResult, SourceStatus};
use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, Days, NaiveDate, Utc};
use futures::future::{join_all, BoxFuture, FutureExt};
use regex::Regex;
use reqwest::header::{CONTENT_TYPE, ORIGIN, REFERER};
use scraper::{ElementRef, Html, Selector};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::LazyLock;
use std::time::Instant;
use url::Url;

#[derive(Debug, Default)]
pub struct VcFetchOutput {
    pub postings: Vec<RawPosting>,
    pub companies: Vec<CompanyMeta>,
    pub results: Vec<SourceResult>,
}

fn text(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn non_empty(s: String) -> Option<String> {
    Some(s).filter(|s| !s.is_empty())
}

/// Strings, or objects carrying a `name`.
fn names(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| match item {
            Value::String(s) => non_empty(s.trim().to_string()),
            other => non_empty(text(other, "name")),
        })
        .collect()
}

/// Unix seconds, unix milliseconds, or an ISO-8601 string.
fn any_date(v: Option<&Value>) -> Option<NaiveDate> {
    match v? {
        Value::Number(n) => {
            let raw = n.as_i64().filter(|n| *n > 0)?;
            let secs = if raw > 100_000_000_000 {
                raw / 1000
            } else {
                raw
            };
            DateTime::<Utc>::from_timestamp(secs, 0).map(|d| d.date_naive())
        }
        Value::String(s) => NaiveDate::parse_from_str(s.get(..10)?, "%Y-%m-%d").ok(),
        _ => None,
    }
}

fn domain_of(url_or_domain: &str) -> Option<String> {
    let s = url_or_domain.trim();
    let full = if s.contains("://") {
        s.to_string()
    } else {
        format!("https://{s}")
    };
    let host = Url::parse(&full).ok()?.host_str()?.to_ascii_lowercase();
    non_empty(host.trim_start_matches("www.").to_string())
}

fn push_company(companies: &mut Vec<CompanyMeta>, seen: &mut HashSet<String>, meta: CompanyMeta) {
    if seen.insert(meta.name.to_ascii_lowercase()) {
        companies.push(meta);
    }
}

static NEXT_DATA: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)<script[^>]*\bid="__NEXT_DATA__"[^>]*>(.*?)</script>"#).unwrap()
});

pub fn parse_getro_html(
    board_name: &str,
    html: &str,
) -> Result<(Vec<RawPosting>, Vec<CompanyMeta>, Vec<String>)> {
    let source = format!("getro:{board_name}");
    let schema_warning = |what: &str| {
        Ok((
            Vec::new(),
            Vec::new(),
            vec![format!("SCHEMA WARNING [{source}]: missing {what}")],
        ))
    };
    let Some(caps) = NEXT_DATA.captures(html) else {
        return schema_warning("<script id=\"__NEXT_DATA__\">");
    };
    let data: Value = serde_json::from_str(&caps[1])
        .with_context(|| format!("SCHEMA WARNING [{source}]: __NEXT_DATA__ is not valid JSON"))?;
    let Some(jobs_state) = data.pointer("/props/pageProps/initialState/jobs") else {
        return schema_warning("props.pageProps.initialState.jobs");
    };
    let Some(found) = jobs_state.get("found").and_then(Value::as_array) else {
        return schema_warning("props.pageProps.initialState.jobs.found");
    };

    let (postings, companies, mut warnings) = getro_rows(board_name, found, None);
    if let Some(total) = jobs_state.get("total").and_then(Value::as_u64) {
        if total > found.len() as u64 {
            warnings.push(format!(
                "[{source}]: first page only ({} of {total} jobs)",
                found.len()
            ));
        }
    }
    Ok((postings, companies, warnings))
}

fn getro_rows(board_name: &str, found: &[Value], base: Option<&Url>) -> BoardData {
    let source = format!("getro:{board_name}");
    let mut postings = Vec::new();
    let mut companies = Vec::new();
    let mut seen = HashSet::new();
    for job in found {
        let org = &job["organization"];
        let company = text(org, "name");
        let title = text(job, "title");
        let url = non_empty(text(job, "url"))
            .or_else(|| {
                // Some jobs only have the Getro-hosted listing, with no external apply URL.
                let mut url = base?.clone();
                url.set_query(None);
                url.set_fragment(None);
                let org_slug = non_empty(text(org, "slug"))?;
                let slug = non_empty(text(job, "slug"))?;
                url.path_segments_mut().ok()?.clear().extend([
                    "companies",
                    &org_slug,
                    "jobs",
                    &slug,
                ]);
                Some(url.into())
            })
            .unwrap_or_default();
        if company.is_empty() || title.is_empty() || url.is_empty() {
            continue;
        }
        let locations = [
            "locations",
            "locationDetails",
            "searchableLocations",
            "location_details",
            "searchable_locations",
        ]
        .iter()
        .map(|k| names(job.get(k)))
        .find(|l| !l.is_empty())
        .unwrap_or_default();
        let remote = match text(
            job,
            if job.get("work_mode").is_some() {
                "work_mode"
            } else {
                "workMode"
            },
        )
        .as_str()
        {
            "remote" => Some(true),
            "on_site" | "hybrid" => Some(false),
            _ => None,
        };
        let website = non_empty(text(org, "website"));
        let domain = non_empty(text(org, "domain"))
            .or_else(|| website.clone())
            .and_then(|d| domain_of(&d));
        // Getro usually sends `headCount` as a small size-bucket code (e.g. 3), not a number of
        // people. Only values too large to be a code are treated as a real headcount.
        let staff_count = org
            .get("headCount")
            .or_else(|| org.get("head_count"))
            .and_then(Value::as_u64)
            .filter(|n| *n > 10)
            .and_then(|n| u32::try_from(n).ok());
        push_company(
            &mut companies,
            &mut seen,
            CompanyMeta {
                name: company.clone(),
                domain,
                website,
                staff_count,
                stage: non_empty(text(org, "stage")),
                source: source.clone(),
                ..Default::default()
            },
        );
        postings.push(RawPosting {
            source: source.clone(),
            source_id: job.get("id").and_then(Value::as_u64).map(|i| i.to_string()),
            company,
            title,
            locations,
            remote,
            posted: any_date(job.get("createdAt").or_else(|| job.get("created_at"))),
            url,
            active: true,
            is_visible: true,
            ..Default::default()
        });
    }

    let mut warnings = Vec::new();
    if !found.is_empty() && postings.is_empty() {
        warnings.push(format!(
            "SCHEMA WARNING [{source}]: {} jobs lack `title`/`url`/`organization.name`",
            found.len()
        ));
    }
    (postings, companies, warnings)
}

pub fn parse_consider_csrf(html: &str) -> Option<String> {
    static CSRF: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#""csrfToken"\s*:\s*"([^"]+)""#).unwrap());
    CSRF.captures(html).map(|c| c[1].to_string())
}

/// An unknown board id returns an empty result rather than an error, so compare it with the id
/// the board's own page declares.
fn consider_board_mismatch(html: &str, configured: &str) -> Option<String> {
    static BOARD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#""board"\s*:\s*\{\s*"id"\s*:\s*"([^"]+)""#).unwrap());
    let actual = BOARD.captures(html)?[1].to_string();
    (actual != configured).then_some(actual)
}

pub fn parse_consider_jobs_json(
    board_name: &str,
    body: &str,
) -> Result<(Vec<RawPosting>, Vec<CompanyMeta>, Vec<String>)> {
    let source = format!("consider:{board_name}");
    let root: Value = serde_json::from_str(body)
        .with_context(|| format!("{source}: search response is not valid JSON"))?;
    let Some(jobs) = root.get("jobs").and_then(Value::as_array) else {
        return Ok((
            Vec::new(),
            Vec::new(),
            vec![format!("SCHEMA WARNING [{source}]: missing `jobs` array")],
        ));
    };

    let (postings, companies, mut warnings) = consider_rows(board_name, jobs);
    if let Some(total) = root.get("total").and_then(Value::as_u64) {
        if total > jobs.len() as u64 {
            warnings.push(format!(
                "[{source}]: first page only ({} of {total} jobs)",
                jobs.len()
            ));
        }
    }
    Ok((postings, companies, warnings))
}

fn consider_rows(board_name: &str, jobs: &[Value]) -> BoardData {
    let source = format!("consider:{board_name}");
    let mut postings = Vec::new();
    let mut companies = Vec::new();
    let mut seen = HashSet::new();
    for job in jobs {
        let company = text(job, "companyName");
        let title = text(job, "title");
        let url = non_empty(text(job, "applyUrl")).unwrap_or_else(|| text(job, "url"));
        if company.is_empty() || title.is_empty() || url.is_empty() {
            continue;
        }
        let domain = non_empty(text(job, "companyDomain")).and_then(|d| domain_of(&d));
        push_company(
            &mut companies,
            &mut seen,
            CompanyMeta {
                name: company.clone(),
                website: domain.as_ref().map(|d| format!("https://{d}")),
                domain,
                staff_count: job
                    .get("companyStaffCount")
                    .and_then(Value::as_u64)
                    .and_then(|n| u32::try_from(n).ok()),
                source: source.clone(),
                ..Default::default()
            },
        );
        postings.push(RawPosting {
            source: source.clone(),
            source_id: non_empty(text(job, "jobId")),
            company,
            title,
            locations: names(job.get("locations")),
            remote: job.get("remote").and_then(Value::as_bool),
            posted: any_date(job.get("timeStamp")).or_else(|| any_date(job.get("createdAt"))),
            url,
            active: true,
            is_visible: true,
            ..Default::default()
        });
    }

    let mut warnings = Vec::new();
    if !jobs.is_empty() && postings.is_empty() {
        warnings.push(format!(
            "SCHEMA WARNING [{source}]: {} jobs lack `title`/`companyName`/`applyUrl`",
            jobs.len()
        ));
    }
    (postings, companies, warnings)
}

fn selector(css: &str) -> Selector {
    Selector::parse(css).expect("static CSS selector")
}

fn element_text(el: ElementRef) -> String {
    el.text()
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn child_elements<'a>(
    el: ElementRef<'a>,
    tag: &'static str,
) -> impl Iterator<Item = ElementRef<'a>> {
    el.children()
        .filter_map(ElementRef::wrap)
        .filter(move |c| c.value().name() == tag)
}

fn external_link(card: ElementRef, board_host: Option<&str>) -> Option<String> {
    card.select(&selector(r#"a[target="_blank"][href^="http"]"#))
        .filter_map(|a| a.value().attr("href"))
        .find(|href| {
            Url::parse(href)
                .ok()
                .is_some_and(|u| u.host_str() != board_host)
        })
        .map(str::to_string)
}

/// "Today", "1 day ago", "3 weeks ago", "Posted 9 days ago".
fn relative_age(label: &str, today: NaiveDate) -> Option<NaiveDate> {
    static AGE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(?:posted\s+)?(\d+|an?)\+?\s*(minute|hour|day|week|month|year)s?\s+ago$")
            .unwrap()
    });
    let label = label.trim();
    let lower = label.to_ascii_lowercase();
    if lower.ends_with("today") {
        return Some(today);
    }
    if lower.ends_with("yesterday") {
        return today.pred_opt();
    }
    let caps = AGE.captures(label)?;
    let n: u64 = caps[1].parse().unwrap_or(1);
    let unit = match caps[2].to_ascii_lowercase().as_str() {
        "day" => 1,
        "week" => 7,
        "month" => 30,
        "year" => 365,
        _ => 0,
    };
    today.checked_sub_days(Days::new(n.checked_mul(unit)?))
}

struct Card {
    company: String,
    title: String,
    href: String,
    apply: Option<String>,
    locations: Vec<String>,
    remote: Option<bool>,
    posted: Option<NaiveDate>,
}

/// Detect compensation metadata spans like `$150`, `$120k - $150k`, or `USD 85 (Hourly PhD Pay)`
/// so they are skipped before picking the card's location span.
fn is_a16z_compensation(text: &str) -> bool {
    if text.contains(['$', '€', '£', '¥']) {
        return true;
    }
    let upper = text.trim().to_ascii_uppercase();
    for code in ["USD ", "EUR ", "GBP ", "CAD ", "AUD ", "CHF ", "INR "] {
        if upper.starts_with(code) {
            return true;
        }
    }
    false
}

/// a16z layout: `<article>` with a company link (`/jobs/{co}` or `/company/{co}`), `<h2><a>` title,
/// then a metadata row.
fn a16z_cards(doc: &Html, board_host: Option<&str>) -> Vec<Card> {
    static COMPANY_HREF: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^/(?:jobs|company)/[^/?#]+/?$").unwrap());
    let article = selector("article");
    let title_link = selector(r#"h2 a[href*="/jobs/"]"#);
    let any_link = selector("a[href]");
    let time = selector("time[datetime]");

    doc.select(&article)
        .filter_map(|card| {
            let link = card.select(&title_link).next()?;
            let company = card
                .select(&any_link)
                .filter(|a| COMPANY_HREF.is_match(a.value().attr("href").unwrap_or_default()))
                .map(element_text)
                .find(|t| !t.is_empty())?;
            // The row right after the <h2> holds location, then compensation and/or age.
            let meta_row = card.select(&selector("h2 + div")).next();
            let details: Vec<String> = meta_row
                .map(|row| {
                    child_elements(row, "span")
                        .filter(|s| s.select(&time).next().is_none())
                        .map(|s| element_text(s).trim_start_matches('·').trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            let locations: Vec<String> = details
                .into_iter()
                .filter(|s| !is_a16z_compensation(s))
                .take(1)
                .collect();
            let posted = card
                .select(&time)
                .next()
                .and_then(|t| t.value().attr("datetime"))
                .and_then(|d| NaiveDate::parse_from_str(d.get(..10)?, "%Y-%m-%d").ok());
            Some(Card {
                company,
                title: element_text(link),
                href: link.value().attr("href")?.to_string(),
                apply: external_link(card, board_host),
                remote: locations
                    .iter()
                    .any(|l| l.to_ascii_lowercase().contains("remote"))
                    .then_some(true),
                locations,
                posted,
            })
        })
        .collect()
}

/// Greylock layout: `<li>` with title link, uppercase company span, detail spans, external apply.
fn greylock_cards(doc: &Html, board_host: Option<&str>, today: NaiveDate) -> Vec<Card> {
    let title_link = selector(r#"a[href*="/jobs/portfolio-jobs/?"][href*="job="]"#);
    let company_span = selector(r#"span[class*="uppercase"]"#);
    let detail_span = selector("div > div > span");

    let list = doc
        .select(&selector("ul[aria-busy]"))
        .next_back()
        .unwrap_or_else(|| doc.root_element());
    list.select(&title_link)
        .filter_map(|link| {
            // The enclosing <li> is the card; the apply link sits outside the title's own <div>.
            let card = link
                .ancestors()
                .filter_map(ElementRef::wrap)
                .find(|a| a.value().name() == "li")?;
            let company = element_text(card.select(&company_span).next()?);
            let mut locations = Vec::new();
            let mut remote = None;
            let mut posted = None;
            for (i, span) in card.select(&detail_span).enumerate() {
                let value = element_text(span);
                if let Some(date) = relative_age(&value, today) {
                    posted = Some(date);
                } else if value.eq_ignore_ascii_case("remote") {
                    remote = Some(true);
                } else if i == 0 && !value.is_empty() {
                    locations.push(value);
                }
            }
            if remote == Some(true) && locations.is_empty() {
                locations.push("Remote".to_string());
            }
            Some(Card {
                company,
                title: element_text(link),
                href: link.value().attr("href")?.to_string(),
                apply: external_link(card, board_host),
                locations,
                remote,
                posted,
            })
        })
        .collect()
}

pub fn parse_ssr_board_html(
    board_name: &str,
    base_url: &str,
    html: &str,
) -> Result<(Vec<RawPosting>, Vec<String>)> {
    let source = format!("ssr:{board_name}");
    let base =
        Url::parse(base_url).map_err(|e| anyhow!("{source}: bad base URL `{base_url}`: {e}"))?;
    let doc = Html::parse_document(html);
    let today = chrono::Local::now().date_naive();

    // Try both layouts so a renamed or redirected board still parses.
    let mut cards = greylock_cards(&doc, base.host_str(), today);
    if cards.is_empty() {
        cards = a16z_cards(&doc, base.host_str());
    }

    let mut seen = HashSet::new();
    let postings: Vec<RawPosting> = cards
        .into_iter()
        .filter(|c| !c.company.is_empty() && !c.title.is_empty())
        .filter_map(|c| {
            let url = match c.apply {
                Some(external) => external,
                None => base.join(&c.href).ok()?.to_string(),
            };
            seen.insert(url.clone()).then(|| RawPosting {
                source: source.clone(),
                company: c.company,
                title: c.title,
                locations: c.locations,
                remote: c.remote,
                posted: c.posted,
                url,
                active: true,
                is_visible: true,
                ..Default::default()
            })
        })
        .collect();

    let mut warnings = Vec::new();
    if postings.is_empty() {
        let hint = if html.contains("self.__next_f") {
            " (page is a Next.js RSC payload without server-rendered cards)"
        } else {
            ""
        };
        warnings.push(format!(
            "SCHEMA WARNING [{source}]: 0 job cards found in HTML{hint}"
        ));
    }
    Ok((postings, warnings))
}

type BoardData = (Vec<RawPosting>, Vec<CompanyMeta>, Vec<String>);
type BoardError = (Option<u16>, String);

fn ensure_success(status: u16, url: &str) -> Result<(), BoardError> {
    if (200..300).contains(&status) {
        Ok(())
    } else {
        Err((Some(status), format!("HTTP {status} from {url}")))
    }
}

fn getro_search(html: &str, url: &str) -> Option<(String, String)> {
    let data: Value = serde_json::from_str(NEXT_DATA.captures(html)?.get(1)?.as_str()).ok()?;
    let network = data.pointer("/props/pageProps/network/id")?;
    let id = network
        .as_u64()
        .or_else(|| network.as_str()?.parse().ok())?;
    let query = Url::parse(url)
        .ok()?
        .query_pairs()
        .find(|(k, _)| k == "q")
        .map(|(_, v)| v.into_owned())
        .unwrap_or_default();
    Some((
        format!("https://api.getro.com/api/v2/collections/{id}/search/jobs"),
        query,
    ))
}

const GETRO_SIZE: usize = 50;

/// A tie in Getro's ordering can put the last result of one page at the top
/// of the next, hiding another ID. Pick a legal page size with that boundary
/// near its center, so both sides are returned by one request.
fn getro_overlap(boundary: usize) -> (usize, usize) {
    let size = (GETRO_SIZE / 2..GETRO_SIZE)
        .max_by_key(|size| {
            let left = boundary % size;
            left.min(size - left)
        })
        .unwrap();
    (boundary / size, size)
}

async fn getro_page(
    http: &HttpClient,
    url: &str,
    query: &str,
    page: usize,
    size: usize,
) -> Result<Value, BoardError> {
    // Public Load more search. The API ignores hitsPerPage and accepts hits_per_page up to 50.
    let body = json!({"hits_per_page": size, "page": page, "query": query,
        "filters": {"q": query, "page": page}});
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::ACCEPT,
        reqwest::header::HeaderValue::from_static("application/json"),
    );
    let mut response = http
        .post_json_with_headers(url, &body, headers.clone())
        .await;
    if response
        .as_ref()
        .map_or(true, |r| matches!(r.status, 502..=504))
    {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        response = http.post_json_with_headers(url, &body, headers).await;
    }
    let resp = response.map_err(|e| (None, format!("{e:#}")))?;
    ensure_success(resp.status, url)?;
    let mut json: Value =
        serde_json::from_str(&resp.body).map_err(|e| (Some(resp.status), e.to_string()))?;
    if !json["results"]["jobs"].is_array() {
        return Err((
            Some(resp.status),
            "missing results.jobs in Getro search".into(),
        ));
    }
    Ok(json["results"].take())
}

/// Record one Getro search page and return true when another is needed. `Pages`
/// decides where the list ends, allowing for jobs that expire mid-scan, so any
/// short page before that end is truncation.
fn push_getro_page(
    pages: &mut Pages,
    rows: Vec<RawPosting>,
    raw_count: usize,
    total: Option<usize>,
) -> bool {
    if !pages.push(rows, raw_count, total) {
        return false;
    }
    if raw_count != GETRO_SIZE {
        pages.interrupted("unexpected Getro page size");
        return false;
    }
    true
}

async fn load_getro(http: &HttpClient, board: &GetroBoardConfig) -> Result<BoardData, BoardError> {
    let resp = http
        .get_cached(&board.url)
        .await
        .map_err(|e| (None, format!("{e:#}")))?;
    ensure_success(resp.status, &board.url)?;
    let base = Url::parse(&resp.final_url).ok();
    let fallback = || {
        parse_getro_html(&board.name, &resp.body).map_err(|e| (Some(resp.status), format!("{e:#}")))
    };
    let Some((url, query)) = getro_search(&resp.body, &board.url) else {
        return fallback();
    };
    let mut pages = Pages::default();
    let mut companies = Vec::new();
    let mut seen = HashSet::new();
    let mut recovered = 0;
    for page in 0usize.. {
        let data = match getro_page(http, &url, &query, page, GETRO_SIZE).await {
            Ok(data) => data,
            Err((_, reason)) if page == 0 => {
                let (rows, companies, mut warnings) = fallback()?;
                warnings.push(format!("Getro search unavailable, using HTML: {reason}"));
                return Ok((rows, companies, warnings));
            }
            Err((_, reason)) => {
                pages.interrupted(reason);
                break;
            }
        };
        let jobs = data["jobs"].as_array().expect("checked in getro_page");
        let total = data["count"].as_u64().map(|n| n as usize);
        let (mut rows, mut meta, warnings) = getro_rows(&board.name, jobs, base.as_ref());
        if pages.has_overlap(&rows, jobs.len()) {
            let (index, size) = getro_overlap(pages.offset);
            if let Ok(extra) = getro_page(http, &url, &query, index, size).await {
                if extra["count"] == data["count"] {
                    let (candidates, more, _) = getro_rows(
                        &board.name,
                        extra["jobs"].as_array().unwrap(),
                        base.as_ref(),
                    );
                    let count = pages.recover_boundary(&mut rows, candidates);
                    if count > 0 {
                        recovered += count;
                        meta.extend(more);
                    }
                } else {
                    pages.interrupted("Getro result count changed during pagination");
                }
            }
        }
        for m in meta {
            push_company(&mut companies, &mut seen, m);
        }
        pages.warnings.extend(warnings);
        if !push_getro_page(&mut pages, rows, jobs.len(), total) {
            break;
        }
        if page % 50 == 0 {
            eprintln!(
                "Getro {}: {} of {} jobs",
                board.name, pages.offset, data["count"]
            );
        }
    }
    if recovered > 0 {
        eprintln!(
            "Getro {}: recovered {recovered} distinct results at page boundaries",
            board.name
        );
    }
    Ok((pages.rows, companies, pages.warnings))
}

async fn load_consider(
    http: &HttpClient,
    board: &ConsiderBoardConfig,
) -> Result<BoardData, BoardError> {
    let transport = |e: reqwest::Error| (e.status().map(|s| s.as_u16()), e.to_string());
    let host = board.host.trim_end_matches('/');
    let jobs_url = format!("{host}/jobs");
    // The CSRF token is bound to session cookies, so each board gets its own cookie jar.
    let client = http
        .new_session_client()
        .map_err(|e| (None, format!("{e:#}")))?;

    http.throttle_host(&jobs_url).await;
    let page = client.get(&jobs_url).send().await.map_err(transport)?;
    ensure_success(page.status().as_u16(), &jobs_url)?;
    let html = page.text().await.map_err(transport)?;
    let token = parse_consider_csrf(&html).ok_or_else(|| {
        (
            Some(200),
            format!(
                "SCHEMA WARNING [consider:{}]: missing window.serverInitialData.csrfToken",
                board.name
            ),
        )
    })?;

    let search_url = format!("{host}/api-boards/search-jobs");
    let mut body = json!({
        "meta": {"size": 100},
        "board": {"id": board.board_id, "isParent": true},
        "query": {"titlePrefix": "intern"},
        "grouped": false
    });
    let mut pages = Pages::default();
    let mut companies = Vec::new();
    let mut seen = HashSet::new();
    let mut cursors = HashSet::new();
    loop {
        let result = async {
            http.throttle_host(&search_url).await;
            let resp = client
                .post(&search_url)
                .header("X-CSRF-Token", &token)
                .header(ORIGIN, host)
                .header(REFERER, &jobs_url)
                .header(CONTENT_TYPE, "application/json")
                .json(&body)
                .send()
                .await
                .map_err(transport)?;
            let status = resp.status().as_u16();
            ensure_success(status, &search_url)?;
            resp.json::<Value>().await.map_err(transport)
        }
        .await;
        let root = match result {
            Ok(data) => data,
            Err(e) if pages.offset == 0 => return Err(e),
            Err((_, reason)) => {
                pages.interrupted(reason);
                break;
            }
        };
        let Some(jobs) = root["jobs"].as_array() else {
            pages.interrupted("SCHEMA WARNING: missing jobs array");
            break;
        };
        let (rows, meta, warnings) = consider_rows(&board.name, jobs);
        for m in meta {
            push_company(&mut companies, &mut seen, m);
        }
        pages.warnings.extend(warnings);
        if !pages.push(rows, jobs.len(), root["total"].as_u64().map(|n| n as usize)) {
            break;
        }
        let sequence = text(&root["meta"], "sequence");
        if sequence.is_empty() || !cursors.insert(sequence.clone()) {
            pages.interrupted("missing or repeated Consider continuation");
            break;
        }
        body["meta"]["sequence"] = Value::String(sequence);
    }
    if pages.rows.is_empty() {
        if let Some(actual) = consider_board_mismatch(&html, &board.board_id) {
            pages.warnings.push(format!(
                "SCHEMA WARNING [consider:{}]: 0 jobs, configured board_id `{}` but the page declares `{actual}`",
                board.name, board.board_id
            ));
        }
    }
    Ok((pages.rows, companies, pages.warnings))
}

// Greylock streams a first-page placeholder before the real list. Use the last
// navigation and its current/last page numbers, never the placeholder's Next link.
fn greylock_page(html: &str) -> Option<(usize, usize)> {
    static PAGE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"Page\s*(\d+)\s*of\s*(\d+)").unwrap());
    let doc = Html::parse_document(html);
    let nav = doc
        .select(&selector(r#"nav[aria-label="Pagination"]"#))
        .next_back()?;
    let label = element_text(nav.select(&selector("span.sr-only")).next()?);
    let pair = PAGE.captures(&label)?;
    Some((pair[1].parse().ok()?, pair[2].parse().ok()?))
}

/// The React error digest when a streamed Suspense boundary failed on the server.
///
/// Greylock renders the live list inside such a boundary. When its job backend fails
/// (seen on every page past 1 and every filtered view in Dec 2026, in Chromium too),
/// React streams `$RX("B:n","<digest>")` plus an `E{"digest":..}` flight row instead.
/// Only the static first-page placeholder is left, which reads as "Page 1 of N".
fn next_stream_error(html: &str) -> Option<String> {
    static RX: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"\$RX\("[^"]*"(?:\s*,\s*"([^"]*)")?"#).unwrap());
    static FLIGHT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#":E\{\\?"digest\\?":\\?"([^"\\]+)"#).unwrap());
    let caps = RX.captures(html).or_else(|| FLIGHT.captures(html))?;
    let digest = caps.get(1).map(|m| m.as_str()).filter(|d| !d.is_empty());
    Some(digest.unwrap_or("unknown").to_string())
}

enum GreylockPage {
    Live(crate::http::FetchResponse),
    /// The server streamed an error instead of the requested page (digest).
    ServerError(String),
    /// A different page than requested, e.g. the list changed mid-scan.
    Mismatch(Option<(usize, usize)>),
}

/// Fetch one Greylock page. A server render failure is retried once so a single
/// glitch does not cut the scan short.
async fn greylock_fetch(
    http: &HttpClient,
    url: &str,
    page: usize,
    last: usize,
) -> Result<GreylockPage, String> {
    let mut attempt = 0;
    loop {
        let response = http.get_cached(url).await.map_err(|e| format!("{e:#}"))?;
        if !(200..300).contains(&response.status) {
            return Err(format!("HTTP {}", response.status));
        }
        // Accept the live list for the requested page even if an unrelated widget errored.
        let found = greylock_page(&response.body);
        if found == Some((page, last)) {
            return Ok(GreylockPage::Live(response));
        }
        match next_stream_error(&response.body) {
            Some(_) if attempt == 0 => attempt += 1,
            Some(digest) => return Ok(GreylockPage::ServerError(digest)),
            None => return Ok(GreylockPage::Mismatch(found)),
        }
    }
}

async fn greylock_pages(
    http: &HttpClient,
    name: &str,
    first: &crate::http::FetchResponse,
) -> Result<BoardData, BoardError> {
    let (mut rows, mut warnings) = parse_ssr_board_html(name, &first.final_url, &first.body)
        .map_err(|e| (Some(first.status), e.to_string()))?;
    let Some((1, last)) = greylock_page(&first.body) else {
        warnings.push("Greylock pagination missing or unexpected first page".into());
        return Ok((rows, vec![], warnings));
    };
    let mut seen: HashSet<_> = rows.iter().map(|r| r.url.clone()).collect();
    let mut url = Url::parse(&first.final_url).map_err(|e| (None, e.to_string()))?;
    let query: Vec<_> = url
        .query_pairs()
        .filter(|(k, _)| k != "page")
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    for page in 2..=last {
        url.query_pairs_mut()
            .clear()
            .extend_pairs(&query)
            .append_pair("page", &page.to_string());
        let response = match greylock_fetch(http, url.as_str(), page, last).await {
            Ok(GreylockPage::Live(response)) => response,
            Ok(GreylockPage::ServerError(digest)) => {
                let kept = match page - 1 {
                    1 => "page 1".to_string(),
                    n => format!("pages 1-{n}"),
                };
                warnings.push(format!(
                    "Greylock page {page}/{last}: greylock.com's server failed to render the job \
                     list (upstream site error, digest {digest}); kept {} jobs from {kept}",
                    rows.len()
                ));
                break;
            }
            Ok(GreylockPage::Mismatch(found)) => {
                let got = found.map_or("no pagination".to_string(), |(p, n)| {
                    format!("page {p}/{n}")
                });
                warnings.push(format!(
                    "Greylock page {page}/{last} changed or repeated (got {got})"
                ));
                break;
            }
            Err(e) => {
                warnings.push(format!("Greylock page {page}/{last}: {e}"));
                break;
            }
        };
        let (jobs, alerts) = match parse_ssr_board_html(name, &response.final_url, &response.body) {
            Ok(parsed) => parsed,
            Err(e) => {
                warnings.push(format!("Greylock page {page}/{last}: {e:#}"));
                break;
            }
        };
        warnings.extend(alerts);
        let before = rows.len();
        rows.extend(jobs.into_iter().filter(|r| seen.insert(r.url.clone())));
        if before == rows.len() {
            warnings.push(format!("Greylock page {page}/{last} has no new rows"));
            break;
        }
    }
    Ok((rows, Vec::new(), warnings))
}

fn default_true() -> bool {
    true
}

#[derive(serde::Deserialize)]
struct A16zBrowserResult {
    initial_total: Option<usize>,
    total: usize,
    #[serde(default = "default_true")]
    exact: bool,
    #[serde(default)]
    exhausted: bool,
    html: String,
    warning: Option<String>,
}

fn parse_a16z_browser_result(
    name: &str,
    url: &str,
    data: A16zBrowserResult,
) -> Result<(Vec<RawPosting>, Vec<String>)> {
    let (rows, mut warnings) = parse_ssr_board_html(name, url, &data.html)?;
    if let Some(warning) = data.warning {
        warnings.push(warning);
    }
    let initial = data.initial_total.unwrap_or(data.total);
    let tolerance = (initial / 100).max(5);
    if data.total < initial && initial - data.total > tolerance {
        warnings.push(format!(
            "a16z live count dropped from {initial} to {} during pagination",
            data.total
        ));
    }
    if !data.exhausted && warnings.is_empty() {
        warnings.push(format!(
            "a16z pagination did not exhaust the list ({} of {} listings)",
            rows.len(),
            data.total
        ));
    }
    if data.exact {
        if rows.len() != data.total {
            warnings.push(format!(
                "a16z parsed {} distinct listings of {}",
                rows.len(),
                data.total
            ));
        }
    } else if rows.len() < data.total {
        warnings.push(format!(
            "a16z parsed {} distinct listings of {}+",
            rows.len(),
            data.total
        ));
    }
    Ok((rows, warnings))
}

async fn a16z_full(
    http: &HttpClient,
    name: &str,
    url: &str,
) -> Result<(Vec<RawPosting>, Vec<String>)> {
    // a16z exposes a browser "Show more jobs" action. A page=N URL returns an empty shell.
    // Keep this optional, pinned and offline. No downloads or user browser profile.
    let mut cmd = tokio::process::Command::new("uv");
    cmd.args([
        "run",
        "--offline",
        "--no-config",
        "--no-project",
        "--with",
        "playwright==1.66.0",
        "python",
        "-I",
        "-c",
        include_str!("a16z.py"),
        url,
        &http.config().request_delay_ms.to_string(),
    ])
    .kill_on_drop(true);
    let output = tokio::time::timeout(std::time::Duration::from_secs(240), cmd.output())
        .await
        .context("browser timed out")?
        .context("could not launch uv")?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        let last = error
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or_default();
        return Err(anyhow!(
            "browser unavailable or failed (check Chromium, uv and cached Playwright): {}",
            last.chars().take(180).collect::<String>()
        ));
    }
    let data: A16zBrowserResult = serde_json::from_slice(&output.stdout)?;
    parse_a16z_browser_result(name, url, data)
}

async fn load_ssr(http: &HttpClient, board: &SsrBoardConfig) -> Result<BoardData, BoardError> {
    let resp = http
        .get_cached(&board.url)
        .await
        .map_err(|e| (None, format!("{e:#}")))?;
    ensure_success(resp.status, &board.url)?;
    let url = Url::parse(&resp.final_url).map_err(|e| (None, e.to_string()))?;
    if url.host_str() == Some("greylock.com") {
        return greylock_pages(http, &board.name, &resp).await;
    }
    let (postings, mut warnings) = parse_ssr_board_html(&board.name, &resp.final_url, &resp.body)
        .map_err(|e| (Some(resp.status), format!("{e:#}")))?;
    if url.host_str() == Some("jobs.a16z.com") && url.scheme() == "https" {
        match a16z_full(http, &board.name, &resp.final_url).await {
            Ok((jobs, alerts)) if jobs.len() >= postings.len() => {
                return Ok((jobs, Vec::new(), alerts))
            }
            Ok(_) => warnings.push("a16z browser returned fewer jobs than page one".into()),
            Err(e) => warnings.push(format!("a16z: {e:#}")),
        }
    }
    warnings.push(format!(
        "[ssr:{}]: first page only ({} jobs)",
        board.name,
        postings.len()
    ));
    Ok((postings, Vec::new(), warnings))
}

async fn run_board(
    source: String,
    load: BoxFuture<'_, Result<BoardData, BoardError>>,
) -> (Vec<RawPosting>, Vec<CompanyMeta>, SourceResult) {
    let start = Instant::now();
    let outcome = load.await;
    let ms = start.elapsed().as_millis() as u64;
    match outcome {
        Ok((postings, companies, warnings)) => {
            let n = postings.len();
            let mut result = SourceResult::ok(source, Some(200), n, n, ms);
            if !warnings.is_empty() {
                result.status = SourceStatus::Partial;
                result.warnings = warnings
                    .into_iter()
                    .map(|w| {
                        if w.contains(&result.source_name) {
                            w
                        } else {
                            format!("[{}] {w}", result.source_name)
                        }
                    })
                    .collect();
            }
            (postings, companies, result)
        }
        Err((status, error)) => (
            Vec::new(),
            Vec::new(),
            SourceResult::failed(source, status, ms, error),
        ),
    }
}

pub async fn fetch_all_vc_boards(http: &HttpClient, cfg: &VcBoardsConfig) -> VcFetchOutput {
    let mut tasks = Vec::new();
    for b in &cfg.getro {
        tasks.push(run_board(
            format!("getro:{}", b.name),
            load_getro(http, b).boxed(),
        ));
    }
    for b in &cfg.consider {
        tasks.push(run_board(
            format!("consider:{}", b.name),
            load_consider(http, b).boxed(),
        ));
    }
    for b in &cfg.ssr {
        tasks.push(run_board(
            format!("ssr:{}", b.name),
            load_ssr(http, b).boxed(),
        ));
    }

    let mut out = VcFetchOutput::default();
    for (postings, companies, result) in join_all(tasks).await {
        out.postings.extend(postings);
        out.companies.extend(companies);
        out.results.push(result);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    fn next_data(state: &str) -> String {
        format!(
            r#"<html><script id="__NEXT_DATA__" type="application/json">{{"props":{{"pageProps":{{"initialState":{state}}}}}}}</script></html>"#
        )
    }

    #[test]
    fn parses_getro_jobs_and_companies() {
        let html = next_data(
            r#"{"jobs":{"total":2,"found":[
            {"id":1,"title":"SWE Intern","url":"https://a.test/1","workMode":"remote","createdAt":1796860800,
             "locations":["London, UK"],"organization":{"name":"Acme","headCount":45,"stage":"series_a","website":"https://www.acme.com/x"}},
            {"id":2,"title":"Data Intern","url":"https://a.test/2","workMode":"on_site",
             "locationDetails":[{"name":"Austin, TX"}],"organization":{"name":"Acme","headCount":3}}]}}"#,
        );
        let (p, c, w) = parse_getro_html("Accel", &html).unwrap();
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].source, "getro:Accel");
        assert_eq!(p[0].remote, Some(true));
        assert_eq!(p[0].posted, Some(day(2026, 12, 10)));
        assert_eq!(p[1].locations, vec!["Austin, TX"]);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].domain.as_deref(), Some("acme.com"));
        assert_eq!(c[0].staff_count, Some(45));
        assert_eq!(c[0].stage.as_deref(), Some("series_a"));
    }

    #[test]
    fn getro_bucket_headcount_is_not_a_staff_count_and_truncation_is_noted() {
        let html = next_data(
            r#"{"jobs":{"total":500,"found":[{"title":"I","url":"https://a.test","organization":{"name":"B","headCount":3}}]}}"#,
        );
        let (_, c, w) = parse_getro_html("Accel", &html).unwrap();
        assert_eq!(c[0].staff_count, None);
        assert!(w[0].contains("1 of 500"));
    }

    #[test]
    fn getro_schema_drift() {
        for html in [
            "<html></html>".to_string(),
            next_data(r#"{"companies":{}}"#),
            next_data(r#"{"jobs":{"results":[]}}"#),
        ] {
            let (p, _, w) = parse_getro_html("Accel", &html).unwrap();
            assert!(p.is_empty());
            assert!(w[0].starts_with("SCHEMA WARNING"), "{w:?}");
        }
        assert!(parse_getro_html("A", r#"<script id="__NEXT_DATA__">{oops</script>"#).is_err());
    }

    #[test]
    fn extracts_consider_csrf() {
        let html = r#"<script>window.serverInitialData = {"a":1,"csrfToken":"Dri-b_T","board":{}}</script>"#;
        assert_eq!(parse_consider_csrf(html).as_deref(), Some("Dri-b_T"));
        assert_eq!(parse_consider_csrf("<html></html>"), None);
    }

    #[test]
    fn detects_wrong_consider_board_id() {
        let html = r#"{"csrfToken":"t","board":{"id":"bessemer-ventures","isParent":true}}"#;
        assert_eq!(
            consider_board_mismatch(html, "bessemer-venture-partners").as_deref(),
            Some("bessemer-ventures")
        );
        assert_eq!(consider_board_mismatch(html, "bessemer-ventures"), None);
    }

    #[test]
    fn parses_consider_jobs() {
        let body = r#"{"total":2,"jobs":[
            {"title":"SWE Intern","companyName":"Klarna","companyDomain":"klarna.com","companyStaffCount":3705,
             "locations":["Stockholm"],"remote":false,"applyUrl":"https://a.test/1","timeStamp":"2026-12-08T01:02:03Z"},
            {"title":"Intern","companyName":"Tiny","locations":[{"name":"Remote"}],"remote":true,
             "applyUrl":"","url":"https://a.test/2","createdAt":1796860800000}]}"#;
        let (p, c, w) = parse_consider_jobs_json("Sequoia", body).unwrap();
        assert!(w.is_empty());
        assert_eq!(p[0].source, "consider:Sequoia");
        assert_eq!(p[0].posted, Some(day(2026, 12, 8)));
        assert_eq!(p[1].url, "https://a.test/2");
        assert_eq!(p[1].locations, vec!["Remote"]);
        assert_eq!(p[1].posted, Some(day(2026, 12, 10)));
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].staff_count, Some(3705));
        assert_eq!(c[0].website.as_deref(), Some("https://klarna.com"));
    }

    #[test]
    fn consider_schema_drift() {
        let (_, _, w) = parse_consider_jobs_json("S", r#"{"results":[]}"#).unwrap();
        assert!(w[0].contains("SCHEMA WARNING"));
        let (_, _, w) = parse_consider_jobs_json("S", r#"{"jobs":[{"name":"x"}]}"#).unwrap();
        assert!(w[0].contains("SCHEMA WARNING"));
        assert!(parse_consider_jobs_json("S", "<html>").is_err());
    }

    #[test]
    fn parses_a16z_cards() {
        let html = r#"<article>
          <div data-nosnippet="true"><a href="/jobs/atlys">Atlys</a></div>
          <h2><a href="/jobs/atlys/a9ce--growth-intern">Growth Intern</a></h2>
          <div><span><span>India</span></span><span><span>·</span><time dateTime="2026-12-02T06:36:10.404Z">Posted 9 days ago</time></span></div>
          <div><span>Consumer</span><span><span>·</span>Series C</span></div>
          <a href="https://jobs.ashbyhq.com/atlys/a9ce/application" target="_blank">Apply</a>
          <div><a tabindex="-1" href="/jobs/atlys"><img alt="Atlys"/></a></div>
        </article>
        <article>
          <div><a href="/company/beta">Beta</a></div>
          <h2><a href="/jobs/beta/1--swe-intern">SWE Intern</a></h2>
          <div><span><span>Remote</span></span><span><span>·</span>$40/hr</span></div>
        </article>"#;
        let (p, w) =
            parse_ssr_board_html("a16z", "https://jobs.a16z.com/jobs?q=intern", html).unwrap();
        assert!(w.is_empty());
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].company, "Atlys");
        assert_eq!(p[0].title, "Growth Intern");
        assert_eq!(p[0].locations, vec!["India"]);
        assert_eq!(p[0].posted, Some(day(2026, 12, 2)));
        assert_eq!(p[0].url, "https://jobs.ashbyhq.com/atlys/a9ce/application");
        assert_eq!(p[1].url, "https://jobs.a16z.com/jobs/beta/1--swe-intern");
        assert_eq!(p[1].remote, Some(true));
    }

    #[test]
    fn parses_greylock_cards() {
        let html = r#"<ul><li><img alt=""/>
          <div class="flex flex-col"><a class="text-left" href="/jobs/portfolio-jobs/?job=2321">SWE Intern</a>
            <span class="captions text-charcoal-400 uppercase">Braintrust Data</span>
            <div class="captions uppercase"><span class="flex">United States</span><span class="flex"><span></span>Remote</span><span class="flex"><span></span>Engineering</span><span class="flex"><span></span>1 day ago</span></div>
          </div>
          <a href="https://jobs.ashbyhq.com/Braintrust/189a" target="_blank">Apply</a></li></ul>"#;
        let (p, w) = parse_ssr_board_html(
            "Greylock",
            "https://greylock.com/jobs/portfolio-jobs/",
            html,
        )
        .unwrap();
        assert!(w.is_empty());
        assert_eq!(p[0].source, "ssr:Greylock");
        assert_eq!(p[0].company, "Braintrust Data");
        assert_eq!(p[0].locations, vec!["United States"]);
        assert_eq!(p[0].remote, Some(true));
        assert_eq!(p[0].url, "https://jobs.ashbyhq.com/Braintrust/189a");
        assert_eq!(p[0].posted, chrono::Local::now().date_naive().pred_opt());
    }

    #[test]
    fn ssr_zero_cards_warns() {
        let (p, w) = parse_ssr_board_html(
            "a16z",
            "https://jobs.a16z.com/jobs",
            "<html><script>self.__next_f.push([])</script></html>",
        )
        .unwrap();
        assert!(p.is_empty());
        assert!(w[0].contains("SCHEMA WARNING") && w[0].contains("RSC"));
        assert!(parse_ssr_board_html("a16z", "not a url", "").is_err());
    }

    #[test]
    fn relative_ages() {
        let today = day(2026, 12, 10);
        assert_eq!(relative_age("Today", today), Some(today));
        assert_eq!(relative_age("2 weeks ago", today), Some(day(2026, 11, 26)));
        assert_eq!(relative_age("a month ago", today), Some(day(2026, 11, 10)));
        assert_eq!(relative_age("Sales", today), None);
    }

    #[tokio::test]
    async fn one_broken_board_does_not_fail_the_others() {
        let dir = tempfile::tempdir().unwrap();
        let http = HttpClient::new(Default::default(), dir.path().into()).unwrap();
        let cfg = VcBoardsConfig {
            getro: vec![GetroBoardConfig {
                name: "bad".into(),
                url: "not-a-url".into(),
            }],
            consider: vec![],
            ssr: vec![SsrBoardConfig {
                name: "bad2".into(),
                url: "also-bad".into(),
            }],
        };
        let out = fetch_all_vc_boards(&http, &cfg).await;
        assert_eq!(out.results.len(), 2);
        assert!(out.results.iter().all(|r| r.status == SourceStatus::Failed));
    }

    #[test]
    fn getro_public_search_supports_both_network_id_types_and_job_shapes() {
        for network in [json!("123"), json!(123)] {
            let data = json!({"props":{"pageProps":{"network":{"id":network}}}});
            let html = format!(r#"<script id="__NEXT_DATA__">{data}</script>"#);
            let (url, q) = getro_search(&html, "https://vc.test/jobs?q=co-op").unwrap();
            assert_eq!(
                url,
                "https://api.getro.com/api/v2/collections/123/search/jobs"
            );
            assert_eq!(q, "co-op");
        }
        let base = Url::parse("https://vc.test/jobs?q=intern").unwrap();
        let jobs = [
            json!({"title":"SWE Intern","work_mode":"remote","created_at":1796860800,"id":1,
            "location_details":[{"name":"Tokyo"}],"slug":"1-swe","organization":{"name":"Acme","slug":"acme"}}),
        ];
        let (posts, _, warnings) = getro_rows("Sample", &jobs, Some(&base));
        assert!(warnings.is_empty());
        assert_eq!(posts[0].remote, Some(true));
        assert_eq!(posts[0].locations[0], "Tokyo");
        assert_eq!(posts[0].posted, Some(day(2026, 12, 10)));
        assert_eq!(posts[0].url, "https://vc.test/companies/acme/jobs/1-swe");
    }

    #[test]
    fn greylock_uses_streamed_page_instead_of_fallback_and_adjacent_numbers() {
        let page = |n| {
            format!(
                r#"<ul aria-busy="false"><li><span class="uppercase">Acme</span>
            <a href="/jobs/portfolio-jobs/?page={n}&amp;job=J{n}">Intern {n}</a></li></ul>
            <nav aria-label="Pagination"><span class="sr-only">Page <!-- -->{n}<!-- --> of <!-- -->29</span><a>1</a><a>2</a><a>3</a></nav>"#
            )
        };
        let html = page(1) + &page(29);
        assert_eq!(greylock_page(&html), Some((29, 29)));
        let (jobs, warnings) =
            parse_ssr_board_html("Greylock", "https://vc.test/jobs", &html).unwrap();
        assert!(warnings.is_empty());
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].title, "Intern 29");
    }

    /// A Greylock page: the static "Page 1" placeholder, then the live list for
    /// `live` (if it rendered) and React's streamed error (if the server failed).
    fn greylock_html(live: Option<usize>, last: usize, error: bool) -> String {
        let list = |n: usize| {
            format!(
                r#"<ul aria-busy="false"><li><span class="uppercase">Acme</span>
            <a href="/jobs/portfolio-jobs/?page={n}&amp;job=J{n}">Intern {n}</a></li></ul>
            <nav aria-label="Pagination"><span class="sr-only">Page <!-- -->{n}<!-- --> of <!-- -->{last}</span></nav>"#
            )
        };
        let mut html = list(1);
        if let Some(n) = live {
            html += &list(n);
        }
        if error {
            html += r#"<script>$RX=function(b,c,d,e,f){};$RX("B:2","3309277806")</script>
            <script>self.__next_f.push([1,"11e:E{\"digest\":\"3309277806\"}\n"])</script>"#;
        }
        html
    }

    #[test]
    fn detects_streamed_server_errors() {
        let digest = |html: &str| next_stream_error(html);
        assert_eq!(
            digest(&greylock_html(None, 30, true)).as_deref(),
            Some("3309277806")
        );
        // Raw RSC responses and escaped flight rows inside the HTML.
        assert_eq!(digest(r#"11e:E{"digest":"42"}"#).as_deref(), Some("42"));
        assert_eq!(
            digest(r#"self.__next_f.push([1,"7:E{\"digest\":\"7\"}\n"])"#).as_deref(),
            Some("7")
        );
        assert_eq!(digest(r#"$RX("B:0")"#).as_deref(), Some("unknown"));
        // Defining the helper is not a failure, and healthy pages have none.
        assert_eq!(digest("<script>$RX=function(b,c,d,e,f){}</script>"), None);
        assert_eq!(digest(&greylock_html(Some(2), 30, false)), None);
    }

    #[tokio::test]
    async fn greylock_names_upstream_render_errors_and_retries_once() {
        use axum::{extract::Query, response::Html as Page, routing::get, Router};
        use std::collections::HashMap;
        use std::sync::{Arc, Mutex};

        let hits = Arc::new(Mutex::new(HashMap::<String, usize>::new()));
        let counter = hits.clone();
        let route = Router::new().route(
            "/jobs/portfolio-jobs/",
            get(move |Query(q): Query<HashMap<String, String>>| {
                let hits = counter.clone();
                async move {
                    let scenario = q.get("scenario").cloned().unwrap_or_default();
                    let page: usize = q.get("page").and_then(|p| p.parse().ok()).unwrap_or(1);
                    let n = {
                        let mut hits = hits.lock().unwrap();
                        let n = hits.entry(format!("{scenario}:{page}")).or_default();
                        *n += 1;
                        *n
                    };
                    Page(match scenario.as_str() {
                        "down" => greylock_html(None, 3, true),
                        "flaky" if page == 2 && n == 1 => greylock_html(None, 3, true),
                        "repeat" => greylock_html(Some(1), 3, false),
                        _ => greylock_html(Some(page), 3, false),
                    })
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, route).await.unwrap() });
        let dir = tempfile::tempdir().unwrap();
        let http = HttpClient::new(
            crate::config::HttpConfig {
                request_delay_ms: 0,
                ..Default::default()
            },
            dir.path().to_path_buf(),
        )
        .unwrap();

        for (scenario, count, warning) in [
            ("ok", 3, None),
            ("flaky", 3, None),
            ("down", 1, Some("server failed to render")),
            ("repeat", 1, Some("changed or repeated (got page 1/3)")),
        ] {
            let first = crate::http::FetchResponse {
                status: 200,
                body: greylock_html(Some(1), 3, false),
                from_cache: false,
                final_url: format!("{host}/jobs/portfolio-jobs/?scenario={scenario}"),
            };
            let (jobs, _, result) = run_board(
                "ssr:Greylock".into(),
                greylock_pages(&http, "Greylock", &first).boxed(),
            )
            .await;
            assert_eq!(jobs.len(), count, "{scenario}");
            match warning {
                None => {
                    assert_eq!(
                        result.status,
                        SourceStatus::Ok,
                        "{scenario}: {:?}",
                        result.warnings
                    )
                }
                Some(w) => {
                    // Partial keeps saved Greylock roles from being closed.
                    assert_eq!(result.status, SourceStatus::Partial, "{scenario}");
                    assert_eq!(
                        result.warnings.len(),
                        1,
                        "{scenario}: {:?}",
                        result.warnings
                    );
                    assert!(result.warnings[0].contains(w), "{:?}", result.warnings);
                }
            }
        }
        let hits = hits.lock().unwrap();
        let count = |key: &str| hits.get(key).copied().unwrap_or_default();
        assert_eq!(count("down:2"), 2, "a server error is retried exactly once");
        assert_eq!(count("down:3"), 0, "an outage stops the scan");
        assert_eq!(count("flaky:2"), 2);
        assert_eq!(count("ok:2"), 1);
        drop(hits);
        server.abort();
    }

    #[tokio::test]
    async fn consider_follows_cursor_and_protects_incomplete_pages() {
        use axum::{
            http::StatusCode,
            routing::{get, post},
            Json, Router,
        };
        let route = Router::new()
            .route("/jobs", get(|| async { r#"{"csrfToken":"demo"}"# }))
            .route("/api-boards/search-jobs",post(|Json(data):Json<Value>| async move {
                assert_eq!(data["query"]["titlePrefix"],"intern");
                assert_eq!(data["grouped"], false);
                let first = data["meta"]["sequence"].is_null();
                let board = data["board"]["id"].as_str().unwrap();
                if !first {
                    assert_eq!(data["meta"]["sequence"], "next-page");
                    if board == "interrupted" {return Err(StatusCode::SERVICE_UNAVAILABLE);}
                }
                let n = if first {1} else {2};
                Ok(Json(json!({
                    "meta":{"sequence":"next-page"},
                    "total": if board=="loop" {3} else {2},
                    "jobs":[{"companyName":"Co","title":"SWE Intern","jobId":format!("J{n}"),"url":format!("https://co.test/{n}")}]
                })))
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, route).await.unwrap() });
        let dir = tempfile::tempdir().unwrap();
        let http = HttpClient::new(
            crate::config::HttpConfig {
                request_delay_ms: 0,
                ..Default::default()
            },
            dir.path().to_path_buf(),
        )
        .unwrap();
        for (id, count, warning) in [
            ("ok", 2, None),
            ("interrupted", 1, Some("503")),
            ("loop", 2, Some("repeated")),
        ] {
            let board = ConsiderBoardConfig {
                name: id.into(),
                host: host.clone(),
                board_id: id.into(),
            };
            let (jobs, _, result) = run_board(
                format!("consider:{id}"),
                load_consider(&http, &board).boxed(),
            )
            .await;
            assert_eq!(jobs.len(), count);
            if let Some(w) = warning {
                assert_eq!(result.status, SourceStatus::Partial);
                assert!(result.warnings[0].contains(w));
            } else {
                assert_eq!(result.status, SourceStatus::Ok);
            }
        }
        server.abort();
    }

    #[test]
    fn getro_uses_overlapping_windows_at_deep_page_boundaries() {
        for n in 1..=1000 {
            let boundary = n * GETRO_SIZE;
            let (page, size) = getro_overlap(boundary);
            assert!(size < GETRO_SIZE);
            assert!(page * size < boundary);
            assert!((page + 1) * size > boundary);
        }
    }

    #[test]
    fn repair_collects_only_the_missing_id_and_preserves_the_server_offset() {
        let jobs = |ids: &[usize]| {
            ids.iter()
                .map(|id| RawPosting {
                    source_id: Some(id.to_string()),
                    ..Default::default()
                })
                .collect::<Vec<_>>()
        };
        let mut pages = Pages::default();
        assert!(pages.push(jobs(&[1, 2, 3]), 3, Some(6)));
        let mut rows = jobs(&[3, 5, 6]);
        assert_eq!(pages.recover_boundary(&mut rows, jobs(&[2, 3, 4, 4, 5])), 1);
        assert!(!pages.push(rows, 3, Some(6)));
        assert!(pages.warnings.is_empty());
        assert_eq!(pages.offset, 6);
        assert_eq!(pages.rows.len(), 6);
        assert!(pages.seen(&jobs(&[4])[0]));
    }

    /// Replay `load_getro`'s paging: `serve(offset)` returns the IDs and count Getro sends.
    fn replay_getro(mut serve: impl FnMut(usize) -> (Vec<usize>, usize)) -> Pages {
        let mut pages = Pages::default();
        loop {
            let (ids, count) = serve(pages.offset);
            let rows: Vec<RawPosting> = ids
                .iter()
                .map(|id| RawPosting {
                    source_id: Some(id.to_string()),
                    ..Default::default()
                })
                .collect();
            let raw = rows.len();
            if !push_getro_page(&mut pages, rows, raw, Some(count)) {
                return pages;
            }
        }
    }

    /// Serve a live list `n` long from `offset`.
    fn getro_window(offset: usize, n: usize) -> (Vec<usize>, usize) {
        ((offset..n.min(offset + GETRO_SIZE)).collect(), n)
    }

    #[tokio::test]
    async fn getro_job_expiring_mid_scan_is_a_clean_ok() {
        // The Accel incident: 17697 jobs on page one, one not yet fetched expires
        // mid-scan, and the 354th page (offset 17650) returns the last 46 of 17696.
        let mut live: Vec<usize> = (0..17697).collect();
        let pages = replay_getro(|offset| {
            if offset == 10_000 {
                live.remove(17_000);
            }
            let ids = live.iter().skip(offset).take(GETRO_SIZE).copied().collect();
            (ids, live.len())
        });
        assert!(pages.warnings.is_empty(), "{:?}", pages.warnings);
        assert_eq!((pages.offset, pages.rows.len()), (17696, 17696));

        let (jobs, _, result) = run_board(
            "getro:Accel".into(),
            async move { Ok((pages.rows, Vec::new(), pages.warnings)) }.boxed(),
        )
        .await;
        assert_eq!(jobs.len(), 17696);
        assert_eq!(result.status, SourceStatus::Ok);
        assert!(result.warnings.is_empty());
    }

    #[tokio::test]
    async fn getro_truncation_and_large_count_drops_stay_partial() {
        let truncated = [
            // A short page mid-board, count unchanged.
            replay_getro(|offset| {
                let (mut ids, n) = getro_window(offset, 1000);
                if offset == 500 {
                    ids.truncate(20);
                }
                (ids, n)
            }),
            // The last page one short, but the count never fell to explain it.
            replay_getro(|offset| {
                let (mut ids, n) = getro_window(offset, 1000);
                if offset == 950 {
                    ids.pop();
                }
                (ids, n)
            }),
            // The count collapses mid-board: far more than expiry (tolerance 10 of 1000).
            replay_getro(|offset| getro_window(offset, if offset < 500 { 1000 } else { 520 })),
        ];
        for pages in truncated {
            assert!(pages.offset < 1000);
            assert_eq!(pages.warnings.len(), 1);
            assert!(pages.warnings[0].contains("unexpected Getro page size"));
            let (_, _, result) = run_board(
                "getro:Accel".into(),
                async move { Ok((pages.rows, Vec::new(), pages.warnings)) }.boxed(),
            )
            .await;
            assert_eq!(result.status, SourceStatus::Partial);
        }

        // An empty page mid-board is truncation, not a short end.
        let pages = replay_getro(|offset| {
            if offset == 500 {
                (Vec::new(), 1000)
            } else {
                getro_window(offset, 1000)
            }
        });
        assert!(pages.warnings[0].contains("empty or repeated page"));
    }

    fn a16z_html(count: usize) -> String {
        (0..count)
            .map(|i| {
                format!(
                    r#"<article><div><a href="/jobs/co{i}">Co {i}</a></div><h2><a href="/jobs/co{i}/{i}--swe-intern">SWE Intern {i}</a></h2></article>"#
                )
            })
            .collect()
    }

    #[test]
    fn a16z_mid_scan_expiry_and_growth_finish_cleanly() {
        // One job expired during pagination (386 -> 385): within tolerance, all live rows present.
        let (rows, warnings) = parse_a16z_browser_result(
            "a16z",
            "https://jobs.a16z.com/jobs?q=intern",
            A16zBrowserResult {
                initial_total: Some(386),
                total: 385,
                exact: true,
                exhausted: true,
                html: a16z_html(385),
                warning: None,
            },
        )
        .unwrap();
        assert_eq!(rows.len(), 385);
        assert!(warnings.is_empty(), "{warnings:?}");

        // One job added during pagination (386 -> 387): all live rows present.
        let (rows, warnings) = parse_a16z_browser_result(
            "a16z",
            "https://jobs.a16z.com/jobs?q=intern",
            A16zBrowserResult {
                initial_total: Some(386),
                total: 387,
                exact: true,
                exhausted: true,
                html: a16z_html(387),
                warning: None,
            },
        )
        .unwrap();
        assert_eq!(rows.len(), 387);
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn a16z_mismatch_large_drop_and_unexhausted_stay_partial() {
        // Large live count drop (> max(5, 1%)) warns even when all remaining rows are parsed.
        let (_, warnings) = parse_a16z_browser_result(
            "a16z",
            "https://jobs.a16z.com/jobs?q=intern",
            A16zBrowserResult {
                initial_total: Some(386),
                total: 300,
                exact: true,
                exhausted: true,
                html: a16z_html(300),
                warning: None,
            },
        )
        .unwrap();
        assert!(warnings.iter().any(|w| w.contains("dropped from 386 to 300")));

        // Exhausted but still missing a listing against live total warns conservatively.
        let (_, warnings) = parse_a16z_browser_result(
            "a16z",
            "https://jobs.a16z.com/jobs?q=intern",
            A16zBrowserResult {
                initial_total: Some(386),
                total: 386,
                exact: true,
                exhausted: true,
                html: a16z_html(385),
                warning: None,
            },
        )
        .unwrap();
        assert!(warnings.iter().any(|w| w.contains("385 distinct listings of 386")));

        // Non-exhausted run warns even if counts happen to match.
        let (_, warnings) = parse_a16z_browser_result(
            "a16z",
            "https://jobs.a16z.com/jobs?q=intern",
            A16zBrowserResult {
                initial_total: Some(10),
                total: 10,
                exact: true,
                exhausted: false,
                html: a16z_html(10),
                warning: None,
            },
        )
        .unwrap();
        assert!(warnings.iter().any(|w| w.contains("did not exhaust")));
    }
}
