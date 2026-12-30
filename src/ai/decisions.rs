//! Client for OpenRouter's Decisions API (`POST /api/v1/decisions`).
//!
//! One call sends a context string (`state`) and named questions. Each question is
//! either a `choice` between keyed options or a `noul` yes/no with a probability.
//! Every error is a [`DecisionError`] so a caller such as dedupe can fall back to
//! its deterministic path instead of failing a scan.

use crate::config::DecisionAiConfig;
use reqwest::header::{AUTHORIZATION, RETRY_AFTER};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

pub type Result<T, E = DecisionError> = std::result::Result<T, E>;

/// Longest server error message kept in a [`DecisionError`].
const MAX_ERROR_CHARS: usize = 300;

/// One named question in a request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum DecisionQuestion {
    /// Pick one key of `criteria`, each mapped to a description of that option.
    Choice {
        instructions: String,
        criteria: BTreeMap<String, String>,
    },
    /// Yes or no, answered as the probability that the true description holds.
    Noul {
        instructions: String,
        criteria: NoulCriteria,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NoulCriteria {
    pub true_description: String,
    pub false_description: String,
}

impl DecisionQuestion {
    pub fn choice<K, D>(
        instructions: impl Into<String>,
        options: impl IntoIterator<Item = (K, D)>,
    ) -> Self
    where
        K: Into<String>,
        D: Into<String>,
    {
        Self::Choice {
            instructions: instructions.into(),
            criteria: options
                .into_iter()
                .map(|(k, d)| (k.into(), d.into()))
                .collect(),
        }
    }

    pub fn noul(
        instructions: impl Into<String>,
        true_description: impl Into<String>,
        false_description: impl Into<String>,
    ) -> Self {
        Self::Noul {
            instructions: instructions.into(),
            criteria: NoulCriteria {
                true_description: true_description.into(),
                false_description: false_description.into(),
            },
        }
    }
}

/// The request body.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DecisionRequest<'a> {
    pub model: &'a str,
    pub state: &'a str,
    pub questions: &'a BTreeMap<String, DecisionQuestion>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecisionResponse {
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub answers: BTreeMap<String, DecisionAnswer>,
}

impl DecisionResponse {
    pub fn choice(&self, key: &str) -> Option<&ChoiceAnswer> {
        match self.answers.get(key)? {
            DecisionAnswer::Choice(answer) => Some(answer),
            _ => None,
        }
    }

    pub fn noul(&self, key: &str) -> Option<&NoulAnswer> {
        match self.answers.get(key)? {
            DecisionAnswer::Noul(answer) => Some(answer),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum DecisionAnswer {
    Choice(ChoiceAnswer),
    Noul(NoulAnswer),
    /// An answer type this client does not know yet.
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChoiceAnswer {
    /// The chosen key of the question's `criteria`.
    pub choice: String,
    #[serde(default)]
    pub probabilities: BTreeMap<String, f64>,
    #[serde(default)]
    pub confidence: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "RawNoulAnswer")]
pub struct NoulAnswer {
    /// Probability (0 to 1) that the true description holds.
    pub noul: f64,
    pub confidence: Option<f64>,
}

impl NoulAnswer {
    pub fn is_true(&self) -> bool {
        self.noul >= 0.5
    }
}

/// Wire form: the probability is `noul`, though a model may name it `probability`.
#[derive(Deserialize)]
struct RawNoulAnswer {
    noul: Option<f64>,
    probability: Option<f64>,
    #[serde(default)]
    confidence: Option<f64>,
}

impl TryFrom<RawNoulAnswer> for NoulAnswer {
    type Error = String;

    fn try_from(raw: RawNoulAnswer) -> Result<Self, String> {
        let noul = raw
            .noul
            .or(raw.probability)
            .ok_or("noul answer has no `noul` or `probability` field")?;
        Ok(Self {
            noul,
            confidence: raw.confidence,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum DecisionError {
    /// Disabled in `[ai.decision]` or the API key variable is unset. No request was sent.
    Unavailable(String),
    /// The request cannot be sent as given, e.g. it has no questions.
    InvalidRequest(String),
    /// HTTP 429 (rate limit) or 402 (out of credits). Fall back, retry later.
    RateLimited {
        status: u16,
        retry_after: Option<Duration>,
        message: String,
    },
    /// Any other unsuccessful HTTP status.
    Http { status: u16, message: String },
    /// Connection failure or timeout.
    Transport(String),
    /// The body does not answer the questions that were asked.
    InvalidResponse(String),
}

impl DecisionError {
    pub fn is_rate_limited(&self) -> bool {
        matches!(self, Self::RateLimited { .. })
    }
}

impl fmt::Display for DecisionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(why) => write!(f, "Decisions API unavailable: {why}"),
            Self::InvalidRequest(why) => write!(f, "Invalid Decisions API request: {why}"),
            Self::RateLimited {
                status,
                retry_after,
                message,
            } => {
                let what = if *status == 402 {
                    "out of OpenRouter credits"
                } else {
                    "rate limited"
                };
                write!(f, "Decisions API {what} (HTTP {status})")?;
                if let Some(wait) = retry_after {
                    write!(f, ", retry after {}s", wait.as_secs())?;
                }
                if !message.is_empty() {
                    write!(f, ": {message}")?;
                }
                Ok(())
            }
            Self::Http { status, message } => {
                write!(f, "Decisions API HTTP {status}")?;
                if !message.is_empty() {
                    write!(f, ": {message}")?;
                }
                Ok(())
            }
            Self::Transport(why) => write!(f, "Decisions API request failed: {why}"),
            Self::InvalidResponse(why) => write!(f, "Invalid Decisions API response: {why}"),
        }
    }
}

impl std::error::Error for DecisionError {}

#[derive(Clone)]
pub struct DecisionClient {
    http: Client,
    endpoint: String,
    model: String,
    api_key_env: String,
    api_key: Option<String>,
    enabled: bool,
}

impl fmt::Debug for DecisionClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DecisionClient")
            .field("endpoint", &self.endpoint)
            .field("model", &self.model)
            .field("api_key_env", &self.api_key_env)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("enabled", &self.enabled)
            .finish()
    }
}

impl DecisionClient {
    /// Build from `[ai.decision]`, reading the key from the environment variable it names.
    pub fn new(cfg: &DecisionAiConfig) -> Self {
        let http = Client::builder()
            .user_agent(concat!("job-hunt/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(90))
            .build()
            .unwrap_or_default();
        Self::with_client(cfg, http, cfg.api_key())
    }

    /// Build with an explicit HTTP client and key (tests, shared clients).
    pub fn with_client(cfg: &DecisionAiConfig, http: Client, api_key: Option<String>) -> Self {
        Self {
            http,
            endpoint: cfg.endpoint.trim().to_string(),
            model: cfg.model.trim().to_string(),
            api_key_env: cfg.api_key_env.trim().to_string(),
            api_key: api_key
                .map(|k| k.trim().to_string())
                .filter(|k| !k.is_empty()),
            enabled: cfg.enabled,
        }
    }

    /// True when enabled and an API key is set.
    pub fn is_available(&self) -> bool {
        self.enabled && self.api_key.is_some()
    }

    /// The default model, used when `decide` gets no override.
    pub fn model(&self) -> &str {
        &self.model
    }

    pub async fn decide(
        &self,
        model_override: Option<&str>,
        state: &str,
        questions: BTreeMap<String, DecisionQuestion>,
    ) -> Result<DecisionResponse> {
        if !self.enabled {
            return Err(DecisionError::Unavailable(
                "disabled in [ai.decision]".into(),
            ));
        }
        let Some(key) = self.api_key.as_deref() else {
            return Err(DecisionError::Unavailable(format!(
                "{} is not set",
                display_name(&self.api_key_env)
            )));
        };
        let model = model_override
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .unwrap_or(&self.model);
        validate_request(model, &questions)?;

        let body = DecisionRequest {
            model,
            state,
            questions: &questions,
        };
        let resp = self
            .http
            .post(&self.endpoint)
            .header(AUTHORIZATION, format!("Bearer {key}"))
            .json(&body)
            .send()
            .await
            .map_err(|e| DecisionError::Transport(transport_reason(e)))?;
        let status = resp.status().as_u16();
        let retry_after = resp
            .headers()
            .get(RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(Duration::from_secs);
        let text = resp
            .text()
            .await
            .map_err(|e| DecisionError::Transport(transport_reason(e)))?;

        if !(200..300).contains(&status) {
            return Err(status_error(status, retry_after, &error_message(&text)));
        }
        let value: Value = serde_json::from_str(&text).map_err(|e| {
            DecisionError::InvalidResponse(format!("body is not JSON ({e}): {}", snippet(&text)))
        })?;
        // OpenRouter can report an upstream failure inside a 200 body.
        if value.get("answers").is_none() {
            if let Some(err) = value.get("error") {
                let code = err
                    .get("code")
                    .and_then(Value::as_u64)
                    .and_then(|c| u16::try_from(c).ok())
                    .unwrap_or(status);
                let message = err
                    .get("message")
                    .and_then(Value::as_str)
                    .map(snippet)
                    .unwrap_or_default();
                return Err(match code {
                    429 | 402 => status_error(code, retry_after, &message),
                    _ => DecisionError::InvalidResponse(message),
                });
            }
        }
        let response: DecisionResponse = serde_json::from_value(value)
            .map_err(|e| DecisionError::InvalidResponse(e.to_string()))?;
        validate_answers(&questions, &response)?;
        Ok(response)
    }
}

fn display_name(env: &str) -> &str {
    if env.is_empty() {
        "the API key variable"
    } else {
        env
    }
}

fn validate_request(model: &str, questions: &BTreeMap<String, DecisionQuestion>) -> Result<()> {
    let invalid = |why: String| Err(DecisionError::InvalidRequest(why));
    if model.is_empty() {
        return invalid("no model".into());
    }
    if questions.is_empty() {
        return invalid("no questions".into());
    }
    for (key, question) in questions {
        if key.trim().is_empty() {
            return invalid("a question has an empty key".into());
        }
        if let DecisionQuestion::Choice { criteria, .. } = question {
            if criteria.is_empty() {
                return invalid(format!("choice `{key}` has no options"));
            }
        }
    }
    Ok(())
}

/// Every question needs an answer of its own type; a choice must be one of its options.
fn validate_answers(
    questions: &BTreeMap<String, DecisionQuestion>,
    response: &DecisionResponse,
) -> Result<()> {
    let invalid = |why: String| Err(DecisionError::InvalidResponse(why));
    for (key, question) in questions {
        match (question, response.answers.get(key)) {
            (_, None) => return invalid(format!("no answer for `{key}`")),
            (DecisionQuestion::Choice { criteria, .. }, Some(DecisionAnswer::Choice(a))) => {
                if !criteria.contains_key(&a.choice) {
                    return invalid(format!(
                        "`{key}` chose `{}`, which is not one of its options",
                        snippet(&a.choice)
                    ));
                }
            }
            (DecisionQuestion::Noul { .. }, Some(DecisionAnswer::Noul(a))) => {
                if !(0.0..=1.0).contains(&a.noul) {
                    return invalid(format!("`{key}` probability {} is outside 0..1", a.noul));
                }
            }
            (DecisionQuestion::Choice { .. }, Some(_)) => {
                return invalid(format!("`{key}` is a choice but the answer is not"))
            }
            (DecisionQuestion::Noul { .. }, Some(_)) => {
                return invalid(format!("`{key}` is a noul but the answer is not"))
            }
        }
    }
    Ok(())
}

fn status_error(status: u16, retry_after: Option<Duration>, message: &str) -> DecisionError {
    let message = message.to_string();
    match status {
        429 | 402 => DecisionError::RateLimited {
            status,
            retry_after,
            message,
        },
        _ => DecisionError::Http { status, message },
    }
}

/// OpenRouter's `{"error":{"message":..}}`, or the start of a non-JSON body.
fn error_message(body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| {
            let err = v.get("error")?;
            err.get("message")
                .and_then(Value::as_str)
                .or_else(|| err.as_str())
                .map(str::to_string)
        })
        .map(|m| snippet(&m))
        .unwrap_or_else(|| snippet(body))
}

/// reqwest's message without the URL, for short logs.
fn transport_reason(e: reqwest::Error) -> String {
    let what = if e.is_timeout() {
        "timed out"
    } else if e.is_connect() {
        "could not connect"
    } else {
        "transport error"
    };
    format!("{what}: {}", e.without_url())
}

fn snippet(text: &str) -> String {
    let text = text.trim();
    let mut out: String = text.chars().take(MAX_ERROR_CHARS).collect();
    if out.len() < text.len() {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        extract::State,
        http::{HeaderMap, StatusCode},
        response::{IntoResponse, Response},
        routing::post,
        Json, Router,
    };
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    /// Responses captured from the live API.
    const LIVE_CHOICE: &str = r#"{
        "model": "google/gemini-decision-2",
        "answers": {
            "track": {
                "type": "choice",
                "choice": "swe",
                "probabilities": {"swe": 0.96, "fde": 0.03, "other": 0.01},
                "confidence": 0.96
            }
        }
    }"#;
    const LIVE_NOUL: &str = r#"{
        "model": "google/gemini-decision-2",
        "answers": {
            "same_role": {"type": "noul", "noul": 0.88, "confidence": 0.88}
        }
    }"#;

    fn questions() -> BTreeMap<String, DecisionQuestion> {
        BTreeMap::from([
            (
                "track".to_string(),
                DecisionQuestion::choice(
                    "Which track fits this role?",
                    [
                        ("swe", "Software engineering"),
                        ("fde", "Forward deployed engineering"),
                        ("other", "Anything else"),
                    ],
                ),
            ),
            (
                "same_role".to_string(),
                DecisionQuestion::noul(
                    "Are both postings the same role?",
                    "Same company, role and season",
                    "Different roles",
                ),
            ),
        ])
    }

    #[test]
    fn serializes_the_documented_request() {
        let questions = questions();
        let body = DecisionRequest {
            model: "google/gemini-decision-2",
            state: "Acme: SWE Intern (Summer 2027)",
            questions: &questions,
        };
        assert_eq!(
            serde_json::to_value(&body).unwrap(),
            json!({
                "model": "google/gemini-decision-2",
                "state": "Acme: SWE Intern (Summer 2027)",
                "questions": {
                    "track": {
                        "type": "choice",
                        "instructions": "Which track fits this role?",
                        "criteria": {
                            "swe": "Software engineering",
                            "fde": "Forward deployed engineering",
                            "other": "Anything else"
                        }
                    },
                    "same_role": {
                        "type": "noul",
                        "instructions": "Are both postings the same role?",
                        "criteria": {
                            "trueDescription": "Same company, role and season",
                            "falseDescription": "Different roles"
                        }
                    }
                }
            })
        );
    }

    #[test]
    fn parses_live_choice_and_noul_payloads() {
        let choice: DecisionResponse = serde_json::from_str(LIVE_CHOICE).unwrap();
        assert_eq!(choice.model, "google/gemini-decision-2");
        let track = choice.choice("track").unwrap();
        assert_eq!(track.choice, "swe");
        assert_eq!(track.probabilities["fde"], 0.03);
        assert_eq!(track.confidence, Some(0.96));
        assert!(choice.noul("track").is_none());

        let noul: DecisionResponse = serde_json::from_str(LIVE_NOUL).unwrap();
        let same = noul.noul("same_role").unwrap();
        assert_eq!(same.noul, 0.88);
        assert_eq!(same.confidence, Some(0.88));
        assert!(same.is_true());
        assert!(noul.choice("same_role").is_none());
    }

    #[test]
    fn noul_falls_back_to_probability_and_tolerates_new_types() {
        let resp: DecisionResponse = serde_json::from_value(json!({
            "answers": {
                "a": {"type": "noul", "probability": 0.2},
                "b": {"type": "noul", "noul": 0.7, "probability": 0.1},
                "c": {"type": "ranking", "order": ["x", "y"]}
            }
        }))
        .unwrap();
        assert_eq!(resp.noul("a").unwrap().noul, 0.2);
        assert!(!resp.noul("a").unwrap().is_true());
        assert_eq!(resp.noul("a").unwrap().confidence, None);
        assert_eq!(resp.noul("b").unwrap().noul, 0.7, "`noul` wins");
        assert_eq!(resp.answers["c"], DecisionAnswer::Unknown);

        let missing = serde_json::from_value::<DecisionResponse>(json!({
            "answers": {"a": {"type": "noul", "confidence": 0.9}}
        }));
        assert!(missing.unwrap_err().to_string().contains("no `noul`"));
    }

    fn config(endpoint: &str, enabled: bool) -> DecisionAiConfig {
        DecisionAiConfig {
            endpoint: endpoint.to_string(),
            enabled,
            ..Default::default()
        }
    }

    #[test]
    fn availability_needs_enabled_and_a_key() {
        let cfg = config("http://127.0.0.1:9/decisions", true);
        let client = |cfg: &DecisionAiConfig, key: Option<&str>| {
            DecisionClient::with_client(cfg, Client::new(), key.map(str::to_string))
        };
        assert!(client(&cfg, Some("sk-test")).is_available());
        assert!(!client(&cfg, None).is_available());
        assert!(!client(&cfg, Some("  ")).is_available());
        assert!(!client(&config("x", false), Some("sk-test")).is_available());
        let debug = format!("{:?}", client(&cfg, Some("sk-secret-value")));
        assert!(!debug.contains("sk-secret-value") && debug.contains("redacted"));
    }

    #[tokio::test]
    async fn unavailable_or_invalid_requests_send_nothing() {
        // Port 9 is never contacted: each case fails before the request.
        let cfg = config("http://127.0.0.1:9/decisions", true);
        let no_key = DecisionClient::with_client(&cfg, Client::new(), None);
        let err = no_key.decide(None, "s", questions()).await.unwrap_err();
        assert!(matches!(err, DecisionError::Unavailable(_)));
        assert!(err.to_string().contains("OPENROUTER_API_KEY is not set"));

        let off = DecisionClient::with_client(&config("x", false), Client::new(), Some("k".into()));
        let err = off.decide(None, "s", questions()).await.unwrap_err();
        assert!(err.to_string().contains("disabled"));

        let client = DecisionClient::with_client(&cfg, Client::new(), Some("k".into()));
        let err = client.decide(None, "s", BTreeMap::new()).await.unwrap_err();
        assert_eq!(err, DecisionError::InvalidRequest("no questions".into()));
        let empty_choice = BTreeMap::from([(
            "q".to_string(),
            DecisionQuestion::choice("pick", Vec::<(String, String)>::new()),
        )]);
        let err = client.decide(None, "s", empty_choice).await.unwrap_err();
        assert!(matches!(err, DecisionError::InvalidRequest(_)));
    }

    /// The Authorization header and JSON body of one request.
    type Seen = (Option<String>, Value);

    #[derive(Clone, Default)]
    struct Mock {
        seen: Arc<Mutex<Vec<Seen>>>,
    }

    async fn reply(
        State(mock): State<Mock>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> Response {
        let auth = headers
            .get(AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let scenario = body["state"].as_str().unwrap_or_default().to_string();
        mock.seen.lock().unwrap().push((auth, body));
        let json = |text: &str| {
            (
                [(axum::http::header::CONTENT_TYPE, "application/json")],
                text.to_string(),
            )
        };
        match scenario.as_str() {
            "choice" => json(LIVE_CHOICE).into_response(),
            "noul" => json(LIVE_NOUL).into_response(),
            "both" => json(
                r#"{"model":"m","answers":{
                    "track":{"type":"choice","choice":"fde","probabilities":{},"confidence":0.7},
                    "same_role":{"type":"noul","probability":0.1,"confidence":0.9}}}"#,
            )
            .into_response(),
            "429" => (
                StatusCode::TOO_MANY_REQUESTS,
                [(axum::http::header::RETRY_AFTER, "7")],
                r#"{"error":{"code":429,"message":"Rate limit exceeded: free-models-per-min"}}"#,
            )
                .into_response(),
            "402" => (
                StatusCode::PAYMENT_REQUIRED,
                r#"{"error":{"code":402,"message":"Insufficient credits"}}"#,
            )
                .into_response(),
            "500" => (StatusCode::INTERNAL_SERVER_ERROR, "upstream exploded").into_response(),
            "error-in-200" => {
                json(r#"{"error":{"code":429,"message":"Provider busy"}}"#).into_response()
            }
            "not-json" => "<html>oops</html>".into_response(),
            "bad-choice" => {
                json(r#"{"answers":{"track":{"type":"choice","choice":"pm","probabilities":{}}}}"#)
                    .into_response()
            }
            "wrong-type" => {
                json(r#"{"answers":{"track":{"type":"noul","noul":0.5}}}"#).into_response()
            }
            "out-of-range" => {
                json(r#"{"answers":{"same_role":{"type":"noul","noul":1.5}}}"#).into_response()
            }
            _ => json(r#"{"model":"m","answers":{}}"#).into_response(),
        }
    }

    async fn serve() -> (String, Mock, tokio::task::JoinHandle<()>) {
        let mock = Mock::default();
        let app = Router::new()
            .route("/api/v1/decisions", post(reply))
            .with_state(mock.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/api/v1/decisions", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (url, mock, server)
    }

    fn only(key: &str) -> BTreeMap<String, DecisionQuestion> {
        questions().into_iter().filter(|(k, _)| k == key).collect()
    }

    #[tokio::test]
    async fn decides_against_a_mock_server() {
        let (url, mock, server) = serve().await;
        let client =
            DecisionClient::with_client(&config(&url, true), Client::new(), Some("sk-test".into()));

        let resp = client.decide(None, "choice", only("track")).await.unwrap();
        assert_eq!(resp.choice("track").unwrap().choice, "swe");
        let resp = client
            .decide(None, "noul", only("same_role"))
            .await
            .unwrap();
        assert_eq!(resp.noul("same_role").unwrap().noul, 0.88);
        let resp = client
            .decide(Some("openai/other-model"), "both", questions())
            .await
            .unwrap();
        assert_eq!(resp.choice("track").unwrap().choice, "fde");
        assert!(!resp.noul("same_role").unwrap().is_true());
        // A blank override keeps the configured model.
        client
            .decide(Some("  "), "choice", only("track"))
            .await
            .unwrap();

        let seen = mock.seen.lock().unwrap().clone();
        assert!(seen
            .iter()
            .all(|(auth, _)| auth.as_deref() == Some("Bearer sk-test")));
        let models: Vec<_> = seen
            .iter()
            .map(|(_, b)| b["model"].as_str().unwrap())
            .collect();
        assert_eq!(
            models,
            [
                "google/gemini-decision-2",
                "google/gemini-decision-2",
                "openai/other-model",
                "google/gemini-decision-2"
            ]
        );
        assert_eq!(seen[2].1["questions"]["same_role"]["type"], "noul");
        assert_eq!(
            seen[2].1["questions"]["same_role"]["criteria"]["trueDescription"],
            "Same company, role and season"
        );
        server.abort();
    }

    #[tokio::test]
    async fn maps_rate_limits_and_bad_responses_to_fallback_errors() {
        let (url, _mock, server) = serve().await;
        let client =
            DecisionClient::with_client(&config(&url, true), Client::new(), Some("sk-test".into()));
        let fail = |state: &'static str, q: BTreeMap<String, DecisionQuestion>| {
            let client = client.clone();
            async move { client.decide(None, state, q).await.unwrap_err() }
        };

        let err = fail("429", questions()).await;
        assert_eq!(
            err,
            DecisionError::RateLimited {
                status: 429,
                retry_after: Some(Duration::from_secs(7)),
                message: "Rate limit exceeded: free-models-per-min".into(),
            }
        );
        assert!(err.is_rate_limited());
        assert!(err
            .to_string()
            .contains("rate limited (HTTP 429), retry after 7s"));

        let err = fail("402", questions()).await;
        assert!(matches!(
            err,
            DecisionError::RateLimited { status: 402, .. }
        ));
        assert!(err.to_string().contains("out of OpenRouter credits"));

        let err = fail("error-in-200", questions()).await;
        assert!(
            matches!(err, DecisionError::RateLimited { status: 429, .. }),
            "{err:?}"
        );

        let err = fail("500", questions()).await;
        assert_eq!(
            err,
            DecisionError::Http {
                status: 500,
                message: "upstream exploded".into()
            }
        );
        assert!(!err.is_rate_limited());

        for (state, q, needle) in [
            ("not-json", questions(), "not JSON"),
            ("bad-choice", only("track"), "not one of its options"),
            (
                "wrong-type",
                only("track"),
                "is a choice but the answer is not",
            ),
            ("out-of-range", only("same_role"), "outside 0..1"),
            ("empty", questions(), "no answer for"),
        ] {
            let err = fail(state, q).await;
            assert!(
                matches!(&err, DecisionError::InvalidResponse(m) if m.contains(needle)),
                "{state}: {err:?}"
            );
        }

        // Errors convert into anyhow for callers that only log and fall back.
        let as_anyhow: anyhow::Error = fail("402", questions()).await.into();
        assert!(as_anyhow
            .downcast_ref::<DecisionError>()
            .unwrap()
            .is_rate_limited());
        server.abort();

        // A closed port is a transport error, not a panic.
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let dead = format!("http://{}/api/v1/decisions", closed.local_addr().unwrap());
        drop(closed);
        let client =
            DecisionClient::with_client(&config(&dead, true), Client::new(), Some("k".into()));
        let err = client
            .decide(None, "choice", only("track"))
            .await
            .unwrap_err();
        assert!(matches!(err, DecisionError::Transport(_)), "{err:?}");
    }
}
