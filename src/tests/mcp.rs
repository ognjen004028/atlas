//! The MCP server one JSON-RPC line at a time: the protocol methods, every tool, and errors.

use super::{Fixture, indexed};
use crate::mcp::{self, Successor};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::cell::Cell;
use std::io::{BufRead, BufReader, Write};

fn rpc(f: &Fixture, conn: &Connection, msg: Value) -> Value {
    let reply = mcp::handle(&f.cfg, conn, &msg.to_string()).unwrap().expect("a reply");
    assert_eq!(reply["jsonrpc"], "2.0");
    assert_eq!(reply["id"], msg["id"], "{reply}");
    reply
}

/// Calls a tool; returns its parsed text content (or the raw text when it is not JSON) and isError.
fn tool(f: &Fixture, conn: &Connection, name: &str, args: Value) -> (Value, bool) {
    let r = rpc(
        f,
        conn,
        json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": { "name": name, "arguments": args } }),
    );
    let content = &r["result"]["content"][0];
    assert_eq!(content["type"], "text", "{r}");
    let text = content["text"].as_str().unwrap();
    let body = serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_string()));
    (body, r["result"]["isError"] == true)
}

#[test]
fn protocol_methods() {
    let (f, conn) = indexed("mcp-protocol");
    let init = rpc(
        &f,
        &conn,
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-03-26" } }),
    );
    assert_eq!(init["result"]["protocolVersion"], "2025-03-26", "echoes the client's version");
    assert_eq!(init["result"]["serverInfo"]["name"], "atlas");
    assert_eq!(init["result"]["serverInfo"]["version"], env!("CARGO_PKG_VERSION"));
    assert!(init["result"]["capabilities"]["tools"].is_object());

    // A string id comes back as it was sent.
    let ping = rpc(&f, &conn, json!({ "jsonrpc": "2.0", "id": "p-1", "method": "ping" }));
    assert_eq!(ping["result"], json!({}));

    let list = rpc(&f, &conn, json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }));
    let tools = list["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["find_feature", "where_is", "compare_branches", "port_change", "list_repos", "reindex"]);
    for t in tools {
        assert!(!t["description"].as_str().unwrap().is_empty(), "{t}");
        assert_eq!(t["inputSchema"]["type"], "object", "{t}");
    }

    let unknown = rpc(&f, &conn, json!({ "jsonrpc": "2.0", "id": 3, "method": "resources/list" }));
    assert_eq!(unknown["error"]["code"], -32601);
    assert!(unknown.get("result").is_none());

    // Notifications, blank lines and lines that are not JSON get no reply.
    let silent = |line: &str| mcp::handle(&f.cfg, &conn, line).unwrap();
    assert!(silent(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).is_none());
    assert!(silent("   ").is_none());
    assert!(silent("not json").is_none());
}

#[test]
fn every_tool_answers() {
    let (f, conn) = indexed("mcp-tools");

    let (hits, err) = tool(&f, &conn, "find_feature", json!({ "query": "watermark pdf", "limit": 3 }));
    assert!(!err, "{hits}");
    assert_eq!(hits[0]["key"], "wi:123456");
    let presence: Vec<(&str, &str)> = hits[0]["presence"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| (p["branch"].as_str().unwrap(), p["status"].as_str().unwrap()))
        .collect();
    assert_eq!(presence, [("main", "direct"), ("release", "cp"), ("PROD", "cp")]);

    let (cards, err) = tool(&f, &conn, "where_is", json!({ "query": "234567", "repo": "demo" }));
    assert!(!err, "{cards}");
    assert_eq!(cards[0]["key"], "wi:234567");

    let (cmp, err) =
        tool(&f, &conn, "compare_branches", json!({ "repo": "demo", "source": "main", "destination": "release" }));
    assert!(!err, "{cmp}");
    assert_eq!(cmp["missing"][0]["subject"], "feat: export submissions to excel");
    assert_eq!(cmp["variant_only"][0]["subject"], "chore: wire token refresh");

    let (plan, err) = tool(&f, &conn, "port_change", json!({ "query": "excel", "branch": "release" }));
    assert!(!err, "{plan}");
    assert!(plan["script"].as_str().unwrap().contains("git cherry-pick "), "{plan}");

    let (repos, err) = tool(&f, &conn, "list_repos", json!({}));
    assert!(!err, "{repos}");
    assert_eq!(repos[0]["name"], "demo");
    assert_eq!(repos[0]["indexed"], true);
    assert_eq!(repos[0]["branches"], json!(["main", "release"]));
    assert_eq!(repos[0]["environments"][0]["name"], "PROD");
    assert_eq!(repos[0]["changes"], 6);

    // Nothing moved since the fixture was indexed.
    let (re, err) = tool(&f, &conn, "reindex", json!({}));
    assert!(!err, "{re}");
    assert_eq!(re, json!([{ "repo": "demo", "branches": 2, "moved": 0, "new_commits": 0, "changes": 6 }]));
}

#[test]
fn tool_errors_are_results_not_protocol_errors() {
    let (f, conn) = indexed("mcp-errors");
    let (text, err) = tool(&f, &conn, "find_feature", json!({}));
    assert!(err);
    assert_eq!(text, "query is required");
    let (text, err) = tool(&f, &conn, "compare_branches", json!({ "repo": "demo", "source": "main" }));
    assert!(err);
    assert_eq!(text, "destination is required");
    let (text, err) =
        tool(&f, &conn, "port_change", json!({ "query": "no such change anywhere", "branch": "release" }));
    assert!(err);
    assert!(text.as_str().unwrap().contains("no change matches"), "{text}");
    let (text, err) = tool(&f, &conn, "drop_tables", json!({}));
    assert!(err);
    assert_eq!(text, "unknown tool drop_tables");
}

/// The replies a client gets for requests 1 to 5 when an update lands before request `swap`. The stand-in for the new
/// version answers over a pipe and says it is "new".
fn conversation(swap: usize, starts: bool) -> Vec<(i64, String)> {
    let requests: String = (1..=5).map(|id| format!("{{\"id\":{id}}}\n")).collect();
    let reply = |who: &str, line: &str| {
        let id = serde_json::from_str::<Value>(line).unwrap()["id"].as_i64().unwrap();
        json!({ "id": id, "from": who })
    };
    let asked = Cell::new(0);
    let successor = || {
        asked.set(asked.get() + 1);
        if asked.get() != swap || !starts {
            return None;
        }
        let (their_input, input) = std::io::pipe().unwrap();
        let (output, mut their_output) = std::io::pipe().unwrap();
        std::thread::spawn(move || {
            for line in BufReader::new(their_input).lines() {
                writeln!(their_output, "{}", reply("new", &line.unwrap())).unwrap();
            }
        });
        Some(Successor { input: Box::new(input), output: Box::new(output) })
    };
    let mut out = Vec::new();
    mcp::talk(requests.as_bytes(), &mut out, |line| Ok(Some(reply("old", line))), successor).unwrap();
    let text = String::from_utf8(out).unwrap();
    text.lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .map(|v| (v["id"].as_i64().unwrap(), v["from"].as_str().unwrap().to_string()))
        .collect()
}

#[test]
fn an_updated_binary_takes_over_without_losing_or_repeating_a_request() {
    let who = |swap: usize| (1..=5).map(|i| (i, if i as usize >= swap { "new" } else { "old" }.to_string())).collect();
    for swap in [1, 3, 5] {
        let want: Vec<(i64, String)> = who(swap);
        assert_eq!(conversation(swap, true), want, "swapped before request {swap}");
    }
    let stays: Vec<(i64, String)> = who(9);
    assert_eq!(conversation(3, false), stays, "a new version that does not start leaves the old one answering");
}
