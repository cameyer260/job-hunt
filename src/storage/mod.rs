pub mod merge;

use crate::models::{Application, OutreachLead, Posting};
use anyhow::{Context, Result};
use serde::de::DeserializeOwned;
use serde::Serialize;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

pub const POSTINGS_FILE: &str = "postings.csv";
pub const OUTREACH_FILE: &str = "outreach.csv";
pub const APPLICATIONS_FILE: &str = "applications.csv";

pub const PROFILE_FILE: &str = "profile.md";
pub const OUTREACH_DIR: &str = "outreach";
pub const AUTOFILL_PROFILE_FILE: &str = "autofill.json";
pub const AUTOFILL_ANSWERS_FILE: &str = "autofill_answers.json";
const LOCK_FILE: &str = ".job-hunt.lock";

/// Process-wide advisory exclusive file lock on `<data_dir>/.job-hunt.lock`.
/// Released automatically when dropped so `native-host`, `ui`, `populate`, and `import`
/// can safely share `data_dir` without clobbering CSVs.
pub struct DataDirLock {
    _file: File,
}

impl DataDirLock {
    pub fn acquire(data_dir: &Path) -> Result<Self> {
        fs::create_dir_all(data_dir)
            .with_context(|| format!("Failed to create data_dir {}", data_dir.display()))?;
        let lock_path = data_dir.join(LOCK_FILE);
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .with_context(|| format!("Failed to open lock file {}", lock_path.display()))?;
        file.lock()
            .with_context(|| format!("Failed to acquire lock {}", lock_path.display()))?;
        Ok(Self { _file: file })
    }
}

/// Read a CSV file into a Vec<T>. Returns empty Vec if file doesn't exist or is empty.
pub fn read_csv<T: DeserializeOwned>(path: &Path) -> Result<Vec<T>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let metadata = fs::metadata(path)?;
    if metadata.len() == 0 {
        return Ok(Vec::new());
    }
    let mut rdr = csv::ReaderBuilder::new()
        .flexible(true)
        .trim(csv::Trim::None)
        .from_path(path)
        .with_context(|| format!("Failed to open CSV {}", path.display()))?;

    let mut rows = Vec::new();
    for (idx, result) in rdr.deserialize::<T>().enumerate() {
        let record = result.with_context(|| {
            format!("Failed to deserialize row {} in {}", idx + 2, path.display())
        })?;
        rows.push(record);
    }
    Ok(rows)
}

/// Atomically write a slice of records to a CSV file (writes `<file>.tmp` in same directory, then renames).
/// Preserves existing CRLF line endings if the target file already uses CRLF so git diffs stay minimal.
pub fn write_csv_atomic<T: Serialize>(path: &Path, rows: &[T], empty_headers: &[&str]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    let use_crlf = fs::read(path)
        .ok()
        .is_some_and(|b| b.windows(2).any(|w| w == b"\r\n"));

    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut tmp = tempfile::NamedTempFile::new_in(parent)
        .with_context(|| format!("Failed to create temp CSV in {}", parent.display()))?;
    {
        let mut builder = csv::WriterBuilder::new();
        builder.has_headers(true);
        if use_crlf {
            builder.terminator(csv::Terminator::CRLF);
        }
        let mut wtr = builder.from_writer(tmp.as_file_mut());

        if rows.is_empty() {
            wtr.write_record(empty_headers)?;
        } else {
            for row in rows {
                wtr.serialize(row)?;
            }
        }
        wtr.flush()?;
    }
    tmp.as_file().sync_all()?;

    tmp.persist(path).map_err(|e| {
        anyhow::anyhow!(
            "Failed to atomically persist temp CSV -> {}: {}",
            path.display(),
            e.error
        )
    })?;
    Ok(())
}

pub fn read_postings(data_dir: &Path) -> Result<Vec<Posting>> {
    read_csv(&data_dir.join(POSTINGS_FILE))
}

pub fn write_postings(data_dir: &Path, postings: &[Posting]) -> Result<()> {
    write_csv_atomic(
        &data_dir.join(POSTINGS_FILE),
        postings,
        &[
            "id",
            "company",
            "title",
            "role_tier",
            "role_track",
            "locations",
            "location_rank",
            "remote",
            "seasons",
            "posted",
            "updated",
            "sources",
            "url",
            "ats",
            "status",
            "first_seen",
            "notes",
            "company_type",
            "industry",
        ],
    )
}

pub fn read_outreach(data_dir: &Path) -> Result<Vec<OutreachLead>> {
    read_csv(&data_dir.join(OUTREACH_FILE))
}

pub fn write_outreach(data_dir: &Path, leads: &[OutreachLead]) -> Result<()> {
    write_csv_atomic(
        &data_dir.join(OUTREACH_FILE),
        leads,
        &[
            "id",
            "company",
            "website",
            "city",
            "location_rank",
            "stage_or_batch",
            "team_size",
            "signal",
            "signal_date",
            "signal_score",
            "source",
            "yc_slug",
            "contact_name",
            "contact_title",
            "email",
            "email_confidence",
            "linkedin",
            "x",
            "brief_path",
            "status",
            "sent_date",
            "follow_up_date",
            "notes",
            "channel",
        ],
    )
}

pub fn read_applications(data_dir: &Path) -> Result<Vec<Application>> {
    read_csv(&data_dir.join(APPLICATIONS_FILE))
}

pub fn write_applications(data_dir: &Path, apps: &[Application]) -> Result<()> {
    write_csv_atomic(
        &data_dir.join(APPLICATIONS_FILE),
        apps,
        &[
            "Company",
            "Role",
            "Location",
            "Date Applied",
            "Current Status",
            "Last Update Date",
            "Next Step / Deadline",
            "Source(s)",
            "Job URL",
            "Notes",
        ],
    )
}

pub fn read_profile(data_dir: &Path) -> Result<String> {
    let path = data_dir.join(PROFILE_FILE);
    fs::read_to_string(&path)
        .with_context(|| format!("Failed to read candidate profile at {}", path.display()))
}

pub fn brief_file_path(data_dir: &Path, slug: &str) -> PathBuf {
    let clean_slug = sanitize_slug(slug);
    data_dir.join(OUTREACH_DIR).join(format!("{clean_slug}.md"))
}

pub fn brief_relative_path(slug: &str) -> String {
    let clean_slug = sanitize_slug(slug);
    format!("{OUTREACH_DIR}/{clean_slug}.md")
}

pub fn read_brief(data_dir: &Path, slug: &str) -> Result<Option<String>> {
    let path = brief_file_path(data_dir, slug);
    if !path.exists() {
        return Ok(None);
    }
    let content = fs::read_to_string(&path)
        .with_context(|| format!("Failed to read brief {}", path.display()))?;
    Ok(Some(content))
}

pub fn write_brief_atomic(data_dir: &Path, slug: &str, content: &str) -> Result<PathBuf> {
    let path = brief_file_path(data_dir, slug);
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(content.as_bytes())?;
    tmp.as_file().sync_all()?;
    tmp.persist(&path).map_err(|e| {
        anyhow::anyhow!("Failed to persist brief {}: {}", path.display(), e.error)
    })?;
    Ok(path)
}

pub fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let body = serde_json::to_vec_pretty(value)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(&body)?;
    tmp.write_all(b"\n")?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| {
        anyhow::anyhow!("Failed to persist JSON {}: {}", path.display(), e.error)
    })?;
    Ok(())
}

/// Read a JSON file written by [`write_json_atomic`]. A missing or blank file gives
/// `T::default()`; a file that does not parse is an error.
pub fn read_json_or_default<T: DeserializeOwned + Default>(path: &Path) -> Result<T> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(T::default()),
        Err(e) => return Err(e).with_context(|| format!("Failed to read {}", path.display())),
    };
    if raw.trim().is_empty() {
        return Ok(T::default());
    }
    serde_json::from_str(&raw).with_context(|| format!("Failed to parse {}", path.display()))
}

/// Convert any company name or slug into a safe lowercase filename slug (`[a-z0-9-]`).
pub fn sanitize_slug(input: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in input.trim().to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "company".to_string()
    } else {
        trimmed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD_POSTINGS_HEADER: &str = "id,company,title,role_tier,role_track,locations,location_rank,remote,seasons,posted,updated,sources,url,ats,status,first_seen,notes";
    const OLD_OUTREACH_HEADER: &str = "id,company,website,city,location_rank,stage_or_batch,team_size,signal,signal_date,signal_score,source,yc_slug,contact_name,contact_title,email,email_confidence,linkedin,x,brief_path,status,sent_date,follow_up_date,notes";

    #[test]
    fn postings_without_company_tag_columns_load_and_save_with_them() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(POSTINGS_FILE);
        fs::write(
            &path,
            format!(
                "{OLD_POSTINGS_HEADER}\np1,Acme,SWE Intern,1,swe,\"St. Louis, MO\",3,false,Summer 2027,2026-12-01,,simplify,https://acme.com/jobs/1,,new,2026-12-01,\n"
            ),
        )
        .unwrap();
        let mut rows = read_postings(dir.path()).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].company, "Acme");
        assert_eq!(rows[0].locations, "St. Louis, MO");
        assert!(rows[0].company_type.is_empty() && rows[0].industry.is_empty());

        rows[0].company_type = "startup".into();
        rows[0].industry = "ai_devtools".into();
        write_postings(dir.path(), &rows).unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        let header = saved.lines().next().unwrap();
        assert_eq!(
            header,
            format!("{OLD_POSTINGS_HEADER},company_type,industry")
        );
        assert_eq!(read_postings(dir.path()).unwrap(), rows);

        write_postings(dir.path(), &[]).unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap().trim_end(),
            format!("{OLD_POSTINGS_HEADER},company_type,industry")
        );
    }

    #[test]
    fn outreach_without_channel_column_loads_as_startup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(OUTREACH_FILE);
        let row = |id: &str| {
            format!("{id},Acme,https://acme.ai,St. Louis,3,Seed,12,Raised,2026-12-01,90.5,sec_form_d,,,,,,,,,new,,,")
        };
        fs::write(&path, format!("{OLD_OUTREACH_HEADER}\n{}\n", row("a"))).unwrap();
        let mut leads = read_outreach(dir.path()).unwrap();
        assert_eq!(leads.len(), 1);
        assert_eq!(leads[0].channel, "startup");
        assert!(!leads[0].is_company_channel());

        leads[0].channel = "company".into();
        write_outreach(dir.path(), &leads).unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        assert_eq!(
            saved.lines().next().unwrap(),
            format!("{OLD_OUTREACH_HEADER},channel")
        );
        assert!(saved.lines().nth(1).unwrap().ends_with(",company"));
        let reloaded = read_outreach(dir.path()).unwrap();
        assert_eq!(reloaded, leads);
        assert!(reloaded[0].is_company_channel());

        // A blank or unknown channel cell reads as `startup`; any case of `company` is kept.
        fs::write(
            &path,
            format!(
                "{OLD_OUTREACH_HEADER},channel\n{},\n{},COMPANY\n{},enterprise\n",
                row("b"),
                row("c"),
                row("d")
            ),
        )
        .unwrap();
        let channels: Vec<String> = read_outreach(dir.path())
            .unwrap()
            .into_iter()
            .map(|l| l.channel)
            .collect();
        assert_eq!(channels, ["startup", "company", "startup"]);
    }

    #[test]
    fn sanitize_slug_blocks_path_traversal() {
        assert_eq!(sanitize_slug("../../etc/passwd"), "etc-passwd");
        assert_eq!(sanitize_slug("Acme AI, Inc."), "acme-ai-inc");
    }
}
