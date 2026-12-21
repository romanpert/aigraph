//! One bad file costs that file, and says so; one bad tool call costs that call.
//! (A panic inside the resolver is tested in `src/guard.rs`, which can plant one.)
mod engine_support;
use aigraph::cli::Cmd;
use aigraph::index::Extractors;
use aigraph::mcp::handle;
use aigraph::model::{Extractor, Lang};
use engine_support::{callers, TestRepo};
use serde_json::{json, Value};

const REASON: &str = "extractor_panicked";

/// Three files, the second one panics.
fn repo() -> TestRepo {
    let r = TestRepo::new();
    r.write("a.py", "def function load 1 2\n#\n");
    r.write("bad.py", "def function broken 1 2\npanic\n");
    r.write("c.py", "import load a imported=load\ndef function use 2 3\nref call load 3 from=use\n");
    r.commit("init");
    r
}

#[test]
fn one_bad_file_of_three() {
    let r = repo();
    // `Ok` is exit code 0.
    let v = r.run(Cmd::Index { full: true }).unwrap();
    assert_eq!((&v["files_parsed"], &v["extract_panics"], &v["parse_errors"]), (&json!(3), &json!(1), &json!(1)));
    // The other two are whole, edges included.
    assert_eq!(callers(&r.context("load").unwrap()), ["use:call:exact"]);

    let s = r.run(Cmd::Status).unwrap();
    assert_eq!(s["staleness"]["fresh"], true);
    assert_eq!(s["extract_panics"], json!({"total": 1, "files": ["bad.py"]}));
    let top = &s["parse_errors"]["top"][0];
    assert_eq!(top["path"], "bad.py");
    assert_eq!(top["first"], "1: extractor panicked: nothing was extracted from this file");
    // Nothing of the file's text comes out through the panic.
    assert!(!v.to_string().contains("quoting") && !s.to_string().contains("quoting"));

    // Unchanged, it is not retried on every read, and stays reported.
    assert_eq!(r.run(Cmd::Update).unwrap()["files_parsed"], 0);
    assert_eq!(r.run(Cmd::Status).unwrap()["extract_panics"]["total"], 1);
    // Fixed, it is indexed and no longer reported.
    r.write("bad.py", "def function broken 1 2\n#\n");
    assert_eq!(r.context("broken").unwrap()["symbol"]["file"], "bad.py");
    assert_eq!(r.run(Cmd::Status).unwrap()["extract_panics"]["total"], 0);
}

#[test]
fn detect_changes_calls_it_unmapped_not_deleted() {
    let r = repo();
    r.write("a.py", "def function load 1 2\npanic\n");
    let unmapped = |v: &Value| v["unmapped_files"].clone();
    let v = r.detect(false);
    assert_eq!(unmapped(&v), json!([{"path": "a.py", "reason": REASON}]));
    assert_eq!((&v["deleted_symbols"], &v["changed"]), (&json!([]), &json!([])));
    r.git(&["add", "a.py"]);
    let v = r.detect(true);
    assert_eq!(unmapped(&v), json!([{"path": "a.py", "reason": REASON}]));
    assert_eq!(v["deleted_symbols"], json!([]));
    // The base side: what `bad.py` used to define is unknown, and that is said.
    r.write("bad.py", "def function broken 1 2\n#\n");
    let v = r.detect(false);
    assert!(unmapped(&v).as_array().unwrap().contains(&json!({"path": "bad.py", "reason": REASON, "side": "base"})), "{v}");
}

fn no_extractor_survives(_: Lang) -> Option<&'static dyn Extractor> {
    panic!("planted outside any file")
}

#[test]
fn the_mcp_server_outlives_a_panicking_call() {
    let r = repo();
    r.index();
    let call = |ex: Option<Extractors>| {
        let mut opts = r.opts();
        opts.extractors = ex.unwrap_or(opts.extractors);
        let msg = json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"context","arguments":{"name":"load"}}});
        let resp = handle(&opts, &msg).unwrap();
        assert_eq!(resp["id"], 7);
        let v: Value = serde_json::from_str(resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        (v, resp["result"]["isError"].as_bool().unwrap())
    };
    r.write("a.py", "def function load 2 3\n#\n#\n"); // stale: the call has to update
    let (v, err) = call(Some(Extractors(no_extractor_survives)));
    assert!(err);
    assert_eq!(v["error"], "internal");
    assert!(!v.to_string().contains("planted"));
    // The same process answers the next one, updated.
    let (v, err) = call(None);
    assert!(!err, "{v}");
    assert_eq!(v["symbol"]["start_line"], 2);
}

#[test]
fn a_skipped_file_is_unmapped_with_its_reason() {
    let r = repo();
    r.index();
    r.write("big.js", "skip minified\n");
    let v = r.run(Cmd::Update).unwrap();
    assert_eq!((&v["unmapped"]["minified"], &v["extract_panics"]), (&json!(1), &json!(0)));
    let s = r.run(Cmd::Status).unwrap();
    assert_eq!(s["unmapped"]["minified"], 1);
    assert_eq!(s["parse_errors"]["total"], 1, "only the one that panicked");
    let d = r.detect(false);
    assert_eq!(d["unmapped_files"], json!([{"path": "big.js", "reason": "minified"}]));
    // Once it can be extracted it is, and leaves the list.
    r.write("big.js", "def function small 1 1\n");
    assert_eq!(r.context("small").unwrap()["symbol"]["file"], "big.js");
    assert_eq!(r.run(Cmd::Status).unwrap()["unmapped"], json!({}));
}
