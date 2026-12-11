//! Index-time "semantics": Claude writes a short summary and bilingual keywords for each
//! change once, so search stays a plain FTS5 query with no model in memory.

use crate::config::{Config, RepoConfig};
use anyhow::{Context, Result, bail};
use rusqlite::{Connection, params};
use serde::Deserialize;
use serde_json::json;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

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

#[derive(Deserialize)]
struct Item {
    key: String,
    summary: String,
    keywords: String,
}

struct Pending {
    id: i64,
    key: String,
    title: String,
    subjects: Vec<String>,
    files: Vec<String>,
}

pub fn pending_count(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row("SELECT COUNT(*) FROM changes WHERE summary IS NULL", [], |r| r.get(0))?)
}

/// Enriches up to `limit` changes, newest first. Returns how many were enriched.
pub fn run(conn: &Connection, cfg: &Config, limit: usize, mut progress: impl FnMut(usize, usize)) -> Result<usize> {
    let bin = claude_bin(cfg).context("claude CLI not found; set claude_bin in atlas.toml")?;
    let mut done = 0usize;
    for repo in &cfg.repos {
        let Ok(rid) = conn.query_row("SELECT id FROM repos WHERE name = ?1", [&repo.name], |r| r.get::<_, i64>(0)) else { continue };
        while done < limit {
            let batch = pending(conn, rid, BATCH.min(limit - done))?;
            if batch.is_empty() {
                break;
            }
            let items = ask(&bin, &cfg.enrich_model, repo, &batch)?;
            let tx = conn.unchecked_transaction()?;
            let mut n = 0;
            for it in items {
                let Some(p) = batch.iter().find(|p| p.key == it.key) else { continue };
                tx.execute(
                    "INSERT OR REPLACE INTO enrich_cache(repo, key, summary, keywords) VALUES(?1, ?2, ?3, ?4)",
                    params![repo.name, it.key, it.summary, it.keywords],
                )?;
                tx.execute("UPDATE changes SET summary = ?1, keywords = ?2 WHERE id = ?3", params![it.summary, it.keywords, p.id])?;
                tx.execute("UPDATE changes_fts SET summary = ?1, keywords = ?2 WHERE rowid = ?3", params![it.summary, it.keywords, p.id])?;
                n += 1;
            }
            // Anything Claude skipped gets an empty summary so the loop moves on.
            for p in &batch {
                tx.execute("UPDATE changes SET summary = COALESCE(summary, '') WHERE id = ?1", [p.id])?;
            }
            tx.commit()?;
            done += batch.len();
            progress(done, n);
        }
    }
    Ok(done)
}

fn pending(conn: &Connection, rid: i64, n: usize) -> Result<Vec<Pending>> {
    let mut st = conn.prepare("SELECT id, key, title, files FROM changes WHERE repo_id = ?1 AND summary IS NULL ORDER BY last_time DESC LIMIT ?2")?;
    let mut sub = conn.prepare("SELECT DISTINCT subject FROM commits WHERE change_id = ?1 ORDER BY time LIMIT 6")?;
    let rows: Vec<(i64, String, String, String)> = st
        .query_map(params![rid, n as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, Option<String>>(3)?.unwrap_or_default())))?
        .collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    for (id, key, title, files) in rows {
        let subjects = sub.query_map([id], |r| r.get(0))?.collect::<Result<_, _>>()?;
        out.push(Pending { id, key, title, subjects, files: files.lines().take(25).map(str::to_string).collect() });
    }
    Ok(out)
}

fn ask(bin: &PathBuf, model: &str, repo: &RepoConfig, batch: &[Pending]) -> Result<Vec<Item>> {
    let changes: Vec<_> = batch
        .iter()
        .map(|p| json!({ "key": p.key, "title": p.title, "commits": p.subjects, "files": p.files }))
        .collect();
    let prompt = format!(
        "You index software changes from the git history of the \"{}\" repository so developers can search them.\n\
         For each change below, return one object {{\"key\", \"summary\", \"keywords\"}}.\n\
         - summary: one or two plain sentences: what the feature or fix does for users, and which area or module it lives in.\n\
         - keywords: 8 to 15 space-separated search terms, in English and in Serbian (Latin script, no diacritics), \
         including synonyms a developer might type and the module or component names from the file paths.\n\
         Reply with a JSON array only, no prose, no code fence. Do not use any tools.\n\nChanges:\n{}",
        repo.name,
        serde_json::to_string_pretty(&changes)?
    );
    let mut c = Command::new(bin);
    c.args(["-p", "--output-format", "json", "--model", model, "--tools", "", "--strict-mcp-config", "--no-session-persistence"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    let mut child = c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().context("starting claude")?;
    let mut stdin = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(prompt.as_bytes());
    });
    let mut out = String::new();
    child.stdout.take().unwrap().read_to_string(&mut out)?;
    let mut err = String::new();
    child.stderr.take().unwrap().read_to_string(&mut err)?;
    let status = child.wait()?;
    let _ = writer.join();
    let envelope: Option<serde_json::Value> = serde_json::from_str(&out).ok();
    if !status.success() || envelope.as_ref().is_some_and(|e| e["is_error"] == true) {
        let reason = envelope
            .as_ref()
            .and_then(|e| e["result"].as_str().map(str::to_string))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| err.trim().to_string());
        bail!("claude failed: {reason}");
    }
    let envelope = envelope.context("claude output was not JSON")?;
    let text = envelope["result"].as_str().unwrap_or_default();
    let (Some(start), Some(end)) = (text.find('['), text.rfind(']')) else {
        bail!("claude reply had no JSON array");
    };
    Ok(serde_json::from_str(&text[start..=end]).context("parsing claude reply")?)
}
