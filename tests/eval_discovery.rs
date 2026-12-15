//! Layer 3 (ARCHITECTURE.md §10): startup-discovery precision/recall evaluation.
//!
//! Runs the deterministic Funding-RSS pre-filter and SEC Form D filter (and, opt-in, the real
//! LLM extraction stage) against curated, hand-labeled samples of *real* items saved under
//! `tests/eval/`, and prints exact TP/FP/TN/FN, precision, recall, F1 and every misclassified item.
//!
//! ```text
//! cargo test --test eval_discovery -- --nocapture
//! cargo test --test eval_discovery eval_rss_end_to_end_with_llm -- --ignored --nocapture
//! ```

use chrono::NaiveDate;
use job_hunt::ai::cli_runner::CliLlmRunner;
use job_hunt::ai::prompts::{build_rss_extract_prompt, FundingExtractBatchResponse};
use job_hunt::ai::{run_json_with_retry, LlmRequest, TaskKind};
use job_hunt::config::AiStageConfig;
use job_hunt::sources::funding_rss::{is_funding_candidate, RssItem};
use job_hunt::sources::sec_form_d::{is_target_tech_form_d, parse_form_d_xml};
use serde::Deserialize;
use std::collections::HashSet;
use std::path::PathBuf;

const SEC_MIN_USD: u64 = 1_500_000;
const SEC_MAX_USD: u64 = 50_000_000;
/// Items per LLM call in the end-to-end eval (production uses 25; smaller keeps calls fast).
const LLM_BATCH_SIZE: usize = 12;

// ---------------------------------------------------------------------------------------------
// Datasets
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Label {
    TrueTarget,
    Noise,
}

#[derive(Debug, Deserialize)]
struct RssDataset {
    items: Vec<LabeledRssItem>,
}

#[derive(Debug, Clone, Deserialize)]
struct LabeledRssItem {
    id: String,
    feed_name: String,
    title: String,
    link: String,
    pub_date: Option<String>,
    description: String,
    label: Label,
    reason: String,
}

impl LabeledRssItem {
    fn to_rss_item(&self) -> RssItem {
        RssItem {
            feed_name: self.feed_name.clone(),
            title: self.title.clone(),
            link: self.link.clone(),
            pub_date: self
                .pub_date
                .as_deref()
                .and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok()),
            description: self.description.clone(),
        }
    }
}

#[derive(Debug, Deserialize)]
struct SecDataset {
    filings: Vec<LabeledFiling>,
}

#[derive(Debug, Deserialize)]
struct LabeledFiling {
    accession_no: String,
    cik: String,
    filed_date: Option<String>,
    xml: String,
    label: Label,
    reason: String,
}

fn eval_path(file: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/eval")
        .join(file)
}

fn load_rss() -> Vec<LabeledRssItem> {
    let raw = std::fs::read_to_string(eval_path("rss_labeled.json")).expect("read rss_labeled.json");
    let ds: RssDataset = serde_json::from_str(&raw).expect("parse rss_labeled.json");
    let ids: HashSet<_> = ds.items.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(ids.len(), ds.items.len(), "duplicate ids in rss_labeled.json");
    ds.items
}

fn load_sec() -> Vec<LabeledFiling> {
    let raw = std::fs::read_to_string(eval_path("sec_form_d_labeled.json"))
        .expect("read sec_form_d_labeled.json");
    let ds: SecDataset = serde_json::from_str(&raw).expect("parse sec_form_d_labeled.json");
    let ids: HashSet<_> = ds.filings.iter().map(|f| f.accession_no.as_str()).collect();
    assert_eq!(ids.len(), ds.filings.len(), "duplicate accession numbers");
    ds.filings
}

// ---------------------------------------------------------------------------------------------
// Metrics
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Default)]
struct Confusion {
    tp: usize,
    fp: usize,
    tn: usize,
    fn_: usize,
    false_positives: Vec<String>,
    false_negatives: Vec<String>,
}

impl Confusion {
    fn record(&mut self, label: Label, predicted: bool, describe: impl FnOnce() -> String) {
        match (label, predicted) {
            (Label::TrueTarget, true) => self.tp += 1,
            (Label::TrueTarget, false) => {
                self.fn_ += 1;
                self.false_negatives.push(describe());
            }
            (Label::Noise, true) => {
                self.fp += 1;
                self.false_positives.push(describe());
            }
            (Label::Noise, false) => self.tn += 1,
        }
    }

    fn ratio(num: usize, den: usize) -> f64 {
        if den == 0 {
            0.0
        } else {
            num as f64 / den as f64
        }
    }

    fn precision(&self) -> f64 {
        Self::ratio(self.tp, self.tp + self.fp)
    }

    fn recall(&self) -> f64 {
        Self::ratio(self.tp, self.tp + self.fn_)
    }

    fn f1(&self) -> f64 {
        let (p, r) = (self.precision(), self.recall());
        if p + r == 0.0 {
            0.0
        } else {
            2.0 * p * r / (p + r)
        }
    }

    /// Share of labeled noise the stage removes (specificity).
    fn noise_rejection(&self) -> f64 {
        Self::ratio(self.tn, self.tn + self.fp)
    }

    fn report(&self, name: &str) {
        let total = self.tp + self.fp + self.tn + self.fn_;
        println!("\n==================== {name} ====================");
        println!(
            "items={total}  true_target={}  noise={}  predicted_positive={}",
            self.tp + self.fn_,
            self.tn + self.fp,
            self.tp + self.fp
        );
        println!(
            "TP={}  FP={}  TN={}  FN={}",
            self.tp, self.fp, self.tn, self.fn_
        );
        println!(
            "Precision={:.3}  Recall={:.3}  F1={:.3}  NoiseRejection={:.3}",
            self.precision(),
            self.recall(),
            self.f1(),
            self.noise_rejection()
        );
        println!("--- False Positives ({}) ---", self.fp);
        for line in &self.false_positives {
            println!("  FP  {line}");
        }
        println!("--- False Negatives ({}) ---", self.fn_);
        for line in &self.false_negatives {
            println!("  FN  {line}");
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Dataset sanity
// ---------------------------------------------------------------------------------------------

#[test]
fn eval_datasets_are_well_formed() {
    let rss = load_rss();
    let targets = rss.iter().filter(|i| i.label == Label::TrueTarget).count();
    assert!(rss.len() >= 45, "expected ~50 RSS items, got {}", rss.len());
    assert!(targets >= 12, "need >= 12 RSS true targets, got {targets}");
    assert!(rss.len() - targets >= 30, "need >= 30 RSS noise items");
    let feeds: HashSet<_> = rss.iter().map(|i| i.feed_name.as_str()).collect();
    for feed in ["TechCrunch Venture", "Crunchbase News", "AlleyWatch", "SiliconANGLE"] {
        assert!(feeds.contains(feed), "missing feed {feed}");
    }
    for item in &rss {
        assert!(!item.reason.trim().is_empty() && item.link.starts_with("https://"), "{}", item.id);
    }

    let sec = load_sec();
    let targets = sec.iter().filter(|f| f.label == Label::TrueTarget).count();
    assert!(sec.len() >= 28, "expected ~30 filings, got {}", sec.len());
    assert!(targets >= 8, "need >= 8 SEC true targets, got {targets}");
    for f in &sec {
        assert!(f.xml.contains("<edgarSubmission"), "{} has no Form D XML", f.accession_no);
        assert!(!f.reason.trim().is_empty(), "{}", f.accession_no);
    }
}

// ---------------------------------------------------------------------------------------------
// RSS deterministic pre-filter
// ---------------------------------------------------------------------------------------------

#[test]
fn eval_rss_deterministic_prefilter() {
    let items = load_rss();
    let mut c = Confusion::default();
    for item in &items {
        let predicted = is_funding_candidate(&item.to_rss_item());
        c.record(item.label, predicted, || {
            format!("[{}] {} :: {}", item.id, item.title, item.reason)
        });
    }
    c.report("RSS deterministic pre-filter (is_funding_candidate)");

    // The pre-filter feeds the LLM, so recall matters most: a dropped startup never comes back.
    assert!(c.recall() >= 0.90, "pre-filter recall {:.3} < 0.90", c.recall());
    // It must still prune most noise so the LLM batch stays small and cheap.
    assert!(c.noise_rejection() >= 0.75, "pre-filter keeps too much noise ({:.3})", c.noise_rejection());
    assert!(c.precision() >= 0.60, "pre-filter precision {:.3} < 0.60", c.precision());
}

// ---------------------------------------------------------------------------------------------
// SEC Form D deterministic filter
// ---------------------------------------------------------------------------------------------

#[test]
fn eval_sec_form_d_deterministic_filter() {
    let filings = load_sec();
    let mut c = Confusion::default();
    for f in &filings {
        let filed = f
            .filed_date
            .as_deref()
            .and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok());
        let parsed = parse_form_d_xml(&f.xml, &f.accession_no, &f.cik, filed)
            .unwrap_or_else(|e| panic!("{} failed to parse: {e:#}", f.accession_no));
        let predicted = is_target_tech_form_d(&parsed, SEC_MIN_USD, SEC_MAX_USD);
        c.record(f.label, predicted, || {
            let amount = parsed
                .total_offering_usd
                .or(parsed.total_amount_sold_usd)
                .map_or("n/a".to_string(), |a| format!("${:.2}M", a as f64 / 1e6));
            format!(
                "[{}] {} | {} | {} | {amount} :: {}",
                f.accession_no, parsed.entity_name, parsed.industry_group, parsed.entity_type, f.reason
            )
        });
    }
    c.report("SEC Form D filter (is_target_tech_form_d, $1.5M..=$50M)");

    // Funds, SPVs, real estate, biotech and out-of-range offerings must never leak through.
    assert!(c.precision() >= 0.85, "Form D precision {:.3} < 0.85", c.precision());
    assert!(c.recall() >= 0.75, "Form D recall {:.3} < 0.75", c.recall());
}

// ---------------------------------------------------------------------------------------------
// RSS end-to-end with the real LLM (opt-in: spends subscription quota)
// ---------------------------------------------------------------------------------------------

fn normalize(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Join an extracted record back to its source item: exact link first, then company name in title.
fn match_item(source_url: Option<&str>, company: &str, batch: &[LabeledRssItem]) -> Option<usize> {
    if let Some(url) = source_url.map(str::trim).filter(|u| !u.is_empty()) {
        if let Some(i) = batch.iter().position(|it| it.link == url) {
            return Some(i);
        }
    }
    let needle = normalize(company);
    if needle.is_empty() {
        return None;
    }
    batch
        .iter()
        .position(|it| normalize(&it.title).contains(&needle))
        .or_else(|| batch.iter().position(|it| normalize(&it.description).contains(&needle)))
}

#[tokio::test]
#[ignore = "calls the real `claude` CLI (claude-sonnet-5-5, effort medium)"]
async fn eval_rss_end_to_end_with_llm() {
    let items = load_rss();
    let candidates: Vec<LabeledRssItem> = items
        .iter()
        .filter(|i| is_funding_candidate(&i.to_rss_item()))
        .cloned()
        .collect();
    println!(
        "pre-filter kept {}/{} items; sending them to the LLM in batches of {LLM_BATCH_SIZE}",
        candidates.len(),
        items.len()
    );

    let runner = CliLlmRunner::with_timeout(600);
    let cfg = AiStageConfig {
        harness: "claude".into(),
        model: "claude-sonnet-5-5".into(),
        effort: "medium".into(),
    };

    // Item ids the LLM marked as a tech/software target, plus a log of every record.
    let mut accepted: HashSet<String> = HashSet::new();
    let mut unmatched: Vec<String> = Vec::new();
    for (n, batch) in candidates.chunks(LLM_BATCH_SIZE).enumerate() {
        let payload: Vec<serde_json::Value> = batch
            .iter()
            .map(|i| {
                serde_json::json!({
                    "title": i.title,
                    "description": i.description,
                    "source_url": i.link,
                    "published": i.pub_date,
                    "feed": i.feed_name,
                })
            })
            .collect();
        let (system_prompt, user_prompt, schema) =
            build_rss_extract_prompt(&serde_json::to_string(&payload).unwrap());
        let request = LlmRequest {
            system_prompt,
            user_prompt,
            json_schema: Some(schema),
            task_kind: TaskKind::Extract,
        };
        let started = std::time::Instant::now();
        let response: FundingExtractBatchResponse = run_json_with_retry(&runner, &request, &cfg)
            .await
            .unwrap_or_else(|e| panic!("LLM batch {n} failed: {e:#}"));
        println!(
            "\n--- LLM batch {n}: {} items -> {} records in {:.1}s ---",
            batch.len(),
            response.startups.len(),
            started.elapsed().as_secs_f64()
        );
        for rec in &response.startups {
            let idx = match_item(rec.source_url.as_deref(), &rec.company, batch);
            println!(
                "  {:<5} {:<28} stage={:<14} amount={:<12} -> {}",
                if rec.is_tech_software { "KEEP" } else { "drop" },
                rec.company,
                rec.stage.as_deref().unwrap_or("-"),
                rec.amount_usd.map_or("-".to_string(), |a| a.to_string()),
                idx.map_or("UNMATCHED".to_string(), |i| batch[i].id.clone()),
            );
            // Mirrors production (`extracted_lead`): only is_tech_software records become leads.
            if rec.is_tech_software && !rec.company.trim().is_empty() {
                match idx {
                    Some(i) => {
                        accepted.insert(batch[i].id.clone());
                    }
                    None => unmatched.push(rec.company.clone()),
                }
            }
        }
    }

    let mut c = Confusion::default();
    for item in &items {
        c.record(item.label, accepted.contains(&item.id), || {
            format!("[{}] {} :: {}", item.id, item.title, item.reason)
        });
    }
    if !unmatched.is_empty() {
        println!("\nKept records not joinable to any item (counted nowhere): {unmatched:?}");
    }
    c.report("RSS end-to-end (pre-filter + claude-sonnet-5-5 extraction)");

    assert!(c.precision() >= 0.75, "end-to-end precision {:.3} < 0.75", c.precision());
    assert!(c.recall() >= 0.70, "end-to-end recall {:.3} < 0.70", c.recall());
}

#[tokio::test]
#[ignore = "calls the real `claude` CLI (claude-sonnet-5-5, effort medium) on ambiguous Form D filings"]
async fn eval_sec_form_d_end_to_end_with_llm() {
    use job_hunt::sources::sec_form_d::{classify_ambiguous_form_d, is_ambiguous_form_d_corp};

    let filings = load_sec();
    let mut parsed_all = Vec::new();
    let mut ambiguous = Vec::new();
    let mut det_kept = HashSet::new();

    for f in &filings {
        let filed = f
            .filed_date
            .as_deref()
            .and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok());
        let parsed = parse_form_d_xml(&f.xml, &f.accession_no, &f.cik, filed).unwrap();
        if is_target_tech_form_d(&parsed, SEC_MIN_USD, SEC_MAX_USD) {
            det_kept.insert(parsed.accession_no.clone());
        } else if is_ambiguous_form_d_corp(&parsed, SEC_MIN_USD, SEC_MAX_USD) {
            ambiguous.push(parsed.clone());
        }
        parsed_all.push((f, parsed));
    }

    println!("Form D deterministic kept={}, sending {} ambiguous corp filings to LLM", det_kept.len(), ambiguous.len());
    let runner = CliLlmRunner::default();
    let cfg = AiStageConfig {
        harness: "claude".to_string(),
        model: "claude-sonnet-5-5".to_string(),
        effort: "medium".to_string(),
    };
    let llm_decisions = classify_ambiguous_form_d(&ambiguous, &runner, &cfg)
        .await
        .expect("Form D LLM classification must succeed");

    let mut c = Confusion::default();
    for (f, parsed) in &parsed_all {
        let predicted = det_kept.contains(&parsed.accession_no)
            || llm_decisions
                .get(&parsed.accession_no)
                .is_some_and(|&(keep, _)| keep);
        c.record(f.label, predicted, || {
            format!(
                "[{}] {} | {} :: {}",
                f.accession_no, parsed.entity_name, parsed.industry_group, f.reason
            )
        });
    }
    c.report("SEC Form D end-to-end (deterministic + batched LLM triage)");
    assert!(c.precision() >= 0.90, "Form D end-to-end precision {:.3} < 0.90", c.precision());
    assert!(c.recall() >= 0.90, "Form D end-to-end recall {:.3} < 0.90", c.recall());
}
