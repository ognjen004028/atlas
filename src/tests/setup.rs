//! First-run setup: finding repositories, suggesting branches, patterns that also match later releases, links from the
//! git remote, and the atlas.toml that comes out, which never replaces one that is there.

use super::{fixture, git, temp_dir};
use crate::config::{self, Problem, RawConfig};
use crate::web::{self, AppState};
use crate::{db, discover, remote, settings, setup};
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

fn owned(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| n.to_string()).collect()
}

/// The names of `all` that a pattern matches.
fn matched<'a>(patterns: &[String], all: &[&'a str]) -> Vec<&'a str> {
    let res: Vec<regex::Regex> = patterns.iter().map(|p| regex::Regex::new(p).unwrap()).collect();
    all.iter().filter(|n| res.iter().any(|re| re.is_match(n))).copied().collect()
}

#[test]
fn links_come_from_the_remote_without_its_credentials() {
    let azure = "https://dev.azure.com/org/My%20Project";
    for url in [
        "https://dev.azure.com/org/My%20Project/_git/app",
        "https://someone@dev.azure.com/org/My%20Project/_git/app",
        "https://someone:s3cret@dev.azure.com/org/My Project/_git/app/",
        "https://org.visualstudio.com/My%20Project/_git/app",
        "https://org.visualstudio.com/DefaultCollection/My%20Project/_git/_optimized/app",
        "git@ssh.dev.azure.com:v3/org/My%20Project/app",
        "ssh://git@ssh.dev.azure.com/v3/org/My%20Project/app",
        "org@vs-ssh.visualstudio.com:v3/org/My%20Project/app",
    ] {
        let l = remote::links(url).unwrap_or_else(|| panic!("no links for {url}"));
        assert_eq!(l.commit_url, format!("{azure}/_git/app/commit/{{sha}}"), "{url}");
        assert_eq!(l.pr_url, format!("{azure}/_git/app/pullrequest/{{id}}"), "{url}");
        assert_eq!(l.work_item_url, format!("{azure}/_workitems/edit/{{id}}"), "{url}");
        assert_eq!(remote::host(url).as_deref(), Some("Azure DevOps"));
    }
    // A repository with its project's name may leave the project out.
    let l = remote::links("https://dev.azure.com/org/_git/app").unwrap();
    assert_eq!(l.work_item_url, "https://dev.azure.com/org/app/_workitems/edit/{id}");

    for url in [
        "https://github.com/me/app.git",
        "https://x-access-token:ghp_s3cret@github.com/me/app",
        "git@github.com:me/app.git",
        "ssh://git@ssh.github.com:443/me/app.git",
    ] {
        let l = remote::links(url).unwrap_or_else(|| panic!("no links for {url}"));
        assert_eq!(l.commit_url, "https://github.com/me/app/commit/{sha}", "{url}");
        assert_eq!(l.pr_url, "https://github.com/me/app/pull/{id}");
        assert_eq!(remote::host(url).as_deref(), Some("GitHub"));
    }
    // Nothing from a remote may add a placeholder or end the link early.
    let l = remote::links("https://github.com/me/a{id}\"b").unwrap();
    assert_eq!(l.commit_url, "https://github.com/me/a%7Bid%7D%22b/commit/{sha}");

    assert_eq!(remote::links("https://git.example.com/me/app.git"), None);
    assert_eq!(remote::host("https://me:s3cret@git.example.com:8443/me/app.git").as_deref(), Some("git.example.com"));
    for local in ["C:\\src\\app", "C:/src/app", "../app", "/srv/git/app.git", "file:///srv/git/app.git", ""] {
        assert_eq!(remote::host(local), None, "{local}");
    }
}

#[test]
fn patterns_match_what_was_chosen_and_later_releases() {
    let all = [
        "origin/main",
        "origin/release/release-4",
        "origin/release/release-5",
        "origin/release/release-5-variant",
        "origin/release/release-6",
        "origin/release/release-9",
        "origin/feature/release-9",
    ];
    let later = ["origin/release/release-10", "origin/release/release-23", "origin/release/release-104"];
    let refs = owned(&all);

    // Exactly the chosen ones, however they are picked.
    let chosen = ["origin/main", "origin/release/release-4", "origin/release/release-9"];
    let p = setup::patterns(&refs, &owned(&chosen), false);
    assert_eq!(p, ["^origin/main$", "^origin/release/release-4$", "^origin/release/release-9$"]);
    assert_eq!(matched(&p, &later), [""; 0]);

    // Following: the newest run of chosen ones and up is one readable pattern, older ones stay as they are.
    let p = setup::patterns(&refs, &owned(&chosen), true);
    assert_eq!(p, ["^origin/main$", r"^origin/release/release-(9|\d{2,})$", "^origin/release/release-4$"]);
    assert_eq!(matched(&p, &all), chosen);
    assert_eq!(matched(&p, &later), later);
    let run = ["origin/release/release-6", "origin/release/release-9"];
    let p = setup::patterns(&refs, &owned(&run), true);
    assert_eq!(p, [r"^origin/release/release-([6-9]|\d{2,})$"]);

    // Without the newest one, only what comes after it is followed.
    let p = setup::patterns(&refs, &owned(&["origin/release/release-6"]), true);
    assert_eq!(matched(&p, &all), ["origin/release/release-6"]);
    assert_eq!(matched(&p, &later), later);

    // No release chosen, nothing to follow.
    assert_eq!(setup::patterns(&refs, &owned(&["origin/main"]), true), ["^origin/main$"]);
}

#[test]
fn followed_versions_are_exact_at_any_length() {
    // A run that starts at `from` matches every number from there up and none below.
    for from in [1u64, 6, 9, 10, 36, 99, 100, 109, 990, 2024] {
        let name = |n: u64| format!("r{n}");
        let p = setup::patterns(&[name(from)], &[name(from)], true);
        let re = regex::Regex::new(&p[0]).unwrap();
        for n in (0..=1200).chain([2023, 2024, 2025, 2100, 9999, 10_000, 123_456]) {
            assert_eq!(re.is_match(&name(n)), n >= from, "{n} from {from}: {}", p[0]);
        }
    }
    // Versions with several parts, zero-padded ones and a trailing .x.
    let refs =
        ["origin/release/2024.09", "origin/release/2024.10", "origin/release/2024.10.1", "origin/release/2023.12"];
    let p = setup::patterns(&owned(&refs), &owned(&refs[..3]), true);
    assert_eq!(matched(&p, &refs), refs[..3], "{p:?}");
    let later =
        ["origin/release/2024.11", "origin/release/2025.01", "origin/release/2024.09.2", "origin/release/2030.1.1"];
    assert_eq!(matched(&p, &later), later, "{p:?}");
    assert_eq!(matched(&p, &["origin/release/2024.08", "origin/release/2019.12"]), [""; 0], "{p:?}");
    let p = setup::patterns(&owned(&["7.x"]), &owned(&["7.x"]), true);
    assert_eq!(p, [r"^7\.x$"], "a bare number is not known to be a release");
    let p = setup::patterns(&owned(&["origin/v7.x"]), &owned(&["origin/v7.x"]), true);
    assert_eq!(
        matched(&p, &["origin/v6.x", "origin/v7.x", "origin/v8.x", "origin/v8"]),
        ["origin/v7.x", "origin/v8.x"]
    );
}

#[test]
fn main_and_the_newest_releases_are_suggested() {
    const DAY: i64 = 86_400;
    let now = 1_000 * DAY;
    let origin = vec![("origin".to_string(), "x".to_string()), ("fork".to_string(), "y".to_string())];
    // Newest first, as git lists them.
    let refs: Vec<(String, i64)> = [
        ("origin/feature/login", 1),
        ("main", 2),
        ("origin/main", 2),
        ("origin/release/release-9", 3),
        ("fork/release/r7", 3),
        ("origin/release/release-10", 5),
        ("origin/release/release-9-variant", 6),
        ("origin/release/release-8", 90),
        ("origin/release/release-7", 400),
    ]
    .map(|(n, days)| (n.to_string(), now - days * DAY))
    .to_vec();
    let (sorted, chosen) = setup::suggest(refs.clone(), &origin, Some("origin/main"), now);
    let releases = ["origin/release/release-10", "origin/release/release-9", "origin/release/release-8"];
    assert_eq!(chosen[0], "origin/main");
    assert_eq!(chosen[1..], releases, "by number, not by date or by name");
    let sorted: Vec<&str> = sorted.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(sorted[..5], ["origin/main", releases[0], releases[1], releases[2], "origin/release/release-7"]);
    assert_eq!(sorted.last(), Some(&"main"), "local copies of remote branches come last");

    // Releases nobody has touched in years are offered, but not ticked.
    let (_, chosen) = setup::suggest(refs, &origin, Some("origin/main"), now + 3_000 * DAY);
    assert_eq!(chosen, ["origin/main"]);
    // Lines without a number, in a repository without a remote.
    let refs: Vec<(String, i64)> =
        ["main", "release/oslo", "fix/release/x", "stable"].map(|n| (n.to_string(), now)).to_vec();
    let (_, chosen) = setup::suggest(refs, &[], Some("main"), now);
    assert_eq!(chosen, ["main", "release/oslo", "stable"]);
}

#[test]
fn repositories_are_found_within_limits() {
    let root = temp_dir("discover");
    let repo = |path: &str, config: &str| {
        let git = root.join(path).join(".git");
        std::fs::create_dir_all(git.join("logs")).unwrap();
        std::fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(git.join("config"), config).unwrap();
    };
    repo(
        "src/app",
        "[core]\n\tbare = false\n[remote \"fork\"]\n\turl = git@gitlab.com:me/app.git\n[remote \"origin\"]\n\turl = https://t0ken@github.com/me/app.git\n\tfetch = +refs/heads/*\n",
    );
    repo("src/app/modules/inside", "");
    repo("src/team/api", "[remote \"origin\"]\n\turl = https://git.example.com/api\n");
    repo("node_modules/pkg", "");
    repo("AppData/tool", "");
    repo(".cache/tool", "");
    repo("a/b/c/d/deep", "");
    // Another checkout of a repository that is somewhere else.
    std::fs::create_dir_all(root.join("src/app-worktree")).unwrap();
    std::fs::write(root.join("src/app-worktree/.git"), "gitdir: ../app/.git/worktrees/x\n").unwrap();

    let limits = discover::Limits { depth: 3, time: Duration::from_secs(30), found: 10 };
    let (found, cut) = discover::search(&[root.clone(), root.join("src")], &limits);
    let mut names: Vec<(&str, Option<&str>)> = found.iter().map(|f| (f.name.as_str(), f.host.as_deref())).collect();
    names.sort();
    assert_eq!(names, [("api", Some("git.example.com")), ("app", Some("GitHub"))]);
    assert!(!cut && found.iter().all(|f| f.used > 0));

    let (found, cut) =
        discover::search(std::slice::from_ref(&root), &discover::Limits { depth: 5, found: 2, ..limits });
    assert_eq!((found.len(), cut), (2, true), "three are in reach");
    let (_, cut) = discover::search(std::slice::from_ref(&root), &discover::Limits { time: Duration::ZERO, ..limits });
    assert!(cut, "out of time");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_new_file_is_readable_and_an_old_one_keeps_its_layout() {
    let links = remote::links("https://github.com/me/app").unwrap();
    let text = settings::or_new("");
    let text = settings::set_key(&text, "since", "6 months ago").unwrap();
    let patterns = owned(&["^origin/main$", r"^origin/release/release-([6-9]|\d{2,})$"]);
    let text = settings::add_repo(&text, "app", "/src/app", &patterns, Some(&links)).unwrap();
    let text = settings::add_repo(&text, "app", "/other/app", &owned(&["^main$"]), None).unwrap();
    assert!(text.starts_with("# What Atlas reads."), "{text}");
    let rest = text.split_once("atlas.example.toml\n").unwrap().1;
    assert_eq!(
        rest,
        r#"since = "6 months ago"

[[repo]]
name = "app"
path = "/src/app"
branches = [
  '^origin/main$',
  '^origin/release/release-([6-9]|\d{2,})$',
]
commit_url = "https://github.com/me/app/commit/{sha}"
pr_url = "https://github.com/me/app/pull/{id}"
work_item_url = "https://github.com/me/app/issues/{id}"

[[repo]]
name = "app-2"
path = "/other/app"
branches = [
  '^main$',
]
"#
    );
    let raw: RawConfig = toml::from_str(&text).unwrap();
    assert_eq!(config::from_raw(raw, Path::new("atlas.toml")).unwrap().repos.len(), 2);

    // Into a file with environments and comments: after everything of the last repo.
    let old = "port = 5000 # mine\n\n# ours\n[[repo]]\nname = \"one\"\npath = \".\"\nbranches = ['a']\n\n[[repo.environment]]\nname = \"PROD\"\nref = \"a\"\n";
    let text = settings::add_repo(old, "two", "/two", &owned(&["b"]), None).unwrap();
    assert!(text.starts_with(old), "{text}");
    assert!(text[old.len()..].starts_with("\n[[repo]]\nname = \"two\""), "{text}");
    let text = settings::set_key(&text, "port", "5001").unwrap();
    assert!(text.starts_with("port = \"5001\" # mine\n"), "{text}");
    assert_eq!(settings::or_new(old), old);
}

#[test]
fn a_config_that_does_not_load_is_a_state_of_the_server() {
    let root = temp_dir("setup-config");
    let path = root.join("atlas.toml");
    let (cfg, error) = config::load_or_setup(&path);
    assert_eq!(cfg.problem, Some(Problem::Missing));
    assert!(error.is_none() && cfg.repos.is_empty());

    std::fs::write(&path, "port = 5123\n").unwrap();
    let (cfg, error) = config::load_or_setup(&path);
    assert_eq!((cfg.problem, cfg.port, error.is_none()), (Some(Problem::Missing), 5123, true));

    std::fs::write(&path, "port = 5123\n[[repo]]\nname = \"a\"\npath = \".\"\nbranches = ['(']\n").unwrap();
    let (cfg, error) = config::load_or_setup(&path);
    assert_eq!((cfg.problem, cfg.port), (Some(Problem::Broken), 5123), "the page comes up where it always does");
    assert!(format!("{:#}", error.unwrap()).contains("branch pattern ("));

    std::fs::write(&path, "[[repo\n").unwrap();
    let (cfg, error) = config::load_or_setup(&path);
    assert!(cfg.problem == Some(Problem::Broken) && error.is_some());

    std::fs::write(&path, "[[repo]]\nname = \"a\"\npath = \".\"\nbranches = ['a']\n").unwrap();
    let (cfg, error) = config::load_or_setup(&path);
    assert!(cfg.problem.is_none() && error.is_none() && cfg.repos.len() == 1);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn claude_code_gets_this_binary_and_this_config() {
    let args = setup::claude_args(Path::new("/bin/atlas"), Path::new("/home/me/my atlas.toml"));
    let want =
        ["mcp", "add", "--scope", "user", "atlas", "--", "/bin/atlas", "mcp", "--config", "/home/me/my atlas.toml"];
    assert_eq!(args, want);
}

async fn post(app: &Router, uri: &str, body: &Value) -> (StatusCode, Value) {
    let req = Request::builder().method("POST").uri(uri).header("x-atlas", "1");
    let req = req.header(header::CONTENT_TYPE, "application/json").body(Body::from(body.to_string())).unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let body = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap())
}

async fn setup_state(app: &Router) -> Value {
    let req = Request::builder().uri("/api/status").body(Body::empty()).unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let body = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice::<Value>(&body).unwrap()["setup"].clone()
}

#[tokio::test]
async fn setup_goes_from_no_file_to_a_config_in_force() {
    let f = fixture("setup-flow");
    git(&f.repo, &["remote", "add", "origin", "https://t0ken@github.com/me/demo.git"]);
    std::fs::remove_file(f.root.join("atlas.toml")).unwrap();
    let path = f.root.join("new").join("atlas.toml");
    let (mut cfg, _) = config::load_or_setup(&path);
    cfg.db = f.root.join("setup.db");
    let state = Arc::new(AppState::new(cfg.clone(), Some(path.clone()), db::open(&cfg.db).unwrap()));
    let app = web::router(state.clone());
    assert_eq!(setup_state(&app).await, "missing");

    // A pasted path: with quotes, and of a folder inside the repository.
    let inside = f.repo.join("auth");
    let (status, r) = post(&app, "/api/setup/inspect", &json!({ "path": format!("\"{}\"", inside.display()) })).await;
    assert_eq!(status, StatusCode::OK, "{r}");
    assert_eq!((&r["name"], &r["host"], &r["links"]), (&json!("repo"), &json!("GitHub"), &json!(true)));
    assert_eq!(r["chosen"], json!(["main", "release"]), "{r}");
    let (status, r2) = post(&app, "/api/setup/inspect", &json!({ "path": f.root.join("nowhere") })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(r2["error"].as_str().unwrap().contains("there is no folder"));

    let choice = json!({ "name": "demo", "path": r["path"], "branches": r["chosen"], "follow": true });
    let draft = json!({ "text": "", "since": "6 months ago", "repos": [choice] });
    let (status, d) = post(&app, "/api/setup/draft", &draft).await;
    assert_eq!(status, StatusCode::OK, "{d}");
    assert_eq!(d["check"]["ok"], true, "{d}");
    let text = d["text"].as_str().unwrap();
    assert!(text.contains("https://github.com/me/demo/commit/{sha}") && !text.contains("t0ken"), "{text}");
    assert!(!path.exists(), "a draft writes nothing");

    // The test's index must not be the one of whoever runs it.
    let db = f.root.join("setup.db").to_string_lossy().replace('\\', "/");
    let text = format!("db = \"{db}\"\n{text}");
    let (status, r) = post(&app, "/api/settings", &json!({ "text": text, "base": "" })).await;
    assert_eq!(status, StatusCode::OK, "{r}");
    assert_eq!(r["indexing"], true);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    assert_eq!(setup_state(&app).await, Value::Null);
    assert_eq!(state.cfg().repos[0].name, "demo");

    // A second setup page left open cannot write over it.
    let (status, _) = post(&app, "/api/settings", &json!({ "text": text, "base": "" })).await;
    assert_eq!(status, StatusCode::CONFLICT);
    while state.job.lock().unwrap().running {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(state.job.lock().unwrap().ok, "{}", state.job.lock().unwrap().message);
}
