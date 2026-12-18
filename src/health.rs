use crate::models::{RunDeltas, RunReport, SourceResult, SourceStatus};
use anyhow::{Context, Result};
use chrono::Utc;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Persistent baselines mapping `source_name -> last_healthy_fetched_count`.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Baselines {
    pub counts: HashMap<String, usize>,
}

pub fn baselines_path(state_dir: &Path) -> PathBuf {
    state_dir.join("baselines.json")
}

pub fn runs_log_path(state_dir: &Path) -> PathBuf {
    state_dir.join("logs").join("runs.jsonl")
}

pub fn load_baselines(state_dir: &Path) -> Baselines {
    let path = baselines_path(state_dir);
    fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_baselines(state_dir: &Path, baselines: &Baselines) -> Result<()> {
    fs::create_dir_all(state_dir)?;
    let path = baselines_path(state_dir);
    let tmp = state_dir.join("baselines.json.tmp");
    let json = serde_json::to_string_pretty(baselines)?;
    fs::write(&tmp, json)?;
    fs::rename(&tmp, &path)?;
    Ok(())
}

/// Evaluate each SourceResult against prior healthy baselines.
/// - Emits a loud `DRIFT WARNING` if a previously healthy source returns 0 items or drops >80%, even on HTTP 200.
/// - Updates baseline whenever a source succeeds with >0 items and no drift warning.
pub fn apply_drift_detection(results: &mut [SourceResult], baselines: &mut Baselines) -> Vec<String> {
    let mut run_warnings = Vec::new();

    for res in results.iter_mut() {
        if res.status == SourceStatus::Failed {
            continue;
        }
        if let Some(&prev) = baselines.counts.get(&res.source_name) {
            if prev >= 5 || (prev > 0 && res.fetched_count == 0) {
                if res.fetched_count == 0 {
                    let msg = format!(
                        "DRIFT WARNING [{}]: returned 0 items (previous healthy baseline: {})",
                        res.source_name, prev
                    );
                    res.warnings.push(msg.clone());
                    run_warnings.push(msg);
                    if res.status == SourceStatus::Ok {
                        res.status = SourceStatus::Partial;
                    }
                    continue;
                }
                let drop_ratio = 1.0 - (res.fetched_count as f64 / prev as f64);
                if drop_ratio > 0.80 {
                    let msg = format!(
                        "DRIFT WARNING [{}]: fetched {} items vs baseline {} ({:.0}% drop)",
                        res.source_name,
                        res.fetched_count,
                        prev,
                        drop_ratio * 100.0
                    );
                    res.warnings.push(msg.clone());
                    run_warnings.push(msg);
                    if res.status == SourceStatus::Ok {
                        res.status = SourceStatus::Partial;
                    }
                    continue;
                }
            }
        }

        // Update baseline on healthy non-zero fetch
        if res.fetched_count > 0 && res.status == SourceStatus::Ok {
            baselines.counts.insert(res.source_name.clone(), res.fetched_count);
        }
    }

    run_warnings
}

/// Append a RunReport JSON line to `<state_dir>/logs/runs.jsonl` and rotate to keep at most `max_run_logs`.
pub fn record_run_report(state_dir: &Path, report: &RunReport, max_run_logs: usize) -> Result<()> {
    let log_path = runs_log_path(state_dir);
    if let Some(parent) = log_path.parent() {
        fs::create_dir_all(parent)?;
    }

    let mut lines: Vec<String> = if log_path.exists() {
        fs::read_to_string(&log_path)
            .unwrap_or_default()
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| l.to_string())
            .collect()
    } else {
        Vec::new()
    };

    let serialized = serde_json::to_string(report).context("Failed to serialize RunReport")?;
    lines.push(serialized);

    let limit = max_run_logs.max(1);
    if lines.len() > limit {
        let start = lines.len() - limit;
        lines = lines.split_off(start);
    }

    let tmp_path = log_path.with_extension("jsonl.tmp");
    let mut content = lines.join("\n");
    content.push('\n');
    fs::write(&tmp_path, content)?;
    fs::rename(&tmp_path, &log_path)?;
    Ok(())
}

/// Read the last `n` RunReports from `runs.jsonl` (newest last).
pub fn read_recent_runs(state_dir: &Path, last_n: usize) -> Vec<RunReport> {
    let log_path = runs_log_path(state_dir);
    let Ok(raw) = fs::read_to_string(&log_path) else {
        return Vec::new();
    };
    let mut reports: Vec<RunReport> = raw
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|line| serde_json::from_str::<RunReport>(line).ok())
        .collect();

    if reports.len() > last_n {
        let start = reports.len() - last_n;
        reports = reports.split_off(start);
    }
    reports
}

/// A scan that closes at least this many postings gets an `ANOMALY WARNING`.
pub const CLOSURE_ANOMALY_THRESHOLD: usize = 50;

/// How many sources the anomaly warning names before eliding the rest.
const ANOMALY_TOP_SOURCES: usize = 5;

/// Returns an `ANOMALY WARNING` when one run moved [`CLOSURE_ANOMALY_THRESHOLD`] or more
/// postings to `closed`, naming the sources those postings came from. A mass closure usually
/// means a feed changed shape or truncated rather than that hundreds of jobs closed at once.
pub fn closure_anomaly_warning(command: &str, deltas: &RunDeltas) -> Option<String> {
    if deltas.newly_closed < CLOSURE_ANOMALY_THRESHOLD {
        return None;
    }
    let ranked = deltas.closed_sources_ranked();
    let mut top: Vec<String> = ranked
        .iter()
        .take(ANOMALY_TOP_SOURCES)
        .map(|(src, n)| format!("{src}={n}"))
        .collect();
    if ranked.len() > ANOMALY_TOP_SOURCES {
        top.push("...".to_string());
    }
    let by_source = if top.is_empty() {
        String::new()
    } else {
        format!(" (top sources: {})", top.join(", "))
    };
    let run = match command {
        "scan" => "scan".to_string(),
        other => format!("{other} run"),
    };
    Some(format!(
        "ANOMALY WARNING: {} postings moved to closed in this {run}{by_source}",
        deltas.newly_closed
    ))
}

/// Convenience helper to finalize a run: detect drift, persist baselines, append `runs.jsonl`, and return the RunReport.
pub fn finalize_run(
    state_dir: &Path,
    command: &str,
    started_at: chrono::DateTime<Utc>,
    sources: Vec<SourceResult>,
    extra_warnings: Vec<String>,
    summary: String,
    max_run_logs: usize,
) -> Result<RunReport> {
    finalize_run_with_deltas(
        state_dir,
        command,
        started_at,
        sources,
        extra_warnings,
        summary,
        None,
        max_run_logs,
    )
}

/// [`finalize_run`] for a run that also changed `postings.csv`: records `deltas` on the report
/// and adds the closure anomaly warning when it applies.
#[allow(clippy::too_many_arguments)]
pub fn finalize_run_with_deltas(
    state_dir: &Path,
    command: &str,
    started_at: chrono::DateTime<Utc>,
    mut sources: Vec<SourceResult>,
    mut extra_warnings: Vec<String>,
    summary: String,
    deltas: Option<RunDeltas>,
    max_run_logs: usize,
) -> Result<RunReport> {
    if let Some(w) = deltas
        .as_ref()
        .and_then(|d| closure_anomaly_warning(command, d))
    {
        if !extra_warnings.contains(&w) {
            extra_warnings.insert(0, w);
        }
    }
    let mut baselines = load_baselines(state_dir);
    let drift_warnings = apply_drift_detection(&mut sources, &mut baselines);
    extra_warnings.extend(drift_warnings);
    for s in &sources {
        for w in &s.warnings {
            if !extra_warnings.contains(w) {
                extra_warnings.push(w.clone());
            }
        }
    }
    let _ = save_baselines(state_dir, &baselines);

    let finished_at = Utc::now();
    let duration_ms = (finished_at - started_at).num_milliseconds().max(0) as u64;
    let run_id = format!("{}-{}", command, started_at.format("%Y%m%dT%H%M%SZ"));

    let report = RunReport {
        run_id,
        command: command.to_string(),
        started_at,
        finished_at,
        duration_ms,
        sources,
        warnings: extra_warnings,
        summary,
        deltas,
    };

    record_run_report(state_dir, &report, max_run_logs)?;
    Ok(report)
}

/// Format a concise colorized terminal health table for a RunReport.
pub fn format_health_table(report: &RunReport) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "\n=== Run Health: {} ({} ms) ===\n",
        report.command, report.duration_ms
    ));
    out.push_str(&format!(
        "{:<26} {:<8} {:<6} {:>8} {:>8} {:>8}  {}\n",
        "SOURCE", "STATUS", "HTTP", "FETCHED", "KEPT", "TIME", "NOTES"
    ));
    out.push_str(&"-".repeat(90));
    out.push('\n');

    let collapse_bulk = report.sources.len() > 25;
    let mut collapsed_ats_count = 0usize;
    let mut collapsed_ats_fetched = 0usize;
    let mut collapsed_ats_ms = 0u64;
    let mut visible: Vec<&SourceResult> = Vec::new();
    for s in &report.sources {
        let is_quiet_ok = s.status == SourceStatus::Ok && s.warnings.is_empty() && s.error.is_none();
        if collapse_bulk && is_quiet_ok && s.source_name.starts_with("ats:") && s.kept_count == 0 {
            collapsed_ats_count += 1;
            collapsed_ats_fetched += s.fetched_count;
            collapsed_ats_ms += s.duration_ms;
            continue;
        }
        visible.push(s);
    }

    for s in visible {
        let status_label = match s.status {
            SourceStatus::Ok if s.warnings.is_empty() => "\x1b[32mOK\x1b[0m",
            SourceStatus::Ok | SourceStatus::Partial => "\x1b[33mWARN\x1b[0m",
            SourceStatus::Failed => "\x1b[31mFAIL\x1b[0m",
        };
        let http_str = s
            .http_status
            .map(|c| c.to_string())
            .unwrap_or_else(|| "-".to_string());
        let note = if let Some(ref e) = s.error {
            e.clone()
        } else if !s.warnings.is_empty() {
            s.warnings.join("; ")
        } else {
            String::new()
        };
        // Note: ANSI codes add 9 invisible chars, so pad manually on plain text length
        let raw_status_len = match s.status {
            SourceStatus::Ok if s.warnings.is_empty() => 2,
            _ => 4,
        };
        let pad = 8usize.saturating_sub(raw_status_len);
        out.push_str(&format!(
            "{:<26} {}{} {:<6} {:>8} {:>8} {:>6}ms  {}\n",
            truncate(&s.source_name, 26),
            status_label,
            " ".repeat(pad),
            http_str,
            s.fetched_count,
            s.kept_count,
            s.duration_ms,
            note
        ));
    }

    if collapsed_ats_count > 0 {
        out.push_str(&format!(
            "{:<26} \x1b[32mOK\x1b[0m       {:<6} {:>8} {:>8} {:>6}ms  ({} other healthy ATS boards with 0 matching intern roles)\n",
            "ats:* (other healthy)",
            "200",
            collapsed_ats_fetched,
            0,
            collapsed_ats_ms,
            collapsed_ats_count
        ));
    }
    if let Some(deltas) = &report.deltas {
        out.push_str(&format_deltas(deltas));
    }

    let errors = report.error_lines();
    if !errors.is_empty() {
        out.push_str(&format!("\n\x1b[31mErrors ({}):\x1b[0m\n", errors.len()));
        for e in &errors {
            out.push_str(&format!("  x {e}\n"));
        }
    }

    // A warning already printed in an error-free source's NOTES column is not repeated.
    let extra: Vec<&String> = report
        .warnings
        .iter()
        .filter(|w| {
            !report
                .sources
                .iter()
                .any(|s| s.error.is_none() && s.warnings.contains(w))
        })
        .collect();
    if !extra.is_empty() {
        out.push_str(&format!("\n\x1b[33mWarnings ({}):\x1b[0m\n", extra.len()));
        for w in extra {
            if w.starts_with("ANOMALY WARNING") {
                out.push_str(&format!("  \x1b[1;31m! {w}\x1b[0m\n"));
            } else {
                out.push_str(&format!("  ! {w}\n"));
            }
        }
    }
    if !report.summary.is_empty() {
        out.push_str(&format!("\nSummary: {}\n", report.summary));
    }
    out
}

/// The `Changes:` block: one line of counts, then new rows by track and, when rows closed,
/// the sources they came from and a sample of their titles.
fn format_deltas(deltas: &RunDeltas) -> String {
    let join = |ranked: Vec<(&str, usize)>| {
        ranked
            .iter()
            .map(|(k, n)| format!("{k}={n}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut out = format!("\nChanges: {}\n", deltas.summary_line());
    if !deltas.new_by_track.is_empty() {
        out.push_str(&format!(
            "  New by track:     {}\n",
            join(deltas.new_tracks_ranked())
        ));
    }
    if deltas.newly_closed > 0 {
        if !deltas.closed_by_source.is_empty() {
            out.push_str(&format!(
                "  Closed by source: {}\n",
                join(deltas.closed_sources_ranked())
            ));
        }
        if !deltas.sample_closed.is_empty() {
            out.push_str("  Sample closed:\n");
            for title in &deltas.sample_closed {
                out.push_str(&format!("    - {title}\n"));
            }
            let more = deltas
                .newly_closed
                .saturating_sub(deltas.sample_closed.len());
            if more > 0 {
                out.push_str(&format!("    ... and {more} more\n"));
            }
        }
    }
    out
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(max.saturating_sub(1)).collect();
        t.push('…');
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drift_detector_warns_on_zero_count_and_80_pct_drop() {
        let mut baselines = Baselines::default();
        baselines.counts.insert("simplify".into(), 100);
        baselines.counts.insert("applyguy".into(), 50);
        baselines.counts.insert("healthy".into(), 40);

        let mut results = vec![
            SourceResult::ok("simplify", Some(200), 0, 0, 100),
            SourceResult::ok("applyguy", Some(200), 5, 2, 100), // 90% drop
            SourceResult::ok("healthy", Some(200), 35, 10, 100), // 12.5% drop -> OK
        ];

        let warnings = apply_drift_detection(&mut results, &mut baselines);
        assert_eq!(warnings.len(), 2);
        assert!(warnings[0].contains("DRIFT WARNING [simplify]"));
        assert!(warnings[1].contains("DRIFT WARNING [applyguy]"));
        assert_eq!(results[0].status, SourceStatus::Partial);
        assert_eq!(results[1].status, SourceStatus::Partial);
        assert_eq!(results[2].status, SourceStatus::Ok);
        // Baselines of drifting sources are preserved, healthy baseline updates
        assert_eq!(baselines.counts["simplify"], 100);
        assert_eq!(baselines.counts["applyguy"], 50);
        assert_eq!(baselines.counts["healthy"], 35);
    }

    #[test]
    fn small_boards_also_warn_before_closing_every_posting() {
        let mut baselines = Baselines::default();
        baselines.counts.insert("ats:small".into(), 2);
        let mut sources = [SourceResult::ok("ats:small", Some(200), 0, 0, 10)];
        assert_eq!(apply_drift_detection(&mut sources, &mut baselines).len(), 1);
        assert_eq!(sources[0].status, SourceStatus::Partial);
    }

    #[test]
    fn runs_jsonl_rotates_to_max_run_logs() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..5 {
            let report = RunReport {
                run_id: format!("run-{i}"),
                command: "scan".into(),
                started_at: Utc::now(),
                finished_at: Utc::now(),
                duration_ms: 10,
                sources: vec![],
                warnings: vec![],
                summary: format!("run {i}"),
                deltas: None,
            };
            record_run_report(dir.path(), &report, 3).unwrap();
        }
        let recent = read_recent_runs(dir.path(), 10);
        assert_eq!(recent.len(), 3);
        assert_eq!(recent[0].run_id, "run-2");
        assert_eq!(recent[2].run_id, "run-4");
    }

    /// A `runs.jsonl` line written before `deltas` existed.
    const OLD_LINE: &str = r#"{"run_id":"scan-20261201T100000Z","command":"scan","started_at":"2026-12-01T10:00:00Z","finished_at":"2026-12-01T10:00:05Z","duration_ms":5000,"sources":[{"source_name":"simplify","status":"ok","http_status":200,"fetched_count":900,"kept_count":300,"duration_ms":800,"warnings":[],"error":null}],"warnings":[],"summary":"postings.csv updated: 300 total (300 new, 0 applied, 0 closed; dedupe exact=0, llm_checked=0, llm_same=0)."}"#;

    fn deltas_with_closures(newly_closed: usize, sources: &[(&str, usize)]) -> RunDeltas {
        RunDeltas {
            added_new: 161,
            newly_closed,
            reopened: 1,
            closed_by_source: sources.iter().map(|&(s, n)| (s.to_string(), n)).collect(),
            new_by_track: [("swe".to_string(), 150), ("fde".to_string(), 11)].into(),
            sample_closed: vec!["Acme — Software Engineer Intern (simplify)".into()],
            ..Default::default()
        }
    }

    #[test]
    fn old_run_lines_without_deltas_still_parse_and_round_trip_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let log = runs_log_path(dir.path());
        fs::create_dir_all(log.parent().unwrap()).unwrap();
        fs::write(&log, format!("{OLD_LINE}\n")).unwrap();

        let mut new_run = read_recent_runs(dir.path(), 10).pop().unwrap();
        assert!(new_run.deltas.is_none());
        assert_eq!(serde_json::to_string(&new_run).unwrap(), OLD_LINE);
        assert!(!format_health_table(&new_run).contains("Changes:"));

        // Old and new lines can share one log.
        new_run.run_id = "scan-new".into();
        new_run.deltas = Some(deltas_with_closures(3, &[("simplify", 3)]));
        record_run_report(dir.path(), &new_run, 10).unwrap();
        let runs = read_recent_runs(dir.path(), 10);
        assert_eq!(runs.len(), 2);
        assert!(runs[0].deltas.is_none());
        assert_eq!(runs[1].deltas.as_ref().unwrap().newly_closed, 3);
        let raw = fs::read_to_string(&log).unwrap();
        assert!(raw.starts_with(&format!("{OLD_LINE}\n")), "{raw}");
        let new_line = raw.lines().nth(1).unwrap();
        assert!(
            new_line.contains(r#""deltas":{"added_new":161"#),
            "{new_line}"
        );
    }

    #[test]
    fn closure_anomaly_warning_triggers_at_fifty_closures() {
        let sources = [("simplify", 137), ("vanshb03", 88), ("applyguy", 88)];
        assert_eq!(
            closure_anomaly_warning("scan", &deltas_with_closures(49, &sources)),
            None
        );
        assert_eq!(
            closure_anomaly_warning("scan", &deltas_with_closures(50, &sources)).unwrap(),
            "ANOMALY WARNING: 50 postings moved to closed in this scan (top sources: simplify=137, applyguy=88, vanshb03=88)"
        );

        let many: Vec<(String, usize)> = (1..=7).map(|i| (format!("s{i}"), i)).collect();
        let many: Vec<(&str, usize)> = many.iter().map(|(s, n)| (s.as_str(), *n)).collect();
        let warning = closure_anomaly_warning("scan", &deltas_with_closures(329, &many)).unwrap();
        assert!(
            warning.ends_with("(top sources: s7=7, s6=6, s5=5, s4=4, s3=3, ...)"),
            "{warning}"
        );

        let unattributed = closure_anomaly_warning("discover", &deltas_with_closures(60, &[]));
        assert_eq!(
            unattributed.unwrap(),
            "ANOMALY WARNING: 60 postings moved to closed in this discover run"
        );
    }

    #[test]
    fn finalize_run_with_deltas_persists_the_anomaly_first() {
        let dir = tempfile::tempdir().unwrap();
        let deltas = deltas_with_closures(329, &[("simplify", 329)]);
        let report = finalize_run_with_deltas(
            dir.path(),
            "scan",
            Utc::now(),
            vec![],
            vec!["dedupe hiccup".into()],
            "summary".into(),
            Some(deltas.clone()),
            10,
        )
        .unwrap();
        assert!(report.warnings[0].starts_with("ANOMALY WARNING: 329 postings"));
        assert_eq!(report.warnings[1], "dedupe hiccup");

        let saved = read_recent_runs(dir.path(), 1).pop().unwrap();
        assert_eq!(saved.deltas, Some(deltas));
        assert_eq!(saved.warnings, report.warnings);

        let quiet = finalize_run(
            dir.path(),
            "scan",
            Utc::now(),
            vec![],
            vec![],
            String::new(),
            10,
        )
        .unwrap();
        assert!(quiet.deltas.is_none() && quiet.warnings.is_empty());
    }

    #[test]
    fn health_table_shows_deltas_errors_and_warnings() {
        let mut failed = SourceResult::failed("applyguy", Some(503), 5, "HTTP 503 from README");
        failed.warnings.push("applyguy retried twice".into());
        let mut deltas = deltas_with_closures(329, &[("simplify", 137), ("vanshb03", 88)]);
        deltas.newly_applied = 2;
        let anomaly = closure_anomaly_warning("scan", &deltas).unwrap();
        let report = RunReport {
            run_id: "scan-x".into(),
            command: "scan".into(),
            started_at: Utc::now(),
            finished_at: Utc::now(),
            duration_ms: 10,
            sources: vec![SourceResult::ok("simplify", Some(200), 900, 300, 5), failed],
            warnings: vec![anomaly.clone(), "applyguy retried twice".into()],
            summary: "This scan: +161 new".into(),
            deltas: Some(deltas),
        };
        let table = format_health_table(&report);
        for expected in [
            "Changes: +161 new, +329 closed, 1 reopened, +2 applied",
            "New by track:     swe=150, fde=11",
            "Closed by source: simplify=137, vanshb03=88",
            "    - Acme — Software Engineer Intern (simplify)",
            "    ... and 328 more",
            "Errors (1):",
            "  x applyguy: HTTP 503 from README",
            "Warnings (2):",
            &anomaly,
            "  ! applyguy retried twice",
            "Summary: This scan: +161 new",
        ] {
            assert!(
                table.contains(expected),
                "missing {expected:?} in:\n{table}"
            );
        }

        // With nothing closed, only the counts and the new-by-track line appear.
        let mut calm = report.clone();
        calm.deltas = Some(RunDeltas {
            added_new: 4,
            new_by_track: [("swe".to_string(), 4)].into(),
            ..Default::default()
        });
        calm.warnings.clear();
        calm.sources.truncate(1);
        let table = format_health_table(&calm);
        assert!(
            table.contains("Changes: +4 new, +0 closed, 0 reopened\n"),
            "{table}"
        );
        assert!(table.contains("New by track:     swe=4"));
        for absent in ["Closed by source", "Sample closed", "Errors", "Warnings"] {
            assert!(
                !table.contains(absent),
                "unexpected {absent:?} in:\n{table}"
            );
        }
    }
}
