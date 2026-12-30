//! Role-level deduplication: across sources, and against `applications.csv` (deterministic
//! normalization first, then a single batched tool-free LLM tie-breaker for fuzzy pairs).

use crate::ai::prompts::{build_dedupe_prompt, DedupeBatchResponse, DedupePairInput};
use crate::ai::{run_json_with_retry, LlmRequest, LlmRunner, TaskKind};
use crate::config::AiStageConfig;
use crate::models::{Application, Posting};
use crate::pipeline::normalize::{
    canonicalize_url, company_match_key, is_aggregator_url, is_specific_job_url,
    normalize_location, normalize_location_list, normalize_title, title_match_key, url_match_key,
};
use crate::storage::merge::merge_semicolon_list;
use chrono::NaiveDate;
use std::collections::{HashMap, HashSet};

/// Titles at or above this token-Jaccard similarity (same company) are the same role.
pub const SAME_ROLE_JACCARD: f64 = 0.85;
/// Same-company titles in `[AMBIGUOUS_JACCARD, SAME_ROLE_JACCARD)` go to the LLM tie-breaker.
pub const AMBIGUOUS_JACCARD: f64 = 0.35;

#[derive(Debug, Default, Clone)]
pub struct DedupeStats {
    pub exact_matches: usize,
    pub llm_pairs_checked: usize,
    pub llm_same_role: usize,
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

    let index = super::simplify_import::MatchIndex::from_applications(apps);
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
        if crate::storage::merge::is_sticky_posting_status(&posting.status) {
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

    if pairs.is_empty() {
        return stats;
    }

    let Some(runner) = runner else {
        stats.warnings.push(format!(
            "dedupe: {} ambiguous same-company title pair(s) left unresolved (LLM tie-breaker disabled); those postings stay `new`",
            pairs.len()
        ));
        return stats;
    };

    let (system_prompt, user_prompt, schema) = build_dedupe_prompt(&pairs);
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
                if is_same_role_decision(&decision.decision) {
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
}
