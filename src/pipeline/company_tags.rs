//! Company type and industry tags for postings (`company_type`, `industry` in `postings.csv`).
//!
//! Each company is tagged once, field by field, from the first source that knows:
//!
//! 1. `settings.company_overrides` (set in the UI; always wins, even over a cached answer)
//! 2. target-watchlist tags passed in by the caller
//! 3. the built-in curated table ([`curated_company_tag`])
//! 4. `<data_dir>/company_tags.json`, the permanent cache of Decision-1 answers
//! 5. Decision-1: one call asking both questions, with the homepage `<title>` and description
//!    added and the call repeated when the company type comes back below 0.60 confidence
//!
//! Without Decision-1 (no client, rate limited, unavailable) a company keeps the tags its
//! postings already had, or gets a source-based default: `startup` for VC-board companies,
//! `other` otherwise.

use crate::ai::decisions::{DecisionClient, DecisionError, DecisionQuestion, DecisionResponse};
use crate::models::Posting;
use crate::pipeline::normalize::{
    canonicalize_url, extract_domain, is_aggregator_url, normalize_company,
};
use crate::pipeline::{choice_confidence, run_decision_batch};
use crate::settings::UserSettings;
use crate::storage::{read_json_or_default, write_json_atomic};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

pub const COMPANY_TAGS_FILE: &str = "company_tags.json";

/// Canonical `company_type` IDs and what each means.
pub const COMPANY_TYPES: [(&str, &str); 6] = [
    (
        "fortune_500_enterprise",
        "Fortune 500 or large enterprise outside the tech industry: banking, insurance, healthcare, retail, defense, aerospace, manufacturing, energy, telecom, logistics.",
    ),
    (
        "midsize_b2b_saas",
        "Mid-size B2B SaaS company or established software / tech company that is neither Big Tech nor an early-stage startup.",
    ),
    (
        "it_consulting",
        "IT services firm, systems integrator, or management / technology consulting firm.",
    ),
    (
        "startup",
        "Early- to growth-stage venture-backed or regional startup.",
    ),
    (
        "big_tech_ai_quant",
        "Big Tech / FAANG-scale company, frontier AI lab, or high-frequency / quantitative trading firm.",
    ),
    (
        "other",
        "Government agency, university, nonprofit, or a company that fits none of the other types.",
    ),
];

/// Canonical `industry` IDs and what each means.
pub const INDUSTRIES: [(&str, &str); 15] = [
    ("aerospace", "Aerospace: aircraft, space, satellites, airlines."),
    ("defense", "Defense and national-security contractors."),
    ("banking_fintech", "Banking, payments, brokerage, trading firms, fintech and other financial services except insurance."),
    ("insurance", "Insurance and reinsurance."),
    ("healthcare_biotech", "Healthcare providers, health insurers, pharma, biotech, medical devices."),
    ("retail_consumer", "Retail, consumer goods, restaurants, travel, consumer apps and marketplaces."),
    ("manufacturing_industrial", "Manufacturing, automotive, industrial equipment, logistics, construction."),
    ("energy_utilities", "Energy, oil and gas, utilities, climate infrastructure."),
    ("telecom_hardware", "Telecom carriers, networking, semiconductors, consumer and computer hardware."),
    ("b2b_saas", "Business software and SaaS platforms (not primarily AI or developer tools)."),
    ("ai_devtools", "AI models and applications, developer tools, data and cloud infrastructure software."),
    ("cybersecurity", "Cybersecurity products and services."),
    ("it_consulting", "IT services, consulting, systems integration, outsourcing."),
    ("gov_ed", "Government, public sector, universities, research labs, education."),
    ("other", "Anything else, or unknown."),
];

/// Company type answers below this confidence get the homepage added and are asked again.
pub const HOMEPAGE_RETRY_BELOW: f64 = 0.60;
/// Answers below this confidence fall back to `startup` (VC boards) or `other`.
pub const MIN_ACCEPTED_CONFIDENCE: f64 = 0.50;
/// Most companies sent to Decision-1 in one pass; the rest wait for the next scan.
pub const MAX_DECISIONS_PER_PASS: usize = 500;

/// Homepage fetch limits.
const HOMEPAGE_TIMEOUT: Duration = Duration::from_secs(5);
const HOMEPAGE_MAX_BYTES: usize = 32 * 1024;
const HOMEPAGE_FIELD_MAX_CHARS: usize = 300;

/// What a `company_type` ID means ([`COMPANY_TYPES`]); `None` for `other`, blank or unknown.
pub fn company_type_description(id: &str) -> Option<&'static str> {
    known_description(&COMPANY_TYPES, id)
}

/// What an `industry` ID means ([`INDUSTRIES`]); `None` for `other`, blank or unknown.
pub fn industry_description(id: &str) -> Option<&'static str> {
    known_description(&INDUSTRIES, id)
}

fn known_description(table: &[(&str, &'static str)], id: &str) -> Option<&'static str> {
    let id = id.trim();
    table
        .iter()
        .find(|(known, _)| *known == id && *known != OTHER)
        .map(|(_, description)| *description)
}

pub fn is_company_type(id: &str) -> bool {
    COMPANY_TYPES.iter().any(|(k, _)| *k == id)
}

pub fn is_industry(id: &str) -> bool {
    INDUSTRIES.iter().any(|(k, _)| *k == id)
}

/// `Big Tech` / `big-tech_ai_quant` style input as a canonical ID, when it is one.
fn canonical_id(raw: &str, valid: fn(&str) -> bool) -> Option<String> {
    let id = raw.trim().to_ascii_lowercase().replace(['-', ' '], "_");
    valid(&id).then_some(id)
}

/// Key used for every company lookup and the cache: [`company_match_key`] without a leading
/// "The".
///
/// [`company_match_key`]: crate::pipeline::normalize::company_match_key
pub fn company_key(name: &str) -> String {
    let normalized = normalize_company(name);
    let normalized = normalized.strip_prefix("the ").unwrap_or(&normalized);
    normalized.replace(' ', "")
}

/// [`company_key`] with trailing corporate filler removed ("The Boeing Company" and "Boeing"
/// agree), used to match overrides and watchlist names written differently from postings.
fn core_key(name: &str) -> String {
    let normalized = normalize_company(name);
    let mut tokens: Vec<&str> = normalized.split_whitespace().collect();
    if tokens.first() == Some(&"the") {
        tokens.remove(0);
    }
    while tokens.len() > 1 && tokens.last().is_some_and(|t| CORPORATE_FILLER.contains(t)) {
        tokens.pop();
    }
    tokens.concat()
}

// ---------------------------------------------------------------------------
// Cache
// ---------------------------------------------------------------------------

/// One cached company classification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompanyTag {
    pub company_type: String,
    pub industry: String,
    /// Decision-1's confidence in `company_type` (1.0 for curated tags).
    #[serde(default)]
    pub confidence: f64,
    /// `decision`, `decision+homepage`, `decision_low_confidence`, `curated`, ...
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub updated_at: String,
}

/// `<data_dir>/company_tags.json`: Decision-1 answers keyed by [`company_key`], kept forever.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CompanyTagCache {
    pub companies: BTreeMap<String, CompanyTag>,
}

impl CompanyTagCache {
    pub fn path(data_dir: &Path) -> PathBuf {
        data_dir.join(COMPANY_TAGS_FILE)
    }

    /// A missing or blank file is an empty cache; a file that does not parse is an error.
    pub fn load(data_dir: &Path) -> anyhow::Result<Self> {
        read_json_or_default(&Self::path(data_dir))
    }

    /// Write atomically (temp file in the same folder, then rename).
    pub fn save(&self, data_dir: &Path) -> anyhow::Result<()> {
        write_json_atomic(&Self::path(data_dir), self)
    }

    pub fn get(&self, company: &str) -> Option<&CompanyTag> {
        self.companies.get(&company_key(company))
    }

    pub fn insert(&mut self, company: &str, tag: CompanyTag) {
        self.companies.insert(company_key(company), tag);
    }
}

// ---------------------------------------------------------------------------
// Curated table
// ---------------------------------------------------------------------------

const BIG: &str = "big_tech_ai_quant";
const F500: &str = "fortune_500_enterprise";
const SAAS: &str = "midsize_b2b_saas";
const CONSULT: &str = "it_consulting";
const OTHER: &str = "other";

/// `(names, company_type, industry)`. Names are matched with [`company_key`], so case,
/// punctuation and legal suffixes do not matter.
#[rustfmt::skip]
const CURATED: &[(&[&str], &str, &str)] = &[
    // Big Tech, frontier AI labs, quant / HFT.
    (&["Google", "Alphabet", "Google DeepMind", "DeepMind", "YouTube"], BIG, "ai_devtools"),
    (&["Meta", "Meta Platforms", "Facebook", "Instagram", "WhatsApp"], BIG, "ai_devtools"),
    (&["Amazon", "Amazon.com", "Amazon Web Services", "AWS"], BIG, "retail_consumer"),
    (&["Apple"], BIG, "telecom_hardware"),
    (&["Microsoft", "GitHub"], BIG, "ai_devtools"),
    (&["NVIDIA"], BIG, "ai_devtools"),
    (&["ByteDance", "TikTok"], BIG, "retail_consumer"),
    (&["OpenAI"], BIG, "ai_devtools"),
    (&["Anthropic"], BIG, "ai_devtools"),
    (&["xAI", "X.AI"], BIG, "ai_devtools"),
    (&["Palantir", "Palantir Technologies"], BIG, "b2b_saas"),
    (&["Netflix"], BIG, "retail_consumer"),
    (&["Uber", "Uber Technologies"], BIG, "retail_consumer"),
    (&["Airbnb"], BIG, "retail_consumer"),
    (&["Stripe"], BIG, "banking_fintech"),
    (&["Databricks"], BIG, "ai_devtools"),
    (&["Snowflake"], BIG, "ai_devtools"),
    (&["Salesforce"], BIG, "b2b_saas"),
    (&["Oracle"], BIG, "b2b_saas"),
    (&["Oracle Health", "Cerner"], BIG, "healthcare_biotech"),
    (&["Adobe"], BIG, "b2b_saas"),
    (&["Tesla", "Tesla Motors"], BIG, "manufacturing_industrial"),
    (&["SpaceX", "Space Exploration Technologies"], BIG, "aerospace"),
    (&["Citadel", "Citadel Securities"], BIG, "banking_fintech"),
    (&["Jane Street", "Jane Street Capital"], BIG, "banking_fintech"),
    (&["Hudson River Trading", "HRT"], BIG, "banking_fintech"),
    (&["Two Sigma", "Two Sigma Investments"], BIG, "banking_fintech"),
    (&["Optiver"], BIG, "banking_fintech"),
    (&["IMC", "IMC Trading"], BIG, "banking_fintech"),
    (&["Akuna", "Akuna Capital"], BIG, "banking_fintech"),
    (&["Jump Trading"], BIG, "banking_fintech"),
    (&["DE Shaw", "D. E. Shaw"], BIG, "banking_fintech"),
    (&["Five Rings", "Five Rings Capital"], BIG, "banking_fintech"),
    (&["Susquehanna", "Susquehanna International Group", "SIG"], BIG, "banking_fintech"),
    (&["Roblox"], BIG, "retail_consumer"),
    (&["Snap", "Snapchat"], BIG, "retail_consumer"),
    (&["Pinterest"], BIG, "retail_consumer"),
    (&["LinkedIn"], BIG, "retail_consumer"),
    (&["DoorDash"], BIG, "retail_consumer"),
    (&["Coinbase"], BIG, "banking_fintech"),
    (&["Robinhood", "Robinhood Markets"], BIG, "banking_fintech"),
    (&["Scale AI", "Scale"], BIG, "ai_devtools"),
    (&["Perplexity", "Perplexity AI"], BIG, "ai_devtools"),
    (&["Cursor", "Anysphere"], BIG, "ai_devtools"),
    (&["Vercel"], BIG, "ai_devtools"),
    // Fortune 500 / large non-tech enterprises and regional STL / KC / Chicago employers.
    (&["Boeing"], F500, "aerospace"),
    (&["GE Aerospace", "General Electric"], F500, "aerospace"),
    (&["Lockheed Martin"], F500, "defense"),
    (&["RTX", "Raytheon", "Raytheon Technologies", "Collins Aerospace", "Pratt & Whitney"], F500, "defense"),
    (&["Northrop Grumman"], F500, "defense"),
    (&["General Dynamics", "General Dynamics Information Technology", "GDIT"], F500, "defense"),
    (&["L3Harris", "L3Harris Technologies"], F500, "defense"),
    (&["Mastercard"], F500, "banking_fintech"),
    (&["Visa"], F500, "banking_fintech"),
    (&["JPMorgan Chase", "JPMorgan", "J.P. Morgan", "JPMorganChase", "Chase", "JPMorgan Chase Bank", "Chase Bank"], F500, "banking_fintech"),
    (&["Bank of America", "BofA"], F500, "banking_fintech"),
    (&["Citi", "Citigroup", "Citibank"], F500, "banking_fintech"),
    (&["Wells Fargo", "Wells Fargo Bank"], F500, "banking_fintech"),
    (&["Goldman Sachs", "Goldman Sachs Bank"], F500, "banking_fintech"),
    (&["Morgan Stanley"], F500, "banking_fintech"),
    (&["Capital One", "Capital One Financial", "Capital One Bank"], F500, "banking_fintech"),
    (&["Discover", "Discover Financial", "Discover Financial Services", "Discover Bank"], F500, "banking_fintech"),
    (&["American Express", "Amex"], F500, "banking_fintech"),
    (&["U.S. Bank", "US Bancorp", "U.S. Bancorp"], F500, "banking_fintech"),
    (&["Commerce Bank", "Commerce Bancshares"], F500, "banking_fintech"),
    (&["UMB", "UMB Financial", "UMB Bank"], F500, "banking_fintech"),
    (&["PNC", "PNC Bank", "PNC Financial Services"], F500, "banking_fintech"),
    (&["Edward Jones"], F500, "banking_fintech"),
    (&["Stifel", "Stifel Financial"], F500, "banking_fintech"),
    (&["Charles Schwab", "Schwab"], F500, "banking_fintech"),
    (&["Fidelity", "Fidelity Investments"], F500, "banking_fintech"),
    (&["BlackRock"], F500, "banking_fintech"),
    (&["H&R Block"], F500, "banking_fintech"),
    (&["Allstate"], F500, "insurance"),
    (&["State Farm"], F500, "insurance"),
    (&["Progressive", "Progressive Insurance"], F500, "insurance"),
    (&["Travelers"], F500, "insurance"),
    (&["CNA", "CNA Financial", "CNA Insurance"], F500, "insurance"),
    (&["RGA", "Reinsurance Group of America"], F500, "insurance"),
    (&["Nationwide"], F500, "insurance"),
    (&["Liberty Mutual", "Liberty Mutual Insurance"], F500, "insurance"),
    (&["USAA"], F500, "insurance"),
    (&["Centene"], F500, "healthcare_biotech"),
    (&["BJC HealthCare", "BJC"], F500, "healthcare_biotech"),
    (&["Mercy", "Mercy Health"], F500, "healthcare_biotech"),
    (&["UnitedHealth Group", "UnitedHealth", "UnitedHealthcare", "Optum"], F500, "healthcare_biotech"),
    (&["Elevance Health", "Elevance", "Anthem"], F500, "healthcare_biotech"),
    (&["Cigna", "Evernorth", "Express Scripts"], F500, "healthcare_biotech"),
    (&["CVS Health", "CVS", "Aetna"], F500, "healthcare_biotech"),
    (&["Humana"], F500, "healthcare_biotech"),
    (&["Bayer", "Bayer HealthCare"], F500, "healthcare_biotech"),
    (&["Abbott", "Abbott Laboratories"], F500, "healthcare_biotech"),
    (&["AbbVie"], F500, "healthcare_biotech"),
    (&["Johnson & Johnson"], F500, "healthcare_biotech"),
    (&["Pfizer"], F500, "healthcare_biotech"),
    (&["Amgen"], F500, "healthcare_biotech"),
    (&["Enterprise Mobility", "Enterprise Holdings", "Enterprise Rent-A-Car"], F500, "retail_consumer"),
    (&["Walmart", "Walmart Global Tech", "Sam's Club"], F500, "retail_consumer"),
    (&["Target"], F500, "retail_consumer"),
    (&["Lowe's"], F500, "retail_consumer"),
    (&["Home Depot"], F500, "retail_consumer"),
    (&["Costco", "Costco Wholesale"], F500, "retail_consumer"),
    (&["Procter & Gamble"], F500, "retail_consumer"),
    (&["Kroger"], F500, "retail_consumer"),
    (&["Best Buy"], F500, "retail_consumer"),
    (&["Nike"], F500, "retail_consumer"),
    (&["PepsiCo"], F500, "retail_consumer"),
    (&["Anheuser-Busch", "Anheuser-Busch InBev", "AB InBev"], F500, "retail_consumer"),
    (&["Hallmark", "Hallmark Cards"], F500, "retail_consumer"),
    (&["Ameren"], F500, "energy_utilities"),
    (&["Spire"], F500, "energy_utilities"),
    (&["Evergy"], F500, "energy_utilities"),
    (&["ExxonMobil", "Exxon Mobil"], F500, "energy_utilities"),
    (&["Chevron"], F500, "energy_utilities"),
    (&["Duke Energy"], F500, "energy_utilities"),
    (&["Garmin"], F500, "telecom_hardware"),
    (&["Motorola Solutions"], F500, "telecom_hardware"),
    (&["Verizon"], F500, "telecom_hardware"),
    (&["AT&T"], F500, "telecom_hardware"),
    (&["T-Mobile"], F500, "telecom_hardware"),
    (&["Comcast"], F500, "telecom_hardware"),
    (&["Caterpillar"], F500, "manufacturing_industrial"),
    (&["Deere", "John Deere"], F500, "manufacturing_industrial"),
    (&["Emerson", "Emerson Electric"], F500, "manufacturing_industrial"),
    (&["Grainger", "W.W. Grainger"], F500, "manufacturing_industrial"),
    (&["C.H. Robinson"], F500, "manufacturing_industrial"),
    (&["General Motors", "GM"], F500, "manufacturing_industrial"),
    (&["GM Financial", "General Motors Financial"], F500, "banking_fintech"),
    (&["Ford", "Ford Motor"], F500, "manufacturing_industrial"),
    (&["Honeywell"], F500, "manufacturing_industrial"),
    (&["3M"], F500, "manufacturing_industrial"),
    // IT services and consulting.
    (&["Accenture", "Accenture Federal Services"], CONSULT, "it_consulting"),
    (&["Deloitte"], CONSULT, "it_consulting"),
    (&["PwC", "PricewaterhouseCoopers"], CONSULT, "it_consulting"),
    (&["EY", "Ernst & Young"], CONSULT, "it_consulting"),
    (&["KPMG"], CONSULT, "it_consulting"),
    (&["McKinsey", "McKinsey & Company"], CONSULT, "it_consulting"),
    (&["BCG", "Boston Consulting Group"], CONSULT, "it_consulting"),
    (&["Bain", "Bain & Company"], CONSULT, "it_consulting"),
    (&["Slalom", "Slalom Consulting"], CONSULT, "it_consulting"),
    (&["West Monroe"], CONSULT, "it_consulting"),
    (&["Protiviti"], CONSULT, "it_consulting"),
    (&["RSM"], CONSULT, "it_consulting"),
    (&["CGI"], CONSULT, "it_consulting"),
    (&["World Wide Technology", "WWT"], CONSULT, "it_consulting"),
    (&["Perficient"], CONSULT, "it_consulting"),
    (&["Booz Allen Hamilton", "Booz Allen"], CONSULT, "defense"),
    (&["Leidos"], CONSULT, "defense"),
    (&["SAIC", "Science Applications International"], CONSULT, "defense"),
    (&["CACI", "CACI International"], CONSULT, "defense"),
    (&["Infosys"], CONSULT, "it_consulting"),
    (&["Capgemini"], CONSULT, "it_consulting"),
    (&["Cognizant"], CONSULT, "it_consulting"),
    (&["IBM"], CONSULT, "it_consulting"),
    (&["Kyndryl"], CONSULT, "it_consulting"),
    // Established software / tech companies.
    (&["Workday"], SAAS, "b2b_saas"),
    (&["ServiceNow"], SAAS, "b2b_saas"),
    (&["Atlassian"], SAAS, "ai_devtools"),
    (&["HubSpot"], SAAS, "b2b_saas"),
    (&["Datadog"], SAAS, "ai_devtools"),
    (&["Twilio"], SAAS, "ai_devtools"),
    (&["Intuit"], SAAS, "banking_fintech"),
    (&["Autodesk"], SAAS, "b2b_saas"),
    (&["Okta"], SAAS, "cybersecurity"),
    (&["Cloudflare"], SAAS, "cybersecurity"),
    (&["CrowdStrike"], SAAS, "cybersecurity"),
    (&["Palo Alto Networks"], SAAS, "cybersecurity"),
    (&["Zscaler"], SAAS, "cybersecurity"),
    (&["Cisco", "Cisco Systems"], SAAS, "telecom_hardware"),
    (&["Intel"], SAAS, "telecom_hardware"),
    (&["AMD", "Advanced Micro Devices"], SAAS, "telecom_hardware"),
    (&["Qualcomm"], SAAS, "telecom_hardware"),
    // Public sector and research.
    (&["NASA", "NASA Jet Propulsion Laboratory", "JPL"], OTHER, "gov_ed"),
    (&["MITRE"], OTHER, "gov_ed"),
];

/// Legal and geographic words a company name may add after a curated name and still be that
/// company ("Ford Motor Company", "Goldman Sachs Group", "Visa U.S.A."). Words that name a line
/// of business ("Bank", "Health", "Financial", "Motors") are not filler: "Apple Bank" is not
/// Apple, so curated names that carry one list it in [`CURATED`].
#[rustfmt::skip]
const CORPORATE_FILLER: &[&str] = &[
    "company", "companies", "group", "holdings", "holding", "na", "usa", "us", "america", "north",
    "international", "worldwide", "enterprises", "com", "inc", "llc", "corp", "corporation", "co",
    "plc", "of", "and",
];

static CURATED_INDEX: LazyLock<HashMap<String, (&'static str, &'static str)>> =
    LazyLock::new(|| {
        let mut index = HashMap::new();
        for (names, company_type, industry) in CURATED {
            for name in *names {
                index.insert(company_key(name), (*company_type, *industry));
            }
        }
        index
    });

/// `(company_type, industry)` for well-known employers, matched on the normalized name or
/// the name followed only by corporate filler ("The Boeing Company", "Lowe's Companies").
pub fn curated_company_tag(name: &str) -> Option<(&'static str, &'static str)> {
    let normalized = normalize_company(name);
    let mut tokens: Vec<&str> = normalized.split_whitespace().collect();
    if tokens.first() == Some(&"the") {
        tokens.remove(0);
    }
    if tokens.is_empty() {
        return None;
    }
    for end in (1..=tokens.len()).rev() {
        if !tokens[end..].iter().all(|t| CORPORATE_FILLER.contains(t)) {
            continue;
        }
        if let Some(tag) = CURATED_INDEX.get(&tokens[..end].concat()) {
            return Some(*tag);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Evidence for Decision-1
// ---------------------------------------------------------------------------

/// Job boards and ATS hosts whose domain says nothing about the employer.
#[rustfmt::skip]
const JOB_BOARD_DOMAINS: &[&str] = &[
    "linkedin.com", "indeed.com", "glassdoor.com", "ziprecruiter.com", "simplify.jobs",
    "jobright.ai", "vansh.nyc", "applyguy.ai", "wellfound.com", "angel.co", "ycombinator.com",
    "workatastartup.com", "getro.com", "consider.com", "github.com", "joinhandshake.com",
    "handshake.com", "dice.com", "builtin.com", "monster.com", "careerbuilder.com",
    "usajobs.gov", "greenhouse.io", "lever.co", "ashbyhq.com", "myworkdayjobs.com",
    "myworkdaysite.com", "workday.com", "smartrecruiters.com", "icims.com", "taleo.net",
    "oraclecloud.com", "successfactors.com", "successfactors.eu", "jobvite.com", "bamboohr.com",
    "breezy.hr", "recruitee.com", "workable.com", "rippling.com", "rippling-ats.com", "gem.com",
    "eightfold.ai", "avature.net", "paylocity.com", "ultipro.com", "adp.com", "dayforcehcm.com",
    "paycomonline.net", "applytojob.com", "teamtailor.com", "pinpointhq.com", "jazzhr.com",
    "phenompeople.com", "brassring.com", "hiring.cafe", "levels.fyi", "trueup.io", "otta.com",
    "welcometothejungle.com",
];

/// The employer's own domain from a posting URL, or `None` for ATS / job-board / aggregator links.
fn employer_domain(url: &str) -> Option<String> {
    let (canon, ats) = canonicalize_url(url);
    if ats.is_some() || is_aggregator_url(&canon) {
        return None;
    }
    let domain = extract_domain(&canon)?;
    (!JOB_BOARD_DOMAINS.contains(&domain.as_str())).then_some(domain)
}

/// `greenhouse (boards.greenhouse.io/acme)` for an ATS link.
fn ats_hint(url: &str) -> Option<String> {
    let (canon, ats) = canonicalize_url(url);
    let ats = ats?;
    let parsed = url::Url::parse(&canon).ok()?;
    let host = parsed.host_str()?.trim_start_matches("www.");
    let board = parsed
        .path_segments()
        .and_then(|mut segs| segs.find(|s| !s.is_empty()))
        .unwrap_or_default();
    Some(if board.is_empty() {
        format!("{ats} ({host})")
    } else {
        format!("{ats} ({host}/{board})")
    })
}

/// True for postings found on VC portfolio boards or YC, whose companies are startups.
pub fn is_vc_board_source(source: &str) -> bool {
    let s = source.trim().to_ascii_lowercase();
    s.starts_with("getro:")
        || s.starts_with("consider:")
        || s.starts_with("ssr:")
        || s == "yc"
        || s.starts_with("yc_")
        || s.starts_with("yc-")
        || s.starts_with("yc:")
        || s == "ycombinator"
        || s == "workatastartup"
        || s == "waas"
}

/// What the postings say about one company.
#[derive(Debug, Clone, Default)]
struct CompanyEvidence {
    key: String,
    name: String,
    domain: Option<String>,
    ats: Vec<String>,
    titles: Vec<String>,
    locations: Vec<String>,
    sources: Vec<String>,
    from_vc_board: bool,
    postings: usize,
}

fn push_capped(list: &mut Vec<String>, value: &str, cap: usize) {
    let value = value.trim();
    if !value.is_empty() && list.len() < cap && !list.iter().any(|v| v.eq_ignore_ascii_case(value))
    {
        list.push(value.to_string());
    }
}

fn gather_evidence(postings: &[Posting]) -> BTreeMap<String, CompanyEvidence> {
    let mut by_key: BTreeMap<String, CompanyEvidence> = BTreeMap::new();
    for p in postings {
        let key = company_key(&p.company);
        if key.is_empty() {
            continue;
        }
        let e = by_key
            .entry(key.clone())
            .or_insert_with(|| CompanyEvidence {
                key,
                name: p.company.trim().to_string(),
                ..Default::default()
            });
        e.postings += 1;
        if e.domain.is_none() {
            e.domain = employer_domain(&p.url);
        }
        if let Some(hint) = ats_hint(&p.url) {
            push_capped(&mut e.ats, &hint, 2);
        }
        push_capped(&mut e.titles, &p.title, 6);
        push_capped(&mut e.locations, &p.locations, 4);
        for source in p.sources.split(';') {
            push_capped(&mut e.sources, source, 6);
            e.from_vc_board |= is_vc_board_source(source);
        }
    }
    by_key
}

/// Homepage `<title>` and description, used when Decision-1 is unsure.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HomepageSnippet {
    pub title: String,
    pub description: String,
}

impl HomepageSnippet {
    fn is_empty(&self) -> bool {
        self.title.is_empty() && self.description.is_empty()
    }
}

impl CompanyEvidence {
    fn state(&self, homepage: Option<&HomepageSnippet>) -> String {
        let mut s = format!("Company: {}\n", self.name);
        s.push_str(&format!(
            "Website domain: {}\n",
            self.domain.as_deref().unwrap_or("unknown")
        ));
        if !self.ats.is_empty() {
            s.push_str(&format!(
                "Applicant tracking system: {}\n",
                self.ats.join("; ")
            ));
        }
        if !self.titles.is_empty() {
            s.push_str(&format!(
                "Open internship titles: {}\n",
                self.titles.join("; ")
            ));
        }
        if !self.locations.is_empty() {
            s.push_str(&format!("Locations: {}\n", self.locations.join(" | ")));
        }
        if !self.sources.is_empty() {
            let vc = if self.from_vc_board {
                " (includes a venture-capital portfolio job board)"
            } else {
                ""
            };
            s.push_str(&format!("Found via: {}{vc}\n", self.sources.join("; ")));
        }
        if let Some(home) = homepage {
            if !home.title.is_empty() {
                s.push_str(&format!("Homepage title: {}\n", home.title));
            }
            if !home.description.is_empty() {
                s.push_str(&format!("Homepage description: {}\n", home.description));
            }
        }
        s
    }

    fn fallback_type(&self) -> &'static str {
        if self.from_vc_board {
            "startup"
        } else {
            "other"
        }
    }
}

// ---------------------------------------------------------------------------
// Homepage fetch
// ---------------------------------------------------------------------------

/// Fetches a company homepage snippet. Tests swap in a fixed map.
#[async_trait]
pub trait HomepageFetcher: Send + Sync {
    async fn fetch(&self, domain: &str) -> Option<HomepageSnippet>;
}

/// `GET https://<domain>/` with a 5 s timeout, reading at most 32 KB.
pub struct WebHomepageFetcher {
    client: reqwest::Client,
}

impl WebHomepageFetcher {
    pub fn new() -> Self {
        let client = reqwest::Client::builder()
            .user_agent(concat!("job-hunt/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(HOMEPAGE_TIMEOUT)
            .timeout(HOMEPAGE_TIMEOUT)
            .redirect(reqwest::redirect::Policy::limited(5))
            .build()
            .unwrap_or_default();
        Self { client }
    }
}

impl Default for WebHomepageFetcher {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl HomepageFetcher for WebHomepageFetcher {
    async fn fetch(&self, domain: &str) -> Option<HomepageSnippet> {
        let mut resp = self
            .client
            .get(format!("https://{domain}/"))
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let is_html = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_none_or(|v| v.contains("html"));
        if !is_html {
            return None;
        }
        let mut body: Vec<u8> = Vec::new();
        while body.len() < HOMEPAGE_MAX_BYTES {
            match resp.chunk().await {
                Ok(Some(chunk)) => body.extend_from_slice(&chunk),
                _ => break,
            }
        }
        body.truncate(HOMEPAGE_MAX_BYTES);
        let snippet = parse_homepage(&String::from_utf8_lossy(&body));
        (!snippet.is_empty()).then_some(snippet)
    }
}

fn clip(text: &str) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    text.chars().take(HOMEPAGE_FIELD_MAX_CHARS).collect()
}

/// `<title>` and `<meta name="description">` (or `og:description`) of an HTML page.
pub fn parse_homepage(html: &str) -> HomepageSnippet {
    use scraper::{Html, Selector};
    static TITLE: LazyLock<Selector> = LazyLock::new(|| Selector::parse("title").unwrap());
    static DESCRIPTION: LazyLock<Selector> = LazyLock::new(|| {
        Selector::parse(r#"meta[name="description"], meta[property="og:description"]"#).unwrap()
    });
    let doc = Html::parse_document(html);
    let title = doc
        .select(&TITLE)
        .next()
        .map(|t| clip(&t.text().collect::<String>()))
        .unwrap_or_default();
    let description = doc
        .select(&DESCRIPTION)
        .filter_map(|m| m.value().attr("content"))
        .map(clip)
        .find(|d| !d.is_empty())
        .unwrap_or_default();
    HomepageSnippet { title, description }
}

// ---------------------------------------------------------------------------
// Decision-1
// ---------------------------------------------------------------------------

fn company_questions() -> BTreeMap<String, DecisionQuestion> {
    BTreeMap::from([
        (
            "company_type".to_string(),
            DecisionQuestion::choice(
                "Which type of employer is this company? Use the name, domain, job titles, \
                 locations and the boards its jobs were found on.",
                COMPANY_TYPES,
            ),
        ),
        (
            "industry".to_string(),
            DecisionQuestion::choice(
                "Which industry is this company's main business in?",
                INDUSTRIES,
            ),
        ),
    ])
}

/// `(company_type, type confidence, industry, industry confidence)` from one response.
fn read_answer(resp: &DecisionResponse) -> Result<(String, f64, String, f64), DecisionError> {
    let ty = resp
        .choice("company_type")
        .ok_or_else(|| DecisionError::InvalidResponse("no company_type answer".into()))?;
    let industry = resp
        .choice("industry")
        .ok_or_else(|| DecisionError::InvalidResponse("no industry answer".into()))?;
    Ok((
        ty.choice.clone(),
        choice_confidence(ty),
        industry.choice.clone(),
        choice_confidence(industry),
    ))
}

/// One company: ask, add the homepage and ask again when unsure, then apply the confidence
/// floor. A failed second call keeps the first answer.
async fn classify_with_decision(
    client: &DecisionClient,
    model: &str,
    evidence: &CompanyEvidence,
    fetcher: &dyn HomepageFetcher,
) -> (Option<CompanyTag>, Option<DecisionError>) {
    let first = match client
        .decide(Some(model), &evidence.state(None), company_questions())
        .await
        .and_then(|r| read_answer(&r))
    {
        Ok(answer) => answer,
        Err(e) => return (None, Some(e)),
    };
    let mut best = first;
    let mut source = "decision";
    let mut later_error = None;
    if best.1 < HOMEPAGE_RETRY_BELOW {
        let homepage = match &evidence.domain {
            Some(domain) => fetcher.fetch(domain).await,
            None => None,
        };
        if let Some(homepage) = homepage {
            match client
                .decide(
                    Some(model),
                    &evidence.state(Some(&homepage)),
                    company_questions(),
                )
                .await
                .and_then(|r| read_answer(&r))
            {
                Ok(second) if second.1 >= best.1 => {
                    best = second;
                    source = "decision+homepage";
                }
                Ok(_) => {}
                Err(e) => later_error = Some(e),
            }
        }
    }
    let (mut company_type, confidence, mut industry, industry_confidence) = best;
    if confidence < MIN_ACCEPTED_CONFIDENCE {
        company_type = evidence.fallback_type().to_string();
        source = "decision_low_confidence";
    }
    if industry_confidence < MIN_ACCEPTED_CONFIDENCE {
        industry = "other".to_string();
    }
    let tag = CompanyTag {
        company_type,
        industry,
        confidence,
        source: source.to_string(),
        updated_at: chrono::Utc::now().to_rfc3339(),
    };
    (Some(tag), later_error)
}

// ---------------------------------------------------------------------------
// Applying tags
// ---------------------------------------------------------------------------

/// `company_type` / `industry` that the higher-priority layers set, field by field.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Partial {
    company_type: Option<String>,
    industry: Option<String>,
}

impl Partial {
    fn fill(&mut self, company_type: Option<String>, industry: Option<String>) {
        if self.company_type.is_none() {
            self.company_type = company_type;
        }
        if self.industry.is_none() {
            self.industry = industry;
        }
    }

    fn is_complete(&self) -> bool {
        self.company_type.is_some() && self.industry.is_some()
    }
}

/// Partial tags by [`company_key`], plus by [`core_key`] for names written differently.
#[derive(Default)]
struct NameMap {
    exact: HashMap<String, Partial>,
    core: HashMap<String, Partial>,
}

impl NameMap {
    fn insert(&mut self, name: &str, partial: Partial) {
        self.core
            .entry(core_key(name))
            .or_insert_with(|| partial.clone());
        self.exact.insert(company_key(name), partial);
    }

    fn get(&self, key: &str, name: &str) -> Option<&Partial> {
        self.exact
            .get(key)
            .or_else(|| self.core.get(&core_key(name)))
    }
}

/// The layers that never need the network.
struct KnownTags {
    overrides: NameMap,
    watchlist: NameMap,
    cache: CompanyTagCache,
}

impl KnownTags {
    fn new(
        settings: &UserSettings,
        watchlist_tags: &HashMap<String, (String, String)>,
        cache: CompanyTagCache,
    ) -> Self {
        let mut overrides = NameMap::default();
        for (name, ov) in &settings.company_overrides {
            let partial = Partial {
                company_type: ov
                    .company_type
                    .as_deref()
                    .and_then(|v| canonical_id(v, is_company_type)),
                industry: ov
                    .industry
                    .as_deref()
                    .and_then(|v| canonical_id(v, is_industry)),
            };
            overrides.insert(name, partial);
        }
        let mut watchlist = NameMap::default();
        for (name, (company_type, industry)) in watchlist_tags {
            let partial = Partial {
                company_type: canonical_id(company_type, is_company_type),
                industry: canonical_id(industry, is_industry),
            };
            watchlist.insert(name, partial);
        }
        Self {
            overrides,
            watchlist,
            cache,
        }
    }

    /// Overrides, watchlist, curated table, then cache.
    fn resolve(&self, key: &str, name: &str) -> Partial {
        let mut tags = self.overrides.get(key, name).cloned().unwrap_or_default();
        if let Some(w) = self.watchlist.get(key, name) {
            tags.fill(w.company_type.clone(), w.industry.clone());
        }
        if let Some((company_type, industry)) = curated_company_tag(name) {
            tags.fill(Some(company_type.into()), Some(industry.into()));
        }
        if let Some(cached) = self.cache.companies.get(key) {
            tags.fill(
                canonical_id(&cached.company_type, is_company_type),
                canonical_id(&cached.industry, is_industry),
            );
        }
        tags
    }
}

/// The first non-empty tags any of the company's postings already carry.
fn existing_tags(postings: &[Posting]) -> HashMap<String, Partial> {
    let mut out: HashMap<String, Partial> = HashMap::new();
    for p in postings {
        let entry = out.entry(company_key(&p.company)).or_default();
        let ty = (!p.company_type.trim().is_empty()).then(|| p.company_type.trim().to_string());
        let ind = (!p.industry.trim().is_empty()).then(|| p.industry.trim().to_string());
        entry.fill(ty, ind);
    }
    out
}

fn write_tags(postings: &mut [Posting], resolved: &HashMap<String, Partial>) {
    for p in postings {
        if let Some(tags) = resolved.get(&company_key(&p.company)) {
            if let Some(ty) = &tags.company_type {
                p.company_type = ty.clone();
            }
            if let Some(ind) = &tags.industry {
                p.industry = ind.clone();
            }
        }
    }
}

fn load_cache(data_dir: &Path, warnings: &mut Vec<String>) -> CompanyTagCache {
    CompanyTagCache::load(data_dir).unwrap_or_else(|e| {
        warnings.push(format!("company tags: {e:#}; starting a new cache"));
        CompanyTagCache::default()
    })
}

/// Tag every posting from overrides, watchlist tags, the curated table and the cache, without
/// calling Decision-1 or the network, so `/api/postings` reflects a UI override at once.
/// Companies none of them know keep the tags their postings already have.
pub fn apply_cached_and_override_tags(
    postings: &mut [Posting],
    settings: &UserSettings,
    watchlist_tags: &HashMap<String, (String, String)>,
    data_dir: &Path,
) {
    let mut ignored = Vec::new();
    let known = KnownTags::new(settings, watchlist_tags, load_cache(data_dir, &mut ignored));
    for w in ignored {
        tracing::warn!("{w}");
    }
    let mut resolved: HashMap<String, Partial> = HashMap::new();
    for p in postings.iter() {
        let key = company_key(&p.company);
        if !key.is_empty() && !resolved.contains_key(&key) {
            let tags = known.resolve(&key, &p.company);
            resolved.insert(key, tags);
        }
    }
    write_tags(postings, &resolved);
}

/// Tag every posting's company with a `company_type` and `industry` (see the module docs for
/// the order sources are tried in). New Decision-1 answers are saved to
/// `<data_dir>/company_tags.json`. Never fails: problems come back as warnings, at most one
/// for the Decisions API.
pub async fn classify_postings_companies(
    postings: &mut [Posting],
    settings: &UserSettings,
    watchlist_tags: &HashMap<String, (String, String)>,
    decision_client: Option<&DecisionClient>,
    data_dir: &Path,
) -> Vec<String> {
    let fetcher = WebHomepageFetcher::new();
    classify_postings_companies_with(
        postings,
        settings,
        watchlist_tags,
        decision_client,
        data_dir,
        &fetcher,
    )
    .await
}

/// [`classify_postings_companies`] with a chosen homepage fetcher.
pub async fn classify_postings_companies_with(
    postings: &mut [Posting],
    settings: &UserSettings,
    watchlist_tags: &HashMap<String, (String, String)>,
    decision_client: Option<&DecisionClient>,
    data_dir: &Path,
    fetcher: &dyn HomepageFetcher,
) -> Vec<String> {
    let mut warnings = Vec::new();
    let mut known = KnownTags::new(
        settings,
        watchlist_tags,
        load_cache(data_dir, &mut warnings),
    );
    let evidence = gather_evidence(postings);

    let mut resolved: HashMap<String, Partial> = HashMap::new();
    let mut pending: Vec<&CompanyEvidence> = Vec::new();
    for (key, e) in &evidence {
        let tags = known.resolve(key, &e.name);
        if !tags.is_complete() {
            pending.push(e);
        }
        resolved.insert(key.clone(), tags);
    }

    if let (Some(client), false) = (decision_client, pending.is_empty()) {
        // Companies with the most postings first, so a capped pass covers the most rows.
        pending.sort_by(|a, b| b.postings.cmp(&a.postings).then_with(|| a.key.cmp(&b.key)));
        let deferred = pending.len().saturating_sub(MAX_DECISIONS_PER_PASS);
        pending.truncate(MAX_DECISIONS_PER_PASS);
        let model = Some(settings.decision_model.trim())
            .filter(|m| !m.is_empty())
            .unwrap_or(client.model())
            .to_string();
        let model = model.as_str();
        let batch = run_decision_batch(pending, |e| async move {
            let (tag, err) = classify_with_decision(client, model, e, fetcher).await;
            (e, tag, err)
        })
        .await;
        if let Some(w) = batch.warning(
            "company tags",
            "company",
            "they keep their earlier or source-based tags",
        ) {
            warnings.push(w);
        }
        if deferred > 0 {
            warnings.push(format!(
                "company tags: {deferred} company(s) left for the next scan (at most {MAX_DECISIONS_PER_PASS} Decision-1 calls per pass)"
            ));
        }
        if !batch.done.is_empty() {
            for (e, tag) in batch.done {
                known.cache.companies.insert(e.key.clone(), tag);
            }
            if let Err(e) = known.cache.save(data_dir) {
                warnings.push(format!("company tags: could not save the cache: {e:#}"));
            }
            for (key, e) in &evidence {
                resolved.insert(key.clone(), known.resolve(key, &e.name));
            }
        }
    }

    // Still unknown: keep what the postings had, else the source-based default.
    let existing = existing_tags(postings);
    for (key, tags) in resolved.iter_mut() {
        if let Some(prev) = existing.get(key) {
            tags.fill(prev.company_type.clone(), prev.industry.clone());
        }
        let fallback = evidence
            .get(key)
            .map_or("other", CompanyEvidence::fallback_type);
        tags.fill(Some(fallback.to_string()), Some("other".to_string()));
    }
    write_tags(postings, &resolved);
    warnings
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::test_support::{choices, rate_limited, serve, unavailable_client};
    use crate::settings::CompanyOverride;
    use std::sync::Mutex;

    fn posting(company: &str, title: &str, url: &str, sources: &str) -> Posting {
        Posting {
            id: format!("{company}|{title}"),
            company: company.into(),
            title: title.into(),
            url: url.into(),
            sources: sources.into(),
            locations: "St. Louis, MO".into(),
            ..Default::default()
        }
    }

    fn tags(postings: &[Posting]) -> Vec<(&str, &str, &str)> {
        postings
            .iter()
            .map(|p| {
                (
                    p.company.as_str(),
                    p.company_type.as_str(),
                    p.industry.as_str(),
                )
            })
            .collect()
    }

    /// Homepage snippets by domain, recording each fetch.
    #[derive(Default)]
    struct FixedHomepages {
        pages: HashMap<String, HomepageSnippet>,
        fetched: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl HomepageFetcher for FixedHomepages {
        async fn fetch(&self, domain: &str) -> Option<HomepageSnippet> {
            self.fetched.lock().unwrap().push(domain.to_string());
            self.pages.get(domain).cloned()
        }
    }

    #[test]
    fn canonical_ids_and_curated_table() {
        assert_eq!(COMPANY_TYPES.len(), 6);
        assert_eq!(INDUSTRIES.len(), 15);
        for (_, ty, ind) in CURATED {
            assert!(is_company_type(ty), "{ty}");
            assert!(is_industry(ind), "{ind}");
        }
        let cases = [
            ("Google", BIG, "ai_devtools"),
            ("Google LLC", BIG, "ai_devtools"),
            ("ByteDance", BIG, "retail_consumer"),
            ("Jane Street", BIG, "banking_fintech"),
            ("D.E. Shaw & Co.", BIG, "banking_fintech"),
            ("The Boeing Company", F500, "aerospace"),
            ("Lockheed Martin Corporation", F500, "defense"),
            ("JPMorgan Chase & Co.", F500, "banking_fintech"),
            ("J.P. Morgan", F500, "banking_fintech"),
            ("Capital One Financial", F500, "banking_fintech"),
            ("U.S. Bank", F500, "banking_fintech"),
            ("Lowe's Companies, Inc.", F500, "retail_consumer"),
            ("Ford Motor Company", F500, "manufacturing_industrial"),
            ("Emerson Electric", F500, "manufacturing_industrial"),
            ("AT&T", F500, "telecom_hardware"),
            ("Mercy Health", F500, "healthcare_biotech"),
            ("Edward Jones", F500, "banking_fintech"),
            ("Booz Allen Hamilton", CONSULT, "defense"),
            ("Ernst & Young", CONSULT, "it_consulting"),
            ("World Wide Technology", CONSULT, "it_consulting"),
        ];
        for (name, ty, ind) in cases {
            assert_eq!(curated_company_tag(name), Some((ty, ind)), "{name}");
        }
        // A curated name followed by distinguishing words is a different company.
        for name in [
            "Ford Foundation",
            "Bain Capital",
            "Mercy Corps",
            "Spire Global",
            "Acme Robotics",
            "",
        ] {
            assert_eq!(curated_company_tag(name), None, "{name}");
        }
        assert_eq!(
            canonical_id("Big-Tech AI Quant", is_company_type),
            Some(BIG.into())
        );
        assert_eq!(core_key("The Boeing Company"), core_key("Boeing"));
        assert_eq!(core_key("Goldman Sachs Group, Inc."), "goldmansachs");
        assert_eq!(core_key("Bank of America"), "bank");
        assert_ne!(core_key("Nimbus Labs"), core_key("Nimbus"));
        assert_ne!(core_key("Apple Bank"), core_key("Apple"));
        assert_eq!(canonical_id("unicorn", is_company_type), None);
    }

    /// Live dogfooding tagged Apple Bank as Big Tech: "Bank" was corporate filler, so "Apple
    /// Bank" was read as "Apple". Line-of-business words now count, and the curated names that
    /// carry one list it.
    #[test]
    fn business_words_are_not_corporate_filler() {
        assert_eq!(curated_company_tag("Apple Bank"), None);
        assert!(curated_company_tag("Apple").is_some());
        assert!(curated_company_tag("Apple Inc.").is_some());
        for name in [
            "Apple Bank for Savings",
            "Fidelity Bank",
            "Ford Health",
            "Tesla Financial",
        ] {
            assert_eq!(curated_company_tag(name), None, "{name}");
        }

        // Every name that matched only through a dropped word is still matched.
        let kept = [
            ("Oracle", BIG, "b2b_saas"),
            ("Oracle Corporation", BIG, "b2b_saas"),
            ("Oracle Health", BIG, "healthcare_biotech"),
            ("Cerner Corporation", BIG, "healthcare_biotech"),
            ("Tesla Motors", BIG, "manufacturing_industrial"),
            ("General Electric Company", F500, "aerospace"),
            ("Ford Motor", F500, "manufacturing_industrial"),
            ("General Motors Company", F500, "manufacturing_industrial"),
            ("GM Financial", F500, "banking_fintech"),
            ("Capital One Financial Corporation", F500, "banking_fintech"),
            ("Capital One Bank (USA), N.A.", F500, "banking_fintech"),
            ("JPMorgan Chase Bank, N.A.", F500, "banking_fintech"),
            ("Wells Fargo Bank", F500, "banking_fintech"),
            ("Goldman Sachs Bank USA", F500, "banking_fintech"),
            ("Discover Financial", F500, "banking_fintech"),
            ("Discover Bank", F500, "banking_fintech"),
            ("U.S. Bancorp", F500, "banking_fintech"),
            ("Commerce Bank", F500, "banking_fintech"),
            ("Commerce Bancshares, Inc.", F500, "banking_fintech"),
            ("UMB Bank", F500, "banking_fintech"),
            ("UMB Financial Corporation", F500, "banking_fintech"),
            ("PNC Bank", F500, "banking_fintech"),
            ("PNC Financial Services Group", F500, "banking_fintech"),
            ("Stifel Financial Corp.", F500, "banking_fintech"),
            ("CNA Financial", F500, "insurance"),
            ("BJC HealthCare", F500, "healthcare_biotech"),
            ("Bayer HealthCare", F500, "healthcare_biotech"),
            ("Abbott Laboratories", F500, "healthcare_biotech"),
            ("Emerson Electric Co.", F500, "manufacturing_industrial"),
        ];
        for (name, ty, ind) in kept {
            assert_eq!(curated_company_tag(name), Some((ty, ind)), "{name}");
        }
        // Instana is IBM's, but it is left to Decision-1 rather than curated as Big Tech.
        assert_eq!(curated_company_tag("Instana"), None);

        assert_eq!(
            industry_description("energy_utilities"),
            Some("Energy, oil and gas, utilities, climate infrastructure.")
        );
        assert!(company_type_description(" startup ").is_some());
        for id in ["other", "", "bogus"] {
            assert_eq!(industry_description(id), None, "{id}");
            assert_eq!(company_type_description(id), None, "{id}");
        }
    }

    #[test]
    fn evidence_finds_employer_domains_and_vc_sources() {
        assert_eq!(
            employer_domain("https://careers.acme-robotics.com/jobs/123"),
            Some("acme-robotics.com".into())
        );
        for url in [
            "https://boards.greenhouse.io/acme/jobs/1",
            "https://jobs.lever.co/acme/abc",
            "https://acme.wd5.myworkdayjobs.com/en-US/External/job/X_R1",
            "https://www.linkedin.com/jobs/view/1",
            "https://simplify.jobs/jobs/click/1",
            "",
        ] {
            assert_eq!(employer_domain(url), None, "{url}");
        }
        assert_eq!(
            ats_hint("https://boards.greenhouse.io/acme/jobs/1").as_deref(),
            Some("greenhouse (boards.greenhouse.io/acme)")
        );
        for s in [
            "getro:Accel",
            "consider:Sequoia",
            "ssr:a16z",
            "ssr:Greylock",
            "yc",
            "yc_directory",
        ] {
            assert!(is_vc_board_source(s), "{s}");
        }
        for s in ["simplify", "jobright", "ats:acme", "cycle"] {
            assert!(!is_vc_board_source(s), "{s}");
        }

        let postings = vec![
            posting(
                "Nimbus",
                "SWE Intern",
                "https://jobs.ashbyhq.com/nimbus/1",
                "getro:Accel",
            ),
            posting(
                "Nimbus Inc.",
                "Platform Intern",
                "https://nimbus.dev/careers/2",
                "simplify",
            ),
        ];
        let evidence = gather_evidence(&postings);
        let e = &evidence["nimbus"];
        assert_eq!(e.postings, 2);
        assert_eq!(e.domain.as_deref(), Some("nimbus.dev"));
        assert!(e.from_vc_board);
        let state = e.state(Some(&HomepageSnippet {
            title: "Nimbus — edge compute".into(),
            description: "Run code near users".into(),
        }));
        for needle in [
            "Company: Nimbus\n",
            "Website domain: nimbus.dev",
            "Applicant tracking system: ashby (jobs.ashbyhq.com/nimbus)",
            "Open internship titles: SWE Intern; Platform Intern",
            "Locations: St. Louis, MO",
            "Found via: getro:Accel; simplify (includes a venture-capital portfolio job board)",
            "Homepage title: Nimbus — edge compute",
            "Homepage description: Run code near users",
        ] {
            assert!(state.contains(needle), "missing {needle:?} in\n{state}");
        }
    }

    #[test]
    fn homepage_parsing_reads_title_and_description() {
        let html = r#"<html><head><title>
            Acme   Robotics | Warehouse robots</title>
            <meta property="og:description" content="OG text">
            <meta name="description" content="Autonomous forklifts for warehouses.">
            </head><body>ignored</body></html>"#;
        let snippet = parse_homepage(html);
        assert_eq!(snippet.title, "Acme Robotics | Warehouse robots");
        assert_eq!(snippet.description, "OG text");
        assert!(parse_homepage("<html><body>nothing</body></html>").is_empty());
        let long = format!("<title>{}</title>", "x".repeat(1000));
        assert_eq!(parse_homepage(&long).title.len(), HOMEPAGE_FIELD_MAX_CHARS);
    }

    #[tokio::test]
    async fn layers_apply_in_priority_order_and_decisions_are_cached() {
        let mock = serve(|body| {
            let state = body["state"].as_str().unwrap_or_default();
            let answer = if state.contains("Company: Nimbus") {
                choices(&[
                    ("company_type", "startup", 0.92),
                    ("industry", "ai_devtools", 0.81),
                ])
            } else {
                choices(&[
                    ("company_type", "midsize_b2b_saas", 0.88),
                    ("industry", "b2b_saas", 0.77),
                ])
            };
            (200, answer)
        })
        .await;
        let dir = tempfile::tempdir().unwrap();
        let mut settings = UserSettings::default();
        settings.company_overrides.insert(
            "Boeing".into(),
            CompanyOverride {
                company_type: None,
                industry: Some("defense".into()),
            },
        );
        settings.company_overrides.insert(
            "Ledgerly".into(),
            CompanyOverride {
                company_type: Some("Startup".into()),
                industry: Some("banking_fintech".into()),
            },
        );
        let watchlist = HashMap::from([(
            "Gateway Health Partners".to_string(),
            (
                "fortune_500_enterprise".to_string(),
                "healthcare_biotech".to_string(),
            ),
        )]);
        let mut postings = vec![
            posting(
                "The Boeing Company",
                "SWE Intern",
                "https://jobs.boeing.com/job/1",
                "simplify",
            ),
            posting(
                "Ledgerly",
                "SWE Intern",
                "https://ledgerly.io/jobs/1",
                "simplify",
            ),
            posting("Gateway Health Partners", "SWE Intern", "", "simplify"),
            posting(
                "Nimbus",
                "SWE Intern",
                "https://jobs.ashbyhq.com/nimbus/1",
                "getro:Accel",
            ),
            posting(
                "Nimbus",
                "Infra Intern",
                "https://jobs.ashbyhq.com/nimbus/2",
                "getro:Accel",
            ),
            posting(
                "Quarry Software",
                "SWE Intern",
                "https://quarry.com/jobs/9",
                "simplify",
            ),
        ];
        let homepages = FixedHomepages::default();
        let warnings = classify_postings_companies_with(
            &mut postings,
            &settings,
            &watchlist,
            Some(&mock.client),
            dir.path(),
            &homepages,
        )
        .await;
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(
            tags(&postings),
            [
                // Override industry on top of the curated type.
                ("The Boeing Company", F500, "defense"),
                ("Ledgerly", "startup", "banking_fintech"),
                ("Gateway Health Partners", F500, "healthcare_biotech"),
                ("Nimbus", "startup", "ai_devtools"),
                ("Nimbus", "startup", "ai_devtools"),
                ("Quarry Software", SAAS, "b2b_saas"),
            ]
        );
        // Only the two unknown companies were asked, once each, with both questions.
        let requests = mock.requests();
        assert_eq!(requests.len(), 2);
        for r in &requests {
            assert_eq!(r["model"], "google/gemini-decision-2");
            let questions = r["questions"].as_object().unwrap();
            assert_eq!(questions.len(), 2);
            assert_eq!(
                questions["company_type"]["criteria"]
                    .as_object()
                    .unwrap()
                    .len(),
                6
            );
            assert_eq!(
                questions["industry"]["criteria"].as_object().unwrap().len(),
                15
            );
        }
        assert!(
            homepages.fetched.lock().unwrap().is_empty(),
            "confident answers skip the homepage"
        );

        let cache = CompanyTagCache::load(dir.path()).unwrap();
        assert_eq!(cache.companies.len(), 2);
        let nimbus = cache.get("Nimbus, Inc.").unwrap();
        assert_eq!(
            (
                nimbus.company_type.as_str(),
                nimbus.industry.as_str(),
                nimbus.source.as_str()
            ),
            ("startup", "ai_devtools", "decision")
        );
        assert_eq!(nimbus.confidence, 0.92);
        assert!(!nimbus.updated_at.is_empty());

        // A second pass is answered from the cache; a new override wins over the cached answer.
        settings.company_overrides.insert(
            "Quarry Software".into(),
            CompanyOverride {
                company_type: Some("it_consulting".into()),
                industry: None,
            },
        );
        let mut again: Vec<Posting> = postings
            .iter()
            .cloned()
            .map(|mut p| {
                p.company_type.clear();
                p.industry.clear();
                p
            })
            .collect();
        let warnings = classify_postings_companies_with(
            &mut again,
            &settings,
            &watchlist,
            Some(&mock.client),
            dir.path(),
            &homepages,
        )
        .await;
        assert!(warnings.is_empty());
        assert_eq!(mock.requests().len(), 2);
        assert_eq!(tags(&again)[5], ("Quarry Software", CONSULT, "b2b_saas"));

        // The sync helper gives the same answer without any network.
        let mut synced: Vec<Posting> = again
            .iter()
            .cloned()
            .map(|mut p| {
                p.company_type.clear();
                p.industry.clear();
                p
            })
            .collect();
        apply_cached_and_override_tags(&mut synced, &settings, &watchlist, dir.path());
        assert_eq!(tags(&synced), tags(&again));
    }

    #[tokio::test]
    async fn unsure_answers_add_the_homepage_then_fall_back() {
        let mock = serve(|body| {
            let state = body["state"].as_str().unwrap_or_default();
            let answer = match (
                state.contains("Company: Lumen Grid"),
                state.contains("Homepage"),
            ) {
                // First ask: unsure. With the homepage: sure.
                (true, false) => {
                    choices(&[("company_type", "other", 0.41), ("industry", "other", 0.4)])
                }
                (true, true) => choices(&[
                    ("company_type", "startup", 0.83),
                    ("industry", "energy_utilities", 0.9),
                ]),
                // Never sure, even with the homepage.
                (false, _) => choices(&[
                    ("company_type", "midsize_b2b_saas", 0.3),
                    ("industry", "b2b_saas", 0.45),
                ]),
            };
            (200, answer)
        })
        .await;
        let dir = tempfile::tempdir().unwrap();
        let homepages = FixedHomepages {
            pages: HashMap::from([
                (
                    "lumengrid.com".to_string(),
                    HomepageSnippet {
                        title: "Lumen Grid".into(),
                        description: "Grid batteries for utilities".into(),
                    },
                ),
                (
                    "fogbank.io".to_string(),
                    HomepageSnippet {
                        title: "Fogbank".into(),
                        description: String::new(),
                    },
                ),
            ]),
            ..Default::default()
        };
        let mut postings = vec![
            posting(
                "Lumen Grid",
                "SWE Intern",
                "https://lumengrid.com/careers/1",
                "simplify",
            ),
            posting(
                "Fogbank",
                "SWE Intern",
                "https://fogbank.io/jobs/1",
                "ssr:a16z",
            ),
            posting(
                "Fogbank Labs",
                "SWE Intern",
                "https://fogbanklabs.com/jobs/1",
                "simplify",
            ),
        ];
        let warnings = classify_postings_companies_with(
            &mut postings,
            &UserSettings::default(),
            &HashMap::new(),
            Some(&mock.client),
            dir.path(),
            &homepages,
        )
        .await;
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(
            tags(&postings),
            [
                ("Lumen Grid", "startup", "energy_utilities"),
                // Still unsure: VC-board companies default to startup, others to other.
                ("Fogbank", "startup", "other"),
                ("Fogbank Labs", "other", "other"),
            ]
        );
        let mut fetched = homepages.fetched.lock().unwrap().clone();
        fetched.sort();
        assert_eq!(fetched, ["fogbank.io", "fogbanklabs.com", "lumengrid.com"]);
        // Lumen Grid and Fogbank were asked twice; Fogbank Labs had no homepage snippet.
        assert_eq!(mock.requests().len(), 5);
        let cache = CompanyTagCache::load(dir.path()).unwrap();
        assert_eq!(cache.get("Lumen Grid").unwrap().source, "decision+homepage");
        assert_eq!(
            cache.get("Fogbank").unwrap().source,
            "decision_low_confidence"
        );
    }

    #[tokio::test]
    async fn rate_limits_and_missing_clients_fall_back_without_failing() {
        let dir = tempfile::tempdir().unwrap();
        let fresh = || {
            let mut kept = posting(
                "Orbit Labs",
                "SWE Intern",
                "https://orbit.dev/jobs/1",
                "simplify",
            );
            kept.company_type = "midsize_b2b_saas".into();
            kept.industry = "ai_devtools".into();
            vec![
                posting("Google", "SWE Intern", "", "simplify"),
                posting(
                    "Pebble AI",
                    "SWE Intern",
                    "https://pebble.ai/jobs/1",
                    "getro:Accel",
                ),
                posting(
                    "Riverbend Co",
                    "SWE Intern",
                    "https://riverbend.com/jobs/1",
                    "simplify",
                ),
                kept,
                posting(
                    "Orbit Labs",
                    "Infra Intern",
                    "https://orbit.dev/jobs/2",
                    "simplify",
                ),
            ]
        };
        let expected = [
            ("Google", BIG, "ai_devtools"),
            ("Pebble AI", "startup", "other"),
            ("Riverbend Co", "other", "other"),
            // Earlier tags on any of a company's postings are kept for all of them.
            ("Orbit Labs", SAAS, "ai_devtools"),
            ("Orbit Labs", SAAS, "ai_devtools"),
        ];
        let homepages = FixedHomepages::default();

        let mut postings = fresh();
        let warnings = classify_postings_companies_with(
            &mut postings,
            &UserSettings::default(),
            &HashMap::new(),
            None,
            dir.path(),
            &homepages,
        )
        .await;
        assert!(warnings.is_empty());
        assert_eq!(tags(&postings), expected);

        let mock = serve(|_| rate_limited()).await;
        let mut postings = fresh();
        let warnings = classify_postings_companies_with(
            &mut postings,
            &UserSettings::default(),
            &HashMap::new(),
            Some(&mock.client),
            dir.path(),
            &homepages,
        )
        .await;
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0].starts_with("company tags: 3 company(s)"),
            "{warnings:?}"
        );
        assert!(warnings[0].contains("rate limited"), "{warnings:?}");
        assert_eq!(tags(&postings), expected);
        assert!(mock.requests().len() <= crate::pipeline::DECISION_CONCURRENCY);

        let mut postings = fresh();
        let warnings = classify_postings_companies_with(
            &mut postings,
            &UserSettings::default(),
            &HashMap::new(),
            Some(&unavailable_client()),
            dir.path(),
            &homepages,
        )
        .await;
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("unavailable"), "{warnings:?}");
        assert_eq!(tags(&postings), expected);
        // Fallbacks are never cached, so a later pass asks again.
        assert!(!CompanyTagCache::path(dir.path()).exists());
    }

    #[test]
    fn a_corrupt_cache_is_replaced_not_fatal() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(CompanyTagCache::path(dir.path()), "{not json").unwrap();
        let mut postings = vec![posting("Boeing", "SWE Intern", "", "simplify")];
        apply_cached_and_override_tags(
            &mut postings,
            &UserSettings::default(),
            &HashMap::new(),
            dir.path(),
        );
        assert_eq!(tags(&postings), [("Boeing", F500, "aerospace")]);
        assert!(CompanyTagCache::load(dir.path()).is_err());
    }
}
