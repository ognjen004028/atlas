//! Minimal MCP server over stdio (newline-delimited JSON-RPC 2.0). Few tools, no runtime.

use crate::config::Config;
use crate::{db, index, query};
use anyhow::{Context, Result};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::sync::Arc;

fn tools() -> Value {
    json!([
        {
            "name": "find_feature",
            "description": "Search the indexed git history for a feature or fix by meaning (title, Claude-written summary, bilingual keywords, file paths). Returns change cards with which tracked branches have it. Use before implementing something that may already exist in another project or release line.",
            "inputSchema": { "type": "object", "properties": {
                "query": { "type": "string", "description": "What the feature does, in plain words (English or Serbian)." },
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
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        if let Some(reply) = handle(&cfg, &conn, &line?)? {
            writeln!(stdout, "{reply}")?;
            stdout.flush()?;
        }
    }
    Ok(())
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
