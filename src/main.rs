use anyhow::{Context, Result};
use clap::Parser;
use job_hunt::ai::cli_runner::CliLlmRunner;
use job_hunt::cli::{AutofillAction, Cli, Commands, ExtensionAction};
use job_hunt::config::Config;
use job_hunt::http::HttpClient;
use job_hunt::orchestrator;
use std::sync::Arc;
use tracing_subscriber::EnvFilter;

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn")),
        )
        .with_target(false)
        .init();

    let cli = Cli::parse();
    // Set API keys from `.env` while the process is still single-threaded.
    job_hunt::config::load_dotenv_if_present(cli.config.as_deref());
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("Failed to start the async runtime")?
        .block_on(run(cli))
}

async fn run(cli: Cli) -> Result<()> {
    let ai_overrides = cli.ai_overrides();
    let config_path = Config::config_path(cli.config.as_deref());
    let runner: Arc<dyn job_hunt::ai::LlmRunner> = Arc::new(CliLlmRunner::default());

    // Handle Chrome Native Messaging before any stdout output or cache pruning.
    if let Commands::NativeHost(_) = &cli.command {
        return job_hunt::autofill::native_host::run_stdio_host(
            &config_path,
            &ai_overrides,
            runner.as_ref(),
        )
        .await;
    }

    let cfg = Config::load(cli.config.as_deref())?;
    if let Commands::Ai(args) = &cli.command {
        return job_hunt::ai::settings::configure(
            &config_path,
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
        Commands::Import(args) => orchestrator::cmd_import(&cfg, args),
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
        Commands::NativeHost(_) => unreachable!(),
        Commands::Autofill(args) => match &args.action {
            AutofillAction::Init { resume_dir, force } => {
                let path = job_hunt::autofill::init_autofill_profile(
                    &cfg.data_dir(),
                    resume_dir.as_deref(),
                    *force,
                )?;
                println!("Initialized autofill profile at {}", path.display());
                Ok(())
            }
            AutofillAction::PruneLogs => {
                let stats = job_hunt::autofill::prune_autofill_logs(&cfg.state_dir(), &cfg.autofill);
                println!(
                    "Pruned {} trace log(s) and {} bug snapshot(s)",
                    stats.traces_removed, stats.bugs_removed
                );
                Ok(())
            }
            AutofillAction::Logs { bugs, last } => {
                let entries = job_hunt::autofill::list_logs(&cfg.state_dir(), *bugs, *last);
                if entries.is_empty() {
                    println!("No autofill logs found in {}", cfg.state_dir().display());
                } else {
                    for e in entries {
                        println!(
                            "[{}] {}  ats={}  company={}  filled={}  failed={}  {}",
                            e.kind,
                            e.modified_at,
                            e.ats.as_deref().unwrap_or("-"),
                            e.company.as_deref().unwrap_or("-"),
                            e.filled_count.map(|v| v.to_string()).unwrap_or_else(|| "-".into()),
                            e.failed_count.map(|v| v.to_string()).unwrap_or_else(|| "-".into()),
                            e.path,
                        );
                    }
                }
                Ok(())
            }
        },
        Commands::Extension(args) => match &args.action {
            ExtensionAction::Install {
                extension_id,
                extension_dir,
            } => {
                let report = job_hunt::autofill::install::install_native_host(
                    &config_path,
                    extension_id.as_deref(),
                    extension_dir.as_deref(),
                )?;
                println!("Installed Native Messaging host for extension ID: {}", report.extension_id);
                println!("Wrapper script: {}", report.wrapper_path.display());
                for m in &report.installed_manifests {
                    println!("Manifest:       {}", m.display());
                }
                println!("\nNext step in Chrome:");
                println!("  1. Open chrome://extensions and enable Developer mode");
                println!("  2. Click 'Load unpacked' and select the `extension/` directory");
                Ok(())
            }
        },
    }
}
