use crate::config::{self, Config};
use crate::{db, deployed, discover, enrich, index, query, settings, setup, update, workitems};
use anyhow::{Context, Result, anyhow};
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
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

#[derive(RustEmbed)]
#[folder = "web/"]
struct Assets;

pub struct AppState {
    cfg: RwLock<Arc<Config>>,
    /// The atlas.toml the server was started with; the Settings tab reads and saves it.
    cfg_path: Option<PathBuf>,
    pub conn: Mutex<Connection>,
    pub job: Mutex<Job>,
    pub update: Mutex<UpdateState>,
    /// Wakes `serve` to listen again, on the port of the config just saved.
    rebind: tokio::sync::Notify,
    /// Ends `serve` so that the version just installed can take over.
    pub(crate) restart: tokio::sync::Notify,
    host: Arc<dyn Host>,
    /// The page has changes to atlas.toml that are not saved. Only told to the app, which must not close on them.
    unsaved: AtomicBool,
}

/// The program around the server: a terminal, or the desktop app with its window and the system's dialogs.
pub trait Host: Send + Sync {
    /// The page is at `url`: once at the start, and again when a saved config moves it to another port.
    fn listening(&self, _url: &str) {}
    /// A newer version is in place and used from the next start.
    fn updated(&self) {}
    fn is_app(&self) -> bool {
        false
    }
    /// The folder picked in the system's own dialog, if any.
    fn pick_folder(&self) -> Option<PathBuf> {
        None
    }
}
struct NoHost;
impl Host for NoHost {}

/// The runtime `serve` runs on: one thread, and a few more for git, SQLite and downloads.
pub fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread().enable_all().max_blocking_threads(4).build()
}

/// Why `serve` ended.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum End {
    Quit,
    Restart,
}

impl AppState {
    pub fn new(cfg: Config, cfg_path: Option<PathBuf>, conn: Connection) -> Self {
        AppState {
            cfg: RwLock::new(Arc::new(cfg)),
            cfg_path,
            conn: Mutex::new(conn),
            job: Mutex::new(Job::default()),
            update: Mutex::new(UpdateState::default()),
            rebind: tokio::sync::Notify::new(),
            restart: tokio::sync::Notify::new(),
            host: Arc::new(NoHost),
            unsaved: AtomicBool::new(false),
        }
    }

    pub fn hosted(self, host: Arc<dyn Host>) -> Self {
        AppState { host, ..self }
    }

    /// The config in force. Saving in the Settings tab replaces it; work that has started keeps the one it took.
    pub fn cfg(&self) -> Arc<Config> {
        self.cfg.read().unwrap().clone()
    }

    /// The version that takes over at the next start, when one was installed.
    pub fn installed(&self) -> Option<String> {
        self.update.lock().unwrap().installed.clone()
    }

    pub fn unsaved(&self) -> bool {
        self.unsaved.load(Ordering::Relaxed)
    }

    pub fn set_unsaved(&self, unsaved: bool) {
        self.unsaved.store(unsaved, Ordering::Relaxed);
    }

    /// Fails while something runs that a restart would cut short.
    pub fn may_restart(&self) -> Result<()> {
        // One lock at a time: `install` takes them in the other order.
        {
            let job = self.job.lock().unwrap();
            if job.running {
                return Err(anyhow!("a job is running ({}); restart when it is done", job.kind));
            }
        }
        if self.update.lock().unwrap().running {
            return Err(anyhow!("an update is being installed; restart when it is done"));
        }
        Ok(())
    }
}

/// The one background job (index, enrich or import) and a log of the steps of it and the jobs before it.
#[derive(Default, Clone, serde::Serialize)]
pub struct Job {
    pub running: bool,
    pub kind: String,
    /// The latest step, or the outcome once the job has ended.
    pub message: String,
    /// Unix seconds; `ended` is 0 while the job runs.
    pub started: i64,
    pub ended: i64,
    /// Whether the last job that ended went well.
    pub ok: bool,
    /// Oldest first, at most `Job::LOG_CAP` lines.
    pub log: VecDeque<LogLine>,
}

#[derive(Clone, serde::Serialize)]
pub struct LogLine {
    pub time: i64,
    pub kind: String,
    /// info, ok or error
    pub level: &'static str,
    pub message: String,
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

impl Job {
    pub const LOG_CAP: usize = 200;

    /// Takes the job slot for `kind`; false when another job holds it.
    pub fn start(&mut self, kind: &str, message: &str) -> bool {
        if self.running {
            return false;
        }
        self.running = true;
        self.kind = kind.into();
        self.started = now();
        self.ended = 0;
        self.ok = false;
        self.step(message);
        true
    }

    /// What the current step is at: shown as the job's message, but not logged.
    pub fn show(&mut self, message: &str) {
        self.message = message.into();
    }

    /// The job's next step: shown as its message and logged.
    pub fn step(&mut self, message: &str) {
        self.message = message.into();
        let kind = self.kind.clone();
        self.push(&kind, "info", message);
    }

    /// A line for the log only, e.g. one repo's result, or something that happened outside a job.
    pub fn note(&mut self, kind: &str, level: &'static str, message: &str) {
        self.push(kind, level, message);
    }

    /// Ends the job with its outcome, and logs how long it took.
    pub fn finish(&mut self, outcome: Result<String, String>) {
        self.running = false;
        self.ended = now();
        self.ok = outcome.is_ok();
        let took = self.ended - self.started;
        let (level, message) = match outcome {
            Ok(m) => ("ok", m),
            Err(m) => ("error", m),
        };
        // One repo's result is already logged as the job's last line: then the outcome need not repeat it.
        let repeat = self.log.back().is_some_and(|l| l.message == message);
        let line = if repeat { format!("done ({took}s)") } else { format!("{message} ({took}s)") };
        self.message = message;
        let kind = self.kind.clone();
        self.push(&kind, level, &line);
    }

    fn push(&mut self, kind: &str, level: &'static str, message: &str) {
        if self.log.len() == Self::LOG_CAP {
            self.log.pop_front();
        }
        self.log.push_back(LogLine { time: now(), kind: kind.into(), level, message: message.into() });
    }
}

/// A newer release, found by the daily check, and what became of installing it.
#[derive(Default, Clone, serde::Serialize)]
pub struct UpdateState {
    pub available: Option<update::Release>,
    pub running: bool,
    /// The version now in place of the binary, used from the next start or `POST /api/restart`.
    pub installed: Option<String>,
    pub error: Option<String>,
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

pub async fn serve(state: Arc<AppState>) -> Result<End> {
    let app = router(state.clone());
    let mut port = state.cfg().port;
    let mut next = Some(listen(port, state.host.is_app()).await?);
    // Pick up branches that moved since the last run, without fetching.
    if state.cfg().problem.is_none() {
        spawn_index(state.clone(), false);
    }
    spawn_update_check(state.clone());
    loop {
        let listener = match next.take() {
            Some(l) => l,
            None => match listen(state.cfg().port, false).await {
                Ok(l) => l,
                // The port was free when the config was saved; if it is taken now, stay where we were.
                Err(e) => {
                    eprintln!("atlas: {e:#}, staying on {port}");
                    listen(port, false).await?
                }
            },
        };
        port = listener.local_addr()?.port();
        state.host.listening(&format!("http://127.0.0.1:{port}"));
        let end = Arc::new(Mutex::new(None));
        let (e, st) = (end.clone(), state.clone());
        axum::serve(listener, app.clone())
            .with_graceful_shutdown(async move {
                let why = tokio::select! {
                    _ = tokio::signal::ctrl_c() => Some(End::Quit),
                    _ = st.restart.notified() => Some(End::Restart),
                    _ = st.rebind.notified() => None,
                };
                *e.lock().unwrap() = why;
            })
            .await?;
        if let Some(end) = *end.lock().unwrap() {
            return Ok(end);
        }
    }
}

/// `or_any` takes a free port when this one is in use: a window finds its page wherever it is, a bookmark does not.
async fn listen(port: u16, or_any: bool) -> Result<tokio::net::TcpListener> {
    match tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
        Err(_) if or_any => Ok(tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?),
        r => r.with_context(|| format!("port {port} is not free")),
    }
}

pub(crate) fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(|State(s): S| async move { index_page(s.cfg().problem, s.host.is_app()) }))
        .route("/assets/{*path}", get(|Path(p): Path<String>| async move { asset(&p) }))
        .route("/api/repos", get(repos))
        .route("/api/search", get(search))
        .route("/api/change/{id}", get(change))
        .route("/api/matrix", get(matrix))
        .route("/api/facets", get(facets))
        .route("/api/compare", get(compare))
        .route("/api/port", get(port_plan))
        .route("/api/import", post(import).layer(DefaultBodyLimit::max(64 << 20)))
        .route("/api/status", get(status))
        .route("/api/index", post(start_index))
        .route("/api/enrich", post(start_enrich))
        .route("/api/update", post(start_update))
        .route("/api/restart", post(restart))
        .route("/api/settings", get(settings_get).post(settings_save))
        .route("/api/settings/check", post(settings_check))
        .route("/api/settings/edit", post(settings_edit))
        .route("/api/settings/relation", post(settings_relation))
        // POST throughout, reads included: only the Atlas page may have the disk searched.
        .route("/api/environments/read", post(environments_read).layer(DefaultBodyLimit::max(16 << 20)))
        .route("/api/environments/match", post(environments_match))
        .route("/api/setup/find", post(setup_find))
        .route("/api/setup/inspect", post(setup_inspect))
        .route("/api/setup/draft", post(setup_draft))
        .route("/api/setup/claude", post(setup_claude))
        .route("/api/app/folder", post(app_folder))
        .route("/api/app/unsaved", post(app_unsaved))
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

pub fn open_browser(url: &str) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        // Not `cmd /C start`, which would read a & in the link as the end of the command.
        std::process::Command::new("rundll32").args(["url.dll,FileProtocolHandler", url]).spawn().map(|_| ())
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

/// The page, with the running version filled in so the header shows it before any request, and the classes that open it
/// on setup or on a config that does not load, and that show what only the app has.
fn index_page(problem: Option<config::Problem>, app: bool) -> Response {
    let Some(f) = Assets::get("index.html") else { return StatusCode::NOT_FOUND.into_response() };
    let html = String::from_utf8_lossy(&f.data).replace("{{version}}", update::CURRENT);
    let state = match problem {
        Some(config::Problem::Missing) => "setup",
        Some(config::Problem::Broken) => "broken",
        None => "",
    };
    let html = html.replace("{{state}}", &format!("{state}{}", if app { " app" } else { "" }));
    ([(header::CONTENT_TYPE, "text/html; charset=utf-8"), (header::CACHE_CONTROL, "no-cache")], html).into_response()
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

/// The filters Search and the Matrix share (`query::Filter::parse` says what each takes).
#[derive(Deserialize)]
struct FilterQ {
    has: Option<String>,
    since: Option<String>,
    before: Option<String>,
    author: Option<String>,
    variant: Option<String>,
    wi_type: Option<String>,
    wi_state: Option<String>,
    /// best, newest, oldest, title or missing
    sort: Option<String>,
}
impl FilterQ {
    fn parse(&self) -> Result<query::Filter> {
        let mut f = query::Filter::parse(
            self.has.as_deref(),
            self.since.as_deref(),
            self.before.as_deref(),
            self.author.as_deref(),
            self.variant.as_deref(),
            self.wi_type.as_deref(),
            self.wi_state.as_deref(),
        )?;
        f.sort = query::Sort::parse(self.sort.as_deref())?;
        Ok(f)
    }
}

#[derive(Deserialize)]
struct SearchQ {
    q: String,
    repo: Option<String>,
    limit: Option<usize>,
}
async fn search(State(s): S, Query(q): Query<SearchQ>, Query(f): Query<FilterQ>) -> ApiResult {
    let f = f.parse()?;
    let conn = s.conn.lock().unwrap();
    let repo = q.repo.as_deref().filter(|r| !r.is_empty());
    Ok(Json(query::search_filtered(&conn, &s.cfg(), &q.q, repo, q.limit.unwrap_or(30), &f)?))
}

#[derive(Deserialize)]
struct FacetsQ {
    repo: Option<String>,
}
async fn facets(State(s): S, Query(q): Query<FacetsQ>) -> ApiResult {
    let conn = s.conn.lock().unwrap();
    Ok(Json(query::facets(&conn, q.repo.as_deref().filter(|r| !r.is_empty()))?))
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
async fn matrix(State(s): S, Query(q): Query<MatrixQ>, Query(f): Query<FilterQ>) -> ApiResult {
    let f = f.parse()?;
    let conn = s.conn.lock().unwrap();
    let text = q.q.as_deref().filter(|x| !x.trim().is_empty());
    let (missing, limit) = (q.missing.unwrap_or(false), q.limit.unwrap_or(300));
    Ok(Json(query::matrix(&conn, &s.cfg(), &q.repo, missing, text, limit, &f)?))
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
        if !job.start("import", &format!("importing work item titles into {}", q.repo)) {
            let kind = job.kind.clone();
            job.note("import", "error", &format!("import refused: a job is running ({kind})"));
            return Err(anyhow!("a job is running ({kind}); import when it is done").into());
        }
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
    s.job.lock().unwrap().finish(match &result {
        Ok(v) => Ok(format!("{} work item titles imported", v["imported"])),
        Err(e) => Err(format!("import failed: {e:#}")),
    });
    Ok(Json(result?))
}

async fn status(State(s): S) -> ApiResult {
    let job = s.job.lock().unwrap().clone();
    let pending = enrich::pending_count(&s.conn.lock().unwrap()).unwrap_or(0);
    let upd = s.update.lock().unwrap().clone();
    Ok(Json(json!({
        "job": job,
        "setup": s.cfg().problem,
        "enrich_pending": pending,
        "claude": enrich::has_claude(&s.cfg()),
        "version": update::CURRENT,
        "update": upd,
    })))
}

/// Looks for a newer release now and every few hours (GitHub is asked at most once a day) and installs it, unless
/// turned off. This server keeps running the old version until it restarts.
fn spawn_update_check(st: Arc<AppState>) {
    tokio::spawn(async move {
        loop {
            if st.cfg().check_updates {
                let found = tokio::task::spawn_blocking(|| update::check(update::DAY)).await;
                if let Ok(Ok(found)) = found {
                    st.update.lock().unwrap().available = found.clone();
                    if let Some(rel) = found {
                        auto_install(&st, rel).await;
                    }
                }
            } else {
                st.update.lock().unwrap().available = None;
            }
            tokio::time::sleep(Duration::from_secs(6 * 3600)).await;
        }
    });
}

/// Installs a release the background check found. What goes wrong shows in the header and the job log, and is tried
/// again at the next check.
async fn auto_install(st: &Arc<AppState>, rel: update::Release) {
    let Ok(exe) = update::remember_exe() else { return };
    // `atlas update`, or another atlas on this machine, may have been first.
    if update::replaced() {
        let there = tokio::task::spawn_blocking(|| update::version_of(exe)).await;
        if matches!(there, Ok(Ok(v)) if v == rel.version) {
            st.update.lock().unwrap().installed = Some(rel.version.clone());
            st.host.updated();
        }
    }
    let installed = st.update.lock().unwrap().installed.clone();
    if update::should_install(&rel.version, st.cfg().check_updates, installed.as_deref(), exe) {
        let _ = install(st, rel).await;
    }
}

/// Installs the release the background check found now, for when that check could not or was not meant to.
async fn start_update(State(s): S) -> ApiResult {
    let rel = s.update.lock().unwrap().available.clone().ok_or_else(|| anyhow!("no newer release is known"))?;
    let version = rel.version.clone();
    let path = install(&s, rel).await?;
    Ok(Json(json!({ "installed": version, "path": path.to_string_lossy() })))
}

/// Puts `rel` in place of this binary. One at a time.
async fn install(s: &Arc<AppState>, rel: update::Release) -> Result<PathBuf> {
    {
        let mut u = s.update.lock().unwrap();
        if u.running {
            return Err(anyhow!("an update is already running"));
        }
        u.running = true;
        u.error = None;
    }
    let version = rel.version.clone();
    s.job.lock().unwrap().note("update", "info", &format!("updating atlas {} to {version}", update::CURRENT));
    let st = s.clone();
    let result = tokio::task::spawn_blocking(move || {
        update::install(&rel, |step| st.job.lock().unwrap().note("update", "info", step))
    })
    .await
    .map_err(anyhow::Error::from)
    .and_then(|r| r);
    let mut u = s.update.lock().unwrap();
    u.running = false;
    match result {
        Ok(path) => {
            let line = format!("atlas {version} is installed and used from the next start");
            s.job.lock().unwrap().note("update", "ok", &line);
            u.installed = Some(version);
            drop(u);
            s.host.updated();
            Ok(path)
        }
        Err(e) => {
            s.job.lock().unwrap().note("update", "error", &format!("update failed: {e:#}"));
            u.error = Some(format!("{e:#}"));
            Err(e)
        }
    }
}

/// Ends this server so that the version now installed takes over, on the same address. Never in the middle of a job.
async fn restart(State(s): S) -> ApiResult {
    s.may_restart()?;
    // Answer first, then end.
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        s.restart.notify_one();
    });
    Ok(Json(json!({ "restarting": true })))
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
        if !s.job.lock().unwrap().start("enrich", &format!("describing up to {} changes", q.limit.unwrap_or(200))) {
            return Ok(Json(json!({ "started": false, "reason": "a job is already running" })));
        }
    }
    let st = s.clone();
    let limit = q.limit.unwrap_or(200);
    tokio::task::spawn_blocking(move || {
        let cfg = st.cfg();
        let result = db::open(&cfg.db).and_then(|conn| {
            enrich::run(&conn, &cfg, limit, |done, _| {
                st.job.lock().unwrap().step(&format!("{done}/{limit} changes described"));
            })
        });
        st.job.lock().unwrap().finish(match result {
            Ok(n) => Ok(format!("described {n} changes")),
            Err(e) => Err(format!("enrich failed: {e:#}")),
        });
    });
    Ok(Json(json!({ "started": true })))
}

/// Starts indexing every repo in the background; false when another job is running.
pub fn spawn_index(st: Arc<AppState>, fetch: bool) -> bool {
    if !st.job.lock().unwrap().start("index", if fetch { "fetching" } else { "indexing" }) {
        return false;
    }
    tokio::task::spawn_blocking(move || {
        let cfg = st.cfg();
        let mut msgs = Vec::new();
        let mut failed = Vec::new();
        let result: Result<()> = (|| {
            let mut conn = db::open(&cfg.db)?;
            for repo in &cfg.repos {
                let step = if fetch { "fetching and indexing" } else { "indexing" };
                st.job.lock().unwrap().step(&format!("{step} {}", repo.name));
                let at = |m: &str| st.job.lock().unwrap().show(&format!("{}: {m}", repo.name));
                let s = match index::index_repo_with(&mut conn, repo, &cfg.since, fetch, at) {
                    Ok(s) => s,
                    // One repo that cannot be read or fetched does not keep the others from being indexed.
                    Err(e) => {
                        let line = format!("{}: {e:#}", repo.name);
                        st.job.lock().unwrap().note("index", "error", &line);
                        failed.push(line);
                        continue;
                    }
                };
                let line = format!(
                    "{}: {} branches ({} moved), {} new commits, {} changes",
                    repo.name, s.branches, s.branches_changed, s.new_commits, s.changes
                );
                st.job.lock().unwrap().note("index", "info", &line);
                msgs.push(line);
                for e in &s.unresolved_envs {
                    let line = format!("environment {e} does not resolve");
                    st.job.lock().unwrap().note("index", "error", &line);
                    msgs.push(line);
                }
                // Titles for new work items, when Azure DevOps is configured and reachable.
                if fetch && repo.work_item_api.is_some() {
                    st.job.lock().unwrap().step(&format!("work item titles for {}", repo.name));
                    let (level, line) = match workitems::fetch_titles(&mut conn, repo, 2000) {
                        Ok(n) => ("info", format!("{n} work item titles")),
                        Err(e) => ("error", format!("work item titles: {e:#}")),
                    };
                    st.job.lock().unwrap().note("index", level, &line);
                    msgs.push(line);
                }
            }
            Ok(())
        })();
        st.job.lock().unwrap().finish(match result {
            Ok(()) if !failed.is_empty() => Err(format!("index failed: {}", failed.join("; "))),
            Ok(()) => Ok(msgs.join("; ")),
            Err(e) => Err(format!("index failed: {e:#}")),
        });
    });
    true
}

// --- settings ---

fn cfg_path(s: &AppState) -> Result<PathBuf, ApiError> {
    s.cfg_path.clone().ok_or_else(|| anyhow!("this server was started without an atlas.toml to edit").into())
}

/// The config file's text; none when there is no file yet.
fn read_config(path: &std::path::Path) -> Result<String> {
    match std::fs::read_to_string(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        r => r.with_context(|| format!("reading {}", path.display())),
    }
}

/// The config file as it is on disk, checked.
async fn settings_get(State(s): S) -> ApiResult {
    let path = cfg_path(&s)?;
    let v = tokio::task::spawn_blocking(move || -> Result<Value> {
        let text = read_config(&path)?;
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
struct PictureReq {
    media_type: String,
    /// base64
    data: String,
}
/// What is deployed where, from a screenshot of a releases dashboard. The picture goes to Claude and is not kept.
async fn environments_read(State(s): S, Json(r): Json<PictureReq>) -> ApiResult {
    let cfg = s.cfg();
    s.job.lock().unwrap().note("environments", "info", "Claude is reading a screenshot of a releases dashboard");
    let result = tokio::task::spawn_blocking(move || deployed::read(&cfg, &r.media_type, &r.data)).await?;
    let (level, line) = match &result {
        Ok(v) => ("ok", format!("{} deployed stages read", v["rows"].as_array().map_or(0, Vec::len))),
        Err(e) => ("error", format!("reading the screenshot failed: {e:#}")),
    };
    s.job.lock().unwrap().note("environments", level, &line);
    Ok(Json(result?))
}

#[derive(Deserialize)]
struct MatchReq {
    path: String,
    remote: Option<String>,
    releases: Vec<deployed::Ask>,
}
/// The commits those releases were made from.
async fn environments_match(Json(r): Json<MatchReq>) -> ApiResult {
    let find = move || deployed::matches(&config::expand(&r.path), r.remote.as_deref(), &r.releases);
    Ok(Json(tokio::task::spawn_blocking(find).await??))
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
        let on_disk = read_config(&path)?;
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
        // The first save makes the file, and maybe its folder.
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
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
    s.job.lock().unwrap().note("settings", "ok", "atlas.toml saved and in force");
    v["indexing"] = json!(spawn_index(s.clone(), false));
    if v["url"].is_string() {
        // Answer first, then move: the page follows to the new port.
        let st = s.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            st.rebind.notify_one();
        });
    }
    Ok(Json(v))
}

// --- setup ---

/// The git repositories on this machine, and which of them Atlas reads already.
async fn setup_find(State(s): S) -> ApiResult {
    let cfg = s.cfg();
    let v = tokio::task::spawn_blocking(move || {
        let (found, cut) = discover::search(&discover::roots(), &discover::LIMITS);
        let known: Vec<PathBuf> = cfg.repos.iter().filter_map(|r| r.path.canonicalize().ok()).collect();
        let repos: Vec<Value> = found
            .iter()
            .map(|f| {
                let added = f.path.canonicalize().is_ok_and(|p| known.contains(&p));
                json!({ "name": f.name, "path": f.path.to_string_lossy(), "host": f.host, "used": f.used, "added": added })
            })
            .collect();
        json!({ "repos": repos, "cut": cut })
    })
    .await?;
    Ok(Json(v))
}

#[derive(Deserialize)]
struct InspectReq {
    path: String,
}
async fn setup_inspect(Json(r): Json<InspectReq>) -> ApiResult {
    Ok(Json(tokio::task::spawn_blocking(move || setup::inspect(&r.path)).await??))
}

#[derive(Deserialize)]
struct DraftReq {
    /// The atlas.toml to add to; empty for a new one.
    text: String,
    repos: Vec<setup::Choice>,
    since: Option<String>,
}
/// atlas.toml with the chosen repositories in it. Nothing is written: the page saves it like any other draft.
async fn setup_draft(State(s): S, Json(r): Json<DraftReq>) -> ApiResult {
    let path = cfg_path(&s)?;
    let v = tokio::task::spawn_blocking(move || -> Result<Value> {
        let text = setup::draft(&r.text, &r.repos, r.since.as_deref())?;
        let check = settings::check(&text, &path);
        Ok(json!({ "text": text, "check": check }))
    })
    .await??;
    Ok(Json(v))
}

/// Adds `atlas mcp` to Claude Code, for every project of this user.
async fn setup_claude(State(s): S) -> ApiResult {
    let path = cfg_path(&s)?;
    let bin = enrich::claude_bin(&s.cfg()).ok_or_else(|| anyhow!("Claude Code was not found on this computer"))?;
    // The command line, also when the app asks: that is where the MCP server is.
    let exe = update::sibling(update::CLI)?;
    if !exe.exists() {
        return Err(anyhow!("{} is missing: install Atlas again", exe.display()).into());
    }
    let new = tokio::task::spawn_blocking(move || setup::connect_claude(&bin, &exe, &path)).await??;
    s.job.lock().unwrap().note(
        "setup",
        "ok",
        if new { "Claude Code can ask Atlas now" } else { "Claude Code already had an atlas server" },
    );
    Ok(Json(json!({ "new": new })))
}

// --- the desktop app ---

/// The system's folder dialog. The path is null when it was cancelled.
async fn app_folder(State(s): S) -> ApiResult {
    if !s.host.is_app() {
        return Err(anyhow!("only the Atlas app can open a folder dialog").into());
    }
    let path = tokio::task::spawn_blocking(move || s.host.pick_folder()).await?;
    Ok(Json(json!({ "path": path.map(|p| p.to_string_lossy().into_owned()) })))
}

#[derive(Deserialize)]
struct UnsavedReq {
    unsaved: bool,
}
async fn app_unsaved(State(s): S, Json(r): Json<UnsavedReq>) -> ApiResult {
    s.set_unsaved(r.unsaved);
    Ok(Json(json!({})))
}
