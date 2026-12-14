//! The web UI's HTTP layer, called in-process through the router: assets, every API route, and the job guard.

use super::{Fixture, fixture};
use crate::web::{self, AppState, Job};
use crate::{db, index};
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

fn app(name: &str) -> (Fixture, Arc<AppState>, Router) {
    let f = fixture(name);
    let mut conn = db::open(&f.cfg.db).unwrap();
    index::index_repo(&mut conn, &f.cfg.repos[0], &f.cfg.since, false).unwrap();
    let state = Arc::new(AppState { cfg: f.cfg.clone(), conn: Mutex::new(conn), job: Mutex::new(Job::default()) });
    let router = web::router(state.clone());
    (f, state, router)
}

struct Reply {
    status: StatusCode,
    content_type: String,
    body: Vec<u8>,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&self.body)))
    }
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).to_string()
    }
}

async fn send(app: &Router, method: &str, uri: &str, body: &str) -> Reply {
    let req = Request::builder().method(method).uri(uri).body(Body::from(body.to_string())).unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let content_type =
        res.headers().get(header::CONTENT_TYPE).map(|v| v.to_str().unwrap().to_string()).unwrap_or_default();
    let body = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap().to_vec();
    Reply { status, content_type, body }
}

async fn get(app: &Router, uri: &str) -> Reply {
    send(app, "GET", uri, "").await
}

#[tokio::test]
async fn serves_the_embedded_ui() {
    let (_f, _s, app) = app("web-assets");
    let page = get(&app, "/").await;
    assert_eq!(page.status, StatusCode::OK);
    assert_eq!(page.content_type, "text/html; charset=utf-8");
    assert!(page.text().contains("<title>Atlas</title>"));

    let js = get(&app, "/assets/app.js").await;
    assert_eq!(js.status, StatusCode::OK);
    assert_eq!(js.content_type, "text/javascript; charset=utf-8");
    let css = get(&app, "/assets/style.css").await;
    assert_eq!(css.content_type, "text/css; charset=utf-8");

    assert_eq!(get(&app, "/assets/missing.js").await.status, StatusCode::NOT_FOUND);
    assert_eq!(get(&app, "/nowhere").await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn api_routes_answer_with_json() {
    let (_f, _s, app) = app("web-api");

    let repos = get(&app, "/api/repos").await;
    assert_eq!(repos.status, StatusCode::OK);
    assert_eq!(repos.content_type, "application/json");
    assert_eq!(repos.json()[0]["name"], "demo");

    let hits = get(&app, "/api/search?q=watermark%20pdf&repo=&limit=5").await.json();
    assert_eq!(hits[0]["key"], "wi:123456");
    let id = hits[0]["id"].as_i64().unwrap();

    let change = get(&app, &format!("/api/change/{id}")).await;
    assert_eq!(change.status, StatusCode::OK);
    assert_eq!(change.json()["key"], "wi:123456");

    let m = get(&app, "/api/matrix?repo=demo&q=%20").await.json();
    assert_eq!(m["branches"], json!(["main", "release", "PROD"]));
    assert_eq!(m["rows"].as_array().unwrap().len(), 6, "a blank filter is no filter");
    let missing = get(&app, "/api/matrix?repo=demo&missing=true").await.json();
    assert!(missing["rows"].as_array().unwrap().len() < 6, "{missing}");

    let cmp = get(&app, "/api/compare?repo=demo&source=main&destination=release").await.json();
    assert_eq!(cmp["missing"][0]["subject"], "feat: export submissions to excel");

    let excel = get(&app, "/api/search?q=excel").await.json()[0]["id"].as_i64().unwrap();
    let plan = get(&app, &format!("/api/port?id={excel}&branch=release")).await.json();
    assert_eq!(plan["branch"], "release");
    assert_eq!(plan["commits"].as_array().unwrap().len(), 1);

    let status = get(&app, "/api/status").await.json();
    assert_eq!(status["job"]["running"], false);
    assert_eq!(status["enrich_pending"], 6);
    assert!(status["claude"].is_boolean());
}

#[tokio::test]
async fn bad_requests_get_a_json_error() {
    let (_f, _s, app) = app("web-errors");
    let r = get(&app, "/api/compare?repo=nope&source=main&destination=release").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.json()["error"].as_str().unwrap().contains("nope"), "{}", r.text());

    let r = get(&app, "/api/change/999999").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.json()["error"].is_string());

    // Missing or mistyped query parameters are rejected by the extractor.
    assert_eq!(get(&app, "/api/search").await.status, StatusCode::BAD_REQUEST);
    assert_eq!(get(&app, "/api/port?id=x&branch=release").await.status, StatusCode::BAD_REQUEST);
    assert_eq!(send(&app, "GET", "/api/import?repo=demo", "").await.status, StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test]
async fn import_adds_titles_and_respects_running_jobs() {
    let (_f, state, app) = app("web-import");
    let csv = "ID,Work Item Type,Title,State\n234567,Bug,Voting remarks disappear for proxies,Closed\n";

    let r = send(&app, "POST", "/api/import?repo=demo", csv).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json(), json!({ "imported": 1 }));
    let job = get(&app, "/api/status").await.json()["job"].clone();
    assert_eq!(job["running"], false);
    assert_eq!(job["message"], "1 work item titles imported");
    let hits = get(&app, "/api/search?q=voting%20remarks").await.json();
    assert_eq!(hits[0]["key"], "wi:234567");

    let r = send(&app, "POST", "/api/import?repo=elsewhere", csv).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.json()["error"].as_str().unwrap().contains("unknown repo elsewhere"));
    assert!(!state.job.lock().unwrap().running, "a failed import frees the job slot");

    // While a job runs, nothing else starts.
    *state.job.lock().unwrap() = Job { running: true, kind: "index".into(), message: "indexing demo".into() };
    let r = send(&app, "POST", "/api/import?repo=demo", csv).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.json()["error"].as_str().unwrap().contains("a job is running (index)"));
    let r = send(&app, "POST", "/api/index?fetch=false", "").await.json();
    assert_eq!(r["started"], false);
    let r = send(&app, "POST", "/api/enrich?limit=5", "").await.json();
    assert_eq!(r["started"], false);
    assert_eq!(state.job.lock().unwrap().kind, "index", "the running job is left alone");
}
