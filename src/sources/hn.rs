use crate::ai::prompts::{build_hn_extract_prompt, ExtractedHnLead, HnExtractBatchResponse};
use crate::ai::{run_json_with_retry, LlmRequest, LlmRunner, TaskKind};
use crate::config::AiStageConfig;
use crate::http::HttpClient;
use crate::models::{RawPosting, RawStartupLead, SourceResult, SourceStatus};
use anyhow::{bail, Context, Result};
use chrono::{DateTime, NaiveDate};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::sync::LazyLock;
use std::time::Instant;

const API: &str = "https://hn.algolia.com/api/v1/search_by_date";
const LAUNCH: &str = "hn_launch";
const SHOW: &str = "hn_show";
const HIRING: &str = "hn_who_is_hiring";
const MAX_WIH_COMMENTS: usize = 40;
const MAX_COMMENT_CHARS: usize = 1500;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HnHit {
    pub object_id: String,
    pub title: Option<String>,
    pub url: Option<String>,
    pub author: Option<String>,
    pub story_text: Option<String>,
    pub comment_text: Option<String>,
    pub created_at: Option<String>,
}

fn hits_array(body: &str) -> Result<Vec<Value>> {
    let mut root: Value = serde_json::from_str(body).context("HN Algolia returned non-JSON")?;
    match root["hits"].take() {
        Value::Array(a) => Ok(a),
        _ => bail!("SCHEMA: HN Algolia response missing hits[]"),
    }
}

fn to_hit(v: &Value) -> Option<HnHit> {
    let text = |key: &str| {
        v[key]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
    };
    Some(HnHit {
        object_id: text("objectID")?,
        title: text("title"),
        url: text("url"),
        author: text("author"),
        story_text: text("story_text"),
        comment_text: text("comment_text"),
        created_at: text("created_at"),
    })
}

pub fn parse_hn_algolia_json(body: &str) -> Result<Vec<HnHit>> {
    Ok(hits_array(body)?.iter().filter_map(to_hit).collect())
}

/// HN HTML fragment -> plain text.
fn plain_text(html: &str) -> String {
    static BREAKS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<(p|br|/p)\s*/?>").unwrap());
    static TAGS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)</?[a-zA-Z][^>]*>").unwrap());
    let spaced = BREAKS.replace_all(html, " ");
    let stripped = TAGS.replace_all(&spaced, "");
    html_escape::decode_html_entities(stripped.as_ref())
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn truncate(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

fn hit_date(hit: &HnHit) -> Option<NaiveDate> {
    hit.created_at
        .as_deref()
        .and_then(|d| DateTime::parse_from_rfc3339(d).ok())
        .map(|d| d.date_naive())
}

fn item_url(id: &str) -> String {
    format!("https://news.ycombinator.com/item?id={id}")
}

static INTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(interns?|internships?|co-?op)\b").unwrap());

/// Role / technology words for every target track: SWE, Forward-Deployed / Implementation,
/// Sales / Solutions Engineering, Cloud / DevOps / Infrastructure, Cybersecurity, Enterprise
/// Systems / ERP, and Data / Analytics Engineering.
static TECH_SIGNAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(engineers?|engineering|software|developers?|full[- ]?stack|swe|devops|cloud|security|cybersecurity|sre|site reliability|infrastructure|solutions|forward[- ]deployed|fde|data engineers?|data engineering|analytics|salesforce|sap|workday|enterprise|platform|observability)\b")
        .unwrap()
});

pub fn is_wih_startup_candidate(comment_text: &str) -> bool {
    static RELEVANT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(interns?|internships?|startup|seed|series a|yc|y combinator|remote|sf|san francisco|nyc|new york)\b")
            .unwrap()
    });
    // A bare "architect" (Solutions / Cloud Architect) is an entry-reachable track title, so
    // only chief / enterprise architects count as senior on their own.
    static SENIOR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(senior|sr|staff|principal|director|chief architect|enterprise architect)\b")
            .unwrap()
    });
    static EARLY_FRIENDLY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(interns?|internships?|junior|new grads?|entry[- ]level|all levels|startup|seed|series [ab]|yc|y combinator|founding)\b")
            .unwrap()
    });
    static ENTERPRISE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(fortune (100|500|1000)|publicly[- ]traded|nasdaq|nyse|enterprise|global leader|consultancy|consulting firm|staffing|recruiting agency)\b")
            .unwrap()
    });

    let text = plain_text(comment_text);
    let relevant = TECH_SIGNAL.is_match(&text) || RELEVANT.is_match(&text);
    if !relevant || text.to_uppercase().starts_with("SEEKING ") {
        return false;
    }
    let senior_enterprise =
        SENIOR.is_match(&text) && ENTERPRISE.is_match(&text) && !EARLY_FRIENDLY.is_match(&text);
    !senior_enterprise
}

#[derive(Debug, PartialEq)]
struct LaunchTitle {
    company: String,
    batch: Option<String>,
    description: String,
}

fn parse_launch_title(title: &str) -> Option<LaunchTitle> {
    static LAUNCH_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^\s*launch hn:\s*(?P<name>.+?)\s*(?:\((?P<paren>[^)]*)\))?(?:\s*[–—:]\s*|\s+--?\s+|\s*$)(?P<desc>.*)$")
            .unwrap()
    });
    static BATCH: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\bYC\s+([WSFXP]\d{2})\b").unwrap());
    let c = LAUNCH_RE.captures(title)?;
    Some(LaunchTitle {
        company: c["name"].trim().to_string(),
        batch: c
            .name("paren")
            .and_then(|p| BATCH.captures(p.as_str()))
            .map(|b| b[1].to_uppercase()),
        description: c["desc"].trim().to_string(),
    })
}

/// Hosts that are never a company's own website.
fn is_company_url(url: &str) -> bool {
    let Some(host) = url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_lowercase))
    else {
        return false;
    };
    const NOT_COMPANY: &[&str] = &[
        "ycombinator.com",
        "youtube.com",
        "youtu.be",
        "loom.com",
        "github.com",
        "github.io",
        "gitlab.com",
        "twitter.com",
        "x.com",
        "linkedin.com",
        "medium.com",
        "substack.com",
        "reddit.com",
        "wikipedia.org",
        "arxiv.org",
        "google.com",
        "calendly.com",
        "apple.com",
    ];
    !NOT_COMPANY
        .iter()
        .any(|d| host == *d || host.ends_with(&format!(".{d}")))
}

fn first_company_link(html: &str) -> Option<String> {
    static LINK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"https?://[^\s"'<>()]+"#).unwrap());
    let decoded = html_escape::decode_html_entities(html);
    LINK.find_iter(&decoded)
        .map(|m| m.as_str().trim_end_matches(['.', ',', ':', ';', '!']).to_string())
        .find(|u| is_company_url(u))
}

fn launch_lead(hit: &HnHit) -> Option<RawStartupLead> {
    let title = parse_launch_title(hit.title.as_deref()?)?;
    let story = hit.story_text.as_deref().unwrap_or_default();
    let website = hit
        .url
        .clone()
        .filter(|u| is_company_url(u))
        .or_else(|| first_company_link(story))
        .unwrap_or_default();
    let body = plain_text(story);
    let description = if body.is_empty() {
        title.description.clone()
    } else {
        format!("{} — {}", title.description, truncate(&body, 500))
    };
    let mut notes = item_url(&hit.object_id);
    if let Some(author) = &hit.author {
        // A username, not a person's name, so it is not used as `contact_name`.
        notes.push_str(&format!(" (HN author: {author})"));
    }
    Some(RawStartupLead {
        company: title.company,
        website,
        stage_or_batch: title.batch.map(|b| format!("YC {b}")).unwrap_or_default(),
        signal: "Launch HN".to_string(),
        signal_date: hit_date(hit),
        source: LAUNCH.to_string(),
        description: Some(description).filter(|d| !d.is_empty()),
        notes: Some(notes),
        ..Default::default()
    })
}

fn show_lead(hit: &HnHit) -> Option<RawStartupLead> {
    static TITLE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^\s*show hn:\s*(?P<name>.+?)(?:\s*[–—:,]\s*|\s+--?\s+)(?P<desc>.+)$")
            .unwrap()
    });
    static SIGNAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(platform|api|sdk|developers?|dev ?tools?|infrastructure|saas|ai|agents?|database|observability|deploy|workflows?|automation|teams|startup|cloud|devops|sre|security|cybersecurity|analytics|data pipelines?|erp)\b")
            .unwrap()
    });
    let url = hit.url.clone().filter(|u| is_company_url(u))?;
    let c = TITLE.captures(hit.title.as_deref()?)?;
    let name = c["name"].trim();
    let desc = c["desc"].trim();
    let first_word = name.split_whitespace().next()?;
    let is_sentence = ["i", "we", "my", "a", "an", "the", "our"]
        .contains(&first_word.to_lowercase().as_str());
    if is_sentence || name.split_whitespace().count() > 3 || desc.len() < 25 || !SIGNAL.is_match(desc)
    {
        return None;
    }
    Some(RawStartupLead {
        company: name.to_string(),
        website: url,
        signal: "Show HN".to_string(),
        signal_date: hit_date(hit),
        source: SHOW.to_string(),
        description: Some(desc.to_string()),
        notes: Some(item_url(&hit.object_id)),
        ..Default::default()
    })
}

async fn get_body(http: &HttpClient, url: &str) -> Result<String> {
    let resp = http.get_text(url).await?;
    if resp.status != 200 {
        bail!("HTTP {} for {url}", resp.status);
    }
    Ok(resp.body)
}

/// Fetch one story listing and convert hits to leads.
async fn fetch_stories(
    http: &HttpClient,
    source: &str,
    url: &str,
    convert: fn(&HnHit) -> Option<RawStartupLead>,
) -> (Vec<RawStartupLead>, SourceResult) {
    let started = Instant::now();
    let hits = get_body(http, url)
        .await
        .and_then(|b| parse_hn_algolia_json(&b));
    let elapsed = started.elapsed().as_millis() as u64;
    match hits {
        Ok(hits) => {
            let mut seen = HashSet::new();
            let leads: Vec<_> = hits
                .iter()
                .filter_map(convert)
                .filter(|l| seen.insert(l.company.to_lowercase()))
                .collect();
            let result = SourceResult::ok(source, Some(200), hits.len(), leads.len(), elapsed);
            (leads, result)
        }
        Err(e) => (
            Vec::new(),
            SourceResult::failed(source, None, elapsed, format!("{e:#}")),
        ),
    }
}

/// Latest "Who is hiring?" thread and its top-level comments.
async fn fetch_hiring_comments(http: &HttpClient) -> Result<(String, Vec<HnHit>)> {
    let stories = parse_hn_algolia_json(
        &get_body(http, &format!("{API}?tags=story,author_whoishiring&hitsPerPage=5")).await?,
    )?;
    let thread = stories
        .iter()
        .find(|h| {
            h.title
                .as_deref()
                .is_some_and(|t| t.to_lowercase().starts_with("ask hn: who is hiring"))
        })
        .context("SCHEMA: no 'Ask HN: Who is hiring?' story in whoishiring results")?;
    let body = get_body(
        http,
        &format!("{API}?tags=comment,story_{}&hitsPerPage=100", thread.object_id),
    )
    .await?;
    let comments = hits_array(&body)?
        .iter()
        // Replies are discussion, not job ads.
        .filter(|v| {
            v["parent_id"]
                .as_u64()
                .is_none_or(|p| p.to_string() == thread.object_id)
        })
        .filter_map(to_hit)
        .collect();
    Ok((thread.object_id.clone(), comments))
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.map(|v| v.trim().to_string()).filter(|v| {
        !v.is_empty() && !matches!(v.to_ascii_lowercase().as_str(), "null" | "n/a" | "unknown")
    })
}

/// Split extracted records into intern postings and cold-outreach leads.
fn route_extracted(
    extracted: Vec<ExtractedHnLead>,
    comments: &[&HnHit],
    thread_id: &str,
) -> (Vec<RawStartupLead>, Vec<RawPosting>) {
    let mut leads = Vec::new();
    let mut postings = Vec::new();
    for ex in extracted {
        let Some(company) = non_empty(Some(ex.company)) else {
            continue;
        };
        let needle = company.to_lowercase();
        let comment = comments.iter().find(|c| {
            plain_text(c.comment_text.as_deref().unwrap_or_default())
                .to_lowercase()
                .contains(&needle)
        });
        let hn_url = item_url(comment.map_or(thread_id, |c| &c.object_id));
        let date = comment.and_then(|c| hit_date(c));
        let city = non_empty(ex.city);

        if ex.has_intern_role {
            postings.push(RawPosting {
                source: HIRING.to_string(),
                source_id: comment.map(|c| c.object_id.clone()),
                company,
                title: non_empty(ex.intern_title)
                    .unwrap_or_else(|| "Software Engineer Intern".to_string()),
                remote: city
                    .as_deref()
                    .map(|c| c.to_lowercase().contains("remote")),
                locations: city.into_iter().collect(),
                posted: date,
                url: non_empty(ex.apply_url).unwrap_or(hn_url),
                active: true,
                is_visible: true,
                source_is_internship: true,
                ..Default::default()
            });
        } else {
            leads.push(RawStartupLead {
                company,
                website: non_empty(ex.website).unwrap_or_default(),
                city: city.unwrap_or_default(),
                stage_or_batch: non_empty(ex.stage).unwrap_or_default(),
                signal: "HN Who is Hiring".to_string(),
                signal_date: date,
                source: HIRING.to_string(),
                contact_name: non_empty(ex.contact_name),
                email: non_empty(ex.contact_email),
                description: non_empty(Some(ex.summary)),
                notes: Some(hn_url),
                ..Default::default()
            });
        }
    }
    (leads, postings)
}

async fn extract_comments(
    runner: &dyn LlmRunner,
    cfg: &AiStageConfig,
    comments: &[&HnHit],
) -> Result<Vec<ExtractedHnLead>> {
    let payload: Vec<Value> = comments
        .iter()
        .map(|c| {
            serde_json::json!({
                "id": c.object_id,
                "url": item_url(&c.object_id),
                "text": truncate(
                    &plain_text(c.comment_text.as_deref().unwrap_or_default()),
                    MAX_COMMENT_CHARS,
                ),
            })
        })
        .collect();
    let (system_prompt, user_prompt, schema) =
        build_hn_extract_prompt(&serde_json::to_string(&payload)?);
    let request = LlmRequest {
        system_prompt,
        user_prompt,
        json_schema: Some(schema).filter(|s| !s.is_empty()),
        task_kind: TaskKind::Extract,
    };
    let response: HnExtractBatchResponse = run_json_with_retry(runner, &request, cfg).await?;
    Ok(response.startups)
}

async fn fetch_hiring(
    http: &HttpClient,
    runner: Option<&dyn LlmRunner>,
    cfg: &AiStageConfig,
) -> (Vec<RawStartupLead>, Vec<RawPosting>, SourceResult) {
    let started = Instant::now();
    let elapsed = || started.elapsed().as_millis() as u64;
    let (thread_id, comments) = match fetch_hiring_comments(http).await {
        Ok(v) => v,
        Err(e) => {
            return (
                Vec::new(),
                Vec::new(),
                SourceResult::failed(HIRING, None, elapsed(), format!("{e:#}")),
            )
        }
    };
    let mut candidates: Vec<&HnHit> = comments
        .iter()
        .filter(|c| {
            c.comment_text
                .as_deref()
                .is_some_and(is_wih_startup_candidate)
        })
        .collect();
    // Intern mentions first so they survive the batch cap (stable sort keeps recency order).
    candidates.sort_by_key(|c| !INTERN.is_match(c.comment_text.as_deref().unwrap_or_default()));
    candidates.truncate(MAX_WIH_COMMENTS);

    let mut result = SourceResult::ok(HIRING, Some(200), comments.len(), 0, 0);
    let mut leads = Vec::new();
    let mut postings = Vec::new();
    match runner {
        Some(r) if !candidates.is_empty() => {
            match extract_comments(r, cfg, &candidates).await {
                Ok(extracted) => {
                    (leads, postings) = route_extracted(extracted, &candidates, &thread_id);
                }
                Err(e) => {
                    result.status = SourceStatus::Partial;
                    result
                        .warnings
                        .push(format!("AI extraction of Who is Hiring comments failed: {e:#}"));
                }
            }
        }
        Some(_) => {}
        None => result.warnings.push(format!(
            "AI disabled: skipped extraction of {} Who is Hiring comments",
            candidates.len()
        )),
    }
    result.kept_count = leads.len() + postings.len();
    result.duration_ms = elapsed();
    (leads, postings, result)
}

pub async fn fetch_hn_leads(
    http: &HttpClient,
    runner: Option<&dyn LlmRunner>,
    extract_cfg: &AiStageConfig,
) -> (Vec<RawStartupLead>, Vec<RawPosting>, Vec<SourceResult>) {
    let launch_url = format!("{API}?query=%22Launch+HN%22&tags=story&hitsPerPage=30");
    let show_url = format!("{API}?tags=show_hn&hitsPerPage=20");
    let (mut leads, launch_result) = fetch_stories(http, LAUNCH, &launch_url, launch_lead).await;
    let (show_leads, show_result) = fetch_stories(http, SHOW, &show_url, show_lead).await;
    let (hiring_leads, postings, hiring_result) = fetch_hiring(http, runner, extract_cfg).await;
    leads.extend(show_leads);
    leads.extend(hiring_leads);
    (leads, postings, vec![launch_result, show_result, hiring_result])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_algolia_json() {
        let body = r#"{"hits":[
          {"objectID":"1","title":"Launch HN: Acme (YC W25) – Tools","url":null,"author":"jane",
           "story_text":"Hi HN, see https:&#x2F;&#x2F;acme.dev","created_at":"2026-12-01T10:00:00Z"},
          {"objectID":"2","comment_text":"hello"}]}"#;
        let hits = parse_hn_algolia_json(body).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[1].comment_text.as_deref(), Some("hello"));

        let lead = launch_lead(&hits[0]).unwrap();
        assert_eq!(lead.company, "Acme");
        assert_eq!(lead.stage_or_batch, "YC W25");
        assert_eq!(lead.website, "https://acme.dev");
        assert_eq!(lead.signal, "Launch HN");
        assert_eq!(lead.signal_date, NaiveDate::from_ymd_opt(2026, 12, 1));
        assert!(lead.notes.unwrap().contains("item?id=1"));
        assert!(parse_hn_algolia_json("{}").is_err());
    }

    #[test]
    fn launch_title_variants() {
        for (title, name, batch, desc) in [
            ("Launch HN: Acme (YC W25) – AI for accountants", "Acme", Some("W25"), "AI for accountants"),
            ("Launch HN: Foo-Bar (YC S24) - Open-source CI", "Foo-Bar", Some("S24"), "Open-source CI"),
            ("Launch HN: Baz AI (YC X25) — Agents", "Baz AI", Some("X25"), "Agents"),
            ("Launch HN: Qux (YC F25): Databases", "Qux", Some("F25"), "Databases"),
            ("Launch HN: Solo – No batch here", "Solo", None, "No batch here"),
        ] {
            let parsed = parse_launch_title(title).unwrap();
            assert_eq!(parsed.company, name, "{title}");
            assert_eq!(parsed.batch.as_deref(), batch, "{title}");
            assert_eq!(parsed.description, desc, "{title}");
        }
        assert!(parse_launch_title("Ask HN: What is a Launch HN?").is_none());
    }

    #[test]
    fn show_hn_requires_company_url_and_signal() {
        let hit = |title: &str, url: &str| HnHit {
            object_id: "9".into(),
            title: Some(title.into()),
            url: Some(url.into()),
            ..Default::default()
        };
        let good = "Show HN: Relay – An API platform for background jobs";
        assert_eq!(show_lead(&hit(good, "https://relay.dev")).unwrap().company, "Relay");
        assert!(show_lead(&hit(good, "https://github.com/a/relay")).is_none());
        assert!(show_lead(&hit("Show HN: I made a game, it is fun to play", "https://g.com")).is_none());
    }

    #[test]
    fn wih_prefilter() {
        assert!(is_wih_startup_candidate(
            "Acme (YC W25) | Founding Engineer | SF &#x2F; Remote<p>Seed stage."
        ));
        assert!(is_wih_startup_candidate("Beta | Software Engineering Intern | NYC"));
        assert!(!is_wih_startup_candidate(
            "MegaCorp, a Fortune 500 enterprise, seeks a Senior Software Architect in Ohio"
        ));
        assert!(!is_wih_startup_candidate("Great thread, thanks!"));
        assert!(!is_wih_startup_candidate("SEEKING WORK | Remote software developer"));
    }

    #[test]
    fn wih_prefilter_keeps_every_target_track() {
        for (track, post) in [
            ("cloud/devops", "Nimbus | Cloud / DevOps Analyst | Austin, TX | Onsite"),
            ("sre", "Stackyard | Site Reliability (SRE) roles | Denver, CO"),
            ("cybersecurity", "Sentinel | SOC Analyst, Cybersecurity | Washington, DC"),
            ("security", "Bastion | Security Operations | Chicago, IL"),
            ("solutions architect", "Relay | Solutions Architect | Chicago, IL<p>We sell to enterprise customers."),
            ("cloud architect", "Skyward | Cloud Architect | Dallas, TX<p>Enterprise migrations."),
            ("forward deployed", "Palisade | Forward Deployed Strategist | Washington, DC"),
            ("fde", "Gantry | FDE | Boston, MA"),
            ("data engineering", "Ledger | Data Engineer (dbt, Snowflake) | Boston, MA"),
            ("analytics", "Quanta | Analytics & BI | Atlanta, GA"),
            ("enterprise systems", "Orbit | Salesforce / Workday Admin | Columbus, OH"),
            ("erp", "Kiln | SAP Consultant | Houston, TX"),
            ("platform", "Mesh | Platform & Observability | Seattle, WA"),
        ] {
            assert!(is_wih_startup_candidate(post), "{track}: {post}");
        }
    }

    #[test]
    fn wih_prefilter_senior_architects_and_abbreviations() {
        // Bare "architect" titles are no longer treated as senior, even at enterprise-y posts.
        assert!(is_wih_startup_candidate(
            "Relay | Solutions Architect | Fortune 500 customers | Remote"
        ));
        // Chief / enterprise / senior architects still are.
        for post in [
            "MegaCorp | Chief Architect | Fortune 500 enterprise | Ohio",
            "MegaCorp | Enterprise Architect (Cloud) | publicly traded | Ohio",
            "MegaCorp | Senior Cloud Architect | NYSE-listed enterprise | Ohio",
            "MegaCorp | Sr. DevOps Engineer | Fortune 500 enterprise | Ohio",
        ] {
            assert!(!is_wih_startup_candidate(post), "{post}");
        }
        // Early-friendly startup context still overrides seniority.
        assert!(is_wih_startup_candidate(
            "Acme (YC W25) | Principal Security Engineer, interns welcome | enterprise SaaS"
        ));
    }

    #[test]
    fn show_hn_accepts_multi_track_products() {
        let hit = |title: &str| HnHit {
            object_id: "9".into(),
            title: Some(title.into()),
            url: Some("https://example.dev".into()),
            ..Default::default()
        };
        for title in [
            "Show HN: Kestrel – Open-source cloud security posture scanner",
            "Show HN: Tally – Self-hosted product analytics in one binary",
            "Show HN: Pipewise – Declarative data pipelines for Postgres and S3",
        ] {
            assert!(show_lead(&hit(title)).is_some(), "{title}");
        }
    }

    #[test]
    fn routes_interns_to_postings() {
        let comment = HnHit {
            object_id: "42".into(),
            comment_text: Some("Acme | Intern | Remote".into()),
            created_at: Some("2026-12-02T00:00:00Z".into()),
            ..Default::default()
        };
        let extracted = vec![
            ExtractedHnLead {
                company: "Acme".into(),
                has_intern_role: true,
                city: Some("Remote".into()),
                ..Default::default()
            },
            ExtractedHnLead {
                company: "Beta".into(),
                ..Default::default()
            },
        ];
        let (leads, postings) = route_extracted(extracted, &[&comment], "7");
        assert_eq!(postings.len(), 1);
        assert_eq!(postings[0].url, item_url("42"));
        assert_eq!(postings[0].remote, Some(true));
        assert!(postings[0].source_is_internship);
        assert_eq!(leads.len(), 1);
        assert_eq!(leads[0].company, "Beta");
        assert_eq!(leads[0].notes.as_deref(), Some(item_url("7").as_str()));
    }

    #[test]
    fn strips_html() {
        assert_eq!(plain_text("a<p>b &amp; <i>c</i>"), "a b & c");
    }
}
