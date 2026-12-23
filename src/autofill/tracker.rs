//! Direct tracker lookup and idempotent application logging shared with `job-hunt`'s CSVs.

use crate::models::{Application, Posting};
use crate::pipeline::normalize::canonicalize_url;
use crate::pipeline::simplify_import::{MatchIndex, MatchKey};
use crate::storage::{
    read_applications, read_postings, write_applications, write_postings, DataDirLock,
    POSTINGS_FILE,
};
use anyhow::{bail, Result};
use chrono::Local;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Deserialize)]
pub struct LookupJobRequest {
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub company: String,
    #[serde(default)]
    pub title: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct LookupJobResponse {
    pub already_applied: bool,
    pub application: Option<Application>,
    pub matched_posting: Option<Posting>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LogApplicationRequest {
    #[serde(default)]
    pub company: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub location: String,
    #[serde(default)]
    pub job_url: String,
    #[serde(default)]
    pub ats: String,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub date_applied: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct LogApplicationResponse {
    pub action: String, // "created" | "updated" | "duplicate"
    pub application: Application,
    pub marked_postings_applied: usize,
}

pub fn lookup_job(data_dir: &Path, req: &LookupJobRequest) -> Result<LookupJobResponse> {
    let (canonical_url, _) = canonicalize_url(&req.url);
    let url_to_check = if canonical_url.is_empty() {
        req.url.trim().to_string()
    } else {
        canonical_url
    };

    let apps = read_applications(data_dir)?;
    let app_index = MatchIndex::from_applications(&apps);
    let key = MatchKey::new(&req.company, &req.title, &url_to_check, "");
    let matched_app = app_index.find_match(&key).map(|idx| apps[idx].clone());

    let postings = read_postings(data_dir)?;
    let mut single_index = MatchIndex::default();
    single_index.insert(0, key);
    let matched_posting = postings
        .into_iter()
        .find(|p| single_index.matches_posting(&MatchKey::new(&p.company, &p.title, &p.url, "")));

    let already_applied = matched_app.is_some()
        || matched_posting
            .as_ref()
            .is_some_and(|p| p.status.eq_ignore_ascii_case("applied"));

    Ok(LookupJobResponse {
        already_applied,
        application: matched_app,
        matched_posting,
    })
}

pub fn record_application(
    data_dir: &Path,
    req: &LogApplicationRequest,
) -> Result<LogApplicationResponse> {
    if req.company.trim().is_empty() && req.role.trim().is_empty() && req.job_url.trim().is_empty()
    {
        bail!("Need at least company, role, or job_url to log an application");
    }

    let _lock = DataDirLock::acquire(data_dir)?;
    let today = Local::now().format("%Y-%m-%d").to_string();
    let date_applied = if req.date_applied.trim().is_empty() {
        today.clone()
    } else {
        req.date_applied.trim().to_string()
    };
    let (canonical_url, detected_ats) = canonicalize_url(&req.job_url);
    let final_url = if canonical_url.is_empty() {
        req.job_url.trim().to_string()
    } else {
        canonical_url
    };
    let status = if req.status.trim().is_empty() {
        "Applied".to_string()
    } else {
        req.status.trim().to_string()
    };
    let source = if !req.ats.trim().is_empty() {
        format!("Autofill ({})", req.ats.trim())
    } else if let Some(ats) = detected_ats {
        format!("Autofill ({ats})")
    } else {
        "Autofill".to_string()
    };

    let mut apps = read_applications(data_dir)?;
    let mut index = MatchIndex::from_applications(&apps);

    // If company/role were sparse from DOM, enrich them from a matching posting row first.
    let mut postings = if data_dir.join(POSTINGS_FILE).exists() {
        read_postings(data_dir)?
    } else {
        Vec::new()
    };

    let mut company = req.company.trim().to_string();
    let mut role = req.role.trim().to_string();
    let mut location = req.location.trim().to_string();

    let role_looks_like_confirmation = {
        let rl = role.to_ascii_lowercase();
        rl.is_empty()
            || rl.starts_with("thank you")
            || rl.contains("application submitted")
            || rl.contains("application received")
            || rl == "confirmation"
    };

    if !postings.is_empty()
        && (company.is_empty() || role_looks_like_confirmation || location.is_empty())
    {
        let mut probe = MatchIndex::default();
        probe.insert(
            0,
            MatchKey::new(
                &company,
                if role_looks_like_confirmation { "" } else { &role },
                &final_url,
                &date_applied,
            ),
        );
        if let Some(p) = postings
            .iter()
            .find(|p| probe.matches_posting(&MatchKey::new(&p.company, &p.title, &p.url, "")))
        {
            if company.is_empty() || role_looks_like_confirmation {
                company = p.company.clone();
            }
            if role_looks_like_confirmation {
                role = p.title.clone();
            }
            if location.is_empty() {
                location = p.locations.clone();
            }
        }
    }

    let incoming = Application {
        company,
        role,
        location,
        date_applied: date_applied.clone(),
        current_status: status,
        last_update_date: date_applied,
        next_step_or_deadline: String::new(),
        sources: source,
        job_url: final_url,
        notes: req.notes.trim().to_string(),
    };

    let key = MatchKey::new(
        &incoming.company,
        &incoming.role,
        &incoming.job_url,
        &incoming.date_applied,
    );

    let (action, result_app) = if let Some(existing_idx) = index.find_match(&key) {
        let existing = &mut apps[existing_idx];
        let mut changed = false;
        if existing.job_url.trim().is_empty() && !incoming.job_url.is_empty() {
            existing.job_url = incoming.job_url.clone();
            changed = true;
        }
        if !incoming.notes.is_empty() && !existing.notes.contains(&incoming.notes) {
            if !existing.notes.is_empty() {
                existing.notes.push_str(" | ");
            }
            existing.notes.push_str(&incoming.notes);
            changed = true;
        }
        let cloned = existing.clone();
        if changed {
            write_applications(data_dir, &apps)?;
            ("updated".to_string(), cloned)
        } else {
            ("duplicate".to_string(), cloned)
        }
    } else {
        let idx = apps.len();
        index.insert(idx, key);
        apps.push(incoming.clone());
        write_applications(data_dir, &apps)?;
        ("created".to_string(), incoming)
    };

    let mut marked = 0;
    if !postings.is_empty() {
        marked = index.mark_applied(&mut postings);
        if marked > 0 {
            write_postings(data_dir, &postings)?;
        }
    }

    Ok(LogApplicationResponse {
        action,
        application: result_app,
        marked_postings_applied: marked,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::write_postings;

    #[test]
    fn record_application_creates_row_marks_posting_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let posting = Posting {
            id: "p1".into(),
            company: "Acme Labs".into(),
            title: "Software Engineer Intern".into(),
            locations: "Remote".into(),
            url: "https://boards.greenhouse.io/acmelabs/jobs/12345".into(),
            ats: "greenhouse".into(),
            status: "new".into(),
            ..Default::default()
        };
        write_postings(dir.path(), &[posting]).unwrap();

        let req = LogApplicationRequest {
            company: "Acme Labs".into(),
            role: "Software Engineer Intern".into(),
            location: "Remote".into(),
            job_url: "https://boards.greenhouse.io/acmelabs/jobs/12345?gh_src=abc".into(),
            ats: "Greenhouse".into(),
            notes: "".into(),
            status: "Applied".into(),
            date_applied: "2026-12-21".into(),
        };
        let first = record_application(dir.path(), &req).unwrap();
        assert_eq!(first.action, "created");
        assert_eq!(first.marked_postings_applied, 1);

        let postings_after = read_postings(dir.path()).unwrap();
        assert_eq!(postings_after[0].status, "applied");

        let second = record_application(dir.path(), &req).unwrap();
        assert_eq!(second.action, "duplicate");
        assert_eq!(read_applications(dir.path()).unwrap().len(), 1);

        let lookup = lookup_job(
            dir.path(),
            &LookupJobRequest {
                url: "https://boards.greenhouse.io/acmelabs/jobs/12345".into(),
                company: "".into(),
                title: "".into(),
            },
        )
        .unwrap();
        assert!(lookup.already_applied);
        assert!(lookup.application.is_some());
    }
}
