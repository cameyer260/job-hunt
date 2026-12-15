use anyhow::Result;
use clap::Parser;
use job_hunt::ai::cli_runner::CliLlmRunner;
use job_hunt::cli::{Cli, Commands};
use job_hunt::config::Config;
use job_hunt::http::HttpClient;
use job_hunt::orchestrator;
use std::sync::Arc;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn")),
        )
        .with_target(false)
        .init();

    let cli = Cli::parse();
    let ai_overrides = cli.ai_overrides();
    let cfg = Config::load(cli.config.as_deref())?;
    let runner: Arc<dyn job_hunt::ai::LlmRunner> = Arc::new(CliLlmRunner::default());
    if let Commands::Ai(args) = &cli.command {
        return job_hunt::ai::settings::configure(
            &Config::config_path(cli.config.as_deref()),
            &cfg.ai,
            &ai_overrides,
            args,
            runner.as_ref(),
        )
        .await;
    }
    // Avoid blocking imports, health checks or deterministic runs on unused AI settings.
    let (extract, brief) = match &cli.command {
        Commands::Scan(a) => (!a.no_llm_dedupe, false),
        Commands::Discover(a) => (!a.no_llm, false),
        Commands::Populate(a) => (!a.no_llm_dedupe || !a.skip_discover || !a.no_ui, !a.no_ui),
        Commands::Enrich(_) => (true, false),
        Commands::Brief(_) => (false, true),
        Commands::Run(_) | Commands::Ui(_) | Commands::Prepare => (true, true),
        _ => (false, false),
    };
    for (needed, stage) in [(extract, &cfg.ai.extract), (brief, &cfg.ai.brief)] {
        if needed {
            job_hunt::ai::cli_runner::validate_stage(&stage.with_overrides(&ai_overrides))?;
        }
    }
    let _pruned = cfg.prune_cache();
    let http = HttpClient::new(cfg.http.clone(), cfg.cache_dir())?;

    match &cli.command {
        Commands::Ai(_) => unreachable!(),
        Commands::Populate(args) | Commands::Run(args) => {
            let prepare = matches!(cli.command, Commands::Run(_));
            orchestrator::cmd_refresh(cfg, http, runner, ai_overrides, args, prepare).await
        }
        Commands::Import(args) => orchestrator::cmd_import(&cfg, args, false),
        Commands::Prepare => {
            orchestrator::cmd_prepare(&cfg, &http, runner.as_ref(), &ai_overrides).await
        }
        Commands::Scan(args) => {
            orchestrator::cmd_scan(&cfg, &http, runner.as_ref(), &ai_overrides, args).await
        }
        Commands::Discover(args) => {
            orchestrator::cmd_discover(&cfg, &http, runner.as_ref(), &ai_overrides, args).await
        }
        Commands::Enrich(args) => {
            orchestrator::cmd_enrich(&cfg, &http, runner.as_ref(), &ai_overrides, args).await
        }
        Commands::Brief(args) => {
            orchestrator::cmd_brief(&cfg, &http, runner.as_ref(), &ai_overrides, args).await
        }
        Commands::Ui(args) => orchestrator::cmd_ui(cfg, http, runner, ai_overrides, args).await,
        Commands::Health(args) => orchestrator::cmd_health(&cfg, args),
    }
}
