use anyhow::{Context, Result};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub paths: PathsConfig,
    #[serde(default)]
    pub cache: CacheConfig,
    #[serde(default)]
    pub http: HttpConfig,
    #[serde(default)]
    pub ai: AiSettings,
    #[serde(default)]
    pub filters: FiltersConfig,
    #[serde(default)]
    pub vc_boards: VcBoardsConfig,
    #[serde(default)]
    pub contacts: ContactsConfig,
    #[serde(default)]
    pub ui: UiConfig,
    #[serde(default)]
    pub autofill: AutofillConfig,
    #[serde(default)]
    pub rss_feeds: Vec<RssFeedConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PathsConfig {
    #[serde(default = "default_data_dir")]
    pub data_dir: String,
    #[serde(default = "default_downloads_dir")]
    pub downloads_dir: String,
    pub cache_dir: Option<String>,
    pub state_dir: Option<String>,
}

impl Default for PathsConfig {
    fn default() -> Self {
        Self {
            data_dir: default_data_dir(),
            downloads_dir: default_downloads_dir(),
            cache_dir: None,
            state_dir: None,
        }
    }
}

fn default_data_dir() -> String {
    "~/Work/notes/internship".to_string()
}

fn default_downloads_dir() -> String {
    "~/Downloads".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CacheConfig {
    #[serde(default = "default_ttl_days")]
    pub ttl_days: u64,
    #[serde(default = "default_max_run_logs")]
    pub max_run_logs: usize,
}

impl Default for CacheConfig {
    fn default() -> Self {
        Self {
            ttl_days: default_ttl_days(),
            max_run_logs: default_max_run_logs(),
        }
    }
}

fn default_ttl_days() -> u64 {
    7
}

fn default_max_run_logs() -> usize {
    100
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HttpConfig {
    #[serde(default = "default_user_agent")]
    pub user_agent: String,
    #[serde(default = "default_sec_user_agent")]
    pub sec_user_agent: String,
    #[serde(default = "default_request_delay_ms")]
    pub request_delay_ms: u64,
    #[serde(default = "default_max_concurrency")]
    pub max_concurrency: usize,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
}

impl Default for HttpConfig {
    fn default() -> Self {
        Self {
            user_agent: default_user_agent(),
            sec_user_agent: default_sec_user_agent(),
            request_delay_ms: default_request_delay_ms(),
            max_concurrency: default_max_concurrency(),
            timeout_secs: default_timeout_secs(),
        }
    }
}

fn default_user_agent() -> String {
    "job-hunt/0.1 (contact: personal-job-search)".to_string()
}

fn default_sec_user_agent() -> String {
    "JobHuntResearch research@jobhunt-local.org".to_string()
}

fn default_request_delay_ms() -> u64 {
    250
}

fn default_max_concurrency() -> usize {
    6
}

fn default_timeout_secs() -> u64 {
    20
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiStageConfig {
    #[serde(default = "default_ai_harness")]
    pub harness: String,
    #[serde(default = "default_ai_model")]
    pub model: String,
    #[serde(default = "default_extract_effort")]
    pub effort: String,
}

fn default_ai_harness() -> String {
    "claude".to_string()
}

fn default_ai_model() -> String {
    "claude-sonnet-5-5".to_string()
}

fn default_extract_effort() -> String {
    "medium".to_string()
}

fn default_brief_effort() -> String {
    "high".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiSettings {
    #[serde(default = "default_ai_extract", deserialize_with = "read_extract")]
    pub extract: AiStageConfig,
    #[serde(default = "default_ai_brief", deserialize_with = "read_brief")]
    pub brief: AiStageConfig,
    #[serde(default = "default_ai_autofill", deserialize_with = "read_autofill")]
    pub autofill: AiStageConfig,
}

fn default_ai_extract() -> AiStageConfig {
    AiStageConfig {
        harness: default_ai_harness(),
        model: default_ai_model(),
        effort: default_extract_effort(),
    }
}

fn default_ai_brief() -> AiStageConfig {
    AiStageConfig {
        harness: default_ai_harness(),
        model: default_ai_model(),
        effort: default_brief_effort(),
    }
}

fn default_ai_autofill() -> AiStageConfig {
    AiStageConfig {
        harness: "pi".to_string(),
        model: "openrouter/openai/gpt-6-luna".to_string(),
        effort: "low".to_string(),
    }
}

impl Default for AiSettings {
    fn default() -> Self {
        Self {
            extract: default_ai_extract(),
            brief: default_ai_brief(),
            autofill: default_ai_autofill(),
        }
    }
}

fn read_extract<'de, D: serde::Deserializer<'de>>(de: D) -> Result<AiStageConfig, D::Error> {
    Ok(default_ai_extract().with_overrides(&AiOverrides::deserialize(de)?))
}

fn read_brief<'de, D: serde::Deserializer<'de>>(de: D) -> Result<AiStageConfig, D::Error> {
    Ok(default_ai_brief().with_overrides(&AiOverrides::deserialize(de)?))
}

fn read_autofill<'de, D: serde::Deserializer<'de>>(de: D) -> Result<AiStageConfig, D::Error> {
    Ok(default_ai_autofill().with_overrides(&AiOverrides::deserialize(de)?))
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct AiOverrides {
    pub harness: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
}

impl AiStageConfig {
    pub fn with_overrides(&self, ov: &AiOverrides) -> Self {
        let harness = ov
            .harness
            .as_deref()
            .unwrap_or(&self.harness)
            .trim()
            .to_lowercase();
        // A different harness may have incompatible model IDs and effort levels.
        let changed = !harness.eq_ignore_ascii_case(&self.harness);
        let resolve = |value: &Option<String>, prior: &str| {
            value
                .as_deref()
                .unwrap_or(if changed { "" } else { prior })
                .trim()
                .to_string()
        };
        Self {
            harness,
            model: resolve(&ov.model, &self.model),
            effort: resolve(&ov.effort, &self.effort),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FiltersConfig {
    #[serde(default = "default_seasonless_min_posted")]
    pub seasonless_min_posted: String,
    #[serde(default = "default_sec_min_offering")]
    pub sec_min_offering_usd: u64,
    #[serde(default = "default_sec_max_offering")]
    pub sec_max_offering_usd: u64,
    #[serde(default = "default_sec_lookback_days")]
    pub sec_lookback_days: u32,
    #[serde(default = "default_min_team_size")]
    pub min_team_size: u32,
    #[serde(default = "default_max_team_size")]
    pub max_team_size: u32,
    #[serde(default = "default_yc_min_batch_year")]
    pub yc_min_batch_year: u32,
    #[serde(default = "default_us_only")]
    pub us_only: bool,
}

impl Default for FiltersConfig {
    fn default() -> Self {
        Self {
            seasonless_min_posted: default_seasonless_min_posted(),
            sec_min_offering_usd: default_sec_min_offering(),
            sec_max_offering_usd: default_sec_max_offering(),
            sec_lookback_days: default_sec_lookback_days(),
            min_team_size: default_min_team_size(),
            max_team_size: default_max_team_size(),
            yc_min_batch_year: default_yc_min_batch_year(),
            us_only: default_us_only(),
        }
    }
}

impl FiltersConfig {
    pub fn seasonless_cutoff_date(&self) -> NaiveDate {
        NaiveDate::parse_from_str(&self.seasonless_min_posted, "%Y-%m-%d")
            .unwrap_or_else(|_| NaiveDate::from_ymd_opt(2026, 8, 1).unwrap())
    }
}

fn default_seasonless_min_posted() -> String {
    "2026-08-01".to_string()
}
fn default_sec_min_offering() -> u64 {
    1_500_000
}
fn default_sec_max_offering() -> u64 {
    50_000_000
}
fn default_sec_lookback_days() -> u32 {
    30
}
fn default_min_team_size() -> u32 {
    10
}
fn default_max_team_size() -> u32 {
    150
}
fn default_yc_min_batch_year() -> u32 {
    2024
}
fn default_us_only() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetroBoardConfig {
    pub name: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConsiderBoardConfig {
    pub name: String,
    pub host: String,
    pub board_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SsrBoardConfig {
    pub name: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VcBoardsConfig {
    #[serde(default = "default_getro_boards")]
    pub getro: Vec<GetroBoardConfig>,
    #[serde(default = "default_consider_boards")]
    pub consider: Vec<ConsiderBoardConfig>,
    #[serde(default = "default_ssr_boards")]
    pub ssr: Vec<SsrBoardConfig>,
}

impl Default for VcBoardsConfig {
    fn default() -> Self {
        Self {
            getro: default_getro_boards(),
            consider: default_consider_boards(),
            ssr: default_ssr_boards(),
        }
    }
}

fn default_getro_boards() -> Vec<GetroBoardConfig> {
    vec![
        GetroBoardConfig {
            name: "Accel".to_string(),
            url: "https://jobs.accel.com/jobs?q=intern".to_string(),
        },
        GetroBoardConfig {
            name: "General Catalyst".to_string(),
            url: "https://jobs.generalcatalyst.com/jobs?q=intern".to_string(),
        },
        GetroBoardConfig {
            name: "Khosla".to_string(),
            url: "https://jobs.khoslaventures.com/jobs?q=intern".to_string(),
        },
        GetroBoardConfig {
            name: "Techstars".to_string(),
            url: "https://jobs.techstars.com/jobs?q=intern".to_string(),
        },
    ]
}

fn default_consider_boards() -> Vec<ConsiderBoardConfig> {
    vec![
        ConsiderBoardConfig {
            name: "Sequoia".to_string(),
            host: "https://jobs.sequoiacap.com".to_string(),
            board_id: "sequoia-capital".to_string(),
        },
        ConsiderBoardConfig {
            name: "Bessemer".to_string(),
            host: "https://jobs.bvp.com".to_string(),
            board_id: "bessemer-ventures".to_string(),
        },
    ]
}

fn default_ssr_boards() -> Vec<SsrBoardConfig> {
    vec![
        SsrBoardConfig {
            name: "a16z".to_string(),
            url: "https://jobs.a16z.com/jobs?q=intern".to_string(),
        },
        SsrBoardConfig {
            name: "Greylock".to_string(),
            url: "https://jobs.greylock.com/jobs".to_string(),
        },
    ]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RssFeedConfig {
    pub name: String,
    pub url: String,
}

pub fn default_rss_feeds() -> Vec<RssFeedConfig> {
    vec![
        RssFeedConfig {
            name: "TechCrunch Venture".to_string(),
            url: "https://techcrunch.com/category/venture/feed/".to_string(),
        },
        RssFeedConfig {
            name: "Crunchbase News".to_string(),
            url: "https://news.crunchbase.com/feed/".to_string(),
        },
        RssFeedConfig {
            name: "AlleyWatch".to_string(),
            url: "https://www.alleywatch.com/feed/".to_string(),
        },
        RssFeedConfig {
            name: "SiliconANGLE".to_string(),
            url: "https://siliconangle.com/category/emerging-tech/feed/".to_string(),
        },
    ]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContactsConfig {
    #[serde(default = "default_hunter_env")]
    pub hunter_api_key_env: String,
    #[serde(default = "default_apollo_env")]
    pub apollo_api_key_env: String,
    #[serde(default = "default_github_env")]
    pub github_token_env: String,
}

impl Default for ContactsConfig {
    fn default() -> Self {
        Self {
            hunter_api_key_env: default_hunter_env(),
            apollo_api_key_env: default_apollo_env(),
            github_token_env: default_github_env(),
        }
    }
}

fn default_hunter_env() -> String {
    "HUNTER_API_KEY".to_string()
}
fn default_apollo_env() -> String {
    "APOLLO_API_KEY".to_string()
}
fn default_github_env() -> String {
    "GITHUB_TOKEN".to_string()
}

impl ContactsConfig {
    pub fn hunter_api_key(&self) -> Option<String> {
        std::env::var(&self.hunter_api_key_env)
            .ok()
            .filter(|v| !v.trim().is_empty())
    }

    pub fn apollo_api_key(&self) -> Option<String> {
        std::env::var(&self.apollo_api_key_env)
            .ok()
            .filter(|v| !v.trim().is_empty())
    }

    pub fn github_token(&self) -> Option<String> {
        std::env::var(&self.github_token_env)
            .ok()
            .filter(|v| !v.trim().is_empty())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiConfig {
    #[serde(default = "default_ui_host")]
    pub host: String,
    #[serde(default = "default_ui_port")]
    pub port: u16,
    #[serde(default = "default_open_browser")]
    pub open_browser: bool,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            host: default_ui_host(),
            port: default_ui_port(),
            open_browser: default_open_browser(),
        }
    }
}

fn default_ui_host() -> String {
    "127.0.0.1".to_string()
}
fn default_ui_port() -> u16 {
    7474
}
fn default_open_browser() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutofillConfig {
    #[serde(default = "default_trace_ttl_days")]
    pub trace_ttl_days: u64,
    #[serde(default = "default_bug_ttl_days")]
    pub bug_ttl_days: u64,
    #[serde(default = "default_max_trace_files")]
    pub max_trace_files: usize,
    #[serde(default = "default_max_bug_files")]
    pub max_bug_files: usize,
}

impl Default for AutofillConfig {
    fn default() -> Self {
        Self {
            trace_ttl_days: default_trace_ttl_days(),
            bug_ttl_days: default_bug_ttl_days(),
            max_trace_files: default_max_trace_files(),
            max_bug_files: default_max_bug_files(),
        }
    }
}

fn default_trace_ttl_days() -> u64 {
    14
}
fn default_bug_ttl_days() -> u64 {
    30
}
fn default_max_trace_files() -> usize {
    200
}
fn default_max_bug_files() -> usize {
    100
}

impl Default for Config {
    fn default() -> Self {
        Self {
            paths: PathsConfig::default(),
            cache: CacheConfig::default(),
            http: HttpConfig::default(),
            ai: AiSettings::default(),
            filters: FiltersConfig::default(),
            vc_boards: VcBoardsConfig::default(),
            contacts: ContactsConfig::default(),
            ui: UiConfig::default(),
            autofill: AutofillConfig::default(),
            rss_feeds: default_rss_feeds(),
        }
    }
}

impl Config {
    /// Select the file consistently for reading, previewing and saving.
    pub fn config_path(explicit_path: Option<&Path>) -> PathBuf {
        if let Some(path) = explicit_path {
            return path.to_owned();
        }
        let local = PathBuf::from("./config.toml");
        if local.exists() {
            local
        } else {
            default_config_path()
        }
    }

    pub fn load(explicit_path: Option<&Path>) -> Result<Self> {
        let path = Self::config_path(explicit_path);
        let mut cfg = if explicit_path.is_some() || path.try_exists()? {
            let raw = fs::read_to_string(&path)
                .with_context(|| format!("Failed to read config file {}", path.display()))?;
            toml::from_str::<Config>(&raw)
                .with_context(|| format!("Failed to parse TOML config {}", path.display()))?
        } else {
            Config::default()
        };

        if cfg.rss_feeds.is_empty() {
            cfg.rss_feeds = default_rss_feeds();
        }

        Ok(cfg)
    }

    pub fn data_dir(&self) -> PathBuf {
        expand_tilde(&self.paths.data_dir)
    }

    pub fn downloads_dir(&self) -> PathBuf {
        expand_tilde(&self.paths.downloads_dir)
    }

    pub fn cache_dir(&self) -> PathBuf {
        if let Some(ref c) = self.paths.cache_dir {
            return expand_tilde(c);
        }
        if let Ok(xdg) = std::env::var("XDG_CACHE_HOME") {
            if !xdg.trim().is_empty() {
                return PathBuf::from(xdg).join("job-hunt");
            }
        }
        dirs::cache_dir()
            .unwrap_or_else(|| PathBuf::from(".cache"))
            .join("job-hunt")
    }

    pub fn state_dir(&self) -> PathBuf {
        if let Some(ref s) = self.paths.state_dir {
            return expand_tilde(s);
        }
        if let Ok(xdg) = std::env::var("XDG_STATE_HOME") {
            if !xdg.trim().is_empty() {
                return PathBuf::from(xdg).join("job-hunt");
            }
        }
        dirs::state_dir()
            .or_else(|| dirs::home_dir().map(|h| h.join(".local/state")))
            .unwrap_or_else(|| PathBuf::from(".state"))
            .join("job-hunt")
    }

    /// Auto-prune cached files older than `cache.ttl_days`. Safe to call on startup.
    pub fn prune_cache(&self) -> usize {
        let dir = self.cache_dir();
        if !dir.exists() {
            return 0;
        }
        let max_age = Duration::from_secs(self.cache.ttl_days.saturating_mul(86_400));
        let now = SystemTime::now();
        let mut removed = 0usize;
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file() {
                    if let Ok(meta) = entry.metadata() {
                        if let Ok(modified) = meta.modified() {
                            if let Ok(age) = now.duration_since(modified) {
                                if age > max_age && fs::remove_file(&path).is_ok() {
                                    removed += 1;
                                }
                            }
                        }
                    }
                }
            }
        }
        removed
    }
}

pub fn default_config_path() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.trim().is_empty() {
            return PathBuf::from(xdg).join("job-hunt/config.toml");
        }
    }
    dirs::config_dir()
        .or_else(|| dirs::home_dir().map(|h| h.join(".config")))
        .unwrap_or_else(|| PathBuf::from(".config"))
        .join("job-hunt/config.toml")
}

pub fn expand_tilde(path: &str) -> PathBuf {
    if let Some(stripped) = path.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(stripped);
        }
    } else if path == "~" {
        if let Some(home) = dirs::home_dir() {
            return home;
        }
    }
    PathBuf::from(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_example_config_toml() {
        let example = include_str!("../config.example.toml");
        let cfg: Config = toml::from_str(example).expect("config.example.toml must parse cleanly");
        assert_eq!(cfg.ai.extract.harness, "claude");
        assert_eq!(cfg.ai.extract.model, "claude-sonnet-5-5");
        assert_eq!(cfg.ai.extract.effort, "medium");
        assert_eq!(cfg.ai.brief.effort, "high");
        assert_eq!(cfg.filters.min_team_size, 10);
        assert_eq!(cfg.filters.max_team_size, 150);
        assert!(cfg.filters.us_only);
        assert_eq!(cfg.vc_boards.getro.len(), 7);
        assert_eq!(cfg.vc_boards.consider.len(), 4);
        assert_eq!(cfg.vc_boards.ssr.len(), 2);
        assert_eq!(cfg.ui.port, 7474);
    }

    #[test]
    fn ai_overrides_take_precedence() {
        let base = AiStageConfig {
            harness: "claude".into(),
            model: "claude-sonnet-5-5".into(),
            effort: "medium".into(),
        };
        let ov = AiOverrides {
            harness: Some("agy".into()),
            model: None,
            effort: Some("high".into()),
        };
        let resolved = base.with_overrides(&ov);
        assert_eq!(resolved.harness, "agy");
        assert!(resolved.model.is_empty());
        assert_eq!(
            base.with_overrides(&AiOverrides::default()).model,
            base.model
        );
        assert_eq!(resolved.effort, "high");
    }
}
