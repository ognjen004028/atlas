use anyhow::{Result, bail};
use atlas::{app, config, db, enrich, index, mcp, query, update, web, workitems};
use std::sync::Arc;
use std::time::Instant;

const USAGE: &str = "atlas: where is a feature, across your repos and release branches

usage:
  atlas app                    the desktop app: Atlas in its own window (Windows)
  atlas index [--fetch]        index tracked branches (only what moved)
  atlas enrich [--limit N]     have Claude describe changes for search (default 200)
  atlas serve [--open]         web UI on http://localhost:<port>; sets Atlas up on the first start
  atlas mcp                    MCP server on stdio
  atlas search <text>          search from the terminal
  atlas where <id|sha|text>    branches that have a change
  atlas port <id|sha|text> <branch>
                               cherry-pick script that brings a change onto a branch
  atlas import <file.csv> [--repo NAME]
                               work item titles from a CSV export (ID and Title columns)
  atlas titles [--limit N]     work item titles from Azure DevOps (work_item_api in atlas.toml)
  atlas update                 install the latest release in place of this binary
  atlas version                the version of this binary, and whether a newer release is out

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
    if let Ok(exe) = update::remember_exe() {
        update::clean_up(exe);
    }
    if cmd == "--version" || cmd == "-V" {
        println!("atlas {}", update::CURRENT);
        return Ok(());
    }
    if cmd == "version" {
        println!("atlas {}", update::CURRENT);
        match update::check(0) {
            Ok(Some(r)) => println!("atlas {} is out: run `atlas update`\n\n{}", r.version, r.notes),
            Ok(None) => println!("this is the latest release"),
            Err(e) => eprintln!("could not check for a newer release: {e:#}"),
        }
        return Ok(());
    }
    if cmd == "update" {
        let Some(rel) = update::check(0)? else {
            println!("atlas {} is the latest release", update::CURRENT);
            return Ok(());
        };
        println!("updating atlas {} to {}", update::CURRENT, rel.version);
        let path = update::install(&rel, |step| println!("  {step}"))?;
        println!(
            "atlas {} is at {}. Open agents switch to it on their next request; an open Atlas offers a restart.\n\n{}",
            rel.version,
            path.display(),
            rel.notes
        );
        return Ok(());
    }
    if cmd == "app" {
        return app::open(config_arg.as_deref(), |step| println!("{step}"));
    }
    if cmd == "serve" {
        return serve(config_arg.as_deref(), args[1..].iter().any(|a| a == "--open"));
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
                    repo.name,
                    s.branches,
                    s.branches_changed,
                    s.new_commits,
                    s.changes,
                    t.elapsed().as_secs_f64()
                );
                for e in &s.unresolved_envs {
                    eprintln!("  environment {e} does not resolve to a commit");
                }
            }
        }
        "enrich" => {
            let mut a = rest.to_vec();
            let limit = take_value(&mut a, "--limit").and_then(|v| v.parse().ok()).unwrap_or(200);
            let conn = db::open(&cfg.db)?;
            let n =
                enrich::run(&conn, &cfg, limit, |done, ok| eprintln!("  {done} done ({ok} described in last batch)"))?;
            println!("described {n} changes, {} left", enrich::pending_count(&conn)?);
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
            let v = if cmd == "search" {
                query::search(&conn, &cfg, &q, None, 10)?
            } else {
                query::where_is(&conn, &cfg, &q, None)?
            };
            print_cards(&v);
        }
        "port" => {
            let [q @ .., branch] = rest else { bail!("usage: atlas port <id|sha|text> <branch>") };
            if q.is_empty() {
                bail!("usage: atlas port <id|sha|text> <branch>");
            }
            let conn = db::open(&cfg.db)?;
            let plan = query::port(&conn, &cfg, &q.join(" "), branch, None)?;
            println!(
                "# {}  {}",
                plan["change"]["key"].as_str().unwrap_or(""),
                plan["change"]["title"].as_str().unwrap_or("")
            );
            println!("{}", plan["script"].as_str().unwrap_or(""));
        }
        "import" => {
            let mut a = rest.to_vec();
            let repo = take_value(&mut a, "--repo");
            let Some(path) = a.first() else { bail!("usage: atlas import <file.csv> [--repo NAME]") };
            let mut conn = db::open(&cfg.db)?;
            let (repo, n) = workitems::import_csv(&mut conn, &cfg, path, repo.as_deref())?;
            println!("{repo}: {n} work item titles imported");
        }
        "titles" => {
            let mut a = rest.to_vec();
            let limit = take_value(&mut a, "--limit").and_then(|v| v.parse().ok()).unwrap_or(5000);
            let mut conn = db::open(&cfg.db)?;
            let mut any = false;
            for repo in cfg.repos.iter().filter(|r| r.work_item_api.is_some()) {
                any = true;
                let n = workitems::fetch_titles(&mut conn, repo, limit)?;
                println!("{}: {n} work item titles fetched", repo.name);
            }
            if !any {
                bail!("no repo has work_item_api set in atlas.toml");
            }
        }
        other => bail!("unknown command {other}\n\n{USAGE}"),
    }
    Ok(())
}

/// The web UI. Unlike the other commands it starts without a config that loads: the page then sets Atlas up, or shows
/// what is wrong with the file.
fn serve(config_arg: Option<&str>, open: bool) -> Result<()> {
    let path = match config::find(config_arg) {
        // Named on the command line or in ATLAS_CONFIG: a mistyped path should not become a new file.
        Some(p) if !p.exists() => bail!("there is no file {}", p.display()),
        Some(p) => p,
        None => config::default_path(),
    };
    let (cfg, error) = config::load_or_setup(&path);
    if let Some(e) = error {
        eprintln!("atlas: {e:#}\natlas: open Settings in the page to fix it");
    } else if cfg.problem.is_some() {
        eprintln!("atlas: not set up yet, open the page to choose your repositories");
    }
    let conn = db::open(&cfg.db)?;
    let rt = web::runtime()?;
    let state = web::AppState::new(cfg, Some(path), conn).hosted(Arc::new(Terminal { open: open.into() }));
    let end = rt.block_on(web::serve(Arc::new(state)))?;
    // Do not wait for what still runs in the background, such as a download.
    rt.shutdown_background();
    if end == web::End::Restart {
        // The page is open already and comes back by itself.
        let again: Vec<String> = std::env::args().skip(1).filter(|a| a != "--open").collect();
        update::start_over(&again)?;
    }
    Ok(())
}

/// `atlas serve`: says where the page is, and opens it the first time when asked to.
struct Terminal {
    open: std::sync::atomic::AtomicBool,
}
impl web::Host for Terminal {
    fn listening(&self, url: &str) {
        eprintln!("atlas: {url}");
        if self.open.swap(false, std::sync::atomic::Ordering::Relaxed) {
            let _ = web::open_browser(url);
        }
    }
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
        println!(
            "{}  {}  [{}]",
            c["key"].as_str().unwrap_or(""),
            c["title"].as_str().unwrap_or(""),
            c["repo"].as_str().unwrap_or("")
        );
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
                        "na" => "–",
                        _ => "✗",
                    };
                    format!("{} {}", mark, x["branch"].as_str().unwrap_or(""))
                })
                .collect();
            println!("    {}", line.join("   "));
        }
    }
}
