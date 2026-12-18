use crate::ai::{stage_config_for, LlmRunner, TaskKind};
use crate::cli::{
    BriefArgs, DiscoverArgs, EnrichArgs, HealthArgs, ImportArgs, RunArgs, ScanArgs, UiArgs,
};
use crate::config::{AiOverrides, Config};
use crate::http::HttpClient;
use crate::models::{OutreachLead, Posting, RawPosting, RawStartupLead, SourceResult};
use crate::pipeline::{dedupe, filter, normalize, rank, simplify_import};
use crate::sources::{
    funding_rss, github_lists, hn, partition_source_outcomes, sec_form_d, source_enabled,
    vc_boards, yc,
};
use crate::web::{serve_ui, AppState};
use crate::{brief, contacts, health, storage};
use anyhow::{bail, Result};
use chrono::{NaiveDate, Utc};
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::sync::Arc;

fn print_health(report: &crate::models::RunReport) -> io::Result<()> {
    match io::stdout().write_all(health::format_health_table(report).as_bytes()) {
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        result => result,
    }
}

/// Convert a filtered `RawPosting` into a canonical `Posting` ready for dedupe and sorting.
pub fn raw_to_posting(raw: &RawPosting, meta: filter::FilteredPostingMeta, today: &str) -> Posting {
    let (canonical_url, detected_ats) = normalize::canonicalize_url(&raw.url);
    let locations = normalize::normalize_location_list(&raw.locations);
    let primary_location = raw.locations.first().map(|s| s.as_str()).unwrap_or("");
    let id =
        normalize::compute_posting_id(&raw.company, &raw.title, primary_location, &canonical_url);
    let location_rank = rank::location_rank(&locations, meta.remote);
    let seasons = if meta.normalized_seasons.is_empty() {
        "unspecified".to_string()
    } else {
        meta.normalized_seasons.join("; ")
    };
    let posted = raw
        .posted
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_default();
    let updated = raw
        .updated
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_default();
    let ats_name = raw
        .ats
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or(detected_ats)
        .unwrap_or_default();

    Posting {
        id,
        company: raw.company.trim().to_string(),
        title: raw.title.trim().to_string(),
        role_tier: meta.role_tier,
        role_track: meta.role_track.as_str().to_string(),
        locations,
        location_rank,
        remote: meta.remote,
        seasons,
        posted,
        updated,
        sources: raw.source.trim().to_string(),
        url: canonical_url,
        ats: ats_name,
        status: "new".to_string(),
        first_seen: today.to_string(),
        notes: String::new(),
    }
}

/// Convert a `RawStartupLead` into an `OutreachLead` with deterministic id, location rank, and signal score.
pub fn raw_to_outreach(raw: &RawStartupLead, today: NaiveDate) -> OutreachLead {
    let id = normalize::compute_lead_id(&raw.company, &raw.website);
    let is_remote = normalize::detect_remote(std::slice::from_ref(&raw.city), "", None);
    let location_rank = rank::location_rank(&raw.city, is_remote);
    let signal_score = rank::compute_signal_score(raw, today);
    let signal_date = raw
        .signal_date
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_default();
    let team_size = raw.team_size.map(|n| n.to_string()).unwrap_or_default();
    let mut notes = raw.notes.clone().unwrap_or_default();
    if let Some(ref desc) = raw.description {
        let d = desc.trim();
        if !d.is_empty() && !notes.contains(d) {
            if !notes.is_empty() {
                notes.push_str(" | ");
            }
            notes.push_str(d);
        }
    }

    OutreachLead {
        id,
        company: raw.company.trim().to_string(),
        website: raw.website.trim().to_string(),
        city: raw.city.trim().to_string(),
        location_rank,
        stage_or_batch: raw.stage_or_batch.trim().to_string(),
        team_size,
        signal: raw.signal.trim().to_string(),
        signal_date,
        signal_score,
        source: raw.source.trim().to_string(),
        yc_slug: raw.yc_slug.clone().unwrap_or_default(),
        contact_name: raw.contact_name.clone().unwrap_or_default(),
        contact_title: raw.contact_title.clone().unwrap_or_default(),
        email: raw.email.clone().unwrap_or_default(),
        email_confidence: String::new(),
        linkedin: raw.linkedin.clone().unwrap_or_default(),
        x: raw.x.clone().unwrap_or_default(),
        brief_path: String::new(),
        status: "new".to_string(),
        sent_date: String::new(),
        follow_up_date: String::new(),
        notes,
    }
}

pub fn cmd_import(cfg: &Config, args: &ImportArgs, quiet_if_missing: bool) -> Result<()> {
    let csv_path = match &args.path {
        Some(p) => p.clone(),
        None => match simplify_import::find_newest_simplify_csv(&cfg.downloads_dir()) {
            Some(p) => p,
            None => {
                if quiet_if_missing {
                    return Ok(());
                }
                bail!(
                    "No Simplify_Tracked_Jobs_*.csv found in {}",
                    cfg.downloads_dir().display()
                );
            }
        },
    };

    let summary = simplify_import::import_simplify_csv(&csv_path, &cfg.data_dir())?;
    println!(
        "Imported Simplify CSV ({}): {} rows read, {} new applications added, {} statuses updated, {} duplicates skipped, {} postings marked applied.",
        summary.source_file,
        summary.total_rows,
        summary.added_applications,
        summary.updated_applications,
        summary.skipped_duplicates,
        summary.marked_postings_applied
    );
    Ok(())
}

pub async fn cmd_scan(
    cfg: &Config,
    http: &HttpClient,
    runner: &dyn LlmRunner,
    ai_overrides: &AiOverrides,
    args: &ScanArgs,
) -> Result<()> {
    let started_at = Utc::now();
    let today_str = Utc::now().date_naive().format("%Y-%m-%d").to_string();
    let data_dir = cfg.data_dir();

    let run_simplify = source_enabled(&args.sources, &["simplify", "github"]);
    let run_applyguy = source_enabled(&args.sources, &["applyguy", "github"]);
    let run_vanshb03 = source_enabled(&args.sources, &["vanshb03", "github"]);
    let run_speedyapply = source_enabled(&args.sources, &["speedyapply", "github"]);
    let run_cyberjobs = source_enabled(&args.sources, &["cyberjobs", "github"]);
    let run_zapply = source_enabled(&args.sources, &["zapply", "github"]);
    let run_notify = source_enabled(&args.sources, &["notify", "github"]);
    // Each Jobright list runs by its own name, and all of them under `jobright` or `github`.
    let jobright_feeds: Vec<(&str, &str)> = github_lists::JOBRIGHT_FEEDS
        .iter()
        .copied()
        .filter(|&(name, _)| source_enabled(&args.sources, &[name, "jobright", "github"]))
        .collect();
    let mut boards = cfg.vc_boards.clone();
    if !source_enabled(&args.sources, &["vc", "vc_boards", "getro"]) {
        boards.getro.clear();
    }
    if !source_enabled(&args.sources, &["vc", "vc_boards", "consider"]) {
        boards.consider.clear();
    }
    if !source_enabled(&args.sources, &["vc", "vc_boards", "ssr"]) {
        boards.ssr.clear();
    }
    let run_vc = !boards.getro.is_empty() || !boards.consider.is_empty() || !boards.ssr.is_empty();
    if !(run_simplify
        || run_applyguy
        || run_vanshb03
        || run_speedyapply
        || run_cyberjobs
        || run_zapply
        || run_notify
        || !jobright_feeds.is_empty()
        || run_vc)
    {
        bail!("No scan sources selected. Use github, simplify, applyguy, vanshb03, speedyapply, cyberjobs, zapply, notify, jobright (or one list: jobright_data, jobright_eng, jobright_ba, jobright_consultant, jobright_sales), vc, getro, consider or ssr.");
    }

    let mut source_results = Vec::new();

    let simplify_fut = async {
        if run_simplify {
            Some(github_lists::fetch_simplify(http).await)
        } else {
            None
        }
    };
    let applyguy_fut = async {
        if run_applyguy {
            Some(github_lists::fetch_applyguy(http).await)
        } else {
            None
        }
    };
    let vanshb03_fut = async {
        if run_vanshb03 {
            Some(github_lists::fetch_vanshb03(http).await)
        } else {
            None
        }
    };
    let speedyapply_fut = async {
        if run_speedyapply {
            Some(github_lists::fetch_speedyapply(http).await)
        } else {
            None
        }
    };
    let jobright_fut = github_lists::fetch_jobright_feeds(http, &jobright_feeds);
    let cyberjobs_fut = async {
        if run_cyberjobs {
            Some(github_lists::fetch_cyberjobs(http).await)
        } else {
            None
        }
    };
    let zapply_fut = async {
        if run_zapply {
            Some(github_lists::fetch_zapply(http).await)
        } else {
            None
        }
    };
    let notify_fut = async {
        if run_notify {
            Some(github_lists::fetch_notify(http).await)
        } else {
            None
        }
    };
    let vc_fut = async {
        if run_vc {
            Some(vc_boards::fetch_all_vc_boards(http, &boards).await)
        } else {
            None
        }
    };

    let (r_simp, r_ag, r_vansh, r_speedy, r_jobright, r_cyber, r_zapply, r_notify, r_vc) = tokio::join!(
        simplify_fut,
        applyguy_fut,
        vanshb03_fut,
        speedyapply_fut,
        jobright_fut,
        cyberjobs_fut,
        zapply_fut,
        notify_fut,
        vc_fut
    );

    let mut raw_postings: Vec<RawPosting> = Vec::new();

    for (posts, res) in [r_simp, r_ag, r_vansh, r_speedy]
        .into_iter()
        .flatten()
        .chain(r_jobright)
        .chain([r_cyber, r_zapply, r_notify].into_iter().flatten())
    {
        raw_postings.extend(posts);
        source_results.push(res);
    }
    if let Some(vc_out) = r_vc {
        raw_postings.extend(vc_out.postings);
        source_results.extend(vc_out.results);
    }

    // Filter raw postings and count kept per source
    let mut kept_by_source: HashMap<String, usize> = HashMap::new();
    let mut fresh_postings: Vec<Posting> = Vec::new();
    for raw in &raw_postings {
        if let Some(meta) = filter::filter_posting(raw, &cfg.filters) {
            *kept_by_source.entry(raw.source.clone()).or_insert(0) += 1;
            fresh_postings.push(raw_to_posting(raw, meta, &today_str));
        }
    }

    for res in &mut source_results {
        res.kept_count = kept_by_source.get(&res.source_name).copied().unwrap_or(0);
    }

    // Cross-source deduplication
    let mut fresh = dedupe::dedupe_cross_source(fresh_postings);

    // Deduplicate against applications.csv (+ optional batched LLM tie-breaker)
    let apps = storage::read_applications(&data_dir)?;
    let extract_cfg = stage_config_for(&cfg.ai, TaskKind::Extract).with_overrides(ai_overrides);
    let llm_opt: Option<&dyn LlmRunner> = if args.no_llm_dedupe {
        None
    } else {
        Some(runner)
    };
    let dedupe_stats =
        dedupe::dedupe_against_applications(&mut fresh, &apps, llm_opt, &extract_cfg).await;

    // Run drift detection BEFORE merge_postings so drifting (0-result) sources become Partial
    // and never falsely mark existing rows as `closed`.
    let mut baselines = health::load_baselines(&cfg.state_dir());
    let drift_warnings = health::apply_drift_detection(&mut source_results, &mut baselines);
    let _ = health::save_baselines(&cfg.state_dir(), &baselines);

    let (succeeded_sources, failed_sources) = partition_source_outcomes(&source_results);
    let existing = storage::read_postings(&data_dir)?;
    let before = existing.clone();
    let mut merged =
        storage::merge::merge_postings(existing, fresh, &succeeded_sources, &failed_sources);
    rank::sort_postings(&mut merged);

    storage::write_postings(&data_dir, &merged)?;
    let deltas = storage::merge::compute_posting_deltas(&before, &merged);

    let new_count = merged.iter().filter(|p| p.status == "new").count();
    let applied_count = merged.iter().filter(|p| p.status == "applied").count();
    let closed_count = merged.iter().filter(|p| p.status == "closed").count();

    // The closure anomaly goes first so it leads the terminal list and the UI banner.
    let mut extra_warnings: Vec<String> = health::closure_anomaly_warning("scan", &deltas)
        .into_iter()
        .collect();
    extra_warnings.extend(drift_warnings);
    extra_warnings.extend(dedupe_stats.warnings);
    for s in &source_results {
        for w in &s.warnings {
            if !extra_warnings.contains(w) {
                extra_warnings.push(w.clone());
            }
        }
    }

    let summary = format!(
        "This scan: {}. postings.csv: {} total ({} new, {} applied, {} closed; dedupe exact={}, llm_checked={}, llm_same={}).",
        deltas.summary_line(),
        merged.len(),
        new_count,
        applied_count,
        closed_count,
        dedupe_stats.exact_matches,
        dedupe_stats.llm_pairs_checked,
        dedupe_stats.llm_same_role
    );

    let finished_at = Utc::now();
    let duration_ms = (finished_at - started_at).num_milliseconds().max(0) as u64;
    let report = crate::models::RunReport {
        run_id: format!("scan-{}", started_at.format("%Y%m%dT%H%M%SZ")),
        command: "scan".to_string(),
        started_at,
        finished_at,
        duration_ms,
        sources: source_results,
        warnings: extra_warnings,
        summary,
        deltas: Some(deltas),
    };
    health::record_run_report(&cfg.state_dir(), &report, cfg.cache.max_run_logs)?;
    print_health(&report)?;
    Ok(())
}

pub async fn cmd_discover(
    cfg: &Config,
    http: &HttpClient,
    runner: &dyn LlmRunner,
    ai_overrides: &AiOverrides,
    args: &DiscoverArgs,
) -> Result<()> {
    let started_at = Utc::now();
    let today = Utc::now().date_naive();
    let today_str = today.format("%Y-%m-%d").to_string();
    let data_dir = cfg.data_dir();

    let run_sec = source_enabled(&args.sources, &["sec", "sec_form_d", "formd"]);
    let run_rss = source_enabled(&args.sources, &["rss", "funding_rss"]);
    let run_yc = source_enabled(&args.sources, &["yc", "yc_directory"]);
    let run_hn = source_enabled(&args.sources, &["hn", "hackernews"]);
    if !(run_sec || run_rss || run_yc || run_hn) {
        bail!("No discovery sources selected. Use sec, rss, yc or hn.");
    }

    let extract_cfg = stage_config_for(&cfg.ai, TaskKind::Extract).with_overrides(ai_overrides);
    let llm_opt: Option<&dyn LlmRunner> = if args.no_llm { None } else { Some(runner) };

    let sec_fut = async {
        if run_sec {
            Some(
                sec_form_d::fetch_sec_form_d_with_llm(http, &cfg.filters, llm_opt, &extract_cfg)
                    .await,
            )
        } else {
            None
        }
    };
    let rss_fut = async {
        if run_rss {
            Some(
                funding_rss::fetch_funding_rss(
                    http,
                    &cfg.rss_feeds,
                    cfg.filters.sec_lookback_days,
                    llm_opt,
                    &extract_cfg,
                )
                .await,
            )
        } else {
            None
        }
    };
    let yc_fut = async {
        // Load YC index when YC source is enabled (also used for cross-enrichment)
        if run_yc || run_sec || run_rss || run_hn {
            Some(yc::load_yc_index(http).await)
        } else {
            None
        }
    };
    let hn_fut = async {
        if run_hn {
            Some(hn::fetch_hn_leads(http, llm_opt, &extract_cfg).await)
        } else {
            None
        }
    };

    let (r_sec, r_rss, r_yc, r_hn) = tokio::join!(sec_fut, rss_fut, yc_fut, hn_fut);

    let mut raw_leads: Vec<RawStartupLead> = Vec::new();
    let mut routed_intern_postings: Vec<RawPosting> = Vec::new();
    let mut source_results: Vec<SourceResult> = Vec::new();
    let mut extra_warnings: Vec<String> = Vec::new();

    if let Some((leads, res)) = r_sec {
        raw_leads.extend(leads);
        source_results.push(res);
    }
    if let Some((leads, results)) = r_rss {
        raw_leads.extend(leads);
        source_results.extend(results);
    }
    if let Some((leads, intern_posts, results)) = r_hn {
        raw_leads.extend(leads);
        routed_intern_postings.extend(intern_posts);
        source_results.extend(results);
    }

    let yc_index = if let Some((idx_opt, mut yc_res)) = r_yc {
        if run_yc {
            if let Some(ref idx) = idx_opt {
                let yc_leads = idx.recent_leads(&cfg.filters);
                yc_res.kept_count = yc_leads.len();
                raw_leads.extend(yc_leads);
            }
        } else {
            yc_res.kept_count = 0;
        }
        source_results.push(yc_res);
        idx_opt
    } else {
        None
    };

    // Cross-enrich SEC / RSS / HN leads against YC index + YC/WaaS data-page JSON (cap 20 live page fetches)
    if let Some(ref idx) = yc_index {
        let mut live_yc_fetches = 0usize;
        let mut enriched_slugs: HashSet<String> = HashSet::new();
        for lead in &mut raw_leads {
            if lead.source == "yc" {
                continue;
            }
            let site_opt = (!lead.website.trim().is_empty()).then_some(lead.website.as_str());
            if let Some(yc_co) = idx.lookup(&lead.company, site_opt) {
                if lead.yc_slug.is_none() {
                    lead.yc_slug = Some(yc_co.slug.clone());
                }
                if lead.website.trim().is_empty() && !yc_co.website.is_empty() {
                    lead.website = yc_co.website.clone();
                }
                if lead.city.trim().is_empty() && !yc_co.all_locations.is_empty() {
                    lead.city = yc_co.all_locations.clone();
                }
                if lead.team_size.is_none() {
                    lead.team_size = yc_co.team_size;
                }
                if lead.stage_or_batch.trim().is_empty() && !yc_co.batch.is_empty() {
                    lead.stage_or_batch = format!("YC {}", yc_co.batch);
                }
                if cfg.filters.us_only && !filter::passes_us_location(&lead.city) {
                    continue;
                }
                if live_yc_fetches < 20 && enriched_slugs.insert(yc_co.slug.clone()) {
                    live_yc_fetches += 1;
                    match yc::enrich_from_yc_pages(http, &yc_co.slug).await {
                        Ok(enr) => {
                            if let Some(founder) = enr.founders.iter().find(|f| {
                                lead.contact_name
                                    .as_ref()
                                    .is_none_or(|name| contacts::names_match(name, &f.name))
                            }) {
                                if lead.contact_name.is_none() && !founder.name.is_empty() {
                                    lead.contact_name = Some(founder.name.clone());
                                }
                                if lead.contact_title.is_none() && !founder.title.is_empty() {
                                    lead.contact_title = Some(founder.title.clone());
                                }
                                if lead.linkedin.is_none() {
                                    lead.linkedin = founder.linkedin.clone();
                                }
                                if lead.x.is_none() {
                                    lead.x = founder.x.clone();
                                }
                            }
                            routed_intern_postings.extend(enr.intern_postings);
                        }
                        Err(e) => {
                            extra_warnings.push(format!(
                                "YC cross-enrichment failed for {}: {e:#}",
                                yc_co.slug
                            ));
                        }
                    }
                }
            }
        }
    }

    // Filter leads by team size (10-150 when known) and deduplicate fresh batch by lead id
    let mut fresh_by_id: HashMap<String, OutreachLead> = HashMap::new();
    for raw in &raw_leads {
        if raw.company.trim().is_empty() {
            continue;
        }
        if !filter::passes_team_size(
            raw.team_size,
            cfg.filters.min_team_size,
            cfg.filters.max_team_size,
        ) {
            continue;
        }
        if cfg.filters.us_only && !filter::passes_us_location(&raw.city) {
            continue;
        }
        let lead = raw_to_outreach(raw, today);
        if let Some(prev) = fresh_by_id.get(&lead.id).cloned() {
            let merged_pair = storage::merge::merge_outreach(vec![prev], vec![lead]);
            if let Some(m) = merged_pair.into_iter().next() {
                fresh_by_id.insert(m.id.clone(), m);
            }
        } else {
            fresh_by_id.insert(lead.id.clone(), lead);
        }
    }

    let fresh_leads: Vec<OutreachLead> = fresh_by_id.into_values().collect();
    let existing = storage::read_outreach(&data_dir)?;
    let mut merged = storage::merge::merge_outreach(existing, fresh_leads);
    rank::sort_outreach(&mut merged);
    storage::write_outreach(&data_dir, &merged)?;

    // Route any discovered explicit intern postings (HN / YC) into postings.csv
    let mut routed_kept = 0usize;
    let mut posting_deltas = None;
    if !routed_intern_postings.is_empty() {
        let mut routed_posts: Vec<Posting> = routed_intern_postings
            .iter()
            .filter_map(|raw| {
                filter::filter_posting(raw, &cfg.filters)
                    .map(|meta| raw_to_posting(raw, meta, &today_str))
            })
            .collect();
        if !routed_posts.is_empty() {
            routed_posts = dedupe::dedupe_cross_source(routed_posts);
            let apps = storage::read_applications(&data_dir)?;
            let _ =
                dedupe::dedupe_against_applications(&mut routed_posts, &apps, None, &extract_cfg)
                    .await;
            routed_kept = routed_posts.len();
            let existing_posts = storage::read_postings(&data_dir)?;
            let before_posts = existing_posts.clone();
            let empty_ok = HashSet::new();
            let empty_fail = HashSet::new();
            let mut merged_posts = storage::merge::merge_postings(
                existing_posts,
                routed_posts,
                &empty_ok,
                &empty_fail,
            );
            rank::sort_postings(&mut merged_posts);
            storage::write_postings(&data_dir, &merged_posts)?;
            posting_deltas = Some(storage::merge::compute_posting_deltas(
                &before_posts,
                &merged_posts,
            ));
        }
    }

    let new_leads = merged.iter().filter(|l| l.status == "new").count();
    let go_leads = merged.iter().filter(|l| l.status == "go").count();
    let routed_changes = posting_deltas
        .as_ref()
        .map(|d| format!(" ({})", d.summary_line()))
        .unwrap_or_default();
    let summary = format!(
        "outreach.csv updated: {} total ({} new, {} go); routed {} intern postings to postings.csv{}.",
        merged.len(),
        new_leads,
        go_leads,
        routed_kept,
        routed_changes
    );

    let report = health::finalize_run_with_deltas(
        &cfg.state_dir(),
        "discover",
        started_at,
        source_results,
        extra_warnings,
        summary,
        posting_deltas,
        cfg.cache.max_run_logs,
    )?;
    print_health(&report)?;
    Ok(())
}

fn matches_company_query(lead: &OutreachLead, query: &str) -> bool {
    let q = query.trim();
    if q.is_empty() {
        return false;
    }
    lead.id.eq_ignore_ascii_case(q)
        || lead.company.eq_ignore_ascii_case(q)
        || (!lead.yc_slug.is_empty() && lead.yc_slug.eq_ignore_ascii_case(q))
        || storage::sanitize_slug(&lead.company) == storage::sanitize_slug(q)
        || normalize::company_match_key(&lead.company) == normalize::company_match_key(q)
}

pub async fn cmd_enrich(
    cfg: &Config,
    http: &HttpClient,
    runner: &dyn LlmRunner,
    ai_overrides: &AiOverrides,
    args: &EnrichArgs,
) -> Result<()> {
    let data_dir = cfg.data_dir();
    let mut leads = storage::read_outreach(&data_dir)?;
    if leads.is_empty() {
        println!("No leads in outreach.csv yet.");
        return Ok(());
    }

    let extract_cfg = stage_config_for(&cfg.ai, TaskKind::Extract).with_overrides(ai_overrides);
    let target_indices: Vec<usize> = leads
        .iter()
        .enumerate()
        .filter(|(_, l)| match &args.company {
            Some(q) => matches_company_query(l, q),
            None => l.needs_enrichment(),
        })
        .map(|(i, _)| i)
        .collect();

    if target_indices.is_empty() {
        match &args.company {
            Some(q) => bail!("No outreach lead matching '{q}' found in outreach.csv"),
            None => {
                println!("No 'go' leads need contact enrichment.");
                return Ok(());
            }
        }
    }

    let mut updated_count = 0usize;
    for idx in target_indices {
        let name = leads[idx].company.clone();
        let res =
            contacts::enrich_lead(http, &mut leads[idx], cfg, Some(runner), &extract_cfg).await;
        if res.updated {
            updated_count += 1;
            storage::write_outreach(&data_dir, &leads)?;
        }
        println!(
            "Enriched {}: updated={} contact='{}' email='{}' linkedin='{}' steps=[{}]",
            name,
            res.updated,
            leads[idx].contact_name,
            leads[idx].email,
            leads[idx].linkedin,
            res.steps_run.join(", ")
        );
        for w in &res.warnings {
            println!("  ! {w}");
        }
    }

    println!("Contact enrichment complete ({updated_count} leads updated).");
    Ok(())
}

pub async fn cmd_brief(
    cfg: &Config,
    http: &HttpClient,
    runner: &dyn LlmRunner,
    ai_overrides: &AiOverrides,
    args: &BriefArgs,
) -> Result<()> {
    let data_dir = cfg.data_dir();
    let mut leads = storage::read_outreach(&data_dir)?;
    if leads.is_empty() {
        println!("No leads in outreach.csv yet.");
        return Ok(());
    }

    let brief_cfg = stage_config_for(&cfg.ai, TaskKind::Brief).with_overrides(ai_overrides);
    let target_indices: Vec<usize> = leads
        .iter()
        .enumerate()
        .filter(|(_, l)| match &args.company {
            Some(q) => matches_company_query(l, q),
            None => l.needs_brief(&data_dir, args.force),
        })
        .map(|(i, _)| i)
        .collect();

    if target_indices.is_empty() {
        match &args.company {
            Some(q) => bail!("No outreach lead matching '{q}' found in outreach.csv"),
            None => {
                println!("No 'go' leads need outreach briefs.");
                return Ok(());
            }
        }
    }

    let mut generated = 0usize;
    let mut failed = 0usize;
    for idx in target_indices {
        let name = leads[idx].company.clone();
        match brief::generate_brief(
            http,
            &mut leads[idx],
            &data_dir,
            runner,
            &brief_cfg,
            args.force,
        )
        .await
        {
            Ok(path) => {
                generated += 1;
                storage::write_outreach(&data_dir, &leads)?;
                println!("Generated brief for {}: {}", name, path.display());
            }
            Err(e) => {
                failed += 1;
                eprintln!("Failed to generate brief for {}: {e:#}", name);
            }
        }
    }

    if failed > 0 {
        bail!("Brief generation failed for {failed} lead(s), {generated} succeeded.");
    }
    println!("Brief generation complete ({generated} briefs written).");
    Ok(())
}

pub async fn cmd_ui(
    cfg: Config,
    http: HttpClient,
    runner: Arc<dyn LlmRunner>,
    ai_overrides: AiOverrides,
    args: &UiArgs,
) -> Result<()> {
    let state = Arc::new(AppState {
        config: cfg,
        http,
        ai_overrides,
        runner,
    });
    serve_ui(state, args.port, args.no_open).await
}

pub fn cmd_health(cfg: &Config, args: &HealthArgs) -> Result<()> {
    let runs = health::read_recent_runs(&cfg.state_dir(), args.last);
    if runs.is_empty() {
        println!(
            "No runs logged yet in {}.",
            health::runs_log_path(&cfg.state_dir()).display()
        );
    } else {
        for r in runs {
            print_health(&r)?;
        }
    }
    Ok(())
}

pub async fn cmd_prepare(
    cfg: &Config,
    http: &HttpClient,
    runner: &dyn LlmRunner,
    ai_overrides: &AiOverrides,
) -> Result<()> {
    if !storage::read_outreach(&cfg.data_dir())?
        .iter()
        .any(|l| l.status.eq_ignore_ascii_case("go"))
    {
        println!("No 'go' leads to prepare. Mark leads in Outreach, then run job-hunt prepare.");
        return Ok(());
    }
    cmd_enrich(
        cfg,
        http,
        runner,
        ai_overrides,
        &EnrichArgs { company: None },
    )
    .await?;
    cmd_brief(
        cfg,
        http,
        runner,
        ai_overrides,
        &BriefArgs {
            company: None,
            force: false,
        },
    )
    .await
}

pub async fn cmd_refresh(
    cfg: Config,
    http: HttpClient,
    runner: Arc<dyn LlmRunner>,
    ai_overrides: AiOverrides,
    args: &RunArgs,
    prepare: bool,
) -> Result<()> {
    if !args.skip_import {
        cmd_import(&cfg, &ImportArgs { path: None }, true)?;
    }

    cmd_scan(
        &cfg,
        &http,
        runner.as_ref(),
        &ai_overrides,
        &ScanArgs {
            no_llm_dedupe: args.no_llm_dedupe,
            sources: None,
        },
    )
    .await?;

    if !args.skip_discover {
        cmd_discover(
            &cfg,
            &http,
            runner.as_ref(),
            &ai_overrides,
            &DiscoverArgs {
                sources: None,
                no_llm: false,
            },
        )
        .await?;
    }

    if prepare {
        cmd_prepare(&cfg, &http, runner.as_ref(), &ai_overrides).await?;
    } else {
        println!("Review Outreach, mark startups 'go', then run job-hunt prepare.");
    }

    if !args.no_ui {
        cmd_ui(
            cfg,
            http,
            runner,
            ai_overrides,
            &UiArgs {
                port: None,
                no_open: false,
            },
        )
        .await?;
    }

    Ok(())
}
