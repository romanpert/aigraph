//! MCP server: protocol shape, same JSON as the CLI, freshness on every call.
mod engine_support;
use aigraph::mcp::handle;
use engine_support::TestRepo;
use serde_json::{json, Value};

fn call(r: &TestRepo, name: &str, args: Value) -> (Value, bool) {
    let resp = handle(&r.opts(), &json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":name,"arguments":args}})).unwrap();
    assert_eq!(resp["id"], 7);
    let text = resp["result"]["content"][0]["text"].as_str().unwrap();
    (serde_json::from_str(text).unwrap(), resp["result"]["isError"].as_bool().unwrap())
}

#[test]
fn protocol_basics() {
    let r = TestRepo::new();
    let init = handle(&r.opts(), &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}})).unwrap();
    assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(init["result"]["serverInfo"]["name"], "aigraph");
    assert!(handle(&r.opts(), &json!({"jsonrpc":"2.0","method":"notifications/initialized"})).is_none());
    assert_eq!(handle(&r.opts(), &json!({"jsonrpc":"2.0","id":2,"method":"ping"})).unwrap()["result"], json!({}));
    let list = handle(&r.opts(), &json!({"jsonrpc":"2.0","id":3,"method":"tools/list"})).unwrap();
    let names: Vec<&str> = list["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["query", "context", "impact", "detect_changes", "routes", "status"]);
    for t in list["result"]["tools"].as_array().unwrap() {
        assert_eq!(t["inputSchema"]["type"], "object");
    }
    let err = handle(&r.opts(), &json!({"jsonrpc":"2.0","id":4,"method":"nope"})).unwrap();
    assert_eq!(err["error"]["code"], -32601);
}

#[test]
fn same_json_as_cli_and_fresh_on_every_call() {
    let r = TestRepo::new();
    r.write("a.py", "def function load 1 2\n#\n");
    r.commit("init");
    let (v, err) = call(&r, "context", json!({"name": "load"}));
    assert!(!err);
    assert_eq!(v, r.context("load").unwrap());
    // Edited after the server "started": the next call sees it.
    std::thread::sleep(std::time::Duration::from_millis(20));
    r.write("a.py", "def function load 1 2\n#\ndef function later 3 3\n");
    let (v, err) = call(&r, "query", json!({"text": "later"}));
    assert!(!err);
    assert_eq!(v["results"][0]["name"], "later");
    // Errors are tool errors carrying the contract JSON.
    let (v, err) = call(&r, "impact", json!({"name": "nothing_here"}));
    assert!(err);
    assert_eq!(v["error"], "not_found");
    let (v, err) = call(&r, "impact", json!({}));
    assert!(err);
    assert_eq!(v["error"], "usage");
    let (v, _) = call(&r, "status", json!({}));
    assert_eq!(v["staleness"]["fresh"], true);
    let (v, _) = call(&r, "detect_changes", json!({}));
    assert_eq!(v["changed"][0]["symbol"]["name"], "later");
}
