use crate::config::{self, Config};
use crate::{db, enrich, index, query, settings, workitems};
use anyhow::{Result, anyhow};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Query, Request, State},
    http::{Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use rusqlite::Connection;
use rust_embed::RustEmbed;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

#[derive(RustEmbed)]
#[folder = "web/"]
struct Assets;

pub struct AppState {
    cfg: RwLock<Arc<Config>>,
    /// The atlas.toml the server was started with; the Settings tab reads and saves it.
    cfg_path: Option<PathBuf>,
    pub conn: Mutex<Connection>,
    pub job: Mutex<Job>,
    /// Wakes `serve` to listen again, on the port of the config just saved.
    rebind: tokio::sync::Notify,
}

impl AppState {
    pub fn new(cfg: Config, cfg_path: Option<PathBuf>, conn: Connection) -> Self {
        AppState {
            cfg: RwLock::new(Arc::new(cfg)),
            cfg_path,
            conn: Mutex::new(conn),
            job: Mutex::new(Job::default()),
            rebind: tokio::sync::Notify::new(),
        }
    }

    /// The config in force. Saving in the Settings tab replaces it; work that has started keeps the one it took.
    pub fn cfg(&self) -> Arc<Config> {
        self.cfg.read().unwrap().clone()
    }
}

#[derive(Default, Clone, serde::Serialize)]
pub struct Job {
    pub running: bool,
    pub kind: String,
    pub message: String,
}

type S = State<Arc<AppState>>;

struct ApiError(StatusCode, anyhow::Error);
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": format!("{:#}", self.1) }))).into_response()
    }
}
impl<E: Into<anyhow::Error>> From<E> for ApiError {
    fn from(e: E) -> Self {
        ApiError(StatusCode::BAD_REQUEST, e.into())
    }
}
type ApiResult = Result<Json<Value>, ApiError>;

pub async fn serve(cfg: Config, cfg_path: PathBuf, conn: Connection, open: bool) -> Result<()> {
    let state = Arc::new(AppState::new(cfg, Some(cfg_path), conn));
    let app = router(state.clone());
    // Pick up branches that moved since the last run, without fetching.
    spawn_index(state.clone(), false);
    let mut port = state.cfg().port;
    let mut first = true;
    loop {
        let listener = match tokio::net::TcpListener::bind(("127.0.0.1", state.cfg().port)).await {
            Ok(l) => l,
            // The port was free when the config was saved; if it is taken now, stay where we were.
            Err(e) if !first => {
                eprintln!("atlas: port {} is not free ({e}), staying on {port}", state.cfg().port);
                tokio::net::TcpListener::bind(("127.0.0.1", port)).await?
            }
            Err(e) => return Err(e.into()),
        };
        port = listener.local_addr()?.port();
        let url = format!("http://127.0.0.1:{port}");
        eprintln!("atlas: {url}");
        if open && first {
            let _ = open_browser(&url);
        }
        first = false;
        let quit = Arc::new(AtomicBool::new(false));
        let (q, st) = (quit.clone(), state.clone());
        axum::serve(listener, app.clone())
            .with_graceful_shutdown(async move {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => q.store(true, Ordering::SeqCst),
                    _ = st.rebind.notified() => {}
                }
            })
            .await?;
        if quit.load(Ordering::SeqCst) {
            return Ok(());
        }
    }
}

pub(crate) fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(|| async { asset("index.html") }))
        .route("/assets/{*path}", get(|Path(p): Path<String>| async move { asset(&p) }))
        .route("/api/repos", get(repos))
        .route("/api/search", get(search))
        .route("/api/change/{id}", get(change))
        .route("/api/matrix", get(matrix))
        .route("/api/compare", get(compare))
        .route("/api/port", get(port_plan))
        .route("/api/import", post(import).layer(DefaultBodyLimit::max(64 << 20)))
        .route("/api/status", get(status))
        .route("/api/index", post(start_index))
        .route("/api/enrich", post(start_enrich))
        .route("/api/settings", get(settings_get).post(settings_save))
        .route("/api/settings/check", post(settings_check))
        .route("/api/settings/edit", post(settings_edit))
        .route("/api/settings/relation", post(settings_relation))
        .layer(middleware::from_fn(local_only))
        .with_state(state)
}

/// Only pages that Atlas itself served may use the API. The server listens on 127.0.0.1, but any web page open in the
/// browser can still send requests there, and a hostile DNS name can resolve to 127.0.0.1. So the Host header must
/// name this machine, and every request that changes something must carry an `X-Atlas` header: a page from another
/// origin cannot add one without a CORS preflight, which this server never grants.
async fn local_only(req: Request, next: Next) -> Response {
    let h = req.headers();
    let host_ok = h.get(header::HOST).is_none_or(|v| v.to_str().is_ok_and(is_local));
    let origin_ok =
        h.get(header::ORIGIN).is_none_or(|v| v.to_str().is_ok_and(|v| v.strip_prefix("http://").is_some_and(is_local)));
    let safe = matches!(*req.method(), Method::GET | Method::HEAD);
    if !host_ok || !origin_ok || (!safe && !h.contains_key("x-atlas")) {
        return ApiError(StatusCode::FORBIDDEN, anyhow!("only the Atlas page on this machine may do that"))
            .into_response();
    }
    next.run(req).await
}

/// localhost, 127.0.0.1 or [::1], with any port.
pub(crate) fn is_local(host: &str) -> bool {
    let name = if host.starts_with('[') {
        host.split_inclusive(']').next().unwrap_or(host)
    } else {
        host.split(':').next().unwrap_or(host)
    };
    matches!(name.to_ascii_lowercase().as_str(), "localhost" | "127.0.0.1" | "[::1]")
}

fn open_browser(url: &str) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        std::process::Command::new("cmd").args(["/C", "start", "", url]).spawn().map(|_| ())
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg(url).spawn().map(|_| ())
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        std::process::Command::new("xdg-open").arg(url).spawn().map(|_| ())
    }
}

fn asset(path: &str) -> Response {
    match Assets::get(path) {
        Some(f) => {
            let mime = match path.rsplit('.').next() {
                Some("html") => "text/html; charset=utf-8",
                Some("js") => "text/javascript; charset=utf-8",
                Some("css") => "text/css; charset=utf-8",
                Some("svg") => "image/svg+xml",
                _ => "application/octet-stream",
            };
            ([(header::CONTENT_TYPE, mime), (header::CACHE_CONTROL, "no-cache")], f.data.into_owned()).into_response()
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn repos(State(s): S) -> ApiResult {
    let conn = s.conn.lock().unwrap();
    Ok(Json(query::repos(&conn, &s.cfg())?))
}

#[derive(Deserialize)]
struct SearchQ {
    q: String,
    repo: Option<String>,
    limit: Option<usize>,
}
async fn search(State(s): S, Query(q): Query<SearchQ>) -> ApiResult {
    let conn = s.conn.lock().unwrap();
    let repo = q.repo.as_deref().filter(|r| !r.is_empty());
    Ok(Json(query::search(&conn, &s.cfg(), &q.q, repo, q.limit.unwrap_or(30))?))
}

async fn change(State(s): S, Path(id): Path<i64>) -> ApiResult {
    let conn = s.conn.lock().unwrap();
    Ok(Json(query::change(&conn, &s.cfg(), id)?))
}

#[derive(Deserialize)]
struct MatrixQ {
    repo: String,
    missing: Option<bool>,
    q: Option<String>,
    limit: Option<usize>,
}
async fn matrix(State(s): S, Query(q): Query<MatrixQ>) -> ApiResult {
    let conn = s.conn.lock().unwrap();
    let filter = q.q.as_deref().filter(|x| !x.trim().is_empty());
    Ok(Json(query::matrix(&conn, &s.cfg(), &q.repo, q.missing.unwrap_or(false), filter, q.limit.unwrap_or(300))?))
}

#[derive(Deserialize)]
struct CompareQ {
    repo: String,
    source: String,
    destination: String,
}
async fn compare(State(s): S, Query(q): Query<CompareQ>) -> ApiResult {
    let s2 = s.clone();
    let v = tokio::task::spawn_blocking(move || {
        let conn = s2.conn.lock().unwrap();
        query::compare(&conn, &s2.cfg(), &q.repo, &q.source, &q.destination)
    })
    .await??;
    Ok(Json(v))
}

#[derive(Deserialize)]
struct PortQ {
    id: i64,
    branch: String,
}
async fn port_plan(State(s): S, Query(q): Query<PortQ>) -> ApiResult {
    let conn = s.conn.lock().unwrap();
    Ok(Json(query::port_plan(&conn, &s.cfg(), q.id, &q.branch)?))
}

#[derive(Deserialize)]
struct ImportQ {
    repo: String,
}
/// Work item titles from a CSV export, sent as the request body.
async fn import(State(s): S, Query(q): Query<ImportQ>, body: String) -> ApiResult {
    // Import rebuilds the repo's changes: never while an index or enrich job is running.
    {
        let mut job = s.job.lock().unwrap();
        if job.running {
            return Err(anyhow!("a job is running ({}); import when it is done", job.kind).into());
        }
        *job = Job { running: true, kind: "import".into(), message: "importing work item titles".into() };
    }
    let s2 = s.clone();
    let result = tokio::task::spawn_blocking(move || -> Result<Value> {
        let cfg = s2.cfg();
        let rc = cfg.repos.iter().find(|r| r.name == q.repo).ok_or_else(|| anyhow!("unknown repo {}", q.repo))?;
        let items = workitems::items_from_csv(&body)?;
        let mut conn = s2.conn.lock().unwrap();
        let n = workitems::save(&conn, &rc.name, &items)?;
        workitems::refresh(&mut conn, rc)?;
        Ok(json!({ "imported": n }))
    })
    .await
    .map_err(anyhow::Error::from)
    .and_then(|r| r);
    let mut job = s.job.lock().unwrap();
    job.running = false;
    job.message = match &result {
        Ok(v) => format!("{} work item titles imported", v["imported"]),
        Err(e) => format!("import failed: {e:#}"),
    };
    Ok(Json(result?))
}

async fn status(State(s): S) -> ApiResult {
    let job = s.job.lock().unwrap().clone();
    let pending = enrich::pending_count(&s.conn.lock().unwrap()).unwrap_or(0);
    Ok(Json(json!({ "job": job, "enrich_pending": pending, "claude": enrich::claude_bin(&s.cfg()).is_some() })))
}

#[derive(Deserialize)]
struct IndexQ {
    fetch: Option<bool>,
}
async fn start_index(State(s): S, Query(q): Query<IndexQ>) -> ApiResult {
    if !spawn_index(s.clone(), q.fetch.unwrap_or(false)) {
        return Ok(Json(json!({ "started": false, "reason": "a job is already running" })));
    }
    Ok(Json(json!({ "started": true })))
}

#[derive(Deserialize)]
struct EnrichQ {
    limit: Option<usize>,
}
async fn start_enrich(State(s): S, Query(q): Query<EnrichQ>) -> ApiResult {
    {
        let mut job = s.job.lock().unwrap();
        if job.running {
            return Ok(Json(json!({ "started": false, "reason": "a job is already running" })));
        }
        *job = Job { running: true, kind: "enrich".into(), message: "starting".into() };
    }
    let st = s.clone();
    let limit = q.limit.unwrap_or(200);
    tokio::task::spawn_blocking(move || {
        let cfg = st.cfg();
        let result = db::open(&cfg.db).and_then(|conn| {
            enrich::run(&conn, &cfg, limit, |done, _| {
                st.job.lock().unwrap().message = format!("{done}/{limit} changes described");
            })
        });
        let mut job = st.job.lock().unwrap();
        job.running = false;
        job.message = match result {
            Ok(n) => format!("described {n} changes"),
            Err(e) => format!("enrich failed: {e:#}"),
        };
    });
    Ok(Json(json!({ "started": true })))
}

/// Starts indexing every repo in the background; false when another job is running.
fn spawn_index(st: Arc<AppState>, fetch: bool) -> bool {
    {
        let mut job = st.job.lock().unwrap();
        if job.running {
            return false;
        }
        *job = Job {
            running: true,
            kind: "index".into(),
            message: if fetch { "fetching".into() } else { "indexing".into() },
        };
    }
    tokio::task::spawn_blocking(move || {
        let cfg = st.cfg();
        let mut msgs = Vec::new();
        let result: Result<()> = (|| {
            let mut conn = db::open(&cfg.db)?;
            for repo in &cfg.repos {
                st.job.lock().unwrap().message = format!("indexing {}", repo.name);
                let s = index::index_repo(&mut conn, repo, &cfg.since, fetch)?;
                msgs.push(format!(
                    "{}: {} branches ({} moved), {} new commits, {} changes",
                    repo.name, s.branches, s.branches_changed, s.new_commits, s.changes
                ));
                for e in &s.unresolved_envs {
                    msgs.push(format!("environment {e} does not resolve"));
                }
                // Titles for new work items, when Azure DevOps is configured and reachable.
                if fetch && repo.work_item_api.is_some() {
                    st.job.lock().unwrap().message = format!("work item titles for {}", repo.name);
                    match workitems::fetch_titles(&mut conn, repo, 2000) {
                        Ok(n) => msgs.push(format!("{n} work item titles")),
                        Err(e) => msgs.push(format!("work item titles: {e:#}")),
                    }
                }
            }
            Ok(())
        })();
        let mut job = st.job.lock().unwrap();
        job.running = false;
        job.message = match result {
            Ok(()) => msgs.join("; "),
            Err(e) => format!("index failed: {e:#}"),
        };
    });
    true
}

// --- settings ---

fn cfg_path(s: &AppState) -> Result<PathBuf, ApiError> {
    s.cfg_path.clone().ok_or_else(|| anyhow!("this server was started without an atlas.toml to edit").into())
}

/// The config file as it is on disk, checked.
async fn settings_get(State(s): S) -> ApiResult {
    let path = cfg_path(&s)?;
    let v = tokio::task::spawn_blocking(move || -> Result<Value> {
        let text = std::fs::read_to_string(&path)?;
        let check = settings::check(&text, &path);
        Ok(json!({ "path": path.to_string_lossy(), "text": text, "check": check }))
    })
    .await??;
    Ok(Json(v))
}

#[derive(Deserialize)]
struct Draft {
    text: String,
}
async fn settings_check(State(s): S, Json(d): Json<Draft>) -> ApiResult {
    let path = cfg_path(&s)?;
    Ok(Json(tokio::task::spawn_blocking(move || settings::check(&d.text, &path)).await?))
}

#[derive(Deserialize)]
struct EditReq {
    text: String,
    edit: settings::Edit,
}
async fn settings_edit(State(s): S, Json(r): Json<EditReq>) -> ApiResult {
    let path = cfg_path(&s)?;
    let v = tokio::task::spawn_blocking(move || -> Result<Value> {
        let text = settings::apply(&r.text, &r.edit)?;
        let check = settings::check(&text, &path);
        Ok(json!({ "text": text, "check": check }))
    })
    .await??;
    Ok(Json(v))
}

#[derive(Deserialize)]
struct RelationReq {
    path: String,
    a: String,
    b: String,
}
async fn settings_relation(Json(r): Json<RelationReq>) -> ApiResult {
    let v = tokio::task::spawn_blocking(move || settings::relation(&config::expand(&r.path), &r.a, &r.b)).await??;
    Ok(Json(v))
}

#[derive(Deserialize)]
struct SaveReq {
    text: String,
    /// The file as the page loaded it: saving over someone else's change is refused.
    base: String,
}
/// Writes the draft to atlas.toml and puts it in force: the new config replaces the old one, the index catches up
/// with the branches it now tracks, and a new port or database is taken up without a restart.
async fn settings_save(State(s): S, Json(r): Json<SaveReq>) -> ApiResult {
    let path = cfg_path(&s)?;
    let st = s.clone();
    let saved = tokio::task::spawn_blocking(move || -> Result<Result<Value, ApiError>> {
        let on_disk = std::fs::read_to_string(&path)?;
        if on_disk.replace("\r\n", "\n") != r.base.replace("\r\n", "\n") {
            return Ok(Err(ApiError(
                StatusCode::CONFLICT,
                anyhow!(
                    "{} changed on disk since this page loaded it. Revert to load it, then redo your edit.",
                    path.display()
                ),
            )));
        }
        let new = config::from_raw(toml::from_str(&r.text)?, &path)?;
        let old = st.cfg();
        if new.port != old.port {
            std::net::TcpListener::bind(("127.0.0.1", new.port))
                .map_err(|e| anyhow!("port {} is not free: {e}", new.port))?;
        }
        let conn = (new.db != old.db).then(|| db::open(&new.db)).transpose()?;
        // Keep the file's line endings: the page always sends \n.
        let text =
            if on_disk.contains("\r\n") { r.text.replace("\r\n", "\n").replace('\n', "\r\n") } else { r.text.clone() };
        let tmp = path.with_extension("toml.saving");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, &path)?;
        if let Some(conn) = conn {
            *st.conn.lock().unwrap() = conn;
        }
        let moved = new.port != old.port;
        let port = new.port;
        *st.cfg.write().unwrap() = Arc::new(new);
        Ok(Ok(json!({
            "saved": true,
            "url": moved.then(|| format!("http://127.0.0.1:{port}")),
            "check": settings::check(&r.text, &path),
        })))
    })
    .await??;
    let mut v = saved?;
    v["indexing"] = json!(spawn_index(s.clone(), false));
    if v["url"].is_string() {
        // Answer first, then move: the page follows to the new port.
        let st = s.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            st.rebind.notify_one();
        });
    }
    Ok(Json(v))
}
