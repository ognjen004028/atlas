//! End-to-end checks on a synthetic git repo built in a temp folder:
//! a clean cherry-pick (patch-id), a conflicting replay (subject only), a change that is
//! missing, a change that exists only on the release line, a variant-only (auth) change that
//! the release line is not meant to have, and an environment pinned to a tag.

use crate::config::{self, Config, RawConfig};
use crate::query::{self, Status};
use crate::{db, index, workitems};
use std::path::{Path, PathBuf};
use std::process::Command;

mod enrich;
mod filters;
mod mcp;
mod settings;
mod update;
mod web;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().expect("git");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn commit(dir: &Path, file: &str, content: &str, msg: &str) -> String {
    std::fs::write(dir.join(file), content).unwrap();
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", msg]);
    git(dir, &["rev-parse", "HEAD"])
}

/// Waits until the committer time (whole seconds) has moved on. Atlas takes the earliest commit of a part as its
/// original and the rest as copies, as in real history; a copy made in the same second as its original would make
/// that choice a coin flip.
fn after_a_second() {
    std::thread::sleep(std::time::Duration::from_millis(1100));
}

struct Fixture {
    root: PathBuf,
    repo: PathBuf,
    cfg: Config,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn fixture(name: &str) -> Fixture {
    let root = std::env::temp_dir().join(format!("atlas-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let repo = root.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "test@example.com"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);

    commit(&repo, "base.txt", "base\n", "chore: initial");
    git(&repo, &["branch", "release"]);

    // A: on main, cherry-picked cleanly to release.
    let a = commit(&repo, "watermark.txt", "watermark on pdf\n", "feat: 123456 add watermark to pdf export");
    // B: on main, replayed on release with a different diff (conflict resolved by hand).
    commit(&repo, "votes.txt", "show vote comments\n", "fix: 234567 show vote comments under the vote row");
    // C: on main only.
    commit(&repo, "excel.txt", "export to excel\n", "feat: export submissions to excel");
    // V: on main only, touches only the auth stack: variant-only.
    std::fs::create_dir_all(repo.join("auth")).unwrap();
    commit(&repo, "auth/msal.config.ts", "token refresh\n", "chore: wire token refresh");

    after_a_second();
    git(&repo, &["checkout", "-q", "release"]);
    git(&repo, &["cherry-pick", &a]);
    // PROD was deployed from release right after A came over.
    git(&repo, &["tag", "deployed-prod"]);
    commit(
        &repo,
        "votes.txt",
        "show vote comments (release flavour)\n",
        "fix: 234567 show vote comments under the vote row",
    );
    // D: release only.
    commit(&repo, "hotfix.txt", "hotfix\n", "fix: release only hotfix for login");
    git(&repo, &["checkout", "-q", "main"]);

    let toml = format!(
        r#"
db = "{db}"
since = "10 years ago"
[[repo]]
name = "demo"
path = "{repo}"
branches = ['^(main|release)$']
twins = [["main", "release"]]
work_item_patterns = ['\b(\d{{6}})\b']
variant_only_paths = ['^auth/']
variant_label = "auth only"
[[repo.environment]]
name = "PROD"
ref = "deployed-prod"
"#,
        db = root.join("atlas.db").to_string_lossy().replace('\\', "/"),
        repo = repo.to_string_lossy().replace('\\', "/"),
    );
    // On disk too, for the Settings tab.
    std::fs::write(root.join("atlas.toml"), &toml).unwrap();
    let raw: RawConfig = toml::from_str(&toml).unwrap();
    let cfg = config::from_raw(raw, &root.join("atlas.toml")).unwrap();
    Fixture { root, repo, cfg }
}

fn status_on(conn: &rusqlite::Connection, cfg: &Config, q: &str, branch: &str) -> Status {
    let v = query::where_is(conn, cfg, q, Some("demo")).unwrap();
    let id = v[0]["id"].as_i64().unwrap();
    let pres = query::presence(conn, cfg, &[id]).unwrap();
    pres[&id].iter().find(|p| p.branch == branch).unwrap().status
}

#[test]
fn presence_and_compare() {
    let f = fixture("presence");
    let mut conn = db::open(&f.cfg.db).unwrap();
    let stats = index::index_repo(&mut conn, &f.cfg.repos[0], &f.cfg.since, false).unwrap();
    assert_eq!(stats.branches, 2);
    assert_eq!(stats.changes, 6, "initial + A + B + C + V + D");

    // A: original on main, clean cherry-pick on release (patch-id).
    assert_eq!(status_on(&conn, &f.cfg, "123456", "main"), Status::Direct);
    assert_eq!(status_on(&conn, &f.cfg, "123456", "release"), Status::Cp);
    // B: replayed with a different diff, found by work item and subject.
    assert_eq!(status_on(&conn, &f.cfg, "234567", "release"), Status::Cp);
    // C: missing on release.
    assert_eq!(status_on(&conn, &f.cfg, "excel", "release"), Status::Missing);
    // D: only on release.
    assert_eq!(status_on(&conn, &f.cfg, "hotfix", "main"), Status::Missing);
    assert_eq!(status_on(&conn, &f.cfg, "hotfix", "release"), Status::Direct);

    // V: variant-only, so not expected on the twin's second line.
    assert_eq!(status_on(&conn, &f.cfg, "token refresh", "main"), Status::Direct);
    assert_eq!(status_on(&conn, &f.cfg, "token refresh", "release"), Status::Na);

    // Compare main -> release lists only C; A and B are there under other SHAs; V apart.
    let c = query::compare(&conn, &f.cfg, "demo", "main", "release").unwrap();
    let subjects = |k: &str| -> Vec<String> {
        c[k].as_array().unwrap().iter().map(|m| m["subject"].as_str().unwrap().to_string()).collect()
    };
    assert_eq!(subjects("missing"), vec!["feat: export submissions to excel"]);
    assert_eq!(subjects("variant_only"), vec!["chore: wire token refresh"]);
    assert_eq!(c["already_there"], 2);
    // The other way round nothing is variant-only: main is the first line of the pair.
    let back = query::compare(&conn, &f.cfg, "demo", "release", "main").unwrap();
    assert!(back["variant_only"].as_array().unwrap().is_empty());
}

#[test]
fn environments_follow_their_ref() {
    let f = fixture("env");
    let mut conn = db::open(&f.cfg.db).unwrap();
    let stats = index::index_repo(&mut conn, &f.cfg.repos[0], &f.cfg.since, false).unwrap();
    assert!(stats.unresolved_envs.is_empty());
    assert_eq!(status_on(&conn, &f.cfg, "123456", "PROD"), Status::Cp);
    assert_eq!(status_on(&conn, &f.cfg, "hotfix", "PROD"), Status::Missing);
    assert_eq!(status_on(&conn, &f.cfg, "234567", "PROD"), Status::Missing);
    // What release has that PROD does not: the replay of B and the hotfix.
    let c = query::compare(&conn, &f.cfg, "demo", "release", "PROD").unwrap();
    let n = c["missing"].as_array().unwrap().len();
    assert_eq!(n, 2);
    // Environments are columns too, after the branches.
    let m = query::matrix(&conn, &f.cfg, "demo", false, None, 50, &query::Filter::default()).unwrap();
    assert_eq!(m["branches"], serde_json::json!(["main", "release", "PROD"]));
    assert_eq!(m["kinds"], serde_json::json!(["branch", "branch", "env"]));
}

#[test]
fn port_plans_pick_missing_parts_and_skip_variant_only() {
    let f = fixture("port");
    let mut conn = db::open(&f.cfg.db).unwrap();
    index::index_repo(&mut conn, &f.cfg.repos[0], &f.cfg.since, false).unwrap();
    let excel = git(&f.repo, &["log", "-1", "--format=%H", "--grep=excel", "main"]);
    let p = query::port(&conn, &f.cfg, "excel", "release", None).unwrap();
    assert_eq!(p["commits"].as_array().unwrap().len(), 1);
    let script = p["script"].as_str().unwrap();
    assert!(script.starts_with("git switch -c port/"), "{script}");
    assert!(script.ends_with(&format!("git cherry-pick {}", &excel[..10])), "{script}");
    assert!(script.contains(" release\n"), "{script}");

    let v = query::port(&conn, &f.cfg, "token refresh", "release", None).unwrap();
    assert_eq!(v["commits"][0]["skip"], true);
    assert!(v["script"].as_str().unwrap().lines().last().unwrap().starts_with("# skip (auth only): git cherry-pick"));

    // A change that is already there has nothing to pick.
    let a = query::port(&conn, &f.cfg, "123456", "release", None).unwrap();
    assert!(a["commits"].as_array().unwrap().is_empty());
    // Environments are not port targets.
    assert!(query::port(&conn, &f.cfg, "hotfix", "PROD", None).is_err());
}

#[test]
fn imported_work_item_titles_are_searchable() {
    let f = fixture("titles");
    let mut conn = db::open(&f.cfg.db).unwrap();
    index::index_repo(&mut conn, &f.cfg.repos[0], &f.cfg.since, false).unwrap();
    let csv = f.root.join("items.csv");
    std::fs::write(&csv, "ID,Work Item Type,Title,State\n234567,Bug,Voting remarks disappear for proxies,Closed\n")
        .unwrap();
    let (repo, n) = workitems::import_csv(&mut conn, &f.cfg, csv.to_str().unwrap(), None).unwrap();
    assert_eq!((repo.as_str(), n), ("demo", 1));
    let hits = query::search(&conn, &f.cfg, "proxies remarks", None, 5).unwrap();
    assert_eq!(hits[0]["key"], "wi:234567");
    assert_eq!(hits[0]["work_items"][0]["title"], "Voting remarks disappear for proxies");
    assert_eq!(hits[0]["work_items"][0]["type"], "Bug");
    // Titles survive a rebuild of the changes.
    commit(&f.repo, "more.txt", "more\n", "feat: something else entirely");
    index::index_repo(&mut conn, &f.cfg.repos[0], &f.cfg.since, false).unwrap();
    let hits = query::search(&conn, &f.cfg, "proxies", None, 5).unwrap();
    assert_eq!(hits[0]["key"], "wi:234567");
}

#[test]
fn incremental_index_only_reads_new_commits() {
    let f = fixture("incremental");
    let mut conn = db::open(&f.cfg.db).unwrap();
    index::index_repo(&mut conn, &f.cfg.repos[0], &f.cfg.since, false).unwrap();
    let again = index::index_repo(&mut conn, &f.cfg.repos[0], &f.cfg.since, false).unwrap();
    assert_eq!((again.branches_changed, again.new_commits), (0, 0));

    // A settings change that reshapes changes rebuilds them without any branch moving.
    let mut f = f;
    f.cfg.repos[0].variant_only_paths.clear();
    index::index_repo(&mut conn, &f.cfg.repos[0], &f.cfg.since, false).unwrap();
    assert_eq!(status_on(&conn, &f.cfg, "token refresh", "release"), Status::Missing);

    commit(&f.repo, "pdf.txt", "pdf viewer\n", "feat: 345678 new pdf viewer");
    let after = index::index_repo(&mut conn, &f.cfg.repos[0], &f.cfg.since, false).unwrap();
    assert_eq!((after.branches_changed, after.new_commits), (1, 1));
    assert_eq!(status_on(&conn, &f.cfg, "pdf viewer", "release"), Status::Missing);
}

#[test]
fn search_finds_by_title_words_and_ids() {
    let f = fixture("search");
    let mut conn = db::open(&f.cfg.db).unwrap();
    index::index_repo(&mut conn, &f.cfg.repos[0], &f.cfg.since, false).unwrap();
    let hits = query::search(&conn, &f.cfg, "watermark pdf", None, 5).unwrap();
    assert_eq!(hits[0]["key"], "wi:123456");
    let hits = query::search(&conn, &f.cfg, "234567", None, 5).unwrap();
    assert_eq!(hits[0]["key"], "wi:234567");
}

#[test]
fn subject_normalisation() {
    assert_eq!(
        index::normalize_subject("Merged PR 4021: validate mandatory fields when routing"),
        index::normalize_subject("fix: 123456 validate mandatory fields when routing")
    );
    assert_eq!(index::normalize_subject("fix(spa): Show the field.  "), "show the field");
    assert_eq!(index::pr_number("Merged PR 4022: Prevent raw keys"), Some(4022));
}

#[test]
fn titles_from_azure_devops_rest() {
    use std::io::{Read, Write};
    let mut f = fixture("rest");
    let mut conn = db::open(&f.cfg.db).unwrap();
    index::index_repo(&mut conn, &f.cfg.repos[0], &f.cfg.since, false).unwrap();

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let (mut sock, _) = listener.accept().unwrap();
        let mut req = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = sock.read(&mut buf).unwrap();
            req.extend_from_slice(&buf[..n]);
            let text = String::from_utf8_lossy(&req).to_string();
            if let Some(end) = text.find("\r\n\r\n") {
                let len: usize = text
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap())
                    })
                    .unwrap_or(0);
                if req.len() >= end + 4 + len {
                    break;
                }
            }
            if n == 0 {
                break;
            }
        }
        let body = r#"{"count":1,"value":[{"id":123456,"fields":{"System.Title":"Stamp exported PDFs","System.WorkItemType":"User Story","System.State":"Done"}},null]}"#;
        write!(sock, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        String::from_utf8_lossy(&req).to_string()
    });

    let var = format!("ATLAS_TEST_TOKEN_{}", std::process::id());
    // SAFETY: set before any other thread of this test reads the environment.
    unsafe { std::env::set_var(&var, "s3cret") };
    f.cfg.repos[0].work_item_api = Some(format!("http://127.0.0.1:{port}/org"));
    f.cfg.repos[0].work_item_token_env = var;
    let n = workitems::fetch_titles(&mut conn, &f.cfg.repos[0], 100).unwrap();
    let req = server.join().unwrap();
    assert_eq!(n, 1);
    assert!(req.starts_with("POST /org/_apis/wit/workitemsbatch?api-version=7.1 "), "{req}");
    assert!(req.contains("Authorization: Basic OnMzY3JldA=="), "{req}");
    assert!(req.contains(r#""ids":[123456,234567]"#), "{req}");
    let hits = query::search(&conn, &f.cfg, "stamp", None, 5).unwrap();
    assert_eq!(hits[0]["key"], "wi:123456");
    // 234567 was not returned: stored empty so it is not asked again, and shown without a title.
    let again = workitems::fetch_titles(&mut conn, &f.cfg.repos[0], 100).unwrap();
    assert_eq!(again, 0);
}

#[test]
fn port_takes_pr_merges_from_one_source_line() {
    let mut f = fixture("port-prs");
    let r = &f.repo;
    let initial = git(r, &["rev-list", "--max-parents=0", "main"]);
    // The same fix reaches main and release through two different pull requests.
    git(r, &["checkout", "-q", "-b", "fix-a", "main"]);
    let fix = commit(r, "vote.txt", "tidy\n", "fix: 456789 tidy vote list");
    git(r, &["checkout", "-q", "main"]);
    git(r, &["merge", "-q", "--no-ff", "fix-a", "-m", "Merged PR 11: fix: 456789 tidy vote list"]);
    after_a_second();
    git(r, &["checkout", "-q", "-b", "fix-b", "release"]);
    git(r, &["cherry-pick", &fix]);
    git(r, &["checkout", "-q", "release"]);
    git(r, &["merge", "-q", "--no-ff", "fix-b", "-m", "Merged PR 12: fix: 456789 tidy vote list"]);
    git(r, &["checkout", "-q", "main"]);
    // A third line that has neither.
    git(r, &["branch", "next", &initial]);
    f.cfg.repos[0].branches.push(regex::Regex::new("^next$").unwrap());

    let mut conn = db::open(&f.cfg.db).unwrap();
    index::index_repo(&mut conn, &f.cfg.repos[0], &f.cfg.since, false).unwrap();
    let p = query::port(&conn, &f.cfg, "456789", "next", None).unwrap();
    let picks = p["commits"].as_array().unwrap();
    assert_eq!(picks.len(), 1, "{p:#}");
    assert_eq!(picks[0]["merge"], true);
    assert!(p["script"].as_str().unwrap().contains("git cherry-pick -m 1 "));
}

#[test]
fn port_adds_parts_the_pr_merge_does_not_bring() {
    let mut f = fixture("port-followup");
    let r = &f.repo;
    let initial = git(r, &["rev-list", "--max-parents=0", "main"]);
    git(r, &["checkout", "-q", "-b", "fix-a", "main"]);
    commit(r, "vote.txt", "tidy\n", "fix: 456789 tidy vote list");
    git(r, &["checkout", "-q", "main"]);
    git(r, &["merge", "-q", "--no-ff", "fix-a", "-m", "Merged PR 11: fix: 456789 tidy vote list"]);
    // A follow-up for the same work item pushed straight onto main.
    let follow = commit(r, "vote2.txt", "more\n", "fix: 456789 follow-up for empty vote lists");
    git(r, &["branch", "next", &initial]);
    f.cfg.repos[0].branches.push(regex::Regex::new("^next$").unwrap());
    let mut conn = db::open(&f.cfg.db).unwrap();
    index::index_repo(&mut conn, &f.cfg.repos[0], &f.cfg.since, false).unwrap();
    let p = query::port(&conn, &f.cfg, "456789", "next", None).unwrap();
    let script = p["script"].as_str().unwrap();
    assert!(script.contains("git cherry-pick -m 1 "), "{script}");
    assert!(script.ends_with(&format!("git cherry-pick {}", &follow[..10])), "{script}");
}

#[test]
fn mixed_change_is_complete_on_base_line_without_its_auth_part() {
    let f = fixture("mixed");
    let r = &f.repo;
    let func = commit(r, "notes.txt", "notes\n", "feat: 567890 meeting notes");
    commit(r, "auth/msal.config.ts", "token refresh\nnotes scope\n", "feat: 567890 meeting notes scope");
    after_a_second();
    git(r, &["checkout", "-q", "release"]);
    git(r, &["cherry-pick", &func]);
    git(r, &["checkout", "-q", "main"]);
    let mut conn = db::open(&f.cfg.db).unwrap();
    index::index_repo(&mut conn, &f.cfg.repos[0], &f.cfg.since, false).unwrap();
    assert_eq!(status_on(&conn, &f.cfg, "567890", "release"), Status::Cp);
    let p = query::port(&conn, &f.cfg, "567890", "release", None).unwrap();
    assert!(p["commits"].as_array().unwrap().iter().all(|c| c["skip"] == true), "{p:#}");
}
