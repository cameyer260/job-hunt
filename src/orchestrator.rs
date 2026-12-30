use crate::ai::decisions::DecisionClient;
use crate::ai::{stage_config_for, LlmRunner, TaskKind};
use crate::cli::{
    BriefArgs, DiscoverArgs, EnrichArgs, HealthArgs, ImportArgs, RunArgs, ScanArgs, UiArgs,
};
use crate::config::{AiOverrides, Config, RegionalApisConfig};
use crate::http::HttpClient;
use crate::models::{
    OutreachLead, Posting, RawPosting, RawStartupLead, SourceResult, CHANNEL_COMPANY,
};
use crate::pipeline::{company_tags, dedupe, filter, normalize, rank, simplify_import};
use crate::settings::UserSettings;
use crate::sources::regional_apis::{self, RegionalApiKeys};
use crate::sources::targets::{self, TargetCompany};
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
use std::path::Path;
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
        ..Default::default()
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
        channel: crate::models::normalize_outreach_channel(&raw.channel).to_string(),
    }
}

pub fn cmd_import(cfg: &Config, args: &ImportArgs) -> Result<()> {
    let csv_path = match &args.path {
        Some(p) => p.clone(),
        None => match simplify_import::find_newest_simplify_csv(&cfg.downloads_dir()) {
            Some(p) => p,
            None => {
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

/// Which `scan` sources run, from `--sources` and `[regional_apis]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanSelection {
    pub simplify: bool,
    pub applyguy: bool,
    pub vanshb03: bool,
    pub speedyapply: bool,
    pub cyberjobs: bool,
    pub zapply: bool,
    pub notify: bool,
    /// `(name, url)` of each Jobright list to fetch.
    pub jobright_feeds: Vec<(&'static str, &'static str)>,
    pub getro: bool,
    pub consider: bool,
    pub ssr: bool,
    /// The ATS boards of the target-company watchlist (`targets.json`).
    pub targets: bool,
    pub usajobs: bool,
    pub jooble: bool,
    pub theirstack: bool,
    pub builtin: bool,
}

/// True when `--sources` names at least one source.
fn sources_named(sources: &Option<Vec<String>>) -> bool {
    sources.as_ref().is_some_and(|list| !list.is_empty())
}

impl ScanSelection {
    /// Without `--sources` every source runs, except that `targets` and `builtin` follow
    /// `enable_targets` and `enable_builtin`. The `regional` group (`usajobs`, `jooble`,
    /// `theirstack`, `builtin`) also follows `enable_builtin`, while naming `targets` (`ats`) or
    /// `builtin` itself runs it either way. The keyed regional searches are selected here even
    /// without a key; they skip themselves when it is missing.
    pub fn new(sources: &Option<Vec<String>>, regional: &RegionalApisConfig) -> Self {
        let on = |aliases: &[&str]| source_enabled(sources, aliases);
        let named = |aliases: &[&str]| sources_named(sources) && on(aliases);
        Self {
            simplify: on(&["simplify", "github"]),
            applyguy: on(&["applyguy", "github"]),
            vanshb03: on(&["vanshb03", "github"]),
            speedyapply: on(&["speedyapply", "github"]),
            cyberjobs: on(&["cyberjobs", "github"]),
            zapply: on(&["zapply", "github"]),
            notify: on(&["notify", "github"]),
            // Each Jobright list runs by its own name, and all of them under `jobright` or `github`.
            jobright_feeds: github_lists::JOBRIGHT_FEEDS
                .iter()
                .copied()
                .filter(|&(name, _)| on(&[name, "jobright", "github"]))
                .collect(),
            getro: on(&["vc", "vc_boards", "getro"]),
            consider: on(&["vc", "vc_boards", "consider"]),
            ssr: on(&["vc", "vc_boards", "ssr"]),
            targets: named(&["targets", "ats"])
                || (regional.enable_targets && !sources_named(sources)),
            usajobs: on(&["usajobs", "regional"]),
            jooble: on(&["jooble", "regional"]),
            theirstack: on(&["theirstack", "regional"]),
            builtin: named(&["builtin"]) || (regional.enable_builtin && on(&["regional"])),
        }
    }

    /// Any source besides the VC boards, whose selection also depends on `[vc_boards]`.
    fn any_besides_vc(&self) -> bool {
        self.simplify
            || self.applyguy
            || self.vanshb03
            || self.speedyapply
            || self.cyberjobs
            || self.zapply
            || self.notify
            || !self.jobright_feeds.is_empty()
            || self.targets
            || self.usajobs
            || self.jooble
            || self.theirstack
            || self.builtin
    }
}

/// Keys for the keyed regional searches, read from the variables `[regional_apis]` names.
fn regional_keys(cfg: &RegionalApisConfig) -> RegionalApiKeys {
    RegionalApiKeys {
        usajobs_api_key: cfg.usajobs_api_key(),
        usajobs_email: cfg.usajobs_email(),
        jooble_api_key: cfg.jooble_api_key(),
        theirstack_api_key: cfg.theirstack_api_key(),
    }
}

/// One warning per keyed regional search that `--sources` asked for but that has no key. A
/// default scan skips them silently.
fn missing_key_warnings(
    sel: &ScanSelection,
    keys: &RegionalApiKeys,
    cfg: &RegionalApisConfig,
) -> Vec<String> {
    let mut out = Vec::new();
    if sel.usajobs && (keys.usajobs_api_key.is_none() || keys.usajobs_email.is_none()) {
        out.push(format!(
            "usajobs skipped: set {} and {} to search USAJobs",
            cfg.usajobs_api_key_env.trim(),
            cfg.usajobs_email_env.trim()
        ));
    }
    if sel.jooble && keys.jooble_api_key.is_none() {
        out.push(format!(
            "jooble skipped: set {} to search Jooble",
            cfg.jooble_api_key_env.trim()
        ));
    }
    if sel.theirstack && keys.theirstack_api_key.is_none() {
        out.push(format!(
            "theirstack skipped: set {} to search TheirStack",
            cfg.theirstack_api_key_env.trim()
        ));
    }
    out
}

/// The target-company watchlist for this run. With `seed`, `targets.json` is written from the
/// built-in list on first use; otherwise an existing file is read, and without one the built-in
/// list still supplies company tags. A file that does not parse is never overwritten: it gives
/// an empty list and a warning.
fn load_watchlist(data_dir: &Path, seed: bool, warnings: &mut Vec<String>) -> Vec<TargetCompany> {
    if !seed && !targets::targets_path(data_dir).exists() {
        return targets::default_target_companies();
    }
    targets::load_or_seed_targets(data_dir).unwrap_or_else(|e| {
        warnings.push(format!(
            "targets: {e:#}; the watchlist is skipped until the file is fixed"
        ));
        Vec::new()
    })
}

/// `company_type` and `industry` for every watchlist company, by name, for
/// [`company_tags::classify_postings_companies`]. Names are passed as written so the tagger can
/// also match "The Boeing Company" to a posting from "Boeing".
fn watchlist_tags(targets: &[TargetCompany]) -> HashMap<String, (String, String)> {
    targets
        .iter()
        .filter(|t| !t.name.trim().is_empty())
        .map(|t| {
            (
                t.name.trim().to_string(),
                (t.company_type.clone(), t.industry.clone()),
            )
        })
        .collect()
}

fn company_type_label(company_type: &str) -> &str {
    match company_type.trim() {
        "fortune_500_enterprise" => "Fortune 500 / enterprise",
        "midsize_b2b_saas" => "Mid-size B2B SaaS",
        "it_consulting" => "IT consulting",
        "startup" => "Startup",
        "big_tech_ai_quant" => "Big Tech / AI / quant",
        "" | "other" => "Other employer",
        other => other,
    }
}

fn industry_label(industry: &str) -> Option<&str> {
    Some(match industry.trim() {
        "" | "other" => return None,
        "banking_fintech" => "banking / fintech",
        "healthcare_biotech" => "healthcare / biotech",
        "retail_consumer" => "retail / consumer",
        "manufacturing_industrial" => "manufacturing / industrial",
        "energy_utilities" => "energy / utilities",
        "telecom_hardware" => "telecom / hardware",
        "b2b_saas" => "B2B SaaS",
        "ai_devtools" => "AI / developer tools",
        "it_consulting" => "IT consulting",
        "gov_ed" => "government / education",
        other => other,
    })
}

/// `source` of the outreach leads routed from the watchlist.
pub const WATCHLIST_SOURCE: &str = "watchlist";

/// Signal score for a watchlist lead: St. Louis, Kansas City and Chicago employers first.
const WATCHLIST_REGIONAL_SCORE: f64 = 70.0;
const WATCHLIST_SCORE: f64 = 60.0;

/// A Company Outreach lead for a watchlist employer with no open internship posting.
pub fn watchlist_lead(target: &TargetCompany, today: &str) -> OutreachLead {
    let city = target.city.trim();
    let location_rank = rank::location_rank(city, false);
    let signal = match industry_label(&target.industry) {
        Some(industry) => format!("Target watchlist ({industry}) — no open intern posting"),
        None => "Target watchlist — no open intern posting".to_string(),
    };
    OutreachLead {
        id: normalize::compute_lead_id(&target.name, &target.website),
        company: target.name.trim().to_string(),
        website: target.website.trim().to_string(),
        city: city.to_string(),
        location_rank,
        stage_or_batch: company_type_label(&target.company_type).to_string(),
        signal,
        signal_date: today.to_string(),
        signal_score: if matches!(location_rank, 3 | 4) {
            WATCHLIST_REGIONAL_SCORE
        } else {
            WATCHLIST_SCORE
        },
        source: WATCHLIST_SOURCE.to_string(),
        status: "new".to_string(),
        channel: CHANNEL_COMPANY.to_string(),
        ..Default::default()
    }
}

/// Outcome of [`route_watchlist_targets`].
#[derive(Debug, Default)]
pub struct WatchlistRouting {
    /// Every outreach row, existing and routed (unsorted).
    pub leads: Vec<OutreachLead>,
    /// Targets routed this run, new or already listed.
    pub routed: usize,
    /// Routed targets that were not in `outreach.csv` before.
    pub added: usize,
}

/// Merge a Company Outreach lead (`channel = "company"`, `source = "watchlist"`) for each
/// enabled target into `existing`, except for companies that have an open (`new` or `applied`)
/// posting in `postings` and companies already tracked as a startup lead, which are left as
/// they are. Rows already listed keep their status, contacts, brief, dates and notes
/// ([`storage::merge::merge_outreach`]).
pub fn route_watchlist_targets(
    existing: Vec<OutreachLead>,
    targets: &[TargetCompany],
    postings: &[Posting],
    today: &str,
) -> WatchlistRouting {
    let open: HashSet<String> = postings
        .iter()
        .filter(|p| matches!(p.status.as_str(), "new" | "applied"))
        .map(|p| company_tags::company_key(&p.company))
        .collect();
    let mut startup_ids = HashSet::new();
    let mut startup_keys = HashSet::new();
    let mut existing_ids = HashSet::new();
    for lead in &existing {
        existing_ids.insert(lead.id.clone());
        if !lead.is_company_channel() {
            startup_ids.insert(lead.id.clone());
            startup_keys.insert(company_tags::company_key(&lead.company));
        }
    }

    let mut seen = HashSet::new();
    let fresh: Vec<OutreachLead> = targets
        .iter()
        .filter(|t| t.enabled)
        .filter_map(|t| {
            let key = company_tags::company_key(&t.name);
            if key.is_empty() || open.contains(&key) || startup_keys.contains(&key) {
                return None;
            }
            let lead = watchlist_lead(t, today);
            (!startup_ids.contains(&lead.id) && seen.insert(lead.id.clone())).then_some(lead)
        })
        .collect();
    let routed = fresh.len();
    let added = fresh
        .iter()
        .filter(|l| !existing_ids.contains(&l.id))
        .count();
    let leads = if fresh.is_empty() {
        existing
    } else {
        storage::merge::merge_outreach(existing, fresh)
    };
    WatchlistRouting {
        leads,
        routed,
        added,
    }
}

/// Route `targets` into `outreach.csv` (see [`route_watchlist_targets`]), writing it only when a
/// target was routed.
fn write_watchlist_outreach(
    data_dir: &Path,
    targets: &[TargetCompany],
    postings: &[Posting],
    today: &str,
) -> Result<WatchlistRouting> {
    let existing = storage::read_outreach(data_dir)?;
    let mut routing = route_watchlist_targets(existing, targets, postings, today);
    if routing.routed > 0 {
        rank::sort_outreach(&mut routing.leads);
        storage::write_outreach(data_dir, &routing.leads)?;
    }
    Ok(routing)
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

    let sel = ScanSelection::new(&args.sources, &cfg.regional_apis);
    let mut boards = cfg.vc_boards.clone();
    if !sel.getro {
        boards.getro.clear();
    }
    if !sel.consider {
        boards.consider.clear();
    }
    if !sel.ssr {
        boards.ssr.clear();
    }
    let run_vc = !boards.getro.is_empty() || !boards.consider.is_empty() || !boards.ssr.is_empty();
    if !(sel.any_besides_vc() || run_vc) {
        bail!(
            "No scan sources selected. Use {} (VC boards also need entries in [vc_boards]).",
            crate::cli::SCAN_SOURCE_NAMES.join(", ")
        );
    }

    let settings = UserSettings::load_or_default(&data_dir);
    // Decision-1 tags companies and settles broad titles whenever it is available; dedupe asks
    // it only when the settings allow and `--no-llm-dedupe` is off.
    let decision_client = DecisionClient::new(&cfg.ai.decision);
    let decision_opt = decision_client.is_available().then_some(&decision_client);
    let dedupe_decision =
        decision_opt.filter(|_| settings.use_decision_dedupe && !args.no_llm_dedupe);

    let mut pre_warnings: Vec<String> = Vec::new();
    let watchlist = load_watchlist(&data_dir, sel.targets, &mut pre_warnings);
    let tags_by_name = watchlist_tags(&watchlist);
    let keys = regional_keys(&cfg.regional_apis);
    if sources_named(&args.sources) {
        pre_warnings.extend(missing_key_warnings(&sel, &keys, &cfg.regional_apis));
    }
    let cache_dir = cfg.cache_dir();

    let mut source_results = Vec::new();

    let simplify_fut = async {
        if sel.simplify {
            Some(github_lists::fetch_simplify(http).await)
        } else {
            None
        }
    };
    let applyguy_fut = async {
        if sel.applyguy {
            Some(github_lists::fetch_applyguy(http).await)
        } else {
            None
        }
    };
    let vanshb03_fut = async {
        if sel.vanshb03 {
            Some(github_lists::fetch_vanshb03(http).await)
        } else {
            None
        }
    };
    let speedyapply_fut = async {
        if sel.speedyapply {
            Some(github_lists::fetch_speedyapply(http).await)
        } else {
            None
        }
    };
    let jobright_fut = github_lists::fetch_jobright_feeds(http, &sel.jobright_feeds);
    let cyberjobs_fut = async {
        if sel.cyberjobs {
            Some(github_lists::fetch_cyberjobs(http).await)
        } else {
            None
        }
    };
    let zapply_fut = async {
        if sel.zapply {
            Some(github_lists::fetch_zapply(http).await)
        } else {
            None
        }
    };
    let notify_fut = async {
        if sel.notify {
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
    let targets_fut = async {
        if sel.targets {
            Some(targets::fetch_target_companies(http, &watchlist).await)
        } else {
            None
        }
    };
    let usajobs_fut = async {
        if sel.usajobs {
            regional_apis::fetch_usajobs(
                http,
                keys.usajobs_api_key.as_deref(),
                keys.usajobs_email.as_deref(),
            )
            .await
        } else {
            None
        }
    };
    let jooble_fut = async {
        if sel.jooble {
            regional_apis::fetch_jooble(http, keys.jooble_api_key.as_deref()).await
        } else {
            None
        }
    };
    let theirstack_fut = async {
        if sel.theirstack {
            regional_apis::fetch_theirstack(http, keys.theirstack_api_key.as_deref(), &cache_dir)
                .await
        } else {
            None
        }
    };
    let builtin_fut = async {
        if sel.builtin {
            Some(regional_apis::fetch_builtin(http).await)
        } else {
            None
        }
    };

    let (
        r_simp,
        r_ag,
        r_vansh,
        r_speedy,
        r_jobright,
        r_cyber,
        r_zapply,
        r_notify,
        r_vc,
        r_targets,
        r_usajobs,
        r_jooble,
        r_theirstack,
        r_builtin,
    ) = tokio::join!(
        simplify_fut,
        applyguy_fut,
        vanshb03_fut,
        speedyapply_fut,
        jobright_fut,
        cyberjobs_fut,
        zapply_fut,
        notify_fut,
        vc_fut,
        targets_fut,
        usajobs_fut,
        jooble_fut,
        theirstack_fut,
        builtin_fut,
    );

    let mut raw_postings: Vec<RawPosting> = Vec::new();

    for (posts, res) in [r_simp, r_ag, r_vansh, r_speedy]
        .into_iter()
        .flatten()
        .chain(r_jobright)
        .chain([r_cyber, r_zapply, r_notify].into_iter().flatten())
        .chain(
            [r_usajobs, r_jooble, r_theirstack, r_builtin]
                .into_iter()
                .flatten(),
        )
    {
        raw_postings.extend(posts);
        source_results.push(res);
    }
    if let Some(vc_out) = r_vc {
        raw_postings.extend(vc_out.postings);
        source_results.extend(vc_out.results);
    }
    let zero_posting_targets = r_targets.map(|out| {
        raw_postings.extend(out.postings);
        source_results.extend(out.results);
        out.zero_posting_targets
    });

    // Filter raw postings by the tracks enabled in settings.
    let mut fresh_postings: Vec<Posting> = raw_postings
        .iter()
        .filter_map(|raw| {
            filter::filter_posting_with_tracks(raw, &cfg.filters, &settings.enabled_tracks)
                .map(|meta| raw_to_posting(raw, meta, &today_str))
        })
        .collect();

    // Decision-1 settles broad titles ("Engineering Intern"); it may move or drop them. Known
    // company tags go on first, so it hears an engineering firm from a software company.
    company_tags::apply_cached_and_override_tags(
        &mut fresh_postings,
        &settings,
        &tags_by_name,
        &data_dir,
    );
    let role_warnings = filter::refine_ambiguous_role_tracks(
        &mut fresh_postings,
        decision_opt,
        Some(settings.decision_model.as_str()),
        &data_dir,
        &settings.enabled_tracks,
    )
    .await;

    // Count kept postings per source. Before cross-source dedupe each carries its one source.
    let mut kept_by_source: HashMap<&str, usize> = HashMap::new();
    for p in &fresh_postings {
        *kept_by_source.entry(p.sources.as_str()).or_insert(0) += 1;
    }
    for res in &mut source_results {
        res.kept_count = kept_by_source
            .get(res.source_name.trim())
            .copied()
            .unwrap_or(0);
    }

    // Cross-source deduplication
    let mut fresh = dedupe::dedupe_cross_source(fresh_postings);

    // Mark postings already in applications.csv. Uncertain pairs go to Decision-1 when allowed,
    // and to the LLM tie-breaker otherwise or when Decision-1 could not answer them.
    let apps = storage::read_applications(&data_dir)?;
    let extract_cfg = stage_config_for(&cfg.ai, TaskKind::Extract).with_overrides(ai_overrides);
    let llm_opt: Option<&dyn LlmRunner> = if args.no_llm_dedupe {
        None
    } else {
        Some(runner)
    };
    let dedupe_stats = dedupe::dedupe_against_applications_v2(
        &mut fresh,
        &apps,
        dedupe_decision,
        Some(settings.decision_model.as_str()),
        llm_opt,
        &extract_cfg,
        settings.applied_match_level,
        settings.use_decision_dedupe,
    )
    .await;

    // Run drift detection BEFORE merge_postings so drifting (0-result) sources become Partial
    // and never falsely mark existing rows as `closed`.
    let mut baselines = health::load_baselines(&cfg.state_dir());
    let drift_warnings = health::apply_drift_detection(&mut source_results, &mut baselines);
    let _ = health::save_baselines(&cfg.state_dir(), &baselines);

    let (succeeded_sources, failed_sources) = partition_source_outcomes(&source_results);
    let existing = storage::read_postings(&data_dir)?;
    let before = existing.clone();
    let fresh_ids: HashSet<String> = fresh.iter().map(|p| p.id.clone()).collect();
    let mut merged =
        storage::merge::merge_postings(existing, fresh, &succeeded_sources, &failed_sources);
    // Unreviewed rows this scan did not return are judged by today's rules: rejected titles go,
    // the rest are re-tracked, and their broad titles go back to Decision-1 (mostly cached by
    // now). Only a non-target answer removes one; a switched-off track just hides it in the UI.
    // A Decision-1 that just failed is not asked again.
    let mut stale = storage::merge::take_stale_unreviewed_postings(&mut merged, &fresh_ids);
    let all_tracks: Vec<String> = filter::RoleTrack::ALL
        .iter()
        .map(|t| t.as_str().to_string())
        .collect();
    let stale_role_warnings = filter::refine_ambiguous_role_tracks(
        &mut stale,
        decision_opt.filter(|_| role_warnings.is_empty()),
        Some(settings.decision_model.as_str()),
        &data_dir,
        &all_tracks,
    )
    .await;
    merged.append(&mut stale);
    // Tag every row, old ones included. `company_tags.json` keeps each answer, so after the
    // first scan only companies never seen before reach Decision-1.
    let tag_warnings = company_tags::classify_postings_companies(
        &mut merged,
        &settings,
        &tags_by_name,
        decision_opt,
        &data_dir,
    )
    .await;
    rank::sort_postings(&mut merged);

    storage::write_postings(&data_dir, &merged)?;
    let deltas = storage::merge::compute_posting_deltas(&before, &merged);

    // Watchlist employers whose boards show no internships go to Company Outreach, unless they
    // have an open posting from another source.
    let watchlist_routing = match &zero_posting_targets {
        Some(zero) => Some(write_watchlist_outreach(
            &data_dir, zero, &merged, &today_str,
        )?),
        None => None,
    };

    let new_count = merged.iter().filter(|p| p.status == "new").count();
    let applied_count = merged.iter().filter(|p| p.status == "applied").count();
    let closed_count = merged.iter().filter(|p| p.status == "closed").count();

    // The closure anomaly goes first so it leads the terminal list and the UI banner.
    let mut extra_warnings: Vec<String> = health::closure_anomaly_warning("scan", &deltas)
        .into_iter()
        .collect();
    extra_warnings.extend(drift_warnings);
    extra_warnings.extend(pre_warnings);
    extra_warnings.extend(role_warnings);
    for w in stale_role_warnings {
        // An unreadable cache fails both passes the same way.
        if !extra_warnings.contains(&w) {
            extra_warnings.push(w);
        }
    }
    extra_warnings.extend(dedupe_stats.warnings);
    extra_warnings.extend(tag_warnings);
    for s in &source_results {
        for w in &s.warnings {
            if !extra_warnings.contains(w) {
                extra_warnings.push(w.clone());
            }
        }
    }

    let watchlist_summary = watchlist_routing
        .map(|r| {
            format!(
                " Watchlist: {} employer(s) without open intern postings in outreach.csv ({} new).",
                r.routed, r.added
            )
        })
        .unwrap_or_default();
    let summary = format!(
        "This scan: {}. postings.csv: {} total ({} new, {} applied, {} closed; dedupe exact={}, decision_checked={}, decision_same={}, llm_checked={}, llm_same={}, broad_matches={}).{}",
        deltas.summary_line(),
        merged.len(),
        new_count,
        applied_count,
        closed_count,
        dedupe_stats.exact_matches,
        dedupe_stats.decision_pairs_checked,
        dedupe_stats.decision_same_role,
        dedupe_stats.llm_pairs_checked,
        dedupe_stats.llm_same_role,
        dedupe_stats.broad_match_ids.len(),
        watchlist_summary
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
    // Outreach-only watchlist employers (no ATS board to scan) need no fetch, so discovery
    // routes them from `targets.json` too. Naming `targets` seeds the file on first use.
    let targets_named = sources_named(&args.sources) && source_enabled(&args.sources, &["targets"]);
    let run_targets = targets_named
        || (!sources_named(&args.sources)
            && cfg.regional_apis.enable_targets
            && targets::targets_path(&data_dir).exists());
    if !(run_sec || run_rss || run_yc || run_hn || targets_named) {
        bail!("No discovery sources selected. Use sec, rss, yc, hn or targets.");
    }
    let settings = UserSettings::load_or_default(&data_dir);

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

    let routed_posts: Vec<Posting> = routed_intern_postings
        .iter()
        .filter_map(|raw| {
            filter::filter_posting_with_tracks(raw, &cfg.filters, &settings.enabled_tracks)
                .map(|meta| raw_to_posting(raw, meta, &today_str))
        })
        .collect();
    let watchlist = if run_targets || !routed_posts.is_empty() {
        load_watchlist(&data_dir, targets_named, &mut extra_warnings)
    } else {
        Vec::new()
    };

    // Route any discovered explicit intern postings (HN / YC) into postings.csv first, so the
    // watchlist below sees them as open postings.
    let mut routed_kept = 0usize;
    let mut posting_deltas = None;
    let mut current_postings: Option<Vec<Posting>> = None;
    if !routed_posts.is_empty() {
        let mut routed_posts = dedupe::dedupe_cross_source(routed_posts);
        let apps = storage::read_applications(&data_dir)?;
        // Deterministic levels only: discovery never calls Decision-1 or the LLM for dedupe.
        let _ = dedupe::dedupe_against_applications_v2(
            &mut routed_posts,
            &apps,
            None,
            None,
            None,
            &extract_cfg,
            settings.applied_match_level,
            false,
        )
        .await;
        routed_kept = routed_posts.len();
        let existing_posts = storage::read_postings(&data_dir)?;
        let before_posts = existing_posts.clone();
        let empty_ok = HashSet::new();
        let empty_fail = HashSet::new();
        let mut merged_posts =
            storage::merge::merge_postings(existing_posts, routed_posts, &empty_ok, &empty_fail);
        // Overrides, watchlist, curated and cached tags only; the next scan classifies the rest.
        company_tags::apply_cached_and_override_tags(
            &mut merged_posts,
            &settings,
            &watchlist_tags(&watchlist),
            &data_dir,
        );
        rank::sort_postings(&mut merged_posts);
        storage::write_postings(&data_dir, &merged_posts)?;
        posting_deltas = Some(storage::merge::compute_posting_deltas(
            &before_posts,
            &merged_posts,
        ));
        current_postings = Some(merged_posts);
    }

    // Startup leads merge first. Existing rows, `channel = "company"` ones included, keep their
    // status, contacts, brief and notes; only rows found again are refreshed.
    let existing = storage::read_outreach(&data_dir)?;
    let mut merged = storage::merge::merge_outreach(existing, fresh_leads);
    let mut watchlist_routing = None;
    if run_targets {
        let postings = match current_postings {
            Some(p) => p,
            None => storage::read_postings(&data_dir)?,
        };
        let outreach_only: Vec<TargetCompany> = watchlist
            .iter()
            .filter(|t| t.enabled && !t.has_board())
            .cloned()
            .collect();
        let routing = route_watchlist_targets(merged, &outreach_only, &postings, &today_str);
        merged = routing.leads;
        watchlist_routing = Some((routing.routed, routing.added));
    }
    rank::sort_outreach(&mut merged);
    storage::write_outreach(&data_dir, &merged)?;

    let new_leads = merged.iter().filter(|l| l.status == "new").count();
    let go_leads = merged.iter().filter(|l| l.status == "go").count();
    let routed_changes = posting_deltas
        .as_ref()
        .map(|d| format!(" ({})", d.summary_line()))
        .unwrap_or_default();
    let watchlist_summary = watchlist_routing
        .map(|(routed, added)| {
            format!(" Watchlist: {routed} outreach-only employer(s) in outreach.csv ({added} new).")
        })
        .unwrap_or_default();
    let summary = format!(
        "outreach.csv updated: {} total ({} new, {} go); routed {} intern postings to postings.csv{}.{}",
        merged.len(),
        new_leads,
        go_leads,
        routed_kept,
        routed_changes,
        watchlist_summary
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

#[cfg(test)]
mod tests {
    use super::*;

    fn list(names: &[&str]) -> Option<Vec<String>> {
        Some(names.iter().map(|s| s.to_string()).collect())
    }

    fn regional(enable_targets: bool, enable_builtin: bool) -> RegionalApisConfig {
        RegionalApisConfig {
            enable_targets,
            enable_builtin,
            ..Default::default()
        }
    }

    /// `[targets, usajobs, jooble, theirstack, builtin]`.
    fn new_sources(sel: &ScanSelection) -> [bool; 5] {
        [
            sel.targets,
            sel.usajobs,
            sel.jooble,
            sel.theirstack,
            sel.builtin,
        ]
    }

    fn any_github_list(sel: &ScanSelection) -> bool {
        sel.simplify
            || sel.applyguy
            || sel.vanshb03
            || sel.speedyapply
            || sel.cyberjobs
            || sel.zapply
            || sel.notify
            || !sel.jobright_feeds.is_empty()
    }

    #[test]
    fn default_scan_runs_every_source_and_follows_the_regional_toggles() {
        for sources in [None, Some(Vec::new())] {
            let sel = ScanSelection::new(&sources, &regional(true, true));
            assert_eq!(new_sources(&sel), [true; 5]);
            assert!(sel.simplify && sel.zapply && sel.getro && sel.consider && sel.ssr);
            assert_eq!(sel.jobright_feeds.len(), github_lists::JOBRIGHT_FEEDS.len());

            // The keyed searches stay selected: they skip themselves without a key.
            let sel = ScanSelection::new(&sources, &regional(false, false));
            assert_eq!(new_sources(&sel), [false, true, true, true, false]);
            assert!(any_github_list(&sel) && sel.getro);
        }
    }

    #[test]
    fn targets_and_regional_sources_select_by_name_and_group() {
        let on = regional(true, true);
        for name in ["targets", "ats", "TARGETS"] {
            let sel = ScanSelection::new(&list(&[name]), &on);
            assert_eq!(
                new_sources(&sel),
                [true, false, false, false, false],
                "{name}"
            );
            assert!(!any_github_list(&sel) && !sel.getro && !sel.consider && !sel.ssr);
        }

        let sel = ScanSelection::new(&list(&["regional"]), &on);
        assert_eq!(new_sources(&sel), [false, true, true, true, true]);
        assert!(!any_github_list(&sel) && !sel.getro);

        for (name, expected) in [
            ("usajobs", [false, true, false, false, false]),
            ("jooble", [false, false, true, false, false]),
            ("theirstack", [false, false, false, true, false]),
            ("builtin", [false, false, false, false, true]),
        ] {
            let sel = ScanSelection::new(&list(&[name]), &on);
            assert_eq!(new_sources(&sel), expected, "{name}");
            assert!(!any_github_list(&sel), "{name}");
        }

        // Old names select none of the new sources.
        let sel = ScanSelection::new(&list(&["github", "vc"]), &on);
        assert_eq!(new_sources(&sel), [false; 5]);
        assert!(any_github_list(&sel) && sel.getro);

        let sel = ScanSelection::new(&list(&["simplify", "targets", "jooble"]), &on);
        assert_eq!(new_sources(&sel), [true, false, true, false, false]);
        assert!(sel.simplify && !sel.applyguy && sel.jobright_feeds.is_empty());
    }

    #[test]
    fn naming_a_disabled_source_runs_it_but_the_regional_group_does_not() {
        let off = regional(false, false);
        let sel = ScanSelection::new(&list(&["targets"]), &off);
        assert!(sel.targets);
        let sel = ScanSelection::new(&list(&["builtin"]), &off);
        assert!(sel.builtin);
        let sel = ScanSelection::new(&list(&["regional"]), &off);
        assert_eq!(new_sources(&sel), [false, true, true, true, false]);
        let sel = ScanSelection::new(&list(&["regional", "builtin"]), &off);
        assert_eq!(new_sources(&sel), [false, true, true, true, true]);
    }

    #[test]
    fn explicitly_requested_searches_without_keys_name_the_missing_variables() {
        let cfg = RegionalApisConfig {
            jooble_api_key_env: "MY_JOOBLE".into(),
            ..Default::default()
        };
        let sel = ScanSelection::new(&list(&["regional"]), &cfg);
        let warnings = missing_key_warnings(&sel, &RegionalApiKeys::default(), &cfg);
        assert_eq!(warnings.len(), 3);
        assert!(warnings[0].contains("USAJOBS_API_KEY") && warnings[0].contains("USAJOBS_EMAIL"));
        assert!(warnings[1].contains("MY_JOOBLE"));
        assert!(warnings[2].contains("THEIRSTACK_API_KEY"));

        // USAJobs needs both its key and the email; the others need only their key.
        let keys = RegionalApiKeys {
            usajobs_api_key: Some("k".into()),
            usajobs_email: None,
            jooble_api_key: Some("k".into()),
            theirstack_api_key: Some("k".into()),
        };
        let warnings = missing_key_warnings(&sel, &keys, &cfg);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].starts_with("usajobs skipped"));

        let sel = ScanSelection::new(&list(&["targets"]), &cfg);
        assert!(missing_key_warnings(&sel, &RegionalApiKeys::default(), &cfg).is_empty());
    }

    fn target(name: &str, city: &str, industry: &str) -> TargetCompany {
        TargetCompany {
            name: name.into(),
            ats: String::new(),
            board: String::new(),
            website: format!("{}.test", name.to_lowercase().replace(' ', "")),
            city: city.into(),
            company_type: "fortune_500_enterprise".into(),
            industry: industry.into(),
            enabled: true,
        }
    }

    fn posting(company: &str, status: &str) -> Posting {
        Posting {
            id: format!("{company}-{status}"),
            company: company.into(),
            title: "Software Engineer Intern".into(),
            sources: "simplify".into(),
            status: status.into(),
            ..Default::default()
        }
    }

    #[test]
    fn watchlist_leads_are_company_channel_and_rank_regional_employers_first() {
        let lead = watchlist_lead(
            &target("Gateway Bank", "St. Louis, MO", "banking_fintech"),
            "2026-12-30",
        );
        assert_eq!(
            lead,
            OutreachLead {
                id: normalize::compute_lead_id("Gateway Bank", "gatewaybank.test"),
                company: "Gateway Bank".into(),
                website: "gatewaybank.test".into(),
                city: "St. Louis, MO".into(),
                location_rank: 3,
                stage_or_batch: "Fortune 500 / enterprise".into(),
                signal: "Target watchlist (banking / fintech) — no open intern posting".into(),
                signal_date: "2026-12-30".into(),
                signal_score: WATCHLIST_REGIONAL_SCORE,
                source: "watchlist".into(),
                status: "new".into(),
                channel: "company".into(),
                ..Default::default()
            }
        );
        assert!(lead.is_company_channel());

        let chicago = watchlist_lead(&target("Lakefront", "Chicago, IL", "other"), "d");
        assert_eq!(
            (chicago.location_rank, chicago.signal_score),
            (4, WATCHLIST_REGIONAL_SCORE)
        );
        assert_eq!(chicago.signal, "Target watchlist — no open intern posting");
        let elsewhere = watchlist_lead(&target("Hill Country", "Austin, TX", "defense"), "d");
        assert_eq!(
            (elsewhere.location_rank, elsewhere.signal_score),
            (6, WATCHLIST_SCORE)
        );
    }

    #[test]
    fn zero_posting_targets_route_without_clobbering_existing_leads() {
        let today = "2026-12-30";
        let startup = OutreachLead {
            id: normalize::compute_lead_id("Tiny Robots", "tinyrobots.test"),
            company: "Tiny Robots".into(),
            website: "tinyrobots.test".into(),
            signal: "YC W27".into(),
            signal_score: 88.0,
            source: "yc".into(),
            status: "go".into(),
            contact_name: "Founder Person".into(),
            email: "founder@tinyrobots.test".into(),
            ..Default::default()
        };
        // A watchlist employer already tracked as a startup lead stays exactly as it is.
        let startup_on_watchlist = OutreachLead {
            id: normalize::compute_lead_id("Centene", "centene.test"),
            company: "Centene".into(),
            source: "rss".into(),
            status: "skip".into(),
            notes: "not now".into(),
            ..Default::default()
        };
        let mut contacted = watchlist_lead(
            &target("Prairie Health", "Kansas City, MO", "healthcare_biotech"),
            "2026-12-01",
        );
        contacted.status = "sent".into();
        contacted.contact_name = "Engineering Manager".into();
        contacted.contact_title = "Engineering Manager".into();
        contacted.email = "em@prairiehealth.test".into();
        contacted.email_confidence = "high".into();
        contacted.linkedin = "https://linkedin.example/in/em".into();
        contacted.brief_path = "outreach/prairie-health.md".into();
        contacted.sent_date = "2026-12-02".into();
        contacted.follow_up_date = "2026-12-09".into();
        contacted.notes = "Replied, follow up in January".into();
        let existing = vec![
            startup.clone(),
            startup_on_watchlist.clone(),
            contacted.clone(),
        ];

        let mut disabled = target("Dormant Co", "St. Louis, MO", "other");
        disabled.enabled = false;
        let targets = vec![
            target("Prairie Health", "Kansas City, MO", "healthcare_biotech"),
            target("Gateway Bank", "St. Louis, MO", "banking_fintech"),
            target("Gateway Bank", "St. Louis, MO", "banking_fintech"),
            target("Open Roles Inc", "Chicago, IL", "b2b_saas"),
            target("Applied Already", "Chicago, IL", "b2b_saas"),
            target("Closed Roles", "Austin, TX", "defense"),
            target("Centene", "St. Louis, MO", "healthcare_biotech"),
            disabled,
        ];
        let postings = vec![
            posting("Open Roles Inc", "new"),
            posting("Applied Already", "applied"),
            posting("Closed Roles", "closed"),
            posting("Closed Roles", "skipped"),
        ];

        let routing = route_watchlist_targets(existing, &targets, &postings, today);
        assert_eq!((routing.routed, routing.added), (3, 2));
        let by_company: HashMap<&str, &OutreachLead> = routing
            .leads
            .iter()
            .map(|l| (l.company.as_str(), l))
            .collect();
        assert_eq!(routing.leads.len(), 5);
        assert_eq!(by_company["Tiny Robots"], &startup);
        assert_eq!(by_company["Centene"], &startup_on_watchlist);
        for absent in ["Open Roles Inc", "Applied Already", "Dormant Co"] {
            assert!(!by_company.contains_key(absent), "{absent}");
        }

        // Every user edit survives; only the signal is refreshed.
        let refreshed = by_company["Prairie Health"];
        assert_eq!(
            refreshed,
            &OutreachLead {
                signal_date: today.into(),
                ..contacted
            }
        );

        for name in ["Gateway Bank", "Closed Roles"] {
            let lead = by_company[name];
            assert!(lead.is_company_channel(), "{name}");
            assert_eq!(lead.source, "watchlist");
            assert_eq!(lead.status, "new");
            assert_eq!(lead.signal_date, today);
        }

        // A second pass changes nothing.
        let again = route_watchlist_targets(routing.leads.clone(), &targets, &postings, today);
        assert_eq!((again.routed, again.added), (3, 0));
        let mut first = routing.leads;
        let mut second = again.leads;
        rank::sort_outreach(&mut first);
        rank::sort_outreach(&mut second);
        assert_eq!(first, second);
    }

    #[test]
    fn nothing_to_route_returns_the_existing_rows_untouched() {
        let existing = vec![OutreachLead {
            id: "a".into(),
            company: "Alpha".into(),
            status: "drafted".into(),
            ..Default::default()
        }];
        let routing = route_watchlist_targets(
            existing.clone(),
            &[target("Busy Co", "St. Louis, MO", "other")],
            &[posting("Busy Co", "new")],
            "2026-12-30",
        );
        assert_eq!((routing.routed, routing.added), (0, 0));
        assert_eq!(routing.leads, existing);
    }

    #[test]
    fn watchlist_loads_without_seeding_unless_targets_run() {
        let dir = tempfile::tempdir().unwrap();
        let mut warnings = Vec::new();
        let tags_only = load_watchlist(dir.path(), false, &mut warnings);
        assert_eq!(tags_only, targets::default_target_companies());
        assert!(!targets::targets_path(dir.path()).exists());

        let mine = vec![target("Only Mine", "St. Louis, MO", "defense")];
        targets::save_targets(dir.path(), &mine).unwrap();
        assert_eq!(load_watchlist(dir.path(), false, &mut warnings), mine);
        assert!(warnings.is_empty());

        let tags = watchlist_tags(&mine);
        assert_eq!(
            tags.get("Only Mine"),
            Some(&("fortune_500_enterprise".to_string(), "defense".to_string()))
        );

        let fresh = tempfile::tempdir().unwrap();
        let seeded = load_watchlist(fresh.path(), true, &mut warnings);
        assert_eq!(seeded, targets::default_target_companies());
        assert!(targets::targets_path(fresh.path()).exists());

        std::fs::write(targets::targets_path(dir.path()), "{ not json").unwrap();
        for seed in [false, true] {
            assert!(load_watchlist(dir.path(), seed, &mut warnings).is_empty());
        }
        assert_eq!(warnings.len(), 2);
        assert!(warnings[0].starts_with("targets:"));
        assert_eq!(
            std::fs::read_to_string(targets::targets_path(dir.path())).unwrap(),
            "{ not json"
        );
    }
}
