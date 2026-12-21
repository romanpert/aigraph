//! Minimal stdio MCP server: newline-delimited JSON-RPC 2.0. Methods: initialize,
//! notifications/initialized, ping, tools/list, tools/call. Each tool call goes through
//! the same dispatcher as the CLI, so freshness is re-checked on EVERY call.

use crate::cli::{run_guarded, Cmd, Direction};
use crate::fresh::Opts;
use anyhow::Result;
use serde_json::{json, Value};
use std::io::{BufRead, Write};

const PROTOCOL: &str = "2025-06-18";

pub fn tools() -> Value {
    let name_args = |extra: Value| {
        let mut props = json!({
            "name": {"type": "string", "description": "Symbol name, qualname (Foo.bar) or file:qualname"},
            "file": {"type": "string", "description": "Repo-relative file to disambiguate"}
        });
        if let (Value::Object(p), Value::Object(e)) = (&mut props, extra) {
            p.extend(e);
        }
        json!({"type": "object", "properties": props, "required": ["name"], "additionalProperties": false})
    };
    json!([
        {
            "name": "query",
            "description": "Full-text search over symbols (names split snake/camel, qualname, path, signature, doc), BM25 ranked.",
            "inputSchema": {"type": "object", "properties": {
                "text": {"type": "string"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 200, "default": 20},
                "kind": {"type": "string", "enum": ["module","class","interface","type_alias","enum","function","method","variable","component","macro"]},
                "path_prefix": {"type": "string"}
            }, "required": ["text"], "additionalProperties": false}
        },
        {
            "name": "context",
            "description": "One symbol: callers, callees, imports, importers, routes, tests; source with content=true.",
            "inputSchema": name_args(json!({"content": {"type": "boolean", "default": false}}))
        },
        {
            "name": "impact",
            "description": "Blast radius: BFS by depth, risk LOW/MEDIUM/HIGH/CRITICAL, tests and routes reached.",
            "inputSchema": name_args(json!({
                "direction": {"type": "string", "enum": ["upstream", "downstream"], "default": "upstream"},
                "depth": {"type": "integer", "minimum": 1, "maximum": 10, "default": 3}
            }))
        },
        {
            "name": "detect_changes",
            "description": "Symbols touched by the working tree (or the index with staged=true) against base, deleted symbols, unmapped files.",
            "inputSchema": {"type": "object", "properties": {
                "base": {"type": "string", "default": "HEAD"},
                "staged": {"type": "boolean", "default": false}
            }, "additionalProperties": false}
        },
        {
            "name": "routes",
            "description": "HTTP and WebSocket (method WS) routes with router prefixes joined, the handlers serving them and the calls reaching them.",
            "inputSchema": {"type": "object", "properties": {
                "path": {"type": "string"}, "method": {"type": "string"}
            }, "additionalProperties": false}
        },
        {
            "name": "status",
            "description": "Index stamp, counts, staleness and parse errors.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false}
        }
    ])
}

fn s(a: &Value, k: &str) -> Option<String> {
    a.get(k).and_then(|v| v.as_str()).map(String::from)
}

/// Tool arguments -> the CLI command they mean.
pub fn to_cmd(name: &str, a: &Value) -> Result<Cmd, String> {
    let need = |k: &str| s(a, k).ok_or_else(|| format!("missing required argument {k:?}"));
    Ok(match name {
        "query" => Cmd::Query {
            text: need("text")?,
            limit: a.get("limit").and_then(|v| v.as_u64()).unwrap_or(20).clamp(1, 200) as usize,
            kind: s(a, "kind"),
            path_prefix: s(a, "path_prefix"),
        },
        "context" => Cmd::Context {
            name: need("name")?,
            file: s(a, "file"),
            content: a.get("content").and_then(|v| v.as_bool()).unwrap_or(false),
        },
        "impact" => Cmd::Impact {
            name: need("name")?,
            file: s(a, "file"),
            direction: if s(a, "direction").as_deref() == Some("downstream") { Direction::Downstream } else { Direction::Upstream },
            depth: a.get("depth").and_then(|v| v.as_u64()).unwrap_or(3).clamp(1, 10) as u32,
        },
        "detect_changes" => Cmd::DetectChanges {
            base: s(a, "base").unwrap_or_else(|| "HEAD".into()),
            staged: a.get("staged").and_then(|v| v.as_bool()).unwrap_or(false),
        },
        "routes" => Cmd::Routes { path: s(a, "path"), method: s(a, "method") },
        "status" => Cmd::Status,
        other => return Err(format!("unknown tool {other:?}")),
    })
}

/// Handle one JSON-RPC message; `None` for notifications.
pub fn handle(opts: &Opts, msg: &Value) -> Option<Value> {
    let id = msg.get("id").cloned();
    let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("");
    let id = id?; // notifications (no id) get no response
    let ok = |result: Value| json!({"jsonrpc": "2.0", "id": id, "result": result});
    let err = |code: i64, m: String| json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": m}});
    Some(match method {
        "initialize" => {
            let pv = msg["params"]["protocolVersion"].as_str().unwrap_or(PROTOCOL).to_string();
            ok(json!({
                "protocolVersion": pv,
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {"name": "aigraph", "version": crate::store::TOOL_VERSION},
                "instructions": "Code graph of this repo. Every answer carries `index` with the commit it describes; a stale index is updated before answering."
            }))
        }
        "ping" => ok(json!({})),
        "tools/list" => ok(json!({"tools": tools()})),
        "tools/call" => {
            let name = msg["params"]["name"].as_str().unwrap_or("");
            let args = msg["params"].get("arguments").cloned().unwrap_or(json!({}));
            let (text, is_error) = match to_cmd(name, &args) {
                Err(e) => (json!({"error": "usage", "message": e}).to_string(), true),
                Ok(cmd) => match run_guarded(opts, &cmd) {
                    Ok(v) => (v.to_string(), false),
                    Err(f) => (f.to_json().to_string(), true),
                },
            };
            ok(json!({"content": [{"type": "text", "text": text}], "isError": is_error}))
        }
        m if m.starts_with("notifications/") => return None,
        m => err(-32601, format!("method not found: {m}")),
    })
}

pub fn serve(opts: &Opts) -> Result<()> {
    let stdin = std::io::stdin();
    let mut out = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let resp = match serde_json::from_str::<Value>(&line) {
            Err(e) => Some(json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": format!("parse error: {e}")}})),
            Ok(Value::Array(batch)) => {
                let v: Vec<Value> = batch.iter().filter_map(|m| handle(opts, m)).collect();
                (!v.is_empty()).then_some(Value::Array(v))
            }
            Ok(msg) => handle(opts, &msg),
        };
        if let Some(r) = resp {
            writeln!(out, "{r}")?;
            out.flush()?;
        }
    }
    Ok(())
}
