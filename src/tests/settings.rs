//! The Settings tab's logic: drafts checked against git, visual edits that keep the file's comments and layout, and
//! the twin check that tells a line merged into another from lines that replay work.

use super::{commit, fixture, git};
use crate::config::{self, RawConfig};
use crate::settings::{self, Edit};
use std::path::Path;

const TWO_REPOS: &str = r#"# top comment
since = "1 year ago"

[[repo]]
name = "one"
path = "/nowhere/one"
# the lines we ship
branches = [
  '^origin/main$',
  '^origin/release/release-\d+$', # numbered releases
]
twins = [["origin/a", "origin/b"]]

[[repo.environment]]
name = "PROD"
ref = "origin/main"

[[repo]]
name = "two"
path = "/nowhere/two"
branches = ['^main$']
"#;

fn load(text: &str) -> config::Config {
    let raw: RawConfig = toml::from_str(text).unwrap_or_else(|e| panic!("{e}\n{text}"));
    config::from_raw(raw, Path::new("atlas.toml")).unwrap_or_else(|e| panic!("{e:#}\n{text}"))
}

fn apply(text: &str, edit: Edit) -> String {
    settings::apply(text, &edit).unwrap_or_else(|e| panic!("{e:#}"))
}

#[test]
fn tracking_a_branch_keeps_comments_and_one_per_line() {
    let out = apply(TWO_REPOS, Edit::TrackBranch { repo: 0, branch: "origin/fix/a-b".into() });
    assert!(out.contains("'^origin/fix/a-b$'"), "dashes stay readable: {out}");
    assert!(load(&out).repos[0].branches.iter().any(|re| re.is_match("origin/fix/a-b")));
    let out = apply(TWO_REPOS, Edit::TrackBranch { repo: 0, branch: "origin/feature.x".into() });
    assert!(
        out.contains("# top comment") && out.contains("# the lines we ship") && out.contains("# numbered releases")
    );
    assert!(
        out.contains("  '^origin/release/release-\\d+$', # numbered releases\n  '^origin/feature\\.x$',\n]"),
        "{out}"
    );
    let cfg = load(&out);
    assert!(cfg.repos[0].branches.iter().any(|re| re.is_match("origin/feature.x")));
    assert!(!cfg.repos[0].branches.iter().any(|re| re.is_match("origin/featureXx")), "the name is escaped");

    // A one-line list stays on one line.
    let out = apply(TWO_REPOS, Edit::TrackBranch { repo: 1, branch: "dev".into() });
    assert!(out.contains("branches = ['^main$', '^dev$']"), "{out}");
}

#[test]
fn removing_patterns_and_twins() {
    let out = apply(TWO_REPOS, Edit::RemovePattern { repo: 0, index: 0 });
    assert!(out.contains("branches = [\n  '^origin/release/release-\\d+$', # numbered releases\n]"), "{out}");
    assert_eq!(load(&out).repos[0].branches.len(), 1);

    let out = apply(TWO_REPOS, Edit::RemoveTwin { repo: 0, index: 0 });
    assert!(load(&out).repos[0].twins.is_empty());
    let out = apply(&out, Edit::AddTwin { repo: 0, variant: "origin/x".into(), base: "origin/y".into() });
    assert_eq!(load(&out).repos[0].twins, vec![["origin/x".to_string(), "origin/y".to_string()]]);

    // Comments stay with the items they describe.
    let commented =
        "[[repo]]\nname = \"x\"\npath = \".\"\nbranches = [\n  'a', # of a\n  'b', # of b\n  'c', # of c\n]\n";
    let out = apply(commented, Edit::RemovePattern { repo: 0, index: 1 });
    assert!(out.contains("branches = [\n  'a', # of a\n  'c', # of c\n]"), "{out}");
    let out = apply(commented, Edit::RemovePattern { repo: 0, index: 2 });
    assert!(out.contains("branches = [\n  'a', # of a\n  'b', # of b\n]"), "{out}");
    let out = apply(commented, Edit::TrackBranch { repo: 0, branch: "d".into() });
    assert!(out.contains("  'c', # of c\n  '^d$',\n]"), "{out}");

    let bad = settings::apply(TWO_REPOS, &Edit::AddTwin { repo: 0, variant: "a".into(), base: "a".into() });
    assert!(bad.is_err());
    assert!(settings::apply(TWO_REPOS, &Edit::RemovePattern { repo: 0, index: 9 }).is_err());
    assert!(settings::apply(TWO_REPOS, &Edit::RemovePattern { repo: 5, index: 0 }).is_err());
}

#[test]
fn environments_land_in_their_own_repo() {
    let out =
        apply(TWO_REPOS, Edit::AddEnvironment { repo: 0, name: "UAT".into(), git_ref: "origin/release/r5".into() });
    let cfg = load(&out);
    let names: Vec<&str> = cfg.repos[0].environments.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["PROD", "UAT"], "{out}");
    assert!(cfg.repos[1].environments.is_empty(), "{out}");

    // A repo without environments gets its first one.
    let out = apply(&out, Edit::AddEnvironment { repo: 1, name: "PROD".into(), git_ref: "v1".into() });
    let cfg = load(&out);
    assert_eq!(cfg.repos[0].environments.len(), 2, "{out}");
    assert_eq!(cfg.repos[1].environments[0].git_ref, "v1", "{out}");

    let out = apply(&out, Edit::RemoveEnvironment { repo: 0, index: 0 });
    let cfg = load(&out);
    assert_eq!(cfg.repos[0].environments[0].name, "UAT");
    assert!(out.contains("# the lines we ship"));
}

#[test]
fn deployed_environments_are_updated_in_place_or_added() {
    let new = |name: &str, git_ref: &str| settings::NewEnvironment {
        name: name.into(),
        git_ref: git_ref.into(),
        note: format!("about {git_ref}"),
    };
    let text = TWO_REPOS.replace("ref = \"origin/main\"", "# by hand\nref = \"origin/main\" # for now");
    let out = apply(&text, Edit::SetEnvironments { repo: 0, environments: vec![new("QA", "abc"), new("PROD", "def")] });
    let cfg = load(&out);
    let envs: Vec<_> = cfg.repos[0]
        .environments
        .iter()
        .map(|e| (e.name.as_str(), e.git_ref.as_str(), e.note.as_deref().unwrap()))
        .collect();
    assert_eq!(envs, [("PROD", "def", "about def"), ("QA", "abc", "about abc")], "{out}");
    assert!(out.contains("# by hand\nref = \"def\" # for now"), "{out}");
    assert!(cfg.repos[1].environments.is_empty(), "{out}");

    let twice = Edit::SetEnvironments { repo: 0, environments: vec![new("QA", "abc"), new("QA ", "def")] };
    assert!(settings::apply(&text, &twice).unwrap_err().to_string().contains("QA is there twice"));
    let unnamed = Edit::SetEnvironments { repo: 0, environments: vec![new(" ", "abc")] };
    assert!(settings::apply(&text, &unnamed).is_err());
}

#[test]
fn check_reports_what_patterns_match() {
    let f = fixture("settings-check");
    let path = f.root.join("atlas.toml");
    let text = std::fs::read_to_string(&path).unwrap();
    let c = settings::check(&text, &path);
    assert_eq!(c["ok"], true, "{c}");
    let repo = &c["repos"][0];
    assert_eq!(repo["patterns"][0]["count"], 2, "main and release");
    let refs = repo["refs"].as_array().unwrap();
    assert!(refs.iter().any(|r| r["name"] == "main" && r["pattern"] == 0));
    assert_eq!(repo["environments"][0]["resolves"], true);
    assert!(repo["warnings"].as_array().unwrap().is_empty(), "{repo}");

    // A pattern that matches nothing and a twin that is not tracked are warnings, not errors.
    let draft = text
        .replace("['^(main|release)$']", "['^(main|release)$', '^nothing$']")
        .replace("\"release\"]]", "\"gone\"]]");
    let c = settings::check(&draft, &path);
    assert_eq!(c["ok"], true, "{c}");
    let w = c["repos"][0]["warnings"].to_string();
    assert!(w.contains("^nothing$ matches no branch") && w.contains("twin gone is not a tracked branch"), "{w}");

    // Broken TOML: the line is given.
    let c = settings::check("since = \"x\"\n[[repo]\n", &path);
    assert_eq!(c["ok"], false);
    assert_eq!(c["error"]["line"], 2, "{c}");

    // Valid TOML, invalid config.
    let c = settings::check(&text.replace("'^(main|release)$'", "'^(main'"), &path);
    assert_eq!(c["ok"], false);
    assert!(c["error"]["message"].as_str().unwrap().contains("branch pattern ^(main"), "{c}");
}

#[test]
fn relation_tells_replayed_from_merged() {
    let f = fixture("settings-relation");
    let r = &f.repo;
    let rel = |a: &str, b: &str| settings::relation(r, a, b).unwrap();

    assert_eq!(rel("main", "main")["verdict"], "same");

    // A line that has all of main and more merges main in: not twins.
    git(r, &["branch", "ahead", "main"]);
    git(r, &["checkout", "-q", "ahead"]);
    commit(r, "ahead.txt", "ahead\n", "feat: only ahead");
    git(r, &["checkout", "-q", "main"]);
    let v = rel("ahead", "main");
    assert_eq!(v["verdict"], "contains", "{v}");
    assert_eq!(v["b_only"], 0);

    // A line rebuilt from the root with the same work picked over: replayed.
    let root = git(r, &["rev-list", "--max-parents=0", "main"]);
    git(r, &["checkout", "-q", "-b", "replay", &root]);
    for subject in ["watermark", "excel"] {
        let sha = git(r, &["log", "--format=%H", "-1", &format!("--grep={subject}"), "main"]);
        git(r, &["cherry-pick", &sha]);
    }
    git(r, &["checkout", "-q", "main"]);
    let v = rel("replay", "main");
    assert_eq!(v["verdict"], "fits", "{v}");
    assert_eq!(v["copied"], 4, "{v}");

    // The fixture's twins: one clean cherry-pick and one replay with a different diff, which counts by subject.
    let v = rel("main", "release");
    assert_eq!(v["verdict"], "fits", "{v}");
    assert_eq!((v["copied"].as_u64(), v["unique"].as_u64()), (Some(4), Some(3)), "{v}");

    // A line with its own unrelated work.
    git(r, &["checkout", "-q", "-b", "other", &root]);
    commit(r, "other.txt", "other\n", "feat: something else entirely");
    git(r, &["checkout", "-q", "main"]);
    assert_eq!(rel("other", "main")["verdict"], "unrelated");

    assert!(settings::relation(r, "--output=x", "main").is_err(), "options are not branch names");
    assert!(settings::relation(r, "main..release", "main").is_err());
}
