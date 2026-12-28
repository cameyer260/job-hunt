pub mod ai_draft;
pub mod install;
pub mod native_host;
pub mod tracker;

use crate::config::{expand_tilde, AutofillConfig};
use crate::storage::{
    read_profile, sanitize_slug, write_json_atomic, DataDirLock, AUTOFILL_ANSWERS_FILE,
    AUTOFILL_PROFILE_FILE,
};
use anyhow::{bail, Context, Result};
use chrono::Utc;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

pub const MAX_RESUME_BYTES: usize = 650 * 1024; // ~867 KB base64 — safely under Chrome's 1 MB Native Messaging limit

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AutofillProfile {
    #[serde(default)]
    pub personal: PersonalInfo,
    #[serde(default)]
    pub work_authorization: WorkAuthorization,
    #[serde(default)]
    pub education: Vec<EducationEntry>,
    #[serde(default)]
    pub experience: Vec<ExperienceEntry>,
    #[serde(default)]
    pub eeo: EeoDefaults,
    #[serde(default)]
    pub defaults: ScreeningDefaults,
    #[serde(default)]
    pub resumes: ResumeCollection,
    #[serde(default)]
    pub skills: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PersonalInfo {
    #[serde(default)]
    pub first_name: String,
    #[serde(default)]
    pub last_name: String,
    #[serde(default)]
    pub preferred_name: String,
    #[serde(default)]
    pub full_name: String,
    #[serde(default)]
    pub email: String,
    #[serde(default)]
    pub phone: String,
    #[serde(default)]
    pub phone_device_type: String,
    #[serde(default)]
    pub address_line1: String,
    #[serde(default)]
    pub address_line2: String,
    #[serde(default)]
    pub city: String,
    #[serde(default)]
    pub county: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub state_abbr: String,
    #[serde(default)]
    pub postal_code: String,
    #[serde(default)]
    pub country: String,
    #[serde(default)]
    pub linkedin: String,
    #[serde(default)]
    pub github: String,
    #[serde(default)]
    pub portfolio: String,
    #[serde(default)]
    pub x_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkAuthorization {
    #[serde(default = "default_true")]
    pub us_authorized: bool,
    #[serde(default)]
    pub requires_sponsorship: bool,
    #[serde(default = "default_true")]
    pub us_citizen: bool,
    #[serde(default = "default_true")]
    pub over_18: bool,
    #[serde(default)]
    pub citizenship_status: String,
}

impl Default for WorkAuthorization {
    fn default() -> Self {
        Self {
            us_authorized: true,
            requires_sponsorship: false,
            us_citizen: true,
            over_18: true,
            citizenship_status: "US Citizen".to_string(),
        }
    }
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EducationEntry {
    #[serde(default)]
    pub school: String,
    #[serde(default)]
    pub degree: String,
    #[serde(default)]
    pub degree_level: String,
    #[serde(default)]
    pub field_of_study: String,
    #[serde(default)]
    pub minor: String,
    #[serde(default)]
    pub gpa: String,
    #[serde(default)]
    pub start_month: Option<u8>,
    #[serde(default)]
    pub start_year: Option<u16>,
    #[serde(default)]
    pub end_month: Option<u8>,
    #[serde(default)]
    pub end_year: Option<u16>,
    #[serde(default)]
    pub currently_attending: bool,
    #[serde(default)]
    pub location: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExperienceEntry {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub company: String,
    #[serde(default)]
    pub location: String,
    #[serde(default)]
    pub start_month: Option<u8>,
    #[serde(default)]
    pub start_year: Option<u16>,
    #[serde(default)]
    pub end_month: Option<u8>,
    #[serde(default)]
    pub end_year: Option<u16>,
    #[serde(default)]
    pub currently_working: bool,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EeoDefaults {
    /// "Yes" / "No" / "Decline to self-identify"
    #[serde(default)]
    pub hispanic_or_latino: String,
    /// Primary race/ethnicity choice (e.g. "Hispanic or Latino")
    #[serde(default)]
    pub race: String,
    /// Fallback when Hispanic/Latino is asked separately and Race lists only racial categories (e.g. "White")
    #[serde(default)]
    pub race_fallback: String,
    #[serde(default)]
    pub gender: String,
    #[serde(default)]
    pub sexual_orientation: String,
    #[serde(default)]
    pub transgender: String,
    #[serde(default)]
    pub veteran_status: String,
    #[serde(default)]
    pub disability_status: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScreeningDefaults {
    #[serde(default)]
    pub how_did_you_hear: String,
    #[serde(default)]
    pub willing_to_relocate: String,
    #[serde(default)]
    pub previously_worked_here: String,
    #[serde(default)]
    pub related_to_employee: String,
    #[serde(default)]
    pub contractual_restrictions: String,
    #[serde(default)]
    pub used_prior_names: String,
    #[serde(default)]
    pub can_perform_essential_functions: String,
    #[serde(default)]
    pub consent_sms: String,
    #[serde(default)]
    pub target_season: String,
    #[serde(default)]
    pub earliest_start_date: String,
    #[serde(default)]
    pub desired_salary: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ResumeCollection {
    #[serde(default)]
    pub default: String,
    #[serde(default)]
    pub variants: Vec<ResumeVariant>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ResumeVariant {
    pub id: String,
    pub label: String,
    pub path: String,
    #[serde(default)]
    pub keywords: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AnswerMemory {
    #[serde(default)]
    pub answers: BTreeMap<String, SavedAnswer>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SavedAnswer {
    pub question: String,
    pub answer: String,
    #[serde(default)]
    pub ats: String,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub use_count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResumePayload {
    pub id: String,
    pub label: String,
    pub filename: String,
    pub mime_type: String,
    pub size_bytes: usize,
    pub data_base64: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PruneStats {
    pub traces_removed: usize,
    pub bugs_removed: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogEntrySummary {
    pub kind: String,
    pub filename: String,
    pub path: String,
    pub modified_at: String,
    pub size_bytes: u64,
    pub ats: Option<String>,
    pub company: Option<String>,
    pub url: Option<String>,
    pub filled_count: Option<u64>,
    pub failed_count: Option<u64>,
}

pub fn autofill_profile_path(data_dir: &Path) -> PathBuf {
    data_dir.join(AUTOFILL_PROFILE_FILE)
}

pub fn autofill_answers_path(data_dir: &Path) -> PathBuf {
    data_dir.join(AUTOFILL_ANSWERS_FILE)
}

pub fn autofill_logs_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("autofill-logs")
}

pub fn autofill_bugs_dir(state_dir: &Path) -> PathBuf {
    autofill_logs_dir(state_dir).join("bugs")
}

pub fn read_autofill_profile(data_dir: &Path) -> Result<Option<AutofillProfile>> {
    let path = autofill_profile_path(data_dir);
    if !path.exists() {
        return Ok(None);
    }
    let raw = fs::read_to_string(&path)
        .with_context(|| format!("Failed to read {}", path.display()))?;
    let profile: AutofillProfile =
        serde_json::from_str(&raw).with_context(|| format!("Invalid JSON in {}", path.display()))?;
    Ok(Some(profile))
}

pub fn write_autofill_profile(data_dir: &Path, profile: &AutofillProfile) -> Result<PathBuf> {
    let _lock = DataDirLock::acquire(data_dir)?;
    let path = autofill_profile_path(data_dir);
    write_json_atomic(&path, profile)?;
    Ok(path)
}

pub fn read_answer_memory(data_dir: &Path) -> Result<AnswerMemory> {
    let path = autofill_answers_path(data_dir);
    if !path.exists() {
        return Ok(AnswerMemory::default());
    }
    let raw = fs::read_to_string(&path)
        .with_context(|| format!("Failed to read {}", path.display()))?;
    let mem: AnswerMemory =
        serde_json::from_str(&raw).with_context(|| format!("Invalid JSON in {}", path.display()))?;
    Ok(mem)
}

pub fn normalize_question_key(question: &str) -> String {
    let mut out = String::with_capacity(question.len());
    let mut prev_space = false;
    for ch in question.trim().to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_space = false;
        } else if !prev_space && !out.is_empty() {
            out.push(' ');
            prev_space = true;
        }
    }
    out.trim().to_string()
}

pub fn save_answer_memory(
    data_dir: &Path,
    question: &str,
    answer: &str,
    ats: &str,
) -> Result<(String, SavedAnswer)> {
    let key = normalize_question_key(question);
    if key.is_empty() {
        bail!("Question cannot be empty");
    }
    let _lock = DataDirLock::acquire(data_dir)?;
    let mut mem = read_answer_memory(data_dir)?;
    let now = Utc::now().to_rfc3339();
    let entry = mem.answers.entry(key.clone()).or_default();
    entry.question = question.trim().to_string();
    entry.answer = answer.trim().to_string();
    if !ats.trim().is_empty() {
        entry.ats = ats.trim().to_string();
    }
    entry.updated_at = now;
    entry.use_count = entry.use_count.saturating_add(1);
    let saved = entry.clone();
    write_json_atomic(&autofill_answers_path(data_dir), &mem)?;
    Ok((key, saved))
}

pub fn delete_answer_memory(data_dir: &Path, key_or_question: &str) -> Result<bool> {
    let _lock = DataDirLock::acquire(data_dir)?;
    let mut mem = read_answer_memory(data_dir)?;
    let normalized = normalize_question_key(key_or_question);
    let removed = mem.answers.remove(key_or_question).is_some()
        || (!normalized.is_empty() && mem.answers.remove(&normalized).is_some());
    if removed {
        write_json_atomic(&autofill_answers_path(data_dir), &mem)?;
    }
    Ok(removed)
}

pub fn read_resume_base64(
    profile: &AutofillProfile,
    variant_id: Option<&str>,
) -> Result<ResumePayload> {
    let chosen_id = variant_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(profile.resumes.default.as_str());

    let variant = profile
        .resumes
        .variants
        .iter()
        .find(|v| v.id == chosen_id)
        .or_else(|| profile.resumes.variants.first())
        .with_context(|| "No resume variants configured in autofill.json")?;

    let path = expand_tilde(&variant.path);
    if !path.is_file() {
        bail!("Resume file not found: {}", path.display());
    }
    let bytes =
        fs::read(&path).with_context(|| format!("Failed to read resume {}", path.display()))?;
    if bytes.is_empty() {
        bail!("Resume file is empty: {}", path.display());
    }
    if bytes.len() > MAX_RESUME_BYTES {
        bail!(
            "Resume {} is {} bytes (max {} bytes for Chrome Native Messaging)",
            path.display(),
            bytes.len(),
            MAX_RESUME_BYTES
        );
    }
    let filename = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("resume.pdf")
        .to_string();
    let mime_type = if filename.to_ascii_lowercase().ends_with(".docx") {
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
    } else {
        "application/pdf"
    };

    Ok(ResumePayload {
        id: variant.id.clone(),
        label: variant.label.clone(),
        filename,
        mime_type: mime_type.to_string(),
        size_bytes: bytes.len(),
        data_base64: base64_encode(&bytes),
    })
}

/// Initialize `<data_dir>/autofill.json` from `profile.md` (if present) and scan a resume folder.
pub fn init_autofill_profile(
    data_dir: &Path,
    resume_dir: Option<&Path>,
    force: bool,
) -> Result<PathBuf> {
    let target = autofill_profile_path(data_dir);
    if target.exists() && !force {
        bail!(
            "{} already exists (pass --force to overwrite)",
            target.display()
        );
    }

    let mut profile = AutofillProfile {
        personal: PersonalInfo {
            phone_device_type: "Mobile".to_string(),
            country: "United States".to_string(),
            ..Default::default()
        },
        work_authorization: WorkAuthorization::default(),
        eeo: EeoDefaults {
            hispanic_or_latino: "Decline to self-identify".to_string(),
            race: "Decline to self-identify".to_string(),
            race_fallback: "Decline to self-identify".to_string(),
            gender: "Decline to self-identify".to_string(),
            sexual_orientation: "Decline to self-identify".to_string(),
            transgender: "Decline to self-identify".to_string(),
            veteran_status: "I am not a protected veteran".to_string(),
            disability_status: "No, I do not have a disability".to_string(),
        },
        defaults: ScreeningDefaults {
            how_did_you_hear: "Job Board".to_string(),
            willing_to_relocate: "Yes".to_string(),
            previously_worked_here: "No".to_string(),
            related_to_employee: "No".to_string(),
            contractual_restrictions: "No".to_string(),
            used_prior_names: "No".to_string(),
            can_perform_essential_functions: "Yes".to_string(),
            consent_sms: "No".to_string(),
            target_season: "Summer 2027".to_string(),
            earliest_start_date: "2027-05-15".to_string(),
            desired_salary: "$90,000".to_string(),
        },
        ..Default::default()
    };

    if let Ok(md) = read_profile(data_dir) {
        populate_from_profile_md(&mut profile, &md);
    }

    let default_resume_dir = expand_tilde("~/Documents/resume");
    let scan_dir = resume_dir.unwrap_or(&default_resume_dir);
    if scan_dir.is_dir() {
        profile.resumes = discover_resumes(scan_dir);
    }

    write_autofill_profile(data_dir, &profile)
}

fn populate_from_profile_md(profile: &mut AutofillProfile, md: &str) {
    let grab = |pattern: &str| -> Option<String> {
        let re = Regex::new(pattern).ok()?;
        let caps = re.captures(md)?;
        let val = caps.get(1)?.as_str().trim().to_string();
        (!val.is_empty()).then_some(val)
    };

    if let Some(name) = grab(r"(?m)^\s*-\s*\*\*Name:\*\*\s*(.+)$") {
        profile.personal.full_name = name.clone();
        let parts: Vec<&str> = name.split_whitespace().collect();
        if let Some(first) = parts.first() {
            profile.personal.first_name = (*first).to_string();
            profile.personal.preferred_name = (*first).to_string();
        }
        if parts.len() > 1 {
            profile.personal.last_name = parts[1..].join(" ");
        }
    }
    if let Some(email) = grab(r"(?m)^\s*-\s*\*\*Email:\*\*\s*(\S+)") {
        profile.personal.email = email;
    }
    if let Some(linkedin) = grab(r"(?m)(https?://(?:www\.)?linkedin\.com/in/[^\s)]+)") {
        profile.personal.linkedin = linkedin;
    }
    if let Some(github) = grab(r"(?m)(https?://(?:www\.)?github\.com/[^\s)]+)") {
        profile.personal.github = github;
    }
    if let Some(portfolio) = grab(r"(?m)^\s*-\s*\*\*Portfolio[^:]*:\*\*\s*(https?://[^\s)]+)") {
        profile.personal.portfolio = portfolio;
    }
    if let Some(x_url) = grab(r"(?m)(https?://(?:www\.)?(?:x|twitter)\.com/[^\s)]+)") {
        profile.personal.x_url = x_url;
    }

    if let Some(edu_line) = grab(r"(?m)^\s*-\s*\*\*Education:\*\*\s*(.+)$") {
        let mut edu = EducationEntry {
            degree: "Bachelor of Science".to_string(),
            degree_level: "Bachelor's".to_string(),
            currently_attending: true,
            ..Default::default()
        };
        if let Some(caps) = Regex::new(r"B\.?S\.?\s+in\s+([^,|—-]+)").ok().and_then(|r| r.captures(&edu_line)) {
            edu.field_of_study = caps[1].trim().to_string();
        }
        if let Some(caps) = Regex::new(r"Minor\s+in\s+([^—|-]+)").ok().and_then(|r| r.captures(&edu_line)) {
            edu.minor = caps[1].trim().to_string();
        }
        if let Some(caps) = Regex::new(r"[—-]\s*([^,|]+?)(?:\s*\([^)]+\))?\s*,\s*([A-Z][a-z]{2})\s+(\d{4})\s*[–-]\s*([A-Z][a-z]{2})\s+(\d{4})").ok().and_then(|r| r.captures(&edu_line)) {
            edu.school = caps[1].trim().to_string();
            edu.start_month = parse_month_abbr(&caps[2]);
            edu.start_year = caps[3].parse().ok();
            edu.end_month = parse_month_abbr(&caps[4]);
            edu.end_year = caps[5].parse().ok();
        }
        if let Some(caps) = Regex::new(r"GPA:\s*([0-9.]+)").ok().and_then(|r| r.captures(&edu_line)) {
            edu.gpa = caps[1].trim().to_string();
        }
        if !edu.school.is_empty() || !edu.field_of_study.is_empty() {
            profile.education.push(edu);
        }
    }

    // Extract experience entries from `### Title — Company ... | Mon YYYY – Mon YYYY (Loc)`
    let exp_section = md
        .split("## Experience")
        .nth(1)
        .map(|s| s.split("\n## ").next().unwrap_or(s))
        .unwrap_or("");
    if !exp_section.is_empty() {
        let heading_re = Regex::new(
            r"(?m)^###\s+(.+?)\s+[—-]\s+([^|]+?)\s*\|\s*([A-Za-z0-9 ]+?)\s*[–-]\s*([A-Za-z0-9 ]+?)(?:\s*\(([^)]+)\))?\s*$",
        )
        .unwrap();
        let matches: Vec<_> = heading_re.captures_iter(exp_section).collect();
        let backtick_re = Regex::new(r"\s*\(`[^`]+`\)\s*").unwrap();
        for (idx, caps) in matches.iter().enumerate() {
            let full_match = caps.get(0).unwrap();
            let body_start = full_match.end();
            let body_end = matches
                .get(idx + 1)
                .map(|next| next.get(0).unwrap().start())
                .unwrap_or(exp_section.len());
            let body = exp_section[body_start..body_end].trim();
            let title = caps[1].trim().to_string();
            let company = backtick_re
                .replace_all(caps[2].trim(), "")
                .trim()
                .to_string();
            let (start_month, start_year) = parse_month_year(caps[3].trim());
            let end_raw = caps[4].trim();
            let currently_working = end_raw.eq_ignore_ascii_case("present");
            let (end_month, end_year) = if currently_working {
                (None, None)
            } else {
                parse_month_year(end_raw)
            };
            let location = caps
                .get(5)
                .map(|m| m.as_str().trim().to_string())
                .unwrap_or_default();
            let bullets: Vec<String> = body
                .lines()
                .map(str::trim)
                .filter(|l| l.starts_with("- "))
                .filter(|l| !l.contains("Founder endorsement"))
                .map(|l| l.trim_start_matches("- ").replace("**", "").trim().to_string())
                .collect();
            profile.experience.push(ExperienceEntry {
                title,
                company,
                location,
                start_month,
                start_year,
                end_month,
                end_year,
                currently_working,
                description: bullets.join("\n"),
            });
        }
    }

    // Extract clean ATS-friendly skills from `## Technical Skills`
    let skills_section = md
        .split("## Technical Skills")
        .nth(1)
        .map(|s| s.split("\n## ").next().unwrap_or(s))
        .unwrap_or("");
    if !skills_section.is_empty() {
        profile.skills = parse_technical_skills(skills_section);
    }
}

fn parse_technical_skills(section: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let prefix_re = Regex::new(r"^\s*-\s*\*\*[^*]+:\*\*\s*").unwrap();

    let clean_fragment = |raw: &str| -> String {
        let mut s = raw
            .replace('`', "")
            .replace("**", "")
            .trim()
            .trim_matches(|c: char| matches!(c, '(' | ')' | '.' | ';'))
            .trim()
            .to_string();
        for lead in ["plus ", "and ", "e.g. "] {
            if s.to_ascii_lowercase().starts_with(lead) {
                s = s[lead.len()..].trim().to_string();
            }
        }
        if let Some((head, _)) = s.split_once(" for ") {
            s = head.trim().to_string();
        }
        s
    };

    let mut push_skill = |raw: &str| {
        let s = clean_fragment(raw);
        for part in split_skill_slashes(&s) {
            let p = part.trim().to_string();
            // Keep clean concrete skills (skip empty or overly prose-heavy fragments)
            if p.len() < 2 || p.len() > 36 || p.split_whitespace().count() > 4 {
                continue;
            }
            let key = p.to_ascii_lowercase();
            if seen.insert(key) {
                out.push(p);
            }
        }
    };

    for line in section.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('-') {
            continue;
        }
        let body = prefix_re.replace(trimmed, "");
        // Split top-level commas while also extracting parenthetical sub-skills
        let mut cur = String::new();
        let mut depth = 0u32;
        let mut top_chunks = Vec::new();
        for ch in body.chars() {
            match ch {
                '(' => {
                    depth += 1;
                    cur.push(ch);
                }
                ')' => {
                    depth = depth.saturating_sub(1);
                    cur.push(ch);
                }
                ',' if depth == 0 => {
                    top_chunks.push(std::mem::take(&mut cur));
                }
                _ => cur.push(ch),
            }
        }
        if !cur.trim().is_empty() {
            top_chunks.push(cur);
        }

        for chunk in top_chunks {
            let chunk = chunk.trim();
            if chunk.is_empty() {
                continue;
            }
            if let Some((before, rest)) = chunk.split_once('(') {
                let inside = rest.rsplit_once(')').map(|(i, _)| i).unwrap_or(rest);
                let before = before.trim();
                if !before.is_empty() {
                    for part in split_skill_slashes(before) {
                        push_skill(&part);
                    }
                }
                // Extract comma/slash separated sub-items inside parentheses
                for sub in inside.split(',') {
                    for part in split_skill_slashes(sub.trim()) {
                        push_skill(&part);
                    }
                }
            } else {
                for part in split_skill_slashes(chunk) {
                    push_skill(&part);
                }
            }
        }
    }
    out
}

fn split_skill_slashes(item: &str) -> Vec<String> {
    // Keep canonical slash terms intact (`CI/CD`, `HTML/CSS`, `Linux/Unix`)
    let lower = item.to_ascii_lowercase();
    if matches!(lower.as_str(), "ci/cd" | "html/css" | "linux/unix" | "tcp/ip") {
        return vec![item.to_string()];
    }
    if item.contains(" / ") {
        return item.split(" / ").map(|s| s.trim().to_string()).collect();
    }
    if item.contains('/') && !item.contains(' ') {
        return item.split('/').map(|s| s.trim().to_string()).collect();
    }
    vec![item.to_string()]
}

fn parse_month_abbr(s: &str) -> Option<u8> {
    match s.trim().to_ascii_lowercase().get(..3)? {
        "jan" => Some(1),
        "feb" => Some(2),
        "mar" => Some(3),
        "apr" => Some(4),
        "may" => Some(5),
        "jun" => Some(6),
        "jul" => Some(7),
        "aug" => Some(8),
        "sep" => Some(9),
        "oct" => Some(10),
        "nov" => Some(11),
        "dec" => Some(12),
        _ => None,
    }
}

fn parse_month_year(s: &str) -> (Option<u8>, Option<u16>) {
    let parts: Vec<&str> = s.split_whitespace().collect();
    match parts.as_slice() {
        [m, y] => (parse_month_abbr(m), y.parse().ok()),
        [y] => (Some(1), y.parse().ok()),
        _ => (None, None),
    }
}

pub fn discover_resumes(resume_dir: &Path) -> ResumeCollection {
    let mut variants = Vec::new();
    let mut default_id = String::new();

    // Scan immediate subdirectories first for named role-tailored PDFs (e.g. traditional-swe-intern/)
    let mut subdirs: Vec<PathBuf> = fs::read_dir(resume_dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    subdirs.sort();

    for dir in subdirs {
        let dir_name = match dir.file_name().and_then(|s| s.to_str()) {
            Some(name) if !name.starts_with('.') && name != "ats-checks" => name,
            _ => continue,
        };
        let pdf = fs::read_dir(&dir)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .find(|p| {
                p.is_file()
                    && p.extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
            });
        let Some(pdf_path) = pdf else {
            continue;
        };
        let id = sanitize_slug(dir_name);
        let label = dir_name
            .split(['-', '_'])
            .filter(|w| !w.is_empty())
            .map(|w| {
                if w.eq_ignore_ascii_case("swe") {
                    "SWE".to_string()
                } else {
                    let mut chars = w.chars();
                    match chars.next() {
                        Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
                        None => String::new(),
                    }
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
        let keywords = keywords_for_resume_slug(&id);
        if id == "traditional-swe-intern" || id.starts_with("general-swe") {
            default_id = id.clone();
        }
        variants.push(ResumeVariant {
            id,
            label,
            path: pdf_path.display().to_string(),
            keywords,
        });
    }

    // Fall back to newest top-level PDF only if no role subfolders were found
    if variants.is_empty() {
        let mut top_pdfs: Vec<PathBuf> = fs::read_dir(resume_dir)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
            })
            .collect();
        top_pdfs.sort();
        if let Some(p) = top_pdfs.last() {
            default_id = "default".to_string();
            variants.push(ResumeVariant {
                id: default_id.clone(),
                label: p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("resume.pdf")
                    .to_string(),
                path: p.display().to_string(),
                keywords: vec!["software".into(), "backend".into(), "frontend".into()],
            });
        }
    } else if default_id.is_empty() {
        default_id = variants[0].id.clone();
    }

    ResumeCollection {
        default: default_id,
        variants,
    }
}

fn keywords_for_resume_slug(slug: &str) -> Vec<String> {
    match slug {
        "forward-deployed-engineer" => vec![
            "forward deployed".into(),
            "fde".into(),
            "deployment strategist".into(),
            "field engineer".into(),
        ],
        "cloud-devops-infra" => vec![
            "cloud".into(),
            "devops".into(),
            "infrastructure".into(),
            "infra".into(),
            "sre".into(),
            "site reliability".into(),
            "platform".into(),
        ],
        "cybersecurity" => vec![
            "security".into(),
            "cyber".into(),
            "appsec".into(),
            "infosec".into(),
            "red team".into(),
            "threat".into(),
        ],
        "data-analytics-engineer" => vec![
            "data engineer".into(),
            "analytics".into(),
            "data platform".into(),
            "etl".into(),
            "bi engineer".into(),
        ],
        "enterprise-systems" => vec![
            "enterprise".into(),
            "erp".into(),
            "sap".into(),
            "salesforce".into(),
            "it systems".into(),
        ],
        "sales-solutions-engineer" => vec![
            "solutions engineer".into(),
            "sales engineer".into(),
            "solutions architect".into(),
            "pre-sales".into(),
            "customer engineer".into(),
        ],
        "traditional-swe-intern" => vec![
            "traditional".into(),
            "software development".into(),
            "sde".into(),
        ],
        _ => slug
            .split('-')
            .filter(|w| w.len() >= 3)
            .map(|w| w.to_string())
            .collect(),
    }
}

/// Write a routine fill trace log and enforce TTL + max-file cap.
pub fn write_trace_log(
    state_dir: &Path,
    cfg: &AutofillConfig,
    payload: &Value,
) -> Result<(PathBuf, PruneStats)> {
    let dir = autofill_logs_dir(state_dir);
    fs::create_dir_all(&dir)?;
    let ts = Utc::now().format("%Y%m%d-%H%M%S");
    let ats = payload
        .get("ats")
        .and_then(Value::as_str)
        .map(sanitize_slug)
        .unwrap_or_else(|| "unknown".to_string());
    let company = payload
        .get("company")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(sanitize_slug)
        .unwrap_or_else(|| "page".to_string());
    let path = unique_log_path(&dir, &format!("{ts}-{ats}-{company}"), "json");
    write_json_atomic(&path, payload)?;
    let stats = prune_autofill_logs(state_dir, cfg);
    Ok((path, stats))
}

/// Write a sanitized bug capture (JSON metadata/trace + optional `.html` form snapshot) and enforce TTL.
pub fn write_bug_snapshot(
    state_dir: &Path,
    cfg: &AutofillConfig,
    payload: &Value,
) -> Result<(PathBuf, Option<PathBuf>, PruneStats)> {
    let dir = autofill_bugs_dir(state_dir);
    fs::create_dir_all(&dir)?;
    let ts = Utc::now().format("%Y%m%d-%H%M%S");
    let ats = payload
        .get("ats")
        .and_then(Value::as_str)
        .map(sanitize_slug)
        .unwrap_or_else(|| "unknown".to_string());
    let company = payload
        .get("company")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(sanitize_slug)
        .unwrap_or_else(|| "page".to_string());
    let stem = format!("{ts}-{ats}-{company}");
    let json_path = unique_log_path(&dir, &stem, "json");

    let mut html_path = None;
    let mut cleaned = payload.clone();
    if let Some(html) = payload.get("sanitized_html").and_then(Value::as_str) {
        if !html.is_empty() {
            let hp = json_path.with_extension("html");
            fs::write(&hp, html)?;
            html_path = Some(hp.clone());
            if let Some(obj) = cleaned.as_object_mut() {
                obj.remove("sanitized_html");
                obj.insert(
                    "html_snapshot_file".to_string(),
                    Value::String(
                        hp.file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or_default()
                            .to_string(),
                    ),
                );
            }
        }
    }

    write_json_atomic(&json_path, &cleaned)?;
    let stats = prune_autofill_logs(state_dir, cfg);
    Ok((json_path, html_path, stats))
}

fn unique_log_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let first = dir.join(format!("{stem}.{ext}"));
    if !first.exists() {
        return first;
    }
    for n in 2..=999 {
        let cand = dir.join(format!("{stem}-{n}.{ext}"));
        if !cand.exists() {
            return cand;
        }
    }
    dir.join(format!("{stem}-{}.{ext}", Utc::now().timestamp_millis()))
}

/// Prune autofill trace logs and bug snapshots by TTL and max file cap.
pub fn prune_autofill_logs(state_dir: &Path, cfg: &AutofillConfig) -> PruneStats {
    let traces_removed = prune_dir(
        &autofill_logs_dir(state_dir),
        cfg.trace_ttl_days,
        cfg.max_trace_files,
        &["json"],
    );
    let bugs_removed = prune_dir(
        &autofill_bugs_dir(state_dir),
        cfg.bug_ttl_days,
        cfg.max_bug_files,
        &["json"],
    );
    PruneStats {
        traces_removed,
        bugs_removed,
    }
}

fn prune_dir(dir: &Path, ttl_days: u64, max_files: usize, primary_exts: &[&str]) -> usize {
    if !dir.is_dir() {
        return 0;
    }
    let now = SystemTime::now();
    let max_age = Duration::from_secs(ttl_days.saturating_mul(86_400));
    let mut entries: Vec<(SystemTime, PathBuf)> = Vec::new();
    let mut removed = 0usize;

    let Ok(read) = fs::read_dir(dir) else {
        return 0;
    };
    for entry in read.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !primary_exts.iter().any(|e| *e == ext) {
            continue;
        }
        let modified = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        let expired = ttl_days > 0
            && now
                .duration_since(modified)
                .is_ok_and(|age| age > max_age);
        if expired {
            if remove_log_and_companion(&path) {
                removed += 1;
            }
        } else {
            entries.push((modified, path));
        }
    }

    if max_files > 0 && entries.len() > max_files {
        // Newest first, remove everything past max_files
        entries.sort_by_key(|a| std::cmp::Reverse(a.0));
        for (_, path) in entries.into_iter().skip(max_files) {
            if remove_log_and_companion(&path) {
                removed += 1;
            }
        }
    }

    removed
}

fn remove_log_and_companion(json_path: &Path) -> bool {
    let ok = fs::remove_file(json_path).is_ok();
    let companion_html = json_path.with_extension("html");
    if companion_html.is_file() {
        let _ = fs::remove_file(companion_html);
    }
    ok
}

pub fn list_logs(state_dir: &Path, bugs_only: bool, limit: usize) -> Vec<LogEntrySummary> {
    let mut out = Vec::new();
    let dirs: Vec<(&str, PathBuf)> = if bugs_only {
        vec![("bug", autofill_bugs_dir(state_dir))]
    } else {
        vec![
            ("bug", autofill_bugs_dir(state_dir)),
            ("trace", autofill_logs_dir(state_dir)),
        ]
    };

    for (kind, dir) in dirs {
        let Ok(read) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in read.flatten() {
            let path = entry.path();
            if !path.is_file()
                || path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_none_or(|e| !e.eq_ignore_ascii_case("json"))
            {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let modified = meta
                .modified()
                .ok()
                .map(|t| chrono::DateTime::<Utc>::from(t).to_rfc3339())
                .unwrap_or_default();
            let parsed = fs::read_to_string(&path)
                .ok()
                .and_then(|s| serde_json::from_str::<Value>(&s).ok());
            out.push(LogEntrySummary {
                kind: kind.to_string(),
                filename: path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default()
                    .to_string(),
                path: path.display().to_string(),
                modified_at: modified,
                size_bytes: meta.len(),
                ats: parsed
                    .as_ref()
                    .and_then(|v| v.get("ats"))
                    .and_then(Value::as_str)
                    .map(String::from),
                company: parsed
                    .as_ref()
                    .and_then(|v| v.get("company"))
                    .and_then(Value::as_str)
                    .map(String::from),
                url: parsed
                    .as_ref()
                    .and_then(|v| v.get("url"))
                    .and_then(Value::as_str)
                    .map(String::from),
                filled_count: parsed
                    .as_ref()
                    .and_then(|v| v.pointer("/summary/filled").or_else(|| v.get("filled_count")))
                    .and_then(Value::as_u64),
                failed_count: parsed
                    .as_ref()
                    .and_then(|v| v.pointer("/summary/failed").or_else(|| v.get("failed_count")))
                    .and_then(Value::as_u64),
            });
        }
    }

    out.sort_by(|a, b| b.modified_at.cmp(&a.modified_at));
    out.truncate(limit);
    out
}

/// Minimal RFC 4648 base64 encoder (no extra crate dependency needed).
pub fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

pub fn base64_decode(input: &str) -> Result<Vec<u8>> {
    let mut vals = Vec::with_capacity(input.len());
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' => vals.push(b - b'A'),
            b'a'..=b'z' => vals.push(b - b'a' + 26),
            b'0'..=b'9' => vals.push(b - b'0' + 52),
            b'+' => vals.push(62),
            b'/' => vals.push(63),
            b'=' | b'\r' | b'\n' | b' ' | b'\t' => {}
            other => bail!("Invalid base64 byte: {other}"),
        }
    }
    let mut out = Vec::with_capacity(vals.len() * 3 / 4);
    for chunk in vals.chunks(4) {
        if chunk.len() < 2 {
            break;
        }
        let a = chunk[0] as u32;
        let b = chunk[1] as u32;
        out.push(((a << 2) | (b >> 4)) as u8);
        if chunk.len() >= 3 {
            let c = chunk[2] as u32;
            out.push((((b & 0x0f) << 4) | (c >> 2)) as u8);
            if chunk.len() == 4 {
                let d = chunk[3] as u32;
                out.push((((c & 0x03) << 6) | d) as u8);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_roundtrips() {
        for sample in [&b""[..], b"a", b"ab", b"abc", b"hello world\x00\xff"] {
            let enc = base64_encode(sample);
            let dec = base64_decode(&enc).unwrap();
            assert_eq!(dec, sample);
        }
    }

    #[test]
    fn prunes_by_max_file_cap_and_removes_companion_html() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = AutofillConfig {
            trace_ttl_days: 14,
            bug_ttl_days: 30,
            max_trace_files: 2,
            max_bug_files: 1,
        };
        for i in 0..4 {
            let payload = serde_json::json!({
                "ats": "Workday",
                "company": format!("Co{i}"),
                "sanitized_html": "<form></form>"
            });
            write_trace_log(dir.path(), &cfg, &payload).unwrap();
            write_bug_snapshot(dir.path(), &cfg, &payload).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        let traces: Vec<_> = fs::read_dir(autofill_logs_dir(dir.path()))
            .unwrap()
            .flatten()
            .filter(|e| e.path().is_file())
            .collect();
        assert_eq!(traces.len(), 2);

        let bug_files: Vec<_> = fs::read_dir(autofill_bugs_dir(dir.path()))
            .unwrap()
            .flatten()
            .filter(|e| e.path().is_file())
            .collect();
        // 1 json + 1 companion html
        assert_eq!(bug_files.len(), 2);
    }

    #[test]
    fn answer_memory_normalizes_and_persists() {
        let dir = tempfile::tempdir().unwrap();
        let (key, saved) =
            save_answer_memory(dir.path(), "Are you 18 years or older?", "Yes", "Greenhouse")
                .unwrap();
        assert_eq!(key, "are you 18 years or older");
        assert_eq!(saved.use_count, 1);
        let (_, saved2) =
            save_answer_memory(dir.path(), "  Are you 18 years or older? ", "Yes", "Workday")
                .unwrap();
        assert_eq!(saved2.use_count, 2);
        assert!(delete_answer_memory(dir.path(), "Are you 18 years or older?").unwrap());
        assert!(read_answer_memory(dir.path()).unwrap().answers.is_empty());
    }

    #[test]
    fn parses_technical_skills_cleanly_from_profile_md() {
        let md = "\
## Technical Skills

- **Languages:** TypeScript, Python, Rust, HTML/CSS (plus Swift/Kotlin for native mobile bridges)
- **Frameworks & Backend:** React / Next.js, Node.js, Firebase (Cloud Functions, Firestore), Supabase (Postgres, pgvector)
- **Infra & Tools:** Git, Docker, AWS, CI/CD
";
        let mut p = AutofillProfile::default();
        populate_from_profile_md(&mut p, md);
        assert!(p.skills.contains(&"TypeScript".to_string()));
        assert!(p.skills.contains(&"Rust".to_string()));
        assert!(p.skills.contains(&"HTML/CSS".to_string()));
        assert!(p.skills.contains(&"Swift".to_string()));
        assert!(p.skills.contains(&"Kotlin".to_string()));
        assert!(p.skills.contains(&"React".to_string()));
        assert!(p.skills.contains(&"Next.js".to_string()));
        assert!(p.skills.contains(&"CI/CD".to_string()));
        assert!(!p.skills.iter().any(|s| s.contains("mobile bridges")));
    }
}
