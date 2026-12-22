//! Enrich without the Claude CLI: the batching, halving and storing around the describer, the cache that survives
//! a rebuild, and the parsing of the CLI's JSON envelope.

use super::{commit, fixture, indexed, tick};
use crate::config::RepoConfig;
use crate::enrich::{self, Item, Pending, Reply};
use crate::{db, index, query};
use serde_json::json;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

fn describe_all(batch: &[Pending]) -> Vec<Item> {
    batch
        .iter()
        .map(|p| Item {
            key: p.key.clone(),
            summary: format!("about {}", p.title),
            keywords: format!("zebrafish {}", p.key.replace(':', "")),
        })
        .collect()
}

#[test]
fn describes_newest_first_up_to_the_limit() {
    let (f, conn) = indexed("enrich-limit");
    assert_eq!(enrich::pending_count(&conn).unwrap(), 6);

    let seen: Mutex<Vec<Vec<String>>> = Mutex::new(Vec::new());
    let mut progress = Vec::new();
    let done = enrich::run_with(
        &conn,
        &f.cfg,
        4,
        |d, n| progress.push((d, n)),
        |repo: &RepoConfig, batch: &[Pending]| -> Reply {
            assert_eq!(repo.name, "demo");
            let first = &batch[0];
            assert!(!first.subjects.is_empty() && !first.files.is_empty(), "{} has its commits and files", first.key);
            seen.lock().unwrap().push(batch.iter().map(|p| p.key.clone()).collect());
            Ok(Ok(describe_all(batch)))
        },
    )
    .unwrap();
    let seen = seen.into_inner().unwrap();
    assert_eq!(done, 4);
    assert_eq!(seen.len(), 1, "one batch of four");
    assert_eq!(progress, [(4, 4)]);
    assert_eq!(enrich::pending_count(&conn).unwrap(), 2);
    // Newest first: the changes last touched on release (a second after the rest) are all in the first four.
    for q in ["123456", "234567", "hotfix"] {
        let key = query::where_is(&conn, &f.cfg, q, None).unwrap()[0]["key"].as_str().unwrap().to_string();
        assert!(seen[0].contains(&key), "{key} in {:?}", seen[0]);
    }

    let rest = enrich::run_with(
        &conn,
        &f.cfg,
        200,
        |_, _| {},
        |_: &RepoConfig, b: &[Pending]| -> Reply { Ok(Ok(describe_all(b))) },
    )
    .unwrap();
    assert_eq!(rest, 2);
    assert_eq!(enrich::pending_count(&conn).unwrap(), 0);
}

#[test]
fn unusable_replies_are_asked_again_in_halves() {
    let (f, conn) = indexed("enrich-split");
    let bad = query::where_is(&conn, &f.cfg, "excel", None).unwrap()[0]["key"].as_str().unwrap().to_string();

    let batches: Mutex<Vec<Vec<String>>> = Mutex::new(Vec::new());
    let done = enrich::run_with(
        &conn,
        &f.cfg,
        200,
        |_, _| {},
        |_: &RepoConfig, batch: &[Pending]| -> Reply {
            batches.lock().unwrap().push(batch.iter().map(|p| p.key.clone()).collect());
            if batch.iter().any(|p| p.key == bad) {
                return Ok(Err("no JSON array in the reply".into()));
            }
            Ok(Ok(describe_all(batch)))
        },
    )
    .unwrap();
    let batches = batches.into_inner().unwrap();
    assert_eq!(done, 6);
    assert_eq!(batches[0].len(), 6);
    // Where the bad change sits in the batch decides which halves
    // are asked; in the end it is asked alone, and every other change is asked for in exactly one usable batch.
    assert!(batches.contains(&vec![bad.clone()]), "halved down to the one change that keeps failing: {batches:?}");
    let mut good: Vec<&String> = batches.iter().filter(|b| !b.contains(&bad)).flatten().collect();
    good.sort();
    good.dedup();
    assert_eq!(good.len(), 5, "{batches:?}");
    assert_eq!(batches.iter().filter(|b| !b.contains(&bad)).map(Vec::len).sum::<usize>(), 5, "{batches:?}");
    // Every change has been handled: the bad one with an empty summary so the next run does not ask again.
    assert_eq!(enrich::pending_count(&conn).unwrap(), 0);
    let summary: String = conn.query_row("SELECT summary FROM changes WHERE key = ?1", [&bad], |r| r.get(0)).unwrap();
    assert_eq!(summary, "");
    let described: i64 =
        conn.query_row("SELECT COUNT(*) FROM changes WHERE summary LIKE 'about %'", [], |r| r.get(0)).unwrap();
    assert_eq!(described, 5);
}

#[test]
fn a_failing_describer_stops_the_run_and_stores_nothing() {
    let (f, conn) = indexed("enrich-fail");
    let calls = AtomicUsize::new(0);
    let err = enrich::run_with(
        &conn,
        &f.cfg,
        200,
        |_, _| {},
        |_: &RepoConfig, _: &[Pending]| -> Reply {
            calls.fetch_add(1, Ordering::SeqCst);
            anyhow::bail!("claude failed: not signed in")
        },
    )
    .unwrap_err();
    assert_eq!(calls.into_inner(), 1);
    assert!(format!("{err:#}").contains("not signed in"));
    assert_eq!(enrich::pending_count(&conn).unwrap(), 6);
}

#[test]
fn descriptions_are_searchable_and_survive_a_rebuild() {
    let (f, mut conn) = indexed("enrich-cache");
    enrich::run_with(
        &conn,
        &f.cfg,
        200,
        |_, _| {},
        |_: &RepoConfig, b: &[Pending]| -> Reply { Ok(Ok(describe_all(b))) },
    )
    .unwrap();
    let hits = query::search(&conn, &f.cfg, "zebrafish wi123456", None, 5).unwrap();
    assert_eq!(hits[0]["key"], "wi:123456");
    assert_eq!(hits[0]["summary"], "about feat: 123456 add watermark to pdf export");

    // A new commit moves main, so the repo's changes are rebuilt; descriptions come back from the cache.
    commit(&f.repo, "notes.txt", "notes\n", "docs: release notes");
    let st = index::index_repo(&mut conn, &f.cfg.repos[0], &f.cfg.since, false).unwrap();
    assert_eq!(st.branches_changed, 1);
    let hits = query::search(&conn, &f.cfg, "zebrafish wi123456", None, 5).unwrap();
    assert_eq!(hits[0]["key"], "wi:123456");
    assert_eq!(hits[0]["summary"], "about feat: 123456 add watermark to pdf export");
    assert_eq!(enrich::pending_count(&conn).unwrap(), 1, "only the new change waits");
}

#[test]
fn reads_the_cli_envelope() {
    let envelope =
        |result: &str, is_error: bool| json!({ "type": "result", "is_error": is_error, "result": result }).to_string();
    let ok =
        envelope(r#"Here you go: [{"key":"wi:1","summary":"Adds a thing.","keywords":"thing stvar"}] done"#, false);
    let items = enrich::parse_reply(true, &ok, "").unwrap().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!((items[0].key.as_str(), items[0].keywords.as_str()), ("wi:1", "thing stvar"));

    // Unusable replies are inner errors, so the batch is retried in halves.
    let inner = |out: &str| enrich::parse_reply(true, out, "").unwrap().unwrap_err();
    assert_eq!(inner("plain text"), "claude output was not JSON");
    assert_eq!(inner(&envelope("I could not do that.", false)), "no JSON array in the reply");
    assert!(inner(&envelope(r#"[{"key":"wi:1"}]"#, false)).starts_with("parsing the reply"));

    // A failing CLI is an outer error that stops the run, with the most useful reason available.
    let outer = |ok: bool, out: &str, err: &str| format!("{:#}", enrich::parse_reply(ok, out, err).unwrap_err());
    assert_eq!(
        outer(true, &envelope("Credit balance is too low", true), ""),
        "claude failed: Credit balance is too low"
    );
    assert_eq!(outer(false, "", "  Invalid API key\n"), "claude failed: Invalid API key");
    assert_eq!(outer(false, &envelope("", true), "auth expired"), "claude failed: auth expired");
}

/// `n` one-file commits on main in a single git process, for the tests that need more than a handful. The working tree
/// stays as it was.
fn commit_many(repo: &Path, n: usize) {
    let mut stream = String::new();
    for i in 0..n {
        let msg = format!("feat: extra change number {i}");
        let from = if i == 0 { "from refs/heads/main^0\n" } else { "" };
        stream += &format!(
            "commit refs/heads/main\ncommitter Test <test@example.com> {} +0000\ndata {}\n{msg}\n{from}M 100644 inline extra{i}.txt\ndata 2\nx\n\n",
            tick(),
            msg.len(),
        );
    }
    let mut child = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["fast-import", "--quiet"])
        .stdin(Stdio::piped())
        .spawn()
        .expect("git fast-import");
    child.stdin.take().unwrap().write_all(stream.as_bytes()).unwrap();
    assert!(child.wait().unwrap().success());
}

/// The fixture plus `n` more changes, enough for several batches of 20.
fn many_changes(name: &str, n: usize, parallel: usize) -> (super::Fixture, rusqlite::Connection) {
    let mut f = fixture(name);
    commit_many(&f.repo, n);
    f.cfg.enrich_parallel = parallel;
    let mut conn = db::open(&f.cfg.db).unwrap();
    index::index_repo(&mut conn, &f.cfg.repos[0], &f.cfg.since, false).unwrap();
    (f, conn)
}

/// Describes every batch slowly and returns the most calls that were in flight at once.
fn peak_in_flight(f: &super::Fixture, conn: &rusqlite::Connection) -> (usize, usize) {
    let (now, peak) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let done = enrich::run_with(
        conn,
        &f.cfg,
        200,
        |_, _| {},
        |_: &RepoConfig, b: &[Pending]| -> Reply {
            peak.fetch_max(now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(300));
            now.fetch_sub(1, Ordering::SeqCst);
            Ok(Ok(describe_all(b)))
        },
    )
    .unwrap();
    (done, peak.into_inner())
}

#[test]
fn batches_are_described_in_parallel() {
    // 6 + 45 changes: three batches of 20, 20 and 11.
    let (f, conn) = many_changes("enrich-parallel", 45, 4);
    let mut progress = Vec::new();
    let done = enrich::run_with(
        &conn,
        &f.cfg,
        200,
        |d, n| progress.push((d, n)),
        |_: &RepoConfig, b: &[Pending]| -> Reply { Ok(Ok(describe_all(b))) },
    )
    .unwrap();
    assert_eq!(done, 51);
    assert_eq!(progress.len(), 3, "one step per batch: {progress:?}");
    assert_eq!(progress.last(), Some(&(51, 11)));
    assert_eq!(enrich::pending_count(&conn).unwrap(), 0);

    let (f, conn) = many_changes("enrich-parallel-peak", 45, 4);
    assert_eq!(peak_in_flight(&f, &conn), (51, 3), "all three batches at once");
    let (f, conn) = many_changes("enrich-serial", 45, 1);
    assert_eq!(peak_in_flight(&f, &conn), (51, 1), "enrich_parallel = 1 asks one at a time");
}

#[test]
fn a_failing_batch_keeps_what_the_rest_of_its_round_described() {
    let (f, conn) = many_changes("enrich-partial", 45, 4);
    let calls = AtomicUsize::new(0);
    let err = enrich::run_with(
        &conn,
        &f.cfg,
        200,
        |_, _| {},
        |_: &RepoConfig, b: &[Pending]| -> Reply {
            calls.fetch_add(1, Ordering::SeqCst);
            // The short last batch cannot run; the two full ones can.
            if b.len() < 20 {
                anyhow::bail!("claude failed: network");
            }
            Ok(Ok(describe_all(b)))
        },
    )
    .unwrap_err();
    assert!(format!("{err:#}").contains("network"));
    assert_eq!(calls.into_inner(), 3, "no new round after the failure");
    assert_eq!(enrich::pending_count(&conn).unwrap(), 11);
}
