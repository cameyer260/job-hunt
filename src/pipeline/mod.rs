pub mod company_tags;
pub mod dedupe;
pub mod filter;
pub mod normalize;
pub mod rank;
pub mod simplify_import;

use crate::ai::decisions::DecisionError;
use futures::stream::{self, StreamExt};
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Decisions API calls in flight at once during a pipeline pass.
pub(crate) const DECISION_CONCURRENCY: usize = 4;

/// Transport failures (timeouts, refused connections) after which a pass stops calling the
/// Decisions API, since the network or the endpoint is down.
const MAX_TRANSPORT_FAILURES: usize = 3;

/// What happened to each item of a [`run_decision_batch`] pass.
pub(crate) struct DecisionBatch<I, T> {
    /// Items that got an answer (possibly with a later, non-fatal error).
    pub done: Vec<(I, T)>,
    /// Items whose call failed for a reason that did not stop the pass.
    pub failed: Vec<(I, DecisionError)>,
    /// Items never sent because the pass stopped first.
    pub skipped: Vec<I>,
    /// Why the pass stopped early: rate limit / no credits, unavailable client, or repeated
    /// transport failures.
    pub stopped: Option<DecisionError>,
}

impl<I, T> DecisionBatch<I, T> {
    /// One concise warning for the whole pass, or `None` when every item was answered.
    /// `what` names the items (`"company tag"`), `fallback` says what they got instead.
    pub fn warning(&self, label: &str, what: &str, fallback: &str) -> Option<String> {
        let unanswered = self.failed.len() + self.skipped.len();
        if unanswered == 0 && self.stopped.is_none() {
            return None;
        }
        let reason = match (&self.stopped, self.failed.first()) {
            (Some(stop), _) => stop.to_string(),
            (None, Some((_, err))) => err.to_string(),
            (None, None) => "stopped".to_string(),
        };
        Some(format!(
            "{label}: {unanswered} {what}(s) left undecided — {reason}; {fallback}"
        ))
    }
}

/// The confidence of a choice answer: its `confidence`, else the probability of the chosen
/// option. An answer with neither is taken at face value.
pub(crate) fn choice_confidence(answer: &crate::ai::decisions::ChoiceAnswer) -> f64 {
    answer
        .confidence
        .or_else(|| answer.probabilities.get(&answer.choice).copied())
        .unwrap_or(1.0)
}

/// True for errors after which no further Decisions API call in this pass can succeed.
fn stops_pass(err: &DecisionError) -> bool {
    matches!(
        err,
        DecisionError::RateLimited { .. } | DecisionError::Unavailable(_)
    )
}

/// Run `decide` for every item with at most [`DECISION_CONCURRENCY`] calls in flight.
///
/// `decide` returns the item back with an optional answer and an optional error, so a caller
/// that made two calls can keep the first answer when the second fails. A rate limit, an
/// unavailable client, or [`MAX_TRANSPORT_FAILURES`] transport failures stop the pass: items not
/// started yet come back in `skipped` and are never sent.
pub(crate) async fn run_decision_batch<I, T, F, Fut>(
    items: Vec<I>,
    decide: F,
) -> DecisionBatch<I, T>
where
    F: Fn(I) -> Fut,
    Fut: Future<Output = (I, Option<T>, Option<DecisionError>)>,
{
    let stop = AtomicBool::new(false);
    let transport_failures = AtomicUsize::new(0);
    let stop_reason: std::sync::Mutex<Option<DecisionError>> = std::sync::Mutex::new(None);
    let decide = &decide;
    let (stop, transport_failures, stop_reason_ref) = (&stop, &transport_failures, &stop_reason);

    enum Outcome<I, T> {
        Done(I, T),
        Failed(I, DecisionError),
        Skipped(I),
    }

    let outcomes: Vec<Outcome<I, T>> = stream::iter(items)
        .map(|item| async move {
            if stop.load(Ordering::SeqCst) {
                return Outcome::Skipped(item);
            }
            let (item, answer, err) = decide(item).await;
            if let Some(err) = &err {
                let transport_stop = matches!(err, DecisionError::Transport(_))
                    && transport_failures.fetch_add(1, Ordering::SeqCst) + 1
                        >= MAX_TRANSPORT_FAILURES;
                if stops_pass(err) || transport_stop {
                    stop.store(true, Ordering::SeqCst);
                    let mut reason = stop_reason_ref.lock().unwrap_or_else(|e| e.into_inner());
                    reason.get_or_insert_with(|| err.clone());
                }
            }
            match (answer, err) {
                (Some(answer), _) => Outcome::Done(item, answer),
                (None, Some(err)) => Outcome::Failed(item, err),
                (None, None) => {
                    Outcome::Failed(item, DecisionError::InvalidResponse("no answer".into()))
                }
            }
        })
        .buffer_unordered(DECISION_CONCURRENCY)
        .collect()
        .await;

    let mut batch = DecisionBatch {
        done: Vec::new(),
        failed: Vec::new(),
        skipped: Vec::new(),
        stopped: stop_reason.into_inner().unwrap_or_else(|e| e.into_inner()),
    };
    for outcome in outcomes {
        match outcome {
            Outcome::Done(item, answer) => batch.done.push((item, answer)),
            // A call that failed with the error that stopped the pass is reported once, via
            // `stopped`, alongside the items it kept from being sent.
            Outcome::Failed(item, err) if stops_pass(&err) => batch.skipped.push(item),
            Outcome::Failed(item, err) => batch.failed.push((item, err)),
            Outcome::Skipped(item) => batch.skipped.push(item),
        }
    }
    batch
}

/// A local stand-in for the Decisions API, so pipeline tests never call the real one.
#[cfg(test)]
pub(crate) mod test_support {
    use crate::ai::decisions::DecisionClient;
    use crate::config::DecisionAiConfig;
    use axum::{extract::State, http::StatusCode, routing::post, Json, Router};
    use serde_json::Value;
    use std::sync::{Arc, Mutex};

    type Handler = Arc<dyn Fn(&Value) -> (u16, Value) + Send + Sync>;

    #[derive(Clone)]
    struct Mock {
        handler: Handler,
        seen: Arc<Mutex<Vec<Value>>>,
    }

    /// A running mock server and a client pointed at it.
    pub struct MockDecisions {
        pub client: DecisionClient,
        seen: Arc<Mutex<Vec<Value>>>,
        server: tokio::task::JoinHandle<()>,
    }

    impl MockDecisions {
        /// Request bodies received so far.
        pub fn requests(&self) -> Vec<Value> {
            self.seen.lock().unwrap().clone()
        }
    }

    impl Drop for MockDecisions {
        fn drop(&mut self) {
            self.server.abort();
        }
    }

    async fn reply(State(mock): State<Mock>, Json(body): Json<Value>) -> (StatusCode, Json<Value>) {
        mock.seen.lock().unwrap().push(body.clone());
        let (status, value) = (mock.handler)(&body);
        (StatusCode::from_u16(status).unwrap(), Json(value))
    }

    /// Serve `handler(request body) -> (status, response body)` on a local port.
    pub async fn serve(
        handler: impl Fn(&Value) -> (u16, Value) + Send + Sync + 'static,
    ) -> MockDecisions {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let mock = Mock {
            handler: Arc::new(handler),
            seen: seen.clone(),
        };
        let app = Router::new()
            .route("/api/v1/decisions", post(reply))
            .with_state(mock);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/api/v1/decisions", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let cfg = DecisionAiConfig {
            endpoint,
            ..Default::default()
        };
        let client =
            DecisionClient::with_client(&cfg, reqwest::Client::new(), Some("sk-test".into()));
        MockDecisions {
            client,
            seen,
            server,
        }
    }

    /// A client that is configured but has no API key: every call fails as unavailable.
    pub fn unavailable_client() -> DecisionClient {
        let cfg = DecisionAiConfig {
            endpoint: "http://127.0.0.1:9/api/v1/decisions".into(),
            ..Default::default()
        };
        DecisionClient::with_client(&cfg, reqwest::Client::new(), None)
    }

    /// A choice answer body for one or more questions: `[(question, choice, confidence)]`.
    pub fn choices(answers: &[(&str, &str, f64)]) -> Value {
        let mut map = serde_json::Map::new();
        for (question, choice, confidence) in answers {
            map.insert(
                question.to_string(),
                serde_json::json!({
                    "type": "choice",
                    "choice": choice,
                    "probabilities": { *choice: confidence },
                    "confidence": confidence,
                }),
            );
        }
        serde_json::json!({ "model": "google/gemini-decision-2", "answers": map })
    }

    /// A noul answer body: `[(question, probability that the true description holds)]`.
    pub fn nouls(answers: &[(&str, f64)]) -> Value {
        let mut map = serde_json::Map::new();
        for (question, probability) in answers {
            map.insert(
                question.to_string(),
                serde_json::json!({ "type": "noul", "noul": probability, "confidence": 0.9 }),
            );
        }
        serde_json::json!({ "model": "google/gemini-decision-2", "answers": map })
    }

    /// A 429 rate-limit body.
    pub fn rate_limited() -> (u16, Value) {
        (
            429,
            serde_json::json!({"error": {"code": 429, "message": "Rate limit exceeded"}}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn rate_limited() -> DecisionError {
        DecisionError::RateLimited {
            status: 429,
            retry_after: Some(Duration::from_secs(5)),
            message: String::new(),
        }
    }

    #[tokio::test]
    async fn batch_stops_on_rate_limit_and_skips_the_rest() {
        let calls = AtomicUsize::new(0);
        let items: Vec<u32> = (0..20).collect();
        let batch = run_decision_batch(items, |i| {
            let calls = &calls;
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                if i == 2 {
                    (i, None, Some(rate_limited()))
                } else {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    (i, Some(i * 10), None)
                }
            }
        })
        .await;
        assert!(batch.stopped.as_ref().is_some_and(|e| e.is_rate_limited()));
        // Item 2 plus whatever had not started yet.
        assert!(batch.skipped.contains(&2));
        assert!(calls.load(Ordering::SeqCst) <= 2 + DECISION_CONCURRENCY);
        assert_eq!(batch.done.len() + batch.skipped.len(), 20);
        assert!(batch.failed.is_empty());
        let warning = batch
            .warning("company tags", "company", "kept rule-based tags")
            .unwrap();
        assert!(warning.starts_with("company tags: "), "{warning}");
        assert!(warning.contains("rate limited (HTTP 429)"), "{warning}");
        assert!(warning.ends_with("kept rule-based tags"), "{warning}");
    }

    #[tokio::test]
    async fn batch_keeps_partial_answers_and_isolated_failures() {
        let batch = run_decision_batch(vec![1, 2, 3], |i| async move {
            match i {
                1 => (i, Some("a"), None),
                // An answer with a later non-fatal error still counts as done.
                2 => (
                    i,
                    Some("b"),
                    Some(DecisionError::Http {
                        status: 500,
                        message: String::new(),
                    }),
                ),
                _ => (i, None, Some(DecisionError::InvalidResponse("bad".into()))),
            }
        })
        .await;
        assert!(batch.stopped.is_none());
        let mut done: Vec<_> = batch.done.iter().map(|(i, _)| *i).collect();
        done.sort();
        assert_eq!(done, [1, 2]);
        assert_eq!(batch.failed.len(), 1);
        assert!(batch
            .warning("x", "item", "y")
            .unwrap()
            .contains("1 item(s)"));

        let ok = run_decision_batch(vec![1], |i| async move { (i, Some(()), None) }).await;
        assert!(ok.warning("x", "item", "y").is_none());
    }

    #[tokio::test]
    async fn repeated_transport_failures_stop_the_pass() {
        let batch = run_decision_batch((0..30).collect::<Vec<u32>>(), |i| async move {
            (
                i,
                None::<()>,
                Some(DecisionError::Transport("could not connect".into())),
            )
        })
        .await;
        assert!(matches!(batch.stopped, Some(DecisionError::Transport(_))));
        assert!(batch.skipped.len() >= 30 - MAX_TRANSPORT_FAILURES - DECISION_CONCURRENCY);
    }
}
