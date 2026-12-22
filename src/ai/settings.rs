//! Preview, probe and persist the same settings the pipeline uses.
use super::{cli_runner::validate_stage, extract_json_payload, LlmRequest, LlmRunner, TaskKind};
use crate::cli::AiArgs;
use crate::config::{AiOverrides, AiSettings, AiStageConfig, Config};
use anyhow::{bail, ensure, Context, Result};
use std::{fs, io::Write, path::Path};
use toml_edit::{DocumentMut, Item, Table};

pub async fn configure(
    path: &Path,
    settings: &AiSettings,
    overrides: &AiOverrides,
    args: &AiArgs,
    runner: &dyn LlmRunner,
) -> Result<()> {
    ensure!(
        !args.save
            || overrides.harness.is_some()
            || overrides.model.is_some()
            || overrides.effort.is_some(),
        "Supply --ai, --model or --effort to save a default"
    );
    let mut selected = Vec::new();
    println!("Config {}", path.display());
    for (name, stage) in [
        ("extract", &settings.extract),
        ("brief", &settings.brief),
        ("autofill", &settings.autofill),
    ] {
        let include = match args.stage.as_str() {
            "all" => true,
            "both" => name == "extract" || name == "brief",
            other => other == name,
        };
        if !include {
            continue;
        }
        let cfg = stage.with_overrides(overrides);
        validate_stage(&cfg)?;
        println!(
            "{}  harness={}  model={}  effort={}",
            name,
            cfg.harness,
            display(&cfg.model),
            display(&cfg.effort)
        );
        selected.push((name, cfg));
    }
    if args.check {
        for (name, cfg) in &selected {
            probe(name, cfg, runner)
                .await
                .with_context(|| format!("{name} check failed for {}", cfg.harness))?;
            println!("{name} check passed");
        }
    }
    if args.save {
        save(path, &selected)?;
        println!("Saved defaults to {}", path.display());
    }
    Ok(())
}

fn display(value: &str) -> &str {
    if value.is_empty() {
        "(provider default)"
    } else {
        value
    }
}

async fn probe(name: &str, cfg: &AiStageConfig, runner: &dyn LlmRunner) -> Result<()> {
    let extract = name == "extract";
    let req = LlmRequest {
        system_prompt: "This is a connectivity test. Use no tools. Return only the requested value.".into(),
        user_prompt: if extract { r#"Return exactly {"ok":true}"# } else { "Reply with exactly JOB_HUNT_OK" }.into(),
        json_schema: extract.then(|| r#"{"type":"object","properties":{"ok":{"type":"boolean"}},"required":["ok"],"additionalProperties":false}"#.into()),
        task_kind: match name {
            "extract" => TaskKind::Extract,
            "autofill" => TaskKind::Autofill,
            _ => TaskKind::Brief,
        },
    };
    let answer = runner.run(&req, cfg).await?;
    let ok = if extract {
        serde_json::from_str::<serde_json::Value>(extract_json_payload(&answer)).ok()
            == Some(serde_json::json!({"ok":true}))
    } else {
        answer.trim() == "JOB_HUNT_OK"
    };
    ensure!(ok, "The provider did not return the expected test response");
    Ok(())
}

fn table<'a>(
    parent: &'a mut dyn toml_edit::TableLike,
    key: &str,
) -> Result<&'a mut dyn toml_edit::TableLike> {
    let entry = parent.entry(key).or_insert_with(|| {
        let mut new = Table::new();
        new.set_implicit(true);
        Item::Table(new)
    });
    entry
        .as_table_like_mut()
        .with_context(|| format!("Expected a config table for {key}"))
}

pub fn save_stage_config(path: &Path, name: &str, cfg: &AiStageConfig) -> Result<()> {
    validate_stage(cfg)?;
    save(path, &[(name, cfg.clone())])
}

fn save(path: &Path, selected: &[(&str, AiStageConfig)]) -> Result<()> {
    // Resolve existing symlinks before atomic replacement.
    let path = if path.try_exists()? || path.is_symlink() {
        path.canonicalize()?
    } else {
        path.to_owned()
    };
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let original = if path.try_exists()? {
        fs::read_to_string(&path)?
    } else {
        String::new()
    };
    let mut doc = original.parse::<DocumentMut>()?;
    let ai = table(doc.as_table_mut(), "ai")?;
    for (name, cfg) in selected {
        let stage = table(ai, name)?;
        for (key, text) in [
            ("harness", &cfg.harness),
            ("model", &cfg.model),
            ("effort", &cfg.effort),
        ] {
            let mut value = toml_edit::Value::from(text.as_str());
            if let Some(old) = stage.get(key).and_then(Item::as_value) {
                if old.as_str() == Some(text) {
                    continue;
                }
                *value.decor_mut() = old.decor().clone();
            }
            stage.insert(key, Item::Value(value));
        }
    }
    let updated = doc.to_string();
    let parsed: Config = toml::from_str(&updated)?;
    for (name, cfg) in selected {
        let stage = match *name {
            "extract" => &parsed.ai.extract,
            "autofill" => &parsed.ai.autofill,
            _ => &parsed.ai.brief,
        };
        if stage.harness != cfg.harness || stage.model != cfg.model || stage.effort != cfg.effort {
            bail!("Could not verify updated AI settings for {name}");
        }
    }
    if updated == original {
        return Ok(());
    }
    fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    if path.exists() {
        tmp.as_file()
            .set_permissions(fs::metadata(&path)?.permissions())?;
    }
    tmp.write_all(updated.as_bytes())?;
    tmp.as_file().sync_all()?;
    tmp.persist(&path)?;
    Ok(())
}
