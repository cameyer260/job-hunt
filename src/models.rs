use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

/// Raw posting emitted by any postings source before filtering, ranking, and deduplication.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RawPosting {
    pub source: String,
    pub source_id: Option<String>,
    pub company: String,
    pub title: String,
    pub locations: Vec<String>,
    pub remote: Option<bool>,
    pub seasons: Vec<String>,
    pub degrees: Vec<String>,
    pub category: Option<String>,
    pub posted: Option<NaiveDate>,
    pub updated: Option<NaiveDate>,
    pub url: String,
    pub ats: Option<String>,
    pub active: bool,
    pub is_visible: bool,
    /// True if the source explicitly tags or guarantees internship/co-op postings.
    pub source_is_internship: bool,
}

/// Persisted row in `postings.csv`.
/// Exact header order:
/// id,company,title,role_tier,role_track,locations,location_rank,remote,seasons,posted,updated,sources,url,ats,status,first_seen,notes
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Posting {
    pub id: String,
    pub company: String,
    pub title: String,
    pub role_tier: u8,
    #[serde(default)]
    pub role_track: String,
    pub locations: String,
    pub location_rank: u8,
    pub remote: bool,
    pub seasons: String,
    pub posted: String,
    pub updated: String,
    pub sources: String,
    pub url: String,
    pub ats: String,
    pub status: String,
    pub first_seen: String,
    pub notes: String,
}

impl Default for Posting {
    fn default() -> Self {
        Self {
            id: String::new(),
            company: String::new(),
            title: String::new(),
            role_tier: 4,
            role_track: String::new(),
            locations: String::new(),
            location_rank: 6,
            remote: false,
            seasons: "unspecified".to_string(),
            posted: String::new(),
            updated: String::new(),
            sources: String::new(),
            url: String::new(),
            ats: String::new(),
            status: "new".to_string(),
            first_seen: String::new(),
            notes: String::new(),
        }
    }
}

/// Optional structured company metadata captured from VC boards, YC, RSS, Form D, etc.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CompanyMeta {
    pub name: String,
    pub domain: Option<String>,
    pub website: Option<String>,
    pub description: Option<String>,
    pub staff_count: Option<u32>,
    pub stage: Option<String>,
    pub city: Option<String>,
    pub linkedin: Option<String>,
    pub x: Option<String>,
    pub github: Option<String>,
    pub source: String,
}

/// Raw startup lead emitted by discovery sources (SEC Form D, Funding RSS, YC, HN).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RawStartupLead {
    pub company: String,
    pub website: String,
    pub city: String,
    pub stage_or_batch: String,
    pub team_size: Option<u32>,
    pub signal: String,
    pub signal_date: Option<NaiveDate>,
    pub amount_usd: Option<u64>,
    pub source: String,
    pub yc_slug: Option<String>,
    pub contact_name: Option<String>,
    pub contact_title: Option<String>,
    pub email: Option<String>,
    pub linkedin: Option<String>,
    pub x: Option<String>,
    pub description: Option<String>,
    pub notes: Option<String>,
    /// True when the startup's core product is pure software / AI / devtools / SaaS (ranked above
    /// broader SWE-hiring startups in adjacent industries like hardware, biotech, or logistics).
    #[serde(default)]
    pub sw_ai_focus: Option<bool>,
}

/// Persisted row in `outreach.csv`.
/// Exact header order:
/// id,company,website,city,location_rank,stage_or_batch,team_size,signal,signal_date,signal_score,source,yc_slug,contact_name,contact_title,email,email_confidence,linkedin,x,brief_path,status,sent_date,follow_up_date,notes
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OutreachLead {
    pub id: String,
    pub company: String,
    pub website: String,
    pub city: String,
    pub location_rank: u8,
    pub stage_or_batch: String,
    pub team_size: String,
    pub signal: String,
    pub signal_date: String,
    pub signal_score: f64,
    pub source: String,
    pub yc_slug: String,
    pub contact_name: String,
    pub contact_title: String,
    pub email: String,
    pub email_confidence: String,
    pub linkedin: String,
    pub x: String,
    pub brief_path: String,
    pub status: String,
    pub sent_date: String,
    pub follow_up_date: String,
    pub notes: String,
}

impl OutreachLead {
    pub fn needs_enrichment(&self) -> bool {
        self.status.eq_ignore_ascii_case("go")
            && (self.email.trim().is_empty() || self.linkedin.trim().is_empty() || self.contact_name.trim().is_empty())
    }

    pub fn needs_brief(&self, data_dir: &std::path::Path, force: bool) -> bool {
        self.status.eq_ignore_ascii_case("go")
            && (force || self.brief_path.trim().is_empty() || !data_dir.join(&self.brief_path).is_file())
    }
}

impl Default for OutreachLead {
    fn default() -> Self {
        Self {
            id: String::new(),
            company: String::new(),
            website: String::new(),
            city: String::new(),
            location_rank: 6,
            stage_or_batch: String::new(),
            team_size: String::new(),
            signal: String::new(),
            signal_date: String::new(),
            signal_score: 0.0,
            source: String::new(),
            yc_slug: String::new(),
            contact_name: String::new(),
            contact_title: String::new(),
            email: String::new(),
            email_confidence: String::new(),
            linkedin: String::new(),
            x: String::new(),
            brief_path: String::new(),
            status: "new".to_string(),
            sent_date: String::new(),
            follow_up_date: String::new(),
            notes: String::new(),
        }
    }
}

/// Persisted row in `applications.csv` (unchanged user schema).
/// Exact header order:
/// Company,Role,Location,Date Applied,Current Status,Last Update Date,Next Step / Deadline,Source(s),Job URL,Notes
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Application {
    #[serde(rename = "Company")]
    pub company: String,
    #[serde(rename = "Role")]
    pub role: String,
    #[serde(rename = "Location")]
    pub location: String,
    #[serde(rename = "Date Applied")]
    pub date_applied: String,
    #[serde(rename = "Current Status")]
    pub current_status: String,
    #[serde(rename = "Last Update Date")]
    pub last_update_date: String,
    #[serde(rename = "Next Step / Deadline")]
    pub next_step_or_deadline: String,
    #[serde(rename = "Source(s)")]
    pub sources: String,
    #[serde(rename = "Job URL")]
    pub job_url: String,
    #[serde(rename = "Notes")]
    pub notes: String,
}

/// Simplify CSV export row (`Simplify_Tracked_Jobs_YYYY-MM-DD.csv`).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SimplifyCsvRow {
    #[serde(rename = "Job Title", default)]
    pub job_title: String,
    #[serde(rename = "Company Name", default)]
    pub company_name: String,
    #[serde(rename = "Location", default)]
    pub location: String,
    #[serde(rename = "Job URL", default)]
    pub job_url: String,
    #[serde(rename = "Applied Date", default)]
    pub applied_date: String,
    #[serde(rename = "Status", default)]
    pub status: String,
    #[serde(rename = "Status Date", default)]
    pub status_date: String,
    #[serde(rename = "Archived", default)]
    pub archived: String,
    #[serde(rename = "Date Archived", default)]
    pub date_archived: String,
    #[serde(rename = "Notes", default)]
    pub notes: String,
    #[serde(rename = "job_type", default)]
    pub job_type: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceStatus {
    Ok,
    Partial,
    Failed,
}

/// Per-source execution telemetry used for terminal summaries, drift detection, and `runs.jsonl`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceResult {
    pub source_name: String,
    pub status: SourceStatus,
    pub http_status: Option<u16>,
    pub fetched_count: usize,
    pub kept_count: usize,
    pub duration_ms: u64,
    pub warnings: Vec<String>,
    pub error: Option<String>,
}

impl SourceResult {
    pub fn ok(
        source_name: impl Into<String>,
        http_status: Option<u16>,
        fetched_count: usize,
        kept_count: usize,
        duration_ms: u64,
    ) -> Self {
        Self {
            source_name: source_name.into(),
            status: SourceStatus::Ok,
            http_status,
            fetched_count,
            kept_count,
            duration_ms,
            warnings: Vec::new(),
            error: None,
        }
    }

    pub fn failed(
        source_name: impl Into<String>,
        http_status: Option<u16>,
        duration_ms: u64,
        error: impl Into<String>,
    ) -> Self {
        Self {
            source_name: source_name.into(),
            status: SourceStatus::Failed,
            http_status,
            fetched_count: 0,
            kept_count: 0,
            duration_ms,
            warnings: Vec::new(),
            error: Some(error.into()),
        }
    }
}

/// Structured report appended as a JSON line to `~/.local/state/job-hunt/logs/runs.jsonl`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunReport {
    pub run_id: String,
    pub command: String,
    pub started_at: DateTime<Utc>,
    pub finished_at: DateTime<Utc>,
    pub duration_ms: u64,
    pub sources: Vec<SourceResult>,
    pub warnings: Vec<String>,
    pub summary: String,
}

/// Contact candidate extracted during enrichment waterfall.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ContactCandidate {
    pub name: String,
    pub title: String,
    pub email: Option<String>,
    pub email_confidence: Option<String>,
    pub linkedin: Option<String>,
    pub x: Option<String>,
    pub bio: Option<String>,
    pub source: String,
}
