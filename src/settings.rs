//! UI preferences persisted in `<data_dir>/settings.json`.
//!
//! Every field has a default, so a missing, empty or partial file loads cleanly.
//! Values read from disk are clamped to valid ranges; a [`UserSettingsPatch`] with
//! out-of-range values is rejected without changing anything.

use crate::storage::write_json_atomic;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const SETTINGS_FILE: &str = "settings.json";

/// Inclusive range of `dedupe_level` and `applied_match_level`.
pub const MIN_LEVEL: u8 = 1;
pub const MAX_LEVEL: u8 = 4;

/// Serializes load-modify-save in [`UserSettings::update`] within this process.
static UPDATE_LOCK: Mutex<()> = Mutex::new(());

/// Per-company classification set by the user, overriding inferred values.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompanyOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub company_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub industry: Option<String>,
}

impl CompanyOverride {
    pub fn is_empty(&self) -> bool {
        self.company_type.is_none() && self.industry.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserSettings {
    /// How postings are grouped: 1 exact rows only (flat), 2 merge one role posted in
    /// several locations, 3 group by company and track, 4 group by company (expandable).
    #[serde(default = "default_dedupe_level")]
    pub dedupe_level: u8,
    /// When false, a company you applied to stays visible while it has other open roles,
    /// with an Applied badge and tooltip. The applied roles themselves (exact and
    /// multi-location matches) are hidden either way.
    #[serde(default)]
    pub hide_applied_companies: bool,
    /// How closely a posting must match an application to count as applied, on the
    /// same 1-4 scale as `dedupe_level`. Level 2 is exact plus multi-location.
    #[serde(default = "default_applied_match_level")]
    pub applied_match_level: u8,
    /// Ask the OpenRouter Decisions API about uncertain duplicates.
    #[serde(default = "default_true")]
    pub use_decision_dedupe: bool,
    #[serde(default = "default_decision_model")]
    pub decision_model: String,
    #[serde(default = "default_enabled_tracks")]
    pub enabled_tracks: Vec<String>,
    /// Keyed by company name.
    #[serde(default)]
    pub company_overrides: BTreeMap<String, CompanyOverride>,
    /// Default filters. Empty means all.
    #[serde(default)]
    pub default_company_types: Vec<String>,
    #[serde(default)]
    pub default_locations: Vec<String>,
    #[serde(default)]
    pub default_seasons: Vec<String>,
}

fn default_dedupe_level() -> u8 {
    4
}

fn default_applied_match_level() -> u8 {
    2
}

fn default_true() -> bool {
    true
}

fn default_decision_model() -> String {
    crate::config::default_decision_model()
}

pub fn default_enabled_tracks() -> Vec<String> {
    ["swe", "fde", "cloud_devops", "cybersecurity"]
        .map(String::from)
        .to_vec()
}

impl Default for UserSettings {
    fn default() -> Self {
        Self {
            dedupe_level: default_dedupe_level(),
            hide_applied_companies: false,
            applied_match_level: default_applied_match_level(),
            use_decision_dedupe: true,
            decision_model: default_decision_model(),
            enabled_tracks: default_enabled_tracks(),
            company_overrides: BTreeMap::new(),
            default_company_types: Vec::new(),
            default_locations: Vec::new(),
            default_seasons: Vec::new(),
        }
    }
}

/// A partial update from the UI. `None` leaves a field unchanged.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UserSettingsPatch {
    pub dedupe_level: Option<u8>,
    pub hide_applied_companies: Option<bool>,
    pub applied_match_level: Option<u8>,
    pub use_decision_dedupe: Option<bool>,
    /// Blank restores the default model.
    pub decision_model: Option<String>,
    pub enabled_tracks: Option<Vec<String>>,
    /// Merged per company: `null` removes the company's override. Within an override,
    /// a field that is absent stays as it was and a blank one is cleared.
    pub company_overrides: Option<BTreeMap<String, Option<CompanyOverride>>>,
    pub default_company_types: Option<Vec<String>>,
    pub default_locations: Option<Vec<String>>,
    pub default_seasons: Option<Vec<String>>,
}

impl UserSettings {
    pub fn path(data_dir: &Path) -> PathBuf {
        data_dir.join(SETTINGS_FILE)
    }

    /// Read `<data_dir>/settings.json`. A missing or blank file gives the defaults.
    pub fn load(data_dir: &Path) -> Result<Self> {
        let path = Self::path(data_dir);
        let raw = match fs::read_to_string(&path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e).with_context(|| format!("Failed to read {}", path.display())),
        };
        if raw.trim().is_empty() {
            return Ok(Self::default());
        }
        let mut settings: Self = serde_json::from_str(&raw)
            .with_context(|| format!("Failed to parse {}", path.display()))?;
        settings.normalize();
        Ok(settings)
    }

    /// Like [`load`](Self::load), but an unreadable file gives the defaults with a warning.
    /// The file is left alone until the next save.
    pub fn load_or_default(data_dir: &Path) -> Self {
        Self::load(data_dir).unwrap_or_else(|e| {
            tracing::warn!("{e:#}; using default settings");
            Self::default()
        })
    }

    /// Write atomically (temp file in the same folder, then rename).
    pub fn save(&self, data_dir: &Path) -> Result<()> {
        let mut settings = self.clone();
        settings.normalize();
        write_json_atomic(&Self::path(data_dir), &settings)
    }

    /// Load, apply `patch` and save, returning the stored settings.
    pub fn update(data_dir: &Path, patch: UserSettingsPatch) -> Result<Self> {
        let _guard = UPDATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut settings = Self::load(data_dir)?;
        settings.apply_patch(patch)?;
        settings.save(data_dir)?;
        Ok(settings)
    }

    /// Apply a patch. Out-of-range levels are an error and leave `self` unchanged.
    pub fn apply_patch(&mut self, patch: UserSettingsPatch) -> Result<()> {
        for (name, level) in [
            ("dedupe_level", patch.dedupe_level),
            ("applied_match_level", patch.applied_match_level),
        ] {
            if let Some(level) = level {
                if !(MIN_LEVEL..=MAX_LEVEL).contains(&level) {
                    bail!("{name} must be between {MIN_LEVEL} and {MAX_LEVEL}, got {level}");
                }
            }
        }
        if let Some(level) = patch.dedupe_level {
            self.dedupe_level = level;
        }
        if let Some(level) = patch.applied_match_level {
            self.applied_match_level = level;
        }
        if let Some(hide) = patch.hide_applied_companies {
            self.hide_applied_companies = hide;
        }
        if let Some(on) = patch.use_decision_dedupe {
            self.use_decision_dedupe = on;
        }
        if let Some(model) = patch.decision_model {
            self.decision_model = model;
        }
        if let Some(tracks) = patch.enabled_tracks {
            self.enabled_tracks = tracks;
        }
        if let Some(overrides) = patch.company_overrides {
            for (company, change) in overrides {
                let company = company.trim().to_string();
                if company.is_empty() {
                    continue;
                }
                let Some(change) = change else {
                    self.company_overrides.remove(&company);
                    continue;
                };
                let entry = self.company_overrides.entry(company).or_default();
                if change.company_type.is_some() {
                    entry.company_type = change.company_type;
                }
                if change.industry.is_some() {
                    entry.industry = change.industry;
                }
            }
        }
        if let Some(values) = patch.default_company_types {
            self.default_company_types = values;
        }
        if let Some(values) = patch.default_locations {
            self.default_locations = values;
        }
        if let Some(values) = patch.default_seasons {
            self.default_seasons = values;
        }
        self.normalize();
        Ok(())
    }

    /// Clamp levels, trim text, drop blank and repeated list entries and empty overrides.
    pub fn normalize(&mut self) {
        self.dedupe_level = self.dedupe_level.clamp(MIN_LEVEL, MAX_LEVEL);
        self.applied_match_level = self.applied_match_level.clamp(MIN_LEVEL, MAX_LEVEL);
        self.decision_model = self.decision_model.trim().to_string();
        if self.decision_model.is_empty() {
            self.decision_model = default_decision_model();
        }
        // Track keys are identifiers such as `cloud_devops`.
        for track in &mut self.enabled_tracks {
            *track = track.trim().to_ascii_lowercase();
        }
        for list in [
            &mut self.enabled_tracks,
            &mut self.default_company_types,
            &mut self.default_locations,
            &mut self.default_seasons,
        ] {
            clean_list(list);
        }
        let overrides = std::mem::take(&mut self.company_overrides);
        for (company, mut ov) in overrides {
            let company = company.trim().to_string();
            ov.company_type = clean_text(ov.company_type);
            ov.industry = clean_text(ov.industry);
            if !company.is_empty() && !ov.is_empty() {
                self.company_overrides.insert(company, ov);
            }
        }
    }
}

fn clean_text(value: Option<String>) -> Option<String> {
    value
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Trim entries and drop blanks and case-insensitive repeats, keeping the first.
fn clean_list(list: &mut Vec<String>) {
    let mut seen = HashSet::new();
    list.retain_mut(|item| {
        *item = item.trim().to_string();
        !item.is_empty() && seen.insert(item.to_lowercase())
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn defaults_match_the_spec() {
        let s = UserSettings::default();
        assert_eq!(s.dedupe_level, 4);
        assert!(!s.hide_applied_companies);
        assert_eq!(s.applied_match_level, 2);
        assert!(s.use_decision_dedupe);
        assert_eq!(s.decision_model, "google/gemini-decision-2");
        assert_eq!(
            s.enabled_tracks,
            ["swe", "fde", "cloud_devops", "cybersecurity"]
        );
        assert!(s.company_overrides.is_empty());
        assert!(s.default_company_types.is_empty());
        assert!(s.default_locations.is_empty());
        assert!(s.default_seasons.is_empty());
    }

    #[test]
    fn missing_and_partial_json_use_defaults() {
        let empty: UserSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(empty, UserSettings::default());

        let partial: UserSettings = serde_json::from_value(json!({
            "dedupe_level": 1,
            "company_overrides": {"Acme": {"industry": "Fintech"}},
            "unknown_future_field": true
        }))
        .unwrap();
        assert_eq!(partial.dedupe_level, 1);
        assert_eq!(partial.applied_match_level, 2);
        assert_eq!(partial.enabled_tracks, default_enabled_tracks());
        assert_eq!(
            partial.company_overrides["Acme"],
            CompanyOverride {
                company_type: None,
                industry: Some("Fintech".into())
            }
        );
    }

    #[test]
    fn load_handles_missing_blank_and_out_of_range_files() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            UserSettings::load(dir.path()).unwrap(),
            UserSettings::default()
        );

        let path = UserSettings::path(dir.path());
        fs::write(&path, "  \n").unwrap();
        assert_eq!(
            UserSettings::load(dir.path()).unwrap(),
            UserSettings::default()
        );

        fs::write(
            &path,
            r#"{"dedupe_level": 0, "applied_match_level": 9, "decision_model": " ",
                "enabled_tracks": [" SWE ", "swe", "", "fde"]}"#,
        )
        .unwrap();
        let s = UserSettings::load(dir.path()).unwrap();
        assert_eq!((s.dedupe_level, s.applied_match_level), (1, 4));
        assert_eq!(s.decision_model, "google/gemini-decision-2");
        assert_eq!(s.enabled_tracks, ["swe", "fde"]);

        fs::write(&path, "{not json").unwrap();
        let err = UserSettings::load(dir.path()).unwrap_err();
        assert!(format!("{err:#}").contains("settings.json"));
        assert_eq!(
            UserSettings::load_or_default(dir.path()),
            UserSettings::default()
        );
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "{not json",
            "left alone"
        );
    }

    #[test]
    fn save_round_trips_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("nested");
        let mut s = UserSettings {
            dedupe_level: 3,
            hide_applied_companies: true,
            default_locations: vec!["Chicago, IL".into()],
            ..Default::default()
        };
        s.company_overrides.insert(
            "Acme".into(),
            CompanyOverride {
                company_type: Some("startup".into()),
                industry: None,
            },
        );
        s.save(&data_dir).unwrap();
        assert_eq!(UserSettings::load(&data_dir).unwrap(), s);
        let files: Vec<_> = fs::read_dir(&data_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(files, [SETTINGS_FILE], "no temp files left behind");
        let raw = fs::read_to_string(UserSettings::path(&data_dir)).unwrap();
        assert!(
            !raw.contains("industry"),
            "unset override fields are omitted"
        );
    }

    #[test]
    fn apply_patch_changes_only_given_fields() {
        let mut s = UserSettings::default();
        s.apply_patch(UserSettingsPatch {
            dedupe_level: Some(2),
            hide_applied_companies: Some(true),
            use_decision_dedupe: Some(false),
            decision_model: Some(" openai/other ".into()),
            enabled_tracks: Some(vec!["SWE".into(), "cybersecurity".into()]),
            default_seasons: Some(vec!["Summer 2027".into(), "summer 2027".into()]),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(s.dedupe_level, 2);
        assert_eq!(s.applied_match_level, 2, "unchanged");
        assert!(s.hide_applied_companies && !s.use_decision_dedupe);
        assert_eq!(s.decision_model, "openai/other");
        assert_eq!(s.enabled_tracks, ["swe", "cybersecurity"]);
        assert_eq!(s.default_seasons, ["Summer 2027"]);

        s.apply_patch(UserSettingsPatch {
            decision_model: Some(String::new()),
            enabled_tracks: Some(vec![]),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(s.decision_model, "google/gemini-decision-2", "blank resets");
        assert!(
            s.enabled_tracks.is_empty(),
            "an explicit empty list is kept"
        );
    }

    #[test]
    fn apply_patch_rejects_out_of_range_levels_without_changes() {
        for (dedupe, applied) in [
            (Some(0), None),
            (Some(5), None),
            (None, Some(0)),
            (Some(3), Some(7)),
        ] {
            let mut s = UserSettings::default();
            let err = s
                .apply_patch(UserSettingsPatch {
                    dedupe_level: dedupe,
                    applied_match_level: applied,
                    hide_applied_companies: Some(true),
                    ..Default::default()
                })
                .unwrap_err();
            assert!(err.to_string().contains("between 1 and 4"), "{err}");
            assert_eq!(s, UserSettings::default(), "nothing applied");
        }
        let mut s = UserSettings::default();
        for level in MIN_LEVEL..=MAX_LEVEL {
            s.apply_patch(UserSettingsPatch {
                dedupe_level: Some(level),
                applied_match_level: Some(level),
                ..Default::default()
            })
            .unwrap();
            assert_eq!((s.dedupe_level, s.applied_match_level), (level, level));
        }
    }

    #[test]
    fn company_overrides_merge_clear_and_remove() {
        let mut s = UserSettings::default();
        let patch: UserSettingsPatch = serde_json::from_value(json!({
            "company_overrides": {
                "Acme": {"company_type": "startup", "industry": "Fintech"},
                " Beta ": {"industry": "Security"},
                "  ": {"industry": "ignored"}
            }
        }))
        .unwrap();
        s.apply_patch(patch).unwrap();
        assert_eq!(s.company_overrides.len(), 2);
        assert_eq!(
            s.company_overrides["Beta"].industry.as_deref(),
            Some("Security")
        );

        // Absent fields stay, blank fields clear, null removes the company.
        let patch: UserSettingsPatch = serde_json::from_value(json!({
            "company_overrides": {
                "Acme": {"industry": ""},
                "Beta": null
            }
        }))
        .unwrap();
        s.apply_patch(patch).unwrap();
        assert_eq!(
            s.company_overrides,
            BTreeMap::from([(
                "Acme".to_string(),
                CompanyOverride {
                    company_type: Some("startup".into()),
                    industry: None
                }
            )])
        );

        // Clearing the last field drops the override entirely.
        let patch: UserSettingsPatch =
            serde_json::from_value(json!({"company_overrides": {"Acme": {"company_type": " "}}}))
                .unwrap();
        s.apply_patch(patch).unwrap();
        assert!(s.company_overrides.is_empty());
    }

    #[test]
    fn update_loads_patches_and_saves() {
        let dir = tempfile::tempdir().unwrap();
        let patch: UserSettingsPatch =
            serde_json::from_value(json!({"applied_match_level": 3})).unwrap();
        let saved = UserSettings::update(dir.path(), patch).unwrap();
        assert_eq!(saved.applied_match_level, 3);
        assert_eq!(UserSettings::load(dir.path()).unwrap(), saved);

        let bad: UserSettingsPatch = serde_json::from_value(json!({"dedupe_level": 9})).unwrap();
        assert!(UserSettings::update(dir.path(), bad).is_err());
        assert_eq!(
            UserSettings::load(dir.path()).unwrap(),
            saved,
            "file unchanged"
        );
    }
}
