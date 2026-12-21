//! The stamp and the gate: never answer stale; refuse with exit 3 when told not to update.
mod engine_support;
use aigraph::cli::{run_cmd, Cmd};
use aigraph::fresh::Opts;
use engine_support::TestRepo;
use std::time::Duration;

fn no_update(r: &TestRepo) -> Opts {
    Opts { no_update: true, ..r.opts() }
}

fn query_cmd() -> Cmd {
    Cmd::Query { text: "load".into(), limit: 5, kind: None, path_prefix: None }
}

fn repo() -> TestRepo {
    let r = TestRepo::new();
    r.write("a.py", "def function load 1 2\n#\n");
    r.write("docs/readme.md", "hello\n");
    r.commit("init");
    r.index();
    r
}

#[test]
fn good_case_fresh_answers_without_update() {
    let r = repo();
    let v = run_cmd(&no_update(&r), &query_cmd()).unwrap();
    assert_eq!(v["index"]["fresh"], true);
    assert_eq!(v["results"][0]["name"], "load");
    assert_eq!(v["index"]["commit"].as_str().unwrap(), r.git(&["rev-parse", "HEAD"]).trim());
}

#[test]
fn symbol_created_after_indexing_appears_after_auto_update() {
    let r = repo();
    std::thread::sleep(Duration::from_millis(20));
    r.write("a.py", "def function load 1 2\n#\ndef function brand_new 3 4\n#\n");
    // --no-update refuses…
    let e = run_cmd(&no_update(&r), &Cmd::Context { name: "brand_new".into(), file: None, content: false }).unwrap_err();
    assert_eq!((e.code, e.exit), ("stale", 3));
    assert_eq!(e.extra["changed_files"], 1);
    // …the default updates and answers.
    let v = r.context("brand_new").unwrap();
    assert_eq!(v["symbol"]["qualname"], "brand_new");
    assert_eq!(v["index"]["fresh"], true);
}

#[test]
fn new_file_in_new_directory_is_noticed() {
    let r = repo();
    std::thread::sleep(Duration::from_millis(20));
    r.write("deep/er/b.py", "def function fresh_one 1 2\n#\n");
    let e = run_cmd(&no_update(&r), &query_cmd()).unwrap_err();
    assert_eq!(e.exit, 3);
    assert_eq!(r.context("fresh_one").unwrap()["symbol"]["file"], "deep/er/b.py");
}

#[test]
fn deleted_file_is_noticed() {
    let r = repo();
    r.write("b.py", "def function gone 1 2\n#\n");
    assert!(r.context("gone").is_ok());
    std::thread::sleep(Duration::from_millis(20));
    r.remove("b.py");
    let e = r.context("gone").unwrap_err();
    assert_eq!((e.code, e.exit), ("not_found", 2));
}

#[test]
fn boundary_same_size_edit_is_detected_and_touch_is_not_stale() {
    let r = repo();
    std::thread::sleep(Duration::from_millis(20));
    // Same byte count, one character changed.
    r.write("a.py", "def function lose 1 2\n#\n");
    let e = run_cmd(&no_update(&r), &query_cmd()).unwrap_err();
    assert_eq!(e.code, "stale");
    // Touch: identical content rewritten -> still fresh with --no-update.
    let r = repo();
    std::thread::sleep(Duration::from_millis(20));
    r.write("a.py", "def function load 1 2\n#\n");
    let v = run_cmd(&no_update(&r), &query_cmd()).unwrap();
    assert_eq!(v["index"]["fresh"], true);
}

#[test]
fn head_moves_without_content_change() {
    let r = repo();
    r.git(&["commit", "-q", "--allow-empty", "-m", "empty"]);
    let e = run_cmd(&no_update(&r), &query_cmd()).unwrap_err();
    assert_eq!(e.code, "stale");
    assert_eq!(e.extra["behind"], 1);
    let v = r.run(query_cmd()).unwrap();
    assert_eq!(v["index"]["commit"].as_str().unwrap(), r.git(&["rev-parse", "HEAD"]).trim());
}

#[test]
fn untracked_change_is_part_of_the_state() {
    let r = repo();
    std::thread::sleep(Duration::from_millis(20));
    r.write("untracked.py", "def function u 1 1\n");
    assert!(run_cmd(&no_update(&r), &query_cmd()).is_err());
    assert!(r.context("u").is_ok());
    // Ignored files are not part of the index state.
    r.write(".gitignore", "ignored/\n");
    r.run(Cmd::Update).unwrap();
    std::thread::sleep(Duration::from_millis(20));
    r.write("ignored/z.py", "def function z 1 1\n");
    let v = run_cmd(&no_update(&r), &query_cmd()).unwrap();
    assert_eq!(v["index"]["fresh"], true);
}

#[test]
fn org_mismatch_is_refused() {
    let r = TestRepo::new();
    r.write("a.py", "def function load 1 2\n#\n");
    r.commit("init");
    let with = |org: &str| Opts { org: Some(org.into()), ..r.opts() };
    run_cmd(&with("acme"), &Cmd::Index { full: true }).unwrap();
    assert!(run_cmd(&with("acme"), &query_cmd()).is_ok());
    for cmd in [query_cmd(), Cmd::Index { full: true }, Cmd::Update, Cmd::Status] {
        let e = run_cmd(&with("other"), &cmd).unwrap_err();
        assert_eq!((e.code, e.exit), ("org_mismatch", 3), "{cmd:?}");
    }
    // The stored org survives a rebuild.
    run_cmd(&with("acme"), &Cmd::Index { full: true }).unwrap();
    assert!(run_cmd(&with("acme"), &query_cmd()).is_ok());
}

#[test]
fn version_mismatch_requires_rebuild() {
    let r = repo();
    let c = rusqlite::Connection::open(r.db()).unwrap();
    c.execute("UPDATE meta SET value='0.0.0' WHERE key='tool_version'", []).unwrap();
    drop(c);
    let e = r.run(query_cmd()).unwrap_err();
    assert_eq!((e.code, e.exit), ("rebuild_required", 3));
    assert_eq!(e.extra["fix"], "aigraph index --full");
    r.run(Cmd::Index { full: true }).unwrap();
    assert!(r.run(query_cmd()).is_ok());
}

#[test]
fn read_only_db_answers_fresh_and_refuses_stale() {
    let r = repo();
    // Fold the WAL into the main file, copy it OUTSIDE the repo, make it read-only.
    let c = rusqlite::Connection::open(r.db()).unwrap();
    c.pragma_update(None, "wal_checkpoint", "TRUNCATE").unwrap();
    c.pragma_update(None, "journal_mode", "DELETE").unwrap();
    drop(c);
    let elsewhere = tempfile::tempdir().unwrap();
    let ro = elsewhere.path().join("ro.db");
    std::fs::copy(r.db(), &ro).unwrap();
    let set_ro = |on: bool| {
        let mut p = std::fs::metadata(&ro).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        p.set_readonly(on);
        std::fs::set_permissions(&ro, p).unwrap();
    };
    set_ro(true);
    let opts = Opts { db: Some(ro.clone()), ..r.opts() };
    let ok = run_cmd(&opts, &query_cmd());
    std::thread::sleep(Duration::from_millis(20));
    r.write("a.py", "def function load 1 2\n#\n#\n");
    let refused = run_cmd(&opts, &query_cmd()); // no --no-update: still must not write
    let update = run_cmd(&opts, &Cmd::Update);
    set_ro(false);
    assert_eq!(ok.unwrap()["index"]["fresh"], true);
    let e = refused.unwrap_err();
    assert_eq!((e.code, e.exit), ("stale", 3));
    assert_eq!(update.unwrap_err().code, "read_only");
}

#[test]
fn status_reports_staleness_without_fixing_it() {
    let r = repo();
    std::thread::sleep(Duration::from_millis(20));
    r.write("a.py", "def function load 1 2\n#\n#\n");
    let v = r.run(Cmd::Status).unwrap();
    assert_eq!(v["staleness"]["fresh"], false);
    assert_eq!(v["staleness"]["changed_files"], 1);
    assert_eq!(v["index"]["fresh"], false);
    assert_eq!(v["unmapped"]["unsupported_extension"], 1);
}
