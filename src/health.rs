use crate::models::{RunReport, SourceResult, SourceStatus};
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

/// Convenience helper to finalize a run: detect drift, persist baselines, append `runs.jsonl`, and return the RunReport.
pub fn finalize_run(
    state_dir: &Path,
    command: &str,
    started_at: chrono::DateTime<Utc>,
    mut sources: Vec<SourceResult>,
    mut extra_warnings: Vec<String>,
    summary: String,
    max_run_logs: usize,
) -> Result<RunReport> {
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
    let mut extra = report
        .warnings
        .iter()
        .filter(|w| {
            !report
                .sources
                .iter()
                .any(|s| s.error.is_none() && s.warnings.contains(w))
        })
        .peekable();
    if extra.peek().is_some() {
        out.push_str("\nWarnings:\n");
        for w in extra {
            out.push_str(&format!("  ! {w}\n"));
        }
    }
    if !report.summary.is_empty() {
        out.push_str(&format!("\nSummary: {}\n", report.summary));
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
            };
            record_run_report(dir.path(), &report, 3).unwrap();
        }
        let recent = read_recent_runs(dir.path(), 10);
        assert_eq!(recent.len(), 3);
        assert_eq!(recent[0].run_id, "run-2");
        assert_eq!(recent[2].run_id, "run-4");
    }
}
