use crate::config::Config;
use crate::{db, enrich, index, query};
use anyhow::Result;
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use rusqlite::Connection;
use rust_embed::RustEmbed;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

#[derive(RustEmbed)]
#[folder = "web/"]
struct Assets;

pub struct AppState {
    pub cfg: Config,
    pub conn: Mutex<Connection>,
    pub job: Mutex<Job>,
}

#[derive(Default, Clone, serde::Serialize)]
pub struct Job {
    pub running: bool,
    pub kind: String,
    pub message: String,
}

type S = State<Arc<AppState>>;

struct ApiError(anyhow::Error);
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (StatusCode::BAD_REQUEST, Json(json!({ "error": format!("{:#}", self.0) }))).into_response()
    }
}
impl<E: Into<anyhow::Error>> From<E> for ApiError {
    fn from(e: E) -> Self {
        ApiError(e.into())
    }
}
type ApiResult = Result<Json<Value>, ApiError>;

pub async fn serve(cfg: Config, conn: Connection, open: bool) -> Result<()> {
    let port = cfg.port;
    let state = Arc::new(AppState { cfg, conn: Mutex::new(conn), job: Mutex::new(Job::default()) });
    let app = Router::new()
        .route("/", get(|| async { asset("index.html") }))
        .route("/assets/{*path}", get(|Path(p): Path<String>| async move { asset(&p) }))
        .route("/api/repos", get(repos))
        .route("/api/search", get(search))
        .route("/api/change/{id}", get(change))
        .route("/api/matrix", get(matrix))
        .route("/api/compare", get(compare))
        .route("/api/status", get(status))
        .route("/api/index", post(start_index))
        .route("/api/enrich", post(start_enrich))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    let url = format!("http://127.0.0.1:{port}");
    eprintln!("atlas: {url}");
    if open {
        let _ = open_browser(&url);
    }
    // Pick up branches that moved since the last run, without fetching.
    spawn_index(state, false);
    axum::serve(listener, app).with_graceful_shutdown(async { let _ = tokio::signal::ctrl_c().await; }).await?;
    Ok(())
}

fn open_browser(url: &str) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        std::process::Command::new("cmd").args(["/C", "start", "", url]).spawn().map(|_| ())
    }
    #[cfg(not(windows))]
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
    Ok(Json(query::repos(&conn, &s.cfg)?))
}

#[derive(Deserialize)]
struct SearchQ {
    q: String,
    repo: Option<String>,
    limit: Option<usize>,
}
async fn search(State(s): S, Query(q): Query<SearchQ>) -> ApiResult {
    let conn = s.conn.lock().unwrap();
    Ok(Json(query::search(&conn, &s.cfg, &q.q, q.repo.as_deref().filter(|r| !r.is_empty()), q.limit.unwrap_or(30))?))
}

async fn change(State(s): S, Path(id): Path<i64>) -> ApiResult {
    let conn = s.conn.lock().unwrap();
    Ok(Json(query::change(&conn, &s.cfg, id)?))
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
    Ok(Json(query::matrix(&conn, &s.cfg, &q.repo, q.missing.unwrap_or(false), filter, q.limit.unwrap_or(300))?))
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
        query::compare(&conn, &s2.cfg, &q.repo, &q.source, &q.destination)
    })
    .await??;
    Ok(Json(v))
}

async fn status(State(s): S) -> ApiResult {
    let job = s.job.lock().unwrap().clone();
    let pending = enrich::pending_count(&s.conn.lock().unwrap()).unwrap_or(0);
    Ok(Json(json!({ "job": job, "enrich_pending": pending, "claude": enrich::claude_bin(&s.cfg).is_some() })))
}

#[derive(Deserialize)]
struct IndexQ {
    fetch: Option<bool>,
}
async fn start_index(State(s): S, Query(q): Query<IndexQ>) -> ApiResult {
    if s.job.lock().unwrap().running {
        return Ok(Json(json!({ "started": false, "reason": "a job is already running" })));
    }
    spawn_index(s.clone(), q.fetch.unwrap_or(false));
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
        let result = db::open(&st.cfg.db).and_then(|conn| {
            enrich::run(&conn, &st.cfg, limit, |done, _| {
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

fn spawn_index(st: Arc<AppState>, fetch: bool) {
    {
        let mut job = st.job.lock().unwrap();
        if job.running {
            return;
        }
        *job = Job { running: true, kind: "index".into(), message: if fetch { "fetching".into() } else { "indexing".into() } };
    }
    tokio::task::spawn_blocking(move || {
        let mut msgs = Vec::new();
        let result: Result<()> = (|| {
            let mut conn = db::open(&st.cfg.db)?;
            for repo in &st.cfg.repos {
                st.job.lock().unwrap().message = format!("indexing {}", repo.name);
                let s = index::index_repo(&mut conn, repo, &st.cfg.since, fetch)?;
                msgs.push(format!("{}: {} branches ({} moved), {} new commits, {} changes", repo.name, s.branches, s.branches_changed, s.new_commits, s.changes));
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
}
