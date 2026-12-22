//! Minimal MCP server over stdio (newline-delimited JSON-RPC 2.0). Few tools, no runtime.

use crate::config::Config;
use crate::{db, index, query, update};
use anyhow::{Context, Result, anyhow, bail};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Command, Stdio};
use std::sync::{Arc, mpsc};
use std::time::Duration;

fn tools() -> Value {
    json!([
        {
            "name": "find_feature",
            "description": "Search the indexed git history for a feature or fix by meaning (title, Claude-written summary, bilingual keywords, file paths). Returns change cards with which tracked branches have it. Use before implementing something that may already exist in another project or release line.",
            "inputSchema": { "type": "object", "properties": {
                "query": { "type": "string", "description": "What the feature does, in plain English words." },
                "repo": { "type": "string", "description": "Optional repo name from list_repos." },
                "limit": { "type": "integer", "default": 10 }
            }, "required": ["query"] }
        },
        {
            "name": "where_is",
            "description": "Which tracked branches and environments have a change: give a work item id, PR number, commit sha prefix, or text. Status per branch is direct, cp (copied by cherry-pick or replay), partial, missing, or na (a variant-only change, for example auth, that the second line of a twin pair is not meant to have).",
            "inputSchema": { "type": "object", "properties": {
                "query": { "type": "string" },
                "repo": { "type": "string" }
            }, "required": ["query"] }
        },
        {
            "name": "compare_branches",
            "description": "First-parent commits of source that are missing on destination, oldest first, with the git cherry-pick command for each (-m 1 for merges). A commit counts as present when destination has one with the same patch-id or subject. Either side can be an environment. When destination is the second line of a twin pair, variant-only commits are listed apart under variant_only and should not be ported.",
            "inputSchema": { "type": "object", "properties": {
                "repo": { "type": "string" },
                "source": { "type": "string", "description": "Tracked branch, e.g. origin/release/release-5" },
                "destination": { "type": "string" }
            }, "required": ["repo", "source", "destination"] }
        },
        {
            "name": "port_change",
            "description": "Plan to bring one change onto a tracked branch: the commits to cherry-pick, oldest first, and a script that creates a local branch and picks them (-m 1 for PR merges; variant-only commits commented out on a twin's second line). Does not run anything.",
            "inputSchema": { "type": "object", "properties": {
                "query": { "type": "string", "description": "Work item id, PR number, sha prefix or text that identifies the change." },
                "branch": { "type": "string", "description": "Tracked destination branch." },
                "repo": { "type": "string" }
            }, "required": ["query", "branch"] }
        },
        {
            "name": "list_repos",
            "description": "Configured repos with their tracked branches, environments, twin pairs and index size.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "reindex",
            "description": "Re-index tracked branches that moved. With fetch: true, runs git fetch --all first.",
            "inputSchema": { "type": "object", "properties": { "fetch": { "type": "boolean", "default": false } } }
        }
    ])
}

pub fn run(cfg: Config, conn: Connection) -> Result<()> {
    let cfg = Arc::new(cfg);
    // Catch up on moved branches in the background so initialize answers at once.
    {
        let cfg = cfg.clone();
        std::thread::spawn(move || {
            if let Ok(mut c) = db::open(&cfg.db) {
                for repo in &cfg.repos {
                    let _ = index::index_repo(&mut c, repo, &cfg.since, false);
                }
            }
        });
    }
    let mut tried = false;
    let successor = || {
        if tried || !update::replaced() {
            return None;
        }
        tried = true;
        start_successor().inspect_err(|e| eprintln!("atlas: staying on {}: {e:#}", update::CURRENT)).ok()
    };
    talk(std::io::stdin().lock(), std::io::stdout(), |line| handle(&cfg, &conn, line), successor)
}

/// A newer atlas that takes over the conversation: what it reads, and what it answers.
pub(crate) struct Successor {
    pub input: Box<dyn Write>,
    pub output: Box<dyn Read + Send>,
}

/// Answers the client line by line. Once an update has put a newer binary in place, `successor` starts it, and that
/// line and every later one go to it: no request keeps anything here that the next one needs, so the client cannot
/// tell. This process stays between the two, because the client only knows this one.
pub(crate) fn talk(
    input: impl BufRead,
    mut output: impl Write + Send,
    answer: impl Fn(&str) -> Result<Option<Value>>,
    mut successor: impl FnMut() -> Option<Successor>,
) -> Result<()> {
    let mut lines = input.lines();
    while let Some(line) = lines.next() {
        let line = line?;
        if let Some(mut next) = successor() {
            return std::thread::scope(|s| {
                let replies = s.spawn(move || std::io::copy(&mut next.output, &mut output));
                for line in std::iter::once(Ok(line)).chain(lines) {
                    writeln!(next.input, "{}", line?)?;
                    next.input.flush()?;
                }
                // The end of the input ends it too, once it has answered everything.
                drop(next.input);
                replies.join().map_err(|_| anyhow!("passing on replies failed"))??;
                Ok(())
            });
        }
        if let Some(reply) = answer(&line)? {
            writeln!(output, "{reply}")?;
            output.flush()?;
        }
    }
    Ok(())
}

/// Starts the binary now in place of this one with the same arguments, and has it answer a ping before it is trusted
/// with the conversation: one that cannot read the config or the index ends here, and this process carries on.
fn start_successor() -> Result<Successor> {
    let mut c = Command::new(update::remember_exe()?);
    c.args(std::env::args_os().skip(1)).stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut child = update::no_window(&mut c).spawn().context("starting the new version")?;
    let mut input = child.stdin.take().context("no stdin")?;
    let mut output = BufReader::new(child.stdout.take().context("no stdout")?);
    let (tx, rx) = mpsc::channel();
    let ping = json!({ "jsonrpc": "2.0", "id": "atlas-takes-over", "method": "ping" });
    let asked = writeln!(input, "{ping}").and_then(|()| input.flush());
    std::thread::spawn(move || {
        let mut line = String::new();
        let read = output.read_line(&mut line);
        let _ = tx.send((read.map(|_| line), output));
    });
    match (asked, rx.recv_timeout(Duration::from_secs(10))) {
        (Ok(()), Ok((Ok(line), output))) if line.contains("atlas-takes-over") => {
            Ok(Successor { input: Box::new(input), output: Box::new(output) })
        }
        _ => {
            let _ = child.kill();
            let _ = child.wait();
            bail!("the new version does not answer")
        }
    }
}

/// The JSON-RPC response to one line from the client, or None for blank lines, unparseable lines and notifications.
pub(crate) fn handle(cfg: &Config, conn: &Connection, line: &str) -> Result<Option<Value>> {
    if line.trim().is_empty() {
        return Ok(None);
    }
    let Ok(msg) = serde_json::from_str::<Value>(line) else { return Ok(None) };
    let Some(id) = msg.get("id").cloned() else { return Ok(None) }; // notification
    let method = msg["method"].as_str().unwrap_or_default();
    let reply = match method {
        "initialize" => json!({
            "protocolVersion": msg["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "atlas", "version": env!("CARGO_PKG_VERSION") }
        }),
        "ping" => json!({}),
        "tools/list" => json!({ "tools": tools() }),
        "tools/call" => {
            let name = msg["params"]["name"].as_str().unwrap_or_default();
            let args = &msg["params"]["arguments"];
            match call(cfg, conn, name, args) {
                Ok(v) => json!({ "content": [{ "type": "text", "text": serde_json::to_string_pretty(&v)? }] }),
                Err(e) => json!({ "content": [{ "type": "text", "text": format!("{e:#}") }], "isError": true }),
            }
        }
        _ => {
            return Ok(Some(
                json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": format!("unknown method {method}") } }),
            ));
        }
    };
    Ok(Some(json!({ "jsonrpc": "2.0", "id": id, "result": reply })))
}

fn s<'a>(args: &'a Value, k: &str) -> Option<&'a str> {
    args.get(k).and_then(Value::as_str).filter(|v| !v.is_empty())
}

fn call(cfg: &Config, conn: &Connection, name: &str, args: &Value) -> Result<Value> {
    match name {
        "find_feature" => {
            let q = s(args, "query").context("query is required")?;
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(10) as usize;
            query::search(conn, cfg, q, s(args, "repo"), limit)
        }
        "where_is" => query::where_is(conn, cfg, s(args, "query").context("query is required")?, s(args, "repo")),
        "compare_branches" => query::compare(
            conn,
            cfg,
            s(args, "repo").context("repo is required")?,
            s(args, "source").context("source is required")?,
            s(args, "destination").context("destination is required")?,
        ),
        "port_change" => query::port(
            conn,
            cfg,
            s(args, "query").context("query is required")?,
            s(args, "branch").context("branch is required")?,
            s(args, "repo"),
        ),
        "list_repos" => query::repos(conn, cfg),
        "reindex" => {
            let fetch = args.get("fetch").and_then(Value::as_bool).unwrap_or(false);
            let mut c = db::open(&cfg.db)?;
            let mut out = Vec::new();
            for repo in &cfg.repos {
                let st = index::index_repo(&mut c, repo, &cfg.since, fetch)?;
                out.push(json!({ "repo": repo.name, "branches": st.branches, "moved": st.branches_changed, "new_commits": st.new_commits, "changes": st.changes }));
            }
            Ok(json!(out))
        }
        _ => anyhow::bail!("unknown tool {name}"),
    }
}
