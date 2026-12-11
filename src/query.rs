//! Read side: search, presence, change detail, matrix, compare. Shared by the web UI and MCP.

use crate::config::{Config, RepoConfig};
use crate::git;
use crate::index::normalize_subject;
use anyhow::{Context, Result, bail};
use rusqlite::{Connection, params, params_from_iter};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Serialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    /// The original commits are on the branch.
    Direct,
    /// Every part is on the branch, at least one as a copy (cherry-pick or replay).
    Cp,
    /// Some parts are on the branch, some are not.
    Partial,
    Missing,
}

#[derive(Serialize, Debug)]
pub struct Presence {
    pub branch: String,
    pub status: Status,
}

fn repo_cfg<'a>(cfg: &'a Config, name: &str) -> Result<&'a RepoConfig> {
    cfg.repos.iter().find(|r| r.name == name).with_context(|| format!("unknown repo {name}"))
}

fn repo_id(conn: &Connection, name: &str) -> Result<i64> {
    conn.query_row("SELECT id FROM repos WHERE name = ?1", [name], |r| r.get(0))
        .with_context(|| format!("repo {name} is not indexed yet"))
}

pub fn branches(conn: &Connection, repo_id: i64) -> Result<Vec<(i64, String)>> {
    let mut st = conn.prepare("SELECT id, name FROM branches WHERE repo_id = ?1 ORDER BY name")?;
    let rows = st.query_map([repo_id], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
    Ok(rows)
}

pub fn repos(conn: &Connection, cfg: &Config) -> Result<Value> {
    let mut out = Vec::new();
    for r in &cfg.repos {
        let id = repo_id(conn, &r.name).ok();
        let (branches, changes, enriched) = match id {
            Some(id) => {
                let b: Vec<String> = branches(conn, id)?.into_iter().map(|(_, n)| n).collect();
                let (c, e): (i64, i64) = conn.query_row(
                    "SELECT COUNT(*), COUNT(summary) FROM changes WHERE repo_id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                (b, c, e)
            }
            None => (vec![], 0, 0),
        };
        out.push(json!({ "name": r.name, "indexed": id.is_some(), "branches": branches, "changes": changes, "enriched": enriched, "twins": r.twins }));
    }
    Ok(json!(out))
}

/// Presence of each change on each tracked branch of its repo.
pub fn presence(conn: &Connection, change_ids: &[i64]) -> Result<HashMap<i64, Vec<Presence>>> {
    if change_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let marks = vec!["?"; change_ids.len()].join(",");
    // (change, class) -> (origin sha, all shas)
    let mut classes: HashMap<i64, BTreeMap<i64, (String, i64, Vec<String>)>> = HashMap::new();
    let mut repo_of: HashMap<i64, i64> = HashMap::new();
    {
        let mut st = conn.prepare(&format!(
            "SELECT change_id, class_id, sha, time, repo_id FROM commits WHERE change_id IN ({marks}) AND class_id IS NOT NULL"
        ))?;
        let mut rows = st.query(params_from_iter(change_ids))?;
        while let Some(r) = rows.next()? {
            let (cid, class, sha, time, rid): (i64, i64, String, i64, i64) = (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?);
            repo_of.insert(cid, rid);
            let e = classes.entry(cid).or_default().entry(class).or_insert_with(|| (sha.clone(), time, vec![]));
            if time < e.1 {
                e.0 = sha.clone();
                e.1 = time;
            }
            e.2.push(sha);
        }
    }
    // sha -> branches it is on
    let mut on: HashMap<String, HashSet<i64>> = HashMap::new();
    {
        let mut st = conn.prepare(&format!(
            "SELECT c.sha, bc.branch_id FROM commits c
             JOIN branch_commits bc ON bc.sha = c.sha
             JOIN branches b ON b.id = bc.branch_id AND b.repo_id = c.repo_id
             WHERE c.change_id IN ({marks}) AND c.class_id IS NOT NULL"
        ))?;
        let mut rows = st.query(params_from_iter(change_ids))?;
        while let Some(r) = rows.next()? {
            on.entry(r.get(0)?).or_default().insert(r.get(1)?);
        }
    }
    let mut branch_cache: HashMap<i64, Vec<(i64, String)>> = HashMap::new();
    let mut out = HashMap::new();
    for (&cid, cls) in &classes {
        let rid = repo_of[&cid];
        if !branch_cache.contains_key(&rid) {
            branch_cache.insert(rid, branches(conn, rid)?);
        }
        let mut list = Vec::new();
        for (bid, bname) in &branch_cache[&rid] {
            let (mut direct, mut copied) = (0, 0);
            for (origin, _, shas) in cls.values() {
                if on.get(origin).is_some_and(|s| s.contains(bid)) {
                    direct += 1;
                } else if shas.iter().any(|s| on.get(s).is_some_and(|b| b.contains(bid))) {
                    copied += 1;
                }
            }
            let total = cls.len();
            let status = if direct == total {
                Status::Direct
            } else if direct + copied == total {
                Status::Cp
            } else if direct + copied > 0 {
                Status::Partial
            } else {
                Status::Missing
            };
            list.push(Presence { branch: bname.clone(), status });
        }
        out.insert(cid, list);
    }
    Ok(out)
}

fn fill(template: &str, pairs: &[(&str, &str)]) -> String {
    let mut s = template.to_string();
    for (k, v) in pairs {
        s = s.replace(&format!("{{{k}}}"), &urlencode(v));
    }
    s
}

pub fn urlencode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn card(conn: &Connection, cfg: &Config, ids: &[i64]) -> Result<Vec<Value>> {
    if ids.is_empty() {
        return Ok(vec![]);
    }
    let pres = presence(conn, ids)?;
    let marks = vec!["?"; ids.len()].join(",");
    let mut st = conn.prepare(&format!(
        "SELECT ch.id, r.name, ch.key, ch.title, ch.work_items, ch.prs, ch.first_time, ch.last_time, ch.files, ch.summary, ch.keywords
         FROM changes ch JOIN repos r ON r.id = ch.repo_id WHERE ch.id IN ({marks})"
    ))?;
    let mut by_id: HashMap<i64, Value> = HashMap::new();
    let mut rows = st.query(params_from_iter(ids))?;
    while let Some(r) = rows.next()? {
        let id: i64 = r.get(0)?;
        let repo: String = r.get(1)?;
        let key: String = r.get(2)?;
        let files: String = r.get::<_, Option<String>>(8)?.unwrap_or_default();
        let file_list: Vec<&str> = files.lines().collect();
        let rc = repo_cfg(cfg, &repo).ok();
        let wis: Vec<String> = r.get::<_, Option<String>>(4)?.unwrap_or_default().split_whitespace().map(str::to_string).collect();
        let prs: Vec<String> = r.get::<_, Option<String>>(5)?.unwrap_or_default().split_whitespace().map(str::to_string).collect();
        let wi_links: Vec<Value> = wis
            .iter()
            .map(|w| json!({ "id": w, "url": rc.and_then(|c| c.work_item_url.as_deref()).map(|t| fill(t, &[("id", w)])) }))
            .collect();
        let pr_links: Vec<Value> = prs
            .iter()
            .map(|p| json!({ "id": p, "url": rc.and_then(|c| c.pr_url.as_deref()).map(|t| fill(t, &[("id", p)])) }))
            .collect();
        let presence = pres.get(&id).map(|p| serde_json::to_value(p).unwrap()).unwrap_or(json!([]));
        by_id.insert(
            id,
            json!({
                "id": id, "repo": repo, "key": key, "title": r.get::<_, String>(3)?,
                "work_items": wi_links, "prs": pr_links,
                "first_time": r.get::<_, i64>(6)?, "last_time": r.get::<_, i64>(7)?,
                "files": file_list.iter().take(40).collect::<Vec<_>>(), "file_count": file_list.len(),
                "summary": r.get::<_, Option<String>>(9)?, "keywords": r.get::<_, Option<String>>(10)?,
                "presence": presence,
            }),
        );
    }
    Ok(ids.iter().filter_map(|i| by_id.remove(i)).collect())
}

/// FTS5 query from free text: every word as a prefix term, OR-ed, ranked by BM25 with the
/// title and keywords weighted above summary, subjects and paths.
fn fts_query(q: &str) -> Option<String> {
    let terms: Vec<String> = q
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| t.chars().count() >= 2)
        .map(|t| format!("\"{}\"*", t.to_lowercase()))
        .collect();
    (!terms.is_empty()).then(|| terms.join(" OR "))
}

pub fn search(conn: &Connection, cfg: &Config, q: &str, repo: Option<&str>, limit: usize) -> Result<Value> {
    let q = q.trim();
    let mut ids: Vec<i64> = Vec::new();
    // Exact hits first: a work item, PR or commit.
    ids.extend(exact(conn, q, repo)?);
    if let Some(m) = fts_query(q) {
        let rid = match repo {
            Some(r) => Some(repo_id(conn, r)?),
            None => None,
        };
        let mut st = conn.prepare(
            "SELECT f.rowid FROM changes_fts f JOIN changes ch ON ch.id = f.rowid
             WHERE changes_fts MATCH ?1 AND (?2 IS NULL OR ch.repo_id = ?2)
             ORDER BY bm25(changes_fts, 2.0, 10.0, 6.0, 4.0, 3.0, 1.0) LIMIT ?3",
        )?;
        let found: Vec<i64> = st.query_map(params![m, rid, limit as i64], |r| r.get(0))?.collect::<Result<_, _>>()?;
        for id in found {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    ids.truncate(limit);
    Ok(json!(card(conn, cfg, &ids)?))
}

fn exact(conn: &Connection, q: &str, repo: Option<&str>) -> Result<Vec<i64>> {
    let q = q.trim_start_matches('#');
    let rid = match repo {
        Some(r) => Some(repo_id(conn, r)?),
        None => None,
    };
    if !q.is_empty() && q.chars().all(|c| c.is_ascii_digit()) {
        let mut st = conn.prepare(
            "SELECT id FROM changes WHERE (?2 IS NULL OR repo_id = ?2)
             AND (' ' || work_items || ' ' LIKE '% ' || ?1 || ' %' OR ' ' || prs || ' ' LIKE '% ' || ?1 || ' %')",
        )?;
        return Ok(st.query_map(params![q, rid], |r| r.get(0))?.collect::<Result<_, _>>()?);
    }
    if q.len() >= 7 && q.len() <= 40 && q.chars().all(|c| c.is_ascii_hexdigit()) {
        let mut st = conn.prepare(
            "SELECT DISTINCT change_id FROM commits WHERE sha LIKE ?1 || '%' AND change_id IS NOT NULL AND (?2 IS NULL OR repo_id = ?2)",
        )?;
        return Ok(st.query_map(params![q.to_lowercase(), rid], |r| r.get(0))?.collect::<Result<_, _>>()?);
    }
    Ok(vec![])
}

pub fn change(conn: &Connection, cfg: &Config, id: i64) -> Result<Value> {
    let mut cards = card(conn, cfg, &[id])?;
    let Some(mut c) = cards.pop() else { bail!("no change {id}") };
    let repo = c["repo"].as_str().unwrap_or_default().to_string();
    let rc = repo_cfg(cfg, &repo).ok();
    let mut st = conn.prepare(
        "SELECT c.sha, c.parents, c.author, c.time, c.subject, c.class_id,
                (SELECT group_concat(b.name, '\n') FROM branch_commits bc JOIN branches b ON b.id = bc.branch_id AND b.repo_id = c.repo_id WHERE bc.sha = c.sha)
         FROM commits c WHERE c.change_id = ?1 ORDER BY c.time",
    )?;
    let commits: Vec<Value> = st
        .query_map([id], |r| {
            let sha: String = r.get(0)?;
            let parents: String = r.get(1)?;
            let branches: String = r.get::<_, Option<String>>(6)?.unwrap_or_default();
            Ok(json!({
                "sha": sha, "merge": parents.split_whitespace().count() > 1, "author": r.get::<_, String>(2)?,
                "time": r.get::<_, i64>(3)?, "subject": r.get::<_, String>(4)?, "class": r.get::<_, Option<i64>>(5)?,
                "branches": branches.lines().collect::<Vec<_>>(),
                "url": rc.and_then(|c| c.commit_url.as_deref()).map(|t| fill(t, &[("sha", &sha)])),
            }))
        })?
        .collect::<Result<_, _>>()?;
    c["commits"] = json!(commits);
    if let Some(t) = &cfg.porter_url {
        let key = c["key"].as_str().unwrap_or_default().to_string();
        let shas: Vec<String> = commits.iter().filter(|x| x["class"].is_number()).filter_map(|x| x["sha"].as_str().map(str::to_string)).collect();
        let ports: Vec<Value> = c["presence"]
            .as_array()
            .map(|p| {
                p.iter()
                    .filter(|x| x["status"] == "missing" || x["status"] == "partial")
                    .map(|x| {
                        let b = x["branch"].as_str().unwrap_or_default();
                        json!({ "branch": b, "url": fill(t, &[("repo", &repo), ("key", &key), ("branch", b), ("shas", &shas.join(","))]) })
                    })
                    .collect()
            })
            .unwrap_or_default();
        c["port"] = json!(ports);
    }
    Ok(c)
}

pub fn matrix(conn: &Connection, cfg: &Config, repo: &str, missing_only: bool, q: Option<&str>, limit: usize) -> Result<Value> {
    let rid = repo_id(conn, repo)?;
    let bnames: Vec<String> = branches(conn, rid)?.into_iter().map(|(_, n)| n).collect();
    let ids: Vec<i64> = match q.and_then(fts_query) {
        Some(m) => {
            let mut st = conn.prepare(
                "SELECT ch.id FROM changes_fts f JOIN changes ch ON ch.id = f.rowid
                 WHERE changes_fts MATCH ?1 AND ch.repo_id = ?2 ORDER BY ch.last_time DESC LIMIT 5000",
            )?;
            st.query_map(params![m, rid], |r| r.get(0))?.collect::<Result<_, _>>()?
        }
        None => {
            let mut st = conn.prepare("SELECT id FROM changes WHERE repo_id = ?1 ORDER BY last_time DESC LIMIT 5000")?;
            st.query_map([rid], |r| r.get(0))?.collect::<Result<_, _>>()?
        }
    };
    let pres = presence(conn, &ids)?;
    let mut keep = Vec::new();
    for id in ids {
        let p = pres.get(&id);
        let any_gap = p.is_some_and(|v| v.iter().any(|x| matches!(x.status, Status::Missing | Status::Partial)));
        if !missing_only || any_gap {
            keep.push(id);
        }
        if keep.len() >= limit {
            break;
        }
    }
    let mut rows = Vec::new();
    let mut st = conn.prepare("SELECT key, title, last_time FROM changes WHERE id = ?1")?;
    for id in keep {
        let (key, title, last): (String, String, i64) = st.query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        let cells: Vec<Value> = pres
            .get(&id)
            .map(|p| p.iter().map(|x| json!(x.status)).collect())
            .unwrap_or_default();
        rows.push(json!({ "id": id, "key": key, "title": title, "last_time": last, "cells": cells }));
    }
    let _ = cfg;
    Ok(json!({ "branches": bnames, "rows": rows }))
}

/// What is on the first-parent line of `source` and missing on `destination`, oldest first,
/// the way a manual first-parent sync lists it: a commit counts as already there when the destination has a
/// commit with the same patch-id or the same subject.
pub fn compare(conn: &Connection, cfg: &Config, repo: &str, source: &str, destination: &str) -> Result<Value> {
    let rc = repo_cfg(cfg, repo)?;
    let rid = repo_id(conn, repo)?;
    let bid = |name: &str| -> Result<i64> {
        conn.query_row("SELECT id FROM branches WHERE repo_id = ?1 AND name = ?2", params![rid, name], |r| r.get(0))
            .with_context(|| format!("{name} is not a tracked branch of {repo}"))
    };
    let dest_id = bid(destination)?;
    bid(source)?;
    let gap = git::first_parent_gap(&rc.path, source, destination, &cfg.since)?;

    let (dest_pids, dest_subjects): (HashSet<String>, HashSet<String>) = {
        let mut st = conn.prepare(
            "SELECT c.patch_id, c.norm_subject FROM commits c JOIN branch_commits bc ON bc.sha = c.sha AND bc.branch_id = ?1 WHERE c.repo_id = ?2",
        )?;
        let mut pids = HashSet::new();
        let mut subs = HashSet::new();
        let mut rows = st.query(params![dest_id, rid])?;
        while let Some(r) = rows.next()? {
            if let Some(p) = r.get::<_, Option<String>>(0)? {
                pids.insert(p);
            }
            let s: String = r.get(1)?;
            if s.len() >= 12 {
                subs.insert(s);
            }
        }
        (pids, subs)
    };

    let mut missing = Vec::new();
    let mut already = 0usize;
    let mut st = conn.prepare(
        "SELECT c.parents, c.subject, c.time, c.patch_id, c.norm_subject, ch.id, ch.key, ch.title
         FROM commits c LEFT JOIN changes ch ON ch.id = c.change_id WHERE c.repo_id = ?1 AND c.sha = ?2",
    )?;
    for sha in gap {
        let row = st.query_row(params![rid, sha], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<i64>>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, Option<String>>(7)?,
            ))
        });
        let Ok((parents, subject, time, pid, norm, cid, key, title)) = row else { continue };
        let merge = parents.split_whitespace().count() > 1;
        let norm = if norm.is_empty() { normalize_subject(&subject) } else { norm };
        let present = pid.as_ref().is_some_and(|p| dest_pids.contains(p)) || (norm.len() >= 12 && dest_subjects.contains(&norm));
        if present {
            already += 1;
            continue;
        }
        missing.push(json!({
            "sha": sha, "subject": subject, "time": time, "merge": merge,
            "cherry_pick": if merge { format!("git cherry-pick -m 1 {}", &sha[..10]) } else { format!("git cherry-pick {}", &sha[..10]) },
            "change": cid.map(|id| json!({ "id": id, "key": key, "title": title })),
        }));
    }
    Ok(json!({ "repo": repo, "source": source, "destination": destination, "missing": missing, "already_there": already }))
}

pub fn where_is(conn: &Connection, cfg: &Config, q: &str, repo: Option<&str>) -> Result<Value> {
    let ids = exact(conn, q, repo)?;
    if !ids.is_empty() {
        return Ok(json!(card(conn, cfg, &ids)?));
    }
    search(conn, cfg, q, repo, 5)
}
