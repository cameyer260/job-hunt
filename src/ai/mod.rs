pub mod cli_runner;
pub mod decisions;
pub mod prompts;
pub mod settings;

pub use decisions::{
    ChoiceAnswer, DecisionAnswer, DecisionClient, DecisionError, DecisionQuestion,
    DecisionResponse, NoulAnswer, NoulCriteria,
};

use crate::config::{AiSettings, AiStageConfig};
use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use serde::de::{DeserializeOwned, IgnoredAny};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskKind {
    Extract,
    Brief,
    Autofill,
}

#[derive(Debug, Clone)]
pub struct LlmRequest {
    pub system_prompt: String,
    pub user_prompt: String,
    pub json_schema: Option<String>,
    pub task_kind: TaskKind,
}

#[async_trait]
pub trait LlmRunner: Send + Sync {
    async fn run(&self, req: &LlmRequest, cfg: &AiStageConfig) -> Result<String>;
}

/// Pick the per-stage AI config (`[ai.extract]`, `[ai.brief]`, or `[ai.autofill]`) for a task.
pub fn stage_config_for(ai: &AiSettings, kind: TaskKind) -> &AiStageConfig {
    match kind {
        TaskKind::Extract => &ai.extract,
        TaskKind::Brief => &ai.brief,
        TaskKind::Autofill => &ai.autofill,
    }
}

/// Max number of `{` / `[` start positions tried when hunting for JSON inside prose.
const MAX_JSON_CANDIDATES: usize = 64;
/// Max characters of an invalid response echoed back to the model on retry.
const RETRY_SNIPPET_CHARS: usize = 1_500;

/// Locate the JSON payload inside a raw LLM response.
///
/// Handles, in order:
/// 1. A response that already is raw JSON (returned as-is, even if it contains backticks in strings).
/// 2. Markdown code fences (```` ```json ... ``` ```` or bare ```` ``` ... ``` ````), preferring a
///    fenced block whose body is JSON.
/// 3. The outermost valid JSON object/array embedded in stray prose.
///
/// If nothing parses, returns the best-effort trimmed body so the caller's serde error is meaningful.
pub fn extract_json_payload(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return trimmed;
    }
    if (trimmed.starts_with('{') || trimmed.starts_with('['))
        && serde_json::from_str::<IgnoredAny>(trimmed).is_ok()
    {
        return trimmed;
    }

    let mut fallback: Option<&str> = None;
    for block in fenced_blocks(trimmed) {
        if let Some(json) = find_outermost_json(block) {
            return json;
        }
        fallback.get_or_insert(block);
    }

    if let Some(json) = find_outermost_json(trimmed) {
        return json;
    }
    fallback.unwrap_or(trimmed)
}

/// Iterate over the bodies of Markdown code fences (```lang\n ... ```), trimmed.
/// An unterminated final fence yields the remainder of the text.
fn fenced_blocks(s: &str) -> Vec<&str> {
    let mut blocks = Vec::new();
    let mut rest = s;
    while let Some(open) = rest.find("```") {
        let after_ticks = &rest[open + 3..];
        // Skip the info string (e.g. `json`) up to the end of the line.
        let body_start = match after_ticks.find('\n') {
            Some(nl) => nl + 1,
            None => {
                // Single-line fence like ```{"a":1}```: the body starts right after the ticks
                // minus any info-string letters.
                after_ticks.find(['{', '[']).unwrap_or(after_ticks.len())
            }
        };
        let body_and_rest = &after_ticks[body_start..];
        match body_and_rest.find("```") {
            Some(close) => {
                blocks.push(body_and_rest[..close].trim());
                rest = &body_and_rest[close + 3..];
            }
            None => {
                blocks.push(body_and_rest.trim());
                break;
            }
        }
    }
    blocks
}

/// Find the earliest-starting balanced `{...}` / `[...]` span that is valid JSON.
fn find_outermost_json(s: &str) -> Option<&str> {
    let mut tried = 0usize;
    for (start, ch) in s.char_indices() {
        if ch != '{' && ch != '[' {
            continue;
        }
        tried += 1;
        if tried > MAX_JSON_CANDIDATES {
            break;
        }
        if let Some(end) = balanced_end(s, start) {
            let candidate = &s[start..end];
            if serde_json::from_str::<IgnoredAny>(candidate).is_ok() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Given `s[start]` is `{` or `[`, return the byte index just past its matching closer,
/// honoring JSON string literals and escapes. Returns None on mismatch / unterminated input.
fn balanced_end(s: &str, start: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut stack: Vec<u8> = Vec::new();
    let mut in_string = false;
    let mut escaped = false;
    for (i, &b) in bytes.iter().enumerate().skip(start) {
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' => stack.push(b'}'),
            b'[' => stack.push(b']'),
            b'}' | b']' => {
                if stack.pop() != Some(b) {
                    return None;
                }
                if stack.is_empty() {
                    return Some(i + 1);
                }
            }
            _ => {}
        }
    }
    None
}

/// Truncate to at most `max_chars` characters (char-boundary safe), appending `…` when cut.
pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => format!("{}…", &s[..idx]),
        None => s.to_string(),
    }
}

fn parse_json_response<T: DeserializeOwned>(
    raw: &str,
) -> std::result::Result<T, serde_json::Error> {
    serde_json::from_str::<T>(extract_json_payload(raw))
}

/// Build the one-shot repair request sent after a JSON parse failure. Calls are stateless,
/// so the original task is repeated verbatim with the error + offending output appended.
fn build_retry_request(
    req: &LlmRequest,
    invalid_output: &str,
    err: &serde_json::Error,
) -> LlmRequest {
    let snippet = truncate_chars(invalid_output.trim(), RETRY_SNIPPET_CHARS);
    let schema_hint = match req.json_schema.as_deref() {
        Some(schema) if !schema.trim().is_empty() => {
            format!("It must validate against this JSON Schema:\n{schema}\n")
        }
        _ => "It must match the JSON structure described in the instructions above.\n".to_string(),
    };
    let user_prompt = format!(
        "{original}\n\n\
         ---\n\
         IMPORTANT — RETRY: your previous response could not be parsed as JSON.\n\
         Parse error: {err}\n\
         Your previous (invalid) output began with:\n\
         <<<\n{snippet}\n>>>\n\n\
         Respond again with ONLY strictly valid raw JSON for the task above. \
         No Markdown code fences, no comments, no trailing commas, no prose before or after.\n\
         {schema_hint}",
        original = req.user_prompt,
    );
    LlmRequest {
        system_prompt: req.system_prompt.clone(),
        user_prompt,
        json_schema: req.json_schema.clone(),
        task_kind: req.task_kind,
    }
}

/// Run a JSON-producing request; on a parse failure, retry exactly once with the serde error and
/// the invalid snippet appended. A second failure returns a descriptive error (never silently drops).
pub async fn run_json_with_retry<T: DeserializeOwned>(
    runner: &dyn LlmRunner,
    req: &LlmRequest,
    cfg: &AiStageConfig,
) -> Result<T> {
    let raw = runner
        .run(req, cfg)
        .await
        .with_context(|| format!("LLM call failed ({} / {})", cfg.harness, cfg.model))?;

    let first_err = match parse_json_response::<T>(&raw) {
        Ok(parsed) => return Ok(parsed),
        Err(e) => e,
    };
    tracing::warn!(
        harness = %cfg.harness,
        model = %cfg.model,
        error = %first_err,
        "LLM returned invalid JSON; retrying once with the parse error"
    );

    let retry_req = build_retry_request(req, &raw, &first_err);
    let raw_retry = runner
        .run(&retry_req, cfg)
        .await
        .with_context(|| format!("LLM retry call failed ({} / {})", cfg.harness, cfg.model))?;

    parse_json_response::<T>(&raw_retry).map_err(|retry_err| {
        anyhow!(
            "LLM ({} / {}) returned invalid JSON twice. First error: {first_err}. \
             Retry error: {retry_err}. Retry output began with: {}",
            cfg.harness,
            cfg.model,
            truncate_chars(raw_retry.trim(), 300)
        )
    })
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    /// Scripted `LlmRunner` for tests: pops canned responses in order and records every request.
    pub struct MockRunner {
        responses: Mutex<VecDeque<Result<String>>>,
        pub requests: Mutex<Vec<LlmRequest>>,
    }

    impl MockRunner {
        pub fn new<I, S>(responses: I) -> Self
        where
            I: IntoIterator<Item = S>,
            S: Into<String>,
        {
            Self {
                responses: Mutex::new(responses.into_iter().map(|s| Ok(s.into())).collect()),
                requests: Mutex::new(Vec::new()),
            }
        }

        pub fn call_count(&self) -> usize {
            self.requests.lock().unwrap().len()
        }

        pub fn request(&self, idx: usize) -> LlmRequest {
            self.requests.lock().unwrap()[idx].clone()
        }
    }

    #[async_trait]
    impl LlmRunner for MockRunner {
        async fn run(&self, req: &LlmRequest, _cfg: &AiStageConfig) -> Result<String> {
            self.requests.lock().unwrap().push(req.clone());
            self.responses
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Err(anyhow!("MockRunner: no scripted response left")))
        }
    }

    pub fn test_stage_cfg() -> AiStageConfig {
        AiStageConfig {
            harness: "claude".into(),
            model: "claude-sonnet-5-5".into(),
            effort: "medium".into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::*;
    use super::*;
    use serde::Deserialize;

    #[derive(Debug, Deserialize, PartialEq)]
    struct Pair {
        a: u32,
        b: String,
    }

    fn req() -> LlmRequest {
        LlmRequest {
            system_prompt: "sys".into(),
            user_prompt: "Extract pairs from: foo".into(),
            json_schema: Some(r#"{"type":"object"}"#.into()),
            task_kind: TaskKind::Extract,
        }
    }

    #[test]
    fn extract_plain_json_passthrough() {
        assert_eq!(extract_json_payload("  {\"a\":1}\n"), "{\"a\":1}");
        assert_eq!(extract_json_payload("[1,2,3]"), "[1,2,3]");
    }

    #[test]
    fn extract_from_json_fence() {
        let raw = "```json\n{\"a\": 1, \"b\": \"x\"}\n```";
        assert_eq!(extract_json_payload(raw), "{\"a\": 1, \"b\": \"x\"}");
    }

    #[test]
    fn extract_from_bare_fence_with_prose() {
        let raw = "Sure! Here is the data:\n```\n[{\"a\": 2}]\n```\nLet me know if you need more.";
        assert_eq!(extract_json_payload(raw), "[{\"a\": 2}]");
    }

    #[test]
    fn extract_prefers_json_fence_over_non_json_fence() {
        let raw = "```text\nnot json\n```\nand\n```json\n{\"ok\": true}\n```";
        assert_eq!(extract_json_payload(raw), "{\"ok\": true}");
    }

    #[test]
    fn extract_from_surrounding_prose_without_fence() {
        let raw = "Result [as requested]: {\"a\": 3, \"b\": \"has } brace and [bracket\"} — done.";
        assert_eq!(
            extract_json_payload(raw),
            "{\"a\": 3, \"b\": \"has } brace and [bracket\"}"
        );
    }

    #[test]
    fn extract_handles_escaped_quotes_in_strings() {
        let raw = "prefix {\"b\": \"she said \\\"hi}\\\"\", \"a\": 1} suffix";
        let payload = extract_json_payload(raw);
        assert_eq!(payload, "{\"b\": \"she said \\\"hi}\\\"\", \"a\": 1}");
        let v: serde_json::Value = serde_json::from_str(payload).unwrap();
        assert_eq!(v["a"], 1);
    }

    #[test]
    fn extract_keeps_raw_json_containing_backticks() {
        let raw = "{\"note\": \"use ```code``` here\"}";
        assert_eq!(extract_json_payload(raw), raw);
    }

    #[test]
    fn extract_unterminated_fence() {
        let raw = "```json\n{\"a\": 4, \"b\": \"y\"}";
        assert_eq!(extract_json_payload(raw), "{\"a\": 4, \"b\": \"y\"}");
    }

    #[test]
    fn extract_returns_trimmed_body_when_no_json() {
        assert_eq!(extract_json_payload("  no json here  "), "no json here");
        assert_eq!(extract_json_payload(""), "");
    }

    #[test]
    fn stage_config_routes_by_task_kind() {
        let ai = AiSettings::default();
        assert_eq!(stage_config_for(&ai, TaskKind::Extract).effort, "medium");
        assert_eq!(stage_config_for(&ai, TaskKind::Brief).effort, "high");
    }

    #[test]
    fn truncate_chars_is_char_boundary_safe() {
        assert_eq!(truncate_chars("héllo wörld", 4), "héll…");
        assert_eq!(truncate_chars("short", 10), "short");
    }

    #[tokio::test]
    async fn run_json_succeeds_first_try_without_retry() {
        let runner = MockRunner::new(["```json\n{\"a\": 1, \"b\": \"ok\"}\n```"]);
        let out: Pair = run_json_with_retry(&runner, &req(), &test_stage_cfg())
            .await
            .unwrap();
        assert_eq!(
            out,
            Pair {
                a: 1,
                b: "ok".into()
            }
        );
        assert_eq!(runner.call_count(), 1);
    }

    #[tokio::test]
    async fn run_json_retries_once_with_parse_error_and_succeeds() {
        let runner = MockRunner::new([
            "Here you go: {\"a\": 1, \"b\": }",
            "{\"a\": 7, \"b\": \"fixed\"}",
        ]);
        let out: Pair = run_json_with_retry(&runner, &req(), &test_stage_cfg())
            .await
            .unwrap();
        assert_eq!(
            out,
            Pair {
                a: 7,
                b: "fixed".into()
            }
        );
        assert_eq!(runner.call_count(), 2);

        let retry = runner.request(1);
        assert_eq!(retry.system_prompt, "sys");
        assert_eq!(retry.task_kind, TaskKind::Extract);
        assert!(retry.user_prompt.starts_with("Extract pairs from: foo"));
        assert!(retry.user_prompt.contains("could not be parsed as JSON"));
        assert!(retry.user_prompt.contains("Parse error:"));
        assert!(retry
            .user_prompt
            .contains("Here you go: {\"a\": 1, \"b\": }"));
        assert!(retry.user_prompt.contains(r#"{"type":"object"}"#));
    }

    #[tokio::test]
    async fn run_json_retry_catches_type_mismatch() {
        // Valid JSON but wrong shape also triggers the retry.
        let runner = MockRunner::new(["{\"a\": \"nope\"}", "{\"a\": 2, \"b\": \"x\"}"]);
        let out: Pair = run_json_with_retry(&runner, &req(), &test_stage_cfg())
            .await
            .unwrap();
        assert_eq!(out.a, 2);
        assert!(runner.request(1).user_prompt.contains("invalid type"));
    }

    #[tokio::test]
    async fn run_json_fails_after_second_invalid_response() {
        let runner = MockRunner::new(["garbage", "still garbage"]);
        let err = run_json_with_retry::<Pair>(&runner, &req(), &test_stage_cfg())
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(runner.call_count(), 2);
        assert!(err.contains("invalid JSON twice"), "{err}");
        assert!(err.contains("still garbage"), "{err}");
    }

    #[tokio::test]
    async fn run_json_propagates_runner_errors() {
        let runner = MockRunner::new(Vec::<String>::new());
        let err = run_json_with_retry::<Pair>(&runner, &req(), &test_stage_cfg())
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("no scripted response"));
    }
}
