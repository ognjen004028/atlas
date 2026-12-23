//! Index-time "semantics": Claude writes a short summary and bilingual keywords for each
//! change once, so search stays a plain FTS5 query with no model in memory.

use crate::config::{Config, RepoConfig};
use anyhow::{Context, Result, bail};
use rusqlite::{Connection, params};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const BATCH: usize = 20;

pub fn claude_bin(cfg: &Config) -> Option<PathBuf> {
    if let Some(b) = &cfg.claude_bin {
        return Some(PathBuf::from(b));
    }
    if which("claude") {
        return Some(PathBuf::from("claude"));
    }
    // The Claude desktop app ships its own Claude Code; use the newest one.
    let base = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Claude-Data");
    let mut found: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for data in std::fs::read_dir(base).ok()?.flatten() {
        let cc = data.path().join("claude-code");
        for ver in std::fs::read_dir(cc).into_iter().flatten().flatten() {
            for build in std::fs::read_dir(ver.path()).into_iter().flatten().flatten() {
                let exe = build.path().join("claude.exe");
                if let Ok(m) = std::fs::metadata(&exe) {
                    found.push((m.modified().unwrap_or(std::time::UNIX_EPOCH), exe));
                }
            }
        }
    }
    found.sort();
    found.pop().map(|(_, p)| p)
}

/// Whether there is a Claude CLI, for a page that asks every second: looked up again after a minute at most.
pub fn has_claude(cfg: &Config) -> bool {
    static LAST: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
    if cfg.claude_bin.is_some() {
        return true;
    }
    let mut last = LAST.lock().unwrap();
    match *last {
        Some((at, there)) if at.elapsed() < Duration::from_secs(60) => there,
        _ => {
            let there = claude_bin(cfg).is_some();
            *last = Some((Instant::now(), there));
            there
        }
    }
}

fn which(name: &str) -> bool {
    let mut c = Command::new(name);
    c.arg("--version").stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    c.status().is_ok_and(|s| s.success())
}

#[derive(Debug, Deserialize)]
pub(crate) struct Item {
    pub key: String,
    pub summary: String,
    pub keywords: String,
}

pub(crate) struct Pending {
    pub key: String,
    pub title: String,
    pub subjects: Vec<String>,
    pub files: Vec<String>,
    pub work_items: Vec<String>,
}

/// One request to describe a batch. Outer error: the describer could not run, which stops the run. Inner error:
/// the reply was unusable, so the batch is asked again in halves.
pub(crate) type Reply = Result<std::result::Result<Vec<Item>, String>>;

pub fn pending_count(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row("SELECT COUNT(*) FROM changes WHERE summary IS NULL", [], |r| r.get(0))?)
}

/// Enriches up to `limit` changes, newest first. Returns how many were enriched.
pub fn run(conn: &Connection, cfg: &Config, limit: usize, progress: impl FnMut(usize, usize)) -> Result<usize> {
    let bin = claude_bin(cfg).context("claude CLI not found; set claude_bin in atlas.toml")?;
    run_with(conn, cfg, limit, progress, |repo, batch| ask(&bin, &cfg.enrich_model, repo, batch))
}

/// `run` with the describer passed in, so the batching and storing can be tested without the Claude CLI.
/// Each round takes up to `enrich_parallel` batches and describes them at once; only the describing runs in
/// parallel, the index is written from this thread.
pub(crate) fn run_with(
    conn: &Connection,
    cfg: &Config,
    limit: usize,
    mut progress: impl FnMut(usize, usize),
    describe: impl Fn(&RepoConfig, &[Pending]) -> Reply + Sync,
) -> Result<usize> {
    let mut done = 0usize;
    for repo in &cfg.repos {
        let Ok(rid) = conn.query_row("SELECT id FROM repos WHERE name = ?1", [&repo.name], |r| r.get::<_, i64>(0))
        else {
            continue;
        };
        while done < limit {
            let round = pending(conn, rid, (BATCH * cfg.enrich_parallel).min(limit - done))?;
            if round.is_empty() {
                break;
            }
            let batches: Vec<&[Pending]> = round.chunks(BATCH).collect();
            let replies: Vec<Result<Vec<Item>>> = std::thread::scope(|s| {
                let handles: Vec<_> = batches.iter().map(|b| s.spawn(|| ask_split(&describe, repo, b))).collect();
                handles.into_iter().map(|h| h.join().unwrap_or_else(|_| bail!("describing a batch panicked"))).collect()
            });
            // Store what every batch of the round described, then stop on the first that could not run.
            let mut failed = None;
            for (batch, reply) in batches.into_iter().zip(replies) {
                match reply {
                    Ok(items) => {
                        let n = store(conn, repo, rid, batch, items)?;
                        done += batch.len();
                        progress(done, n);
                    }
                    Err(e) => {
                        failed.get_or_insert(e);
                    }
                }
            }
            if let Some(e) = failed {
                return Err(e);
            }
        }
    }
    Ok(done)
}

/// Writes one batch's descriptions; returns how many there were.
fn store(conn: &Connection, repo: &RepoConfig, rid: i64, batch: &[Pending], items: Vec<Item>) -> Result<usize> {
    let tx = conn.unchecked_transaction()?;
    let mut n = 0;
    for it in items {
        let Some(p) = batch.iter().find(|p| p.key == it.key) else { continue };
        tx.execute(
            "INSERT OR REPLACE INTO enrich_cache(repo, key, summary, keywords) VALUES(?1, ?2, ?3, ?4)",
            params![repo.name, it.key, it.summary, it.keywords],
        )?;
        // By key, not id: a rebuild elsewhere (index, import) may have renumbered changes.
        tx.execute(
            "UPDATE changes SET summary = ?1, keywords = ?2 WHERE repo_id = ?3 AND key = ?4",
            params![it.summary, it.keywords, rid, p.key],
        )?;
        tx.execute(
            "UPDATE changes_fts SET summary = ?1, keywords = ?2 WHERE rowid = (SELECT id FROM changes WHERE repo_id = ?3 AND key = ?4)",
            params![it.summary, it.keywords, rid, p.key],
        )?;
        n += 1;
    }
    // Anything Claude skipped gets an empty summary so the loop moves on.
    for p in batch {
        tx.execute(
            "UPDATE changes SET summary = COALESCE(summary, '') WHERE repo_id = ?1 AND key = ?2",
            params![rid, p.key],
        )?;
    }
    tx.commit()?;
    Ok(n)
}

fn pending(conn: &Connection, rid: i64, n: usize) -> Result<Vec<Pending>> {
    let mut st = conn.prepare(
        "SELECT ch.id, ch.key, ch.title, ch.files, ch.work_items, r.name FROM changes ch JOIN repos r ON r.id = ch.repo_id
         WHERE ch.repo_id = ?1 AND ch.summary IS NULL ORDER BY ch.last_time DESC LIMIT ?2",
    )?;
    let mut sub = conn.prepare("SELECT DISTINCT subject FROM commits WHERE change_id = ?1 ORDER BY time LIMIT 6")?;
    let mut wi = conn.prepare("SELECT title FROM work_items WHERE repo = ?1 AND id = ?2 AND title <> ''")?;
    type Row = (i64, String, String, String, String, String);
    let rows: Vec<Row> = st
        .query_map(params![rid, n as i64], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                r.get::<_, Option<String>>(4)?.unwrap_or_default(),
                r.get(5)?,
            ))
        })?
        .collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    for (id, key, title, files, wis, repo) in rows {
        let subjects = sub.query_map([id], |r| r.get(0))?.collect::<Result<_, _>>()?;
        let work_items = wis
            .split_whitespace()
            .filter_map(|w| wi.query_row(params![repo, w.parse::<i64>().unwrap_or(0)], |r| r.get(0)).ok())
            .collect();
        out.push(Pending {
            key,
            title,
            subjects,
            files: files.lines().take(25).map(str::to_string).collect(),
            work_items,
        });
    }
    Ok(out)
}

/// Asks for a batch; when the reply is not valid JSON, asks again in halves, down to single
/// changes, which are skipped if they still fail. A failing CLI (sign-in, network) stops the run.
fn ask_split(
    describe: &impl Fn(&RepoConfig, &[Pending]) -> Reply,
    repo: &RepoConfig,
    batch: &[Pending],
) -> Result<Vec<Item>> {
    match describe(repo, batch)? {
        Ok(items) => Ok(items),
        Err(why) if batch.len() > 1 => {
            eprintln!("  reply for {} changes was not usable ({why}); asking in halves", batch.len());
            let (a, b) = batch.split_at(batch.len() / 2);
            let mut items = ask_split(describe, repo, a)?;
            items.extend(ask_split(describe, repo, b)?);
            Ok(items)
        }
        Err(why) => {
            eprintln!("  skipped {}: {why}", batch[0].key);
            Ok(vec![])
        }
    }
}

/// Outer error: claude could not be run or reported an error. Inner error: the reply was unusable.
fn ask(bin: &Path, model: &str, repo: &RepoConfig, batch: &[Pending]) -> Reply {
    let changes: Vec<_> = batch
        .iter()
        .map(|p| json!({ "key": p.key, "title": p.title, "work_items": p.work_items, "commits": p.subjects, "files": p.files }))
        .collect();
    let prompt = format!(
        "You index software changes from the git history of the \"{}\" repository so developers can search them.\n\
         For each change below, return one object {{\"key\", \"summary\", \"keywords\"}}.\n\
         - summary: one or two plain sentences: what the feature or fix does for users, and which area or module it lives in.\n\
         - keywords: 8 to 15 space-separated search terms in English, \
         including synonyms a developer might type and the module or component names from the file paths.\n\
         Reply with a JSON array only, no prose, no code fence. Do not use any tools.\n\nChanges:\n{}",
        repo.name,
        serde_json::to_string_pretty(&changes)?
    );
    let (ok, out, err) = claude(bin, model, &["--output-format", "json"], prompt)?;
    parse_reply(ok, &out, &err)
}

/// Runs the Claude CLI once, without tools or a saved session: whether it succeeded, its output and its errors.
/// `format` says how `input` and the output are written.
pub(crate) fn claude(bin: &Path, model: &str, format: &[&str], input: String) -> Result<(bool, String, String)> {
    let mut c = Command::new(bin);
    c.arg("-p").args(format);
    c.args(["--model", model, "--tools", "", "--strict-mcp-config", "--no-session-persistence"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    let mut child =
        c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().context("starting claude")?;
    let mut stdin = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(input.as_bytes());
    });
    let mut out = String::new();
    child.stdout.take().unwrap().read_to_string(&mut out)?;
    let mut err = String::new();
    child.stderr.take().unwrap().read_to_string(&mut err)?;
    let status = child.wait()?;
    let _ = writer.join();
    Ok((status.success(), out, err))
}

/// Reads the `claude -p --output-format json` envelope: the items when the result holds a JSON array.
pub(crate) fn parse_reply(success: bool, out: &str, err: &str) -> Reply {
    reply_array(success, out, err)
}

/// `parse_reply` for items of any kind.
pub(crate) fn reply_array<T: DeserializeOwned>(
    success: bool,
    out: &str,
    err: &str,
) -> Result<std::result::Result<Vec<T>, String>> {
    let envelope: Option<serde_json::Value> = serde_json::from_str(out).ok();
    if !success || envelope.as_ref().is_some_and(|e| e["is_error"] == true) {
        let reason = envelope
            .as_ref()
            .and_then(|e| e["result"].as_str().map(str::to_string))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| err.trim().to_string());
        bail!("claude failed: {reason}");
    }
    let Some(envelope) = envelope else { return Ok(Err("claude output was not JSON".into())) };
    let text = envelope["result"].as_str().unwrap_or_default();
    let (Some(start), Some(end)) = (text.find('['), text.rfind(']')) else {
        return Ok(Err("no JSON array in the reply".into()));
    };
    Ok(serde_json::from_str(&text[start..=end]).map_err(|e| format!("parsing the reply: {e}")))
}
