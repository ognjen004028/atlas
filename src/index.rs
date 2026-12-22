//! Indexing: tracked branches -> commits -> changes.
//!
//! A *change* is one piece of work as people talk about it: a work item, else a pull request,
//! else a commit. Commits are grouped with a union-find over four links: shared work item,
//! shared PR, shared patch-id, shared normalised subject (the subject link is what pairs a
//! release line with a twin it is replayed into, where SHA and patch-id differ, so it needs a
//! file in common). A PR merge is also linked to the commits it brought in, as git counts them
//! (second parent, not first parent). A *sync* merge (main
//! into a release, a roll-up naming many work items) takes no part in any link: it carries
//! the work of others. Within a change, commits that are copies of each other form a
//! *class*; a change is fully on a branch when every class has a commit there.

use crate::config::RepoConfig;
use crate::git;
use anyhow::Result;
use regex::Regex;
use rusqlite::{Connection, params};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

static PR_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^merged pr (\d+):\s*").unwrap());
static CONVENTIONAL_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^[a-z]+(\([^)]*\))?!?:\s*").unwrap());
static LEADING_ID_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^#?\d{4,7}\b[\s:\-]*").unwrap());
static TRAILING_PR_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s*\(#\d+\)$").unwrap());
static WS_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());
static RELATED_WI_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)related work items?:\s*((?:#\d+[,\s]*)+)").unwrap());
static HASH_ID_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"#(\d+)").unwrap());
/// Another PR named in a subject: a revert or cherry-pick of it, or it merged on from another line.
static QUOTED_PR_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bPR\s*#?(\d+)\b").unwrap());

/// Commits brought in by one merge, walked from its second parent, above which the merge is
/// treated as a sync of two lines rather than a feature landing.
const MAX_MERGE_WALK: usize = 60;

/// Commits stored per merge for the range it brought in. A merge that brought in more is a sync
/// of two lines, or brought in another tracked line the walk stops at; it is stored as `*`.
const MAX_MERGE_RANGE: usize = 300;

/// Work items a merge may name and still link like any piece of work. A sync PR lists those of
/// everything it carries.
const MAX_MERGE_WORK_ITEMS: usize = 5;

/// Work items a PR may name and still be one piece of work (a batch of bug fixes, a hardening
/// pass) when its subject does not read as a sync. Such a *wide* PR is a change of its own that
/// takes no part in work item links. A PR naming more is a roll-up.
const MAX_WIDE_WORK_ITEMS: usize = 15;

/// A merge subject (without its `Merged PR n:` prefix) that reads like a sync of two lines.
static SYNC_RE: LazyLock<Regex> = LazyLock::new(|| {
    let line = r"(main|master|dev|develop|development|release|r\d+|hotfix)";
    Regex::new(&format!(
        concat!(
            r"(?i)\bsync(ed|ing)?\s+(with|from|to|into|{line})\b|\bwith (the )?(latest|{line})\b|^merge/|",
            r"^merge\b.*\b(into|to|with|and)\b|\bmerged? (from |to |into )?{line}\b|^update {line}\b|^bring\b.*\binto\b|\binto {line}\b"
        ),
        line = line
    ))
    .unwrap()
});

pub fn pr_number(subject: &str) -> Option<i64> {
    PR_RE.captures(subject).and_then(|c| c[1].parse().ok())
}

pub fn normalize_subject(subject: &str) -> String {
    let s = PR_RE.replace(subject.trim(), "");
    let s = CONVENTIONAL_RE.replace(&s, "");
    let s = LEADING_ID_RE.replace(&s, "");
    let s = TRAILING_PR_RE.replace(&s, "");
    let s = WS_RE.replace_all(&s, " ");
    s.trim().trim_end_matches(['.', '!']).to_lowercase()
}

/// PRs a subject names besides its own (`Merged PR n:`): what it reverts or copies.
pub fn quoted_prs(subject: &str) -> Vec<i64> {
    let own = pr_number(subject);
    let stripped = PR_RE.replace(subject.trim(), "");
    let mut prs: Vec<i64> =
        QUOTED_PR_RE.captures_iter(&stripped).filter_map(|c| c[1].parse().ok()).filter(|p| Some(*p) != own).collect();
    prs.sort_unstable();
    prs.dedup();
    prs
}

pub fn work_items(repo: &RepoConfig, subject: &str, body: &str) -> Vec<i64> {
    let stripped = PR_RE.replace(subject.trim(), "");
    // A quoted PR number is not a work item.
    let stripped = QUOTED_PR_RE.replace_all(&stripped, " ");
    let mut ids: Vec<i64> = repo
        .work_item_patterns
        .iter()
        .flat_map(|re| re.captures_iter(&stripped).filter_map(|c| c.get(1)?.as_str().parse().ok()).collect::<Vec<_>>())
        .collect();
    if let Some(c) = RELATED_WI_RE.captures(body) {
        ids.extend(HASH_ID_RE.captures_iter(&c[1]).filter_map(|m| m[1].parse::<i64>().ok()));
    }
    ids.sort_unstable();
    ids.dedup();
    ids
}

fn linkable_subject(repo: &RepoConfig, norm: &str, subject: &str, is_merge: bool) -> bool {
    norm.len() >= 12 && !is_merge_like(subject, is_merge) && !repo.ignore_subjects.is_match(subject)
}

/// A merge that syncs two lines (or rolls many pieces of work up) rather than landing one piece
/// of work: it takes no part in any link and is not a change of its own.
pub(crate) fn is_sync_merge(repo: &RepoConfig, subject: &str, is_merge: bool, work_items: usize) -> bool {
    // A squash-merged PR has one parent but still reads as the sync it was.
    if !is_merge && pr_number(subject).is_none() {
        return false;
    }
    let s = PR_RE.replace(subject.trim(), "");
    work_items > MAX_WIDE_WORK_ITEMS || SYNC_RE.is_match(&s) || repo.ignore_subjects.is_match(&s)
}

/// A PR naming more work items than one piece of work usually does, that is not a sync: it stays
/// a change of its own but links no work items and does not take its branch along, so it cannot
/// glue the changes of the work items it names together.
pub(crate) fn is_wide(repo: &RepoConfig, subject: &str, is_merge: bool, work_items: usize) -> bool {
    work_items > MAX_MERGE_WORK_ITEMS
        && (is_merge || pr_number(subject).is_some())
        && !is_sync_merge(repo, subject, is_merge, work_items)
}

fn is_merge_like(subject: &str, is_merge: bool) -> bool {
    let s = subject.trim_start().to_lowercase();
    (is_merge && pr_number(subject).is_none()) || s.starts_with("merge ") || s.starts_with("merge:")
}

#[derive(Default, Debug)]
pub struct IndexStats {
    pub branches: usize,
    pub branches_changed: usize,
    pub new_commits: usize,
    pub changes: usize,
    /// Environments whose ref did not resolve to a commit.
    pub unresolved_envs: Vec<String>,
}

pub fn index_repo(conn: &mut Connection, repo: &RepoConfig, since: &str, fetch: bool) -> Result<IndexStats> {
    index_repo_with(conn, repo, since, fetch, |_| {})
}

/// `index_repo`, saying what it is at. A first index of a large repo takes a while.
pub fn index_repo_with(
    conn: &mut Connection,
    repo: &RepoConfig,
    since: &str,
    fetch: bool,
    mut at: impl FnMut(&str),
) -> Result<IndexStats> {
    let mut stats = IndexStats::default();
    if fetch {
        at("fetching");
        git::fetch(&repo.path)?;
    }
    conn.execute(
        "INSERT INTO repos(name, path) VALUES(?1, ?2) ON CONFLICT(name) DO UPDATE SET path = excluded.path",
        params![repo.name, repo.path.to_string_lossy()],
    )?;
    let repo_id: i64 = conn.query_row("SELECT id FROM repos WHERE name = ?1", [&repo.name], |r| r.get(0))?;

    // (name, tip, kind, ref): tracked branches, then environments resolved to a commit.
    let mut tracked: Vec<(String, String, &str, Option<&str>)> = git::list_refs(&repo.path)?
        .into_iter()
        .filter(|(name, _)| repo.branches.iter().any(|re| re.is_match(name)))
        .map(|(n, s)| (n, s, "branch", None))
        .collect();
    stats.branches = tracked.len();
    for e in &repo.environments {
        match git::resolve(&repo.path, &e.git_ref) {
            Some(tip) => tracked.push((e.name.clone(), tip, "env", Some(e.git_ref.as_str()))),
            None => stats.unresolved_envs.push(format!("{} ({})", e.name, e.git_ref)),
        }
    }

    // Drop branches that are gone or no longer tracked.
    let tracked_names: HashSet<&str> = tracked.iter().map(|(n, ..)| n.as_str()).collect();
    let existing: Vec<(i64, String)> = {
        let mut st = conn.prepare("SELECT id, name FROM branches WHERE repo_id = ?1")?;
        st.query_map([repo_id], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?
    };
    for (id, name) in &existing {
        if !tracked_names.contains(name.as_str()) {
            conn.execute("DELETE FROM branch_commits WHERE branch_id = ?1", [id])?;
            conn.execute("DELETE FROM branches WHERE id = ?1", [id])?;
        }
    }

    // Refresh reachability for branches whose tip moved.
    let mut all_shas: HashSet<String> = HashSet::new();
    for (name, tip, kind, git_ref) in &tracked {
        conn.execute(
            "INSERT INTO branches(repo_id, name, tip, kind, ref) VALUES(?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(repo_id, name) DO UPDATE SET tip = excluded.tip, kind = excluded.kind, ref = excluded.ref",
            params![repo_id, name, tip, kind, git_ref],
        )?;
        let (branch_id, indexed_tip): (i64, Option<String>) = conn.query_row(
            "SELECT id, indexed_tip FROM branches WHERE repo_id = ?1 AND name = ?2",
            params![repo_id, name],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if indexed_tip.as_deref() == Some(tip.as_str()) {
            continue;
        }
        stats.branches_changed += 1;
        at(&format!("reading {name}"));
        let reachable = git::rev_list(&repo.path, tip, since)?;
        let fp: HashSet<String> = git::rev_list_first_parent(&repo.path, tip, since)?.into_iter().collect();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM branch_commits WHERE branch_id = ?1", [branch_id])?;
        {
            let mut ins = tx.prepare("INSERT OR IGNORE INTO branch_commits(branch_id, sha, fp) VALUES(?1, ?2, ?3)")?;
            for sha in &reachable {
                ins.execute(params![branch_id, sha, fp.contains(sha) as i32])?;
            }
        }
        tx.execute("UPDATE branches SET indexed_tip = ?1 WHERE id = ?2", params![tip, branch_id])?;
        tx.commit()?;
        all_shas.extend(reachable);
    }

    // Fetch metadata and patch-ids for commits we have not seen yet.
    let known: HashSet<String> = {
        let mut st = conn.prepare("SELECT sha FROM commits WHERE repo_id = ?1")?;
        st.query_map([repo_id], |r| r.get(0))?.collect::<Result<_, _>>()?
    };
    let new: Vec<String> = all_shas.into_iter().filter(|s| !known.contains(s)).collect();
    stats.new_commits = new.len();
    for (i, chunk) in new.chunks(2000).enumerate() {
        at(&format!("reading commits, {} of {}", i * 2000, new.len()));
        let metas = git::log_meta(&repo.path, chunk)?;
        let pids: HashMap<String, String> = git::patch_ids(&repo.path, chunk)?.into_iter().collect();
        let tx = conn.transaction()?;
        {
            let mut ins = tx.prepare(
                "INSERT OR REPLACE INTO commits(repo_id, sha, parents, author, time, subject, norm_subject, body, files, patch_id, pr, work_items)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            )?;
            for c in metas {
                let wis = work_items(repo, &c.subject, &c.body);
                ins.execute(params![
                    repo_id,
                    c.sha,
                    c.parents.join(" "),
                    c.author,
                    c.time,
                    c.subject,
                    normalize_subject(&c.subject),
                    c.body,
                    c.files.join("\n"),
                    pids.get(&c.sha),
                    pr_number(&c.subject),
                    wis.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(" "),
                ])?;
            }
        }
        tx.commit()?;
    }
    if !new.is_empty() {
        at("matching commits across branches");
    }
    fill_merge_ranges(conn, repo, repo_id)?;

    let key = repo.rebuild_key();
    let stored: Option<String> =
        conn.query_row("SELECT rebuild_key FROM repos WHERE id = ?1", [repo_id], |r| r.get(0))?;
    if stats.branches_changed > 0 || stats.new_commits > 0 || stored.as_deref() != Some(key.as_str()) {
        stats.changes = rebuild_changes(conn, repo, repo_id)?;
        conn.execute("UPDATE repos SET rebuild_key = ?1 WHERE id = ?2", params![key, repo_id])?;
    } else {
        stats.changes = conn
            .query_row("SELECT COUNT(*) FROM changes WHERE repo_id = ?1", [repo_id], |r| r.get::<_, i64>(0))?
            as usize;
    }
    Ok(stats)
}

/// Stores what each merge brought in (`second parent ^first parent`) for merges that have none
/// yet. Merges never change, so this runs once per merge. A merge git cannot read keeps none
/// and is walked as before.
fn fill_merge_ranges(conn: &mut Connection, repo: &RepoConfig, repo_id: i64) -> Result<()> {
    let todo: Vec<(String, String, String)> = {
        let mut st = conn.prepare(
            "SELECT sha, parents FROM commits WHERE repo_id = ?1 AND brought IS NULL AND instr(parents, ' ') > 0",
        )?;
        st.query_map([repo_id], |r| {
            let (sha, parents): (String, String) = (r.get(0)?, r.get(1)?);
            let mut p = parents.split_whitespace().map(str::to_string);
            Ok((sha, p.next().unwrap_or_default(), p.next().unwrap_or_default()))
        })?
        .collect::<Result<_, _>>()?
    };
    if todo.is_empty() {
        return Ok(());
    }
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get()).min(8);
    let per = todo.len().div_ceil(workers);
    let found: Vec<(&str, String)> = std::thread::scope(|s| {
        let jobs: Vec<_> = todo
            .chunks(per)
            .map(|chunk| {
                s.spawn(move || {
                    chunk
                        .iter()
                        .filter_map(|(sha, first, second)| {
                            let shas = git::range(&repo.path, second, first, MAX_MERGE_RANGE + 1).ok()?;
                            let v = if shas.len() > MAX_MERGE_RANGE { "*".to_string() } else { shas.join(" ") };
                            Some((sha.as_str(), v))
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        jobs.into_iter().flat_map(|j| j.join().unwrap_or_default()).collect()
    });
    let tx = conn.transaction()?;
    {
        let mut upd = tx.prepare("UPDATE commits SET brought = ?1 WHERE repo_id = ?2 AND sha = ?3")?;
        for (sha, v) in found {
            upd.execute(params![v, repo_id, sha])?;
        }
    }
    tx.commit()?;
    Ok(())
}

struct Row {
    sha: String,
    parents: Vec<String>,
    time: i64,
    subject: String,
    norm: String,
    files: String,
    patch_id: Option<String>,
    pr: Option<i64>,
    wis: Vec<i64>,
    /// Other PRs the subject names: a revert or cherry-pick of them joins their change.
    quoted: Vec<i64>,
    /// For a merge: what it brought in, as git counts it; None when unknown or too many to store.
    brought: Option<HashSet<String>>,
    variant: bool,
    sync: bool,
    wide: bool,
}

struct Dsu(Vec<usize>);
impl Dsu {
    fn new(n: usize) -> Self {
        Dsu((0..n).collect())
    }
    fn find(&mut self, mut x: usize) -> usize {
        while self.0[x] != x {
            self.0[x] = self.0[self.0[x]];
            x = self.0[x];
        }
        x
    }
    fn union(&mut self, a: usize, b: usize) {
        let (ra, rb) = (self.find(a), self.find(b));
        if ra != rb {
            self.0[ra.max(rb)] = ra.min(rb);
        }
    }
}

fn link_by<K: std::hash::Hash + Eq>(dsu: &mut Dsu, keys: impl Iterator<Item = (usize, K)>) {
    let mut first: HashMap<K, usize> = HashMap::new();
    for (i, k) in keys {
        match first.get(&k) {
            Some(&j) => dsu.union(i, j),
            None => {
                first.insert(k, i);
            }
        }
    }
}

pub fn rebuild_changes(conn: &mut Connection, repo: &RepoConfig, repo_id: i64) -> Result<usize> {
    let rows: Vec<Row> = {
        let mut st = conn.prepare(
            "SELECT sha, parents, time, subject, norm_subject, files, patch_id, pr, body, brought FROM commits c
             WHERE repo_id = ?1 AND EXISTS(SELECT 1 FROM branch_commits bc JOIN branches b ON b.id = bc.branch_id
                                          WHERE b.repo_id = ?1 AND bc.sha = c.sha)",
        )?;
        st.query_map([repo_id], |r| {
            let parents: String = r.get(1)?;
            // Work items are read again from the message, so a parsing fix reaches commits already indexed.
            let (subject, body): (String, Option<String>) = (r.get(3)?, r.get(8)?);
            Ok(Row {
                sha: r.get(0)?,
                parents: parents.split_whitespace().map(str::to_string).collect(),
                time: r.get(2)?,
                wis: work_items(repo, &subject, body.as_deref().unwrap_or_default()),
                quoted: quoted_prs(&subject),
                subject,
                norm: r.get(4)?,
                files: r.get::<_, Option<String>>(5)?.unwrap_or_default(),
                patch_id: r.get(6)?,
                pr: r.get(7)?,
                brought: r
                    .get::<_, Option<String>>(9)?
                    .filter(|b| b != "*")
                    .map(|b| b.split_whitespace().map(str::to_string).collect()),
                variant: false,
                sync: false,
                wide: false,
            })
        })?
        .collect::<Result<_, _>>()?
    };
    let mut rows = rows;
    for r in &mut rows {
        r.variant = repo.is_variant_subject(&r.subject) || repo.is_variant_files(r.files.lines());
        r.sync = is_sync_merge(repo, &r.subject, r.parents.len() > 1, r.wis.len());
        r.wide = is_wide(repo, &r.subject, r.parents.len() > 1, r.wis.len());
    }
    let rows = rows;
    let idx: HashMap<&str, usize> = rows.iter().enumerate().map(|(i, r)| (r.sha.as_str(), i)).collect();
    // Work item titles go into the search text of every change that names them.
    let wi_titles: HashMap<i64, String> = {
        let mut st = conn.prepare("SELECT id, title FROM work_items WHERE repo = ?1")?;
        st.query_map([&repo.name], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?
    };

    // Commits on the first-parent line of any tracked branch: a merge walk stops there.
    let mainline: HashSet<String> = {
        let mut st = conn.prepare(
            "SELECT DISTINCT bc.sha FROM branch_commits bc JOIN branches b ON b.id = bc.branch_id WHERE b.repo_id = ?1 AND bc.fp = 1",
        )?;
        st.query_map([repo_id], |r| r.get(0))?.collect::<Result<_, _>>()?
    };

    let n = rows.len();
    let mut dsu = Dsu::new(n);
    // Sync merges take no part in any link: what they name is the work of others.
    let linkable = || rows.iter().enumerate().filter(|(_, r)| !r.sync);
    link_by(&mut dsu, linkable().filter(|(_, r)| !r.wide).flat_map(|(i, r)| r.wis.iter().map(move |w| (i, *w))));
    link_by(&mut dsu, linkable().flat_map(|(i, r)| r.pr.iter().chain(&r.quoted).map(move |p| (i, *p))));
    link_by(&mut dsu, linkable().filter_map(|(i, r)| r.patch_id.clone().map(|p| (i, p))));
    // Same subject links a replay to its original only when they touch a file in common:
    // short generic subjects ("use constants", "format") are shared by unrelated work.
    {
        let mut by_subject: HashMap<&str, Vec<usize>> = HashMap::new();
        for (i, r) in linkable().filter(|(_, r)| linkable_subject(repo, &r.norm, &r.subject, r.parents.len() > 1)) {
            by_subject.entry(r.norm.as_str()).or_default().push(i);
        }
        for same in by_subject.values().filter(|v| v.len() > 1) {
            let files: Vec<HashSet<&str>> = same.iter().map(|&i| rows[i].files.lines().collect()).collect();
            for a in 0..same.len() {
                for b in a + 1..same.len() {
                    if !files[a].is_disjoint(&files[b]) {
                        dsu.union(same[a], same[b]);
                    }
                }
            }
        }
    }

    // A merge is linked to the short side branch it brought in (a PR or a feature branch). The walk
    // stays inside what git says the merge brought: a PR stacked on another, or landing on a line
    // that is not tracked, would otherwise take commits an earlier PR already brought there.
    for (i, r) in rows.iter().enumerate() {
        if r.parents.len() < 2 || r.sync || r.wide {
            continue;
        }
        let mut seen = HashSet::new();
        let mut stack = vec![r.parents[1].as_str()];
        let mut members = Vec::new();
        let mut too_big = false;
        while let Some(sha) = stack.pop() {
            let outside = r.brought.as_ref().is_some_and(|b| !b.contains(sha));
            if outside || mainline.contains(sha) || !seen.insert(sha) {
                continue;
            }
            let Some(&j) = idx.get(sha) else { continue };
            // Every commit walked counts: a merge that brings in a whole line is a sync.
            if seen.len() > MAX_MERGE_WALK {
                too_big = true;
                break;
            }
            // Another PR's merge means the walk reached a line where PRs land: it stops there.
            // A sync on the branch itself (main merged in) is stepped over along its first parent,
            // without what it brought in.
            if rows[j].parents.len() > 1 && rows[j].pr.is_some() && rows[j].pr != r.pr {
                continue;
            }
            if rows[j].sync {
                stack.extend(rows[j].parents.first().map(String::as_str));
                continue;
            }
            members.push(j);
            stack.extend(rows[j].parents.iter().map(String::as_str));
        }
        if !too_big {
            for j in members {
                dsu.union(i, j);
            }
        }
    }

    // Group into changes.
    let mut groups: HashMap<usize, Vec<usize>> = HashMap::new();
    for i in 0..n {
        let root = dsu.find(i);
        groups.entry(root).or_default().push(i);
    }

    let tx = conn.transaction()?;
    tx.execute("UPDATE commits SET change_id = NULL, class_id = NULL WHERE repo_id = ?1", [repo_id])?;
    tx.execute("DELETE FROM changes_fts WHERE rowid IN (SELECT id FROM changes WHERE repo_id = ?1)", [repo_id])?;
    tx.execute("DELETE FROM changes WHERE repo_id = ?1", [repo_id])?;
    let mut count = 0usize;
    {
        let mut ins_change = tx.prepare(
            "INSERT INTO changes(repo_id, key, title, work_items, prs, first_time, last_time, files, summary, keywords)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
                    (SELECT summary FROM enrich_cache WHERE repo = ?9 AND key = ?2),
                    (SELECT keywords FROM enrich_cache WHERE repo = ?9 AND key = ?2))",
        )?;
        let mut upd_commit = tx.prepare(
            "UPDATE commits SET change_id = ?1, class_id = ?2, variant = ?3, work_items = ?6 WHERE repo_id = ?4 AND sha = ?5",
        )?;
        let mut upd_variant = tx.prepare("UPDATE changes SET variant = 1 WHERE id = ?1")?;
        let mut ins_fts = tx.prepare(
            "INSERT INTO changes_fts(rowid, key, title, keywords, summary, subjects, files) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )?;

        for members in groups.values() {
            let mut members = members.clone();
            members.sort_by_key(|&i| rows[i].time);
            let real: Vec<usize> = members
                .iter()
                .copied()
                .filter(|&i| {
                    let r = &rows[i];
                    !(r.sync
                        || is_merge_like(&r.subject, r.parents.len() > 1)
                        || repo.ignore_subjects.is_match(&r.subject))
                })
                .collect();
            if real.is_empty() {
                continue; // only sync merges and noise
            }
            let mut wis: Vec<i64> = members.iter().flat_map(|&i| rows[i].wis.iter().copied()).collect();
            wis.sort_unstable();
            wis.dedup();
            let mut prs: Vec<i64> = members.iter().filter_map(|&i| rows[i].pr).collect();
            prs.sort_unstable();
            prs.dedup();
            // A wide PR's work items are shown and searchable, but name other changes.
            let own_wi = members.iter().filter(|&&i| !rows[i].wide).flat_map(|&i| rows[i].wis.iter()).min();
            let key = if let Some(w) = own_wi {
                format!("wi:{w}")
            } else if let Some(p) = prs.first() {
                format!("pr:{p}")
            } else {
                format!("c:{}", rows[real[0]].sha)
            };
            let title_row = real.iter().copied().find(|&i| rows[i].pr.is_some()).unwrap_or(real[0]);
            let title = PR_RE.replace(rows[title_row].subject.trim(), "").to_string();
            let mut files: Vec<&str> = real.iter().flat_map(|&i| rows[i].files.lines()).collect();
            files.sort_unstable();
            files.dedup();
            let files_text = files.join("\n");
            let subjects: Vec<&str> = {
                let mut s: Vec<&str> = real.iter().map(|&i| rows[i].subject.as_str()).collect();
                s.dedup();
                s.extend(wis.iter().filter_map(|w| wi_titles.get(w)).map(String::as_str));
                s
            };
            let first_time = rows[members[0]].time;
            let last_time = rows[*members.last().unwrap()].time;
            ins_change.execute(params![
                repo_id,
                key,
                title,
                wis.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(" "),
                prs.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(" "),
                first_time,
                last_time,
                files_text,
                repo.name,
            ])?;
            let change_id = tx.last_insert_rowid();
            count += 1;

            // Classes: copies of the same commit (patch-id or subject). Non-merge commits carry
            // the work; when a change has only merges (a squashed PR), the merges are the work.
            let non_merge: Vec<usize> = real.iter().copied().filter(|&i| rows[i].parents.len() < 2).collect();
            let class_members = if non_merge.is_empty() { real.clone() } else { non_merge };
            let mut cdsu = Dsu::new(class_members.len());
            link_by(
                &mut cdsu,
                class_members.iter().enumerate().filter_map(|(k, &i)| rows[i].patch_id.clone().map(|p| (k, p))),
            );
            link_by(
                &mut cdsu,
                class_members
                    .iter()
                    .enumerate()
                    .filter(|(_, i)| rows[**i].norm.len() >= 12)
                    .map(|(k, &i)| (k, rows[i].norm.clone())),
            );
            let class_of: HashMap<usize, i64> =
                class_members.iter().enumerate().map(|(k, &i)| (i, cdsu.find(k) as i64)).collect();
            for &i in &members {
                let wis = rows[i].wis.iter().map(|w| w.to_string()).collect::<Vec<_>>().join(" ");
                upd_commit.execute(params![change_id, class_of.get(&i), rows[i].variant, repo_id, rows[i].sha, wis])?;
            }
            // Variant-only: every part of the work is, or the change itself says so.
            if class_members.iter().all(|&i| rows[i].variant) || repo.is_variant_subject(&title) {
                upd_variant.execute([change_id])?;
            }
            let (summary, keywords): (Option<String>, Option<String>) =
                tx.query_row("SELECT summary, keywords FROM changes WHERE id = ?1", [change_id], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?;
            ins_fts.execute(params![
                change_id,
                key.replace(':', " "),
                title,
                keywords.unwrap_or_default(),
                summary.unwrap_or_default(),
                subjects.join("\n"),
                files_text,
            ])?;
        }
    }
    tx.commit()?;
    Ok(count)
}
