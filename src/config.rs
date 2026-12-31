use anyhow::{Context, Result};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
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
    pub regional_apis: RegionalApisConfig,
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
    #[serde(default)]
    pub decision: DecisionAiConfig,
}

/// `[ai.decision]`: OpenRouter's Decisions API, used for structured choices such as dedupe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionAiConfig {
    #[serde(default = "default_decision_model")]
    pub model: String,
    #[serde(default = "default_decision_endpoint")]
    pub endpoint: String,
    #[serde(default = "default_decision_key_env")]
    pub api_key_env: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl Default for DecisionAiConfig {
    fn default() -> Self {
        Self {
            model: default_decision_model(),
            endpoint: default_decision_endpoint(),
            api_key_env: default_decision_key_env(),
            enabled: true,
        }
    }
}

impl DecisionAiConfig {
    /// The API key from the environment variable named by `api_key_env`.
    pub fn api_key(&self) -> Option<String> {
        env_value(&self.api_key_env)
    }
}

pub fn default_decision_model() -> String {
    "google/gemini-decision-2".to_string()
}

fn default_decision_endpoint() -> String {
    "https://openrouter.ai/api/v1/decisions".to_string()
}

fn default_decision_key_env() -> String {
    "OPENROUTER_API_KEY".to_string()
}

fn default_true() -> bool {
    true
}

/// A non-blank environment variable. An empty name never matches.
fn env_value(name: &str) -> Option<String> {
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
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
            decision: DecisionAiConfig::default(),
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
        // Midwest portfolios
        GetroBoardConfig {
            name: "Drive Capital".to_string(),
            url: "https://jobs.drivecapital.com/jobs?q=intern".to_string(),
        },
        GetroBoardConfig {
            name: "Hyde Park VP".to_string(),
            url: "https://jobs.hydeparkvp.com/jobs?q=intern".to_string(),
        },
        GetroBoardConfig {
            name: "Origin Ventures".to_string(),
            url: "https://jobs.originventures.com/jobs?q=intern".to_string(),
        },
        GetroBoardConfig {
            name: "Lightbank".to_string(),
            url: "https://jobs.lightbank.com/jobs?q=intern".to_string(),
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
            url: "https://greylock.com/jobs/portfolio-jobs/".to_string(),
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

/// `[regional_apis]`: job APIs that need keys, named by environment variable, plus
/// toggles for the keyless built-in and target-company sources.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegionalApisConfig {
    #[serde(default = "default_usajobs_key_env")]
    pub usajobs_api_key_env: String,
    #[serde(default = "default_usajobs_email_env")]
    pub usajobs_email_env: String,
    #[serde(default = "default_theirstack_key_env")]
    pub theirstack_api_key_env: String,
    #[serde(default = "default_jooble_key_env")]
    pub jooble_api_key_env: String,
    #[serde(default = "default_true")]
    pub enable_builtin: bool,
    #[serde(default = "default_true")]
    pub enable_targets: bool,
}

impl Default for RegionalApisConfig {
    fn default() -> Self {
        Self {
            usajobs_api_key_env: default_usajobs_key_env(),
            usajobs_email_env: default_usajobs_email_env(),
            theirstack_api_key_env: default_theirstack_key_env(),
            jooble_api_key_env: default_jooble_key_env(),
            enable_builtin: true,
            enable_targets: true,
        }
    }
}

impl RegionalApisConfig {
    pub fn usajobs_api_key(&self) -> Option<String> {
        env_value(&self.usajobs_api_key_env)
    }

    /// USAJOBS requires the registered email as the `User-Agent` header.
    pub fn usajobs_email(&self) -> Option<String> {
        env_value(&self.usajobs_email_env)
    }

    pub fn theirstack_api_key(&self) -> Option<String> {
        env_value(&self.theirstack_api_key_env)
    }

    pub fn jooble_api_key(&self) -> Option<String> {
        env_value(&self.jooble_api_key_env)
    }
}

fn default_usajobs_key_env() -> String {
    "USAJOBS_API_KEY".to_string()
}
fn default_usajobs_email_env() -> String {
    "USAJOBS_EMAIL".to_string()
}
fn default_theirstack_key_env() -> String {
    "THEIRSTACK_API_KEY".to_string()
}
fn default_jooble_key_env() -> String {
    "JOOBLE_API_KEY".to_string()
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
            regional_apis: RegionalApisConfig::default(),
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
        load_dotenv_if_present(explicit_path);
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

/// `.env` files already applied in this process.
static LOADED_DOTENV: LazyLock<Mutex<HashSet<PathBuf>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

/// Read `.env` next to the selected config file (by default `~/.config/job-hunt/.env`)
/// and set each `KEY=VALUE` that the process environment does not already have.
///
/// Each file is applied once per process, so call this before the async runtime starts
/// threads; later calls such as the one in [`Config::load`] are then no-ops. Returns the
/// names it set. Values are never logged.
pub fn load_dotenv_if_present(config_path: Option<&Path>) -> Vec<String> {
    let config = Config::config_path(config_path);
    let dir = config
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let path = dir.join(".env");
    {
        let mut loaded = LOADED_DOTENV.lock().unwrap_or_else(|e| e.into_inner());
        if !loaded.insert(path.clone()) {
            return Vec::new();
        }
    }
    let raw = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                tracing::debug!("Could not read {}: {e}", path.display());
            }
            return Vec::new();
        }
    };
    let mut set = Vec::new();
    for (key, value) in parse_dotenv(&raw) {
        if std::env::var_os(&key).is_none() {
            std::env::set_var(&key, value);
            set.push(key);
        }
    }
    if !set.is_empty() {
        tracing::debug!("Loaded {} from {}", set.join(", "), path.display());
    }
    set
}

/// Parse `KEY=VALUE` lines. Skips blank lines, `#` comments and malformed lines, and
/// accepts an `export ` prefix and single- or double-quoted values. In an unquoted
/// value, ` #` starts a comment. Later lines override earlier ones.
pub fn parse_dotenv(raw: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for line in raw.trim_start_matches('\u{feff}').lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line
            .strip_prefix("export")
            .filter(|rest| rest.starts_with(char::is_whitespace))
            .map_or(line, str::trim_start);
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let valid_key = key
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        let Some(value) = dotenv_value(value.trim()) else {
            continue;
        };
        if !valid_key || value.contains('\0') {
            continue;
        }
        out.retain(|(k, _)| k != key);
        out.push((key.to_string(), value));
    }
    out
}

/// A value without its quotes, or `None` for an unterminated quote.
fn dotenv_value(value: &str) -> Option<String> {
    let mut chars = value.chars();
    match chars.next() {
        Some('\'') => {
            let rest = chars.as_str();
            rest.find('\'').map(|end| rest[..end].to_string())
        }
        Some('"') => {
            let mut out = String::new();
            let mut escaped = false;
            for c in chars {
                match (escaped, c) {
                    (true, 'n') => out.push('\n'),
                    (true, 'r') => out.push('\r'),
                    (true, 't') => out.push('\t'),
                    (true, other) => out.push(other),
                    (false, '\\') => {
                        escaped = true;
                        continue;
                    }
                    (false, '"') => return Some(out),
                    (false, other) => out.push(other),
                }
                escaped = false;
            }
            None
        }
        _ => {
            let end = value
                .char_indices()
                .find(|&(i, c)| c == '#' && value[..i].ends_with(char::is_whitespace))
                .map_or(value.len(), |(i, _)| i);
            Some(value[..end].trim_end().to_string())
        }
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
        assert_eq!(cfg.vc_boards.getro.len(), 11);
        for name in [
            "Drive Capital",
            "Hyde Park VP",
            "Origin Ventures",
            "Lightbank",
        ] {
            assert!(cfg.vc_boards.getro.iter().any(|b| b.name == name), "{name}");
        }
        assert_eq!(cfg.vc_boards.consider.len(), 4);
        assert_eq!(cfg.vc_boards.ssr.len(), 2);
        assert_eq!(cfg.ui.port, 7474);
        assert_eq!(cfg.ai.decision, DecisionAiConfig::default());
        assert_eq!(cfg.regional_apis, RegionalApisConfig::default());
    }

    #[test]
    fn decision_and_regional_defaults_fill_missing_sections() {
        let cfg: Config = toml::from_str("").unwrap();
        assert_eq!(cfg.ai.decision.model, "google/gemini-decision-2");
        assert_eq!(
            cfg.ai.decision.endpoint,
            "https://openrouter.ai/api/v1/decisions"
        );
        assert_eq!(cfg.ai.decision.api_key_env, "OPENROUTER_API_KEY");
        assert!(cfg.ai.decision.enabled);
        assert_eq!(cfg.regional_apis.usajobs_api_key_env, "USAJOBS_API_KEY");
        assert_eq!(cfg.regional_apis.usajobs_email_env, "USAJOBS_EMAIL");
        assert_eq!(
            cfg.regional_apis.theirstack_api_key_env,
            "THEIRSTACK_API_KEY"
        );
        assert_eq!(cfg.regional_apis.jooble_api_key_env, "JOOBLE_API_KEY");
        assert!(cfg.regional_apis.enable_builtin && cfg.regional_apis.enable_targets);
        assert_eq!(cfg.vc_boards.getro.len(), 8);

        // Partial sections keep the other defaults, and stage defaults are untouched.
        let cfg: Config = toml::from_str(
            "[ai.decision]\nenabled = false\n[ai.extract]\neffort = \"low\"\n\
             [regional_apis]\nenable_targets = false\njooble_api_key_env = \"MY_JOOBLE\"\n",
        )
        .unwrap();
        assert!(!cfg.ai.decision.enabled);
        assert_eq!(cfg.ai.decision.model, "google/gemini-decision-2");
        assert_eq!(cfg.ai.extract.effort, "low");
        assert_eq!(cfg.ai.extract.model, "claude-sonnet-5-5");
        assert!(!cfg.regional_apis.enable_targets && cfg.regional_apis.enable_builtin);
        assert_eq!(cfg.regional_apis.jooble_api_key_env, "MY_JOOBLE");
        assert_eq!(cfg.regional_apis.usajobs_api_key_env, "USAJOBS_API_KEY");
    }

    #[test]
    fn blank_env_names_and_values_read_as_missing() {
        let mut cfg = DecisionAiConfig {
            api_key_env: " ".into(),
            ..Default::default()
        };
        assert_eq!(cfg.api_key(), None);
        cfg.api_key_env = "JOB_HUNT_TEST_UNSET_DECISION_KEY".into();
        assert_eq!(cfg.api_key(), None);
    }

    #[test]
    fn parses_dotenv_lines() {
        let raw = "\u{feff}# keys\n\n\
            PLAIN=abc123\n\
            export EXPORTED = 'single # kept'\n\
            DOUBLE=\"two \\\"words\\\"\\n\" # trailing\n\
            INLINE=value # comment\n\
            HASHED=a#b\n\
            EMPTY=\n\
            EQUALS=x=y\n\
            exported_lower=1\n\
            exportNOSPACE=2\n\
            1BAD=nope\n\
            BAD-KEY=nope\n\
            UNTERMINATED=\"oops\n\
            no equals here\n\
            PLAIN=override\r\n";
        let parsed = parse_dotenv(raw);
        let get = |k: &str| {
            parsed
                .iter()
                .find(|(key, _)| key == k)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(get("PLAIN"), Some("override"));
        assert_eq!(get("EXPORTED"), Some("single # kept"));
        assert_eq!(get("DOUBLE"), Some("two \"words\"\n"));
        assert_eq!(get("INLINE"), Some("value"));
        assert_eq!(get("HASHED"), Some("a#b"));
        assert_eq!(get("EMPTY"), Some(""));
        assert_eq!(get("EQUALS"), Some("x=y"));
        assert_eq!(get("exported_lower"), Some("1"));
        assert_eq!(get("exportNOSPACE"), Some("2"));
        for missing in ["1BAD", "BAD-KEY", "UNTERMINATED", "no equals here"] {
            assert_eq!(get(missing), None, "{missing}");
        }
        assert_eq!(parsed.len(), 9);
    }

    #[test]
    fn dotenv_sets_only_missing_variables_once() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.toml");
        let new_key = "JOB_HUNT_TEST_DOTENV_NEW";
        let kept_key = "JOB_HUNT_TEST_DOTENV_KEPT";
        std::env::set_var(kept_key, "from-process");
        fs::write(
            dir.path().join(".env"),
            format!("{new_key}=\"from-file\"\nexport {kept_key}=from-file\n"),
        )
        .unwrap();

        assert_eq!(load_dotenv_if_present(Some(&config)), vec![new_key]);
        assert_eq!(std::env::var(new_key).unwrap(), "from-file");
        assert_eq!(std::env::var(kept_key).unwrap(), "from-process");
        // Config::load reuses the same file without setting anything again.
        std::env::remove_var(new_key);
        fs::write(&config, "").unwrap();
        Config::load(Some(&config)).unwrap();
        assert!(std::env::var_os(new_key).is_none());
        std::env::remove_var(kept_key);

        // No file is not an error.
        let empty = tempfile::tempdir().unwrap();
        assert!(load_dotenv_if_present(Some(&empty.path().join("config.toml"))).is_empty());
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
