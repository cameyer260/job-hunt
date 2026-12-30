pub mod ats;
pub mod funding_rss;
pub mod github_lists;
pub mod hn;
mod pages;
pub mod regional_apis;
pub mod sec_form_d;
pub mod targets;
pub mod vc_boards;
pub mod yc;

use crate::models::{CompanyMeta, RawPosting, RawStartupLead, SourceResult, SourceStatus};

/// Aggregated output of all posting sources with per-source telemetry.
#[derive(Debug, Default)]
pub struct PostingsScanBundle {
    pub postings: Vec<RawPosting>,
    pub companies: Vec<CompanyMeta>,
    pub results: Vec<SourceResult>,
}

/// Aggregated output of all startup discovery sources with per-source telemetry.
#[derive(Debug, Default)]
pub struct DiscoveryBundle {
    pub leads: Vec<RawStartupLead>,
    pub intern_postings: Vec<RawPosting>,
    pub results: Vec<SourceResult>,
}

/// Helper to check whether a named source is enabled by an optional `--sources` filter.
pub fn source_enabled(filter: &Option<Vec<String>>, aliases: &[&str]) -> bool {
    match filter {
        None => true,
        Some(list) if list.is_empty() => true,
        Some(list) => list.iter().any(|s| {
            let low = s.trim().to_ascii_lowercase();
            aliases.iter().any(|a| a.eq_ignore_ascii_case(&low))
        }),
    }
}

/// Extract sets of succeeded and failed source names from a slice of SourceResults.
pub fn partition_source_outcomes(
    results: &[SourceResult],
) -> (
    std::collections::HashSet<String>,
    std::collections::HashSet<String>,
) {
    let mut ok = std::collections::HashSet::new();
    let mut failed = std::collections::HashSet::new();
    for r in results {
        match r.status {
            SourceStatus::Ok => {
                ok.insert(r.source_name.clone());
            }
            SourceStatus::Partial => {
                // Partial / drift warning: treat conservatively (do NOT mark vanished rows closed!)
                failed.insert(r.source_name.clone());
            }
            SourceStatus::Failed => {
                failed.insert(r.source_name.clone());
            }
        }
    }
    (ok, failed)
}
