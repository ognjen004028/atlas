mod config;
mod db;
mod enrich;
mod git;
mod index;
mod mcp;
mod query;
mod web;

#[cfg(test)]
mod tests;

use anyhow::{Result, bail};
use std::time::Instant;

const USAGE: &str = "atlas: where is a feature, across the company's repos and release branches

usage:
  atlas index [--fetch]        index tracked branches (only what moved)
  atlas enrich [--limit N]     have Claude describe changes for search (default 200)
  atlas serve [--open]         web UI on http://localhost:<port>
  atlas mcp                    MCP server on stdio
  atlas search <text>          search from the terminal
  atlas where <id|sha|text>    branches that have a change

options:
  --config <path>              atlas.toml (default: $ATLAS_CONFIG, ./atlas.toml, ~/.atlas/atlas.toml)";

fn main() -> Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let config_arg = take_value(&mut args, "--config");
    let Some(cmd) = args.first().cloned() else {
        println!("{USAGE}");
        return Ok(());
    };
    if cmd == "-h" || cmd == "--help" || cmd == "help" {
        println!("{USAGE}");
        return Ok(());
    }
    let cfg_path = config::locate(config_arg.as_deref())?;
    let cfg = config::load(&cfg_path)?;
    let rest = &args[1..];
    match cmd.as_str() {
        "index" => {
            let fetch = rest.iter().any(|a| a == "--fetch");
            let mut conn = db::open(&cfg.db)?;
            for repo in &cfg.repos {
                let t = Instant::now();
                let s = index::index_repo(&mut conn, repo, &cfg.since, fetch)?;
                println!(
                    "{}: {} branches ({} moved), {} new commits, {} changes in {:.1}s",
                    repo.name, s.branches, s.branches_changed, s.new_commits, s.changes, t.elapsed().as_secs_f64()
                );
            }
        }
        "enrich" => {
            let mut a = rest.to_vec();
            let limit = take_value(&mut a, "--limit").and_then(|v| v.parse().ok()).unwrap_or(200);
            let conn = db::open(&cfg.db)?;
            let n = enrich::run(&conn, &cfg, limit, |done, ok| eprintln!("  {done} done ({ok} described in last batch)"))?;
            println!("described {n} changes, {} left", enrich::pending_count(&conn)?);
        }
        "serve" => {
            let open = rest.iter().any(|a| a == "--open");
            let conn = db::open(&cfg.db)?;
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().max_blocking_threads(4).build()?;
            rt.block_on(web::serve(cfg, conn, open))?;
        }
        "mcp" => {
            let conn = db::open(&cfg.db)?;
            mcp::run(cfg, conn)?;
        }
        "search" | "where" => {
            let q = rest.join(" ");
            if q.trim().is_empty() {
                bail!("give some text to search for");
            }
            let conn = db::open(&cfg.db)?;
            let v = if cmd == "search" { query::search(&conn, &cfg, &q, None, 10)? } else { query::where_is(&conn, &cfg, &q, None)? };
            print_cards(&v);
        }
        other => bail!("unknown command {other}\n\n{USAGE}"),
    }
    Ok(())
}

fn take_value(args: &mut Vec<String>, flag: &str) -> Option<String> {
    let i = args.iter().position(|a| a == flag)?;
    args.remove(i);
    (i < args.len()).then(|| args.remove(i))
}

fn print_cards(v: &serde_json::Value) {
    let Some(cards) = v.as_array() else { return };
    if cards.is_empty() {
        println!("nothing found");
    }
    for c in cards {
        println!("{}  {}  [{}]", c["key"].as_str().unwrap_or(""), c["title"].as_str().unwrap_or(""), c["repo"].as_str().unwrap_or(""));
        if let Some(s) = c["summary"].as_str().filter(|s| !s.is_empty()) {
            println!("    {s}");
        }
        if let Some(p) = c["presence"].as_array() {
            let line: Vec<String> = p
                .iter()
                .map(|x| {
                    let mark = match x["status"].as_str().unwrap_or("") {
                        "direct" => "✓",
                        "cp" => "✓cp",
                        "partial" => "◐",
                        _ => "✗",
                    };
                    format!("{} {}", mark, x["branch"].as_str().unwrap_or(""))
                })
                .collect();
            println!("    {}", line.join("   "));
        }
    }
}
