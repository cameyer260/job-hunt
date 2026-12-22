//! On-demand AI drafting for open-ended job application questions via `[ai.autofill]`.

use crate::ai::{extract_json_payload, stage_config_for, LlmRequest, LlmRunner, TaskKind};
use crate::autofill::read_autofill_profile;
use crate::config::{AiOverrides, Config};
use crate::storage::read_profile;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Deserialize)]
pub struct DraftSingleRequest {
    pub question: String,
    #[serde(default)]
    pub company: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub job_description: String,
    #[serde(default)]
    pub max_length: Option<usize>,
    /// "draft" | "shorter" | "regenerate"
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub existing_draft: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DraftSingleResponse {
    pub answer: String,
    pub harness: String,
    pub model: String,
    pub effort: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct BatchQuestionItem {
    pub id: String,
    pub question: String,
    #[serde(default)]
    pub max_length: Option<usize>,
    #[serde(default)]
    pub existing_value: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DraftBatchRequest {
    pub questions: Vec<BatchQuestionItem>,
    #[serde(default)]
    pub company: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub job_description: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DraftBatchResponse {
    pub answers: BTreeMap<String, String>,
    pub harness: String,
    pub model: String,
    pub effort: String,
}

fn candidate_context(cfg: &Config) -> String {
    let data_dir = cfg.data_dir();
    let mut parts = Vec::new();
    if let Ok(md) = read_profile(&data_dir) {
        let trimmed = md.trim();
        if !trimmed.is_empty() {
            parts.push(format!("=== CANDIDATE PROFILE (profile.md) ===\n{trimmed}"));
        }
    }
    if let Ok(Some(af)) = read_autofill_profile(&data_dir) {
        let mut summary = Vec::new();
        if !af.personal.full_name.is_empty() {
            summary.push(format!("Name: {}", af.personal.full_name));
        }
        if !af.personal.city.is_empty() || !af.personal.state.is_empty() {
            summary.push(format!(
                "Location: {}, {}",
                af.personal.city, af.personal.state
            ));
        }
        if let Some(edu) = af.education.first() {
            summary.push(format!(
                "Education: {} in {} at {} (Grad {}/{}, GPA {})",
                edu.degree,
                edu.field_of_study,
                edu.school,
                edu.end_month.unwrap_or(12),
                edu.end_year.unwrap_or(2027),
                edu.gpa
            ));
        }
        if !af.defaults.target_season.is_empty() {
            summary.push(format!("Target Season: {}", af.defaults.target_season));
        }
        if !summary.is_empty() {
            parts.push(format!("=== QUICK FACTS ===\n{}", summary.join("\n")));
        }
    }
    if parts.is_empty() {
        "No candidate profile found yet; answer conservatively without fabricating experience."
            .to_string()
    } else {
        parts.join("\n\n")
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> &str {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => &s[..idx],
        None => s,
    }
}

fn clean_draft_text(raw: &str, max_length: Option<usize>) -> String {
    let mut text = raw.trim().to_string();
    // Strip accidental surrounding quotes or markdown code fences
    if text.starts_with("```") && text.ends_with("```") {
        let lines: Vec<&str> = text.lines().collect();
        if lines.len() >= 3 {
            text = lines[1..lines.len() - 1].join("\n").trim().to_string();
        }
    }
    if text.starts_with('"') && text.ends_with('"') && text.len() >= 2 {
        text = text[1..text.len() - 1].trim().to_string();
    }
    if let Some(limit) = max_length {
        if limit > 20 && text.chars().count() > limit {
            text = truncate_chars(&text, limit).trim_end().to_string();
        }
    }
    text
}

pub async fn draft_single(
    cfg: &Config,
    ai_overrides: &AiOverrides,
    runner: &dyn LlmRunner,
    req: &DraftSingleRequest,
) -> Result<DraftSingleResponse> {
    let stage = stage_config_for(&cfg.ai, TaskKind::Autofill).with_overrides(ai_overrides);
    let context = candidate_context(cfg);
    let jd_excerpt = truncate_chars(req.job_description.trim(), 3500);

    let mode_instruction = match req.mode.trim().to_ascii_lowercase().as_str() {
        "shorter" => format!(
            "Rewrite the existing draft to be noticeably shorter, tighter, and punchier (roughly half the length) while keeping concrete facts.\nExisting draft:\n{}",
            req.existing_draft.trim()
        ),
        "regenerate" => format!(
            "Write a fresh alternative answer with a different angle/opening than the previous draft.\nPrevious draft:\n{}",
            req.existing_draft.trim()
        ),
        _ => "Write a concise, grounded, human-sounding answer ready to paste directly into the form.".to_string(),
    };

    let length_note = match req.max_length {
        Some(n) if n > 0 => format!("Hard character limit: strictly under {n} characters."),
        _ => "Target 2–4 concise sentences unless the question asks for a short phrase/value.".to_string(),
    };

    let system_prompt = "\
You write direct, authentic, first-person job application answers for a software engineering internship candidate.
Rules:
- Ground EVERY technical detail, project, company, metric, and date strictly in the candidate profile provided. Never invent experience, skills, or metrics.
- Sound like a real, thoughtful builder—plain English, concrete specifics, zero corporate buzzwords ('thrilled', 'passionate', 'synergy', 'dynamic').
- Return ONLY the answer text ready to paste into the input box. No preamble, no markdown headings, no surrounding quotes.";

    let user_prompt = format!(
        "{context}\n\n\
=== TARGET APPLICATION ===\n\
Company: {}\n\
Role: {}\n\
Job Description Excerpt:\n{}\n\n\
=== APPLICATION QUESTION ===\n\
{}\n\n\
=== INSTRUCTIONS ===\n\
{mode_instruction}\n\
{length_note}",
        if req.company.trim().is_empty() {
            "(unknown)"
        } else {
            req.company.trim()
        },
        if req.role.trim().is_empty() {
            "(unknown)"
        } else {
            req.role.trim()
        },
        if jd_excerpt.is_empty() {
            "(not available)"
        } else {
            jd_excerpt
        },
        req.question.trim()
    );

    let llm_req = LlmRequest {
        system_prompt: system_prompt.to_string(),
        user_prompt,
        json_schema: None,
        task_kind: TaskKind::Autofill,
    };

    let raw = runner
        .run(&llm_req, &stage)
        .await
        .context("AI autofill draft failed")?;
    let answer = clean_draft_text(&raw, req.max_length);

    Ok(DraftSingleResponse {
        answer,
        harness: stage.harness,
        model: stage.model,
        effort: stage.effort,
    })
}

pub async fn draft_batch(
    cfg: &Config,
    ai_overrides: &AiOverrides,
    runner: &dyn LlmRunner,
    req: &DraftBatchRequest,
) -> Result<DraftBatchResponse> {
    let stage = stage_config_for(&cfg.ai, TaskKind::Autofill).with_overrides(ai_overrides);
    if req.questions.is_empty() {
        return Ok(DraftBatchResponse {
            answers: BTreeMap::new(),
            harness: stage.harness,
            model: stage.model,
            effort: stage.effort,
        });
    }

    let context = candidate_context(cfg);
    let jd_excerpt = truncate_chars(req.job_description.trim(), 3500);
    let questions_json = serde_json::to_string_pretty(
        &req.questions
            .iter()
            .map(|q| {
                serde_json::json!({
                    "id": q.id,
                    "question": q.question.trim(),
                    "max_length": q.max_length,
                })
            })
            .collect::<Vec<_>>(),
    )?;

    let system_prompt = "\
You write direct, authentic, first-person job application answers for a software engineering internship candidate.
Rules:
- Ground EVERY fact, project, company, metric, and date strictly in the candidate profile. Never invent anything.
- Write plain, specific, human English—no buzzwords ('thrilled', 'passionate', 'synergy').
- Respect each question's max_length strictly when provided; otherwise keep each answer concise (2–4 sentences, or a short phrase if the question expects one).
- Return ONLY valid JSON matching {\"answers\": {\"<id>\": \"<answer text>\", ...}} with every requested question id present.";

    let user_prompt = format!(
        "{context}\n\n\
=== TARGET APPLICATION ===\n\
Company: {}\n\
Role: {}\n\
Job Description Excerpt:\n{}\n\n\
=== QUESTIONS TO ANSWER ===\n\
{questions_json}\n\n\
Return ONLY a JSON object of shape {{\"answers\": {{\"<id>\": \"<answer>\"}}}}.",
        if req.company.trim().is_empty() {
            "(unknown)"
        } else {
            req.company.trim()
        },
        if req.role.trim().is_empty() {
            "(unknown)"
        } else {
            req.role.trim()
        },
        if jd_excerpt.is_empty() {
            "(not available)"
        } else {
            jd_excerpt
        },
    );

    let schema = r#"{"type":"object","properties":{"answers":{"type":"object","additionalProperties":{"type":"string"}}},"required":["answers"],"additionalProperties":false}"#;

    let llm_req = LlmRequest {
        system_prompt: system_prompt.to_string(),
        user_prompt,
        json_schema: Some(schema.to_string()),
        task_kind: TaskKind::Autofill,
    };

    let raw = runner
        .run(&llm_req, &stage)
        .await
        .context("AI batch autofill draft failed")?;
    let json_slice = extract_json_payload(&raw);

    #[derive(Deserialize)]
    struct BatchPayload {
        answers: BTreeMap<String, String>,
    }

    let parsed: BatchPayload = serde_json::from_str(json_slice).with_context(|| {
        format!(
            "Failed to parse batch draft JSON response: {}",
            truncate_chars(json_slice, 400)
        )
    })?;

    let limits: BTreeMap<&str, Option<usize>> = req
        .questions
        .iter()
        .map(|q| (q.id.as_str(), q.max_length))
        .collect();

    let mut cleaned = BTreeMap::new();
    for (id, ans) in parsed.answers {
        let limit = limits.get(id.as_str()).copied().flatten();
        cleaned.insert(id, clean_draft_text(&ans, limit));
    }

    Ok(DraftBatchResponse {
        answers: cleaned,
        harness: stage.harness,
        model: stage.model,
        effort: stage.effort,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;

    struct StubRunner(String);

    #[async_trait]
    impl LlmRunner for StubRunner {
        async fn run(
            &self,
            _req: &LlmRequest,
            _cfg: &crate::config::AiStageConfig,
        ) -> Result<String> {
            Ok(self.0.clone())
        }
    }

    #[tokio::test]
    async fn draft_single_cleans_and_respects_max_length() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = Config::default();
        cfg.paths.data_dir = dir.path().display().to_string();
        let runner = StubRunner("\"Built DemoApp and ExampleTech end-to-end with Rust and TS.\"".into());
        let res = draft_single(
            &cfg,
            &AiOverrides::default(),
            &runner,
            &DraftSingleRequest {
                question: "Why do you want to work here?".into(),
                company: "Acme".into(),
                role: "SWE Intern".into(),
                job_description: "".into(),
                max_length: Some(30),
                mode: "draft".into(),
                existing_draft: "".into(),
            },
        )
        .await
        .unwrap();
        assert!(res.answer.chars().count() <= 30);
        assert!(!res.answer.starts_with('"'));
    }

    #[tokio::test]
    async fn draft_batch_parses_structured_json() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = Config::default();
        cfg.paths.data_dir = dir.path().display().to_string();
        let runner = StubRunner(
            r#"```json
{"answers":{"q1":"Answer one","q2":"Answer two"}}
```"#
            .into(),
        );
        let res = draft_batch(
            &cfg,
            &AiOverrides::default(),
            &runner,
            &DraftBatchRequest {
                questions: vec![
                    BatchQuestionItem {
                        id: "q1".into(),
                        question: "Why us?".into(),
                        max_length: None,
                        existing_value: "".into(),
                    },
                    BatchQuestionItem {
                        id: "q2".into(),
                        question: "Favorite project?".into(),
                        max_length: None,
                        existing_value: "".into(),
                    },
                ],
                company: "Acme".into(),
                role: "SWE Intern".into(),
                job_description: "".into(),
            },
        )
        .await
        .unwrap();
        assert_eq!(res.answers.get("q1").map(String::as_str), Some("Answer one"));
        assert_eq!(res.answers.get("q2").map(String::as_str), Some("Answer two"));
    }
}
