//! End-to-end checks on a synthetic git repo built in a temp folder:
//! a clean cherry-pick (patch-id), a conflicting replay (subject only), a change that is
//! missing, and a change that exists only on the release line.

use crate::config::{self, Config, RawConfig};
use crate::query::{self, Status};
use crate::{db, index};
use std::path::{Path, PathBuf};
use std::process::Command;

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

    // Copies are made later than originals, as in real history (committer time orders them).
    std::thread::sleep(std::time::Duration::from_millis(1100));
    git(&repo, &["checkout", "-q", "release"]);
    git(&repo, &["cherry-pick", &a]);
    commit(&repo, "votes.txt", "show vote comments (release flavour)\n", "fix: 234567 show vote comments under the vote row");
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
"#,
        db = root.join("atlas.db").to_string_lossy().replace('\\', "/"),
        repo = repo.to_string_lossy().replace('\\', "/"),
    );
    let raw: RawConfig = toml::from_str(&toml).unwrap();
    let cfg = config::from_raw(raw, &root.join("atlas.toml")).unwrap();
    Fixture { root, repo, cfg }
}

fn status_on(conn: &rusqlite::Connection, cfg: &Config, q: &str, branch: &str) -> Status {
    let v = query::where_is(conn, cfg, q, Some("demo")).unwrap();
    let id = v[0]["id"].as_i64().unwrap();
    let pres = query::presence(conn, &[id]).unwrap();
    pres[&id].iter().find(|p| p.branch == branch).unwrap().status
}

#[test]
fn presence_and_compare() {
    let f = fixture("presence");
    let mut conn = db::open(&f.cfg.db).unwrap();
    let stats = index::index_repo(&mut conn, &f.cfg.repos[0], &f.cfg.since, false).unwrap();
    assert_eq!(stats.branches, 2);
    assert_eq!(stats.changes, 5, "initial + A + B + C + D");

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

    // Compare main -> release lists only C; A and B are there under other SHAs.
    let c = query::compare(&conn, &f.cfg, "demo", "main", "release").unwrap();
    let missing: Vec<&str> = c["missing"].as_array().unwrap().iter().map(|m| m["subject"].as_str().unwrap()).collect();
    assert_eq!(missing, vec!["feat: export submissions to excel"]);
    assert_eq!(c["already_there"], 2);
}

#[test]
fn incremental_index_only_reads_new_commits() {
    let f = fixture("incremental");
    let mut conn = db::open(&f.cfg.db).unwrap();
    index::index_repo(&mut conn, &f.cfg.repos[0], &f.cfg.since, false).unwrap();
    let again = index::index_repo(&mut conn, &f.cfg.repos[0], &f.cfg.since, false).unwrap();
    assert_eq!((again.branches_changed, again.new_commits), (0, 0));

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
