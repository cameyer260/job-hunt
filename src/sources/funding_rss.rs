use crate::ai::prompts::{build_rss_extract_prompt, ExtractedFundingLead, FundingExtractBatchResponse};
use crate::ai::{run_json_with_retry, LlmRequest, LlmRunner, TaskKind};
use crate::config::{AiStageConfig, RssFeedConfig};
use crate::http::HttpClient;
use crate::models::{RawStartupLead, SourceResult, SourceStatus};
use anyhow::{bail, Result};
use chrono::{DateTime, NaiveDate, Utc};
use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::LazyLock;
use std::time::Instant;

const SOURCE: &str = "funding_rss";
const BATCH_SIZE: usize = 25;
const SNIPPET_CHARS: usize = 600;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RssItem {
    pub feed_name: String,
    pub title: String,
    pub link: String,
    pub pub_date: Option<NaiveDate>,
    pub description: String,
}

#[derive(Default)]
struct PartialItem {
    title: String,
    link: String,
    published: String,
    updated: String,
    summary: String,
    content: String,
}

impl PartialItem {
    fn field_mut(&mut self, tag: &str) -> Option<&mut String> {
        match tag {
            "title" => Some(&mut self.title),
            "link" => Some(&mut self.link),
            "pubDate" | "published" | "dc:date" => Some(&mut self.published),
            "updated" => Some(&mut self.updated),
            "description" | "summary" => Some(&mut self.summary),
            "content:encoded" | "content" => Some(&mut self.content),
            _ => None,
        }
    }

    fn finish(self, feed_name: &str) -> Option<RssItem> {
        let title = clean_text(&self.title, usize::MAX);
        if title.is_empty() {
            return None;
        }
        let body = if self.summary.trim().is_empty() {
            &self.content
        } else {
            &self.summary
        };
        Some(RssItem {
            feed_name: feed_name.to_string(),
            title,
            link: self.link.trim().to_string(),
            pub_date: parse_feed_date(&self.published).or_else(|| parse_feed_date(&self.updated)),
            description: clean_text(body, SNIPPET_CHARS),
        })
    }
}

/// Atom `<link href="..." rel="...">`: only the article ("alternate") link counts.
fn atom_href(e: &BytesStart) -> Option<String> {
    let mut href = None;
    for attr in e.attributes().flatten() {
        let value = String::from_utf8_lossy(&attr.value);
        match attr.key.as_ref() {
            b"href" => href = Some(html_escape::decode_html_entities(value.as_ref()).into_owned()),
            b"rel" if value.as_ref() != "alternate" => return None,
            _ => {}
        }
    }
    href
}

pub fn parse_rss_xml(feed_name: &str, xml: &str) -> Result<Vec<RssItem>> {
    let mut reader = Reader::from_str(xml.trim_start_matches('\u{feff}').trim_start());
    reader.config_mut().check_end_names = false;

    let mut items = Vec::new();
    let mut item: Option<PartialItem> = None;
    // Direct child of the current item being captured, plus nesting depth below the item.
    let mut field: Option<String> = None;
    let mut depth = 0usize;
    let mut saw_feed_root = false;

    loop {
        let event = match reader.read_event() {
            Ok(ev) => ev,
            // Keep what parsed cleanly from a truncated or slightly malformed feed.
            Err(_) if !items.is_empty() => break,
            Err(e) => bail!("Malformed XML in feed {feed_name}: {e}"),
        };
        match event {
            Event::Start(e) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                if matches!(name.as_str(), "rss" | "feed" | "rdf:RDF" | "channel") {
                    saw_feed_root = true;
                }
                match item.as_mut() {
                    None if name == "item" || name == "entry" => {
                        item = Some(PartialItem::default());
                        depth = 0;
                    }
                    None => {}
                    Some(it) => {
                        if depth == 0 {
                            if name == "link" {
                                if let Some(href) = atom_href(&e) {
                                    it.link = href;
                                }
                            }
                            field = Some(name);
                        }
                        depth += 1;
                    }
                }
            }
            Event::Empty(e) => {
                if let Some(it) = item.as_mut() {
                    if depth == 0 && e.name().as_ref() == b"link" {
                        if let Some(href) = atom_href(&e) {
                            it.link = href;
                        }
                    }
                }
            }
            Event::Text(t) => {
                if let (Some(it), Some(f)) = (item.as_mut(), field.as_deref()) {
                    if let Some(buf) = it.field_mut(f) {
                        let raw = String::from_utf8_lossy(&t);
                        buf.push_str(&html_escape::decode_html_entities(raw.as_ref()));
                    }
                }
            }
            Event::CData(t) => {
                if let (Some(it), Some(f)) = (item.as_mut(), field.as_deref()) {
                    if let Some(buf) = it.field_mut(f) {
                        buf.push_str(&String::from_utf8_lossy(&t));
                    }
                }
            }
            Event::End(_) => {
                if item.is_some() {
                    if depth == 0 {
                        items.extend(item.take().and_then(|it| it.finish(feed_name)));
                        field = None;
                    } else {
                        depth -= 1;
                        if depth == 0 {
                            field = None;
                        }
                    }
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }

    if !saw_feed_root && items.is_empty() {
        bail!("SCHEMA: feed {feed_name} is not RSS or Atom (no <rss>/<feed> root)");
    }
    Ok(items)
}

fn parse_feed_date(raw: &str) -> Option<NaiveDate> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    DateTime::parse_from_rfc2822(raw)
        .or_else(|_| DateTime::parse_from_rfc3339(raw))
        .map(|d| d.date_naive())
        .ok()
        .or_else(|| {
            raw.get(..10)
                .and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok())
        })
}

/// Strip HTML tags, decode entities, collapse whitespace, and cap length.
fn clean_text(html: &str, max_chars: usize) -> String {
    static BLOCKS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?is)<script\b.*?</script>|<style\b.*?</style>|<!--.*?-->").unwrap()
    });
    static TAGS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)</?[a-zA-Z!][^>]*>").unwrap());
    let without_blocks = BLOCKS.replace_all(html, " ");
    let without_tags = TAGS.replace_all(&without_blocks, " ");
    let decoded = html_escape::decode_html_entities(without_tags.as_ref());
    let collapsed = decoded.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        collapsed
    } else {
        collapsed.chars().take(max_chars).collect()
    }
}

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid built-in regex")
}

static MONEY: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)[$€£]\s?(\d[\d,]*(?:\.\d+)?)\s?(billion|million|thousand|mn|bn|m|b|k)\b")
});
static EARLY_ROUND: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)\b(pre-seed|preseed|seed|series [ab])\b"));
static LATE_ROUND: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\bseries [c-k]\b"));
static RAISE_VERB: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\b(raises|raised|raising|raise)\b"));
static OTHER_ACTION: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)\b(secures|secured|lands|landed|bags|nabs|closes|closed|snags|scores|nets|reels in|funding|financing|backed by|led by|investment)\b")
});
/// An unpriced round, e.g. "closes Foo-led round".
static CLOSED_ROUND: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)\b(closes|closed|lands|secures|raises)\b[^.]{0,40}\bround\b")
});
/// Startup launch headlines naming funding, e.g. "Ex-Palantir execs launch Dream with $17M".
static LAUNCH_WITH_MONEY: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)\b(launch(?:es|ed|ing)?|debuts?|debuted|unveils?|unveiled|emerges?)\b[^.]{0,80}\bwith\s+[$€£]\s?\d")
});
static FUNDING_WORD: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)\b(funding|financing|round|backed by|led by|investors)\b"));
static TITLE_NOISE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)\b(billion|ipo|spac|acquires|acquired|acquire|acquisition|merger|merges|layoffs|lays off|shuts down|shutting down|bankruptcy|event series|strictlyvc|techcrunch disrupt|disrupt 20\d\d|at disrupt|podcast|weekly roundup|week in review|funding report|funding rounds|week['’]s (\d+ )?biggest|startup funding (triples|doubles|hits|surges|falls|soars))\b|[$€£]\s?\d[\d,.]*\s?(b|bn)\b")
});
static VC_FUND: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)\b(new fund|venture fund|vc fund|debut fund|flagship fund|oversubscribed fund|(first|second|third|fourth|fifth) fund|fund (i{1,3}|iv|v|vi)\b|closes\b.{0,40}\bfund\b)")
});
/// "$200M fund", "$50M early-stage fund" (but not "$5M to fund expansion").
static AMOUNT_FUND: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)[$€£]\s?\d[\d,.]*\s?(?:billion|million|mn|bn|m|b)?\+?\s+((?:[\w-]+\s+){0,3})fund\b")
});
static NON_SOFTWARE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)\b(biotech|biotechnology|therapeutics|pharma|pharmaceutical|clinical trials?|drug|drugs|oncology|real estate|battery plant|mining|oil and gas|restaurant chain|beverage|cosmetics|fashion brand)\b")
});
/// Overrides `NON_SOFTWARE` for software / cloud / security / enterprise-systems / data startups
/// that sell into non-software industries (every target track, not only SWE).
static SOFTWARE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)\b(software|ai|artificial intelligence|machine learning|platform|saas|api|developers?|app|data|cloud|automation|cybersecurity|security|devops|infrastructure|data cent(?:er|re)s?|enterprise|erp|analytics|observability|networking|identity)\b")
});

fn amount_to_usd(number: &str, unit: &str) -> Option<u64> {
    let n: f64 = number.replace(',', "").parse().ok()?;
    let multiplier = match unit.to_ascii_lowercase().as_str() {
        "billion" | "bn" | "b" => 1e9,
        "million" | "mn" | "m" => 1e6,
        "thousand" | "k" => 1e3,
        _ => return None,
    };
    Some((n * multiplier).round() as u64)
}

/// First dollar amount in the text (non-USD currencies are not converted, so they are skipped).
fn first_usd_amount(text: &str) -> Option<u64> {
    MONEY
        .captures_iter(text)
        .find(|c| c[0].starts_with('$'))
        .and_then(|c| amount_to_usd(&c[1], &c[2]))
}

fn is_vc_fund_news(title: &str, description: &str) -> bool {
    static FIRM: LazyLock<Regex> = LazyLock::new(|| {
        re(r"(?i)\b(venture capital firm|vc firm|venture firm)\b[^.]{0,100}\b(raised|raises|closed|closes)\b[^.]{0,60}\bfund\b")
    });
    VC_FUND.is_match(title)
        || AMOUNT_FUND
            .captures_iter(title)
            .any(|c| !c[1].split_whitespace().any(|w| w.eq_ignore_ascii_case("to")))
        || FIRM.is_match(description)
}

pub fn is_funding_candidate(item: &RssItem) -> bool {
    let title = item.title.as_str();
    let text = format!("{} {}", item.title, item.description);

    // Prefer funding signal in the title; allow description fallback only when it names an
    // explicit early-stage round (pre-seed / seed / Series A / Series B), preventing macro
    // opinion pieces mentioning "$10 billion in funding" from leaking through.
    let title_early = EARLY_ROUND.is_match(title);
    let title_money = MONEY.is_match(title);
    let desc_early = EARLY_ROUND.is_match(&item.description);
    let has_signal = title_early
        || desc_early
        || CLOSED_ROUND.is_match(title)
        || LAUNCH_WITH_MONEY.is_match(title)
        || (RAISE_VERB.is_match(title) && (title_money || FUNDING_WORD.is_match(title)))
        || (OTHER_ACTION.is_match(title) && title_money);
    if !has_signal {
        return false;
    }

    // Noise terms are checked on the title: descriptions routinely mention past
    // acquisitions or "billion-dollar markets" for perfectly good seed rounds.
    if TITLE_NOISE.is_match(title)
        || LATE_ROUND.is_match(title)
        || is_vc_fund_news(title, &item.description)
    {
        return false;
    }
    // Cap oversized mega-rounds (~$60M+) regardless of whether "seed" or "Series A" is stated.
    if first_usd_amount(title).is_some_and(|a| a >= 60_000_000) {
        return false;
    }
    if !title_early && !EARLY_ROUND.is_match(&item.description) && LATE_ROUND.is_match(&item.description) {
        return false;
    }

    !NON_SOFTWARE.is_match(&text) || SOFTWARE.is_match(&text)
}

/// Best-effort company name from a headline like "Fintech startup Acme raises $5M".
fn company_from_title(title: &str) -> Option<String> {
    static VERB: LazyLock<Regex> = LazyLock::new(|| {
        re(r"(?i)\s+(raises|raised|secures|secured|lands|bags|nabs|closes|snags|scores|nets|reels in|gets|announces|emerges)\b")
    });
    static PREFIX: LazyLock<Regex> =
        LazyLock::new(|| re(r"(?i)^(exclusive|breaking|funding|scoop)\s*:\s*"));
    static DESCRIPTOR: LazyLock<Regex> = LazyLock::new(|| {
        re(r"(?i)^.*\b(startup|start-up|company|platform|maker|firm|provider|developer)\s+")
    });

    let title = PREFIX.replace(title, "");
    let head = &title[..VERB.find(&title)?.start()];
    // "Acme, an AI copilot for lawyers, raises ..."
    let head = head.split(',').next().unwrap_or(head);
    let name = DESCRIPTOR.replace(head, "");
    let name = name.trim().trim_matches(|c| c == '"' || c == '\'');

    let words: Vec<&str> = name.split_whitespace().collect();
    let first = name.chars().next()?;
    let generic = ["how", "why", "this", "the", "a", "an", "who", "what", "it", "startup"];
    if words.is_empty()
        || words.len() > 4
        || !(first.is_uppercase() || first.is_numeric() || words[0].contains('.'))
        || generic.contains(&words[0].to_ascii_lowercase().as_str())
    {
        return None;
    }
    Some(name.to_string())
}

fn stage_from_text(text: &str) -> Option<&'static str> {
    let lower = text.to_lowercase();
    if lower.contains("pre-seed") || lower.contains("preseed") {
        Some("Pre-Seed")
    } else if lower.contains("series a") {
        Some("Series A")
    } else if lower.contains("series b") {
        Some("Series B")
    } else if lower.contains("seed") {
        Some("Seed")
    } else {
        None
    }
}

fn clean_stage(raw_stage: &str, amount: Option<u64>) -> String {
    let s = raw_stage.trim();
    if !s.is_empty() && !s.eq_ignore_ascii_case("other") && !s.eq_ignore_ascii_case("unknown") {
        return s.to_string();
    }
    match amount {
        Some(a) if a < 2_500_000 => "Pre-Seed / Seed (estimated)".to_string(),
        Some(a) if a <= 10_000_000 => "Seed (estimated)".to_string(),
        Some(a) if a <= 25_000_000 => "Series A (estimated)".to_string(),
        Some(a) if a <= 50_000_000 => "Series B (estimated)".to_string(),
        _ => String::new(),
    }
}

fn funding_signal(amount: Option<u64>, stage: &str) -> String {
    let amount = amount.map(|a| {
        let m = format!("{:.1}", a as f64 / 1e6);
        format!("${}M", m.trim_end_matches(".0"))
    });
    let stage = stage.trim();
    let usable_stage = !stage.is_empty() && !stage.eq_ignore_ascii_case("other");
    match (amount, usable_stage) {
        (Some(a), true) => format!("Funding news: {a} {stage}"),
        (Some(a), false) => format!("Funding news: {a} round"),
        (None, true) => format!("Funding news: {stage}"),
        (None, false) => "Funding news".to_string(),
    }
}

fn heuristic_lead(item: &RssItem) -> Option<RawStartupLead> {
    let company = company_from_title(&item.title)?;
    let text = format!("{} {}", item.title, item.description);
    let amount = first_usd_amount(&item.title).or_else(|| first_usd_amount(&item.description));
    let stage = stage_from_text(&text).unwrap_or_default();
    Some(RawStartupLead {
        company,
        stage_or_batch: stage.to_string(),
        signal: funding_signal(amount, stage),
        signal_date: item.pub_date,
        amount_usd: amount,
        source: SOURCE.to_string(),
        description: Some(item.description.clone()).filter(|d| !d.is_empty()),
        notes: Some(format!("{}: {}", item.feed_name, item.link)),
        ..Default::default()
    })
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.map(|v| v.trim().to_string()).filter(|v| {
        !v.is_empty() && !matches!(v.to_ascii_lowercase().as_str(), "null" | "n/a" | "unknown")
    })
}

/// Convert an LLM record to a lead, joining it back to its source article for date/link.
fn extracted_lead(ex: ExtractedFundingLead, batch: &[RssItem]) -> Option<RawStartupLead> {
    let company = non_empty(Some(ex.company))?;
    if !ex.is_tech_software {
        return None;
    }
    let url = non_empty(ex.source_url);
    let needle = company.to_lowercase();
    let item = url
        .as_deref()
        .and_then(|u| batch.iter().find(|i| i.link == u))
        .or_else(|| batch.iter().find(|i| i.title.to_lowercase().contains(&needle)))
        .or_else(|| {
            batch
                .iter()
                .find(|i| i.description.to_lowercase().contains(&needle))
        });
    let raw_stage = non_empty(ex.stage).unwrap_or_default();
    let stage = clean_stage(&raw_stage, ex.amount_usd);
    let signal_date = item.and_then(|i| i.pub_date).or_else(|| {
        ex.signal_date
            .as_deref()
            .and_then(parse_feed_date)
    });
    let link = item.map(|i| i.link.clone()).or(url);
    Some(RawStartupLead {
        company,
        website: non_empty(ex.website).unwrap_or_default(),
        city: non_empty(ex.city).unwrap_or_default(),
        signal: funding_signal(ex.amount_usd, &stage),
        stage_or_batch: stage,
        signal_date,
        amount_usd: ex.amount_usd,
        source: SOURCE.to_string(),
        contact_name: non_empty(ex.founder_name),
        contact_title: non_empty(ex.founder_title),
        description: non_empty(Some(ex.summary)),
        notes: link.map(|l| match item {
            Some(i) => format!("{}: {l}", i.feed_name),
            None => l,
        }),
        sw_ai_focus: Some(ex.is_pure_software_ai),
        ..Default::default()
    })
}

async fn extract_batch(
    runner: &dyn LlmRunner,
    cfg: &AiStageConfig,
    batch: &[RssItem],
) -> Result<Vec<RawStartupLead>> {
    let payload: Vec<serde_json::Value> = batch
        .iter()
        .map(|i| {
            serde_json::json!({
                "title": i.title,
                "description": i.description,
                "source_url": i.link,
                "published": i.pub_date.map(|d| d.to_string()),
                "feed": i.feed_name,
            })
        })
        .collect();
    let (system_prompt, user_prompt, schema) =
        build_rss_extract_prompt(&serde_json::to_string(&payload)?);
    let request = LlmRequest {
        system_prompt,
        user_prompt,
        json_schema: Some(schema).filter(|s| !s.is_empty()),
        task_kind: TaskKind::Extract,
    };
    let response: FundingExtractBatchResponse =
        run_json_with_retry(runner, &request, cfg).await?;
    Ok(response
        .startups
        .into_iter()
        .filter_map(|ex| extracted_lead(ex, batch))
        .collect())
}

async fn fetch_feed(http: &HttpClient, feed: &RssFeedConfig) -> (Vec<RssItem>, SourceResult) {
    let started = Instant::now();
    let name = format!("{SOURCE}:{}", feed.name);
    let failed = |status: Option<u16>, error: String| {
        (
            Vec::new(),
            SourceResult::failed(
                name.clone(),
                status,
                started.elapsed().as_millis() as u64,
                error,
            ),
        )
    };
    let resp = match http.get_cached(&feed.url).await {
        Ok(r) => r,
        Err(e) => return failed(None, format!("{e:#}")),
    };
    if resp.status != 200 {
        return failed(Some(resp.status), format!("HTTP {} for {}", resp.status, feed.url));
    }
    match parse_rss_xml(&feed.name, &resp.body) {
        Ok(items) => {
            let result = SourceResult::ok(
                name.clone(),
                Some(resp.status),
                items.len(),
                0,
                started.elapsed().as_millis() as u64,
            );
            (items, result)
        }
        Err(e) => failed(Some(resp.status), format!("{e:#}")),
    }
}

pub async fn fetch_funding_rss(
    http: &HttpClient,
    feeds: &[RssFeedConfig],
    lookback_days: u32,
    runner: Option<&dyn LlmRunner>,
    extract_cfg: &AiStageConfig,
) -> (Vec<RawStartupLead>, Vec<SourceResult>) {
    let fetched = futures::future::join_all(feeds.iter().map(|f| fetch_feed(http, f))).await;
    let cutoff = Utc::now().date_naive() - chrono::Duration::days(i64::from(lookback_days));

    let mut results = Vec::new();
    let mut candidates: Vec<RssItem> = Vec::new();
    let mut seen_links = HashSet::new();
    for (items, mut result) in fetched {
        let before = candidates.len();
        for item in items {
            if item.pub_date.is_some_and(|d| d < cutoff) || !is_funding_candidate(&item) {
                continue;
            }
            if item.link.is_empty() || seen_links.insert(item.link.clone()) {
                candidates.push(item);
            }
        }
        result.kept_count = candidates.len() - before;
        results.push(result);
    }

    let mut leads = Vec::new();
    match runner {
        Some(r) => {
            for batch in candidates.chunks(BATCH_SIZE) {
                match extract_batch(r, extract_cfg, batch).await {
                    Ok(extracted) => leads.extend(extracted),
                    Err(e) => {
                        // Never drop a batch silently: flag it and use the heuristic instead.
                        let warning = format!(
                            "AI extraction failed for {} items, used heuristic fallback: {e:#}",
                            batch.len()
                        );
                        for result in &mut results {
                            let feed_in_batch = batch.iter().any(|i| {
                                result.source_name == format!("{SOURCE}:{}", i.feed_name)
                            });
                            if feed_in_batch {
                                result.status = SourceStatus::Partial;
                                result.warnings.push(warning.clone());
                            }
                        }
                        leads.extend(batch.iter().filter_map(heuristic_lead));
                    }
                }
            }
        }
        None => leads.extend(candidates.iter().filter_map(heuristic_lead)),
    }

    let mut seen_companies = HashSet::new();
    leads.retain(|l| seen_companies.insert(l.company.to_lowercase()));
    (leads, results)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(title: &str, description: &str) -> RssItem {
        RssItem {
            feed_name: "Test".into(),
            title: title.into(),
            link: "https://example.com/a".into(),
            pub_date: None,
            description: description.into(),
        }
    }

    #[test]
    fn parses_rss2() {
        let xml = r#"<?xml version="1.0"?>
<rss version="2.0" xmlns:content="http://purl.org/rss/1.0/modules/content/">
<channel><title>Feed Title</title><link>https://example.com</link>
<item>
  <title>Acme raises $5M seed &#8211; for AI &amp; more</title>
  <link>https://example.com/acme</link>
  <pubDate>Tue, 01 Dec 2026 14:30:00 +0000</pubDate>
  <description><![CDATA[<p>Acme&nbsp;builds <a href="x">developer tools</a>.</p>]]></description>
  <content:encoded><![CDATA[<p>Long body</p>]]></content:encoded>
</item>
<item><title>Second</title><content:encoded>&lt;p&gt;Only content&lt;/p&gt;</content:encoded></item>
</channel></rss>"#;
        let items = parse_rss_xml("Test", xml).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].title, "Acme raises $5M seed – for AI & more");
        assert_eq!(items[0].link, "https://example.com/acme");
        assert_eq!(items[0].pub_date, NaiveDate::from_ymd_opt(2026, 12, 1));
        assert_eq!(items[0].description, "Acme builds developer tools .");
        assert_eq!(items[1].description, "Only content");
    }

    #[test]
    fn parses_atom() {
        let xml = r#"<feed xmlns="http://www.w3.org/2005/Atom"><title>F</title>
<entry>
  <title type="html">Beta lands $12M Series A</title>
  <link rel="self" href="https://example.com/self"/>
  <link rel="alternate" href="https://example.com/beta"/>
  <updated>2026-12-03T10:00:00Z</updated>
  <published>2026-12-02T10:00:00-05:00</published>
  <content type="xhtml"><div><p>Beta is a <b>SaaS</b> platform.</p></div></content>
</entry></feed>"#;
        let items = parse_rss_xml("Atom", xml).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].link, "https://example.com/beta");
        assert_eq!(items[0].pub_date, NaiveDate::from_ymd_opt(2026, 12, 2));
        assert!(items[0].description.contains("SaaS"));
    }

    #[test]
    fn rejects_non_feed_and_caps_snippet() {
        assert!(parse_rss_xml("x", "<html><body>Blocked</body></html>").is_err());
        assert_eq!(clean_text(&"é".repeat(1000), SNIPPET_CHARS).chars().count(), 600);
    }

    #[test]
    fn prefilter_keeps_early_stage_software() {
        for (t, d) in [
            ("Acme raises $5M seed round to automate payroll", ""),
            ("Beta lands $12M Series A", "Developer platform."),
            ("Gamma bags $3.5 million for its AI agent", ""),
            ("Delta secures $20M", "The SaaS company announced the round led by Foo."),
            ("Epsilon raises $8M to disrupt accounting software", ""),
            ("Zeta raises $6M to fund expansion of its API", ""),
            ("Eta raises $4M seed", "Its founders sold a prior startup that was acquired for $1 billion."),
            ("Theta raises $10M for AI drug discovery platform", ""),
            ("How Iota got started", "The company announced a pre-seed round."),
            ("Satelyx closes Headline Asia-led round to bring a Raspberry Pi-style model to space", ""),
            ("Kappa reels in $9M for its data platform", ""),
        ] {
            assert!(is_funding_candidate(&item(t, d)), "{t}");
        }
    }

    #[test]
    fn prefilter_keeps_multi_track_startups_in_non_software_industries() {
        // Each names a NON_SOFTWARE industry, so only the track keyword keeps it.
        for (t, d) in [
            ("Vaultic raises $8M seed for cybersecurity in pharma manufacturing", ""),
            ("Bastion lands $6M Series A to secure clinical trials", "Its security product protects trial sites."),
            ("Gridline raises $5M seed to bring observability to oil and gas sites", ""),
            ("Stackyard raises $7M seed for DevOps tooling", "Customers include biotech labs."),
            ("Coolrack raises $9M Series A for data center infrastructure near mining towns", ""),
            ("Ledgerline raises $6M Series A for real estate ERP", ""),
            ("Formwise raises $3M pre-seed for enterprise compliance at drug makers", ""),
            ("Keyhold raises $4M seed for identity verification in clinical trials", ""),
            ("Meshline raises $5M seed for networking at restaurant chain locations", ""),
            ("Assay raises $4M seed for analytics in oncology research", ""),
        ] {
            assert!(is_funding_candidate(&item(t, d)), "{t}");
        }
        // Pure non-software raises are still rejected.
        assert!(!is_funding_candidate(&item(
            "Acme Therapeutics raises $30M Series A for oncology drug",
            ""
        )));
    }

    #[test]
    fn prefilter_rejects_noise() {
        for (t, d) in [
            ("Foo Ventures raises $200M fund to back founders", ""),
            ("Bar Capital closes its third fund", ""),
            ("Baz announces $50M early-stage fund", ""),
            ("Acme raises $80M Series D", ""),
            ("Acme raises $2B at huge valuation", ""),
            ("BigCo acquires Acme after seed funding", ""),
            ("Acme raises $300M for its AI cloud", ""),
            ("Acme raises $40M", "The Series C round was led by Foo."),
            ("Acme Therapeutics raises $30M Series A for oncology drug", ""),
            ("StrictlyVC event series comes to SF", "seed funding"),
            ("Weekly roundup: seed funding", ""),
            ("The New York Tech Daily Funding Report: 12/10/2026", "Acme raised a $5M seed."),
            ("The Weekly Notable Startup Funding Report: 12/7/26", "seed"),
            ("The 8 Largest NYC Tech Startup Funding Rounds of November 2026", "$50M"),
            ("The Week’s 10 Biggest Funding Rounds: Pair Of AI Megadeals", "$50M"),
            ("Quantum Startup Funding Hits All-Time High", "Investors put $4 million in."),
            ("Defense Tech Startup Funding Triples In 2026", "seed and Series A"),
            ("Khosla Ventures files to raise more than $6B across three new funds", ""),
            ("Acme launches new dashboard", "Led by CEO Jane, the company ships software."),
        ] {
            assert!(!is_funding_candidate(&item(t, d)), "{t}");
        }
    }

    #[test]
    fn inferred_stages_are_distinguishable_from_reported_rounds() {
        assert_eq!(
            clean_stage("Other", Some(20_000_000)),
            "Series A (estimated)"
        );
        assert_eq!(clean_stage("Seed", Some(20_000_000)), "Seed");
        assert_eq!(clean_stage("Unknown", None), "");
    }

    #[test]
    fn heuristic_extraction() {
        let lead = heuristic_lead(&item("Fintech startup Ledgerly raises $5.5M seed round", "")).unwrap();
        assert_eq!(lead.company, "Ledgerly");
        assert_eq!(lead.amount_usd, Some(5_500_000));
        assert_eq!(lead.stage_or_batch, "Seed");
        assert_eq!(lead.signal, "Funding news: $5.5M Seed");
        assert_eq!(
            company_from_title("Exclusive: Acme AI, a copilot for lawyers, lands $12M").as_deref(),
            Some("Acme AI")
        );
        assert_eq!(company_from_title("Why investors raised eyebrows"), None);
    }

    #[test]
    fn llm_records_filtered_and_joined() {
        let batch = [RssItem {
            pub_date: NaiveDate::from_ymd_opt(2026, 12, 1),
            ..item("Acme raises $5M", "")
        }];
        let mut ex = ExtractedFundingLead {
            company: "Acme".into(),
            is_tech_software: true,
            founder_name: Some("Jane Doe".into()),
            website: Some("null".into()),
            ..Default::default()
        };
        let lead = extracted_lead(ex.clone(), &batch).unwrap();
        assert_eq!(lead.signal_date, batch[0].pub_date);
        assert_eq!(lead.website, "");
        assert_eq!(lead.contact_name.as_deref(), Some("Jane Doe"));
        ex.is_tech_software = false;
        assert!(extracted_lead(ex, &batch).is_none());
    }
}
