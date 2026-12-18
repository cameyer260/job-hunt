use crate::ai::prompts::{
    build_form_d_classify_prompt, FormDClassifyBatchResponse, FormDClassifyInput,
};
use crate::ai::{run_json_with_retry, LlmRequest, LlmRunner, TaskKind};
use crate::config::{AiStageConfig, FiltersConfig};
use crate::http::HttpClient;
use crate::models::{RawStartupLead, SourceResult, SourceStatus};
use anyhow::{bail, Context, Result};
use chrono::{NaiveDate, Utc};
use quick_xml::events::Event;
use quick_xml::Reader;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use std::time::Instant;

const SOURCE: &str = "sec_form_d";
const MAX_XML_FETCHES: usize = 60;
const MAX_SEARCH_PAGES: usize = 10;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FormDFiling {
    pub accession_no: String,
    pub cik: String,
    pub entity_name: String,
    pub city: String,
    pub state: String,
    #[serde(default)]
    pub state_description: String,
    pub industry_group: String,
    pub entity_type: String,
    pub total_offering_usd: Option<u64>,
    pub total_amount_sold_usd: Option<u64>,
    pub filed_date: Option<NaiveDate>,
    /// True when `<yearOfInc><withinFiveYears>true</withinFiveYears>` is set; false when `<overFiveYears>true</overFiveYears>`.
    #[serde(default)]
    pub within_five_years: Option<bool>,
    #[serde(default)]
    pub year_of_inc: Option<u32>,
    /// `(full name, relationship)` for human related persons, best outreach contact first.
    pub executives: Vec<(String, String)>,
}

#[derive(Default)]
struct Person {
    first: String,
    last: String,
    relationships: Vec<String>,
    clarification: String,
}

pub fn parse_form_d_xml(
    xml: &str,
    accession_no: &str,
    cik: &str,
    filed_date: Option<NaiveDate>,
) -> Result<FormDFiling> {
    let mut filing = FormDFiling {
        accession_no: accession_no.to_string(),
        cik: cik.to_string(),
        filed_date,
        ..Default::default()
    };
    let mut reader = Reader::from_str(xml);
    let mut path: Vec<String> = Vec::new();
    let mut text = String::new();
    let mut person: Option<Person> = None;
    let mut people: Vec<Person> = Vec::new();

    loop {
        match reader.read_event().context("Malformed Form D XML")? {
            Event::Start(e) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                if name == "relatedPersonInfo" {
                    person = Some(Person::default());
                }
                path.push(name);
                text.clear();
            }
            Event::Text(t) => {
                let raw = String::from_utf8_lossy(&t);
                text.push_str(&html_escape::decode_html_entities(raw.as_ref()));
            }
            Event::CData(t) => text.push_str(&String::from_utf8_lossy(&t)),
            Event::End(_) => {
                let value = text.trim().to_string();
                text.clear();
                let Some(leaf) = path.pop() else { continue };
                let parent = path.last().map(String::as_str).unwrap_or("");
                let in_issuer = path.iter().any(|p| p == "primaryIssuer");

                if leaf == "relatedPersonInfo" {
                    people.extend(person.take());
                    continue;
                }
                if value.is_empty() {
                    continue;
                }
                if let Some(p) = person.as_mut() {
                    match leaf.as_str() {
                        "firstName" => p.first = value,
                        "lastName" => p.last = value,
                        "relationship" => p.relationships.push(value),
                        "relationshipClarification" => p.clarification = value,
                        _ => {}
                    }
                    continue;
                }
                match (parent, leaf.as_str()) {
                    ("primaryIssuer", "entityName") => filing.entity_name = value,
                    ("primaryIssuer", "entityType") => filing.entity_type = value,
                    ("yearOfInc", "withinFiveYears") if in_issuer => {
                        if value.eq_ignore_ascii_case("true") {
                            filing.within_five_years = Some(true);
                        }
                    }
                    ("yearOfInc", "overFiveYears") if in_issuer => {
                        if value.eq_ignore_ascii_case("true") {
                            filing.within_five_years = Some(false);
                        }
                    }
                    ("yearOfInc", "value") if in_issuer => {
                        filing.year_of_inc = value.parse::<u32>().ok();
                    }
                    ("issuerAddress", "city") if in_issuer => filing.city = value,
                    ("issuerAddress", "stateOrCountry") if in_issuer => filing.state = value,
                    ("issuerAddress", "stateOrCountryDescription") if in_issuer => {
                        filing.state_description = value
                    }
                    ("industryGroup", "industryGroupType") => filing.industry_group = value,
                    ("offeringSalesAmounts", "totalOfferingAmount") => {
                        filing.total_offering_usd = parse_usd(&value)
                    }
                    ("offeringSalesAmounts", "totalAmountSold") => {
                        filing.total_amount_sold_usd = parse_usd(&value)
                    }
                    _ => {}
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }

    if filing.entity_name.is_empty() {
        bail!("Form D XML for {accession_no} has no primaryIssuer/entityName");
    }

    let mut ranked: Vec<(u8, String, String)> = people
        .into_iter()
        .filter_map(|p| {
            let name = human_name(&p.first, &p.last)?;
            let mut relationship = p.relationships.join(", ");
            if !p.clarification.is_empty() && !is_placeholder(&p.clarification) {
                if relationship.is_empty() {
                    relationship = p.clarification.clone();
                } else {
                    relationship = format!("{relationship} ({})", p.clarification);
                }
            }
            Some((contact_priority(&relationship), name, relationship))
        })
        .collect();
    ranked.sort_by_key(|(priority, _, _)| *priority);
    filing.executives = ranked.into_iter().map(|(_, n, r)| (n, r)).collect();

    Ok(filing)
}

/// Parse a USD amount; `"Indefinite"` and other non-numeric values become `None`.
fn parse_usd(value: &str) -> Option<u64> {
    let cleaned: String = value
        .chars()
        .filter(|c| !matches!(c, '$' | ',' | ' '))
        .collect();
    cleaned
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map(|v| v.round() as u64)
}

fn is_placeholder(s: &str) -> bool {
    matches!(
        s.trim().to_ascii_lowercase().as_str(),
        "" | "n/a" | "na" | "n.a." | "none" | "-" | "--" | "." | "not applicable" | "[none]"
    )
}

static CORPORATE_PERSON: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(\b(llc|l\.l\.c|lp|l\.p|llp|gp|inc|corp|corporation|ltd|limited|fund|capital|partners|management|ventures|holdings|trust|advisors|company)\b)",
    )
    .unwrap()
});

/// Join first/last into a display name, or `None` when the "person" is an entity or placeholder.
fn human_name(first: &str, last: &str) -> Option<String> {
    let (first, last) = (first.trim(), last.trim());
    if is_placeholder(first) || is_placeholder(last) {
        return None;
    }
    let full = format!("{first} {last}");
    if CORPORATE_PERSON.is_match(&full) {
        return None;
    }
    Some(title_case_if_shouting(&full))
}

fn contact_priority(relationship: &str) -> u8 {
    static TOP: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(ceo|cto|founder|co-founder|cofounder|chief (executive|technology))\b")
            .unwrap()
    });
    let lower = relationship.to_ascii_lowercase();
    if TOP.is_match(relationship) {
        0
    } else if lower.contains("executive officer") {
        1
    } else if lower.contains("director") {
        2
    } else {
        3
    }
}

/// SEC filers often type in ALL CAPS (or all lowercase); normalize those for display.
fn title_case_if_shouting(s: &str) -> String {
    let has_upper = s.chars().any(char::is_uppercase);
    let has_lower = s.chars().any(char::is_lowercase);
    if has_upper && has_lower {
        return s.to_string();
    }
    s.split_whitespace()
        .map(|w| {
            let mut chars = w.chars();
            match chars.next() {
                Some(c) => c
                    .to_uppercase()
                    .chain(chars.flat_map(char::to_lowercase))
                    .collect::<String>(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

static VEHICLE_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?ix)
        \b(funds?|partners|capital|ventures|holdings|holdco|invest\s?co|syndicate|opportunity|opportunities|
           credit|realty|properties|trust|reit|advisors|advisers|management|assets?|lp|llp|lllp|feeder|
           offshore|special\s+purpose|acquisition\s+corp(oration)?)\b
        | \bspv
        | spv\b
        | \bl\.\s?p\.
        | \bseries\s+of\b
        | \bfund\s?[ivx0-9]+\b
        ",
    )
    .unwrap()
});

/// Whether an issuer name looks like an investment vehicle / SPV / real-asset entity.
fn is_vehicle_name(name: &str) -> bool {
    VEHICLE_NAME.is_match(name)
}

/// Positive tech hint, required for the catch-all "Other" industry.
fn has_tech_name_hint(name: &str) -> bool {
    static WORDS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)(\b(ai|a\.i\.|labs?|software|tech|technology|technologies|data|cloud|robotics|systems|cyber|security|analytics|computing|compute|platforms?|apps?|digital|quantum|intelligence|dev|saas|networks?|automation|logic|api)\b|\.(ai|io|dev|app)\b)",
        )
        .unwrap()
    });
    // Case-sensitive camel-case suffix, e.g. "AcmeAI".
    static AI_SUFFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[a-z]AI\b").unwrap());
    WORDS.is_match(name) || AI_SUFFIX.is_match(name)
}

/// Stronger software hint, required for health-care issuers. Covers every target track
/// (SWE, cloud / DevOps / infra, cybersecurity, enterprise systems, data).
fn has_software_name_hint(name: &str) -> bool {
    static WORDS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)(\b(ai|software|data|analytics|digital|cloud|platforms?|tech|technologies|intelligence|saas|apps?|cyber\w*|security|infra|infrastructure|devops|enterprise|networks?)\b|\.(ai|io)\b)",
        )
        .unwrap()
    });
    static AI_SUFFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[a-z]AI\b").unwrap());
    WORDS.is_match(name) || AI_SUFFIX.is_match(name)
}

fn is_non_tech_name(name: &str) -> bool {
    static WORDS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)\b(therapeutics|pharma|pharmaceuticals?|bio|biosciences?|biotech|biologics|oncology|energy|fusion|metals?|alloys?|studios?|films?|pictures|productions|holdco|oil|gas|petroleum|mining|minerals|brewing|brewery|distillery|restaurants?|hospitality|hotels?|apartments|multifamily|land|farms?|construction|dst)\b",
        )
        .unwrap()
    });
    WORDS.is_match(name)
}

fn is_clinical_health_name(name: &str) -> bool {
    static WORDS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)\b(medical|clinic|clinical|surgery|surgical|dental|diagnostics|hospital|practice|medtech|orthopedic|cardio|neuro|genomics|genetics|diagnostics?)\b",
        )
        .unwrap()
    });
    WORDS.is_match(name)
}

pub fn is_target_tech_form_d(filing: &FormDFiling, min_usd: u64, max_usd: u64) -> bool {
    let name = filing.entity_name.trim();
    if name.is_empty() || is_vehicle_name(name) || is_non_tech_name(name) {
        return false;
    }
    let entity_type = filing.entity_type.to_ascii_lowercase();
    if entity_type.contains("limited partnership") || entity_type.contains("trust") {
        return false;
    }

    let is_corp = entity_type.contains("corporation");
    let industry_ok = match filing.industry_group.trim().to_ascii_lowercase().as_str() {
        "other technology" | "computers" => true,
        // Legacy telecoms (overFiveYears without a modern tech/software name hint) are incumbents,
        // not early-stage startups.
        "telecommunications" => filing.within_five_years != Some(false) || has_tech_name_hint(name),
        "other" => has_tech_name_hint(name),
        "health care" | "other health care" => {
            !is_clinical_health_name(name)
                && (has_software_name_hint(name) || (is_corp && has_tech_name_hint(name)))
        }
        // Allowlist: funds, real estate, energy, biotech, finance, retail, etc. all drop here.
        _ => false,
    };

    industry_ok
        && filing
            .total_offering_usd
            .or(filing.total_amount_sold_usd)
            .is_some_and(|amt| min_usd <= amt && amt <= max_usd)
}

/// Returns true for ambiguous in-range corporate filings (e.g. `Other Health Care` or
/// `Business Services` corporations without an explicit tech keyword in their legal name) that
/// should be checked by a single batched LLM tie-breaker rather than silently dropped.
pub fn is_ambiguous_form_d_corp(filing: &FormDFiling, min_usd: u64, max_usd: u64) -> bool {
    if is_target_tech_form_d(filing, min_usd, max_usd) {
        return false;
    }
    let name = filing.entity_name.trim();
    if name.is_empty() || is_vehicle_name(name) || is_non_tech_name(name) || is_clinical_health_name(name) {
        return false;
    }
    if !filing.entity_type.to_ascii_lowercase().contains("corporation") {
        return false;
    }
    let in_range = filing
        .total_offering_usd
        .or(filing.total_amount_sold_usd)
        .is_some_and(|amt| min_usd <= amt && amt <= max_usd);
    if !in_range {
        return false;
    }
    matches!(
        filing.industry_group.trim().to_ascii_lowercase().as_str(),
        "other health care" | "health care" | "business services" | "other"
    )
}

/// Classify a batch of ambiguous corporate Form D filings with a single tool-free LLM call.
pub async fn classify_ambiguous_form_d(
    filings: &[FormDFiling],
    runner: &dyn LlmRunner,
    extract_cfg: &AiStageConfig,
) -> Result<HashMap<String, (bool, bool)>> {
    if filings.is_empty() {
        return Ok(HashMap::new());
    }
    let payload: Vec<FormDClassifyInput> = filings
        .iter()
        .map(|f| FormDClassifyInput {
            accession_no: f.accession_no.clone(),
            entity_name: f.entity_name.clone(),
            industry_group: f.industry_group.clone(),
            entity_type: f.entity_type.clone(),
            city: f.city.clone(),
            state: f.state.clone(),
            offering_usd: f.total_offering_usd.or(f.total_amount_sold_usd),
            within_five_years: f.within_five_years,
        })
        .collect();
    let (system_prompt, user_prompt, schema) =
        build_form_d_classify_prompt(&serde_json::to_string(&payload)?);
    let req = LlmRequest {
        system_prompt,
        user_prompt,
        json_schema: Some(schema),
        task_kind: TaskKind::Extract,
    };
    let resp: FormDClassifyBatchResponse = run_json_with_retry(runner, &req, extract_cfg).await?;
    Ok(resp
        .decisions
        .into_iter()
        .map(|d| (d.accession_no, (d.likely_hires_swes, d.is_pure_software_ai)))
        .collect())
}

#[derive(Debug, Clone)]
struct SearchHit {
    accession_no: String,
    cik: String,
    file_date: Option<NaiveDate>,
    display_name: String,
}

/// Returns `(raw hit count, parsed hits)` for one EDGAR full-text search page.
fn parse_search_hits(body: &str) -> Result<(usize, Vec<SearchHit>)> {
    let root: Value = serde_json::from_str(body).context("EDGAR search returned non-JSON")?;
    let hits = root["hits"]["hits"]
        .as_array()
        .context("SCHEMA: EDGAR search response missing hits.hits[]")?;
    let parsed = hits
        .iter()
        .filter_map(|h| {
            let accession_no = h["_id"].as_str()?.split(':').next()?.to_string();
            if accession_no.is_empty() {
                return None;
            }
            let src = &h["_source"];
            Some(SearchHit {
                accession_no,
                cik: src["ciks"][0].as_str().unwrap_or_default().to_string(),
                file_date: src["file_date"]
                    .as_str()
                    .and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok()),
                display_name: src["display_names"][0]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
            })
        })
        .collect();
    Ok((hits.len(), parsed))
}

/// `"Acme Inc.  (CIK 0001234567)"` -> `"Acme Inc."`
fn strip_cik_suffix(display_name: &str) -> &str {
    display_name
        .split("(CIK")
        .next()
        .unwrap_or(display_name)
        .trim()
}

fn primary_doc_url(cik: &str, accession_no: &str) -> String {
    format!(
        "https://www.sec.gov/Archives/edgar/data/{}/{}/primary_doc.xml",
        cik.trim_start_matches('0'),
        accession_no.replace('-', "")
    )
}

async fn fetch_filing_xml(http: &HttpClient, hit: &SearchHit) -> Result<String> {
    // The accession prefix is the *filer's* CIK. When a filing agent submitted it, the
    // document lives under the issuer's CIK instead, so fall back to that.
    let filer_cik = hit.accession_no.split('-').next().unwrap_or_default();
    let mut url = primary_doc_url(filer_cik, &hit.accession_no);
    let mut resp = http.get_text(&url).await?;
    if matches!(resp.status, 502..=504) {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        resp = http.get_text(&url).await?;
    }
    if resp.status == 404
        && !hit.cik.is_empty()
        && hit.cik.trim_start_matches('0') != filer_cik.trim_start_matches('0')
    {
        url = primary_doc_url(&hit.cik, &hit.accession_no);
        resp = http.get_text(&url).await?;
    }
    if resp.status != 200 {
        bail!("HTTP {} for {url}", resp.status);
    }
    Ok(resp.body)
}

fn format_millions(amount: u64) -> String {
    let m = format!("{:.1}", amount as f64 / 1_000_000.0);
    format!("${}M", m.trim_end_matches(".0"))
}

fn is_us_state_code(code: &str) -> bool {
    matches!(
        code,
        "AL" | "AK" | "AZ" | "AR" | "CA" | "CO" | "CT" | "DE" | "DC" | "FL" | "GA" | "HI" | "ID"
            | "IL" | "IN" | "IA" | "KS" | "KY" | "LA" | "ME" | "MD" | "MA" | "MI" | "MN" | "MS"
            | "MO" | "MT" | "NE" | "NV" | "NH" | "NJ" | "NM" | "NY" | "NC" | "ND" | "OH" | "OK"
            | "OR" | "PA" | "RI" | "SC" | "SD" | "TN" | "TX" | "UT" | "VT" | "VA" | "WA" | "WV"
            | "WI" | "WY" | "PR"
    )
}

fn to_lead(filing: &FormDFiling) -> RawStartupLead {
    let amount = filing.total_offering_usd.or(filing.total_amount_sold_usd);
    let stage = match amount {
        Some(a) if a <= 8_000_000 => "Seed (estimated from Form D)",
        Some(a) if a <= 25_000_000 => "Series A (estimated from Form D)",
        _ => "Series B / Growth (estimated from Form D)",
    };
    let state_code = filing.state.trim().to_ascii_uppercase();
    let region = if is_us_state_code(&state_code) {
        state_code
    } else if !filing.state_description.trim().is_empty() {
        title_case_if_shouting(filing.state_description.trim())
    } else {
        state_code
    };
    let city = [title_case_if_shouting(&filing.city), region]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(", ");
    let contact = filing.executives.first();

    RawStartupLead {
        company: filing.entity_name.clone(),
        // "Other Technology" also covers physical products. Require actual
        // software evidence before awarding the software/AI ranking bonus.
        sw_ai_focus: Some(has_software_name_hint(&filing.entity_name)),
        city,
        stage_or_batch: stage.to_string(),
        signal: match amount {
            Some(a) => format!("SEC Form D: {} offering", format_millions(a)),
            None => "SEC Form D filing".to_string(),
        },
        signal_date: filing.filed_date,
        amount_usd: amount,
        source: SOURCE.to_string(),
        contact_name: contact.map(|(n, _)| n.clone()),
        contact_title: contact.map(|(_, t)| t.clone()),
        notes: Some(format!(
            "Form D {} ({})",
            filing.accession_no, filing.industry_group
        )),
        ..Default::default()
    }
}

pub async fn fetch_sec_form_d(
    http: &HttpClient,
    filters: &FiltersConfig,
) -> (Vec<RawStartupLead>, SourceResult) {
    fetch_sec_form_d_with_llm(http, filters, None, &AiStageConfig {
        harness: String::new(),
        model: String::new(),
        effort: String::new(),
    })
    .await
}

pub async fn fetch_sec_form_d_with_llm(
    http: &HttpClient,
    filters: &FiltersConfig,
    runner: Option<&dyn LlmRunner>,
    extract_cfg: &AiStageConfig,
) -> (Vec<RawStartupLead>, SourceResult) {
    let started = Instant::now();
    let elapsed = || started.elapsed().as_millis() as u64;
    let end = Utc::now().date_naive();
    let start = end - chrono::Duration::days(i64::from(filters.sec_lookback_days));

    let mut candidates: Vec<SearchHit> = Vec::new();
    let mut seen_ciks = HashSet::new();
    let mut warnings = Vec::new();
    let mut http_status = None;
    let mut offset = 0usize;
    let mut fetched = 0usize;

    for _ in 0..MAX_SEARCH_PAGES {
        let url = format!(
            "https://efts.sec.gov/LATEST/search-index?forms=D&dateRange=custom&startdt={start}&enddt={end}&from={offset}"
        );
        let page = match http.get_text(&url).await {
            Ok(r) => {
                http_status = Some(r.status);
                if r.status == 200 {
                    parse_search_hits(&r.body)
                } else {
                    Err(anyhow::anyhow!("EDGAR search returned HTTP {}", r.status))
                }
            }
            Err(e) => Err(e),
        };
        let (raw_count, hits) = match page {
            Ok(p) => p,
            Err(e) if fetched == 0 => {
                return (
                    Vec::new(),
                    SourceResult::failed(SOURCE, http_status, elapsed(), format!("{e:#}")),
                );
            }
            Err(e) => {
                warnings.push(format!("EDGAR search page at from={offset} failed: {e:#}"));
                break;
            }
        };
        if raw_count == 0 {
            break;
        }
        offset += raw_count;
        fetched += raw_count;

        for hit in hits {
            let name = strip_cik_suffix(&hit.display_name);
            if is_vehicle_name(name) {
                continue;
            }
            let key = if hit.cik.is_empty() {
                hit.accession_no.clone()
            } else {
                hit.cik.clone()
            };
            if seen_ciks.insert(key) {
                candidates.push(hit);
            }
        }
        if candidates.len() >= MAX_XML_FETCHES {
            break;
        }
    }

    candidates.sort_by_key(|h| std::cmp::Reverse(h.file_date));
    candidates.truncate(MAX_XML_FETCHES);

    let mut leads = Vec::new();
    let mut ambiguous: Vec<FormDFiling> = Vec::new();
    let mut failures = 0usize;
    let mut first_failure = None;
    for hit in &candidates {
        let parsed = fetch_filing_xml(http, hit).await.and_then(|xml| {
            parse_form_d_xml(&xml, &hit.accession_no, &hit.cik, hit.file_date)
        });
        match parsed {
            Ok(filing) => {
                if is_target_tech_form_d(
                    &filing,
                    filters.sec_min_offering_usd,
                    filters.sec_max_offering_usd,
                ) {
                    leads.push(to_lead(&filing));
                } else if is_ambiguous_form_d_corp(
                    &filing,
                    filters.sec_min_offering_usd,
                    filters.sec_max_offering_usd,
                ) {
                    ambiguous.push(filing);
                }
            }
            Err(e) => {
                failures += 1;
                first_failure.get_or_insert_with(|| format!("{e:#}"));
            }
        }
    }
    if let Some(r) = runner {
        if !ambiguous.is_empty() {
            match classify_ambiguous_form_d(&ambiguous, r, extract_cfg).await {
                Ok(decisions) => {
                    for filing in &ambiguous {
                        if let Some(&(keep, pure_sw)) = decisions.get(&filing.accession_no) {
                            if keep {
                                let mut lead = to_lead(filing);
                                lead.sw_ai_focus = Some(pure_sw);
                                leads.push(lead);
                            }
                        }
                    }
                }
                Err(e) => {
                    warnings.push(format!("Form D LLM triage failed (kept deterministic matches only): {e:#}"));
                }
            }
        }
    }
    if let Some(first) = first_failure {
        warnings.push(format!(
            "{failures}/{} Form D XML fetches failed (first: {first})",
            candidates.len()
        ));
    }

    let mut result = SourceResult::ok(SOURCE, http_status, fetched, leads.len(), elapsed());
    if !candidates.is_empty() && failures == candidates.len() {
        result.status = SourceStatus::Failed;
        result.error = Some("Every Form D XML fetch failed".to_string());
    } else if !warnings.is_empty() {
        result.status = SourceStatus::Partial;
    }
    result.warnings = warnings;
    (leads, result)
}

#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = r#"<?xml version="1.0"?>
<edgarSubmission>
  <primaryIssuer>
    <cik>0001999999</cik>
    <entityName>Acme Robotics &amp; AI, Inc.</entityName>
    <issuerAddress><street1>1 Main St</street1><city>SAN FRANCISCO</city><stateOrCountry>CA</stateOrCountry></issuerAddress>
    <entityType>Corporation</entityType>
  </primaryIssuer>
  <relatedPersonsList>
    <relatedPersonInfo>
      <relatedPersonName><firstName>N/A</firstName><lastName>Acme GP LLC</lastName></relatedPersonName>
      <relatedPersonAddress><city>Elsewhere</city></relatedPersonAddress>
      <relatedPersonRelationshipList><relationship>Promoter</relationship></relatedPersonRelationshipList>
    </relatedPersonInfo>
    <relatedPersonInfo>
      <relatedPersonName><firstName>Dana</firstName><lastName>Board</lastName></relatedPersonName>
      <relatedPersonRelationshipList><relationship>Director</relationship></relatedPersonRelationshipList>
    </relatedPersonInfo>
    <relatedPersonInfo>
      <relatedPersonName><firstName>Jane</firstName><lastName>Doe</lastName></relatedPersonName>
      <relatedPersonRelationshipList><relationship>Executive Officer</relationship><relationship>Director</relationship></relatedPersonRelationshipList>
      <relationshipClarification>CEO</relationshipClarification>
    </relatedPersonInfo>
  </relatedPersonsList>
  <offeringData>
    <industryGroup><industryGroupType>Other Technology</industryGroupType></industryGroup>
    <offeringSalesAmounts>
      <totalOfferingAmount>4500000</totalOfferingAmount>
      <totalAmountSold>3000000</totalAmountSold>
    </offeringSalesAmounts>
  </offeringData>
</edgarSubmission>"#;

    fn filing(name: &str, industry: &str, amount: Option<u64>) -> FormDFiling {
        FormDFiling {
            entity_name: name.into(),
            industry_group: industry.into(),
            entity_type: "Corporation".into(),
            total_offering_usd: amount,
            ..Default::default()
        }
    }

    fn target(f: &FormDFiling) -> bool {
        is_target_tech_form_d(f, 1_500_000, 50_000_000)
    }

    #[test]
    fn parses_form_d_xml() {
        let date = NaiveDate::from_ymd_opt(2026, 12, 1);
        let f = parse_form_d_xml(XML, "0001999999-26-000001", "0001999999", date).unwrap();
        assert_eq!(f.entity_name, "Acme Robotics & AI, Inc.");
        assert_eq!(f.entity_type, "Corporation");
        assert_eq!(f.city, "SAN FRANCISCO");
        assert_eq!(f.state, "CA");
        assert_eq!(f.industry_group, "Other Technology");
        assert_eq!(f.total_offering_usd, Some(4_500_000));
        assert_eq!(f.total_amount_sold_usd, Some(3_000_000));
        assert_eq!(f.executives.len(), 2);
        assert_eq!(f.executives[0].0, "Jane Doe");
        assert!(f.executives[0].1.contains("CEO"));
        assert!(target(&f));

        let lead = to_lead(&f);
        assert_eq!(lead.city, "San Francisco, CA");
        assert_eq!(lead.stage_or_batch, "Seed (estimated from Form D)");
        assert_eq!(lead.signal, "SEC Form D: $4.5M offering");
        assert_eq!(lead.contact_name.as_deref(), Some("Jane Doe"));
        assert_eq!(lead.signal_date, date);
    }

    #[test]
    fn indefinite_amount_falls_back_to_sold() {
        let xml = XML.replace(">4500000<", ">Indefinite<");
        let f = parse_form_d_xml(&xml, "a", "b", None).unwrap();
        assert_eq!(f.total_offering_usd, None);
        assert!(target(&f));
    }

    #[test]
    fn rejects_xml_without_entity_name() {
        assert!(parse_form_d_xml("<edgarSubmission></edgarSubmission>", "a", "b", None).is_err());
    }

    #[test]
    fn keeps_tech_startups() {
        for (name, industry) in [
            ("Acme, Inc.", "Other Technology"),
            ("Widget Corp", "Computers"),
            ("Signalwave Inc", "Telecommunications"),
            ("Nimbus AI, Inc.", "Other"),
            ("QuillAI Inc.", "Other"),
            ("Orbit Software LLC", "Other"),
            ("CareLoop AI, Inc.", "Other Health Care"),
            ("Trustworthy Data Inc", "Other Technology"),
        ] {
            assert!(target(&filing(name, industry, Some(5_000_000))), "{name}");
        }
    }

    #[test]
    fn keeps_cyber_cloud_enterprise_issuers() {
        let names = [
            "Ironclad Cyber, Inc.",
            "Halo Cybersecurity LLC",
            "Cyberwall Labs LLC",
            "Bastion Security LLC",
            "Northwind Infra LLC",
            "Northwind Infrastructure LLC",
            "Stackline DevOps LLC",
            "Meridian Enterprise LLC",
            "Lattice Networks LLC",
            "Relay Network LLC",
            "Stratus Cloud LLC",
        ];
        for name in names {
            assert!(has_software_name_hint(name), "{name}");
            // LLCs in health-care categories need the stronger software hint to be kept.
            let llc = FormDFiling {
                entity_type: "Limited Liability Company".into(),
                ..filing(name, "Other Health Care", Some(5_000_000))
            };
            assert!(target(&llc), "{name}");
            // Track-relevant names also earn the pure software ranking flag.
            let lead = to_lead(&filing(name, "Other Technology", Some(5_000_000)));
            assert_eq!(lead.sw_ai_focus, Some(true), "{name}");
        }
        for name in ["Mercy Health LLC", "Acme Medical Security LLC", "Bayview Enterprises LLC"] {
            let llc = FormDFiling {
                entity_type: "Limited Liability Company".into(),
                ..filing(name, "Other Health Care", Some(5_000_000))
            };
            assert!(!target(&llc), "{name}");
        }
    }

    #[test]
    fn rejects_funds_and_spvs() {
        for name in [
            "Sequoia Growth Fund XI",
            "AI Frontier Fund II, L.P.",
            "Acme SPV 3 LLC",
            "CGF2021 LLC, a series of Angel Syndicate",
            "Blue Harbor Capital LLC",
            "Northside Ventures",
            "Summit Holdings Inc.",
            "XY Opportunity I LP",
            "Main Street Realty Trust",
            "Zeta Acquisition Corp",
            "AB InvestCo LLC",
        ] {
            assert!(
                !target(&filing(name, "Other Technology", Some(5_000_000))),
                "{name}"
            );
        }
    }

    #[test]
    fn rejects_non_tech_industries_and_out_of_range() {
        for industry in [
            "Pooled Investment Fund",
            "Biotechnology",
            "Pharmaceuticals",
            "Commercial",
            "REITS and Finance",
            "Oil and Gas",
            "Restaurants",
            "Manufacturing",
        ] {
            assert!(
                !target(&filing("Acme AI Inc", industry, Some(5_000_000))),
                "{industry}"
            );
        }
        assert!(!target(&filing("Joe's Bakery Inc", "Other", Some(5_000_000))));
        assert!(!target(&filing("Mercy Clinic Inc", "Other Health Care", Some(5_000_000))));
        for amount in [None, Some(1_000_000), Some(80_000_000)] {
            assert!(!target(&filing("Acme Inc", "Computers", amount)));
        }
        for amount in [1_500_000, 50_000_000] {
            assert!(target(&filing("Acme Inc", "Computers", Some(amount))));
        }
    }

    #[test]
    fn parses_search_hits_and_builds_url() {
        let body = r#"{"hits":{"hits":[{"_id":"0001999999-26-000001:primary_doc.xml",
            "_source":{"ciks":["0001999999"],"file_date":"2026-12-01",
            "display_names":["Acme Inc.  (CIK 0001999999)"]}}]}}"#;
        let (count, hits) = parse_search_hits(body).unwrap();
        assert_eq!(count, 1);
        assert_eq!(strip_cik_suffix(&hits[0].display_name), "Acme Inc.");
        assert_eq!(
            primary_doc_url("0001999999", &hits[0].accession_no),
            "https://www.sec.gov/Archives/edgar/data/1999999/000199999926000001/primary_doc.xml"
        );
        assert!(parse_search_hits("{}").is_err());
    }
}
