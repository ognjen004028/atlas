//! Search and Matrix filters: status on a branch or environment, dates, author, variant-only, work item fields.

use super::fixture;
use crate::query::{self, Filter, Status};
use crate::{db, index};
use serde_json::Value;

fn titles(v: &Value) -> Vec<String> {
    let mut t: Vec<String> = v.as_array().unwrap().iter().map(|c| c["title"].as_str().unwrap().to_string()).collect();
    t.sort();
    t
}

fn filter(has: &str) -> Filter {
    Filter::parse(Some(has), None, None, None, None, None, None).unwrap()
}

#[test]
fn filters_parse_and_reject_what_they_do_not_know() {
    assert_eq!(query::day_start("1970-01-01").unwrap(), 0);
    assert_eq!(query::day_start("2026-12-14").unwrap(), 1_797_206_400);
    assert_eq!(query::day_start("2000-02-29").unwrap(), 951_782_400);
    assert!(query::day_start("14.12.2026").is_err());
    assert!(query::day_start("2026-13-01").is_err());

    let f = Filter::parse(
        Some("gap@origin/release/release-5, on@PROD"),
        Some("2026-12-01"),
        Some("2026-12-14"),
        Some(" Ana "),
        Some("hide"),
        Some(""),
        None,
    )
    .unwrap();
    assert_eq!(f.has.len(), 2);
    assert_eq!(f.has[0], ("origin/release/release-5".to_string(), vec![Status::Missing, Status::Partial]));
    assert_eq!(f.has[1].1, vec![Status::Direct, Status::Cp]);
    assert_eq!(f.before.unwrap() - f.since.unwrap(), 13 * 86_400 + 86_399, "before counts its whole day");
    assert_eq!(f.author.as_deref(), Some("Ana"));
    assert_eq!(f.variant, Some(false));
    assert!(f.wi_type.is_none(), "empty means no filter");
    assert!(Filter::parse(None, None, None, None, None, None, None).unwrap().is_empty());

    for (has, variant) in [("lost@main", None), ("main", None), ("", Some("sometimes"))] {
        assert!(Filter::parse(Some(has), None, None, None, variant, None, None).is_err(), "{has} {variant:?}");
    }
}

#[test]
fn search_and_matrix_narrow_to_what_passes() {
    let f = fixture("filters");
    let mut conn = db::open(&f.cfg.db).unwrap();
    index::index_repo(&mut conn, &f.cfg.repos[0], &f.cfg.since, false).unwrap();
    let search = |q: &str, flt: &Filter| query::search_filtered(&conn, &f.cfg, q, Some("demo"), 50, flt).unwrap();

    // No text and no filter: nothing, as before.
    assert!(search("", &Filter::default()).as_array().unwrap().is_empty());
    // Missing (all or part) on release: only C. The variant-only change is not expected there, so it does not count.
    assert_eq!(titles(&search("", &filter("gap@release"))), ["feat: export submissions to excel"]);
    // On PROD, the environment: the initial commit and A.
    assert_eq!(titles(&search("", &filter("on@PROD"))), ["chore: initial", "feat: 123456 add watermark to pdf export"]);
    // Conditions add up, and text still narrows.
    assert_eq!(titles(&search("", &filter("on@main,missing@PROD"))).len(), 3, "B, C and V");
    assert_eq!(titles(&search("excel", &filter("on@main,missing@PROD"))), ["feat: export submissions to excel"]);
    assert!(search("hotfix", &filter("on@main")).as_array().unwrap().is_empty());
    // An exact id hit is filtered too.
    assert_eq!(search("123456", &Filter::default()).as_array().unwrap().len(), 1);
    assert!(search("123456", &filter("missing@release")).as_array().unwrap().is_empty());

    let only = |variant: &str| Filter::parse(None, None, None, None, Some(variant), None, None).unwrap();
    assert_eq!(titles(&search("", &only("only"))), ["chore: wire token refresh"]);
    assert_eq!(search("", &only("hide")).as_array().unwrap().len(), 5);

    let dates = |since: Option<&str>, before: Option<&str>| Filter::parse(None, since, before, None, None, None, None);
    assert_eq!(search("", &dates(Some("1970-01-01"), None).unwrap()).as_array().unwrap().len(), 6);
    assert!(search("", &dates(Some("2999-01-01"), None).unwrap()).as_array().unwrap().is_empty());
    assert!(search("", &dates(None, Some("1999-12-31")).unwrap()).as_array().unwrap().is_empty());

    let author = |a: &str| Filter::parse(None, None, None, Some(a), None, None, None).unwrap();
    assert_eq!(search("", &author("tes")).as_array().unwrap().len(), 6, "part of the name, any case");
    assert!(search("", &author("nobody")).as_array().unwrap().is_empty());
    assert!(search("", &author("%")).as_array().unwrap().is_empty(), "LIKE wildcards are literal");

    conn.execute(
        "INSERT INTO work_items(repo, id, title, type, state) VALUES ('demo', 123456, 'Watermark', 'Bug', 'Done')",
        [],
    )
    .unwrap();
    let wi = |t: Option<&str>, s: Option<&str>| Filter::parse(None, None, None, None, None, t, s).unwrap();
    assert_eq!(titles(&search("", &wi(Some("Bug"), None))), ["feat: 123456 add watermark to pdf export"]);
    assert_eq!(search("", &wi(Some("Bug"), Some("Done"))).as_array().unwrap().len(), 1);
    assert!(search("", &wi(Some("Bug"), Some("Active"))).as_array().unwrap().is_empty());

    // The matrix: rows that pass, and how many there are in all.
    let m = query::matrix(&conn, &f.cfg, "demo", false, None, 50, &filter("missing@main")).unwrap();
    assert_eq!(m["total"], 1);
    assert_eq!(m["rows"][0]["title"], "fix: release only hotfix for login");
    let m = query::matrix(&conn, &f.cfg, "demo", false, None, 2, &Filter::default()).unwrap();
    assert_eq!((m["rows"].as_array().unwrap().len(), m["total"].as_i64().unwrap()), (2, 6), "limit, then total");
    let m = query::matrix(&conn, &f.cfg, "demo", true, None, 50, &only("hide")).unwrap();
    assert_eq!(m["total"], 2, "only where something is missing, and not variant-only: C and D");

    let facets = query::facets(&conn, Some("demo")).unwrap();
    assert_eq!(facets["authors"], serde_json::json!(["Test"]));
    assert_eq!(facets["types"], serde_json::json!(["Bug"]));
    assert_eq!(facets["states"], serde_json::json!(["Done"]));
}
