use crate::models::{OutreachLead, Posting, RunDeltas};
use std::collections::{HashMap, HashSet};

/// Sticky posting statuses that scans must NEVER overwrite.
pub fn is_sticky_posting_status(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "applied" | "skipped"
    )
}

/// Rows nobody has reviewed yet: `new`, or blank (which the UI shows as `new`).
pub fn is_unreviewed_posting_status(status: &str) -> bool {
    matches!(status_key(status).as_str(), "" | "new")
}

/// Sticky outreach statuses that discovery must NEVER reset to `new`.
pub fn is_sticky_outreach_status(status: &str) -> bool {
    !matches!(status.trim().to_ascii_lowercase().as_str(), "" | "new")
}

/// Search-result sources that return a capped slice of matches rather than an employer's whole
/// list: USAJobs, Jooble (top results per query), TheirStack (one capped daily search) and
/// Built In (first few pages).
const REGIONAL_SEARCH_SOURCES: [&str; 4] = ["usajobs", "jooble", "theirstack", "builtin"];

/// Rolling-window sources that only keep the newest slice of rows: every Jobright list
/// (`jobright`, `jobright_data`, ...) keeps ~100 rows, Zapply keeps 100 rows under two weeks
/// old per section, and the regional searches ([`REGIONAL_SEARCH_SOURCES`]) return capped
/// result pages. Dropping off such a feed is not evidence that the job has closed.
fn is_rolling_window_source(source: &str) -> bool {
    let source = source.trim().to_ascii_lowercase();
    source.starts_with("jobright")
        || source == "zapply"
        || REGIONAL_SEARCH_SOURCES.contains(&source.as_str())
}

/// Merge newly scanned postings into existing `postings.csv` rows while preserving state:
/// - New posting -> `status = new` (or `applied` if dedupe already marked it `applied`).
/// - Existing `applied` / `skipped` -> sticky forever; user `notes` and `first_seen` preserved.
/// - Existing `new` posting absent from fresh scan -> marked `closed` ONLY IF **all** non-rolling
///   active sources listed on that posting succeeded during this scan (and at least one such
///   source exists).
/// - Safety guard: if any active source that previously reported a posting errored or was skipped in
///   this scan, that posting is NEVER falsely marked `closed`.
pub fn merge_postings(
    existing: Vec<Posting>,
    fresh: Vec<Posting>,
    succeeded_sources: &HashSet<String>,
    failed_sources: &HashSet<String>,
) -> Vec<Posting> {
    let mut by_id: HashMap<String, Posting> = HashMap::new();
    for mut p in existing {
        crate::pipeline::normalize::migrate_posting_id(
            &mut p.id,
            &p.company,
            &p.title,
            &p.locations,
            &p.url,
        );
        if p.role_track.trim().is_empty() {
            p.role_track = crate::pipeline::filter::infer_role_track(&p.title)
                .as_str()
                .to_string();
        }
        if let Some(prev) = by_id.get(&p.id) {
            p = merge_duplicate_saved_posting(prev, p);
        }
        by_id.insert(p.id.clone(), p);
    }

    let mut seen_ids: HashSet<String> = HashSet::new();

    for mut incoming in fresh {
        seen_ids.insert(incoming.id.clone());
        if let Some(prev) = by_id.get(&incoming.id) {
            // Preserve first_seen & notes
            if !prev.first_seen.is_empty() {
                incoming.first_seen = prev.first_seen.clone();
            }
            if !prev.notes.is_empty() && incoming.notes.is_empty() {
                incoming.notes = prev.notes.clone();
            }
            // Company tags: a fresh classification wins, an earlier one fills a gap.
            if incoming.company_type.trim().is_empty() {
                incoming.company_type = prev.company_type.clone();
            }
            if incoming.industry.trim().is_empty() {
                incoming.industry = prev.industry.clone();
            }
            // Sticky status preservation
            if is_sticky_posting_status(&prev.status) {
                incoming.status = prev.status.clone();
            } else if prev.status == "closed" && incoming.status == "new" {
                // Re-opened role!
                incoming.status = "new".to_string();
            }
            // Merge sources union
            incoming.sources = merge_semicolon_list(&prev.sources, &incoming.sources);
        }
        by_id.insert(incoming.id.clone(), incoming);
    }

    // Check vanished postings
    for (id, posting) in by_id.iter_mut() {
        if seen_ids.contains(id) {
            continue;
        }
        if is_sticky_posting_status(&posting.status) || posting.status == "closed" {
            continue;
        }
        // Retired direct boards and rolling-window feeds (e.g., jobright) remain in provenance,
        // but missing from them alone is not evidence of closure. Mixed rows follow their other
        // live full-list feeds.
        let posting_sources: Vec<String> = posting
            .sources
            .split(';')
            .map(|s| s.trim().to_string())
            .filter(|s| {
                !s.is_empty()
                    && !is_rolling_window_source(s)
                    && (!s.starts_with("ats:")
                        || succeeded_sources.contains(s)
                        || failed_sources.contains(s))
            })
            .collect();

        if posting_sources.is_empty() {
            continue;
        }

        // Only mark closed if EVERY active source that reported this posting ran AND succeeded (none failed/skipped)
        let all_sources_succeeded = posting_sources
            .iter()
            .all(|src| succeeded_sources.contains(src) && !failed_sources.contains(src));

        if all_sources_succeeded {
            posting.status = "closed".to_string();
        }
    }

    by_id.into_values().collect()
}

/// Remove from the merged rows every unreviewed one this scan did not return (`fresh_ids` holds
/// the ids it did) and return those the current title rules still keep, with their track and
/// tier recomputed ([`reclassify_saved_title`](crate::pipeline::filter::reclassify_saved_title));
/// the rest are dropped.
///
/// Rolling-window feeds never close a row and [`merge_postings`] keeps a saved track, so without
/// this such a row keeps the track an older rule gave it, even once today's rules reject it.
/// `applied`, `skipped` and `closed` rows stay in `postings`, untouched. The caller puts the
/// returned rows back, after asking Decision-1 about their broad titles.
pub fn take_stale_unreviewed_postings(
    postings: &mut Vec<Posting>,
    fresh_ids: &HashSet<String>,
) -> Vec<Posting> {
    let (stale, kept): (Vec<Posting>, Vec<Posting>) = std::mem::take(postings)
        .into_iter()
        .partition(|p| is_unreviewed_posting_status(&p.status) && !fresh_ids.contains(&p.id));
    *postings = kept;
    stale
        .into_iter()
        .filter_map(|mut p| {
            let (tier, track) = crate::pipeline::filter::reclassify_saved_title(&p.title)?;
            p.role_tier = tier;
            p.role_track = track.as_str().to_string();
            Some(p)
        })
        .collect()
}

/// Compare `postings.csv` rows from before a merge (`before`, as read from disk) with the rows
/// the merge produced (`after`) and count exactly what changed. Rows are matched by id, after
/// applying the same id migration `merge_postings` applies. `sample_closed` follows the order
/// of `after`, so pass the sorted rows to sample the highest-ranked closures first.
pub fn compute_posting_deltas(before: &[Posting], after: &[Posting]) -> RunDeltas {
    let mut before_status: HashMap<String, String> = HashMap::with_capacity(before.len());
    for p in before {
        let mut id = p.id.clone();
        crate::pipeline::normalize::migrate_posting_id(
            &mut id,
            &p.company,
            &p.title,
            &p.locations,
            &p.url,
        );
        let status = status_key(&p.status);
        before_status
            .entry(id)
            .and_modify(|prev| {
                if posting_status_priority(&status) > posting_status_priority(prev) {
                    *prev = status.clone();
                }
            })
            .or_insert(status);
    }

    let mut deltas = RunDeltas::default();
    let after_ids: HashSet<&str> = after.iter().map(|p| p.id.as_str()).collect();
    deltas.dropped = before_status
        .keys()
        .filter(|id| !after_ids.contains(id.as_str()))
        .count();
    for p in after {
        let now = status_key(&p.status);
        let Some(prev) = before_status.get(&p.id) else {
            deltas.added_new += 1;
            let track = match p.role_track.trim() {
                "" => "unclassified",
                t => t,
            };
            *deltas.new_by_track.entry(track.to_string()).or_insert(0) += 1;
            if now == "applied" {
                deltas.newly_applied += 1;
            }
            continue;
        };
        if now == "applied" && prev != "applied" {
            deltas.newly_applied += 1;
        }
        if prev == "closed" && now == "new" {
            deltas.reopened += 1;
        }
        if now == "closed" && prev != "closed" {
            deltas.newly_closed += 1;
            for src in p.sources.split(';').map(str::trim) {
                if !src.is_empty() && !is_rolling_window_source(src) {
                    *deltas.closed_by_source.entry(src.to_string()).or_insert(0) += 1;
                }
            }
            if deltas.sample_closed.len() < RunDeltas::SAMPLE_CLOSED_LIMIT {
                deltas
                    .sample_closed
                    .push(format!("{} — {} ({})", p.company, p.title, p.sources));
            }
        }
    }
    deltas
}

fn status_key(status: &str) -> String {
    status.trim().to_ascii_lowercase()
}

fn posting_status_priority(status: &str) -> u8 {
    match status_key(status).as_str() {
        "applied" => 3,
        "skipped" => 2,
        "" | "new" => 1,
        _ => 0,
    }
}

/// Collapse two saved rows that migrated to the same posting ID (e.g. legacy Jooble URL-hash
/// or Workday casing/location duplicates from earlier scans), keeping the higher-priority status,
/// richer location/season metadata, earliest `first_seen`, notes, tags, and combined source list.
fn merge_duplicate_saved_posting(prev: &Posting, next: Posting) -> Posting {
    let prev_prio = posting_status_priority(&prev.status);
    let next_prio = posting_status_priority(&next.status);
    let (mut base, other) = if next_prio > prev_prio
        || (next_prio == prev_prio
            && (next.location_rank, next.role_tier) < (prev.location_rank, prev.role_tier))
    {
        (next, prev.clone())
    } else {
        (prev.clone(), next)
    };

    base.role_tier = base.role_tier.min(other.role_tier);
    if base.role_track.trim().is_empty() || base.role_track == "swe" {
        let other_track = other.role_track.trim();
        if !other_track.is_empty() && (base.role_track.trim().is_empty() || other_track != "swe") {
            base.role_track = other_track.to_string();
        }
    }
    base.locations = crate::pipeline::normalize::normalize_location_list(&[
        base.locations.clone(),
        other.locations.clone(),
    ]);
    base.location_rank = base.location_rank.min(other.location_rank);
    base.remote = base.remote || other.remote;

    let seasons = merge_semicolon_list(&base.seasons, &other.seasons);
    let concrete: Vec<&str> = seasons
        .split("; ")
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("unspecified"))
        .collect();
    base.seasons = if concrete.is_empty() {
        seasons
    } else {
        concrete.join("; ")
    };

    if !other.first_seen.is_empty()
        && (base.first_seen.is_empty() || other.first_seen < base.first_seen)
    {
        base.first_seen = other.first_seen.clone();
    }
    if !other.posted.trim().is_empty()
        && (base.posted.trim().is_empty() || other.posted > base.posted)
    {
        base.posted = other.posted.clone();
    }
    if !other.updated.trim().is_empty()
        && (base.updated.trim().is_empty() || other.updated > base.updated)
    {
        base.updated = other.updated.clone();
    }
    if base.notes.trim().is_empty() {
        base.notes = other.notes.clone();
    } else if !other.notes.trim().is_empty() && !base.notes.contains(other.notes.trim()) {
        base.notes = format!("{}; {}", base.notes.trim(), other.notes.trim());
    }
    if base.company_type.trim().is_empty() {
        base.company_type = other.company_type.clone();
    }
    if base.industry.trim().is_empty() {
        base.industry = other.industry.clone();
    }
    if base.url.trim().is_empty() {
        base.url = other.url.clone();
    }
    if base.ats.trim().is_empty() {
        base.ats = other.ats.clone();
    }
    base.sources = merge_semicolon_list(&base.sources, &other.sources);
    base
}

/// Merge newly discovered startup leads into existing `outreach.csv` rows while preserving
/// user statuses, enriched contacts, brief paths, dates, and notes.
pub fn merge_outreach(existing: Vec<OutreachLead>, fresh: Vec<OutreachLead>) -> Vec<OutreachLead> {
    let mut by_id: HashMap<String, OutreachLead> = HashMap::new();
    for mut lead in existing {
        // Older exports used the offering size to guess a stage without a label.
        if lead.source == "sec_form_d" && lead.stage_or_batch.ends_with(" (Form D)") {
            lead.stage_or_batch = lead
                .stage_or_batch
                .replace(" (Form D)", " (estimated from Form D)");
        }
        by_id.insert(lead.id.clone(), lead);
    }

    for mut incoming in fresh {
        if let Some(prev) = by_id.get(&incoming.id) {
            if is_sticky_outreach_status(&prev.status) {
                incoming.status = prev.status.clone();
            }
            // Preserve enriched / user-populated fields if already set
            if !prev.website.is_empty() && incoming.website.is_empty() {
                incoming.website = prev.website.clone();
            }
            if !prev.city.is_empty() && incoming.city.is_empty() {
                incoming.city = prev.city.clone();
                incoming.location_rank = prev.location_rank;
            }
            if !prev.stage_or_batch.is_empty() && incoming.stage_or_batch.is_empty() {
                incoming.stage_or_batch = prev.stage_or_batch.clone();
            }
            if !prev.team_size.is_empty() && incoming.team_size.is_empty() {
                incoming.team_size = prev.team_size.clone();
            }
            if !prev.yc_slug.is_empty() && incoming.yc_slug.is_empty() {
                incoming.yc_slug = prev.yc_slug.clone();
            }
            if !prev.contact_name.is_empty() {
                if !crate::contacts::names_match(&prev.contact_name, &incoming.contact_name) {
                    // Do not combine one person's name with another's accounts.
                    incoming.contact_title.clear();
                    incoming.email.clear();
                    incoming.email_confidence.clear();
                    incoming.linkedin.clear();
                    incoming.x.clear();
                }
                incoming.contact_name = prev.contact_name.clone();
            }
            if !prev.contact_title.is_empty() {
                incoming.contact_title = prev.contact_title.clone();
            }
            if !prev.email.is_empty() {
                incoming.email = prev.email.clone();
                incoming.email_confidence = prev.email_confidence.clone();
            }
            if !prev.linkedin.is_empty() {
                incoming.linkedin = prev.linkedin.clone();
            }
            if !prev.x.is_empty() {
                incoming.x = prev.x.clone();
            }
            if !prev.brief_path.is_empty() {
                incoming.brief_path = prev.brief_path.clone();
            }
            if !prev.sent_date.is_empty() {
                incoming.sent_date = prev.sent_date.clone();
            }
            if !prev.follow_up_date.is_empty() {
                incoming.follow_up_date = prev.follow_up_date.clone();
            }
            if !prev.notes.is_empty() {
                incoming.notes = prev.notes.clone();
            }
            // A lead once marked `company` (by the user or a company source) stays so when a
            // startup source finds it again.
            if prev.is_company_channel() {
                incoming.channel = prev.channel.clone();
            }
            incoming.channel = crate::models::normalize_outreach_channel(&incoming.channel).into();
            // Refresh recurring signals, including downward corrections and decay.
            let same_event = prev.signal_date == incoming.signal_date
                && (prev.signal == incoming.signal || prev.source == incoming.source);
            incoming.source = merge_semicolon_list(&prev.source, &incoming.source);
            if !same_event
                && prev.signal_score > incoming.signal_score
                && prev.signal_date >= incoming.signal_date
            {
                incoming.signal_score = prev.signal_score;
                incoming.signal = prev.signal.clone();
                incoming.signal_date = prev.signal_date.clone();
            }
        }
        by_id.insert(incoming.id.clone(), incoming);
    }

    by_id.into_values().collect()
}

pub fn merge_semicolon_list(a: &str, b: &str) -> String {
    let mut seen: Vec<String> = Vec::new();
    for item in a.split(';').chain(b.split(';')) {
        let trimmed = item.trim();
        if !trimmed.is_empty() && !seen.iter().any(|x| x.eq_ignore_ascii_case(trimmed)) {
            seen.push(trimmed.to_string());
        }
    }
    seen.join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn mk_posting(id: &str, sources: &str, status: &str) -> Posting {
        Posting {
            id: id.into(),
            company: "Acme".into(),
            title: "Software Engineer Intern".into(),
            sources: sources.into(),
            status: status.into(),
            first_seen: "2026-12-01".into(),
            ..Default::default()
        }
    }

    #[test]
    fn company_tags_and_outreach_channel_survive_rescans() {
        let tagged = Posting {
            company_type: "fortune_500_enterprise".into(),
            industry: "aerospace".into(),
            ..mk_posting("p1", "simplify", "new")
        };
        let untagged_rescan = mk_posting("p1", "simplify", "new");
        let merged = merge_postings(
            vec![tagged.clone()],
            vec![untagged_rescan],
            &HashSet::new(),
            &HashSet::new(),
        );
        assert_eq!(merged[0].company_type, "fortune_500_enterprise");
        assert_eq!(merged[0].industry, "aerospace");

        let retagged = Posting {
            company_type: "big_tech_ai_quant".into(),
            industry: "ai_devtools".into(),
            ..mk_posting("p1", "simplify", "new")
        };
        let merged = merge_postings(
            vec![tagged],
            vec![retagged],
            &HashSet::new(),
            &HashSet::new(),
        );
        assert_eq!(merged[0].company_type, "big_tech_ai_quant");
        assert_eq!(merged[0].industry, "ai_devtools");

        let company = OutreachLead {
            id: "a".into(),
            channel: "company".into(),
            ..Default::default()
        };
        let startup_rescan = OutreachLead {
            id: "a".into(),
            ..Default::default()
        };
        assert_eq!(startup_rescan.channel, "startup");
        let lead = merge_outreach(vec![company], vec![startup_rescan.clone()])
            .pop()
            .unwrap();
        assert_eq!(lead.channel, "company");
        let promoted = OutreachLead {
            channel: "company".into(),
            ..startup_rescan.clone()
        };
        let lead = merge_outreach(vec![startup_rescan], vec![promoted])
            .pop()
            .unwrap();
        assert_eq!(lead.channel, "company");
    }

    #[test]
    fn refreshed_signals_can_decline_and_contacts_stay_together() {
        let old = OutreachLead {
            id: "a".into(),
            contact_name: "Robin Smith".into(),
            signal_score: 118.0,
            status: "sent".into(),
            ..Default::default()
        };
        let fresh = OutreachLead {
            id: "a".into(),
            contact_name: "Alex Brown".into(),
            email: "alex@acme.test".into(),
            linkedin: "https://linkedin.com/in/alex".into(),
            signal_score: 95.0,
            ..Default::default()
        };
        let lead = merge_outreach(vec![old], vec![fresh]).pop().unwrap();
        assert_eq!(lead.contact_name, "Robin Smith");
        assert!(lead.linkedin.is_empty() && lead.email.is_empty());
        assert_eq!(lead.status, "sent");
        assert_eq!(lead.signal_score, 95.0);
    }

    #[test]
    fn case_sensitive_links_split_without_copying_status_to_another_job() {
        use crate::pipeline::{dedupe::dedupe_cross_source, normalize::compute_posting_id};
        let job = |code: &str| {
            let url = format!("https://go.vansh.nyc/{code}");
            let id = compute_posting_id("", "", "", &url);
            Posting {
                url,
                ..mk_posting(&id, "vanshb03", "new")
            }
        };
        let a = job("1xT");
        let b = job("1xt");
        let mut legacy = a.clone();
        legacy.id = b.id.clone();
        legacy.status = "skipped".into();
        legacy.notes = "keep me".into();
        let fresh = dedupe_cross_source(vec![a, b]);
        assert_eq!(fresh.len(), 2);
        let merged = merge_postings(vec![legacy], fresh, &HashSet::new(), &HashSet::new());
        assert_eq!(merged.len(), 2);
        for p in merged {
            if p.url.ends_with("1xT") {
                assert_eq!(p.status, "skipped");
                assert_eq!(p.notes, "keep me");
            } else {
                assert_eq!(p.status, "new");
                assert!(p.notes.is_empty());
            }
        }
    }

    #[test]
    fn retired_sources_keep_history_without_blocking_current_feeds() {
        let rows = vec![
            mk_posting("solo", "ats:Acme", "new"),
            mk_posting("mixed", "ats:Acme; simplify", "new"),
            mk_posting("partial", "ats:Acme; applyguy", "new"),
        ];
        let merged = merge_postings(
            rows,
            vec![],
            &HashSet::from(["simplify".into()]),
            &HashSet::from(["applyguy".into()]),
        );
        let status = |id: &str| merged.iter().find(|p| p.id == id).unwrap().status.as_str();
        assert_eq!(status("solo"), "new");
        assert_eq!(status("mixed"), "closed");
        assert_eq!(status("partial"), "new");
    }

    #[test]
    fn jobright_rolling_window_never_auto_closes_solo_postings() {
        let rows = vec![
            mk_posting("solo", "jobright", "new"),
            mk_posting("mixed_closed", "jobright; simplify", "new"),
            mk_posting("mixed_partial", "jobright; applyguy", "new"),
        ];
        let merged = merge_postings(
            rows,
            vec![],
            &HashSet::from(["jobright".into(), "simplify".into()]),
            &HashSet::from(["applyguy".into()]),
        );
        let status = |id: &str| merged.iter().find(|p| p.id == id).unwrap().status.as_str();
        assert_eq!(status("solo"), "new");
        assert_eq!(status("mixed_closed"), "closed");
        assert_eq!(status("mixed_partial"), "new");
    }

    #[test]
    fn every_jobright_list_and_zapply_are_rolling_windows() {
        for source in [
            "jobright",
            "jobright_data",
            "jobright_eng",
            "jobright_ba",
            "jobright_consultant",
            "JobRight_Sales",
            " zapply ",
        ] {
            assert!(is_rolling_window_source(source), "{source}");
        }
        for source in [
            "simplify",
            "notify",
            "cyberjobs",
            "ats:jobright",
            "my-jobright",
        ] {
            assert!(!is_rolling_window_source(source), "{source}");
        }

        let rows = vec![
            mk_posting("data_solo", "jobright_data", "new"),
            mk_posting("lists_only", "jobright_eng; jobright_sales; zapply", "new"),
            mk_posting("with_full_list", "jobright_ba; notify", "new"),
            mk_posting("full_list_partial", "zapply; cyberjobs", "new"),
        ];
        let merged = merge_postings(
            rows,
            vec![],
            &HashSet::from([
                "jobright_data".into(),
                "jobright_eng".into(),
                "jobright_sales".into(),
                "jobright_ba".into(),
                "zapply".into(),
                "notify".into(),
            ]),
            &HashSet::from(["cyberjobs".into()]),
        );
        let status = |id: &str| merged.iter().find(|p| p.id == id).unwrap().status.as_str();
        assert_eq!(status("data_solo"), "new");
        assert_eq!(status("lists_only"), "new");
        assert_eq!(status("with_full_list"), "closed");
        assert_eq!(status("full_list_partial"), "new");
    }

    #[test]
    fn capped_regional_searches_never_auto_close_their_postings() {
        for source in ["usajobs", "jooble", "theirstack", "builtin", " Jooble "] {
            assert!(is_rolling_window_source(source), "{source}");
        }
        for source in ["ats:Jooble", "builtin_extra", "usajobs.gov"] {
            assert!(!is_rolling_window_source(source), "{source}");
        }

        // Every regional search succeeded and none of these came back: a capped top-N reply
        // that no longer includes a role says nothing about whether it closed.
        let rows = vec![
            mk_posting("usajobs_solo", "usajobs", "new"),
            mk_posting("jooble_solo", "jooble", "new"),
            mk_posting("theirstack_solo", "theirstack", "new"),
            mk_posting("builtin_solo", "builtin", "new"),
            mk_posting("searches_only", "jooble; theirstack; builtin", "new"),
            mk_posting("with_full_list", "builtin; simplify", "new"),
            mk_posting("full_list_failed", "jooble; applyguy", "new"),
        ];
        let before = rows.clone();
        let succeeded = HashSet::from(
            ["usajobs", "jooble", "theirstack", "builtin", "simplify"].map(String::from),
        );
        let merged = merge_postings(
            rows,
            vec![],
            &succeeded,
            &HashSet::from(["applyguy".into()]),
        );
        let status = |id: &str| merged.iter().find(|p| p.id == id).unwrap().status.as_str();
        for id in [
            "usajobs_solo",
            "jooble_solo",
            "theirstack_solo",
            "builtin_solo",
            "searches_only",
            "full_list_failed",
        ] {
            assert_eq!(status(id), "new", "{id}");
        }
        // A complete list that also carried the role still decides.
        assert_eq!(status("with_full_list"), "closed");

        let deltas = compute_posting_deltas(&before, &merged);
        assert_eq!(deltas.newly_closed, 1);
        assert_eq!(
            deltas.closed_by_source,
            BTreeMap::from([("simplify".to_string(), 1)])
        );
    }

    /// Live dogfooding: rolling-window rows kept the track an older rule gave them (explicit
    /// Software Engineer titles on `cloud_devops`, an integration role on `fde`) and rows the
    /// current rules exclude (civil engineering, returning interns only) stayed `new`.
    #[test]
    fn stale_unreviewed_rows_follow_the_current_rules() {
        let row = |id: &str, company: &str, title: &str, track: &str, status: &str| Posting {
            company: company.into(),
            title: title.into(),
            role_track: track.into(),
            role_tier: 4,
            ..mk_posting(id, "jobright", status)
        };
        let bridge = "Intern Engineer: Bridge Design – Summer 2027";
        let substation = "Substation Engineering Intern - Grid (Summer 2027)";
        let fresh_row = row("fresh", "Walmart", "Technology Intern", "fde", "new");
        #[rustfmt::skip]
        let existing = vec![
            row("bytedance", "ByteDance", "Software Engineer Intern (AI Infra Compute) - 2027 Summer", "cloud_devops", "new"),
            row("palantir", "Palantir", "Software Engineer, Internship - Production Infrastructure", "cloud_devops", ""),
            row("ibm", "IBM", "Intern Application Developer - Oracle - 2027", "enterprise", "new"),
            row("amway", "Amway", "Technology Integration Solutions Intern, Summer 2027 (REQ#43549)", "fde", "new"),
            row("no_intern_word", "Acme", "Software Engineer", "swe", "new"),
            row("bridge", "HNTB", bridge, "swe", "new"),
            row("returning", "HNTB", "Returning Intern Engineer - Summer 2027 (For Current/Former HNTB Interns Only)", "swe", "new"),
            // Reviewed or closed rows are history: never moved or dropped.
            row("applied", "Sargent & Lundy", substation, "swe", "applied"),
            row("skipped", "HNTB", bridge, "swe", "skipped"),
            row("closed", "Sargent & Lundy", substation, "swe", "closed"),
            // Returned by this scan: its fresh track (perhaps Decision-1's) stands.
            fresh_row.clone(),
        ];
        let before = existing.clone();
        let fresh = vec![fresh_row];
        let fresh_ids: HashSet<String> = fresh.iter().map(|p| p.id.clone()).collect();
        let mut merged = merge_postings(
            existing,
            fresh,
            &HashSet::from(["jobright".into()]),
            &HashSet::new(),
        );
        let mut stale = take_stale_unreviewed_postings(&mut merged, &fresh_ids);
        let mut ids: Vec<&str> = stale.iter().map(|p| p.id.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(
            ids,
            ["amway", "bytedance", "ibm", "no_intern_word", "palantir"]
        );
        merged.append(&mut stale);

        let get = |id: &str| merged.iter().find(|p| p.id == id).unwrap();
        for (id, track, tier) in [
            ("bytedance", "swe", 4),
            ("palantir", "swe", 4),
            ("ibm", "swe", 4),
            ("amway", "enterprise", 4),
            ("no_intern_word", "swe", 1),
            ("applied", "swe", 4),
            ("skipped", "swe", 4),
            ("closed", "swe", 4),
            ("fresh", "fde", 4),
        ] {
            assert_eq!(
                (get(id).role_track.as_str(), get(id).role_tier),
                (track, tier),
                "{id}"
            );
        }
        assert_eq!(get("applied").status, "applied");
        assert_eq!(get("skipped").status, "skipped");
        assert_eq!(get("closed").status, "closed");
        assert!(merged
            .iter()
            .all(|p| p.id != "bridge" && p.id != "returning"));

        let deltas = compute_posting_deltas(&before, &merged);
        assert_eq!(deltas.dropped, 2);
        assert_eq!(deltas.newly_closed, 0);
        assert_eq!(
            deltas.summary_line(),
            "+0 new, +0 closed, 0 reopened, 2 dropped"
        );
    }

    #[test]
    fn sticky_statuses_never_overwritten_and_vanished_marks_closed() {
        let existing = vec![
            mk_posting("p1", "simplify", "applied"),
            mk_posting("p2", "simplify", "skipped"),
            mk_posting("p3", "simplify", "new"),
            mk_posting("p4", "applyguy", "new"),
        ];
        let fresh = vec![
            mk_posting("p1", "simplify", "new"),
            mk_posting("p2", "simplify", "new"),
        ];
        let succeeded: HashSet<String> = ["simplify".to_string()].into_iter().collect();
        let failed: HashSet<String> = ["applyguy".to_string()].into_iter().collect();

        let merged = merge_postings(existing, fresh, &succeeded, &failed);
        let map: HashMap<_, _> = merged.into_iter().map(|p| (p.id.clone(), p)).collect();

        assert_eq!(map["p1"].status, "applied");
        assert_eq!(map["p2"].status, "skipped");
        assert_eq!(map["p3"].status, "closed"); // simplify succeeded and p3 vanished
        assert_eq!(map["p4"].status, "new"); // applyguy FAILED, so p4 MUST NOT be closed!
    }

    #[test]
    fn deltas_count_exactly_what_a_merge_changed() {
        let titled = |id: &str, sources: &str, status: &str, company: &str| Posting {
            company: company.into(),
            title: format!("Intern {id}"),
            ..mk_posting(id, sources, status)
        };
        let before = vec![
            titled("gone_a", "simplify; jobright", "new", "Alpha"),
            titled("gone_b", "simplify; vanshb03", "new", "Beta"),
            titled("gone_kept", "applyguy", "new", "Gamma"), // applyguy failed: stays new
            titled("back", "simplify", "closed", "Delta"),
            titled("still_closed", "simplify", "closed", "Eps"),
            titled("applied_now", "simplify", "new", "Zeta"),
            titled("applied_before", "simplify", "applied", "Eta"),
            titled("unchanged", "simplify", "new", "Theta"),
        ];
        let fresh = vec![
            mk_posting("back", "simplify", "new"),
            mk_posting("applied_now", "simplify", "applied"),
            mk_posting("applied_before", "simplify", "new"),
            mk_posting("unchanged", "simplify", "new"),
            Posting {
                role_track: "fde".into(),
                ..mk_posting("added_fde", "simplify", "new")
            },
            Posting {
                role_track: "swe".into(),
                ..mk_posting("added_swe", "vanshb03", "new")
            },
            Posting {
                role_track: "swe".into(),
                ..mk_posting("added_applied", "simplify", "applied")
            },
        ];
        let ok = HashSet::from(["simplify".into(), "vanshb03".into(), "jobright".into()]);
        let failed = HashSet::from(["applyguy".into()]);
        let mut after = merge_postings(before.clone(), fresh, &ok, &failed);
        after.sort_by(|a, b| a.company.cmp(&b.company));

        let d = compute_posting_deltas(&before, &after);
        assert_eq!(d.added_new, 3);
        assert_eq!(d.newly_closed, 2);
        assert_eq!(d.reopened, 1);
        assert_eq!(d.newly_applied, 2, "applied_now + added_applied");
        assert_eq!(
            d.new_by_track,
            BTreeMap::from([("fde".into(), 1), ("swe".into(), 2)])
        );
        // Jobright never closes a row, so it is not blamed for one.
        assert_eq!(
            d.closed_by_source,
            BTreeMap::from([("simplify".into(), 2), ("vanshb03".into(), 1)])
        );
        assert_eq!(
            d.sample_closed,
            [
                "Alpha — Intern gone_a (simplify; jobright)",
                "Beta — Intern gone_b (simplify; vanshb03)",
            ]
        );
        assert_eq!(
            d.summary_line(),
            "+3 new, +2 closed, 1 reopened, +2 applied"
        );
        assert_eq!(
            d.closed_sources_ranked(),
            [("simplify", 2), ("vanshb03", 1)]
        );

        // A second identical pass changes nothing.
        let again = compute_posting_deltas(&after, &after);
        assert_eq!(again, RunDeltas::default());
        assert_eq!(again.summary_line(), "+0 new, +0 closed, 0 reopened");
    }

    #[test]
    fn deltas_sample_is_capped_and_migrated_ids_are_not_counted_as_added() {
        use crate::pipeline::normalize::compute_posting_id;
        let before: Vec<Posting> = (0..25)
            .map(|i| mk_posting(&format!("p{i:02}"), "simplify", "new"))
            .collect();
        let after: Vec<Posting> = before
            .iter()
            .map(|p| Posting {
                status: "closed".into(),
                ..p.clone()
            })
            .collect();
        let d = compute_posting_deltas(&before, &after);
        assert_eq!(d.newly_closed, 25);
        assert_eq!(d.closed_by_source["simplify"], 25);
        assert_eq!(d.sample_closed.len(), RunDeltas::SAMPLE_CLOSED_LIMIT);
        assert_eq!(d.added_new, 0);

        // A row saved under the legacy lowercase-URL id keeps its identity after migration.
        let url = "https://go.vansh.nyc/1xT";
        let legacy = Posting {
            url: url.into(),
            ..mk_posting(
                &compute_posting_id("", "", "", "https://go.vansh.nyc/1xt"),
                "vanshb03",
                "new",
            )
        };
        let fresh = Posting {
            url: url.into(),
            ..mk_posting(&compute_posting_id("", "", "", url), "vanshb03", "new")
        };
        assert_ne!(legacy.id, fresh.id);
        let merged = merge_postings(
            vec![legacy.clone()],
            vec![fresh],
            &HashSet::new(),
            &HashSet::new(),
        );
        assert_eq!(merged.len(), 1);
        assert_eq!(
            compute_posting_deltas(&[legacy], &merged),
            RunDeltas::default()
        );
    }

    #[test]
    fn jooble_url_hash_duplicates_migrate_and_collapse_cleanly() {
        use crate::pipeline::normalize::{canonicalize_url, compute_posting_id};
        use sha2::{Digest, Sha256};

        let legacy_url_id = |url: &str| -> String {
            let (canon, _) = canonicalize_url(url);
            let digest = Sha256::digest(format!("url|{canon}").as_bytes());
            digest.iter().take(8).map(|b| format!("{b:02x}")).collect()
        };

        let u1 = "https://jooble.org/desc/-3799266779606168498?aq=111&bscr=494.6&jobAge=15";
        let u2 = "https://jooble.org/away/-3799266779606168498?aq=999&bscr=498.2&jobAge=18";
        let u3 = "https://jooble.org/desc/-3799266779606168498?aq=555&bscr=495.1&jobAge=20";

        let old1 = Posting {
            id: legacy_url_id(u1),
            company: "IMC".into(),
            title: "Software Engineer Intern - Summer 2027".into(),
            locations: "Chicago, IL".into(),
            url: u1.into(),
            sources: "jooble".into(),
            first_seen: "2026-12-30".into(),
            status: "applied".into(),
            notes: "applied on portal".into(),
            ..mk_posting("", "jooble", "applied")
        };
        let old2 = Posting {
            id: legacy_url_id(u2),
            company: "IMC".into(),
            title: "Software Engineer Intern - Summer 2027".into(),
            locations: "Chicago, IL".into(),
            url: u2.into(),
            sources: "jooble".into(),
            first_seen: "2026-12-31".into(),
            status: "new".into(),
            notes: String::new(),
            ..mk_posting("", "jooble", "new")
        };
        let fresh = Posting {
            id: compute_posting_id(
                "IMC",
                "Software Engineer Intern - Summer 2027",
                "Chicago, IL",
                u3,
            ),
            company: "IMC".into(),
            title: "Software Engineer Intern - Summer 2027".into(),
            locations: "Chicago, IL".into(),
            url: u3.into(),
            sources: "jooble".into(),
            first_seen: "2026-12-31".into(),
            status: "new".into(),
            ..mk_posting("", "jooble", "new")
        };

        assert_ne!(old1.id, old2.id);
        assert_ne!(old1.id, fresh.id);
        let merged = merge_postings(
            vec![old1.clone(), old2.clone()],
            vec![fresh.clone()],
            &HashSet::new(),
            &HashSet::new(),
        );
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].id, fresh.id);
        assert_eq!(merged[0].status, "applied");
        assert_eq!(merged[0].first_seen, "2026-12-30");
        assert_eq!(merged[0].notes, "applied on portal");
        assert_eq!(
            compute_posting_deltas(&[old1, old2], &merged),
            RunDeltas::default()
        );
    }

    #[test]
    fn workday_case_and_location_duplicates_migrate_and_collapse_cleanly() {
        use crate::pipeline::normalize::compute_posting_id;
        use sha2::{Digest, Sha256};

        let hash_key = |key: &str| -> String {
            let digest = Sha256::digest(format!("url|{key}").as_bytes());
            digest.iter().take(8).map(|b| format!("{b:02x}")).collect()
        };

        let u_upper = "https://geico.wd1.myworkdayjobs.com/External/job/Bethesda-MD/TDP-Software-and-AI-Internship_R0067024";
        let u_lower = "https://geico.wd1.myworkdayjobs.com/external/job/Bethesda-MD/TDP-Software-and-AI-Internship_R0067024";
        let u_noloc_mixed = "https://geico.wd1.myworkdayjobs.com/External/job/TDP-Software-and-AI-Internship_R0067024";

        // Pre-location-stripping mixed-case ID (applied, richer metadata)
        let old_upper = Posting {
            id: hash_key(u_upper),
            company: "GEICO".into(),
            title: "TDP Software and AI Intern".into(),
            locations: "Palo Alto, CA; NYC; Bethesda, MD".into(),
            location_rank: 2,
            seasons: "Summer 2027".into(),
            url: u_upper.into(),
            ats: "workday".into(),
            sources: "simplify; applyguy; speedyapply".into(),
            first_seen: "2026-12-11".into(),
            status: "applied".into(),
            notes: "oa done".into(),
            ..mk_posting("", "simplify", "applied")
        };
        // Pre-location-stripping lowercase-site ID (applied, sparser metadata)
        let old_lower = Posting {
            id: hash_key(u_lower),
            company: "Geico".into(),
            title: "TDP Software and AI Internship".into(),
            locations: "Bethesda, MD".into(),
            location_rank: 6,
            seasons: "unspecified".into(),
            url: u_lower.into(),
            ats: "workday".into(),
            sources: "applyguy; speedyapply".into(),
            first_seen: "2026-12-12".into(),
            status: "applied".into(),
            notes: String::new(),
            ..mk_posting("", "applyguy", "applied")
        };
        // Post-location-stripping mixed-case ID (closed duplicate from a later scan)
        let old_noloc_mixed = Posting {
            id: hash_key(u_noloc_mixed),
            company: "GEICO".into(),
            title: "TDP Software and AI Intern".into(),
            locations: "Bethesda, MD".into(),
            location_rank: 6,
            seasons: "unspecified".into(),
            url: u_upper.into(),
            ats: "workday".into(),
            sources: "jobright".into(),
            first_seen: "2026-12-15".into(),
            status: "closed".into(),
            ..mk_posting("", "jobright", "closed")
        };

        let expected_id = compute_posting_id(
            "GEICO",
            "TDP Software and AI Intern",
            "Palo Alto, CA",
            u_upper,
        );
        assert_ne!(old_upper.id, old_lower.id);
        assert_ne!(old_upper.id, old_noloc_mixed.id);
        assert_ne!(old_upper.id, expected_id);

        let existing = vec![old_upper, old_lower, old_noloc_mixed];
        let merged = merge_postings(existing.clone(), vec![], &HashSet::new(), &HashSet::new());
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].id, expected_id);
        assert_eq!(merged[0].status, "applied");
        assert_eq!(merged[0].location_rank, 2);
        assert_eq!(merged[0].seasons, "Summer 2027");
        assert_eq!(merged[0].locations, "Palo Alto, CA; NYC; Bethesda, MD");
        assert_eq!(merged[0].first_seen, "2026-12-11");
        assert_eq!(merged[0].notes, "oa done");
        assert!(merged[0].sources.contains("simplify"));
        assert!(merged[0].sources.contains("jobright"));
        assert_eq!(
            compute_posting_deltas(&existing, &merged),
            RunDeltas::default()
        );
    }
}
