//! Read side: search, presence, change detail, matrix, compare. Shared by the web UI and MCP.

use crate::config::{Config, RepoConfig};
use crate::git;
use crate::index::normalize_subject;
use anyhow::{Context, Result, bail};
use rusqlite::types::Value as SqlValue;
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
    /// Missing, and not expected: a variant-only change on the second line of a twin pair.
    Na,
}

impl Status {
    pub fn is_gap(self) -> bool {
        matches!(self, Status::Missing | Status::Partial)
    }
}

#[derive(Serialize, Debug)]
pub struct Presence {
    pub branch: String,
    pub status: Status,
    /// "branch" or "env"
    pub kind: String,
}

pub struct Branch {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub git_ref: Option<String>,
    pub tip: Option<String>,
}

impl Branch {
    pub fn is_env(&self) -> bool {
        self.kind == "env"
    }

    /// Where variant-only changes are not expected: a twin's second line, or an environment
    /// deployed from one.
    fn is_base_line(&self, rc: Option<&RepoConfig>) -> bool {
        rc.is_some_and(|c| c.is_base_line(&self.name) || self.git_ref.as_deref().is_some_and(|r| c.is_base_line(r)))
    }
}

/// Narrows search and the matrix. The SQL parts (dates, author, variant-only, work item type and state) are applied in
/// the query; the status conditions after presence is known. Every condition must hold.
#[derive(Default, Debug)]
pub struct Filter {
    /// (branch or environment name, the statuses that pass)
    pub has: Vec<(String, Vec<Status>)>,
    /// Unix seconds: the change's last commit at or after `since`, at or before `before`.
    pub since: Option<i64>,
    pub before: Option<i64>,
    /// Part of a commit author's name, any case.
    pub author: Option<String>,
    /// Some(false) leaves variant-only changes out, Some(true) keeps only them.
    pub variant: Option<bool>,
    pub wi_type: Option<String>,
    pub wi_state: Option<String>,
    /// The order of the results. It is not a condition, so it does not make a filter non-empty.
    pub sort: Sort,
}

/// How results are ordered. `Best` ranks search by match; the matrix, which has no ranking, lists newest first.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sort {
    #[default]
    Best,
    Newest,
    Oldest,
    /// Title A to Z, any case.
    Title,
    /// Most tracked branches lacking the change first.
    Missing,
}

impl Sort {
    pub fn parse(word: Option<&str>) -> Result<Sort> {
        Ok(match word.map(str::trim).unwrap_or("") {
            "" | "best" => Sort::Best,
            "newest" => Sort::Newest,
            "oldest" => Sort::Oldest,
            "title" => Sort::Title,
            "missing" => Sort::Missing,
            w => bail!("bad sort {w:?}: use best, newest, oldest, title or missing"),
        })
    }
}

/// Puts `ids` in `sort` order (ties newest first). `Best` leaves them as they are.
fn sort_ids(conn: &Connection, ids: &mut [i64], sort: Sort, pres: &HashMap<i64, Vec<Presence>>) -> Result<()> {
    if sort == Sort::Best {
        return Ok(());
    }
    let mut st = conn.prepare("SELECT last_time, lower(title) FROM changes WHERE id = ?1")?;
    let mut info: HashMap<i64, (i64, String)> = HashMap::new();
    for &id in ids.iter() {
        info.insert(id, st.query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))?);
    }
    let gaps =
        |id: &i64| pres.get(id).map_or(0, |v| v.iter().filter(|x| x.kind == "branch" && x.status.is_gap()).count());
    ids.sort_by(|a, b| {
        let (ta, na) = &info[a];
        let (tb, nb) = &info[b];
        let newest = tb.cmp(ta);
        match sort {
            Sort::Oldest => ta.cmp(tb),
            Sort::Title => na.cmp(nb).then(newest),
            Sort::Missing => gaps(b).cmp(&gaps(a)).then(newest),
            Sort::Best | Sort::Newest => newest,
        }
    });
    Ok(())
}

/// The status words a condition may use: `on` is on the branch either way, `gap` missing all or part of it.
pub fn statuses(word: &str) -> Result<Vec<Status>> {
    Ok(match word {
        "on" => vec![Status::Direct, Status::Cp],
        "direct" => vec![Status::Direct],
        "cp" => vec![Status::Cp],
        "partial" => vec![Status::Partial],
        "missing" => vec![Status::Missing],
        "gap" => vec![Status::Missing, Status::Partial],
        "na" => vec![Status::Na],
        _ => bail!("unknown status {word:?}: use on, direct, cp, partial, missing, gap or na"),
    })
}

/// Unix seconds at the start of a `YYYY-MM-DD` day, UTC.
pub fn day_start(date: &str) -> Result<i64> {
    let parts: Vec<i64> = date
        .trim()
        .split('-')
        .map(|p| p.parse::<i64>())
        .collect::<Result<_, _>>()
        .map_err(|_| anyhow::anyhow!("bad date {date:?}: use YYYY-MM-DD"))?;
    let [y, m, d] = parts[..] else { bail!("bad date {date:?}: use YYYY-MM-DD") };
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        bail!("bad date {date:?}: use YYYY-MM-DD");
    }
    // Days from 1970-01-01 (Howard Hinnant's days_from_civil).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Ok((era * 146_097 + doe - 719_468) * 86_400)
}

impl Filter {
    /// From the web API's query parameters, all optional: `has` is `status@branch` conditions joined by commas,
    /// `since` and `before` are days (YYYY-MM-DD, `before` counts the whole day), `variant` is `hide` or `only`.
    #[allow(clippy::too_many_arguments)]
    pub fn parse(
        has: Option<&str>,
        since: Option<&str>,
        before: Option<&str>,
        author: Option<&str>,
        variant: Option<&str>,
        wi_type: Option<&str>,
        wi_state: Option<&str>,
    ) -> Result<Filter> {
        let given = |v: Option<&str>| v.map(str::trim).filter(|v| !v.is_empty()).map(str::to_string);
        let mut f = Filter::default();
        for cond in has.unwrap_or("").split(',').map(str::trim).filter(|c| !c.is_empty()) {
            let (word, branch) =
                cond.split_once('@').ok_or_else(|| anyhow::anyhow!("bad condition {cond:?}: use status@branch"))?;
            f.has.push((branch.to_string(), statuses(word)?));
        }
        f.since = given(since).map(|d| day_start(&d)).transpose()?;
        f.before = given(before).map(|d| day_start(&d).map(|t| t + 86_399)).transpose()?;
        f.author = given(author);
        f.variant = match given(variant).as_deref() {
            None | Some("show") => None,
            Some("hide") => Some(false),
            Some("only") => Some(true),
            Some(v) => bail!("bad variant {v:?}: use show, hide or only"),
        };
        f.wi_type = given(wi_type);
        f.wi_state = given(wi_state);
        Ok(f)
    }

    pub fn is_empty(&self) -> bool {
        self.has.is_empty() && !self.has_sql()
    }

    fn has_sql(&self) -> bool {
        self.since.is_some()
            || self.before.is_some()
            || self.author.is_some()
            || self.variant.is_some()
            || self.wi_type.is_some()
            || self.wi_state.is_some()
    }

    /// ` AND …` over `changes ch`, with its values pushed onto `args` (for plain `?` placeholders).
    fn sql(&self, args: &mut Vec<SqlValue>) -> String {
        let mut s = String::new();
        if let Some(t) = self.since {
            s.push_str(" AND ch.last_time >= ?");
            args.push(t.into());
        }
        if let Some(t) = self.before {
            s.push_str(" AND ch.last_time <= ?");
            args.push(t.into());
        }
        if let Some(a) = &self.author {
            s.push_str(
                " AND EXISTS (SELECT 1 FROM commits c WHERE c.change_id = ch.id AND c.author LIKE ? ESCAPE '\\')",
            );
            args.push(format!("%{}%", like_escape(a)).into());
        }
        if let Some(v) = self.variant {
            s.push_str(if v { " AND ch.variant = 1" } else { " AND ch.variant = 0" });
        }
        for (col, val) in [("type", &self.wi_type), ("state", &self.wi_state)] {
            if let Some(v) = val {
                s.push_str(&format!(
                    " AND EXISTS (SELECT 1 FROM work_items w WHERE w.repo = (SELECT name FROM repos WHERE id = ch.repo_id)
                       AND ' ' || ch.work_items || ' ' LIKE '% ' || w.id || ' %' AND w.{col} = ?)"
                ));
                args.push(v.clone().into());
            }
        }
        s
    }

    /// Whether a change's presence meets every status condition.
    fn passes(&self, presence: Option<&Vec<Presence>>) -> bool {
        self.has.iter().all(|(branch, ok)| {
            presence.and_then(|p| p.iter().find(|x| &x.branch == branch)).is_some_and(|x| ok.contains(&x.status))
        })
    }

    /// `ids` (in order) that pass the SQL part.
    fn keep(&self, conn: &Connection, ids: Vec<i64>) -> Result<Vec<i64>> {
        if ids.is_empty() || !self.has_sql() {
            return Ok(ids);
        }
        let mut args: Vec<SqlValue> = ids.iter().map(|&i| i.into()).collect();
        let marks = vec!["?"; ids.len()].join(",");
        let sql = format!("SELECT ch.id FROM changes ch WHERE ch.id IN ({marks}){}", self.sql(&mut args));
        let ok: HashSet<i64> =
            conn.prepare(&sql)?.query_map(params_from_iter(args), |r| r.get(0))?.collect::<Result<_, _>>()?;
        Ok(ids.into_iter().filter(|i| ok.contains(i)).collect())
    }
}

fn like_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

/// What the filters can choose from in a repo (or all): authors by number of commits, work item types and states.
pub fn facets(conn: &Connection, repo: Option<&str>) -> Result<Value> {
    let rid = match repo {
        Some(r) => Some(repo_id(conn, r)?),
        None => None,
    };
    let list = |sql: &str, arg: Option<Value>| -> Result<Vec<String>> {
        let mut st = conn.prepare(sql)?;
        let v: Vec<String> = match arg {
            Some(Value::Number(n)) => st.query_map([n.as_i64()], |r| r.get(0))?.collect::<Result<_, _>>()?,
            Some(Value::String(s)) => st.query_map([s], |r| r.get(0))?.collect::<Result<_, _>>()?,
            _ => st.query_map([Option::<i64>::None], |r| r.get(0))?.collect::<Result<_, _>>()?,
        };
        Ok(v)
    };
    let authors = list(
        "SELECT author FROM commits WHERE change_id IS NOT NULL AND author <> '' AND (?1 IS NULL OR repo_id = ?1)
         GROUP BY author ORDER BY COUNT(*) DESC LIMIT 300",
        rid.map(|r| json!(r)),
    )?;
    let repo_arg = repo.map(|r| json!(r));
    let types = list(
        "SELECT DISTINCT type FROM work_items WHERE type <> '' AND (?1 IS NULL OR repo = ?1) ORDER BY type",
        repo_arg.clone(),
    )?;
    let states = list(
        "SELECT DISTINCT state FROM work_items WHERE state <> '' AND (?1 IS NULL OR repo = ?1) ORDER BY state",
        repo_arg,
    )?;
    Ok(json!({ "authors": authors, "types": types, "states": states }))
}

fn repo_cfg<'a>(cfg: &'a Config, name: &str) -> Result<&'a RepoConfig> {
    cfg.repos.iter().find(|r| r.name == name).with_context(|| format!("unknown repo {name}"))
}

fn repo_id(conn: &Connection, name: &str) -> Result<i64> {
    conn.query_row("SELECT id FROM repos WHERE name = ?1", [name], |r| r.get(0))
        .with_context(|| format!("repo {name} is not indexed yet"))
}

/// Tracked branches by name, then environments in config order.
pub fn branches(conn: &Connection, cfg: Option<&RepoConfig>, repo_id: i64) -> Result<Vec<Branch>> {
    let mut st =
        conn.prepare("SELECT id, name, kind, ref, tip FROM branches WHERE repo_id = ?1 ORDER BY kind = 'env', name")?;
    let mut rows: Vec<Branch> = st
        .query_map([repo_id], |r| {
            Ok(Branch { id: r.get(0)?, name: r.get(1)?, kind: r.get(2)?, git_ref: r.get(3)?, tip: r.get(4)? })
        })?
        .collect::<Result<_, _>>()?;
    if let Some(c) = cfg {
        let pos = |n: &str| c.environments.iter().position(|e| e.name == n).unwrap_or(usize::MAX);
        rows.sort_by_key(|b| (b.is_env(), if b.is_env() { pos(&b.name) } else { 0 }));
    }
    Ok(rows)
}

fn repo_name(conn: &Connection, repo_id: i64) -> Result<String> {
    Ok(conn.query_row("SELECT name FROM repos WHERE id = ?1", [repo_id], |r| r.get(0))?)
}

pub fn repos(conn: &Connection, cfg: &Config) -> Result<Value> {
    let mut out = Vec::new();
    for r in &cfg.repos {
        let id = repo_id(conn, &r.name).ok();
        let mut envs = Vec::new();
        let (branches, changes, enriched) = match id {
            Some(id) => {
                let all = branches(conn, Some(r), id)?;
                let note = |n: &str| r.environments.iter().find(|e| e.name == n).and_then(|e| e.note.as_deref());
                envs = all
                    .iter()
                    .filter(|b| b.is_env())
                    .map(|b| json!({ "name": b.name, "ref": b.git_ref, "note": note(&b.name) }))
                    .collect();
                let b: Vec<String> = all.into_iter().filter(|b| !b.is_env()).map(|b| b.name).collect();
                let (c, e): (i64, i64) =
                    conn.query_row("SELECT COUNT(*), COUNT(summary) FROM changes WHERE repo_id = ?1", [id], |r| {
                        Ok((r.get(0)?, r.get(1)?))
                    })?;
                (b, c, e)
            }
            None => (vec![], 0, 0),
        };
        // Set once a repo has been indexed to the end.
        let ready: bool =
            conn.query_row("SELECT COUNT(*) FROM repos WHERE name = ?1 AND rebuild_key IS NOT NULL", [&r.name], |x| {
                x.get(0)
            })?;
        let titles: i64 = conn.query_row("SELECT COUNT(*) FROM work_items WHERE repo = ?1", [&r.name], |x| x.get(0))?;
        out.push(json!({
            "name": r.name, "indexed": id.is_some(), "ready": ready, "branches": branches, "environments": envs,
            "changes": changes, "enriched": enriched, "work_item_titles": titles,
            "twins": r.twins, "variant_label": r.variant_label,
        }));
    }
    Ok(json!(out))
}

/// Presence of each change on each tracked branch and environment of its repo.
pub fn presence(conn: &Connection, cfg: &Config, change_ids: &[i64]) -> Result<HashMap<i64, Vec<Presence>>> {
    if change_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let marks = vec!["?"; change_ids.len()].join(",");
    // (change, class) -> (origin sha, time, all shas, variant-only)
    type Class = (String, i64, Vec<String>, bool);
    let mut classes: HashMap<i64, BTreeMap<i64, Class>> = HashMap::new();
    let mut repo_of: HashMap<i64, i64> = HashMap::new();
    {
        let mut st = conn.prepare(&format!(
            "SELECT change_id, class_id, sha, time, repo_id, variant FROM commits WHERE change_id IN ({marks}) AND class_id IS NOT NULL"
        ))?;
        let mut rows = st.query(params_from_iter(change_ids))?;
        while let Some(r) = rows.next()? {
            let (cid, class, sha, time, rid): (i64, i64, String, i64, i64) =
                (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?);
            repo_of.insert(cid, rid);
            let v: bool = r.get(5)?;
            let e = classes.entry(cid).or_default().entry(class).or_insert_with(|| (sha.clone(), time, vec![], false));
            e.3 |= v;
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
    let variant: HashSet<i64> = {
        let mut st = conn.prepare(&format!("SELECT id FROM changes WHERE id IN ({marks}) AND variant = 1"))?;
        st.query_map(params_from_iter(change_ids), |r| r.get(0))?.collect::<Result<_, _>>()?
    };
    let mut branch_cache: HashMap<i64, (Vec<Branch>, Option<&RepoConfig>)> = HashMap::new();
    let mut out = HashMap::new();
    for (&cid, cls) in &classes {
        let rid = repo_of[&cid];
        if let std::collections::hash_map::Entry::Vacant(e) = branch_cache.entry(rid) {
            let rc = repo_cfg(cfg, &repo_name(conn, rid)?).ok();
            e.insert((branches(conn, rc, rid)?, rc));
        }
        let (bl, rc) = &branch_cache[&rid];
        let mut list = Vec::new();
        for b in bl {
            let bid = &b.id;
            let base = b.is_base_line(*rc);
            let (mut direct, mut copied, mut total) = (0, 0, 0);
            for (origin, _, shas, v) in cls.values() {
                if on.get(origin).is_some_and(|s| s.contains(bid)) {
                    direct += 1;
                } else if shas.iter().any(|s| on.get(s).is_some_and(|b| b.contains(bid))) {
                    copied += 1;
                } else if base && *v {
                    continue; // a variant-only part the base line is not meant to have
                }
                total += 1;
            }
            let status = if total == 0 {
                Status::Na
            } else if direct == total {
                Status::Direct
            } else if direct + copied == total {
                Status::Cp
            } else if direct + copied > 0 {
                Status::Partial
            } else if variant.contains(&cid) && b.is_base_line(*rc) {
                Status::Na
            } else {
                Status::Missing
            };
            list.push(Presence { branch: b.name.clone(), status, kind: b.kind.clone() });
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
    let pres = presence(conn, cfg, ids)?;
    let marks = vec!["?"; ids.len()].join(",");
    let mut st = conn.prepare(&format!(
        "SELECT ch.id, r.name, ch.key, ch.title, ch.work_items, ch.prs, ch.first_time, ch.last_time, ch.files, ch.summary, ch.keywords, ch.variant
         FROM changes ch JOIN repos r ON r.id = ch.repo_id WHERE ch.id IN ({marks})"
    ))?;
    let mut wi_st =
        conn.prepare("SELECT title, type, state FROM work_items WHERE repo = ?1 AND id = ?2 AND title <> ''")?;
    let mut by_id: HashMap<i64, Value> = HashMap::new();
    let mut rows = st.query(params_from_iter(ids))?;
    while let Some(r) = rows.next()? {
        let id: i64 = r.get(0)?;
        let repo: String = r.get(1)?;
        let key: String = r.get(2)?;
        let files: String = r.get::<_, Option<String>>(8)?.unwrap_or_default();
        let file_list: Vec<&str> = files.lines().collect();
        let rc = repo_cfg(cfg, &repo).ok();
        let wis: Vec<String> =
            r.get::<_, Option<String>>(4)?.unwrap_or_default().split_whitespace().map(str::to_string).collect();
        let prs: Vec<String> =
            r.get::<_, Option<String>>(5)?.unwrap_or_default().split_whitespace().map(str::to_string).collect();
        let mut wi_links: Vec<Value> = Vec::new();
        for w in &wis {
            let info: Option<(String, Option<String>, Option<String>)> = wi_st
                .query_row(params![repo, w.parse::<i64>().unwrap_or(0)], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?)))
                .ok();
            let (title, kind, state) = info.map_or((None, None, None), |(t, k, s)| (Some(t), k, s));
            wi_links.push(json!({
                "id": w, "url": rc.and_then(|c| c.work_item_url.as_deref()).map(|t| fill(t, &[("id", w)])),
                "title": title, "type": kind, "state": state,
            }));
        }
        let variant: bool = r.get(11)?;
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
                "variant": variant, "variant_label": if variant { rc.map(|c| c.variant_label.as_str()) } else { None },
            }),
        );
    }
    Ok(ids.iter().filter_map(|i| by_id.remove(i)).collect())
}

/// The words of free text, lowercased: two characters or more.
fn fts_terms(q: &str) -> Vec<String> {
    q.split(|c: char| !c.is_alphanumeric()).filter(|t| t.chars().count() >= 2).map(str::to_lowercase).collect()
}

/// Endings that make another form of the same word, longest first.
const SUFFIXES: [&str; 17] = [
    "ications", "ication", "ations", "ation", "ings", "ing", "ions", "ion", "ies", "ied", "ers", "er", "ed", "es",
    "ly", "s", "y",
];

/// A word's stem: one common ending off, then a final `e`, keeping at least four letters. `notified`, `notify` and
/// `notification` share `notif`, and `handled` and `handle` share `handl`, but `legacy` (`legac`) is not `legal`.
/// The web UI marks matched words by the same rule (`base` in web/app.js).
fn stem(t: &str) -> String {
    let mut w = t;
    for x in SUFFIXES {
        if let Some(rest) = w.strip_suffix(x).filter(|r| r.chars().count() >= 4) {
            w = rest;
            break;
        }
    }
    match w.strip_suffix('e') {
        Some(rest) if w.chars().count() > 4 => rest.to_string(),
        _ => w.to_string(),
    }
}

/// FTS5 query: every word as a prefix term, joined by `op`.
fn fts_join(terms: &[String], op: &str, stemmed: bool) -> String {
    terms.iter().map(|t| format!("\"{}\"*", if stemmed { stem(t) } else { t.clone() })).collect::<Vec<_>>().join(op)
}

/// FTS5 query from free text: any word, as a prefix term.
fn fts_query(q: &str) -> Option<String> {
    let terms = fts_terms(q);
    (!terms.is_empty()).then(|| fts_join(&terms, " OR ", false))
}

/// Search tiers, best first: changes that have every word, then every word or its stem, then any of them.
/// Each tier is ranked by BM25 with the title and keywords weighted above summary, subjects and paths.
fn fts_tiers(q: &str) -> Vec<String> {
    let terms = fts_terms(q);
    if terms.is_empty() {
        return vec![];
    }
    let mut tiers: Vec<String> = Vec::new();
    for t in [fts_join(&terms, " AND ", false), fts_join(&terms, " AND ", true), fts_join(&terms, " OR ", true)] {
        if !tiers.contains(&t) {
            tiers.push(t);
        }
    }
    tiers
}

pub fn search(conn: &Connection, cfg: &Config, q: &str, repo: Option<&str>, limit: usize) -> Result<Value> {
    search_filtered(conn, cfg, q, repo, limit, &Filter::default())
}

/// Search narrowed by `f`. With no text but a filter, lists what passes, newest first.
pub fn search_filtered(
    conn: &Connection,
    cfg: &Config,
    q: &str,
    repo: Option<&str>,
    limit: usize,
    f: &Filter,
) -> Result<Value> {
    let q = q.trim();
    let rid = match repo {
        Some(r) => Some(repo_id(conn, r)?),
        None => None,
    };
    // Status conditions are checked after the query, so it fetches more to choose from. So does any order but best
    // match: it applies to every match, not just the best ones.
    let ranked = f.sort == Sort::Best;
    let fetch = if f.has.is_empty() && ranked { limit } else { 5000 };
    // Exact hits first: a work item, PR or commit.
    let mut ids: Vec<i64> = f.keep(conn, exact(conn, q, repo)?)?;
    // One query per tier (none with no text but a filter), each adding what earlier ones did not find.
    let tiers: Vec<Option<String>> = match fts_tiers(q) {
        t if !t.is_empty() => t.into_iter().map(Some).collect(),
        _ if q.is_empty() && !f.is_empty() => vec![None],
        _ => vec![],
    };
    let exact_hits = ids.len();
    for m in tiers {
        // Ordered by anything but match, the results are the strongest tier that finds something: "oldest" means the
        // oldest change with every word, not the oldest with any of them.
        if ids.len() >= fetch || (!ranked && ids.len() > exact_hits) {
            break;
        }
        let mut args: Vec<SqlValue> = Vec::new();
        let mut sql = match m {
            Some(m) => {
                args.push(m.into());
                "SELECT f.rowid FROM changes_fts f JOIN changes ch ON ch.id = f.rowid WHERE changes_fts MATCH ?"
            }
            None => "SELECT ch.id FROM changes ch WHERE 1",
        }
        .to_string();
        if let Some(r) = rid {
            sql.push_str(" AND ch.repo_id = ?");
            args.push(r.into());
        }
        sql.push_str(&f.sql(&mut args));
        sql.push_str(if q.is_empty() {
            " ORDER BY ch.last_time DESC LIMIT ?"
        } else {
            " ORDER BY bm25(changes_fts, 2.0, 10.0, 6.0, 4.0, 3.0, 1.0) LIMIT ?"
        });
        args.push((fetch as i64).into());
        let found: Vec<i64> =
            conn.prepare(&sql)?.query_map(params_from_iter(args), |r| r.get(0))?.collect::<Result<_, _>>()?;
        for id in found {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    if !f.has.is_empty() || f.sort == Sort::Missing {
        let pres = presence(conn, cfg, &ids)?;
        ids.retain(|id| f.passes(pres.get(id)));
        sort_ids(conn, &mut ids, f.sort, &pres)?;
    } else {
        sort_ids(conn, &mut ids, f.sort, &HashMap::new())?;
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
    // A cherry-pick plan for every tracked branch that lacks some of the change.
    let gaps: Vec<String> = c["presence"]
        .as_array()
        .map(|p| {
            p.iter()
                .filter(|x| x["kind"] == "branch" && (x["status"] == "missing" || x["status"] == "partial"))
                .filter_map(|x| x["branch"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let mut ports = Vec::new();
    for b in gaps {
        let mut plan = port_plan(conn, cfg, id, &b)?;
        if let Some(t) = &cfg.porter_url {
            let shas: Vec<&str> = plan["commits"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|x| x["skip"] != true)
                .filter_map(|x| x["sha"].as_str())
                .collect();
            let key = c["key"].as_str().unwrap_or_default();
            plan["url"] = json!(fill(t, &[("repo", &repo), ("key", key), ("branch", &b), ("shas", &shas.join(","))]));
        }
        ports.push(plan);
    }
    c["port"] = json!(ports);
    Ok(c)
}

/// The matrix narrowed by `f`. `total` counts every row that passes, of which the first `limit` are returned.
pub fn matrix(
    conn: &Connection,
    cfg: &Config,
    repo: &str,
    missing_only: bool,
    q: Option<&str>,
    limit: usize,
    f: &Filter,
) -> Result<Value> {
    let rid = repo_id(conn, repo)?;
    let bl = branches(conn, repo_cfg(cfg, repo).ok(), rid)?;
    let bnames: Vec<String> = bl.iter().map(|b| b.name.clone()).collect();
    let kinds: Vec<&str> = bl.iter().map(|b| b.kind.as_str()).collect();
    let mut args: Vec<SqlValue> = Vec::new();
    let mut sql = match q.and_then(fts_query) {
        Some(m) => {
            args.push(m.into());
            "SELECT ch.id FROM changes_fts f JOIN changes ch ON ch.id = f.rowid WHERE changes_fts MATCH ? AND ch.repo_id = ?"
        }
        None => "SELECT ch.id FROM changes ch WHERE ch.repo_id = ?",
    }
    .to_string();
    args.push(rid.into());
    sql.push_str(&f.sql(&mut args));
    sql.push_str(if f.sort == Sort::Oldest {
        " ORDER BY ch.last_time LIMIT 5000"
    } else {
        " ORDER BY ch.last_time DESC LIMIT 5000"
    });
    let ids: Vec<i64> =
        conn.prepare(&sql)?.query_map(params_from_iter(args), |r| r.get(0))?.collect::<Result<_, _>>()?;
    let pres = presence(conn, cfg, &ids)?;
    let mut keep: Vec<i64> = ids
        .into_iter()
        .filter(|id| {
            let p = pres.get(id);
            let any_gap = p.is_some_and(|v| v.iter().any(|x| x.kind == "branch" && x.status.is_gap()));
            (!missing_only || any_gap) && f.passes(p)
        })
        .collect();
    let total = keep.len();
    // Newest first is how the rows come; any other order is applied to all of them before the limit.
    sort_ids(conn, &mut keep, f.sort, &pres)?;
    keep.truncate(limit);
    let mut rows = Vec::new();
    let mut st = conn.prepare("SELECT key, title, last_time, variant FROM changes WHERE id = ?1")?;
    for id in keep {
        let (key, title, last, variant): (String, String, i64, bool) =
            st.query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        let cells: Vec<Value> = pres.get(&id).map(|p| p.iter().map(|x| json!(x.status)).collect()).unwrap_or_default();
        rows.push(
            json!({ "id": id, "key": key, "title": title, "last_time": last, "variant": variant, "cells": cells }),
        );
    }
    Ok(json!({ "branches": bnames, "kinds": kinds, "rows": rows, "total": total }))
}

/// What is on the first-parent line of `source` and missing on `destination`, oldest first,
/// the way a manual first-parent sync lists it: a commit counts as already there when the destination has a
/// commit with the same patch-id or the same subject. Either side may be an environment. When
/// the destination is the second line of a twin pair, variant-only commits are listed apart.
pub fn compare(conn: &Connection, cfg: &Config, repo: &str, source: &str, destination: &str) -> Result<Value> {
    let rc = repo_cfg(cfg, repo)?;
    let rid = repo_id(conn, repo)?;
    let bl = branches(conn, Some(rc), rid)?;
    let find = |name: &str| -> Result<&Branch> {
        bl.iter()
            .find(|b| b.name == name)
            .with_context(|| format!("{name} is not a tracked branch or environment of {repo}"))
    };
    let (src, dst) = (find(source)?, find(destination)?);
    let dest_id = dst.id;
    let rev = |b: &Branch| b.tip.clone().unwrap_or_else(|| b.name.clone());
    let gap = git::first_parent_gap(&rc.path, &rev(src), &rev(dst), &cfg.since)?;
    let skip_variant = dst.is_base_line(Some(rc));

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
    let mut variant_only = Vec::new();
    let mut already = 0usize;
    let mut st = conn.prepare(
        "SELECT c.parents, c.subject, c.time, c.patch_id, c.norm_subject, ch.id, ch.key, ch.title,
                c.variant OR COALESCE(ch.variant, 0)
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
                r.get::<_, bool>(8)?,
            ))
        });
        let Ok((parents, subject, time, pid, norm, cid, key, title, variant)) = row else { continue };
        let merge = parents.split_whitespace().count() > 1;
        let norm = if norm.is_empty() { normalize_subject(&subject) } else { norm };
        let present =
            pid.as_ref().is_some_and(|p| dest_pids.contains(p)) || (norm.len() >= 12 && dest_subjects.contains(&norm));
        if present {
            already += 1;
            continue;
        }
        let row = json!({
            "sha": sha, "subject": subject, "time": time, "merge": merge,
            "cherry_pick": cherry_pick(&sha, merge),
            "change": cid.map(|id| json!({ "id": id, "key": key, "title": title })),
        });
        if skip_variant && variant {
            variant_only.push(row);
        } else {
            missing.push(row);
        }
    }
    Ok(json!({
        "repo": repo, "source": source, "destination": destination, "missing": missing,
        "variant_only": variant_only, "variant_label": rc.variant_label, "already_there": already,
    }))
}

fn cherry_pick(sha: &str, merge: bool) -> String {
    let short = &sha[..sha.len().min(10)];
    if merge { format!("git cherry-pick -m 1 {short}") } else { format!("git cherry-pick {short}") }
}

/// Branch-name-safe text: letters, digits, '.', '_' and '-'.
fn slug(s: &str) -> String {
    let mut out = String::new();
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
            out.push(ch);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').to_string()
}

/// The commits to cherry-pick, oldest first, to bring a change onto `branch`, and a script
/// that does it on a new local branch. When nothing of the change is there yet and it came in
/// through pull request merges, the PR merges on the first-parent line of one source branch
/// that has the whole change are picked with -m 1 (as a manual first-parent sync does; one
/// source, so a fix merged into several lines by several PRs is not applied twice). Otherwise
/// each missing part is picked on its own. Variant-only commits are commented out when
/// `branch` is the second line of a twin pair.
pub fn port_plan(conn: &Connection, cfg: &Config, change_id: i64, branch: &str) -> Result<Value> {
    let (rid, key, title, change_variant): (i64, String, String, bool) = conn
        .query_row("SELECT repo_id, key, title, variant FROM changes WHERE id = ?1", [change_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .with_context(|| format!("no change {change_id}"))?;
    let repo = repo_name(conn, rid)?;
    let rc = repo_cfg(cfg, &repo).ok();
    let bl = branches(conn, rc, rid)?;
    let b = bl
        .iter()
        .find(|b| b.name == branch && !b.is_env())
        .with_context(|| format!("{branch} is not a tracked branch of {repo}"))?;
    let skip_variant = b.is_base_line(rc);

    struct C {
        sha: String,
        subject: String,
        time: i64,
        merge: bool,
        pr: Option<i64>,
        class: Option<i64>,
        variant: bool,
        on_branch: bool,
        /// Tracked branches it is on, and those where it is on the first-parent line.
        on: HashSet<i64>,
        fp: HashSet<i64>,
    }
    let mut st = conn.prepare(
        "SELECT c.sha, c.subject, c.time, c.parents, c.pr, c.class_id, c.variant
         FROM commits c WHERE c.change_id = ?1 ORDER BY c.time",
    )?;
    let mut commits: Vec<C> = st
        .query_map(params![change_id], |r| {
            Ok(C {
                sha: r.get(0)?,
                subject: r.get(1)?,
                time: r.get(2)?,
                merge: r.get::<_, String>(3)?.split_whitespace().count() > 1,
                pr: r.get(4)?,
                class: r.get(5)?,
                variant: r.get(6)?,
                on_branch: false,
                on: HashSet::new(),
                fp: HashSet::new(),
            })
        })?
        .collect::<Result<_, _>>()?;
    let branch_ids: HashSet<i64> = bl.iter().filter(|x| !x.is_env()).map(|x| x.id).collect();
    let mut on_st = conn.prepare("SELECT branch_id, fp FROM branch_commits WHERE sha = ?1")?;
    for c in &mut commits {
        for (bid, fp) in on_st.query_map([&c.sha], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, bool>(1)?)))?.flatten() {
            if branch_ids.contains(&bid) {
                c.on.insert(bid);
                if fp {
                    c.fp.insert(bid);
                }
            }
        }
        c.on_branch = c.on.contains(&b.id);
    }

    // class -> (earliest member, any member on the branch)
    let mut classes: BTreeMap<i64, (usize, bool)> = BTreeMap::new();
    for (i, c) in commits.iter().enumerate() {
        if let Some(k) = c.class {
            let e = classes.entry(k).or_insert((i, false));
            e.1 |= c.on_branch;
        }
    }
    let missing: Vec<usize> = classes.values().filter(|(_, on)| !on).map(|(i, _)| *i).collect();
    let none_there = !missing.is_empty() && missing.len() == classes.len();
    let mut picks: Vec<usize> = Vec::new();
    // On a base line a PR merge would also bring a variant-only part: pick parts one by one.
    let any_variant_part = commits.iter().any(|c| c.class.is_some() && c.variant);
    if none_there && !(skip_variant && any_variant_part) {
        // Source lines: every part of the change is on them. Take the one whose PR merges came
        // first (the line the work was done on).
        let has_all =
            |src: i64| classes.keys().all(|k| commits.iter().any(|c| c.class == Some(*k) && c.on.contains(&src)));
        let mut best: Option<(i64, Vec<usize>)> = None;
        for &src in branch_ids.iter().filter(|&&x| x != b.id) {
            if !has_all(src) {
                continue;
            }
            let merges: Vec<usize> = commits
                .iter()
                .enumerate()
                .filter(|(_, c)| c.merge && c.pr.is_some() && c.class.is_none() && c.fp.contains(&src))
                .map(|(i, _)| i)
                .collect();
            let Some(first) = merges.iter().map(|&i| commits[i].time).min() else { continue };
            let better = match &best {
                None => true,
                Some((s, m)) => {
                    let bf = m.iter().map(|&i| commits[i].time).min().unwrap_or(i64::MAX);
                    (first, src) < (bf, *s)
                }
            };
            if better {
                best = Some((src, merges));
            }
        }
        if let Some((_, m)) = best {
            // What the merges bring in (second-parent side); parts they do not bring, such as a
            // follow-up pushed straight onto the line, are picked on their own.
            let mut brought: HashSet<String> = HashSet::new();
            if let Some(rc) = rc {
                for &i in &m {
                    let sha = &commits[i].sha;
                    brought.extend(git::rev_list(&rc.path, &format!("{sha}^1..{sha}"), "1970-01-02")?);
                }
            }
            let left: Vec<usize> = classes
                .iter()
                .filter(|(k, _)| !commits.iter().any(|c| c.class == Some(**k) && brought.contains(&c.sha)))
                .map(|(_, (i, _))| *i)
                .collect();
            picks = m;
            picks.extend(left);
        }
    }
    if picks.is_empty() {
        picks = missing;
    }
    picks.sort_by_key(|&i| commits[i].time);

    let local = format!(
        "port/{}-to-{}",
        slug(&key.chars().take(20).collect::<String>()),
        slug(branch.rsplit('/').next().unwrap_or(branch))
    );
    let mut script = vec![format!("git switch -c {local} {branch}")];
    let mut list = Vec::new();
    for &i in &picks {
        let c = &commits[i];
        let skip = skip_variant && (c.variant || (change_variant && c.class.is_none()));
        let cmd = cherry_pick(&c.sha, c.merge);
        script.push(if skip {
            format!("# skip ({}): {cmd}", rc.map_or("variant only", |r| r.variant_label.as_str()))
        } else {
            cmd
        });
        list.push(json!({ "sha": c.sha, "subject": c.subject, "time": c.time, "merge": c.merge, "skip": skip }));
    }
    Ok(json!({
        "change": { "id": change_id, "key": key, "title": title }, "repo": repo, "branch": branch,
        "local_branch": local, "commits": list, "script": script.join("\n"),
    }))
}

/// Port plan for the best match of `q` (work item, PR, sha or text).
pub fn port(conn: &Connection, cfg: &Config, q: &str, branch: &str, repo: Option<&str>) -> Result<Value> {
    let hits = where_is(conn, cfg, q, repo)?;
    let id = hits.get(0).and_then(|c| c["id"].as_i64()).with_context(|| format!("no change matches {q}"))?;
    port_plan(conn, cfg, id, branch)
}

pub fn where_is(conn: &Connection, cfg: &Config, q: &str, repo: Option<&str>) -> Result<Value> {
    let ids = exact(conn, q, repo)?;
    if !ids.is_empty() {
        return Ok(json!(card(conn, cfg, &ids)?));
    }
    search(conn, cfg, q, repo, 5)
}
