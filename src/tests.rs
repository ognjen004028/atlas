//! End-to-end checks on a synthetic git repo built in a temp folder:
//! a clean cherry-pick (patch-id), a conflicting replay (subject only), a change that is
//! missing, a change that exists only on the release line, a variant-only (auth) change that
//! the release line is not meant to have, and an environment pinned to a tag.

use crate::config::{self, Config, RawConfig};
use crate::query::{self, Status};
use crate::{db, index, workitems};
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

mod app;
mod deployed;
mod enrich;
mod filters;
mod mcp;
mod settings;
mod setup;
mod update;
mod web;

/// The commit clock: a second later on every call, counted from yesterday. Atlas takes the earliest commit of a part as
/// its original and the rest as copies, so a copy has to be younger than its original, as in real history. Git's own
/// times are whole seconds: two commits in a row would often share one.
fn tick() -> i64 {
    static CLOCK: LazyLock<AtomicI64> = LazyLock::new(|| {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        AtomicI64::new(now - 86_400)
    });
    CLOCK.fetch_add(1, Ordering::SeqCst)
}

fn git(dir: &Path, args: &[&str]) -> String {
    let date = format!("@{} +0000", tick());
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_DATE", &date)
        .output()
        .expect("git");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn commit(dir: &Path, file: &str, content: &str, msg: &str) {
    std::fs::write(dir.join(file), content).unwrap();
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", msg]);
}

fn head(dir: &Path) -> String {
    git(dir, &["rev-parse", "HEAD"])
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

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("atlas-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn build_demo(repo: &Path) {
    git(repo, &["init", "-q", "--template=", "-b", "main"]);
    git(repo, &["config", "user.email", "test@example.com"]);
    git(repo, &["config", "user.name", "Test"]);
    git(repo, &["config", "commit.gpgsign", "false"]);
    // No housekeeping process after each commit, and no waiting for the disk: these repos live for seconds.
    git(repo, &["config", "maintenance.auto", "false"]);
    git(repo, &["config", "core.fsync", "none"]);

    commit(repo, "base.txt", "base\n", "chore: initial");
    git(repo, &["branch", "release"]);

    // A: on main, cherry-picked cleanly to release.
    commit(repo, "watermark.txt", "watermark on pdf\n", "feat: 123456 add watermark to pdf export");
    let a = head(repo);
    // B: on main, replayed on release with a different diff (conflict resolved by hand).
    commit(repo, "votes.txt", "show vote comments\n", "fix: 234567 show vote comments under the vote row");
    // C: on main only.
    commit(repo, "excel.txt", "export to excel\n", "feat: export submissions to excel");
    // V: on main only, touches only the auth stack: variant-only.
    std::fs::create_dir_all(repo.join("auth")).unwrap();
    commit(repo, "auth/msal.config.ts", "token refresh\n", "chore: wire token refresh");

    git(repo, &["checkout", "-q", "release"]);
    git(repo, &["cherry-pick", &a]);
    // PROD was deployed from release right after A came over.
    git(repo, &["tag", "deployed-prod"]);
    commit(
        repo,
        "votes.txt",
        "show vote comments (release flavour)\n",
        "fix: 234567 show vote comments under the vote row",
    );
    // D: release only.
    commit(repo, "hotfix.txt", "hotfix\n", "fix: release only hotfix for login");
    git(repo, &["checkout", "-q", "main"]);
}

/// Every file under `dir`, with its path from `root`.
fn read_tree(root: &Path, dir: &Path, files: &mut Vec<(PathBuf, Vec<u8>)>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            read_tree(root, &path, files);
        } else {
            files.push((path.strip_prefix(root).unwrap().to_path_buf(), std::fs::read(&path).unwrap()));
        }
    }
}

/// Writes the demo's atlas.toml and reads it back.
fn write_config(root: &Path) -> Config {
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
        repo = root.join("repo").to_string_lossy().replace('\\', "/"),
    );
    // On disk too, for the Settings tab.
    std::fs::write(root.join("atlas.toml"), &toml).unwrap();
    let raw: RawConfig = toml::from_str(&toml).unwrap();
    config::from_raw(raw, &root.join("atlas.toml")).unwrap()
}

/// The demo repo, `.git` included, and the index of it. Together they take dozens of git processes, which is slow on
/// Windows, so they are made once and every test gets a copy.
static DEMO: LazyLock<Vec<(PathBuf, Vec<u8>)>> = LazyLock::new(|| {
    let root = temp_dir("demo");
    let repo = root.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    build_demo(&repo);
    let cfg = write_config(&root);
    let mut conn = db::open(&cfg.db).unwrap();
    index::index_repo(&mut conn, &cfg.repos[0], &cfg.since, false).unwrap();
    conn.close().unwrap();
    let mut files = Vec::new();
    read_tree(&root, &root, &mut files);
    let _ = std::fs::remove_dir_all(&root);
    files
});

fn copy_demo(name: &str, with_index: bool) -> Fixture {
    let root = temp_dir(name);
    for (path, content) in DEMO.iter().filter(|(path, _)| with_index || path.starts_with("repo")) {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    let cfg = write_config(&root);
    Fixture { repo: root.join("repo"), root, cfg }
}

/// The demo repo, not indexed yet: for tests that add to it, or that are about indexing.
fn fixture(name: &str) -> Fixture {
    copy_demo(name, false)
}

/// The demo repo as it is, already indexed.
fn indexed(name: &str) -> (Fixture, Connection) {
    let f = copy_demo(name, true);
    let conn = db::open(&f.cfg.db).unwrap();
    (f, conn)
}

fn status_on(conn: &Connection, cfg: &Config, q: &str, branch: &str) -> Status {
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
    let (f, conn) = indexed("port");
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
    let (f, mut conn) = indexed("titles");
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
    let (f, conn) = indexed("search");
    let hits = query::search(&conn, &f.cfg, "watermark pdf", None, 5).unwrap();
    assert_eq!(hits[0]["key"], "wi:123456");
    let hits = query::search(&conn, &f.cfg, "234567", None, 5).unwrap();
    assert_eq!(hits[0]["key"], "wi:234567");
}

#[test]
fn search_and_matrix_sort() {
    let f = fixture("sort");
    let r = &f.repo;
    // Oldest first: a change with only one of the words, then three with both.
    commit(r, "r0.txt", "r0\n", "chore: tidy the quarterly report layout");
    for (i, title) in
        ["fix: Zebra quarterly report totals", "feat: alpha quarterly report export", "fix: mid quarterly report dates"]
            .iter()
            .enumerate()
    {
        commit(r, &format!("q{i}.txt"), title, title);
    }
    let mut conn = db::open(&f.cfg.db).unwrap();
    index::index_repo(&mut conn, &f.cfg.repos[0], &f.cfg.since, false).unwrap();
    let titles = |v: &serde_json::Value, field: &str| -> Vec<String> {
        v.as_array().unwrap().iter().map(|h| h[field].as_str().unwrap().to_string()).collect()
    };
    let sorted = |sort| query::Filter { sort, ..Default::default() };
    // Any order but best match takes the strongest tier: changes with every word. "quarterly report" has both words in
    // the three newer ones and only one in the oldest, so the oldest is left out when sorting.
    let q = |sort| {
        titles(&query::search_filtered(&conn, &f.cfg, "quarterly totals", None, 10, &sorted(sort)).unwrap(), "title")
    };
    assert_eq!(q(query::Sort::Oldest), ["fix: Zebra quarterly report totals"]);
    let all = |sort| {
        titles(&query::search_filtered(&conn, &f.cfg, "quarterly report", None, 10, &sorted(sort)).unwrap(), "title")
    };
    assert_eq!(
        all(query::Sort::Newest),
        [
            "fix: mid quarterly report dates",
            "feat: alpha quarterly report export",
            "fix: Zebra quarterly report totals",
            "chore: tidy the quarterly report layout"
        ]
    );
    assert_eq!(all(query::Sort::Oldest)[0], "chore: tidy the quarterly report layout");
    assert_eq!(
        all(query::Sort::Title),
        [
            "chore: tidy the quarterly report layout",
            "feat: alpha quarterly report export",
            "fix: mid quarterly report dates",
            "fix: Zebra quarterly report totals"
        ]
    );
    // The matrix sorts every row before its limit: the oldest of all, not of the newest page.
    let every = query::matrix(&conn, &f.cfg, "demo", false, None, 500, &sorted(query::Sort::Best)).unwrap();
    let first = every["rows"].as_array().unwrap().iter().map(|r| r["last_time"].as_i64().unwrap()).min().unwrap();
    let m = query::matrix(&conn, &f.cfg, "demo", false, None, 1, &sorted(query::Sort::Oldest)).unwrap();
    assert_eq!(m["rows"][0]["last_time"].as_i64().unwrap(), first, "{m:#}");
    assert_eq!(m["total"], every["total"]);
    let m = query::matrix(&conn, &f.cfg, "demo", false, Some("quarterly"), 10, &sorted(query::Sort::Title)).unwrap();
    assert_eq!(titles(&m["rows"], "title")[0], "chore: tidy the quarterly report layout", "{m:#}");
    assert!(query::Sort::parse(Some("sideways")).is_err());
}

#[test]
fn search_ranks_changes_with_every_word_first() {
    let f = fixture("ranking");
    let r = &f.repo;
    // A long change (one work item, many commits) has every word once; a short one has two of them.
    for (i, what) in ["helm charts", "ingress rules", "service bus", "managed identity", "cookie auth", "build tags"]
        .iter()
        .enumerate()
    {
        commit(
            r,
            &format!("infra{i}.txt"),
            what,
            &format!("feat: 345001 move the {what} over to the new cluster setup"),
        );
    }
    commit(r, "infra9.txt", "pinned\n", "fix: 345001 pin docker runtime dependencies");
    commit(r, "rt.txt", "rt\n", "chore: docker runtime");
    commit(r, "mail.txt", "notify\n", "feat: notify participants by mail");
    commit(r, "legal.txt", "legal\n", "fix: legal alignment field");
    commit(r, "legacy.txt", "legacy\n", "fix: legacies of the old access flag");

    let mut conn = db::open(&f.cfg.db).unwrap();
    index::index_repo(&mut conn, &f.cfg.repos[0], &f.cfg.since, false).unwrap();
    let hits = query::search(&conn, &f.cfg, "pin docker runtime", None, 5).unwrap();
    assert_eq!(hits[0]["key"], "wi:345001", "{hits:#}");
    assert!(hits.as_array().unwrap().iter().any(|h| h["title"] == "chore: docker runtime"), "any word still finds");
    // A word in another form finds its stem.
    let hits = query::search(&conn, &f.cfg, "notified", None, 5).unwrap();
    assert_eq!(hits[0]["title"], "feat: notify participants by mail", "{hits:#}");
    // Other forms of the word, but not words that only share its first letters.
    let hits = query::search(&conn, &f.cfg, "legacy", None, 5).unwrap();
    let titles: Vec<&str> = hits.as_array().unwrap().iter().filter_map(|h| h["title"].as_str()).collect();
    assert!(titles.contains(&"fix: legacies of the old access flag"), "{hits:#}");
    assert!(!titles.contains(&"fix: legal alignment field"), "{hits:#}");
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
    let (mut f, mut conn) = indexed("rest");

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
fn sync_merges_do_not_glue_changes_together() {
    let f = fixture("sync-merges");
    let r = &f.repo;
    // A feature PR on main: its merge and commit stay one change.
    git(r, &["checkout", "-q", "-b", "feat-f", "main"]);
    commit(r, "theme.txt", "dark mode\n", "feat: 345678 dark mode toggle");
    git(r, &["checkout", "-q", "main"]);
    git(r, &["merge", "-q", "--no-ff", "feat-f", "-m", "Merged PR 10: feat: 345678 dark mode toggle"]);
    // Sync PR 21 brings main into release and lists every work item it carries.
    git(r, &["checkout", "-q", "-b", "sync-1", "release"]);
    git(r, &["merge", "-q", "--no-ff", "-X", "ours", "main", "-m", "Merge branch 'main' into sync-1"]);
    git(r, &["checkout", "-q", "release"]);
    let m21 = ["Merged PR 21: Update Release with the latest from main", "Related work items: #123456, #345678"];
    git(r, &["merge", "-q", "--no-ff", "sync-1", "-m", m21[0], "-m", m21[1]]);
    // Sync PR 22, same subject, carries a fix made on the sync branch itself.
    git(r, &["checkout", "-q", "-b", "sync-2", "release"]);
    commit(r, "libs.txt", "no cycle\n", "refactor: break the circular dependency between the spa libraries");
    git(r, &["checkout", "-q", "release"]);
    let m22 = ["Merged PR 22: Update Release with the latest from main", "Related work items: #999999"];
    git(r, &["merge", "-q", "--no-ff", "sync-2", "-m", m22[0], "-m", m22[1]]);
    git(r, &["checkout", "-q", "main"]);

    let mut conn = db::open(&f.cfg.db).unwrap();
    index::index_repo(&mut conn, &f.cfg.repos[0], &f.cfg.since, false).unwrap();

    let hits = query::search(&conn, &f.cfg, "circular dependency", Some("demo"), 10).unwrap();
    assert_eq!(hits[0]["title"], "refactor: break the circular dependency between the spa libraries", "{hits:#}");
    assert!(hits[0]["key"].as_str().unwrap().starts_with("c:"), "{:#}", hits[0]);
    assert_eq!(status_on(&conn, &f.cfg, "circular dependency", "release"), Status::Direct);
    assert_eq!(status_on(&conn, &f.cfg, "circular dependency", "main"), Status::Missing);

    let feat = query::where_is(&conn, &f.cfg, "345678", Some("demo")).unwrap();
    assert_eq!(feat[0]["prs"].as_array().unwrap().len(), 1, "{:#}", feat[0]);
    assert_eq!(feat[0]["prs"][0]["id"], "10");
    assert_ne!(feat[0]["id"], hits[0]["id"]);
    assert_eq!(status_on(&conn, &f.cfg, "345678", "release"), Status::Direct);

    let syncs: i64 =
        conn.query_row("SELECT COUNT(*) FROM changes WHERE title LIKE 'Update Release%'", [], |r| r.get(0)).unwrap();
    assert_eq!(syncs, 0, "a sync merge is not a change of its own");
}

#[test]
fn generic_subjects_and_borrowed_prs_stay_apart() {
    let f = fixture("generic");
    let r = &f.repo;
    // Same generic subject, no file in common: two pieces of work.
    commit(r, "a.txt", "a\n", "refactor: use constants here");
    commit(r, "b.txt", "b\n", "refactor: use constants here");
    // PR 30 lands on an untracked line; a feature branch takes that line in, then PR 31 lands it on main.
    git(r, &["checkout", "-q", "-b", "rel17", "main"]);
    git(r, &["checkout", "-q", "-b", "fix-x"]);
    commit(r, "x.txt", "x\n", "fix: tidy the todo list");
    git(r, &["checkout", "-q", "rel17"]);
    git(r, &["merge", "-q", "--no-ff", "fix-x", "-m", "Merged PR 30: fix: tidy the todo list"]);
    git(r, &["checkout", "-q", "-b", "feat-y", "main"]);
    commit(r, "y.txt", "y\n", "feat: show the unread count badge");
    git(r, &["merge", "-q", "--no-ff", "rel17", "-m", "Merge branch 'rel17' into feat-y"]);
    git(r, &["checkout", "-q", "main"]);
    git(r, &["merge", "-q", "--no-ff", "feat-y", "-m", "Merged PR 31: feat: show the unread count badge"]);

    let mut conn = db::open(&f.cfg.db).unwrap();
    index::index_repo(&mut conn, &f.cfg.repos[0], &f.cfg.since, false).unwrap();
    let change_of = |subject: &str| -> Vec<i64> {
        let mut st = conn.prepare("SELECT change_id FROM commits WHERE subject = ?1 ORDER BY time").unwrap();
        st.query_map([subject], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    };
    let generic = change_of("refactor: use constants here");
    assert_eq!(generic.len(), 2);
    assert_ne!(generic[0], generic[1]);
    let x = change_of("fix: tidy the todo list")[0];
    let y = change_of("feat: show the unread count badge")[0];
    assert_ne!(x, y, "PR 31 does not take PR 30 along");
    assert_eq!(change_of("Merged PR 30: fix: tidy the todo list")[0], x);
    assert_eq!(change_of("Merged PR 31: feat: show the unread count badge")[0], y);
}

#[test]
fn stacked_prs_on_an_untracked_line_stay_apart() {
    let f = fixture("stacked");
    let r = &f.repo;
    // PR 40 and PR 41 land on an untracked line; PR 41's branch was cut from PR 40's.
    git(r, &["checkout", "-q", "-b", "hardening", "main"]);
    git(r, &["checkout", "-q", "-b", "bump-a"]);
    commit(r, "a.lock.txt", "a 2\n", "chore: bump the pdf library");
    git(r, &["checkout", "-q", "-b", "bump-b"]);
    commit(r, "b.lock.txt", "b 2\n", "chore: bump the yaml parser");
    git(r, &["checkout", "-q", "hardening"]);
    git(r, &["merge", "-q", "--no-ff", "bump-a", "-m", "Merged PR 40: chore: bump the pdf library"]);
    git(r, &["merge", "-q", "--no-ff", "bump-b", "-m", "Merged PR 41: chore: bump the yaml parser"]);
    git(r, &["checkout", "-q", "main"]);
    git(r, &["merge", "-q", "--no-ff", "hardening", "-m", "Merge branch 'hardening' into main"]);

    let mut conn = db::open(&f.cfg.db).unwrap();
    index::index_repo(&mut conn, &f.cfg.repos[0], &f.cfg.since, false).unwrap();
    let change_of = |subject: &str| -> i64 {
        conn.query_row("SELECT change_id FROM commits WHERE subject = ?1", [subject], |r| r.get(0)).unwrap()
    };
    let a = change_of("chore: bump the pdf library");
    let b = change_of("chore: bump the yaml parser");
    assert_ne!(a, b, "PR 41 does not take what PR 40 already brought");
    assert_eq!(change_of("Merged PR 40: chore: bump the pdf library"), a);
    assert_eq!(change_of("Merged PR 41: chore: bump the yaml parser"), b);
}

#[test]
fn a_wide_pr_is_its_own_change_and_glues_nothing() {
    let f = fixture("wide");
    let r = &f.repo;
    // A squash-merged hardening PR names seven work items, two of which have changes of their own.
    commit(
        r,
        "hardening.txt",
        "sanitize html input\n",
        "Merged PR 50: Hotfix/hardening pass\n\nRelated work items: #123456, #234567, #300001, #300002, #300003, #300004, #300005",
    );

    let mut conn = db::open(&f.cfg.db).unwrap();
    index::index_repo(&mut conn, &f.cfg.repos[0], &f.cfg.since, false).unwrap();
    let hits = query::search(&conn, &f.cfg, "hardening", Some("demo"), 10).unwrap();
    assert_eq!(hits[0]["key"], "pr:50", "{hits:#}");
    assert_eq!(query::where_is(&conn, &f.cfg, "50", Some("demo")).unwrap()[0]["key"], "pr:50");
    let change_of = |q: &str| query::where_is(&conn, &f.cfg, q, Some("demo")).unwrap()[0]["key"].clone();
    assert_eq!(change_of("watermark"), "wi:123456");
    assert_eq!(change_of("vote comments"), "wi:234567");
}

#[test]
fn quoted_prs_join_the_pr_they_name() {
    let f = fixture("quoted");
    let r = &f.repo;
    commit(r, "title.txt", "pdf title\n", "Merged PR 610001: change the pdf file title");
    commit(r, "title.txt", "pdf title\n\n", "Merged PR 610002: Cherry pick PR 610001: change the pdf file title");
    commit(r, "title.txt", "", "Revert \"Merged PR 610001: change the pdf file title\"");

    let mut conn = db::open(&f.cfg.db).unwrap();
    index::index_repo(&mut conn, &f.cfg.repos[0], &f.cfg.since, false).unwrap();
    let keys: Vec<String> = {
        let mut st = conn.prepare("SELECT DISTINCT ch.key FROM commits c JOIN changes ch ON ch.id = c.change_id WHERE c.subject LIKE '%pdf file title%'").unwrap();
        st.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    };
    assert_eq!(keys, ["pr:610001"], "a quoted PR is not a work item, and its copies join it");
    assert_eq!(index::quoted_prs("Merged PR 7: Merged PR 6: add token"), [6]);
    assert!(index::quoted_prs("Merged PR 7: fix PR comments").is_empty());
}

#[test]
fn sync_merge_subjects() {
    let f = fixture("sync-subjects");
    let repo = &f.cfg.repos[0];
    let sync = |s: &str| index::is_sync_merge(repo, s, true, 1);
    for s in [
        "Merged PR 1: Update Release 5 with the latest from main",
        "Merged PR 2: 2024-04-22 Sync with main",
        "Merged PR 3: Dev/sync with main",
        "Merged PR 4: Sync release 5 into without auth",
        "Merged PR 5: Merge/main into r5",
        "Merged PR 6: Bring Release 4 into Release 3 and 4",
        "Merged PR 7: Merge Releases 2.1 and 5",
        "Merged PR 8: Main merged to r6",
        "Merged PR 9: Update Hotfix Branch",
    ] {
        assert!(sync(s), "{s}");
    }
    for s in [
        "Merged PR 11: Add timeout property to logger, removing sync-over-async",
        "Merged PR 12: Use Upstream Mirrors with Auto Sync",
        "Merged PR 13: merge wrong namespace fix",
        "Merged PR 14: Update CacheSync Field Names",
        "Merged PR 15: perf: make async and add indexes",
        "Merged PR 16: feat: 345678 dark mode toggle",
    ] {
        assert!(!sync(s), "{s}");
    }
    // A squash-merged PR reads the same; a plain commit never counts; nor a merge naming many work items.
    assert!(index::is_sync_merge(repo, "Merged PR 2: sync with main", false, 0));
    assert!(!index::is_sync_merge(repo, "fix: sync with main after login", false, 0));
    assert!(index::is_sync_merge(repo, "Merged PR 17: Release 16", true, 40));
    // A batch of fixes naming several work items is wide, not a sync; a roll-up naming many is a sync.
    assert!(!index::is_sync_merge(repo, "Merged PR 18: search bug fixes", true, 8));
    assert!(index::is_wide(repo, "Merged PR 18: search bug fixes", true, 8));
    assert!(index::is_wide(repo, "Merged PR 19: Hotfix/hardening pass", false, 8));
    assert!(!index::is_wide(repo, "Merged PR 17: Release 16", true, 40));
    assert!(!index::is_wide(repo, "Merged PR 2: sync with main", true, 8));
    assert!(!index::is_wide(repo, "fix: 100001 100002 100003 100004 100005 100006", false, 6));
}

#[test]
fn port_takes_pr_merges_from_one_source_line() {
    let mut f = fixture("port-prs");
    let r = &f.repo;
    let initial = git(r, &["rev-list", "--max-parents=0", "main"]);
    // The same fix reaches main and release through two different pull requests.
    git(r, &["checkout", "-q", "-b", "fix-a", "main"]);
    commit(r, "vote.txt", "tidy\n", "fix: 456789 tidy vote list");
    let fix = head(r);
    git(r, &["checkout", "-q", "main"]);
    git(r, &["merge", "-q", "--no-ff", "fix-a", "-m", "Merged PR 11: fix: 456789 tidy vote list"]);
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
    commit(r, "vote2.txt", "more\n", "fix: 456789 follow-up for empty vote lists");
    let follow = head(r);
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
    commit(r, "notes.txt", "notes\n", "feat: 567890 meeting notes");
    let func = head(r);
    commit(r, "auth/msal.config.ts", "token refresh\nnotes scope\n", "feat: 567890 meeting notes scope");
    git(r, &["checkout", "-q", "release"]);
    git(r, &["cherry-pick", &func]);
    git(r, &["checkout", "-q", "main"]);
    let mut conn = db::open(&f.cfg.db).unwrap();
    index::index_repo(&mut conn, &f.cfg.repos[0], &f.cfg.since, false).unwrap();
    assert_eq!(status_on(&conn, &f.cfg, "567890", "release"), Status::Cp);
    let p = query::port(&conn, &f.cfg, "567890", "release", None).unwrap();
    assert!(p["commits"].as_array().unwrap().iter().all(|c| c["skip"] == true), "{p:#}");
}
