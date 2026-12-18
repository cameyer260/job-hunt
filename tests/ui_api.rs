//! Round-trips through the UI's HTTP API, backed entirely by a `TempDir`.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use chrono::{Duration, Local, Utc};
use http_body_util::BodyExt;
use job_hunt::ai::{LlmRequest, LlmRunner, TaskKind};
use job_hunt::config::{AiOverrides, AiStageConfig, Config, HttpConfig};
use job_hunt::health;
use job_hunt::http::HttpClient;
use job_hunt::models::{Application, OutreachLead, Posting, RunReport, SourceResult};
use job_hunt::storage;
use job_hunt::storage::merge::{compute_posting_deltas, merge_postings};
use job_hunt::web::{build_router, AppState};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use tower::ServiceExt;

const EXPORT: &str = include_str!("fixtures/simplify_tracked_jobs.csv");

const BRIEF: &str = "# Initech Labs — Outreach Brief\n\n## Company Snapshot\nBuilds \"TPS\" tooling, in Rust.\n\n## Cold Email\n**Subject:** Hello\n\nBody — with ✓ unicode.";

/// Returns a canned brief and records every prompt it was given.
#[derive(Default)]
struct MockRunner {
    calls: Mutex<Vec<LlmRequest>>,
}

#[async_trait::async_trait]
impl LlmRunner for MockRunner {
    async fn run(&self, req: &LlmRequest, _cfg: &AiStageConfig) -> anyhow::Result<String> {
        self.calls.lock().unwrap().push(req.clone());
        Ok(BRIEF.to_string())
    }
}

struct TestApp {
    _tmp: TempDir,
    data: PathBuf,
    downloads: PathBuf,
    state_dir: PathBuf,
    runner: Arc<MockRunner>,
    router: Router,
}

fn app() -> TestApp {
    let tmp = TempDir::new().unwrap();
    let data = tmp.path().join("data");
    let downloads = tmp.path().join("downloads");
    let state_dir = tmp.path().join("state");
    let cache = tmp.path().join("cache");
    fs::create_dir_all(&data).unwrap();
    fs::create_dir_all(&downloads).unwrap();

    let mut config = Config::default();
    config.paths.data_dir = data.display().to_string();
    config.paths.downloads_dir = downloads.display().to_string();
    config.paths.state_dir = Some(state_dir.display().to_string());
    config.paths.cache_dir = Some(cache.display().to_string());

    let runner = Arc::new(MockRunner::default());
    let router = build_router(Arc::new(AppState {
        config,
        http: HttpClient::new(HttpConfig::default(), cache).unwrap(),
        ai_overrides: AiOverrides::default(),
        runner: runner.clone(),
    }));
    TestApp {
        _tmp: tmp,
        data,
        downloads,
        state_dir,
        runner,
        router,
    }
}

impl TestApp {
    async fn send(&self, req: Request<Body>) -> (StatusCode, Vec<u8>) {
        let res = self.router.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let body = res.into_body().collect().await.unwrap().to_bytes();
        (status, body.to_vec())
    }

    async fn json(&self, req: Request<Body>) -> (StatusCode, Value) {
        let (status, body) = self.send(req).await;
        let value = serde_json::from_slice(&body)
            .unwrap_or_else(|e| panic!("non-JSON body ({e}): {}", String::from_utf8_lossy(&body)));
        (status, value)
    }

    async fn request_json(&self, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(uri);
        if body.is_some() {
            req = req.header("content-type", "application/json");
        }
        let body = body.map_or_else(Body::empty, |v| Body::from(v.to_string()));
        self.json(req.body(body).unwrap()).await
    }

    /// Request that must succeed.
    async fn ok(&self, method: &str, uri: &str, body: Option<Value>) -> Value {
        let (status, value) = self.request_json(method, uri, body).await;
        assert_eq!(status, StatusCode::OK, "{method} {uri}: {value}");
        value
    }

    async fn get(&self, uri: &str) -> Value {
        self.ok("GET", uri, None).await
    }

    async fn upload(&self, filename: &str, content: &str) -> Value {
        let boundary = "job-hunt-test-boundary";
        let body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: text/csv\r\n\r\n{content}\r\n--{boundary}--\r\n"
        );
        let req = Request::builder()
            .method("POST")
            .uri("/api/import-simplify")
            .header(
                "content-type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(Body::from(body))
            .unwrap();
        let (status, value) = self.json(req).await;
        assert_eq!(status, StatusCode::OK, "upload: {value}");
        value
    }
}

fn today() -> String {
    Local::now().date_naive().format("%Y-%m-%d").to_string()
}

#[tokio::test]
async fn root_serves_the_html_ui() {
    let app = app();
    let req = Request::builder().uri("/").body(Body::empty()).unwrap();
    let res = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let content_type = res.headers()["content-type"].to_str().unwrap().to_string();
    assert!(content_type.starts_with("text/html"), "{content_type}");
    let body = res.into_body().collect().await.unwrap().to_bytes();
    let html = String::from_utf8(body.to_vec()).unwrap();
    assert!(html.contains("<!DOCTYPE html>"));
    assert!(html.contains("/api/postings"));
    assert!(html.contains("data-hide"));
    assert!(html.contains("p-unhide"));
    assert!(html.contains("p-tracks"));
    assert!(html.contains("cloud_devops"));
}

#[tokio::test]
async fn posting_edits_and_applied_flip_round_trip_through_csv() {
    let app = app();
    let posting = Posting {
        id: "p1".into(),
        company: "Globex, Inc.".into(),
        title: "Software Engineer Intern".into(),
        locations: "Remote; San Francisco, CA".into(),
        sources: "simplify; applyguy".into(),
        url: "https://boards.greenhouse.io/globex/jobs/1".into(),
        ..Default::default()
    };
    let untouched = Posting {
        id: "p2".into(),
        company: "Initech".into(),
        title: "Backend Intern".into(),
        ..Default::default()
    };
    storage::write_postings(&app.data, &[posting, untouched.clone()]).unwrap();

    let list = app.get("/api/postings").await;
    assert_eq!(list.as_array().unwrap().len(), 2);
    assert_eq!(list[0]["company"], "Globex, Inc.");
    assert_eq!(list[0]["role_track"], "swe");

    let notes = "Referral, via \"Sam\"\nFollow up Friday,\n\"\"double\"\"";
    let updated = app
        .ok(
            "PATCH",
            "/api/postings/p1",
            Some(json!({ "notes": notes, "status": "applied" })),
        )
        .await;
    assert_eq!(updated["status"], "applied");
    assert_eq!(updated["notes"], notes);

    // Quoting on disk: embedded quotes are doubled and the field is wrapped.
    let raw = fs::read_to_string(app.data.join(storage::POSTINGS_FILE)).unwrap();
    assert!(raw.contains("\"Globex, Inc.\""), "{raw}");
    assert!(raw.contains("\"Referral, via \"\"Sam\"\"\nFollow up Friday,"), "{raw}");

    // Reload from disk.
    let saved = storage::read_postings(&app.data).unwrap();
    assert_eq!(saved[0].notes, notes);
    assert_eq!(saved[0].status, "applied");
    assert_eq!(saved[1], untouched);
    assert_eq!(app.get("/api/postings").await[0]["notes"], notes);

    // Re-sending `applied`, or toggling away and back, never appends a second application.
    for status in ["applied", "skipped", "applied"] {
        app.ok("PATCH", "/api/postings/p1", Some(json!({ "status": status })))
            .await;
    }
    let apps = storage::read_applications(&app.data).unwrap();
    assert_eq!(
        apps,
        [Application {
            company: "Globex, Inc.".into(),
            role: "Software Engineer Intern".into(),
            location: "Remote; San Francisco, CA".into(),
            date_applied: today(),
            current_status: "Applied".into(),
            last_update_date: today(),
            next_step_or_deadline: String::new(),
            sources: "simplify; applyguy".into(),
            job_url: "https://boards.greenhouse.io/globex/jobs/1".into(),
            notes: notes.into(),
        }]
    );
}

#[tokio::test]
async fn outreach_go_then_sent_fills_dates() {
    let app = app();
    storage::write_outreach(
        &app.data,
        &[OutreachLead {
            id: "l1".into(),
            company: "Initech".into(),
            ..Default::default()
        }],
    )
    .unwrap();
    assert_eq!(app.get("/api/outreach").await[0]["status"], "new");

    let go = app
        .ok("PATCH", "/api/outreach/l1", Some(json!({ "status": "go" })))
        .await;
    assert_eq!(go["status"], "go");
    assert_eq!(go["sent_date"], "");
    assert_eq!(go["follow_up_date"], "");

    let sent = app
        .ok(
            "PATCH",
            "/api/outreach/l1",
            Some(json!({ "status": "sent", "notes": "short, \"friendly\"" })),
        )
        .await;
    let follow_up = (Local::now().date_naive() + Duration::days(5))
        .format("%Y-%m-%d")
        .to_string();
    assert_eq!(sent["sent_date"], today());
    assert_eq!(sent["follow_up_date"], follow_up);

    let saved = &storage::read_outreach(&app.data).unwrap()[0];
    assert_eq!(saved.status, "sent");
    assert_eq!(saved.sent_date, today());
    assert_eq!(saved.follow_up_date, follow_up);
    assert_eq!(saved.notes, "short, \"friendly\"");
}

#[tokio::test]
async fn brief_generation_then_read_and_edit_preserve_markdown() {
    let app = app();
    fs::write(
        app.data.join(storage::PROFILE_FILE),
        "# Test Candidate\nSynthetic profile: Rust and TypeScript.\n",
    )
    .unwrap();
    // No website, so brief generation makes no network requests.
    storage::write_outreach(
        &app.data,
        &[OutreachLead {
            id: "l1".into(),
            company: "Initech Labs".into(),
            status: "go".into(),
            notes: "keep, \"this\"".into(),
            ..Default::default()
        }],
    )
    .unwrap();

    let res = app.ok("POST", "/api/outreach/l1/brief", None).await;
    assert_eq!(res["lead"]["status"], "drafted");
    assert_eq!(res["lead"]["brief_path"], "outreach/initech-labs.md");
    let generated = format!("---\nstatus: draft\n---\n\n{BRIEF}\n");
    assert_eq!(res["brief_content"], generated);

    {
        let calls = app.runner.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].task_kind, TaskKind::Brief);
        assert!(calls[0].user_prompt.contains("Synthetic profile"));
        assert!(calls[0].user_prompt.contains("Initech Labs"));
    }

    let path = app.data.join("outreach/initech-labs.md");
    assert_eq!(fs::read_to_string(&path).unwrap(), generated);
    let lead = &storage::read_outreach(&app.data).unwrap()[0];
    assert_eq!(lead.status, "drafted");
    assert_eq!(lead.brief_path, "outreach/initech-labs.md");
    assert_eq!(lead.notes, "keep, \"this\"");

    let read = app.get("/api/briefs/initech-labs").await;
    assert_eq!(read["content"], generated);

    // CRLF, tabs, trailing spaces and no final newline must all survive.
    let edited = "# Edited\r\n\n\t- \"quotes\", commas  \n```rust\nfn main() {}\n```\nno final newline ✓";
    let saved = app
        .ok(
            "PUT",
            "/api/briefs/initech-labs",
            Some(json!({ "content": edited })),
        )
        .await;
    assert_eq!(saved["saved"], true);
    assert_eq!(fs::read(&path).unwrap(), edited.as_bytes());
    assert_eq!(app.get("/api/briefs/initech-labs").await["content"], edited);

    // Asking again without `force` keeps the hand edit and does not call the model.
    let again = app.ok("POST", "/api/outreach/l1/brief", None).await;
    assert_eq!(again["brief_content"], edited);
    assert_eq!(app.runner.calls.lock().unwrap().len(), 1);

    let forced = app
        .ok("POST", "/api/outreach/l1/brief", Some(json!({ "force": true })))
        .await;
    assert_eq!(forced["brief_content"], generated);
    assert_eq!(app.runner.calls.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn manual_outreach_create_and_draft_sent_toggle_sync_brief_frontmatter() {
    let app = app();
    let (status, created) = app
        .request_json(
            "POST",
            "/api/outreach",
            Some(json!({
                "company": "SimplyConvert",
                "website": "https://simplyconvert.com",
                "city": "Edwardsville, IL",
                "email": "HR@simplyconvert.com",
                "create_brief": true,
                "brief_content": "# SimplyConvert — Outreach Brief\n\n## Cold Email\nHi team."
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["status"], "drafted");
    assert_eq!(created["source"], "manual");
    assert_eq!(created["location_rank"], 3);
    assert_eq!(created["brief_path"], "outreach/simplyconvert.md");

    let id = created["id"].as_str().unwrap();
    let path = app.data.join("outreach/simplyconvert.md");
    let content = fs::read_to_string(&path).unwrap();
    assert!(content.starts_with("---\nstatus: draft\n---\n\n# SimplyConvert"));

    // Duplicate company returns 409 Conflict.
    let (dup_status, _) = app
        .request_json(
            "POST",
            "/api/outreach",
            Some(json!({ "company": "SimplyConvert" })),
        )
        .await;
    assert_eq!(dup_status, StatusCode::CONFLICT);

    // Marking sent updates outreach.csv and syncs brief frontmatter to status: sent + sent_date.
    let sent = app
        .ok(
            "PATCH",
            &format!("/api/outreach/{id}"),
            Some(json!({ "status": "sent" })),
        )
        .await;
    assert_eq!(sent["status"], "sent");
    assert_eq!(sent["sent_date"], today());
    let sent_md = fs::read_to_string(&path).unwrap();
    assert!(
        sent_md.starts_with(&format!("---\nstatus: sent\nsent_date: {}\n---\n\n", today())),
        "{sent_md}"
    );

    // Toggling back to draft clears dates and flips frontmatter back to status: draft.
    let draft_again = app
        .ok(
            "PATCH",
            &format!("/api/outreach/{id}"),
            Some(json!({ "status": "drafted", "sent_date": "", "follow_up_date": "" })),
        )
        .await;
    assert_eq!(draft_again["status"], "drafted");
    assert_eq!(draft_again["sent_date"], "");
    let draft_md = fs::read_to_string(&path).unwrap();
    assert!(draft_md.starts_with("---\nstatus: draft\n---\n\n# SimplyConvert"), "{draft_md}");
}

fn assert_counts(summary: &Value, added: u64, duplicates: u64) {
    assert_eq!(summary["total_rows"], 7, "{summary}");
    assert_eq!(summary["added_applications"], added, "{summary}");
    assert_eq!(summary["skipped_duplicates"], duplicates, "{summary}");
}

#[tokio::test]
async fn import_via_json_content_is_idempotent() {
    let app = app();
    let body = json!({ "csv_content": EXPORT });
    let first = app
        .ok("POST", "/api/import-simplify", Some(body.clone()))
        .await;
    assert_counts(&first, 6, 0);
    let on_disk = fs::read(app.data.join(storage::APPLICATIONS_FILE)).unwrap();

    let second = app.ok("POST", "/api/import-simplify", Some(body)).await;
    assert_counts(&second, 0, 6);
    assert_eq!(
        fs::read(app.data.join(storage::APPLICATIONS_FILE)).unwrap(),
        on_disk
    );
}

#[tokio::test]
async fn import_auto_finds_the_newest_export_in_downloads() {
    let app = app();
    let header = EXPORT.lines().next().unwrap();
    let older = app.downloads.join("Simplify_Tracked_Jobs_2026-12-30.csv");
    fs::write(&older, format!("{header}\n")).unwrap();
    // Newest by modification time wins, even though its name sorts first.
    fs::File::options()
        .write(true)
        .open(&older)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3600))
        .unwrap();
    fs::write(
        app.downloads.join("Simplify_Tracked_Jobs_2026-12-09.csv"),
        EXPORT,
    )
    .unwrap();

    let first = app.ok("POST", "/api/import-simplify", None).await;
    assert_counts(&first, 6, 0);
    assert!(first["source_file"]
        .as_str()
        .unwrap()
        .ends_with("Simplify_Tracked_Jobs_2026-12-09.csv"));

    let second = app.ok("POST", "/api/import-simplify", Some(json!({}))).await;
    assert_counts(&second, 0, 6);
}

#[tokio::test]
async fn import_via_multipart_upload_is_idempotent_across_input_methods() {
    let app = app();
    let first = app.upload("export.csv", EXPORT).await;
    assert_counts(&first, 6, 0);
    assert_eq!(first["source_file"], "export.csv");

    assert_counts(&app.upload("export.csv", EXPORT).await, 0, 6);
    let via_json = app
        .ok(
            "POST",
            "/api/import-simplify",
            Some(json!({ "csv_content": EXPORT })),
        )
        .await;
    assert_counts(&via_json, 0, 6);

    let apps = storage::read_applications(&app.data).unwrap();
    assert_eq!(apps.len(), 6);
    assert_eq!(apps[1].notes, "Referral, said \"apply early\"");
}

#[tokio::test]
async fn application_edits_persist() {
    let app = app();
    app.ok(
        "POST",
        "/api/import-simplify",
        Some(json!({ "csv_content": EXPORT })),
    )
    .await;
    let before = storage::read_applications(&app.data).unwrap();

    let list = app.get("/api/applications").await;
    assert_eq!(list.as_array().unwrap().len(), 6);
    assert_eq!(list[1]["index"], 1);
    assert_eq!(list[1]["Company"], "Globex, Inc.");

    let notes = "Phone screen, \"went well\"\nsend thank-you";
    let updated = app
        .ok(
            "PATCH",
            "/api/applications/1",
            Some(json!({
                "current_status": "Interviewing",
                "last_update_date": "2026-12-10",
                "next_step_or_deadline": "Onsite, Friday",
                "notes": notes,
            })),
        )
        .await;
    assert_eq!(updated["Current Status"], "Interviewing");

    let after = storage::read_applications(&app.data).unwrap();
    let expected = Application {
        current_status: "Interviewing".into(),
        last_update_date: "2026-12-10".into(),
        next_step_or_deadline: "Onsite, Friday".into(),
        notes: notes.into(),
        ..before[1].clone()
    };
    assert_eq!(after[1], expected);
    for i in [0, 2, 3, 4, 5] {
        assert_eq!(after[i], before[i], "row {i} changed");
    }
    assert_eq!(app.get("/api/applications").await[1]["Notes"], notes);

    // A re-import must not revert the edit.
    app.ok(
        "POST",
        "/api/import-simplify",
        Some(json!({ "csv_content": EXPORT })),
    )
    .await;
    assert_eq!(storage::read_applications(&app.data).unwrap(), after);
}

#[tokio::test]
async fn health_surfaces_errors_and_drift_warnings_from_the_run_log() {
    let app = app();
    let empty = app.get("/api/health").await;
    assert_eq!(empty["latest_errors"], json!([]));
    assert_eq!(empty["latest_warnings"], json!([]));

    // Produce the drift warning the same way a scan does.
    let mut baselines = health::Baselines::default();
    baselines.counts.insert("applyguy".into(), 200);
    let mut sources = vec![
        SourceResult::ok("applyguy", Some(200), 0, 0, 5),
        SourceResult::failed("simplify", Some(503), 5, "HTTP 503 from listings.json"),
    ];
    let warnings = health::apply_drift_detection(&mut sources, &mut baselines);
    assert_eq!(warnings.len(), 1);

    let report = RunReport {
        run_id: "r1".into(),
        command: "scan".into(),
        started_at: Utc::now(),
        finished_at: Utc::now(),
        duration_ms: 10,
        sources,
        warnings,
        summary: "scan finished with problems".into(),
        deltas: None,
    };
    health::record_run_report(&app.state_dir, &report, 100).unwrap();

    let body = app.get("/api/health").await;
    assert_eq!(body["recent_runs"].as_array().unwrap().len(), 1);
    assert_eq!(
        body["latest_errors"],
        json!(["[scan] simplify: HTTP 503 from listings.json"])
    );
    let latest = body["latest_warnings"].as_array().unwrap();
    assert_eq!(latest.len(), 1, "run and source copies are de-duplicated");
    assert!(latest[0]
        .as_str()
        .unwrap()
        .starts_with("DRIFT WARNING [applyguy]"));
}

/// A `runs.jsonl` line written before runs carried `deltas`.
const OLD_RUN_LINE: &str = r#"{"run_id":"scan-20261201T100000Z","command":"scan","started_at":"2026-12-01T10:00:00Z","finished_at":"2026-12-01T10:00:05Z","duration_ms":5000,"sources":[{"source_name":"simplify","status":"ok","http_status":200,"fetched_count":900,"kept_count":300,"duration_ms":800,"warnings":[],"error":null}],"warnings":[],"summary":"postings.csv updated: 300 total"}"#;

#[tokio::test]
async fn health_serves_old_runs_and_mass_closure_deltas_side_by_side() {
    let app = app();
    let log = health::runs_log_path(&app.state_dir);
    fs::create_dir_all(log.parent().unwrap()).unwrap();
    fs::write(&log, format!("{OLD_RUN_LINE}\n")).unwrap();

    // Sixty saved rows vanish from feeds that all succeeded, as in a scan.
    let before: Vec<Posting> = (0..60)
        .map(|i| Posting {
            id: format!("p{i:02}"),
            company: format!("Co{i:02}"),
            title: "Software Engineer Intern".into(),
            sources: if i < 40 {
                "simplify"
            } else {
                "simplify; vanshb03"
            }
            .into(),
            ..Default::default()
        })
        .collect();
    let fresh = vec![Posting {
        id: "fresh".into(),
        company: "Initech".into(),
        title: "FDE Intern".into(),
        role_track: "fde".into(),
        sources: "simplify".into(),
        ..Default::default()
    }];
    let ok = HashSet::from(["simplify".to_string(), "vanshb03".to_string()]);
    let mut merged = merge_postings(before.clone(), fresh, &ok, &HashSet::new());
    merged.sort_by(|a, b| a.company.cmp(&b.company)); // scans sort before diffing
    let deltas = compute_posting_deltas(&before, &merged);
    assert_eq!((deltas.added_new, deltas.newly_closed), (1, 60));

    let anomaly = health::closure_anomaly_warning("scan", &deltas).unwrap();
    assert_eq!(
        anomaly,
        "ANOMALY WARNING: 60 postings moved to closed in this scan (top sources: simplify=60, vanshb03=20)"
    );
    let report = RunReport {
        run_id: "scan-new".into(),
        command: "scan".into(),
        started_at: Utc::now(),
        finished_at: Utc::now(),
        duration_ms: 10,
        sources: vec![
            SourceResult::ok("simplify", Some(200), 900, 1, 5),
            SourceResult::failed("applyguy", Some(503), 5, "HTTP 503 from README"),
        ],
        warnings: vec![anomaly.clone()],
        summary: format!("This scan: {}.", deltas.summary_line()),
        deltas: Some(deltas),
    };
    health::record_run_report(&app.state_dir, &report, 100).unwrap();

    let body = app.get("/api/health").await;
    let runs = body["recent_runs"].as_array().unwrap();
    assert_eq!(runs.len(), 2);
    assert!(runs[0].get("deltas").is_none(), "old run: {}", runs[0]);
    assert_eq!(runs[0]["summary"], "postings.csv updated: 300 total");

    let d = &runs[1]["deltas"];
    assert_eq!(d["added_new"], 1);
    assert_eq!(d["newly_closed"], 60);
    assert_eq!(d["reopened"], 0);
    assert_eq!(d["new_by_track"], json!({ "fde": 1 }));
    assert_eq!(
        d["closed_by_source"],
        json!({ "simplify": 60, "vanshb03": 20 })
    );
    assert_eq!(d["sample_closed"].as_array().unwrap().len(), 10);
    assert_eq!(
        d["sample_closed"][0],
        "Co00 — Software Engineer Intern (simplify)"
    );

    assert_eq!(body["latest_warnings"], json!([anomaly]));
    assert_eq!(
        body["latest_errors"],
        json!(["[scan] applyguy: HTTP 503 from README"])
    );
}

#[tokio::test]
async fn ui_renders_run_deltas_errors_and_warnings() {
    let app = app();
    let req = Request::builder().uri("/").body(Body::empty()).unwrap();
    let (status, body) = app.send(req).await;
    assert_eq!(status, StatusCode::OK);
    let html = String::from_utf8(body).unwrap();
    for needle in [
        // The runs panel reads every RunDeltas field it shows, and tolerates a missing one.
        "function renderRunDeltas(d)",
        "if (!d) return \"\";",
        "${renderRunDeltas(r.deltas)}",
        "d.added_new",
        "d.newly_closed",
        "d.reopened",
        "d.newly_applied",
        "d.new_by_track",
        "d.closed_by_source",
        "d?.sample_closed",
        "${renderSampleClosed(r.deltas)}",
        "Closed by source:",
        "Sample closed",
        // Errors and warnings are both listed per run, and anomalies stay pinned in the banner.
        "Errors (${errors.length})",
        "Warnings (${warnings.length})",
        "startsWith(\"ANOMALY WARNING\")",
        "const pinned = items.filter(isAnomaly)",
    ] {
        assert!(html.contains(needle), "ui.html is missing {needle:?}");
    }
}

#[tokio::test]
async fn prepare_rechecks_approval_and_preserves_drafts() {
    let app = app();
    fs::write(app.data.join(storage::PROFILE_FILE), "# Synthetic candidate").unwrap();
    let lead = OutreachLead {
        id: "l1".into(), company: "Paper Labs".into(), status: "skip".into(),
        ..Default::default()
    };
    storage::write_outreach(&app.data, &[lead]).unwrap();
    let options = Some(json!({"approved_only":true, "force":true}));
    let brief = "/api/outreach/l1/brief?force=true";
    for url in [brief, "/api/outreach/l1/enrich"] {
        assert_eq!(app.ok("POST", url, options.clone()).await["skipped"], true);
    }
    assert!(app.runner.calls.lock().unwrap().is_empty());
    app.ok("PATCH","/api/outreach/l1",Some(json!({"status":"go"}))).await;
    assert_eq!(app.ok("POST",brief,options.clone()).await["lead"]["status"],"drafted");
    app.ok("PATCH","/api/outreach/l1",Some(json!({"status":"go"}))).await;
    assert_eq!(app.ok("POST",brief,options).await["skipped"],true);
    assert_eq!(app.runner.calls.lock().unwrap().len(),1);
}
