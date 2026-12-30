//! Role-level deduplication: across sources, and against `applications.csv` (deterministic
//! normalization first, then a tie-breaker for fuzzy pairs: Decision-1 or a single batched
//! tool-free LLM call).
//!
//! Nothing here deletes or merges postings by company: applied matches only change `status`.

use crate::ai::decisions::{DecisionClient, DecisionError, DecisionQuestion};
use crate::ai::prompts::{build_dedupe_prompt, DedupeBatchResponse, DedupePairInput};
use crate::ai::{run_json_with_retry, LlmRequest, LlmRunner, TaskKind};
use crate::config::AiStageConfig;
use crate::models::{Application, Posting};
use crate::pipeline::filter::{infer_role_track, RoleTrack};
use crate::pipeline::normalize::{
    canonicalize_url, company_match_key, is_aggregator_url, is_specific_job_url, normalize_company,
    normalize_location, normalize_location_list, normalize_title, title_match_key, url_match_key,
};
use crate::pipeline::run_decision_batch;
use crate::pipeline::simplify_import::{MatchIndex, MatchKey};
use crate::storage::merge::{is_sticky_posting_status, merge_semicolon_list};
use chrono::{Datelike, NaiveDate};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::LazyLock;

/// Titles at or above this token-Jaccard similarity (same company) are the same role.
pub const SAME_ROLE_JACCARD: f64 = 0.85;
/// Same-company titles in `[AMBIGUOUS_JACCARD, SAME_ROLE_JACCARD)` go to the LLM tie-breaker.
pub const AMBIGUOUS_JACCARD: f64 = 0.35;

#[derive(Debug, Default, Clone)]
pub struct DedupeStats {
    /// Postings marked applied without a tie-breaker (exact, and in v2 also same-role variants).
    pub exact_matches: usize,
    pub llm_pairs_checked: usize,
    pub llm_same_role: usize,
    /// Distinct title pairs Decision-1 answered, and postings it marked applied.
    pub decision_pairs_checked: usize,
    pub decision_same_role: usize,
    /// IDs of postings that count as applied only at level 3 (same track and season at an
    /// applied company) or 4 (any role there). Their `status` is left alone, so lowering
    /// `applied_match_level` later brings them back.
    pub broad_match_ids: Vec<String>,
    pub warnings: Vec<String>,
}

// ---------------------------------------------------------------------------
// Cross-source dedupe
// ---------------------------------------------------------------------------

fn source_set(sources: &str) -> HashSet<String> {
    sources
        .split(';')
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

/// City-level key for the first listed location ("San Francisco, CA" and
/// "San Francisco, California" agree; any remote mention collapses to "remote").
fn primary_location_key(locations: &str) -> String {
    let first = locations.split(';').next().unwrap_or_default();
    let norm = normalize_location(first);
    if norm.split_whitespace().any(|w| w == "remote") {
        return "remote".to_string();
    }
    normalize_location(first.split(',').next().unwrap_or_default())
}

fn company_title_location_key(p: &Posting) -> Option<String> {
    let company = company_match_key(&p.company);
    let title = title_match_key(&p.company, &p.title);
    if company.is_empty() || title.is_empty() {
        return None;
    }
    Some(format!(
        "{company}|{title}|{}",
        primary_location_key(&p.locations)
    ))
}

/// 0 = direct ATS job URL, 1 = other direct job URL, 2 = aggregator redirect,
/// 3 = empty / `N/A` / careers root.
fn url_quality(url: &str) -> u8 {
    let (canon, ats) = canonicalize_url(url);
    if canon.starts_with("https://go.vansh.nyc/")
        || canon.starts_with("https://jobright.ai/jobs/info/")
    {
        2 // Unique per job, but prefer a direct employer URL for display.
    } else if is_specific_job_url(&canon) {
        if ats.is_some() {
            0
        } else {
            1
        }
    } else if is_aggregator_url(url) {
        2
    } else {
        3
    }
}

fn parse_date(s: &str) -> Option<NaiveDate> {
    let s = s.trim();
    NaiveDate::parse_from_str(s.get(..10).unwrap_or(s), "%Y-%m-%d").ok()
}

/// Pick the newest (`newest = true`) or oldest date string; unparseable values only win when
/// nothing parses.
fn pick_date<'a>(values: impl Iterator<Item = &'a str>, newest: bool) -> String {
    let mut best: Option<(NaiveDate, &str)> = None;
    let mut fallback: Option<&str> = None;
    for v in values {
        let v = v.trim();
        if v.is_empty() {
            continue;
        }
        match parse_date(v) {
            Some(date) => {
                let better = best.is_none_or(|(b, _)| if newest { date > b } else { date < b });
                if better {
                    best = Some((date, v));
                }
            }
            None => {
                fallback.get_or_insert(v);
            }
        }
    }
    best.map(|(_, v)| v)
        .or(fallback)
        .unwrap_or_default()
        .to_string()
}

fn status_priority(status: &str) -> u8 {
    match status.trim().to_ascii_lowercase().as_str() {
        "applied" => 4,
        "skipped" => 3,
        "new" => 2,
        "" => 0,
        _ => 1,
    }
}

fn merge_group(mut members: Vec<Posting>) -> Posting {
    if members.len() == 1 {
        return members.pop().expect("non-empty group");
    }
    let primary_idx = members
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| {
            url_quality(&a.url)
                .cmp(&url_quality(&b.url))
                .then_with(|| a.id.cmp(&b.id))
        })
        .map(|(i, _)| i)
        .unwrap_or(0);
    let mut out = members[primary_idx].clone();

    out.sources = members.iter().fold(String::new(), |acc, m| {
        merge_semicolon_list(&acc, &m.sources)
    });
    out.posted = pick_date(members.iter().map(|m| m.posted.as_str()), true);
    out.updated = pick_date(members.iter().map(|m| m.updated.as_str()), true);
    out.first_seen = pick_date(members.iter().map(|m| m.first_seen.as_str()), false);
    if out.ats.trim().is_empty() {
        if let Some(m) = members.iter().find(|m| !m.ats.trim().is_empty()) {
            out.ats = m.ats.clone();
        }
    }
    if out.company_type.trim().is_empty() {
        if let Some(m) = members.iter().find(|m| !m.company_type.trim().is_empty()) {
            out.company_type = m.company_type.clone();
        }
    }
    if out.industry.trim().is_empty() {
        if let Some(m) = members.iter().find(|m| !m.industry.trim().is_empty()) {
            out.industry = m.industry.clone();
        }
    }
    out.role_tier = members
        .iter()
        .map(|m| m.role_tier)
        .min()
        .unwrap_or(out.role_tier);
    if out.role_track.trim().is_empty() || out.role_track == "swe" {
        if let Some(specific) = members
            .iter()
            .map(|m| m.role_track.trim())
            .find(|t| !t.is_empty() && *t != "swe")
        {
            out.role_track = specific.to_string();
        } else if out.role_track.trim().is_empty() {
            if let Some(any) = members
                .iter()
                .map(|m| m.role_track.trim())
                .find(|t| !t.is_empty())
            {
                out.role_track = any.to_string();
            }
        }
    }
    out.location_rank = members
        .iter()
        .map(|m| m.location_rank)
        .min()
        .unwrap_or(out.location_rank);
    out.remote = members.iter().any(|m| m.remote);

    let all_locations: Vec<String> = std::iter::once(out.locations.clone())
        .chain(members.iter().map(|m| m.locations.clone()))
        .collect();
    out.locations = normalize_location_list(&all_locations);

    let seasons = members.iter().fold(String::new(), |acc, m| {
        merge_semicolon_list(&acc, &m.seasons)
    });
    let concrete: Vec<&str> = seasons
        .split("; ")
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("unspecified"))
        .collect();
    out.seasons = if concrete.is_empty() {
        seasons
    } else {
        concrete.join("; ")
    };

    if let Some(best_status) = members.iter().max_by_key(|m| status_priority(&m.status)) {
        out.status = best_status.status.clone();
    }

    let mut notes: Vec<&str> = Vec::new();
    for m in &members {
        let n = m.notes.trim();
        if !n.is_empty() && !notes.contains(&n) {
            notes.push(n);
        }
    }
    out.notes = notes.join(" | ");
    out
}

/// Merge postings that describe the same job across sources.
///
/// Groups by `id`, by canonical job URL, and (only across *different* sources) by normalized
/// `company + title + primary city`. Same-source rows with different IDs stay separate since
/// they are distinct requisitions. Merged rows union `sources` and locations, keep the newest
/// `posted`/`updated`, the earliest `first_seen`, the best (lowest) `role_tier` and
/// `location_rank`, a non-empty `ats`, and prefer a direct ATS URL over aggregator redirects.
/// Output keeps first-appearance order.
pub fn dedupe_cross_source(postings: Vec<Posting>) -> Vec<Posting> {
    let mut groups: Vec<Vec<Posting>> = Vec::new();
    let mut group_sources: Vec<HashSet<String>> = Vec::new();
    let mut by_id: HashMap<String, usize> = HashMap::new();
    let mut by_url: HashMap<String, usize> = HashMap::new();
    let mut by_ctl: HashMap<String, Vec<usize>> = HashMap::new();

    for p in postings {
        let id = p.id.trim().to_string();
        let url_key = url_match_key(&p.url);
        let ctl_key = company_title_location_key(&p);
        let sources = source_set(&p.sources);

        let target = (!id.is_empty())
            .then(|| by_id.get(&id).copied())
            .flatten()
            .or_else(|| url_key.as_ref().and_then(|k| by_url.get(k).copied()))
            .or_else(|| {
                ctl_key.as_ref().and_then(|k| {
                    by_ctl.get(k).and_then(|candidates| {
                        candidates
                            .iter()
                            .copied()
                            .find(|&g| group_sources[g].is_disjoint(&sources))
                    })
                })
            });

        let gi = match target {
            Some(g) => g,
            None => {
                groups.push(Vec::new());
                group_sources.push(HashSet::new());
                groups.len() - 1
            }
        };
        groups[gi].push(p);
        group_sources[gi].extend(sources);
        if !id.is_empty() {
            by_id.entry(id).or_insert(gi);
        }
        if let Some(k) = url_key {
            by_url.entry(k).or_insert(gi);
        }
        if let Some(k) = ctl_key {
            let entry = by_ctl.entry(k).or_default();
            if !entry.contains(&gi) {
                entry.push(gi);
            }
        }
    }

    groups.into_iter().map(merge_group).collect()
}

// ---------------------------------------------------------------------------
// Title similarity
// ---------------------------------------------------------------------------

fn jaccard_of_normalized(a: &str, b: &str) -> f64 {
    let ta: HashSet<&str> = a.split_whitespace().collect();
    let tb: HashSet<&str> = b.split_whitespace().collect();
    if ta.is_empty() && tb.is_empty() {
        return 1.0;
    }
    let inter = ta.intersection(&tb).count();
    let union = ta.union(&tb).count();
    if union == 0 {
        0.0
    } else {
        inter as f64 / union as f64
    }
}

/// Token-set Jaccard similarity of `normalize_title(a)` vs `normalize_title(b)` (0.0..=1.0).
pub fn title_jaccard(a: &str, b: &str) -> f64 {
    jaccard_of_normalized(&normalize_title(a), &normalize_title(b))
}

// ---------------------------------------------------------------------------
// Dedupe against applications.csv
// ---------------------------------------------------------------------------

struct AppKey<'a> {
    company: String,
    title: String,
    role: &'a str,
}

fn is_same_role_decision(decision: &str) -> bool {
    decision
        .trim()
        .to_ascii_lowercase()
        .replace([' ', '-'], "_")
        == "same_role"
}

/// Mark postings the user already applied to as `status = "applied"`:
///
/// 1. exact canonical job URL or Simplify click ID (placeholder URLs never match);
/// 2. same normalized company and equal normalized title or Jaccard >= 0.85;
/// 3. same company with Jaccard in `0.35..0.85` -> one batched tool-free LLM call; postings
///    the model calls `same_role` are marked applied.
///
/// Different roles at the same company are kept. LLM failures never panic: they are reported
/// in `warnings` and the affected postings are left untouched.
pub async fn dedupe_against_applications(
    postings: &mut [Posting],
    apps: &[Application],
    runner: Option<&dyn LlmRunner>,
    extract_cfg: &AiStageConfig,
) -> DedupeStats {
    let mut stats = DedupeStats::default();

    let index = MatchIndex::from_applications(apps);
    stats.exact_matches = index.mark_applied(postings);
    let app_keys: Vec<AppKey> = apps
        .iter()
        .map(|a| AppKey {
            company: company_match_key(&a.company),
            title: title_match_key(&a.company, &a.role),
            role: a.role.trim(),
        })
        .filter(|k| !k.company.is_empty())
        .collect();

    let mut pairs: Vec<DedupePairInput> = Vec::new();
    let mut pair_targets: HashMap<String, usize> = HashMap::new();

    for (idx, posting) in postings.iter_mut().enumerate() {
        if is_sticky_posting_status(&posting.status) {
            continue;
        }
        let p_company = company_match_key(&posting.company);
        let p_title = title_match_key(&posting.company, &posting.title);

        let mut matched = false;
        let mut fuzzy_roles: Vec<&str> = Vec::new();
        for app in &app_keys {
            if p_company.is_empty() || app.company != p_company {
                continue;
            }
            let j = jaccard_of_normalized(&app.title, &p_title);
            if j >= SAME_ROLE_JACCARD {
                matched = true;
                break;
            }
            if j >= AMBIGUOUS_JACCARD && !fuzzy_roles.contains(&app.role) {
                fuzzy_roles.push(app.role);
            }
        }

        if matched {
            posting.status = "applied".to_string();
            stats.exact_matches += 1;
            continue;
        }
        for role in fuzzy_roles {
            let pair_id = format!("pair-{}", pairs.len() + 1);
            pair_targets.insert(pair_id.clone(), idx);
            pairs.push(DedupePairInput {
                pair_id,
                company: posting.company.clone(),
                applied_role: role.to_string(),
                candidate_title: posting.title.clone(),
            });
        }
    }

    run_llm_tie_breaker(
        postings,
        &pairs,
        &pair_targets,
        runner,
        extract_cfg,
        &mut stats,
    )
    .await;
    stats
}

/// Send same-company title `pairs` to one batched tool-free LLM call and mark the postings it
/// calls `same_role` applied. Failures become warnings; affected postings stay as they are.
async fn run_llm_tie_breaker(
    postings: &mut [Posting],
    pairs: &[DedupePairInput],
    pair_targets: &HashMap<String, usize>,
    runner: Option<&dyn LlmRunner>,
    extract_cfg: &AiStageConfig,
    stats: &mut DedupeStats,
) {
    if pairs.is_empty() {
        return;
    }

    let Some(runner) = runner else {
        stats.warnings.push(format!(
            "dedupe: {} ambiguous same-company title pair(s) left unresolved (LLM tie-breaker disabled); those postings stay `new`",
            pairs.len()
        ));
        return;
    };

    let (system_prompt, user_prompt, schema) = build_dedupe_prompt(pairs);
    let req = LlmRequest {
        system_prompt,
        user_prompt,
        json_schema: (!schema.trim().is_empty()).then_some(schema),
        task_kind: TaskKind::Extract,
    };

    match run_json_with_retry::<DedupeBatchResponse>(runner, &req, extract_cfg).await {
        Ok(resp) => {
            stats.llm_pairs_checked = pairs.len();
            let mut answered: HashSet<String> = HashSet::new();
            let mut unknown: Vec<String> = Vec::new();
            for decision in resp.decisions {
                let pair_id = decision.pair_id.trim().to_string();
                let Some(&idx) = pair_targets.get(&pair_id) else {
                    unknown.push(pair_id);
                    continue;
                };
                if !answered.insert(pair_id) {
                    continue;
                }
                if is_same_role_decision(&decision.decision) && postings[idx].status != "applied" {
                    stats.llm_same_role += 1;
                    postings[idx].status = "applied".to_string();
                }
            }
            if !unknown.is_empty() {
                stats.warnings.push(format!(
                    "dedupe: LLM returned {} decision(s) for unknown pair_id(s): {}",
                    unknown.len(),
                    unknown.join(", ")
                ));
            }
            let missing = pairs.len() - answered.len();
            if missing > 0 {
                stats.warnings.push(format!(
                    "dedupe: LLM answered {}/{} ambiguous pair(s); {missing} left unresolved (postings stay `new`)",
                    answered.len(),
                    pairs.len()
                ));
            }
        }
        Err(err) => {
            stats.warnings.push(format!(
                "dedupe: LLM tie-breaker failed for {} ambiguous pair(s) via `{}` ({}): {err:#}; those postings stay `new`",
                pairs.len(),
                extract_cfg.harness,
                extract_cfg.model
            ));
        }
    }
}

// ---------------------------------------------------------------------------
// Applied match levels (v2)
// ---------------------------------------------------------------------------

/// The 1-4 scale of `UserSettings::applied_match_level`: how closely a posting matches an
/// application. Lower is closer.
pub const MATCH_EXACT: u8 = 1;
/// The same role posted again for another location, requisition, season or with minor wording.
pub const MATCH_SAME_ROLE: u8 = 2;
/// Any role in the same track and season at a company applied to.
pub const MATCH_SAME_TRACK: u8 = 3;
/// Any role at a company applied to.
pub const MATCH_COMPANY: u8 = 4;

/// Same-company role variants in `[DECISION_AMBIGUOUS_JACCARD, SAME_ROLE_JACCARD)` go to the
/// tie-breaker in [`dedupe_against_applications_v2`].
pub const DECISION_AMBIGUOUS_JACCARD: f64 = 0.40;
/// Decision-1's probability that a pair is one role must reach this to count as applied.
pub const DECISION_SAME_ROLE_MIN: f64 = 0.70;
/// Most distinct title pairs sent to Decision-1 in one pass; the rest go to the LLM fallback.
pub const MAX_DEDUPE_DECISIONS: usize = 200;

/// One application, for a posting's "Applied (N)" badge and its tooltip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppliedSummary {
    pub role: String,
    pub status: String,
    pub date_applied: String,
}

static PARENTHESIZED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\([^)]*\)|\[[^\]]*\]").unwrap());

/// [`company_match_key`] of the name, and of the name without parenthesized qualifiers when
/// that differs ("Spectrum (Charter)" is also "spectrum").
fn company_keys(name: &str) -> Vec<String> {
    let mut keys: Vec<String> = Vec::with_capacity(2);
    for key in [
        company_match_key(name),
        company_match_key(&PARENTHESIZED.replace_all(name, " ")),
    ] {
        if !key.is_empty() && !keys.contains(&key) {
            keys.push(key);
        }
    }
    keys
}

/// Applications by [`company_match_key`], newest first. A name with a parenthesized
/// qualifier is listed under both keys, so a posting at "Spectrum" finds
/// "Spectrum (Charter)". Look up a posting with `company_match_key(&posting.company)`.
pub fn applied_roles_by_company(apps: &[Application]) -> HashMap<String, Vec<AppliedSummary>> {
    let mut out: HashMap<String, Vec<AppliedSummary>> = HashMap::new();
    for a in apps {
        let summary = AppliedSummary {
            role: a.role.trim().to_string(),
            status: a.current_status.trim().to_string(),
            date_applied: a.date_applied.trim().to_string(),
        };
        for key in company_keys(&a.company) {
            let list = out.entry(key).or_default();
            if !list.contains(&summary) {
                list.push(summary.clone());
            }
        }
    }
    for list in out.values_mut() {
        list.sort_by(|a, b| {
            parse_date(&b.date_applied)
                .cmp(&parse_date(&a.date_applied))
                .then_with(|| a.role.cmp(&b.role))
        });
    }
    out
}

/// Words a title segment can be made of and still only name a place or work arrangement.
#[rustfmt::skip]
const LOCATION_WORDS: &[&str] = &[
    "remote", "hybrid", "onsite", "on", "site", "office", "in", "or", "and", "nationwide",
    "multiple", "locations", "location", "various", "anywhere", "united", "states", "usa", "us",
    "metro", "area", "greater",
];

/// Well-known US metros whose names show up in titles of multi-location postings.
#[rustfmt::skip]
const PLACE_WORDS: &[&str] = &[
    "new", "york", "nyc", "san", "francisco", "sf", "bay", "jose", "diego", "los", "angeles",
    "la", "seattle", "bellevue", "redmond", "austin", "dallas", "houston", "chicago", "boston",
    "atlanta", "denver", "pittsburgh", "philadelphia", "detroit", "columbus", "minneapolis",
    "phoenix", "miami", "raleigh", "durham", "portland", "nashville", "st", "saint", "louis",
    "stl", "kansas", "city", "kc", "washington", "dc", "arlington", "mountain", "view", "palo",
    "alto", "menlo", "park", "sunnyvale", "cupertino", "santa", "clara", "irvine", "salt",
    "lake", "toronto", "london",
];

#[rustfmt::skip]
const US_STATE_CODES: &[&str] = &[
    "al", "ak", "az", "ar", "ca", "co", "ct", "de", "fl", "ga", "hi", "id", "il", "in", "ia",
    "ks", "ky", "la", "me", "md", "ma", "mi", "mn", "ms", "mo", "mt", "ne", "nv", "nh", "nj",
    "nm", "ny", "nc", "nd", "oh", "ok", "or", "pa", "ri", "sc", "sd", "tn", "tx", "ut", "vt",
    "va", "wa", "wv", "wi", "wy",
];

/// Words that, with digits, make up a requisition tag ("Req #1234", "Job ID: 5678").
#[rustfmt::skip]
const REQ_WORDS: &[&str] = &["req", "requisition", "reqid", "job", "id", "no", "number"];

static TITLE_SEGMENT_SPLIT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s[-–—]\s|[–—|()\[\],:;/]").unwrap());

fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .replace(['\'', '’', '.'], "")
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect()
}

/// Tokens with three or more digits are requisition / job numbers.
fn is_req_number(token: &str) -> bool {
    token.chars().filter(char::is_ascii_digit).count() >= 3
}

/// Title tokens that identify the role, without location, requisition, season, year, intern
/// or company-name tags, so variants of one role posted several times agree:
/// `"Software Engineer Intern - Seattle, WA (R0012345)"` -> `{engineer, software}`.
/// `locations` are the row's own location fields, whose places are dropped from the title.
/// The company name is dropped as a leading copy or a segment of its own, never word by word.
fn role_variant_tokens(company: &str, title: &str, locations: &[&str]) -> BTreeSet<String> {
    let company_words: Vec<String> = normalize_company(company)
        .split_whitespace()
        .map(str::to_string)
        .collect();
    let mut places: HashSet<String> = PLACE_WORDS.iter().map(|w| w.to_string()).collect();
    for loc in locations.iter().flat_map(|l| l.split(';')) {
        places.extend(words(loc).into_iter().filter(|w| !is_req_number(w)));
    }
    // Dropped: segments that only name places, segments that are only a state code next to
    // one ("Boise" + "ID"; a lone "(ME)" may be a discipline), requisition tags, and the
    // company's own name.
    #[derive(PartialEq)]
    enum Segment {
        Keep,
        Drop,
        StateCode,
    }
    let segments: Vec<(&str, Segment)> = TITLE_SEGMENT_SPLIT
        .split(title)
        .filter_map(|segment| {
            let tokens = words(segment);
            if tokens.is_empty() {
                return None;
            }
            let all_place = tokens.iter().all(|t| {
                places.contains(t)
                    || LOCATION_WORDS.contains(&t.as_str())
                    || US_STATE_CODES.contains(&t.as_str())
            });
            let names_place = tokens.iter().any(|t| {
                (places.contains(t) || LOCATION_WORDS.contains(&t.as_str()))
                    && !US_STATE_CODES.contains(&t.as_str())
                    && !matches!(t.as_str(), "in" | "or" | "and" | "on")
            });
            let all_req = tokens
                .iter()
                .all(|t| is_req_number(t) || REQ_WORDS.contains(&t.as_str()))
                && tokens.iter().any(|t| is_req_number(t));
            let class = if (all_place && names_place) || all_req || tokens == company_words {
                Segment::Drop
            } else if all_place {
                Segment::StateCode
            } else {
                Segment::Keep
            };
            Some((segment, class))
        })
        .collect();
    let beside_place = |i: usize| {
        let is_place = |j: Option<usize>| {
            j.and_then(|j| segments.get(j))
                .is_some_and(|(_, c)| *c == Segment::Drop)
        };
        is_place(i.checked_sub(1)) || is_place(Some(i + 1))
    };
    let kept: Vec<&str> = segments
        .iter()
        .enumerate()
        .filter(|(i, (_, class))| match class {
            Segment::Keep => true,
            Segment::Drop => false,
            Segment::StateCode => !beside_place(*i),
        })
        .map(|(_, (segment, _))| *segment)
        .collect();
    let normalized = normalize_title(&kept.join(" "));
    let mut tokens: Vec<&str> = normalized
        .split_whitespace()
        .filter(|t| !is_req_number(t))
        .collect();
    if !company_words.is_empty()
        && tokens.len() > company_words.len()
        && tokens.iter().zip(&company_words).all(|(t, c)| t == c)
    {
        tokens.drain(..company_words.len());
    }
    if tokens.is_empty() {
        return normalize_title(title)
            .split_whitespace()
            .map(str::to_string)
            .collect();
    }
    tokens.into_iter().map(str::to_string).collect()
}

fn set_jaccard(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f64 {
    let union = a.union(b).count();
    if union == 0 {
        return 1.0;
    }
    a.intersection(b).count() as f64 / union as f64
}

static SEASON_YEAR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(summer|fall|autumn|spring|winter)?[\s'’-]*(?:20)?(2[4-9]|3[0-5])\b")
        .unwrap()
});

/// `(season, year)` terms named in the text; `season` is `None` for a bare year.
fn season_terms(text: &str) -> BTreeSet<(Option<String>, u16)> {
    SEASON_YEAR
        .captures_iter(text)
        .filter_map(|c| {
            let year: u16 = c.get(2)?.as_str().parse().ok()?;
            let season = c
                .get(1)
                .map(|m| match m.as_str().to_ascii_lowercase().as_str() {
                    "autumn" => "fall".to_string(),
                    other => other.to_string(),
                });
            // A bare two-digit number ("Engineer II 25") is not a year.
            let whole = c.get(0)?.as_str();
            (season.is_some() || whole.trim_start_matches([' ', '\'', '’', '-']).len() == 4)
                .then_some((season, 2000 + year))
        })
        .collect()
}

/// Seasons of an application: from its role, else the recruiting cycle its date falls in
/// (applied July 2026 to June 2027 -> 2027).
fn application_seasons(app: &Application) -> BTreeSet<(Option<String>, u16)> {
    let named = season_terms(&app.role);
    if !named.is_empty() {
        return named;
    }
    parse_date(&app.date_applied)
        .and_then(|d| {
            let year = d.year() + i32::from(d.month() >= 7);
            u16::try_from(year).ok()
        })
        .map(|year| BTreeSet::from([(None, year)]))
        .unwrap_or_default()
}

fn posting_seasons(p: &Posting) -> BTreeSet<(Option<String>, u16)> {
    let listed = season_terms(&p.seasons);
    if listed.is_empty() {
        season_terms(&p.title)
    } else {
        listed
    }
}

/// Unknown seasons are compatible with anything; otherwise a year must agree, and the season
/// too when both name one.
fn seasons_compatible(
    a: &BTreeSet<(Option<String>, u16)>,
    b: &BTreeSet<(Option<String>, u16)>,
) -> bool {
    a.is_empty()
        || b.is_empty()
        || a.iter().any(|(sa, ya)| {
            b.iter()
                .any(|(sb, yb)| ya == yb && (sa.is_none() || sb.is_none() || sa == sb))
        })
}

fn posting_track(p: &Posting) -> RoleTrack {
    RoleTrack::from_key(&p.role_track).unwrap_or_else(|| infer_role_track(&p.title))
}

struct AppliedRole<'a> {
    app: &'a Application,
    variant: BTreeSet<String>,
    track: RoleTrack,
    seasons: BTreeSet<(Option<String>, u16)>,
}

/// How one posting matches the applications.
struct PostingMatch {
    level: Option<u8>,
    /// Applications at the company whose role is close to this posting's but not the same.
    ambiguous: Vec<usize>,
}

struct AppliedIndex<'a> {
    exact: MatchIndex,
    roles: Vec<AppliedRole<'a>>,
    by_company: HashMap<String, Vec<usize>>,
}

impl<'a> AppliedIndex<'a> {
    fn new(apps: &'a [Application]) -> Self {
        let mut roles = Vec::new();
        let mut by_company: HashMap<String, Vec<usize>> = HashMap::new();
        for app in apps {
            let keys = company_keys(&app.company);
            if keys.is_empty() {
                continue;
            }
            let idx = roles.len();
            roles.push(AppliedRole {
                app,
                variant: role_variant_tokens(&app.company, &app.role, &[app.location.as_str()]),
                track: infer_role_track(&app.role),
                seasons: application_seasons(app),
            });
            for key in keys {
                by_company.entry(key).or_default().push(idx);
            }
        }
        Self {
            exact: MatchIndex::from_applications(apps),
            roles,
            by_company,
        }
    }

    /// The closest level at or below `max_level`, plus the near misses for a tie-breaker
    /// (only when `max_level` allows same-role matches).
    fn match_posting(&self, p: &Posting, max_level: u8) -> PostingMatch {
        let none = PostingMatch {
            level: None,
            ambiguous: Vec::new(),
        };
        if self
            .exact
            .matches_posting(&MatchKey::new(&p.company, &p.title, &p.url, ""))
        {
            return PostingMatch {
                level: Some(MATCH_EXACT),
                ambiguous: Vec::new(),
            };
        }
        if max_level < MATCH_SAME_ROLE {
            return none;
        }
        let mut candidates: Vec<usize> = company_keys(&p.company)
            .iter()
            .filter_map(|k| self.by_company.get(k))
            .flatten()
            .copied()
            .collect();
        candidates.sort_unstable();
        candidates.dedup();
        if candidates.is_empty() {
            return none;
        }
        let variant = role_variant_tokens(&p.company, &p.title, &[p.locations.as_str()]);
        let track = posting_track(p);
        let seasons = posting_seasons(p);
        let mut level = MATCH_COMPANY;
        let mut ambiguous = Vec::new();
        for idx in candidates {
            let role = &self.roles[idx];
            let similarity = set_jaccard(&variant, &role.variant);
            if similarity >= SAME_ROLE_JACCARD {
                return PostingMatch {
                    level: Some(MATCH_SAME_ROLE),
                    ambiguous: Vec::new(),
                };
            }
            if similarity >= DECISION_AMBIGUOUS_JACCARD {
                ambiguous.push(idx);
            }
            if role.track == track && seasons_compatible(&seasons, &role.seasons) {
                level = MATCH_SAME_TRACK;
            }
        }
        PostingMatch {
            level: (level <= max_level).then_some(level),
            ambiguous,
        }
    }
}

/// The closest deterministic match level (1-4, see [`MATCH_EXACT`]...[`MATCH_COMPANY`]) of
/// each posting against the applications, in posting order; `None` for no match. No
/// tie-breaker runs, so it is cheap enough to badge or hide postings on every request.
pub fn applied_match_levels(postings: &[Posting], apps: &[Application]) -> Vec<Option<u8>> {
    let index = AppliedIndex::new(apps);
    postings
        .iter()
        .map(|p| index.match_posting(p, MATCH_COMPANY).level)
        .collect()
}

fn same_role_question() -> BTreeMap<String, DecisionQuestion> {
    BTreeMap::from([(
        "same_role".to_string(),
        DecisionQuestion::noul(
            "A candidate already applied to one internship at this company. Is the open posting \
             the same role? The same role posted again for another location, with another \
             requisition number, for another season or year, or with minor wording changes \
             counts as the same role. A different team, specialty or discipline is a different \
             role.",
            "The open posting is the same role as the one applied to (a location, requisition, \
             season or wording variant).",
            "The open posting is a different role at the same company.",
        ),
    )])
}

fn same_role_state(app: &Application, p: &Posting) -> String {
    let mut s = format!("Company: {}\n", p.company.trim());
    s.push_str(&format!("Role already applied to: {}\n", app.role.trim()));
    let app_location = app.location.trim();
    if !app_location.is_empty() && !app_location.eq_ignore_ascii_case("n/a") {
        s.push_str(&format!("Its location: {app_location}\n"));
    }
    if !app.date_applied.trim().is_empty() {
        s.push_str(&format!("Applied on: {}\n", app.date_applied.trim()));
    }
    s.push_str(&format!("Open posting: {}\n", p.title.trim()));
    if !p.locations.trim().is_empty() {
        s.push_str(&format!("Its locations: {}\n", p.locations.trim()));
    }
    let seasons = p.seasons.trim();
    if !seasons.is_empty() && !seasons.eq_ignore_ascii_case("unspecified") {
        s.push_str(&format!("Its seasons: {seasons}\n"));
    }
    s
}

/// One Decision-1 question, shared by every (posting, application) pair with the same
/// company and role variants.
struct PairQuestion {
    state: String,
    pairs: Vec<(usize, usize)>,
}

fn mark_applied(p: &mut Posting) -> bool {
    if p.status == "applied" {
        return false;
    }
    p.status = "applied".to_string();
    true
}

/// [`dedupe_against_applications`] on the 1-4 `applied_match_level` scale:
///
/// 1. exact canonical job URL, Simplify click ID or requisition ID, or the exact normalized
///    title at the same company;
/// 2. (default) also the same role posted again for another location, requisition, season or
///    with minor wording changes; same-company titles that are close but not equal
///    ([`DECISION_AMBIGUOUS_JACCARD`]..[`SAME_ROLE_JACCARD`]) go to Decision-1 (one noul
///    question per distinct pair; [`DECISION_SAME_ROLE_MIN`] or more is the same role) when
///    `use_decision_dedupe` is on, and to the batched LLM tie-breaker otherwise or for pairs
///    Decision-1 could not answer (rate limited, unavailable);
/// 3. also any role in the same track and season at an applied company;
/// 4. also any role at an applied company.
///
/// Levels 1-2 set `status = "applied"` (the user applied to that role). Levels 3-4 are listed in
/// [`DedupeStats::broad_match_ids`] and leave `status` alone. No posting is removed or merged.
/// Sticky postings (`applied`, `skipped`) are not touched. Failures become warnings.
#[allow(clippy::too_many_arguments)]
pub async fn dedupe_against_applications_v2(
    postings: &mut [Posting],
    apps: &[Application],
    decision_client: Option<&DecisionClient>,
    model_override: Option<&str>,
    runner: Option<&dyn LlmRunner>,
    extract_cfg: &AiStageConfig,
    applied_match_level: u8,
    use_decision_dedupe: bool,
) -> DedupeStats {
    let max_level = applied_match_level.clamp(MATCH_EXACT, MATCH_COMPANY);
    let index = AppliedIndex::new(apps);
    let mut stats = DedupeStats::default();
    let mut levels: Vec<Option<u8>> = vec![None; postings.len()];
    let mut ambiguous: Vec<(usize, usize)> = Vec::new();

    for (idx, p) in postings.iter_mut().enumerate() {
        if is_sticky_posting_status(&p.status) {
            continue;
        }
        let m = index.match_posting(p, max_level);
        if m.level.is_some_and(|l| l <= MATCH_SAME_ROLE) {
            mark_applied(p);
            stats.exact_matches += 1;
            continue;
        }
        levels[idx] = m.level;
        ambiguous.extend(m.ambiguous.into_iter().map(|role| (idx, role)));
    }

    let mut unresolved = ambiguous;
    let mut decided_by_decisions = false;
    if let (true, Some(client), false) =
        (use_decision_dedupe, decision_client, unresolved.is_empty())
    {
        decided_by_decisions = true;
        let mut grouped: BTreeMap<(String, String, String), PairQuestion> = BTreeMap::new();
        for &(pi, ri) in &unresolved {
            let p = &postings[pi];
            let role = &index.roles[ri];
            let variant = role_variant_tokens(&p.company, &p.title, &[p.locations.as_str()]);
            let key = (
                company_keys(&p.company).join("|"),
                variant.into_iter().collect::<Vec<_>>().join(" "),
                role.variant.iter().cloned().collect::<Vec<_>>().join(" "),
            );
            grouped
                .entry(key)
                .or_insert_with(|| PairQuestion {
                    state: same_role_state(role.app, p),
                    pairs: Vec::new(),
                })
                .pairs
                .push((pi, ri));
        }
        let mut questions: Vec<PairQuestion> = grouped.into_values().collect();
        let overflow = questions.split_off(questions.len().min(MAX_DEDUPE_DECISIONS));
        let model = model_override.map(str::trim).filter(|m| !m.is_empty());
        let batch = run_decision_batch(questions, |q| async move {
            match client.decide(model, &q.state, same_role_question()).await {
                Ok(resp) => match resp.noul("same_role") {
                    Some(answer) => {
                        let probability = answer.noul;
                        (q, Some(probability), None)
                    }
                    None => (
                        q,
                        None,
                        Some(DecisionError::InvalidResponse("no same_role answer".into())),
                    ),
                },
                Err(err) => (q, None, Some(err)),
            }
        })
        .await;
        let fallback = if runner.is_some() {
            "they go to the LLM tie-breaker"
        } else {
            "those postings stay `new`"
        };
        if let Some(w) = batch.warning("dedupe", "ambiguous title pair", fallback) {
            stats.warnings.push(w);
        }
        if !overflow.is_empty() {
            stats.warnings.push(format!(
                "dedupe: {} ambiguous title pair(s) over the {MAX_DEDUPE_DECISIONS}-question Decision-1 limit; {fallback}",
                overflow.len()
            ));
        }
        for (q, probability) in &batch.done {
            stats.decision_pairs_checked += 1;
            if *probability >= DECISION_SAME_ROLE_MIN {
                for &(pi, _) in &q.pairs {
                    if mark_applied(&mut postings[pi]) {
                        stats.decision_same_role += 1;
                    }
                }
            }
        }
        unresolved = batch
            .failed
            .into_iter()
            .map(|(q, _)| q)
            .chain(batch.skipped)
            .chain(overflow)
            .flat_map(|q| q.pairs)
            .collect();
    }

    unresolved.retain(|&(pi, _)| postings[pi].status != "applied");
    unresolved.sort_unstable();
    unresolved.dedup();
    // With Decision-1 tried and no LLM, the warnings above already explain what is left.
    if !unresolved.is_empty() && (runner.is_some() || !decided_by_decisions) {
        let mut pairs: Vec<DedupePairInput> = Vec::new();
        let mut pair_targets: HashMap<String, usize> = HashMap::new();
        let mut seen: HashSet<(usize, &str)> = HashSet::new();
        for &(pi, ri) in &unresolved {
            let role = index.roles[ri].app.role.trim();
            if !seen.insert((pi, role)) {
                continue;
            }
            let pair_id = format!("pair-{}", pairs.len() + 1);
            pair_targets.insert(pair_id.clone(), pi);
            pairs.push(DedupePairInput {
                pair_id,
                company: postings[pi].company.clone(),
                applied_role: role.to_string(),
                candidate_title: postings[pi].title.clone(),
            });
        }
        run_llm_tie_breaker(
            postings,
            &pairs,
            &pair_targets,
            runner,
            extract_cfg,
            &mut stats,
        )
        .await;
    }

    stats.broad_match_ids = postings
        .iter()
        .zip(&levels)
        .filter(|(p, level)| p.status != "applied" && level.is_some_and(|l| l >= MATCH_SAME_TRACK))
        .map(|(p, _)| p.id.clone())
        .collect();
    stats
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::normalize::compute_posting_id;
    use anyhow::{anyhow, Result};
    use async_trait::async_trait;
    use std::sync::Mutex;

    fn cfg() -> AiStageConfig {
        AiStageConfig {
            harness: "mock".into(),
            model: "mock-model".into(),
            effort: "medium".into(),
        }
    }

    fn posting(company: &str, title: &str, location: &str, url: &str, source: &str) -> Posting {
        Posting {
            id: compute_posting_id(company, title, location, url),
            company: company.into(),
            title: title.into(),
            locations: location.into(),
            url: url.into(),
            sources: source.into(),
            ..Default::default()
        }
    }

    fn app(company: &str, role: &str, url: &str) -> Application {
        Application {
            company: company.into(),
            role: role.into(),
            job_url: url.into(),
            current_status: "Applied".into(),
            ..Default::default()
        }
    }

    /// Mock tool-free runner returning a canned response and recording the request.
    struct MockRunner {
        response: Result<String, String>,
        calls: Mutex<Vec<LlmRequest>>,
    }

    impl MockRunner {
        fn ok(json: &str) -> Self {
            Self {
                response: Ok(json.to_string()),
                calls: Mutex::new(Vec::new()),
            }
        }
        fn err(msg: &str) -> Self {
            Self {
                response: Err(msg.to_string()),
                calls: Mutex::new(Vec::new()),
            }
        }
        fn call_count(&self) -> usize {
            self.calls.lock().unwrap().len()
        }
    }

    #[async_trait]
    impl LlmRunner for MockRunner {
        async fn run(&self, req: &LlmRequest, _cfg: &AiStageConfig) -> Result<String> {
            self.calls.lock().unwrap().push(req.clone());
            self.response.clone().map_err(|e| anyhow!(e))
        }
    }

    #[test]
    fn jaccard_similarity() {
        assert_eq!(
            title_jaccard("SWE Intern", "Software Engineer Intern, Summer 2027"),
            1.0
        );
        assert_eq!(
            title_jaccard("Software Engineer Intern", "Data Engineer Intern"),
            1.0 / 3.0
        );
        let fuzzy = title_jaccard(
            "Software Engineer Intern - Backend",
            "Software Engineer Intern - Frontend",
        );
        assert!((fuzzy - 0.5).abs() < 1e-9);
        assert_eq!(title_jaccard("Product Designer", "Software Engineer"), 0.0);
        assert_eq!(title_jaccard("Intern", "Intern"), 1.0);
    }

    #[test]
    fn cross_source_merges_same_job() {
        let simplify = Posting {
            posted: "2026-11-01".into(),
            updated: "2026-11-03".into(),
            first_seen: "2026-11-05".into(),
            role_tier: 1,
            location_rank: 2,
            ats: "greenhouse".into(),
            seasons: "Summer 2027".into(),
            ..posting(
                "Acme",
                "Software Engineer Intern",
                "San Francisco, CA",
                "https://boards.greenhouse.io/acme/jobs/1",
                "simplify",
            )
        };
        let applyguy = Posting {
            posted: "2026-11-02".into(),
            first_seen: "2026-11-02".into(),
            role_tier: 1,
            location_rank: 6,
            seasons: "unspecified".into(),
            notes: "via applyguy".into(),
            ..posting(
                "Acme, Inc.",
                "SWE Intern - Summer 2027",
                "San Francisco, California; Austin, TX",
                "https://applyguy.ai/r/xyz",
                "applyguy",
            )
        };
        // Same ATS job via a different URL shape from the ATS API source.
        let ats_api = Posting {
            remote: false,
            ..posting(
                "Acme",
                "Software Engineer Intern",
                "SF",
                "https://job-boards.greenhouse.io/acme/jobs/1?gh_src=x",
                "ats:acme",
            )
        };
        let unrelated = posting(
            "Acme",
            "Data Engineer Intern",
            "San Francisco, CA",
            "https://boards.greenhouse.io/acme/jobs/2",
            "simplify",
        );

        let out = dedupe_cross_source(vec![applyguy, simplify.clone(), ats_api, unrelated.clone()]);
        assert_eq!(out.len(), 2, "{out:#?}");
        let merged = &out[0];
        assert_eq!(merged.id, simplify.id, "direct ATS posting's id wins");
        assert_eq!(merged.url, "https://boards.greenhouse.io/acme/jobs/1");
        assert_eq!(merged.sources, "applyguy; simplify; ats:acme");
        assert_eq!(merged.posted, "2026-11-02");
        assert_eq!(merged.updated, "2026-11-03");
        assert_eq!(merged.first_seen, "2026-11-02");
        assert_eq!(merged.ats, "greenhouse");
        assert_eq!(merged.location_rank, 2);
        assert_eq!(merged.seasons, "Summer 2027");
        assert_eq!(merged.notes, "via applyguy");
        assert!(merged.locations.contains("Austin, TX"));
        assert_eq!(out[1].id, unrelated.id);
    }

    #[test]
    fn jobright_links_are_unique_but_yield_to_the_employer_url() {
        let jobright = |id: &str| {
            posting(
                "Acme",
                "Software Engineer Intern (Summer 2027)",
                "Austin, TX, United States",
                &format!("https://jobright.ai/jobs/info/{id}?utm_campaign=1079&utm_source=git"),
                "jobright",
            )
        };
        // Enough IDs that an ID tie-break could not pick the employer row every time.
        for n in 0..16 {
            let employer = posting(
                "Acme",
                "Software Engineer Intern",
                "Austin, TX",
                &format!("https://careers.acme.com/roles/{n}"),
                "simplify",
            );
            let out = dedupe_cross_source(vec![jobright("a1"), employer.clone()]);
            assert_eq!(out.len(), 1);
            assert_eq!(out[0].id, employer.id);
            assert_eq!(out[0].url, employer.url);
            assert_eq!(out[0].sources, "jobright; simplify");
        }
        // Two Jobright listings with the same title and city stay separate.
        assert_eq!(dedupe_cross_source(vec![jobright("a1"), jobright("a2")]).len(), 2);
    }

    #[test]
    fn same_source_distinct_reqs_are_not_merged() {
        let a = posting(
            "Acme",
            "Software Engineer Intern",
            "San Francisco, CA",
            "https://boards.greenhouse.io/acme/jobs/10",
            "simplify",
        );
        let b = posting(
            "Acme",
            "Software Engineer Intern",
            "San Francisco, CA",
            "https://boards.greenhouse.io/acme/jobs/11",
            "simplify",
        );
        let c = posting(
            "Acme",
            "Software Engineer Intern",
            "New York, NY",
            "https://example.com/",
            "simplify",
        );
        let out = dedupe_cross_source(vec![a, b, c]);
        assert_eq!(out.len(), 3);
    }

    #[test]
    fn duplicate_ids_merge_and_keep_sticky_status() {
        let mut a = posting("Acme", "SWE Intern", "NYC", "", "simplify");
        a.status = "new".into();
        let mut b = a.clone();
        b.status = "applied".into();
        b.sources = "vanshb03".into();
        let out = dedupe_cross_source(vec![a, b]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].status, "applied");
        assert_eq!(out[0].sources, "simplify; vanshb03");
    }

    #[tokio::test]
    async fn applications_exact_url_and_alias_matches() {
        let mut postings = vec![
            posting(
                "Acme",
                "Software Engineer Intern",
                "SF",
                "https://job-boards.greenhouse.io/acme/jobs/1?utm_source=x",
                "simplify",
            ),
            posting(
                "Beta Inc",
                "SWE Intern (Summer 2027)",
                "NYC",
                "https://jobs.lever.co/beta/abc",
                "simplify",
            ),
            posting(
                "Gamma",
                "Data Engineer Intern",
                "Chicago",
                "https://jobs.ashbyhq.com/gamma/1",
                "simplify",
            ),
            posting(
                "Delta",
                "Software Engineer Intern",
                "Remote",
                "https://jobs.ashbyhq.com/delta/9",
                "simplify",
            ),
        ];
        let apps = vec![
            // URL match even though the company spelling differs.
            app(
                "ACME Corp (Platform)",
                "Some other title",
                "https://boards.greenhouse.io/acme/jobs/1",
            ),
            // Alias normalization: SWE <-> Software Engineering.
            app(
                "Beta",
                "Software Engineering Intern, Summer 2027",
                "https://simplify.jobs/jobs/click/123",
            ),
            // Same company, different role -> kept.
            app("Gamma", "Software Engineer Intern", "N/A"),
            // Placeholder URL never matches anything.
            app("Unrelated", "Designer", "https://example.com/"),
        ];
        let runner = MockRunner::ok(r#"{"decisions": []}"#);
        let stats = dedupe_against_applications(&mut postings, &apps, Some(&runner), &cfg()).await;
        assert_eq!(postings[0].status, "applied");
        assert_eq!(postings[1].status, "applied");
        assert_eq!(postings[2].status, "new");
        assert_eq!(postings[3].status, "new");
        assert_eq!(stats.exact_matches, 2);
        assert_eq!(runner.call_count(), 0, "no ambiguous pairs -> no LLM call");
        assert!(stats.warnings.is_empty());
    }

    #[tokio::test]
    async fn fuzzy_pairs_use_single_batched_llm_call() {
        let mut postings = vec![
            posting(
                "Acme",
                "Software Engineer Intern, Backend",
                "SF",
                "",
                "simplify",
            ),
            posting(
                "Acme",
                "Software Engineer Intern, Frontend",
                "SF",
                "",
                "simplify",
            ),
            posting("Acme", "Product Designer Intern", "SF", "", "simplify"),
        ];
        let apps = vec![app(
            "Acme",
            "Software Engineer Intern - Backend Platform",
            "",
        )];
        let runner = MockRunner::ok(
            r#"{"decisions": [
                {"pair_id": "pair-1", "decision": "same_role", "reason": "backend == backend platform"},
                {"pair_id": "pair-2", "decision": "different_role", "reason": "frontend"}
            ]}"#,
        );
        let stats = dedupe_against_applications(&mut postings, &apps, Some(&runner), &cfg()).await;
        assert_eq!(runner.call_count(), 1);
        assert_eq!(runner.calls.lock().unwrap()[0].task_kind, TaskKind::Extract);
        assert_eq!(stats.llm_pairs_checked, 2);
        assert_eq!(stats.llm_same_role, 1);
        assert_eq!(stats.exact_matches, 0);
        assert_eq!(postings[0].status, "applied");
        assert_eq!(postings[1].status, "new");
        assert_eq!(
            postings[2].status, "new",
            "dissimilar same-company role never sent to LLM"
        );
        assert!(stats.warnings.is_empty(), "{:?}", stats.warnings);
    }

    #[tokio::test]
    async fn llm_failure_is_a_warning_not_a_crash() {
        let mut postings = vec![posting(
            "Acme",
            "Software Engineer Intern, Backend",
            "SF",
            "",
            "simplify",
        )];
        let apps = vec![app(
            "Acme",
            "Software Engineer Intern - Backend Platform",
            "",
        )];

        let failing = MockRunner::err("claude exited with status 1");
        let stats = dedupe_against_applications(&mut postings, &apps, Some(&failing), &cfg()).await;
        assert_eq!(postings[0].status, "new");
        assert_eq!(stats.llm_same_role, 0);
        assert_eq!(stats.warnings.len(), 1);
        assert!(stats.warnings[0].contains("claude exited with status 1"));

        let garbage = MockRunner::ok("not json at all");
        let stats = dedupe_against_applications(&mut postings, &apps, Some(&garbage), &cfg()).await;
        assert_eq!(postings[0].status, "new");
        assert_eq!(stats.warnings.len(), 1);

        let partial =
            MockRunner::ok(r#"{"decisions": [{"pair_id": "pair-99", "decision": "same_role"}]}"#);
        let stats = dedupe_against_applications(&mut postings, &apps, Some(&partial), &cfg()).await;
        assert_eq!(postings[0].status, "new");
        assert_eq!(stats.warnings.len(), 2, "{:?}", stats.warnings);

        let stats = dedupe_against_applications(&mut postings, &apps, None, &cfg()).await;
        assert_eq!(postings[0].status, "new");
        assert_eq!(stats.warnings.len(), 1);
    }

    #[tokio::test]
    async fn already_applied_postings_are_skipped() {
        let mut p = posting(
            "Acme",
            "Software Engineer Intern, Backend",
            "SF",
            "",
            "simplify",
        );
        p.status = "applied".into();
        let mut postings = vec![p];
        let apps = vec![app(
            "Acme",
            "Software Engineer Intern - Backend Platform",
            "",
        )];
        let runner = MockRunner::ok(r#"{"decisions": []}"#);
        let stats = dedupe_against_applications(&mut postings, &apps, Some(&runner), &cfg()).await;
        assert_eq!(runner.call_count(), 0);
        assert_eq!(stats.exact_matches, 0);
    }

    fn applied_at(company: &str, role: &str, location: &str, date: &str, url: &str) -> Application {
        Application {
            company: company.into(),
            role: role.into(),
            location: location.into(),
            date_applied: date.into(),
            job_url: url.into(),
            current_status: "Applied".into(),
            ..Default::default()
        }
    }

    fn statuses(postings: &[Posting]) -> Vec<&str> {
        postings.iter().map(|p| p.status.as_str()).collect()
    }

    #[test]
    fn role_variants_drop_location_requisition_and_season_tags() {
        let v = |company: &str, title: &str, location: &str| {
            role_variant_tokens(company, title, &[location])
                .into_iter()
                .collect::<Vec<_>>()
                .join(" ")
        };
        for (title, location) in [
            ("Software Engineer Intern - Seattle, WA", "Seattle, WA"),
            ("Software Engineer Intern (New York, NY)", ""),
            ("Software Engineer Intern - Boise, ID", "Boise, ID"),
            ("Software Engineer Intern – Multiple Locations", ""),
            ("Software Engineer Intern [R0012345]", ""),
            ("Software Engineer Intern, Req #4821", ""),
            ("Software Engineer Intern JR104233", ""),
            ("Summer 2027 Software Engineer Intern - Remote", ""),
            ("SWE Intern (Summer '27) | Hybrid", ""),
            ("Acme Software Engineer Intern", ""),
            ("Software Engineer Intern - Acme", ""),
        ] {
            assert_eq!(v("Acme", title, location), "engineer software", "{title}");
        }
        // Specialties and disciplines stay.
        assert_eq!(
            v("Acme", "Software Engineer Intern - Machine Learning", ""),
            "engineer learning machine software"
        );
        assert_eq!(v("Acme", "Engineering Intern (ME)", ""), "engineer me");
        assert_eq!(
            v("Acme", "Cloud Engineer Intern", "St. Cloud, MN"),
            "cloud engineer"
        );
        assert_eq!(v("Acme", "Intern", ""), "intern");
    }

    #[test]
    fn seasons_compare_by_year_and_named_season() {
        let terms = |s: &str| season_terms(s);
        assert_eq!(
            terms("Summer 2027; Fall '27"),
            BTreeSet::from([(Some("summer".into()), 2027), (Some("fall".into()), 2027)])
        );
        assert_eq!(terms("Software Engineer II 25"), BTreeSet::new());
        assert_eq!(terms("2027 Intern"), BTreeSet::from([(None, 2027)]));
        let app =
            |role: &str, date: &str| application_seasons(&applied_at("A", role, "", date, ""));
        assert_eq!(
            app("SWE Intern", "2026-09-15"),
            BTreeSet::from([(None, 2027)])
        );
        assert_eq!(
            app("SWE Intern", "2026-03-01"),
            BTreeSet::from([(None, 2026)])
        );
        assert_eq!(app("SWE Intern", ""), BTreeSet::new());
        assert!(seasons_compatible(
            &terms("Summer 2027"),
            &app("SWE Intern", "2026-10-01")
        ));
        assert!(seasons_compatible(&terms("Summer 2027"), &BTreeSet::new()));
        assert!(!seasons_compatible(
            &terms("Summer 2027"),
            &terms("Summer 2026")
        ));
        assert!(!seasons_compatible(
            &terms("Summer 2027"),
            &terms("Fall 2027")
        ));
    }

    fn level_fixture() -> (Vec<Application>, Vec<Posting>) {
        let apps = vec![
            applied_at(
                "Acme",
                "Software Engineer Intern - Austin, TX",
                "Austin, TX",
                "2026-10-01",
                "https://boards.greenhouse.io/acme/jobs/1",
            ),
            applied_at(
                "Beta (Platform)",
                "Software Engineer Intern (Summer 2026)",
                "",
                "2025-10-01",
                "",
            ),
        ];
        let p = |company: &str, title: &str, location: &str, url: &str| Posting {
            seasons: "Summer 2027".into(),
            ..posting(company, title, location, url, "simplify")
        };
        let postings = vec![
            p(
                "Acme",
                "Different Title",
                "Austin, TX",
                "https://boards.greenhouse.io/acme/jobs/1",
            ),
            p(
                "Acme",
                "Software Engineer Intern - Austin, TX",
                "Austin, TX",
                "",
            ),
            p(
                "Acme",
                "Software Engineer Intern - Seattle, WA",
                "Seattle, WA",
                "",
            ),
            p(
                "Acme",
                "Software Engineer Intern (R0012345)",
                "Austin, TX",
                "",
            ),
            p("Acme", "Backend Engineer Intern", "Austin, TX", ""),
            p("Acme", "Security Engineer Intern", "Austin, TX", ""),
            p("Beta", "Platform Engineer Intern", "Remote", ""),
            p("Gamma", "Software Engineer Intern", "Austin, TX", ""),
            p(
                "Acme",
                "Software Engineer Intern - Backend",
                "Austin, TX",
                "",
            ),
        ];
        (apps, postings)
    }

    #[test]
    fn match_levels_cover_exact_variants_tracks_and_companies() {
        let (apps, postings) = level_fixture();
        assert_eq!(
            applied_match_levels(&postings, &apps),
            [
                Some(MATCH_EXACT),      // same job URL
                Some(MATCH_EXACT),      // same normalized title
                Some(MATCH_SAME_ROLE),  // another location
                Some(MATCH_SAME_ROLE),  // requisition tag
                Some(MATCH_SAME_TRACK), // another SWE role, same 2027 cycle
                Some(MATCH_COMPANY),    // a security role
                Some(MATCH_COMPANY),    // the Beta application was for 2026
                None,
                Some(MATCH_SAME_TRACK), // close title: same track until a tie-breaker says more
            ]
        );
    }

    #[tokio::test]
    async fn v2_marks_same_roles_and_only_reports_broad_matches() {
        let (apps, fresh) = level_fixture();
        let run = |level: u8| {
            let apps = apps.clone();
            let mut postings = fresh.clone();
            async move {
                let stats = dedupe_against_applications_v2(
                    &mut postings,
                    &apps,
                    None,
                    None,
                    None,
                    &cfg(),
                    level,
                    true,
                )
                .await;
                (postings, stats)
            }
        };

        let (postings, stats) = run(1).await;
        assert_eq!(
            statuses(&postings),
            ["applied", "applied", "new", "new", "new", "new", "new", "new", "new"]
        );
        assert_eq!(stats.exact_matches, 2);
        assert!(stats.broad_match_ids.is_empty());
        assert!(
            stats.warnings.is_empty(),
            "level 1 never looks for near misses"
        );

        let (postings, stats) = run(2).await;
        assert_eq!(
            statuses(&postings),
            ["applied", "applied", "applied", "applied", "new", "new", "new", "new", "new"]
        );
        assert_eq!(stats.exact_matches, 4);
        assert!(stats.broad_match_ids.is_empty());
        assert_eq!(stats.warnings.len(), 1, "{:?}", stats.warnings);
        assert!(stats.warnings[0].contains("LLM tie-breaker disabled"));

        let (postings, stats) = run(4).await;
        assert_eq!(postings.len(), fresh.len(), "nothing is removed");
        assert_eq!(
            statuses(&postings),
            ["applied", "applied", "applied", "applied", "new", "new", "new", "new", "new"]
        );
        let ids = |idx: &[usize]| idx.iter().map(|&i| fresh[i].id.clone()).collect::<Vec<_>>();
        assert_eq!(stats.broad_match_ids, ids(&[4, 5, 6, 8]));

        let (_, stats) = run(3).await;
        assert_eq!(stats.broad_match_ids, ids(&[4, 8]));

        // Sticky rows are left alone and never reported.
        let mut postings = fresh.clone();
        postings[0].status = "skipped".into();
        postings[4].status = "skipped".into();
        let stats =
            dedupe_against_applications_v2(&mut postings, &apps, None, None, None, &cfg(), 4, true)
                .await;
        assert_eq!(postings[0].status, "skipped");
        assert_eq!(stats.broad_match_ids, ids(&[5, 6, 8]));
    }

    fn tie_break_fixture() -> (Vec<Application>, Vec<Posting>) {
        let apps = vec![app(
            "Acme",
            "Software Engineer Intern - Backend Platform",
            "",
        )];
        let postings = vec![
            posting(
                "Acme",
                "Software Engineer Intern, Backend",
                "SF",
                "",
                "simplify",
            ),
            posting(
                "Acme",
                "Software Engineer Intern, Backend",
                "NYC",
                "",
                "simplify",
            ),
            posting(
                "Acme",
                "Software Engineer Intern, Frontend Platform",
                "SF",
                "",
                "simplify",
            ),
            posting("Acme", "Product Designer Intern", "SF", "", "simplify"),
        ];
        (apps, postings)
    }

    #[tokio::test]
    async fn v2_asks_decision_one_once_per_distinct_pair() {
        use crate::pipeline::test_support::{nouls, serve};
        let mock = serve(|body| {
            let state = body["state"].as_str().unwrap_or_default();
            let same = state.contains("Open posting: Software Engineer Intern, Backend\n");
            (200, nouls(&[("same_role", if same { 0.91 } else { 0.2 })]))
        })
        .await;
        let (apps, mut postings) = tie_break_fixture();
        let runner = MockRunner::ok(r#"{"decisions": []}"#);
        let stats = dedupe_against_applications_v2(
            &mut postings,
            &apps,
            Some(&mock.client),
            Some("google/gemini-decision-2"),
            Some(&runner),
            &cfg(),
            2,
            true,
        )
        .await;
        assert_eq!(statuses(&postings), ["applied", "applied", "new", "new"]);
        assert_eq!(stats.decision_pairs_checked, 2);
        assert_eq!(stats.decision_same_role, 2);
        assert_eq!(runner.call_count(), 0, "answered pairs never reach the LLM");
        assert!(stats.warnings.is_empty(), "{:?}", stats.warnings);

        let requests = mock.requests();
        assert_eq!(
            requests.len(),
            2,
            "the two Backend postings share one question"
        );
        for r in &requests {
            assert_eq!(r["model"], "google/gemini-decision-2");
            assert_eq!(r["questions"]["same_role"]["type"], "noul");
            let state = r["state"].as_str().unwrap();
            assert!(state
                .contains("Role already applied to: Software Engineer Intern - Backend Platform"));
            assert!(state.contains("Company: Acme"));
        }
    }

    #[tokio::test]
    async fn v2_falls_back_when_decision_one_cannot_answer() {
        use crate::pipeline::test_support::{nouls, rate_limited, serve, unavailable_client};
        let llm = || {
            MockRunner::ok(
                r#"{"decisions": [
                    {"pair_id": "pair-1", "decision": "same_role"},
                    {"pair_id": "pair-2", "decision": "same_role"},
                    {"pair_id": "pair-3", "decision": "different_role"}
                ]}"#,
            )
        };

        // Rate limited: one warning, and the pairs go to the LLM instead.
        let mock = serve(|_| rate_limited()).await;
        let (apps, mut postings) = tie_break_fixture();
        let runner = llm();
        let stats = dedupe_against_applications_v2(
            &mut postings,
            &apps,
            Some(&mock.client),
            None,
            Some(&runner),
            &cfg(),
            2,
            true,
        )
        .await;
        assert_eq!(statuses(&postings), ["applied", "applied", "new", "new"]);
        assert_eq!(runner.call_count(), 1);
        assert_eq!(stats.llm_same_role, 2);
        assert_eq!(stats.warnings.len(), 1, "{:?}", stats.warnings);
        assert!(
            stats.warnings[0].contains("rate limited"),
            "{:?}",
            stats.warnings
        );
        assert!(
            stats.warnings[0].contains("LLM tie-breaker"),
            "{:?}",
            stats.warnings
        );
        assert!(mock.requests().len() <= crate::pipeline::DECISION_CONCURRENCY);

        // Unavailable and no LLM: one warning, nothing marked.
        let (apps, mut postings) = tie_break_fixture();
        let client = unavailable_client();
        let stats = dedupe_against_applications_v2(
            &mut postings,
            &apps,
            Some(&client),
            None,
            None,
            &cfg(),
            2,
            true,
        )
        .await;
        assert_eq!(statuses(&postings), ["new", "new", "new", "new"]);
        assert_eq!(stats.warnings.len(), 1, "{:?}", stats.warnings);
        assert!(
            stats.warnings[0].contains("unavailable"),
            "{:?}",
            stats.warnings
        );

        // Decision dedupe off: straight to the LLM, Decision-1 never asked.
        let mock = serve(|_| (200, nouls(&[("same_role", 1.0)]))).await;
        let (apps, mut postings) = tie_break_fixture();
        let runner = llm();
        let stats = dedupe_against_applications_v2(
            &mut postings,
            &apps,
            Some(&mock.client),
            None,
            Some(&runner),
            &cfg(),
            2,
            false,
        )
        .await;
        assert!(mock.requests().is_empty());
        assert_eq!(runner.call_count(), 1);
        assert_eq!(statuses(&postings), ["applied", "applied", "new", "new"]);
        assert!(stats.warnings.is_empty(), "{:?}", stats.warnings);
    }

    #[test]
    fn applied_roles_are_grouped_by_company_newest_first() {
        let apps = vec![
            applied_at("Acme, Inc.", "SWE Intern", "", "2026-10-01", ""),
            Application {
                current_status: "Rejected".into(),
                ..applied_at("ACME", "Data Engineer Intern", "", "2026-11-15", "")
            },
            applied_at("Acme, Inc.", "SWE Intern", "", "2026-10-01", ""),
            applied_at("Spectrum (Charter)", "Software Engineer Intern", "", "", ""),
            applied_at("", "Orphan Intern", "", "", ""),
        ];
        let by_company = applied_roles_by_company(&apps);
        let acme = &by_company[&company_match_key("Acme")];
        assert_eq!(
            acme,
            &vec![
                AppliedSummary {
                    role: "Data Engineer Intern".into(),
                    status: "Rejected".into(),
                    date_applied: "2026-11-15".into(),
                },
                AppliedSummary {
                    role: "SWE Intern".into(),
                    status: "Applied".into(),
                    date_applied: "2026-10-01".into(),
                },
            ]
        );
        assert_eq!(by_company[&company_match_key("Spectrum")].len(), 1);
        assert_eq!(
            by_company[&company_match_key("Spectrum (Charter)")].len(),
            1
        );
        assert_eq!(by_company.len(), 3);
    }
}
