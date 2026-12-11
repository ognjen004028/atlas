//! Work item titles, from a CSV export (Azure DevOps "Export to CSV" of a query) or from the
//! Azure DevOps REST API. Titles show on change cards and are searchable.

use crate::config::{Config, RepoConfig};
use crate::index;
use anyhow::{Context, Result, bail};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::process::{Command, Stdio};

pub struct Item {
    pub id: i64,
    pub title: String,
    pub kind: Option<String>,
    pub state: Option<String>,
}

/// RFC 4180 records: quoted fields, doubled quotes, line breaks inside quotes, CRLF or LF.
/// The separator is `,`, or `;` when the header line has semicolons and no commas (Excel in
/// locales with a decimal comma). A quote only opens a quoted field at the field's start.
pub fn parse_csv(text: &str) -> Vec<Vec<String>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let header = text.lines().next().unwrap_or_default();
    let sep = if !header.contains(',') && header.contains(';') { ';' } else { ',' };
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            match c {
                '"' if chars.peek() == Some(&'"') => {
                    field.push('"');
                    chars.next();
                }
                '"' => quoted = false,
                '\r' => {}
                _ => field.push(c),
            }
            continue;
        }
        match c {
            '"' if field.is_empty() => quoted = true,
            c if c == sep => row.push(std::mem::take(&mut field)),
            '\r' => {}
            '\n' => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
            }
            _ => field.push(c),
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows.retain(|r| r.iter().any(|f| !f.trim().is_empty()));
    rows
}

/// Items from a CSV with an `ID` column and a `Title` column (or `Title 1`, `Title 2`, ... from a
/// tree query, where the deepest non-empty one is the item's own title). `Work Item Type` and
/// `State` are read when present.
pub fn items_from_csv(text: &str) -> Result<Vec<Item>> {
    let rows = parse_csv(text);
    let Some((header, body)) = rows.split_first() else { bail!("the CSV is empty") };
    let col = |name: &str| header.iter().position(|h| h.trim().eq_ignore_ascii_case(name));
    let id_col = col("ID").context("the CSV has no ID column")?;
    let mut title_cols: Vec<usize> = header
        .iter()
        .enumerate()
        .filter(|(_, h)| {
            let h = h.trim().to_ascii_lowercase();
            h == "title" || h.strip_prefix("title ").is_some_and(|n| n.chars().all(|c| c.is_ascii_digit()))
        })
        .map(|(i, _)| i)
        .collect();
    if title_cols.is_empty() {
        bail!("the CSV has no Title column");
    }
    title_cols.reverse();
    let (type_col, state_col) = (col("Work Item Type"), col("State"));
    let get = |r: &Vec<String>, i: Option<usize>| {
        i.and_then(|i| r.get(i)).map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    };
    let mut out = Vec::new();
    for r in body {
        let Some(id) = r.get(id_col).and_then(|s| s.trim().parse::<i64>().ok()) else { continue };
        let Some(title) = title_cols.iter().find_map(|&i| get(r, Some(i))) else { continue };
        out.push(Item { id, title, kind: get(r, type_col), state: get(r, state_col) });
    }
    Ok(out)
}

pub fn save(conn: &Connection, repo: &str, items: &[Item]) -> Result<usize> {
    let tx = conn.unchecked_transaction()?;
    {
        let mut st =
            tx.prepare("INSERT OR REPLACE INTO work_items(repo, id, title, type, state) VALUES(?1, ?2, ?3, ?4, ?5)")?;
        for it in items {
            st.execute(params![repo, it.id, it.title, it.kind, it.state])?;
        }
    }
    tx.commit()?;
    Ok(items.len())
}

/// Rebuilds a repo's changes so new titles reach search. Cheap: no git calls.
pub fn refresh(conn: &mut Connection, repo: &RepoConfig) -> Result<()> {
    if let Ok(rid) = conn.query_row("SELECT id FROM repos WHERE name = ?1", [&repo.name], |r| r.get::<_, i64>(0)) {
        index::rebuild_changes(conn, repo, rid)?;
    }
    Ok(())
}

/// Imports a CSV for `repo` (the only repo when there is one) and refreshes search.
pub fn import_csv(conn: &mut Connection, cfg: &Config, path: &str, repo: Option<&str>) -> Result<(String, usize)> {
    let rc = match repo {
        Some(name) => cfg.repos.iter().find(|r| r.name == name).with_context(|| format!("unknown repo {name}"))?,
        None if cfg.repos.len() == 1 => &cfg.repos[0],
        None => bail!("several repos are configured: say which one with --repo"),
    };
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {path}"))?;
    let items = items_from_csv(&text)?;
    let n = save(conn, &rc.name, &items)?;
    refresh(conn, rc)?;
    Ok((rc.name.clone(), n))
}

fn base64(input: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        for k in 0..4 {
            if k <= chunk.len() {
                out.push(T[(n >> (18 - 6 * k) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// A value for a curl config file: quoted, with backslashes and quotes escaped.
fn curl_quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// POSTs JSON with curl. The token travels in curl's config on stdin, never on the command line.
fn post_json(url: &str, token: &str, body: &Value) -> Result<Value> {
    let config = format!(
        "url = {}\nrequest = \"POST\"\nheader = {}\nheader = \"Content-Type: application/json\"\ndata = {}\nsilent\nshow-error\nfail-with-body\nmax-time = 60\n",
        curl_quote(url),
        curl_quote(&format!("Authorization: Basic {}", base64(format!(":{token}").as_bytes()))),
        curl_quote(&body.to_string()),
    );
    let mut c = Command::new("curl");
    c.args(["-K", "-"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    let mut child =
        c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().context("starting curl")?;
    child.stdin.take().unwrap().write_all(config.as_bytes())?;
    let mut out = String::new();
    child.stdout.take().unwrap().read_to_string(&mut out)?;
    let mut err = String::new();
    child.stderr.take().unwrap().read_to_string(&mut err)?;
    if !child.wait()?.success() {
        let detail: String = out.chars().take(300).collect();
        bail!("{} {}", err.trim(), detail.trim());
    }
    serde_json::from_str(&out).context("Azure DevOps reply was not JSON")
}

/// Fetches titles for work items named in a repo's changes that have none yet, 200 per call.
/// Items Azure DevOps does not return are stored with an empty title so they are not asked again.
pub fn fetch_titles(conn: &mut Connection, repo: &RepoConfig, limit: usize) -> Result<usize> {
    let Some(api) = &repo.work_item_api else { bail!("{} has no work_item_api in atlas.toml", repo.name) };
    let token = std::env::var(&repo.work_item_token_env)
        .ok()
        .filter(|t| !t.is_empty())
        .with_context(|| format!("set {} to an Azure DevOps token with Work Items (Read)", repo.work_item_token_env))?;
    let mut ids: Vec<i64> = {
        let mut st = conn.prepare(
            "SELECT ch.work_items FROM changes ch JOIN repos r ON r.id = ch.repo_id WHERE r.name = ?1 AND ch.work_items <> ''",
        )?;
        let lists: Vec<String> = st.query_map([&repo.name], |r| r.get(0))?.collect::<Result<_, _>>()?;
        let mut known = conn.prepare("SELECT 1 FROM work_items WHERE repo = ?1 AND id = ?2")?;
        let mut v: Vec<i64> = lists.iter().flat_map(|l| l.split_whitespace().filter_map(|w| w.parse().ok())).collect();
        v.sort_unstable();
        v.dedup();
        v.retain(|id| !known.exists(params![repo.name, id]).unwrap_or(false));
        v
    };
    ids.truncate(limit);
    let mut n = 0;
    for chunk in ids.chunks(200) {
        let body = json!({ "ids": chunk, "fields": ["System.Title", "System.WorkItemType", "System.State"], "errorPolicy": "omit" });
        let reply = post_json(&format!("{api}/_apis/wit/workitemsbatch?api-version=7.1"), &token, &body)?;
        let mut items: Vec<Item> = reply["value"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| {
                let f = &v["fields"];
                Some(Item {
                    id: v["id"].as_i64()?,
                    title: f["System.Title"].as_str()?.to_string(),
                    kind: f["System.WorkItemType"].as_str().map(str::to_string),
                    state: f["System.State"].as_str().map(str::to_string),
                })
            })
            .collect();
        n += items.len();
        for &id in chunk {
            if !items.iter().any(|i| i.id == id) {
                items.push(Item { id, title: String::new(), kind: None, state: None });
            }
        }
        save(conn, &repo.name, &items)?;
    }
    if !ids.is_empty() {
        refresh(conn, repo)?;
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_quotes_tree_titles_and_bom() {
        let text = "\u{feff}ID,Work Item Type,Title 1,Title 2,State\r\n\
                    100,Feature,\"Exports, reports\",,Active\r\n\
                    101,Bug,,\"Fix \"\"Save\"\" button\nwhen offline\",Closed\r\n\
                    x,Bug,skipped,,New\r\n";
        let items = items_from_csv(text).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(
            (items[0].id, items[0].title.as_str(), items[0].kind.as_deref()),
            (100, "Exports, reports", Some("Feature"))
        );
        assert_eq!(items[1].title, "Fix \"Save\" button\nwhen offline");
        assert_eq!(items[1].state.as_deref(), Some("Closed"));
    }

    #[test]
    fn csv_semicolons_and_stray_quotes() {
        let items = items_from_csv("ID;Title\r\n7;Use 5\" screens;\r\n8;\"Two\r\nlines\"\r\n").unwrap();
        assert_eq!(items[0].title, "Use 5\" screens");
        assert_eq!(items[1].title, "Two\nlines");
    }

    #[test]
    fn base64_matches_rfc4648() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b":token"), "OnRva2Vu");
    }
}
