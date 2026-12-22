use crate::config::AiOverrides;
use clap::{Args, Parser, Subcommand};
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(
    name = "job-hunt",
    version,
    about = "Local-first CLI and browser UI for SWE internship postings and startup cold outreach"
)]
pub struct Cli {
    /// Path to config.toml (defaults to ./config.toml or ~/.config/job-hunt/config.toml)
    #[arg(long, global = true)]
    pub config: Option<PathBuf>,

    /// Override the headless AI harness for this invocation
    #[arg(long, global = true, value_parser = ["claude","codex","agy","pi","grok","cursor"], ignore_case = true)]
    pub ai: Option<String>,

    /// Override AI model ID
    #[arg(long, global = true)]
    pub model: Option<String>,

    /// Override reasoning effort (depends on the model)
    #[arg(long, global = true)]
    pub effort: Option<String>,

    #[command(subcommand)]
    pub command: Commands,
}

impl Cli {
    pub fn ai_overrides(&self) -> AiOverrides {
        AiOverrides {
            harness: self.ai.clone(),
            model: self.model.clone(),
            effort: self.effort.clone(),
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Preview AI settings, test with synthetic input, or save selected defaults
    Ai(AiArgs),

    /// Import applications, find jobs and startups, then open the UI for review
    Populate(RunArgs),

    /// Enrich contacts and draft missing briefs for startups already marked 'go'
    Prepare,

    /// Refresh both lists, prepare existing 'go' leads if any, then open the UI
    Run(RunArgs),

    /// Import Simplify tracked-jobs CSV export into applications.csv and mark postings applied
    Import(ImportArgs),

    /// Refresh postings.csv from GitHub trackers and VC portfolio boards
    Scan(ScanArgs),

    /// Refresh outreach.csv from SEC Form D, funding RSS, YC directory, and Hacker News
    Discover(DiscoverArgs),

    /// Run contact enrichment waterfall for outreach.csv rows marked 'go' (or a specific company)
    Enrich(EnrichArgs),

    /// Generate outreach/<slug>.md research briefs for 'go' rows missing a brief (or a specific company)
    Brief(BriefArgs),

    /// Start the embedded local web UI
    Ui(UiArgs),

    /// Inspect recent run logs, source errors, and schema/0-result drift warnings
    Health(HealthArgs),

    /// Chrome Native Messaging stdio host (invoked automatically by Chrome; exits on EOF)
    NativeHost(NativeHostArgs),

    /// Manage local autofill profile, answer memory, and trace/bug logs
    Autofill(AutofillArgs),

    /// Install or manage the companion Chrome autofill extension native messaging host
    Extension(ExtensionArgs),
}

#[derive(Debug, Args)]
pub struct RunArgs {
    /// Skip launching the local web UI at the end
    #[arg(long)]
    pub no_ui: bool,

    /// Skip Simplify CSV auto-import
    #[arg(long)]
    pub skip_import: bool,

    /// Skip startup cold-outreach discovery
    #[arg(long)]
    pub skip_discover: bool,

    /// Disable LLM tie-breaker during fuzzy posting deduplication
    #[arg(long)]
    pub no_llm_dedupe: bool,
}

#[derive(Debug, Args)]
pub struct ImportArgs {
    /// Path to Simplify CSV export (defaults to newest Simplify_Tracked_Jobs_*.csv in downloads_dir)
    pub path: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct ScanArgs {
    /// Skip LLM tie-breaker for ambiguous same-company deduplication pairs
    #[arg(long)]
    pub no_llm_dedupe: bool,

    /// Comma-separated subset of sources to run (e.g. simplify,applyguy,vanshb03,speedyapply,jobright,cyberjobs,zapply,notify,vc)
    #[arg(long, value_delimiter = ',', value_parser = parse_scan_source)]
    pub sources: Option<Vec<String>>,
}

#[derive(Debug, Args)]
pub struct DiscoverArgs {
    /// Comma-separated subset of sources to run (e.g. sec,rss,yc,hn)
    #[arg(long, value_delimiter = ',')]
    pub sources: Option<Vec<String>>,

    /// Skip LLM extraction (deterministic pre-filter / structured sources only)
    #[arg(long)]
    pub no_llm: bool,
}

#[derive(Debug, Args)]
pub struct EnrichArgs {
    /// Optional company name or slug (if omitted, enriches all 'go' rows missing contact/email)
    pub company: Option<String>,
}

#[derive(Debug, Args)]
pub struct BriefArgs {
    /// Optional company name or slug (if omitted, generates briefs for all 'go' rows missing a brief)
    pub company: Option<String>,

    /// Overwrite existing brief if already present
    #[arg(long)]
    pub force: bool,
}

#[derive(Debug, Args)]
pub struct UiArgs {
    /// Override server port (defaults to config ui.port = 7474)
    #[arg(long)]
    pub port: Option<u16>,

    /// Do not automatically open the browser
    #[arg(long)]
    pub no_open: bool,
}

#[derive(Debug, Args)]
pub struct HealthArgs {
    /// Number of most recent runs to display
    #[arg(long, default_value_t = 5)]
    pub last: usize,
}

fn parse_scan_source(s: &str) -> Result<String, String> {
    match s.trim().to_ascii_lowercase().as_str() {
        "github" | "simplify" | "applyguy" | "vanshb03" | "speedyapply" | "jobright"
        | "jobright_data" | "jobright_eng" | "jobright_ba" | "jobright_consultant"
        | "jobright_sales" | "cyberjobs" | "zapply" | "notify" | "vc" | "vc_boards" | "getro"
        | "consider" | "ssr" => Ok(s.trim().to_lowercase()),
        _ => Err(format!(
            "Invalid scan sources selected. Unknown source '{s}'"
        )),
    }
}

#[derive(Debug, Args)]
pub struct AiArgs {
    /// Test the selected stages using tiny synthetic prompts (uses provider quota)
    #[arg(long)]
    pub check: bool,

    /// Persist the overrides in the active config after any requested checks succeed
    #[arg(long)]
    pub save: bool,

    /// Which AI settings to inspect, check or save
    #[arg(long, default_value = "both", value_parser = ["extract", "brief", "autofill", "both", "all"])]
    pub stage: String,
}

#[derive(Debug, Args)]
pub struct NativeHostArgs {
    /// Trailing Chrome extension origin argument passed automatically by Chrome
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    pub _chrome_args: Vec<String>,
}

#[derive(Debug, Args)]
pub struct AutofillArgs {
    #[command(subcommand)]
    pub action: AutofillAction,
}

#[derive(Debug, Subcommand)]
pub enum AutofillAction {
    /// Initialize autofill.json from profile.md and scan your resume folder
    Init {
        /// Resume directory to scan (defaults to ~/Documents/resume)
        #[arg(long)]
        resume_dir: Option<PathBuf>,
        /// Overwrite existing autofill.json
        #[arg(long)]
        force: bool,
    },
    /// Prune expired autofill trace logs and bug snapshots per configured TTL
    PruneLogs,
    /// List recent autofill trace logs and captured bug snapshots
    Logs {
        /// Show only captured bug reports
        #[arg(long)]
        bugs: bool,
        /// Maximum entries to display
        #[arg(long, default_value_t = 15)]
        last: usize,
    },
}

#[derive(Debug, Args)]
pub struct ExtensionArgs {
    #[command(subcommand)]
    pub action: ExtensionAction,
}

#[derive(Debug, Subcommand)]
pub enum ExtensionAction {
    /// Register the Chrome/Chromium Native Messaging host manifest for this binary
    Install {
        /// Explicit 32-character Chrome extension ID (auto-derived from extension/manifest.json by default)
        #[arg(long)]
        extension_id: Option<String>,
        /// Path to the unpacked extension directory (defaults to ./extension)
        #[arg(long)]
        extension_dir: Option<PathBuf>,
    },
}

#[cfg(test)]
mod tests {
    use super::parse_scan_source;

    #[test]
    fn scan_sources_accept_every_feed_name() {
        let jobright = crate::sources::github_lists::JOBRIGHT_FEEDS
            .iter()
            .map(|(name, _)| *name);
        for name in ["github", "cyberjobs", "zapply", "notify", "vc"]
            .into_iter()
            .chain(jobright)
        {
            assert_eq!(parse_scan_source(name).as_deref(), Ok(name));
        }
        assert_eq!(parse_scan_source(" Zapply ").as_deref(), Ok("zapply"));
        assert!(parse_scan_source("jobright_unknown").is_err());
    }
}
