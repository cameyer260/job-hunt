//! JSON REST API for the local UI. Every handler reads and writes the files in `data_dir`
//! directly, so there is no in-memory state to drift from disk.

use crate::models::{Application, OutreachLead, Posting, RunReport, SourceStatus};
use crate::pipeline::{filter, normalize, rank, simplify_import};
use crate::web::AppState;
use crate::{brief, contacts, health, storage};
use axum::{
    body::Bytes,
    extract::{
        rejection::JsonRejection, DefaultBodyLimit, FromRequest, Multipart, Path, Request, State,
    },
    http::{header, HeaderMap, Method, StatusCode, Uri},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, patch, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::sync::Mutex;

const POSTING_STATUSES: &[&str] = &["new", "applied", "skipped", "closed"];
const OUTREACH_STATUSES: &[&str] = &[
    "new",
    "go",
    "skip",
    "drafted",
    "sent",
    "followed_up",
    "replied",
];
const MAX_UPLOAD_BYTES: usize = 20 * 1024 * 1024;
const FOLLOW_UP_DAYS: i64 = 5;

/// Serializes every read-modify-write of the data files across both async handlers in this
/// process and external `job-hunt` processes (such as Chrome Native Messaging `native-host`).
static WRITE_LOCK: Mutex<()> = Mutex::const_new(());

struct DataWriteGuard<'a> {
    _mem: tokio::sync::MutexGuard<'a, ()>,
    _flock: storage::DataDirLock,
}

async fn lock_data_writes(data_dir: &std::path::Path) -> Result<DataWriteGuard<'static>, ApiError> {
    let mem = WRITE_LOCK.lock().await;
    let flock = storage::DataDirLock::acquire(data_dir)?;
    Ok(DataWriteGuard {
        _mem: mem,
        _flock: flock,
    })
}

type AppStateRef = State<Arc<AppState>>;
type ApiResult<T> = Result<Json<T>, ApiError>;

#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, message)
    }

    fn conflict(message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, message)
    }

    fn internal(message: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, message)
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        Self::internal(format!("{e:#}"))
    }
}

impl From<JsonRejection> for ApiError {
    fn from(e: JsonRejection) -> Self {
        Self::new(e.status(), e.body_text())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "error": self.message }))).into_response()
    }
}

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(|| async { Html(include_str!("ui.html")) }))
        .route("/api/postings", get(list_postings))
        .route("/api/postings/:id", patch(patch_posting))
        .route("/api/outreach", get(list_outreach).post(create_outreach))
        .route("/api/outreach/:id", patch(patch_outreach))
        .route("/api/outreach/:id/enrich", post(enrich_outreach))
        .route("/api/outreach/:id/brief", post(brief_outreach))
        .route("/api/briefs/:slug", get(get_brief).put(put_brief))
        .route("/api/applications", get(list_applications))
        .route("/api/applications/:id", patch(patch_application))
        .route(
            "/api/import-simplify",
            post(import_simplify).layer(DefaultBodyLimit::max(MAX_UPLOAD_BYTES)),
        )
        .route("/api/health", get(get_health))
        .fallback(|uri: Uri| async move {
            ApiError::not_found(format!("No such route: {}", uri.path()))
        })
        .layer(middleware::from_fn(local_requests_only))
        .with_state(state)
}

/// Binding to localhost does not stop a web page in the user's browser from calling us.
/// Reject foreign `Host` headers (DNS rebinding) and cross-origin writes (CSRF).
async fn local_requests_only(req: Request, next: Next) -> Response {
    match check_local(req.method(), req.headers()) {
        Ok(()) => next.run(req).await,
        Err(e) => e.into_response(),
    }
}

fn check_local(method: &Method, headers: &HeaderMap) -> Result<(), ApiError> {
    let header_str = |name| headers.get(name).and_then(|v| v.to_str().ok());
    let forbidden = |msg| Err(ApiError::new(StatusCode::FORBIDDEN, msg));
    let host = header_str(header::HOST);

    if let Some(host) = host {
        let name = match host.strip_prefix('[') {
            Some(rest) => rest.split(']').next().unwrap_or(""),
            None => host.split(':').next().unwrap_or(""),
        };
        if !(name.eq_ignore_ascii_case("localhost") || name == "127.0.0.1" || name == "::1") {
            return forbidden("Only localhost requests are allowed");
        }
    }

    if method != Method::GET && method != Method::HEAD {
        if let Some(origin) = header_str(header::ORIGIN) {
            if origin.strip_prefix("http://") != host {
                return forbidden("Cross-origin request rejected");
            }
        }
    }
    Ok(())
}

fn today() -> chrono::NaiveDate {
    chrono::Local::now().date_naive()
}

fn validate_status(status: &str, allowed: &[&str]) -> Result<String, ApiError> {
    let s = status.trim().to_ascii_lowercase();
    if allowed.contains(&s.as_str()) {
        Ok(s)
    } else {
        Err(ApiError::bad_request(format!(
            "Invalid status `{status}` (expected one of: {})",
            allowed.join(", ")
        )))
    }
}

// ---------------------------------------------------------------- postings

fn is_unreviewed_status(status: &str) -> bool {
    matches!(status.trim().to_ascii_lowercase().as_str(), "" | "new")
}

async fn list_postings(State(state): AppStateRef) -> ApiResult<Vec<Posting>> {
    let mut postings = storage::read_postings(&state.config.data_dir())?;
    if state.config.filters.us_only {
        postings.retain(|p| !is_unreviewed_status(&p.status) || filter::passes_us_location(&p.locations));
    }
    for p in &mut postings {
        if p.role_track.trim().is_empty() {
            p.role_track = filter::infer_role_track(&p.title).as_str().to_string();
        }
    }
    Ok(Json(postings))
}

#[derive(Debug, Deserialize)]
struct PostingPatch {
    status: Option<String>,
    notes: Option<String>,
}

async fn patch_posting(
    State(state): AppStateRef,
    Path(id): Path<String>,
    body: Result<Json<PostingPatch>, JsonRejection>,
) -> ApiResult<Posting> {
    let Json(body) = body?;
    let status = body
        .status
        .as_deref()
        .map(|s| validate_status(s, POSTING_STATUSES))
        .transpose()?;

    let data_dir = state.config.data_dir();
    let _guard = lock_data_writes(&data_dir).await?;
    let mut postings = storage::read_postings(&data_dir)?;
    let posting = postings
        .iter_mut()
        .find(|p| p.id == id)
        .ok_or_else(|| ApiError::not_found(format!("No posting with id `{id}`")))?;

    if let Some(notes) = body.notes {
        posting.notes = notes;
    }
    let mut newly_applied = false;
    if let Some(status) = status {
        newly_applied = status == "applied" && !posting.status.eq_ignore_ascii_case("applied");
        posting.status = status;
    }
    let updated = posting.clone();

    // applications.csv goes first: if it fails, the posting stays un-applied and a retry
    // does the right thing. The duplicate check makes that retry safe.
    if newly_applied {
        log_application(&data_dir, &updated)?;
    }
    storage::write_postings(&data_dir, &postings)?;
    Ok(Json(updated))
}

/// Append `posting` to applications.csv unless it is already there.
fn log_application(data_dir: &std::path::Path, posting: &Posting) -> anyhow::Result<()> {
    let mut apps = storage::read_applications(data_dir)?;
    if apps.iter().any(|a| same_application(a, posting)) {
        return Ok(());
    }
    let today = today().format("%Y-%m-%d").to_string();
    apps.push(Application {
        company: posting.company.clone(),
        role: posting.title.clone(),
        location: posting.locations.clone(),
        date_applied: today.clone(),
        current_status: "Applied".to_string(),
        last_update_date: today,
        next_step_or_deadline: String::new(),
        sources: posting.sources.clone(),
        job_url: posting.url.clone(),
        notes: posting.notes.clone(),
    });
    storage::write_applications(data_dir, &apps)
}

fn same_application(app: &Application, posting: &Posting) -> bool {
    if let (Some(app_url), Some(post_url)) = (
        normalize::url_match_key(&app.job_url),
        normalize::url_match_key(&posting.url),
    ) {
        if app_url == post_url {
            return true;
        }
    }
    let app_co = normalize::company_match_key(&app.company);
    let post_co = normalize::company_match_key(&posting.company);
    !app_co.is_empty()
        && app_co == post_co
        && normalize::title_match_key(&app.company, &app.role)
            == normalize::title_match_key(&posting.company, &posting.title)
}

// ---------------------------------------------------------------- outreach

async fn list_outreach(State(state): AppStateRef) -> ApiResult<Vec<OutreachLead>> {
    let mut leads = storage::read_outreach(&state.config.data_dir())?;
    if state.config.filters.us_only {
        leads.retain(|l| !is_unreviewed_status(&l.status) || filter::passes_us_location(&l.city));
    }
    Ok(Json(leads))
}

#[derive(Debug, Deserialize)]
struct CreateOutreach {
    company: String,
    #[serde(default)]
    website: String,
    #[serde(default)]
    city: String,
    #[serde(default)]
    stage_or_batch: String,
    #[serde(default)]
    team_size: String,
    #[serde(default)]
    signal: String,
    #[serde(default)]
    contact_name: String,
    #[serde(default)]
    contact_title: String,
    #[serde(default)]
    email: String,
    #[serde(default)]
    linkedin: String,
    #[serde(default)]
    x: String,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    notes: String,
    #[serde(default)]
    brief_content: Option<String>,
    #[serde(default)]
    create_brief: bool,
}

async fn create_outreach(
    State(state): AppStateRef,
    body: Result<Json<CreateOutreach>, JsonRejection>,
) -> Result<(StatusCode, Json<OutreachLead>), ApiError> {
    let Json(body) = body?;
    let company = body.company.trim().to_string();
    if company.is_empty() {
        return Err(ApiError::bad_request("Company name is required"));
    }
    let status = match body.status.as_deref() {
        Some(s) if !s.trim().is_empty() => validate_status(s, OUTREACH_STATUSES)?,
        _ => "drafted".to_string(),
    };
    let website = body.website.trim().to_string();
    let city = body.city.trim().to_string();
    let email = body.email.trim().to_string();
    let id = normalize::compute_lead_id(&company, &website);
    let today_date = today();
    let today_str = today_date.format("%Y-%m-%d").to_string();
    let is_remote = city.to_ascii_lowercase().contains("remote");
    let location_rank = rank::location_rank(&city, is_remote);

    let (sent_date, follow_up_date) = if status == "sent" {
        let follow_up = (today_date + chrono::Duration::days(FOLLOW_UP_DAYS))
            .format("%Y-%m-%d")
            .to_string();
        (today_str.clone(), follow_up)
    } else {
        (String::new(), String::new())
    };

    let mut lead = OutreachLead {
        id,
        company: company.clone(),
        website,
        city,
        location_rank,
        stage_or_batch: body.stage_or_batch.trim().to_string(),
        team_size: body.team_size.trim().to_string(),
        signal: if body.signal.trim().is_empty() {
            "Direct outreach".to_string()
        } else {
            body.signal.trim().to_string()
        },
        signal_date: today_str,
        signal_score: 100.0,
        source: "manual".to_string(),
        yc_slug: String::new(),
        contact_name: body.contact_name.trim().to_string(),
        contact_title: body.contact_title.trim().to_string(),
        email_confidence: if email.is_empty() {
            String::new()
        } else {
            "manual".to_string()
        },
        email,
        linkedin: body.linkedin.trim().to_string(),
        x: body.x.trim().to_string(),
        brief_path: String::new(),
        status,
        sent_date,
        follow_up_date,
        notes: body.notes.trim().to_string(),
        ..Default::default()
    };

    let data_dir = state.config.data_dir();
    let _guard = lock_data_writes(&data_dir).await?;
    let mut leads = storage::read_outreach(&data_dir)?;
    if leads.iter().any(|l| l.id == lead.id) {
        return Err(ApiError::conflict(format!(
            "An outreach lead for `{company}` already exists"
        )));
    }

    let brief_text = body
        .brief_content
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if brief_text.is_some() || body.create_brief {
        let slug = brief::brief_slug(&lead);
        let raw_md = match brief_text {
            Some(text) => format!("{text}\n"),
            None => default_manual_brief(&lead),
        };
        let sent_opt = (!lead.sent_date.is_empty()).then_some(lead.sent_date.as_str());
        let stamped = brief::set_brief_frontmatter_status(&raw_md, &lead.status, sent_opt);
        storage::write_brief_atomic(&data_dir, &slug, &stamped)?;
        lead.brief_path = storage::brief_relative_path(&slug);
    }

    leads.push(lead.clone());
    rank::sort_outreach(&mut leads);
    storage::write_outreach(&data_dir, &leads)?;
    Ok((StatusCode::CREATED, Json(lead)))
}

fn default_manual_brief(lead: &OutreachLead) -> String {
    let mut s = format!("# {} — Outreach Brief\n\n## Contact\n", lead.company);
    if !lead.contact_name.is_empty() {
        s.push_str(&format!("- **Name:** {}", lead.contact_name));
        if !lead.contact_title.is_empty() {
            s.push_str(&format!(" ({})", lead.contact_title));
        }
        s.push('\n');
    }
    if !lead.email.is_empty() {
        s.push_str(&format!("- **Email:** {}\n", lead.email));
    }
    if !lead.linkedin.is_empty() {
        s.push_str(&format!("- **LinkedIn:** {}\n", lead.linkedin));
    }
    if !lead.notes.is_empty() {
        s.push_str(&format!("\n## Notes\n{}\n", lead.notes));
    }
    s.push_str("\n## Cold Email\n\n");
    s
}

#[derive(Debug, Deserialize)]
struct OutreachPatch {
    status: Option<String>,
    notes: Option<String>,
    sent_date: Option<String>,
    follow_up_date: Option<String>,
    contact_name: Option<String>,
    contact_title: Option<String>,
    email: Option<String>,
    linkedin: Option<String>,
    x: Option<String>,
}

fn lead_not_found(id: &str) -> ApiError {
    ApiError::not_found(format!("No outreach lead with id `{id}`"))
}

async fn patch_outreach(
    State(state): AppStateRef,
    Path(id): Path<String>,
    body: Result<Json<OutreachPatch>, JsonRejection>,
) -> ApiResult<OutreachLead> {
    let Json(body) = body?;
    let status = body
        .status
        .as_deref()
        .map(|s| validate_status(s, OUTREACH_STATUSES))
        .transpose()?;

    let data_dir = state.config.data_dir();
    let _guard = lock_data_writes(&data_dir).await?;
    let mut leads = storage::read_outreach(&data_dir)?;
    let lead = leads
        .iter_mut()
        .find(|l| l.id == id)
        .ok_or_else(|| lead_not_found(&id))?;

    let set = |field: &mut String, value: Option<String>| {
        if let Some(v) = value {
            *field = v;
        }
    };
    let sent_date_changed = body.sent_date.is_some();
    set(&mut lead.notes, body.notes);
    set(&mut lead.sent_date, body.sent_date);
    set(&mut lead.follow_up_date, body.follow_up_date);
    set(&mut lead.contact_name, body.contact_name);
    set(&mut lead.contact_title, body.contact_title);
    set(&mut lead.email, body.email);
    set(&mut lead.linkedin, body.linkedin);
    set(&mut lead.x, body.x);

    let sync_brief = status.is_some() || sent_date_changed;
    if let Some(status) = status {
        let newly_sent = status == "sent" && !lead.status.eq_ignore_ascii_case("sent");
        lead.status = status;
        if newly_sent && lead.sent_date.trim().is_empty() {
            let sent = today();
            lead.sent_date = sent.format("%Y-%m-%d").to_string();
            if lead.follow_up_date.trim().is_empty() {
                let follow_up = sent + chrono::Duration::days(FOLLOW_UP_DAYS);
                lead.follow_up_date = follow_up.format("%Y-%m-%d").to_string();
            }
        }
    }

    let updated = lead.clone();
    storage::write_outreach(&data_dir, &leads)?;
    if sync_brief {
        brief::sync_brief_status(&data_dir, &updated)?;
    }
    Ok(Json(updated))
}

fn find_lead(state: &AppState, id: &str) -> Result<OutreachLead, ApiError> {
    storage::read_outreach(&state.config.data_dir())?
        .into_iter()
        .find(|l| l.id == id)
        .ok_or_else(|| lead_not_found(id))
}

/// Persist the fields a slow action changed (`before` -> `after`) on top of the *current*
/// row, so edits the user made while it was running survive.
async fn persist_lead_changes(
    state: &AppState,
    before: &OutreachLead,
    after: &OutreachLead,
) -> Result<OutreachLead, ApiError> {
    let data_dir = state.config.data_dir();
    let _guard = lock_data_writes(&data_dir).await?;
    let mut leads = storage::read_outreach(&data_dir)?;
    let current = leads
        .iter_mut()
        .find(|l| l.id == before.id)
        .ok_or_else(|| lead_not_found(&before.id))?;

    let to_json = |l: &OutreachLead| {
        serde_json::to_value(l).map_err(|e| ApiError::internal(e.to_string()))
    };
    let (old, new) = (to_json(before)?, to_json(after)?);
    let mut merged = to_json(current)?;
    if let (Value::Object(merged), Value::Object(new)) = (&mut merged, new) {
        for (key, value) in new {
            if old.get(&key) != Some(&value) && merged.get(&key) == old.get(&key) {
                merged.insert(key, value);
            }
        }
    }
    *current = serde_json::from_value(merged).map_err(|e| ApiError::internal(e.to_string()))?;
    let updated = current.clone();
    storage::write_outreach(&data_dir, &leads)?;
    Ok(updated)
}

/// Run a slow enrich/brief action to completion on its own task: closing the browser tab
/// does not discard the result, and a panic becomes a JSON 500. `block_on` on a blocking
/// thread also means the action's future does not have to be `Send`.
async fn run_detached<T, F, Fut>(action: F) -> Result<T, ApiError>
where
    T: Send + 'static,
    F: FnOnce() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<T, ApiError>>,
{
    let runtime = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || runtime.block_on(action()))
        .await
        .map_err(|e| ApiError::internal(format!("Background task failed: {e}")))?
}

async fn enrich_outreach(State(state): AppStateRef, Path(id): Path<String>, body: Bytes) -> ApiResult<Value> {
    let options: LeadActionOptions = parse_optional_json(&body)?;
    let before = find_lead(&state, &id)?;
    if options.approved_only && !before.needs_enrichment() {
        return Ok(Json(json!({"lead": before, "skipped": true})));
    }
    run_detached(move || async move {
        let mut lead = before.clone();
        let extract_cfg = state.config.ai.extract.with_overrides(&state.ai_overrides);
        let result = contacts::enrich_lead(
            &state.http,
            &mut lead,
            &state.config,
            Some(state.runner.as_ref()),
            &extract_cfg,
        )
        .await;
        let lead = persist_lead_changes(&state, &before, &lead).await?;
        Ok(Json(json!({ "lead": lead, "enrich_result": result })))
    })
    .await
}

#[derive(Debug, Default, Deserialize)]
struct LeadActionOptions {
    #[serde(default)]
    approved_only: bool,
    #[serde(default)]
    force: bool,
}

async fn brief_outreach(
    State(state): AppStateRef,
    Path(id): Path<String>,
    uri: Uri,
    body: Bytes,
) -> ApiResult<Value> {
    let query_force = uri
        .query()
        .is_some_and(|q| q.split('&').any(|kv| kv == "force=true" || kv == "force=1"));
    let options: LeadActionOptions = parse_optional_json(&body)?;
    let force = !options.approved_only && (query_force || options.force);
    let before = find_lead(&state, &id)?;
    if options.approved_only && !before.needs_brief(&state.config.data_dir(), false) {
        return Ok(Json(json!({"lead": before, "skipped": true})));
    }
    run_detached(move || async move {
        let mut lead = before.clone();
        let data_dir = state.config.data_dir();
        let brief_cfg = state.config.ai.brief.with_overrides(&state.ai_overrides);
        let path = brief::generate_brief(
            &state.http,
            &mut lead,
            &data_dir,
            state.runner.as_ref(),
            &brief_cfg,
            force,
        )
        .await?;
        let content = std::fs::read_to_string(&path).map_err(|e| {
            ApiError::internal(format!("Failed to read brief {}: {e}", path.display()))
        })?;
        let lead = persist_lead_changes(&state, &before, &lead).await?;
        Ok(Json(json!({ "lead": lead, "brief_content": content })))
    })
    .await
}

fn parse_optional_json<T: Default + serde::de::DeserializeOwned>(
    body: &[u8],
) -> Result<T, ApiError> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(T::default());
    }
    serde_json::from_slice(body).map_err(|e| ApiError::bad_request(format!("Invalid JSON: {e}")))
}

// ---------------------------------------------------------------- briefs

async fn get_brief(State(state): AppStateRef, Path(slug): Path<String>) -> ApiResult<Value> {
    let slug = storage::sanitize_slug(&slug);
    let content = storage::read_brief(&state.config.data_dir(), &slug)?
        .ok_or_else(|| ApiError::not_found(format!("No brief found for `{slug}`")))?;
    Ok(Json(json!({ "slug": slug, "content": content })))
}

#[derive(Debug, Deserialize)]
struct BriefBody {
    content: String,
}

async fn put_brief(
    State(state): AppStateRef,
    Path(slug): Path<String>,
    body: Result<Json<BriefBody>, JsonRejection>,
) -> ApiResult<Value> {
    let Json(body) = body?;
    let slug = storage::sanitize_slug(&slug);
    let data_dir = state.config.data_dir();
    let _guard = lock_data_writes(&data_dir).await?;
    let path = storage::write_brief_atomic(&data_dir, &slug, &body.content)?;
    Ok(Json(
        json!({ "slug": slug, "path": path.display().to_string(), "saved": true }),
    ))
}

// ---------------------------------------------------------------- applications

#[derive(Debug, Serialize)]
struct IndexedApplication {
    index: usize,
    #[serde(flatten)]
    application: Application,
}

async fn list_applications(State(state): AppStateRef) -> ApiResult<Vec<IndexedApplication>> {
    let apps = storage::read_applications(&state.config.data_dir())?;
    Ok(Json(
        apps.into_iter()
            .enumerate()
            .map(|(index, application)| IndexedApplication { index, application })
            .collect(),
    ))
}

#[derive(Debug, Deserialize)]
struct ApplicationPatch {
    current_status: Option<String>,
    last_update_date: Option<String>,
    next_step_or_deadline: Option<String>,
    notes: Option<String>,
}

async fn patch_application(
    State(state): AppStateRef,
    Path(id): Path<String>,
    body: Result<Json<ApplicationPatch>, JsonRejection>,
) -> ApiResult<IndexedApplication> {
    let Json(body) = body?;
    let index: usize = id
        .parse()
        .map_err(|_| ApiError::bad_request(format!("`{id}` is not a row index")))?;

    let data_dir = state.config.data_dir();
    let _guard = lock_data_writes(&data_dir).await?;
    let mut apps = storage::read_applications(&data_dir)?;
    let app = apps
        .get_mut(index)
        .ok_or_else(|| ApiError::not_found(format!("No application at row {index}")))?;

    if let Some(v) = body.current_status {
        app.current_status = v;
    }
    if let Some(v) = body.last_update_date {
        app.last_update_date = v;
    }
    if let Some(v) = body.next_step_or_deadline {
        app.next_step_or_deadline = v;
    }
    if let Some(v) = body.notes {
        app.notes = v;
    }

    let application = app.clone();
    storage::write_applications(&data_dir, &apps)?;
    Ok(Json(IndexedApplication { index, application }))
}

// ---------------------------------------------------------------- Simplify import

#[derive(Debug, Default, Deserialize)]
struct ImportRequest {
    path: Option<String>,
    csv_content: Option<String>,
}

enum ImportInput {
    Bytes(Vec<u8>, String),
    File(std::path::PathBuf),
}

async fn import_simplify(
    State(state): AppStateRef,
    req: Request,
) -> ApiResult<simplify_import::ImportSummary> {
    let is_multipart = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.to_ascii_lowercase().starts_with("multipart/form-data"));

    let input = if is_multipart {
        read_upload(req).await?
    } else {
        let body = Bytes::from_request(req, &())
            .await
            .map_err(|e| ApiError::new(e.status(), e.body_text()))?;
        let request: ImportRequest = parse_optional_json(&body)?;
        let non_empty = |s: Option<String>| s.filter(|s| !s.trim().is_empty());
        if let Some(content) = non_empty(request.csv_content) {
            ImportInput::Bytes(content.into_bytes(), "pasted CSV".to_string())
        } else if let Some(path) = non_empty(request.path) {
            let path = crate::config::expand_tilde(path.trim());
            if !path.is_file() {
                return Err(ApiError::not_found(format!(
                    "File not found: {}",
                    path.display()
                )));
            }
            ImportInput::File(path)
        } else {
            let downloads = state.config.downloads_dir();
            let path = simplify_import::find_newest_simplify_csv(&downloads).ok_or_else(|| {
                ApiError::not_found(format!(
                    "No Simplify_Tracked_Jobs_*.csv found in {}",
                    downloads.display()
                ))
            })?;
            ImportInput::File(path)
        }
    };

    let _guard = WRITE_LOCK.lock().await;
    let data_dir = state.config.data_dir();
    let summary = match input {
        ImportInput::Bytes(bytes, label) => {
            simplify_import::import_simplify_bytes(&bytes, &label, &data_dir)
        }
        ImportInput::File(path) => simplify_import::import_simplify_csv(&path, &data_dir),
    }
    .map_err(|e| ApiError::bad_request(format!("Import failed: {e:#}")))?;
    Ok(Json(summary))
}

async fn read_upload(req: Request) -> Result<ImportInput, ApiError> {
    let mut multipart = Multipart::from_request(req, &())
        .await
        .map_err(|e| ApiError::new(e.status(), e.body_text()))?;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::new(e.status(), e.body_text()))?
    {
        if field.name() != Some("file") {
            continue;
        }
        let label = field.file_name().unwrap_or("uploaded CSV").to_string();
        let bytes = field
            .bytes()
            .await
            .map_err(|e| ApiError::new(e.status(), e.body_text()))?;
        if bytes.is_empty() {
            return Err(ApiError::bad_request("Uploaded file is empty"));
        }
        return Ok(ImportInput::Bytes(bytes.to_vec(), label));
    }
    Err(ApiError::bad_request("Missing multipart field `file`"))
}

// ---------------------------------------------------------------- health

#[derive(Debug, Serialize)]
struct HealthResponse {
    recent_runs: Vec<RunReport>,
    latest_warnings: Vec<String>,
    latest_errors: Vec<String>,
}

async fn get_health(State(state): AppStateRef) -> Json<HealthResponse> {
    let recent_runs = health::read_recent_runs(&state.config.state_dir(), 10);
    let mut latest_warnings: Vec<String> = Vec::new();
    let mut latest_errors: Vec<String> = Vec::new();
    let mut seen_commands = std::collections::HashSet::new();

    // "Latest" means the newest run of *each* command, so a clean `discover` that follows
    // a broken `scan` does not hide the scan's failures. Runs are ordered oldest first.
    for run in recent_runs.iter().rev() {
        if !matches!(run.command.as_str(), "scan" | "discover") || !seen_commands.insert(run.command.as_str()) {
            continue;
        }
        let source_warnings = run.sources.iter().flat_map(|s| s.warnings.iter());
        for w in run.warnings.iter().chain(source_warnings) {
            if !latest_warnings.contains(w) {
                latest_warnings.push(w.clone());
            }
        }
        for s in &run.sources {
            if s.status == SourceStatus::Failed || s.error.is_some() {
                let error = s.error.as_deref().unwrap_or("failed");
                latest_errors.push(format!("[{}] {}: {error}", run.command, s.source_name));
            }
        }
    }

    Json(HealthResponse {
        recent_runs,
        latest_warnings,
        latest_errors,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::{LlmRequest, LlmRunner};
    use crate::config::{AiOverrides, AiStageConfig, Config, HttpConfig};
    use crate::http::HttpClient;
    use crate::models::SourceResult;
    use axum::body::Body;
    use http_body_util::BodyExt;
    use tempfile::TempDir;
    use tower::ServiceExt;

    struct NoopRunner;

    #[async_trait::async_trait]
    impl LlmRunner for NoopRunner {
        async fn run(&self, _req: &LlmRequest, _cfg: &AiStageConfig) -> anyhow::Result<String> {
            anyhow::bail!("no AI in tests")
        }
    }

    /// App wired entirely to a temp directory; never touches the real data files.
    fn setup() -> (TempDir, Router) {
        setup_with_us_only(true)
    }

    fn setup_with_us_only(us_only: bool) -> (TempDir, Router) {
        let dir = TempDir::new().unwrap();
        let mut config = Config::default();
        let sub = |name: &str| dir.path().join(name).display().to_string();
        config.paths.data_dir = sub("data");
        config.paths.downloads_dir = sub("downloads");
        config.paths.state_dir = Some(sub("state"));
        config.paths.cache_dir = Some(sub("cache"));
        config.filters.us_only = us_only;
        let http = HttpClient::new(HttpConfig::default(), dir.path().join("cache")).unwrap();
        let state = Arc::new(AppState {
            config,
            http,
            ai_overrides: AiOverrides::default(),
            runner: Arc::new(NoopRunner),
        });
        (dir, crate::web::build_router(state))
    }

    async fn send(app: &Router, req: Request) -> (StatusCode, Vec<u8>) {
        let res = app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let body = res.into_body().collect().await.unwrap().to_bytes();
        (status, body.to_vec())
    }

    async fn call(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(uri);
        let body = match body {
            Some(v) => {
                req = req.header("content-type", "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        let (status, bytes) = send(app, req.body(body).unwrap()).await;
        let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, value)
    }

    fn sample_posting(id: &str, company: &str, title: &str) -> Posting {
        Posting {
            id: id.into(),
            company: company.into(),
            title: title.into(),
            locations: "Remote; San Francisco, CA".into(),
            sources: "simplify; applyguy".into(),
            url: format!("https://boards.greenhouse.io/acme/jobs/{id}"),
            ..Posting::default()
        }
    }

    #[tokio::test]
    async fn serves_ui_at_root() {
        let (_dir, app) = setup();
        let req = Request::builder().uri("/").body(Body::empty()).unwrap();
        let (status, body) = send(&app, req).await;
        assert_eq!(status, StatusCode::OK);
        assert!(String::from_utf8(body).unwrap().contains("<!DOCTYPE html>"));
    }

    #[tokio::test]
    async fn postings_applied_is_logged_to_applications_once() {
        let (dir, app) = setup();
        let data = dir.path().join("data");
        storage::write_postings(&data, &[sample_posting("a1", "Acme", "Software Engineer Intern")])
            .unwrap();

        let (status, list) = call(&app, "GET", "/api/postings", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(list.as_array().unwrap().len(), 1);

        let notes = "referral, from \"Sam\"\nsecond line";
        let (status, updated) = call(
            &app,
            "PATCH",
            "/api/postings/a1",
            Some(json!({ "status": "applied", "notes": notes })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(updated["status"], "applied");
        assert_eq!(storage::read_postings(&data).unwrap()[0].notes, notes);

        let apps = storage::read_applications(&data).unwrap();
        assert_eq!(apps.len(), 1);
        let today = today().format("%Y-%m-%d").to_string();
        assert_eq!(apps[0].company, "Acme");
        assert_eq!(apps[0].role, "Software Engineer Intern");
        assert_eq!(apps[0].date_applied, today);
        assert_eq!(apps[0].last_update_date, today);
        assert_eq!(apps[0].current_status, "Applied");
        assert_eq!(apps[0].sources, "simplify; applyguy");
        assert_eq!(apps[0].job_url, "https://boards.greenhouse.io/acme/jobs/a1");
        assert_eq!(apps[0].notes, notes);

        // Applied again, and reset-then-applied: neither may duplicate the row.
        for status in ["applied", "new", "applied"] {
            let (code, _) = call(
                &app,
                "PATCH",
                "/api/postings/a1",
                Some(json!({ "status": status })),
            )
            .await;
            assert_eq!(code, StatusCode::OK);
        }
        assert_eq!(storage::read_applications(&data).unwrap().len(), 1);
    }

    #[tokio::test]
    async fn applied_skips_existing_application_by_url_or_company_and_role() {
        let (dir, app) = setup();
        let data = dir.path().join("data");
        storage::write_postings(
            &data,
            &[
                sample_posting("u1", "Renamed Co", "Backend Intern"),
                sample_posting("n1", "Globex", "Frontend Intern"),
            ],
        )
        .unwrap();
        storage::write_applications(
            &data,
            &[
                Application {
                    company: "Old Name".into(),
                    role: "Something Else".into(),
                    job_url: "https://boards.greenhouse.io/acme/jobs/u1".into(),
                    ..Application::default()
                },
                Application {
                    company: "globex".into(),
                    role: "frontend intern".into(),
                    ..Application::default()
                },
            ],
        )
        .unwrap();

        for id in ["u1", "n1"] {
            let (code, _) = call(
                &app,
                "PATCH",
                &format!("/api/postings/{id}"),
                Some(json!({ "status": "applied" })),
            )
            .await;
            assert_eq!(code, StatusCode::OK);
        }
        assert_eq!(storage::read_applications(&data).unwrap().len(), 2);
    }

    #[tokio::test]
    async fn posting_errors_are_json() {
        let (_dir, app) = setup();
        let (status, body) = call(&app, "PATCH", "/api/postings/nope", Some(json!({}))).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(body["error"].is_string());

        let (status, body) = call(
            &app,
            "PATCH",
            "/api/postings/nope",
            Some(json!({ "status": "bogus" })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"].is_string());

        let (status, body) = call(&app, "PATCH", "/api/postings/nope", None).await;
        assert!(status.is_client_error());
        assert!(body["error"].is_string());
    }

    #[tokio::test]
    async fn outreach_patch_persists_and_sent_fills_dates() {
        let (dir, app) = setup();
        let data = dir.path().join("data");
        let lead = OutreachLead {
            id: "l1".into(),
            company: "Initech".into(),
            ..OutreachLead::default()
        };
        storage::write_outreach(&data, &[lead]).unwrap();

        let (status, list) = call(&app, "GET", "/api/outreach", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(list[0]["company"], "Initech");

        let (status, updated) = call(
            &app,
            "PATCH",
            "/api/outreach/l1",
            Some(json!({ "status": "sent", "email": "cto@initech.example", "notes": "a, b" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(updated["status"], "sent");

        let saved = &storage::read_outreach(&data).unwrap()[0];
        assert_eq!(saved.email, "cto@initech.example");
        assert_eq!(saved.notes, "a, b");
        assert_eq!(saved.sent_date, today().format("%Y-%m-%d").to_string());
        assert_eq!(
            saved.follow_up_date,
            (today() + chrono::Duration::days(5))
                .format("%Y-%m-%d")
                .to_string()
        );

        let (status, _) = call(&app, "PATCH", "/api/outreach/zzz", Some(json!({}))).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn slow_action_results_do_not_clobber_concurrent_edits() {
        let (dir, _app) = setup();
        let data = dir.path().join("data");
        let before = OutreachLead {
            id: "l1".into(),
            ..OutreachLead::default()
        };
        // The user edited notes on disk while enrichment was running.
        let mut on_disk = before.clone();
        on_disk.notes = "typed while waiting".into();
        on_disk.status = "sent".into();
        storage::write_outreach(&data, &[on_disk]).unwrap();
        let mut after = before.clone();
        after.email = "found@example.com".into();
        after.status = "drafted".into();

        let mut config = Config::default();
        config.paths.data_dir = data.display().to_string();
        let state = AppState {
            config,
            http: HttpClient::new(HttpConfig::default(), dir.path().join("cache")).unwrap(),
            ai_overrides: AiOverrides::default(),
            runner: Arc::new(NoopRunner),
        };
        let merged = persist_lead_changes(&state, &before, &after).await.unwrap();
        assert_eq!(merged.email, "found@example.com");
        assert_eq!(merged.notes, "typed while waiting");
        assert_eq!(merged.status, "sent");
    }

    #[tokio::test]
    async fn briefs_round_trip_markdown_exactly() {
        let (dir, app) = setup();
        let (status, body) = call(&app, "GET", "/api/briefs/acme", None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(body["error"].is_string());

        let content = "# Acme\n\n- \"quoted\", commas\n\n## Cold Email\nHi there — ✓\n";
        let (status, saved) = call(
            &app,
            "PUT",
            "/api/briefs/acme",
            Some(json!({ "content": content })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(saved["saved"], true);
        assert_eq!(saved["slug"], "acme");
        let on_disk = std::fs::read_to_string(dir.path().join("data/outreach/acme.md")).unwrap();
        assert_eq!(on_disk, content);

        let (status, read) = call(&app, "GET", "/api/briefs/acme", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(read["content"], content);
    }

    #[tokio::test]
    async fn applications_list_has_index_and_patch_updates_row() {
        let (dir, app) = setup();
        let data = dir.path().join("data");
        let row = |company: &str| Application {
            company: company.into(),
            role: "SWE Intern".into(),
            location: "St. Louis, MO".into(),
            ..Application::default()
        };
        storage::write_applications(&data, &[row("First"), row("Second")]).unwrap();

        let (status, list) = call(&app, "GET", "/api/applications", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(list[1]["index"], 1);
        assert_eq!(list[1]["Company"], "Second");

        let (status, updated) = call(
            &app,
            "PATCH",
            "/api/applications/1",
            Some(json!({
                "current_status": "Interview",
                "last_update_date": "2026-12-10",
                "next_step_or_deadline": "Onsite, Friday",
                "notes": "went \"well\""
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(updated["index"], 1);
        assert_eq!(updated["Current Status"], "Interview");

        let apps = storage::read_applications(&data).unwrap();
        assert_eq!(apps[0], row("First"));
        assert_eq!(apps[1].next_step_or_deadline, "Onsite, Friday");
        assert_eq!(apps[1].notes, "went \"well\"");
        assert_eq!(apps[1].location, "St. Louis, MO");

        let (status, _) = call(&app, "PATCH", "/api/applications/2", Some(json!({}))).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = call(&app, "PATCH", "/api/applications/x", Some(json!({}))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn health_reports_latest_run_of_each_command() {
        let (dir, app) = setup();
        let (status, empty) = call(&app, "GET", "/api/health", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(empty["recent_runs"].as_array().unwrap().len(), 0);

        let report = |command: &str, sources: Vec<SourceResult>, warning: &str| RunReport {
            run_id: format!("{command}-{warning}"),
            command: command.into(),
            started_at: chrono::Utc::now(),
            finished_at: chrono::Utc::now(),
            duration_ms: 1,
            sources,
            warnings: vec![warning.into()],
            summary: String::new(),
            deltas: None,
        };
        let state_dir = dir.path().join("state");
        for r in [
            report("scan", vec![], "stale warning"),
            report(
                "scan",
                vec![SourceResult::failed("simplify", Some(500), 1, "HTTP 500")],
                "DRIFT WARNING [x]",
            ),
            report("discover", vec![], "yc partial"),
        ] {
            health::record_run_report(&state_dir, &r, 100).unwrap();
        }

        let (_, body) = call(&app, "GET", "/api/health", None).await;
        assert_eq!(body["recent_runs"].as_array().unwrap().len(), 3);
        assert_eq!(
            body["latest_warnings"],
            json!(["yc partial", "DRIFT WARNING [x]"])
        );
        assert_eq!(body["latest_errors"], json!(["[scan] simplify: HTTP 500"]));
    }

    #[tokio::test]
    async fn retired_setup_warnings_only_appear_in_history() {
        let (dir, app) = setup();
        let state = dir.path().join("state");
        let mut sources = vec![];
        for name in ["Checked", "Pending"] {
            let mut source = SourceResult::ok(format!("ats-resolve:{name}"), None, 0, 0, 1);
            source.status = SourceStatus::Partial;
            source.warnings.push(name.to_string());
            sources.push(source);
        }
        health::finalize_run(&state, "ats-resolve", chrono::Utc::now(), sources, vec![], String::new(), 100).unwrap();
        let (_, body) = call(&app, "GET", "/api/health", None).await;
        assert_eq!(body["latest_warnings"], json!([]));
        health::finalize_run(&state, "scan", chrono::Utc::now(), vec![], vec![], String::new(), 100).unwrap();
        let (_, body) = call(&app, "GET", "/api/health", None).await;
        assert_eq!(body["latest_warnings"], json!([]));
        assert_eq!(body["recent_runs"][0]["warnings"], json!(["Checked", "Pending"]));
    }

    #[tokio::test]
    async fn import_without_any_csv_is_a_clean_404() {
        let (_dir, app) = setup();
        let (status, body) = call(&app, "POST", "/api/import-simplify", None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(body["error"].as_str().unwrap().contains("Simplify_Tracked_Jobs"));
    }

    #[tokio::test]
    async fn rejects_foreign_host_and_cross_origin_writes() {
        let (_dir, app) = setup();
        let request = |method: &str, host: &str, origin: Option<&str>| {
            let mut req = Request::builder()
                .method(method)
                .uri("/api/import-simplify")
                .header("host", host);
            if let Some(o) = origin {
                req = req.header("origin", o);
            }
            req.body(Body::empty()).unwrap()
        };
        let (status, _) = send(&app, request("POST", "evil.example:7474", None)).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = send(
            &app,
            request("POST", "127.0.0.1:7474", Some("https://evil.example")),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        // Same-origin gets through to the handler (404: no CSV to import).
        let (status, _) = send(
            &app,
            request("POST", "127.0.0.1:7474", Some("http://127.0.0.1:7474")),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn list_endpoints_respect_us_only_while_preserving_reviewed_history() {
        let postings = vec![
            Posting {
                locations: "San Francisco, CA".into(),
                status: "new".into(),
                ..sample_posting("us_new", "US Co", "SWE Intern")
            },
            Posting {
                locations: "Berlin, DE".into(),
                status: "new".into(),
                ..sample_posting("intl_new", "Berlin Co", "SWE Intern")
            },
            Posting {
                locations: "Remote; Canada".into(),
                status: "NEW".into(),
                ..sample_posting("ca_remote_new", "Canada Co", "SWE Intern")
            },
            Posting {
                locations: "London, UK".into(),
                status: "applied".into(),
                ..sample_posting("intl_applied", "UK Co", "SWE Intern")
            },
        ];
        let leads = vec![
            OutreachLead {
                id: "us_lead".into(),
                company: "US Startup".into(),
                city: "New York, NY".into(),
                status: "new".into(),
                ..OutreachLead::default()
            },
            OutreachLead {
                id: "intl_lead_new".into(),
                company: "Berlin Startup".into(),
                city: "Berlin, DE".into(),
                status: "new".into(),
                ..OutreachLead::default()
            },
            OutreachLead {
                id: "intl_lead_go".into(),
                company: "Toronto Startup".into(),
                city: "Toronto, ON".into(),
                status: "go".into(),
                ..OutreachLead::default()
            },
        ];

        // Default us_only=true hides unreviewed non-US rows, keeps US rows and reviewed history.
        let (dir_us, app_us) = setup_with_us_only(true);
        let data_us = dir_us.path().join("data");
        storage::write_postings(&data_us, &postings).unwrap();
        storage::write_outreach(&data_us, &leads).unwrap();

        let (status, body) = call(&app_us, "GET", "/api/postings", None).await;
        assert_eq!(status, StatusCode::OK);
        let ids: Vec<&str> = body
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, vec!["us_new", "intl_applied"]);

        let (status, body) = call(&app_us, "GET", "/api/outreach", None).await;
        assert_eq!(status, StatusCode::OK);
        let lead_ids: Vec<&str> = body
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_str().unwrap())
            .collect();
        assert_eq!(lead_ids, vec!["us_lead", "intl_lead_go"]);

        // us_only=false returns every row regardless of location.
        let (dir_all, app_all) = setup_with_us_only(false);
        let data_all = dir_all.path().join("data");
        storage::write_postings(&data_all, &postings).unwrap();
        storage::write_outreach(&data_all, &leads).unwrap();

        let (status, body) = call(&app_all, "GET", "/api/postings", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body.as_array().unwrap().len(), 4);

        let (status, body) = call(&app_all, "GET", "/api/outreach", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body.as_array().unwrap().len(), 3);
    }
}
