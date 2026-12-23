//! The web UI's HTTP layer, called in-process through the router: assets, every API route, and the job guard.

use super::{Fixture, indexed};
use crate::web::{self, AppState, Job};
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use std::sync::Arc;
use tower::ServiceExt;

fn app(name: &str) -> (Fixture, Arc<AppState>, Router) {
    let (f, conn) = indexed(name);
    let state = Arc::new(AppState::new(f.cfg.clone(), Some(f.root.join("atlas.toml")), conn));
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

/// A request as the Atlas page sends it: changes carry the X-Atlas header.
async fn send(app: &Router, method: &str, uri: &str, body: &str) -> Reply {
    let mut req = Request::builder().method(method).uri(uri);
    if method != "GET" {
        req = req.header("x-atlas", "1");
    }
    if body.starts_with('{') {
        req = req.header(header::CONTENT_TYPE, "application/json");
    }
    raw(app, req.body(Body::from(body.to_string())).unwrap()).await
}

async fn raw(app: &Router, req: Request<Body>) -> Reply {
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
    assert!(
        page.text().contains(&format!(">{}</a>", env!("CARGO_PKG_VERSION"))),
        "the header shows the running version"
    );
    assert!(!page.text().contains("{{version}}"));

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

    // Filters: by status on a branch, with no text; a bad one is a 400.
    let gap = get(&app, "/api/search?q=&repo=demo&has=gap%40release").await.json();
    assert_eq!(gap.as_array().unwrap().len(), 1, "{gap}");
    assert_eq!(gap[0]["title"], "feat: export submissions to excel");
    let r = get(&app, "/api/search?q=&has=lost%40release").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.json()["error"].as_str().unwrap().contains("unknown status"));
    let m = get(&app, "/api/matrix?repo=demo&has=missing%40main&variant=hide").await.json();
    assert_eq!(m["total"], 1);
    let facets = get(&app, "/api/facets?repo=demo").await.json();
    assert_eq!(facets["authors"][0], "Test");

    let status = get(&app, "/api/status").await.json();
    assert_eq!(status["job"]["running"], false);
    assert_eq!(status["enrich_pending"], 6);
    assert!(status["claude"].is_boolean());
    assert_eq!(status["version"], env!("CARGO_PKG_VERSION"));
    assert!(status["update"]["available"].is_null(), "the fixture's server has not checked");

    // Nothing to install until the daily check has found a release.
    let r = send(&app, "POST", "/api/update", "").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.json()["error"].as_str().unwrap().contains("no newer release"), "{}", r.text());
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
    assert!(state.job.lock().unwrap().start("index", "indexing demo"));
    let r = send(&app, "POST", "/api/import?repo=demo", csv).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.json()["error"].as_str().unwrap().contains("a job is running (index)"));
    assert!(state.job.lock().unwrap().log.back().unwrap().message.contains("import refused"), "a refusal is logged");
    let r = send(&app, "POST", "/api/index?fetch=false", "").await.json();
    assert_eq!(r["started"], false);
    let r = send(&app, "POST", "/api/enrich?limit=5", "").await.json();
    assert_eq!(r["started"], false);
    assert_eq!(state.job.lock().unwrap().kind, "index", "the running job is left alone");
}

#[tokio::test]
async fn restart_never_cuts_a_job_short() {
    let (_f, state, app) = app("web-restart");
    assert!(state.job.lock().unwrap().start("enrich", "describing"));
    let r = send(&app, "POST", "/api/restart", "").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.json()["error"].as_str().unwrap().contains("a job is running (enrich)"), "{}", r.text());
    state.job.lock().unwrap().finish(Ok("done".into()));

    state.update.lock().unwrap().running = true;
    assert_eq!(send(&app, "POST", "/api/restart", "").await.status, StatusCode::BAD_REQUEST);
    state.update.lock().unwrap().running = false;

    let r = send(&app, "POST", "/api/restart", "").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let ended = tokio::time::timeout(std::time::Duration::from_secs(5), state.restart.notified()).await;
    assert!(ended.is_ok(), "serve is told to end");
}

#[tokio::test]
async fn only_the_atlas_page_may_use_the_api() {
    let (_f, _s, app) = app("web-guard");
    let req = |method: &str, headers: &[(&str, &str)]| {
        let mut r = Request::builder().method(method).uri("/api/index?fetch=false");
        for (k, v) in headers {
            r = r.header(*k, *v);
        }
        r.body(Body::empty()).unwrap()
    };
    // Another page can send a POST, but not with a custom header (that needs a CORS preflight).
    assert_eq!(raw(&app, req("POST", &[])).await.status, StatusCode::FORBIDDEN);
    let r = raw(&app, req("POST", &[("x-atlas", "1"), ("origin", "https://evil.example")])).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert!(r.json()["error"].as_str().unwrap().contains("only the Atlas page"));
    // A hostile name that resolves to 127.0.0.1 (DNS rebinding) is refused even for reads.
    let get_as = |host: &str| Request::builder().uri("/api/repos").header("host", host).body(Body::empty()).unwrap();
    assert_eq!(raw(&app, get_as("evil.example:4377")).await.status, StatusCode::FORBIDDEN);
    assert_eq!(raw(&app, get_as("localhost.evil.example")).await.status, StatusCode::FORBIDDEN);
    for host in ["127.0.0.1:4377", "localhost:4377", "[::1]:4377"] {
        assert_eq!(raw(&app, get_as(host)).await.status, StatusCode::OK, "{host}");
    }
    let ok = req("POST", &[("x-atlas", "1"), ("origin", "http://127.0.0.1:4377"), ("host", "127.0.0.1:4377")]);
    assert_eq!(raw(&app, ok).await.status, StatusCode::OK);
}

#[tokio::test]
async fn settings_save_puts_the_config_in_force() {
    let (f, state, app) = app("web-settings");
    let path = f.root.join("atlas.toml");
    let s = get(&app, "/api/settings").await.json();
    let base = s["text"].as_str().unwrap().to_string();
    assert_eq!(s["check"]["ok"], true);
    assert_eq!(s["check"]["repos"][0]["name"], "demo");

    // A visual edit returns the new text, checked; nothing is written yet.
    let body =
        json!({ "text": base, "edit": { "op": "add_environment", "repo": 0, "name": "UAT", "git_ref": "main" } });
    let e = send(&app, "POST", "/api/settings/edit", &body.to_string()).await;
    assert_eq!(e.status, StatusCode::OK, "{}", e.text());
    let draft = e.json()["text"].as_str().unwrap().to_string();
    assert!(draft.contains("name = \"UAT\""));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), base);

    // Saving over a file that changed meanwhile is refused.
    let stale = json!({ "text": draft, "base": "since = \"1 day ago\"" });
    let r = send(&app, "POST", "/api/settings", &stale.to_string()).await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text());

    // A broken draft is refused and the file is left alone.
    let broken = json!({ "text": "[[repo]\n", "base": base });
    assert_eq!(send(&app, "POST", "/api/settings", &broken.to_string()).await.status, StatusCode::BAD_REQUEST);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), base);

    // A good one is written and in force at once, and the index catches up.
    while state.job.lock().unwrap().running {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let r = send(&app, "POST", "/api/settings", &json!({ "text": draft, "base": base }).to_string()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = r.json();
    assert_eq!(r["saved"], true);
    assert_eq!(r["indexing"], true);
    assert!(r["url"].is_null(), "same port");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), draft);
    let envs: Vec<String> = state.cfg().repos[0].environments.iter().map(|e| e.name.clone()).collect();
    assert_eq!(envs, ["PROD", "UAT"]);

    let check = send(&app, "POST", "/api/settings/check", &json!({ "text": "x = " }).to_string()).await.json();
    assert_eq!(check["ok"], false);
    let rel = json!({ "path": f.repo.to_string_lossy(), "a": "main", "b": "main" });
    assert_eq!(send(&app, "POST", "/api/settings/relation", &rel.to_string()).await.json()["verdict"], "same");
}

#[tokio::test]
async fn releases_of_a_screenshot_are_matched_to_commits() {
    let (f, _s, app) = app("web-deployed");
    let body = json!({ "path": f.repo.to_string_lossy(), "remote": null, "releases": [
        { "branch": "main", "created": "2090-01-01T00:00:00", "commit": "" },
        { "branch": "nope", "created": "2090-01-01T00:00:00", "commit": "" },
    ] });
    let r = send(&app, "POST", "/api/environments/match", &body.to_string()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["found"][0]["subject"], "chore: wire token refresh");
    assert!(r.json()["found"][1]["error"].as_str().unwrap().contains("nope is not in git"));

    // Only pictures go to Claude.
    let body = json!({ "media_type": "text/html", "data": "" });
    let r = send(&app, "POST", "/api/environments/read", &body.to_string()).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    assert!(r.json()["error"].as_str().unwrap().contains("not a PNG"));
}

#[test]
fn the_job_log_keeps_steps_and_outcomes_and_is_capped() {
    let mut job = Job::default();
    assert!(job.start("index", "fetching"));
    assert!(!job.start("enrich", "starting"), "one job at a time");
    job.step("indexing demo");
    job.note("index", "error", "environment PROD does not resolve");
    assert_eq!(job.message, "indexing demo");
    job.finish(Ok("demo: 2 branches".into()));
    assert!(!job.running && job.ok && job.ended >= job.started);
    assert_eq!(job.message, "demo: 2 branches");
    let levels: Vec<_> = job.log.iter().map(|l| (l.kind.as_str(), l.level)).collect();
    assert_eq!(levels, [("index", "info"), ("index", "info"), ("index", "error"), ("index", "ok")]);
    assert!(job.log.back().unwrap().message.starts_with("demo: 2 branches ("), "the outcome says how long it took");
    job.note("index", "info", "same line");
    job.running = true;
    job.finish(Ok("same line".into()));
    assert!(
        job.log.back().unwrap().message.starts_with("done ("),
        "an outcome that repeats the last line is not logged twice"
    );

    assert!(job.start("enrich", "starting"));
    job.finish(Err("enrich failed: no claude".into()));
    assert!(!job.ok);
    assert_eq!(job.log.back().unwrap().level, "error");

    for i in 0..Job::LOG_CAP + 10 {
        job.note("settings", "info", &format!("line {i}"));
    }
    assert_eq!(job.log.len(), Job::LOG_CAP);
    assert_eq!(job.log.back().unwrap().message, format!("line {}", Job::LOG_CAP + 9));
}
