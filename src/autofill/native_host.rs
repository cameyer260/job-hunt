//! Chrome Native Messaging host (`job-hunt native-host`).
//!
//! Spawns on demand when Chrome sends a message, processes requests over stdin/stdout
//! using Chrome's 4-byte little-endian length-prefixed JSON protocol, and exits cleanly
//! on EOF. Never spawns `job-hunt ui` or leaves a background daemon running.

use crate::ai::settings::save_stage_config;
use crate::ai::LlmRunner;
use crate::autofill::ai_draft::{
    draft_batch, draft_single, fill_unknown_fields, DraftBatchRequest, DraftSingleRequest,
    FillUnknownFieldsRequest,
};
use crate::autofill::tracker::{lookup_job, record_application, LogApplicationRequest, LookupJobRequest};
use crate::autofill::{
    delete_answer_memory, list_logs, prune_autofill_logs, read_answer_memory,
    read_autofill_profile, read_resume_base64, save_answer_memory, write_bug_snapshot,
    write_trace_log,
};
use crate::config::{AiOverrides, AiStageConfig, Config};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{self, Read, Write};
use std::path::Path;

const MAX_INCOMING_BYTES: usize = 4 * 1024 * 1024;
const MAX_OUTGOING_BYTES: usize = 1024 * 1024; // Chrome Native Messaging hard 1 MiB host->ext cap

#[derive(Debug, Clone, Deserialize)]
pub struct NativeRequest {
    #[serde(default)]
    pub id: Option<String>,
    pub action: String,
    #[serde(default)]
    pub payload: Value,
}

#[derive(Debug, Clone, Serialize)]
pub struct NativeResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl NativeResponse {
    fn ok(id: Option<String>, data: Value) -> Self {
        Self {
            id,
            ok: true,
            data: Some(data),
            error: None,
        }
    }

    fn err(id: Option<String>, msg: impl Into<String>) -> Self {
        Self {
            id,
            ok: false,
            data: None,
            error: Some(msg.into()),
        }
    }
}

/// Run the Chrome Native Messaging loop on stdin/stdout until EOF.
pub async fn run_stdio_host(
    config_path: &Path,
    ai_overrides: &AiOverrides,
    runner: &dyn LlmRunner,
) -> Result<()> {
    let mut stdin = io::stdin().lock();
    let mut stdout = io::stdout().lock();

    while let Some(raw_bytes) = read_frame(&mut stdin)? {
        // Reload config on each request so CLI changes (`job-hunt ai --save`) take effect immediately.
        let response = match serde_json::from_slice::<NativeRequest>(&raw_bytes) {
            Ok(req) => {
                let req_id = req.id.clone();
                match Config::load(Some(config_path)) {
                    Ok(cfg) => handle_request(&cfg, config_path, ai_overrides, runner, req).await,
                    Err(e) => NativeResponse::err(req_id, format!("Failed to load config: {e:#}")),
                }
            }
            Err(e) => NativeResponse::err(None, format!("Malformed native message JSON: {e}")),
        };
        write_frame(&mut stdout, &response)?;
    }

    Ok(())
}

pub fn read_frame<R: Read>(reader: &mut R) -> Result<Option<Vec<u8>>> {
    let mut len_buf = [0u8; 4];
    match reader.read_exact(&mut len_buf) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e).context("Failed reading native messaging length header"),
    }
    let len = u32::from_le_bytes(len_buf) as usize;
    if len == 0 {
        return Ok(Some(Vec::new()));
    }
    if len > MAX_INCOMING_BYTES {
        bail!("Incoming native message exceeds {} bytes ({len})", MAX_INCOMING_BYTES);
    }
    let mut buf = vec![0u8; len];
    reader
        .read_exact(&mut buf)
        .context("Failed reading native messaging body")?;
    Ok(Some(buf))
}

pub fn write_frame<W: Write>(writer: &mut W, resp: &NativeResponse) -> Result<()> {
    let bytes = serde_json::to_vec(resp)?;
    if bytes.len() > MAX_OUTGOING_BYTES {
        let fallback = NativeResponse::err(
            resp.id.clone(),
            format!(
                "Response payload ({} bytes) exceeds Chrome's 1 MiB native messaging limit",
                bytes.len()
            ),
        );
        let fb_bytes = serde_json::to_vec(&fallback)?;
        writer.write_all(&(fb_bytes.len() as u32).to_le_bytes())?;
        writer.write_all(&fb_bytes)?;
        writer.flush()?;
        return Ok(());
    }
    writer.write_all(&(bytes.len() as u32).to_le_bytes())?;
    writer.write_all(&bytes)?;
    writer.flush()?;
    Ok(())
}

pub async fn handle_request(
    cfg: &Config,
    config_path: &Path,
    ai_overrides: &AiOverrides,
    runner: &dyn LlmRunner,
    req: NativeRequest,
) -> NativeResponse {
    let id = req.id.clone();
    match dispatch(cfg, config_path, ai_overrides, runner, &req.action, req.payload).await {
        Ok(data) => NativeResponse::ok(id, data),
        Err(e) => NativeResponse::err(id, format!("{e:#}")),
    }
}

async fn dispatch(
    cfg: &Config,
    config_path: &Path,
    ai_overrides: &AiOverrides,
    runner: &dyn LlmRunner,
    action: &str,
    payload: Value,
) -> Result<Value> {
    let data_dir = cfg.data_dir();
    let state_dir = cfg.state_dir();

    match action {
        "ping" => {
            let ai_autofill = cfg.ai.autofill.with_overrides(ai_overrides);
            let has_profile = read_autofill_profile(&data_dir)?.is_some();
            Ok(json!({
                "version": env!("CARGO_PKG_VERSION"),
                "data_dir": data_dir.display().to_string(),
                "state_dir": state_dir.display().to_string(),
                "has_profile": has_profile,
                "ai_autofill": ai_autofill,
            }))
        }
        "get_profile" => {
            let profile = read_autofill_profile(&data_dir)?;
            let memory = read_answer_memory(&data_dir)?;
            let ai_autofill = cfg.ai.autofill.with_overrides(ai_overrides);
            Ok(json!({
                "profile": profile,
                "answers": memory.answers,
                "ai_autofill": ai_autofill,
            }))
        }
        "get_resume" => {
            let profile = read_autofill_profile(&data_dir)?
                .context("autofill.json not found; run `job-hunt autofill init` first")?;
            let variant_id = payload.get("variant_id").and_then(Value::as_str);
            let resume = read_resume_base64(&profile, variant_id)?;
            Ok(serde_json::to_value(resume)?)
        }
        "save_answer" => {
            let question = payload
                .get("question")
                .and_then(Value::as_str)
                .context("Missing `question`")?;
            let answer = payload
                .get("answer")
                .and_then(Value::as_str)
                .context("Missing `answer`")?;
            let ats = payload
                .get("ats")
                .and_then(Value::as_str)
                .unwrap_or("");
            let (key, saved) = save_answer_memory(&data_dir, question, answer, ats)?;
            Ok(json!({ "key": key, "entry": saved }))
        }
        "delete_answer" => {
            let key = payload
                .get("key")
                .or_else(|| payload.get("question"))
                .and_then(Value::as_str)
                .context("Missing `key` or `question`")?;
            let removed = delete_answer_memory(&data_dir, key)?;
            Ok(json!({ "removed": removed }))
        }
        "lookup_job" => {
            let req: LookupJobRequest = serde_json::from_value(payload)?;
            let res = lookup_job(&data_dir, &req)?;
            Ok(serde_json::to_value(res)?)
        }
        "log_application" => {
            let req: LogApplicationRequest = serde_json::from_value(payload)?;
            let res = record_application(&data_dir, &req)?;
            Ok(serde_json::to_value(res)?)
        }
        "draft_answer" => {
            let req: DraftSingleRequest = serde_json::from_value(payload)?;
            let res = draft_single(cfg, ai_overrides, runner, &req).await?;
            Ok(serde_json::to_value(res)?)
        }
        "draft_batch" => {
            let req: DraftBatchRequest = serde_json::from_value(payload)?;
            let res = draft_batch(cfg, ai_overrides, runner, &req).await?;
            Ok(serde_json::to_value(res)?)
        }
        "fill_unknown_fields" => {
            let req: FillUnknownFieldsRequest = serde_json::from_value(payload)?;
            let res = fill_unknown_fields(cfg, ai_overrides, runner, &req).await?;
            Ok(serde_json::to_value(res)?)
        }
        "set_ai_config" => {
            let harness = payload
                .get("harness")
                .and_then(Value::as_str)
                .context("Missing `harness`")?
                .trim()
                .to_lowercase();
            let model = payload
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let effort = payload
                .get("effort")
                .and_then(Value::as_str)
                .unwrap_or("low")
                .trim()
                .to_string();
            let stage = AiStageConfig {
                harness,
                model,
                effort,
            };
            save_stage_config(config_path, "autofill", &stage)?;
            Ok(json!({ "ai_autofill": stage }))
        }
        "save_trace_log" => {
            let (path, stats) = write_trace_log(&state_dir, &cfg.autofill, &payload)?;
            Ok(json!({
                "path": path.display().to_string(),
                "pruned": stats,
            }))
        }
        "save_bug_report" => {
            let (json_path, html_path, stats) =
                write_bug_snapshot(&state_dir, &cfg.autofill, &payload)?;
            Ok(json!({
                "path": json_path.display().to_string(),
                "html_path": html_path.map(|p| p.display().to_string()),
                "pruned": stats,
            }))
        }
        "list_logs" => {
            let bugs_only = payload
                .get("bugs_only")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let limit = payload
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(20) as usize;
            let pruned = prune_autofill_logs(&state_dir, &cfg.autofill);
            let entries = list_logs(&state_dir, bugs_only, limit);
            Ok(json!({ "entries": entries, "pruned": pruned }))
        }
        other => bail!("Unknown native-host action: '{other}'"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::LlmRequest;
    use async_trait::async_trait;
    use std::io::Cursor;

    struct DummyRunner;
    #[async_trait]
    impl LlmRunner for DummyRunner {
        async fn run(&self, _req: &LlmRequest, _cfg: &AiStageConfig) -> Result<String> {
            Ok("Test drafted response.".into())
        }
    }

    #[test]
    fn frame_roundtrip_length_prefixed_json() {
        let resp = NativeResponse::ok(Some("1".into()), json!({"hello": "world"}));
        let mut buf = Vec::new();
        write_frame(&mut buf, &resp).unwrap();

        let mut cursor = Cursor::new(buf);
        let raw = read_frame(&mut cursor).unwrap().unwrap();
        let val: Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(val["ok"], true);
        assert_eq!(val["id"], "1");
        assert_eq!(val["data"]["hello"], "world");
        assert!(read_frame(&mut cursor).unwrap().is_none());
    }

    #[tokio::test]
    async fn native_host_dispatch_ping_log_and_trace() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        std::fs::write(
            &cfg_path,
            format!(
                "[paths]\ndata_dir = {:?}\nstate_dir = {:?}\n",
                dir.path().join("data").display().to_string(),
                dir.path().join("state").display().to_string(),
            ),
        )
        .unwrap();
        let cfg = Config::load(Some(&cfg_path)).unwrap();
        let runner = DummyRunner;

        let ping = handle_request(
            &cfg,
            &cfg_path,
            &AiOverrides::default(),
            &runner,
            NativeRequest {
                id: Some("p1".into()),
                action: "ping".into(),
                payload: json!({}),
            },
        )
        .await;
        assert!(ping.ok);
        assert_eq!(ping.data.unwrap()["ai_autofill"]["harness"], "pi");

        let logged = handle_request(
            &cfg,
            &cfg_path,
            &AiOverrides::default(),
            &runner,
            NativeRequest {
                id: Some("l1".into()),
                action: "log_application".into(),
                payload: json!({
                    "company": "Stripe",
                    "role": "SWE Intern",
                    "job_url": "https://boards.greenhouse.io/stripe/jobs/999",
                    "ats": "Greenhouse"
                }),
            },
        )
        .await;
        assert!(logged.ok);
        assert_eq!(logged.data.unwrap()["action"], "created");

        let bug = handle_request(
            &cfg,
            &cfg_path,
            &AiOverrides::default(),
            &runner,
            NativeRequest {
                id: Some("b1".into()),
                action: "save_bug_report".into(),
                payload: json!({
                    "ats": "Workday",
                    "company": "HP",
                    "url": "https://hp.wd5.myworkdayjobs.com/test",
                    "sanitized_html": "<form><input name='q1'></form>"
                }),
            },
        )
        .await;
        assert!(bug.ok);
        assert!(bug.data.unwrap()["html_path"].as_str().is_some());
    }
}
