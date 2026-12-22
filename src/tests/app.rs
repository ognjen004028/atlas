//! What the desktop app needs from the library: its memory, which config it opens, links, and the parts of the page and
//! the API that only it has.

use super::{fixture, temp_dir};
use crate::app::{self, Memory};
use crate::config::OnClose;
use crate::web::{self, AppState, Host};
use crate::{db, settings, update};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use std::path::PathBuf;
use std::sync::Arc;
use tower::ServiceExt;

#[test]
fn memory_survives_a_restart_and_anything_unreadable() {
    let path = temp_dir("app-memory").join("new").join("app.json");
    assert_eq!(Memory::load(&path), Memory::default(), "nothing there yet");
    let m = Memory { config: Some("x/atlas.toml".into()), shortcuts: true, told_tray: false };
    m.save(&path).unwrap();
    assert_eq!(Memory::load(&path), m);
    std::fs::write(&path, r#"{"shortcuts": true, "from_a_later_version": 1}"#).unwrap();
    assert!(Memory::load(&path).shortcuts);
    std::fs::write(&path, "{").unwrap();
    assert_eq!(Memory::load(&path), Memory::default());
}

#[test]
fn the_app_opens_the_config_it_was_last_given() {
    let dir = temp_dir("app-config");
    let file = dir.join("atlas.toml");
    let given = Memory { config: Some(file.clone()), ..Memory::default() };
    assert_ne!(app::config_path(&given), file, "gone since: not a reason to set up a new one there");
    assert!(app::named_config(&file.to_string_lossy()).unwrap_err().to_string().contains("there is no file"));
    std::fs::write(&file, "").unwrap();
    assert_eq!(app::config_path(&given), file);
    assert_eq!(app::named_config(&file.to_string_lossy()).unwrap(), file);
}

#[test]
fn only_web_pages_open_in_the_browser() {
    assert!(app::opens_in_browser("https://github.com/me/repo/commit/abc"));
    assert!(app::opens_in_browser("HTTP://tracker/1"));
    for url in ["file:///C:/Windows/System32/calc.exe", "ms-settings:", r"C:\x.exe", "javascript:alert(1)", ""] {
        assert!(!app::opens_in_browser(url), "{url}");
    }
}

#[test]
fn an_update_brings_both_programs_and_adds_one_that_is_missing() {
    let dir = temp_dir("app-programs");
    let (cli, desktop) = (update::file_name(update::CLI), update::file_name(update::APP));
    std::fs::write(dir.join(&cli), "cli").unwrap();
    assert_eq!(update::programs(&dir), [(cli.clone(), dir.join(&cli))], "a release without the app");
    std::fs::write(dir.join(&desktop), "app").unwrap();
    let names: Vec<String> = update::programs(&dir).into_iter().map(|(n, _)| n).collect();
    assert_eq!(names, [desktop.clone(), cli]);

    let to = temp_dir("app-programs-to").join(&desktop);
    update::replace(&to, &dir.join(&desktop)).unwrap();
    assert_eq!(std::fs::read_to_string(&to).unwrap(), "app");
    let files = || std::fs::read_dir(to.parent().unwrap()).unwrap().count();
    assert_eq!(files(), 1, "nothing set aside or left over");

    // Either program clears what an update set aside for both: some people only ever start one.
    std::fs::write(to.with_file_name(format!("{}.1.old", update::file_name(update::CLI))), "").unwrap();
    std::fs::write(to.with_file_name(format!("{}.2.old", update::file_name(update::APP))), "").unwrap();
    update::clean_up(&to);
    assert_eq!(files(), 1);
}

#[test]
fn closing_the_window_is_a_setting() {
    let text = "# mine\nport = 4377 # here\n\n[[repo]]\nname = \"a\"\npath = \".\"\nbranches = [\"^main$\"]\n";
    let edit = |text: &str, value| settings::apply(text, &settings::Edit::OnClose { value }).unwrap();
    let quit = edit(text, OnClose::Quit);
    assert_eq!(quit, text.replace("# here\n", "# here\non_close = \"quit\"\n"));
    assert_eq!(edit(&quit, OnClose::Tray), quit.replace("\"quit\"", "\"tray\""));

    let path = PathBuf::from("atlas.toml");
    assert_eq!(settings::check(text, &path)["on_close"], "tray");
    assert_eq!(settings::check(&quit, &path)["on_close"], "quit");
    let wrong = settings::check("on_close = \"hide\"\n", &path);
    assert_eq!(wrong["ok"], false);
    assert_eq!(wrong["error"]["line"], 1, "{wrong}");
}

/// An app that picks the same folder every time.
struct App;
impl Host for App {
    fn is_app(&self) -> bool {
        true
    }
    fn pick_folder(&self) -> Option<PathBuf> {
        Some("picked".into())
    }
}

async fn call(state: &Arc<AppState>, method: &str, uri: &str, body: &str) -> (StatusCode, String) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("x-atlas", "1")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let res = web::router(state.clone()).oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

#[tokio::test]
async fn the_page_has_the_apps_extras_only_in_the_app() {
    let f = fixture("app-web");
    let new = || AppState::new(f.cfg.clone(), Some(f.root.join("atlas.toml")), db::open(&f.cfg.db).unwrap());
    let served = Arc::new(new());
    let hosted = Arc::new(new().hosted(Arc::new(App)));

    assert!(call(&served, "GET", "/", "").await.1.contains(r#"<body class="">"#));
    assert!(call(&hosted, "GET", "/", "").await.1.contains(r#"<body class=" app">"#));
    assert_eq!(call(&served, "POST", "/api/app/folder", "").await.0, StatusCode::BAD_REQUEST);
    assert_eq!(call(&hosted, "POST", "/api/app/folder", "").await.1, r#"{"path":"picked"}"#);

    assert!(!hosted.unsaved());
    call(&hosted, "POST", "/api/app/unsaved", r#"{"unsaved":true}"#).await;
    assert!(hosted.unsaved());

    assert!(hosted.may_restart().is_ok());
    hosted.job.lock().unwrap().start("index", "indexing");
    assert!(hosted.may_restart().unwrap_err().to_string().contains("a job is running (index)"));
}
