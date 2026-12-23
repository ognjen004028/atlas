//! What is deployed where, from a screenshot: reading Claude's reply, and finding the commits in git.

use super::{commit, fixture, git, head};
use crate::deployed::{self, Ask};
use serde_json::{Value, json};
use std::path::Path;

fn reply(releases: Value) -> String {
    let result = json!({ "type": "result", "is_error": false, "result": format!("Here:\n{releases}") });
    format!("{}\n{result}\n", json!({ "type": "system", "subtype": "init" }))
}

fn stage(label: &str, state: &str, current: bool) -> Value {
    json!({ "label": label, "state": state, "current": current })
}

#[test]
fn a_reply_becomes_one_row_per_highlighted_stage() {
    let out = reply(json!([
        { "release": "Release-9", "branch": "release/r2", "created": "2026-02-03T04:05:06", "commit": null, "stages": [
            stage("QA", "succeeded", false), stage("PROD", "succeeded", true), stage("PRO...", "failed", true) ] },
        { "release": "Release-8", "branch": "main", "created": null, "commit": null, "stages": [
            stage("QA", "succeeded", true), stage("PROD", "succeeded", false), stage("PRO....", "none", false) ] },
    ]));
    let rows = deployed::rows(&deployed::parse(true, &out, "").unwrap());
    let got: Vec<_> = rows.iter().map(|r| (r.label.as_str(), r.cut, r.failed, r.release.as_str())).collect();
    assert_eq!(
        got,
        [("PROD", false, false, "Release-9"), ("PRO…", true, true, "Release-9"), ("QA", false, false, "Release-8")]
    );
    // However many dots were read, the stage keeps its key.
    assert_eq!(rows[1].key, "QA|PROD|PRO…#2");
    assert_eq!(rows[2].key, "QA|PROD|PRO…#0");
    assert_eq!(rows[2].created, "");
}

#[test]
fn an_unusable_reply_is_an_error() {
    assert!(deployed::parse(true, &reply(json!("no releases here")), "").is_err());
    let e = deployed::parse(false, "", "not signed in").unwrap_err();
    assert!(e.to_string().contains("not signed in"), "{e}");
    assert!(deployed::rows(&deployed::parse(true, &reply(json!([])), "").unwrap()).is_empty());
}

fn ask(branch: &str, created: &str, commit: &str) -> Ask {
    Ask { branch: branch.into(), created: created.into(), commit: commit.into() }
}

fn found(repo: &Path, remote: Option<&str>, asks: &[Ask]) -> Value {
    deployed::matches(repo, remote, asks).unwrap()
}

#[test]
fn a_release_is_the_last_commit_before_it_was_created() {
    let f = fixture("deployed");
    let before = head(&f.repo);
    commit(&f.repo, "later.txt", "later\n", "feat: after the release");
    let after = head(&f.repo);
    // The later commit gets a date far ahead, so that a time in between tells them apart in any time zone.
    let date = "2040-01-01T00:00:00Z";
    let mut c = std::process::Command::new("git");
    c.arg("-C").arg(&f.repo).env("GIT_COMMITTER_DATE", date);
    assert!(c.args(["commit", "-q", "--amend", "--no-edit"]).status().unwrap().success());
    assert_ne!(head(&f.repo), after);
    let later = head(&f.repo);

    let v = found(
        &f.repo,
        None,
        &[
            ask("main", "2039-06-01T12:00:00", ""),
            ask("main", "2041-01-01T12:00:00", ""),
            ask("main", "2039-06-01T12:00:00", &later[..10]),
            ask("main", "1999-01-01T00:00:00", ""),
            ask("main", "last tuesday", ""),
            ask("gone", "2039-06-01T12:00:00", ""),
            ask("main", "2039-06-01T12:00:00", "fffffffffff"),
        ],
    );
    let r = &v["found"];
    assert_eq!((&r[0]["sha"], &r[0]["estimate"]), (&json!(before[..12]), &json!(true)), "{v}");
    assert_eq!(r[1]["sha"], json!(later[..12]));
    assert_eq!((&r[2]["sha"], &r[2]["estimate"]), (&json!(later[..12]), &json!(false)), "a commit on screen wins");
    for i in 3..7 {
        assert!(r[i]["error"].is_string() && r[i]["sha"].is_null(), "{i}: {v}");
    }
}

#[test]
fn the_remote_with_most_of_the_branches_is_used() {
    let f = fixture("deployed-remotes");
    for (remote, branches) in [("fork", vec!["main"]), ("origin", vec!["main", "release"])] {
        git(&f.repo, &["remote", "add", remote, "https://example.com/x.git"]);
        for b in branches {
            git(&f.repo, &["update-ref", &format!("refs/remotes/{remote}/{b}"), b]);
        }
    }
    let asks = [ask("main", "2040-01-01T00:00:00", ""), ask("release", "2040-01-01T00:00:00", "")];
    let v = found(&f.repo, None, &asks);
    assert_eq!((&v["remote"], &v["remotes"]), (&json!("origin"), &json!(["origin", "fork"])));
    assert!(v["found"][1]["sha"].is_string(), "{v}");
    let v = found(&f.repo, Some("fork"), &asks);
    assert!(v["found"][0]["sha"].is_string() && v["found"][1]["error"].is_string(), "{v}");
}
