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

/// The gate alone must notice each edit: no directory of the work tree moves.
#[test]
fn what_decides_the_listing_is_watched() {
    let names = |r: &TestRepo| -> Vec<String> {
        let v = r.run(Cmd::Query { text: "gen".into(), limit: 9, kind: Some("function".into()), path_prefix: None }).unwrap();
        v["results"].as_array().unwrap().iter().map(|s| s["name"].as_str().unwrap().to_string()).collect()
    };
    let start = |ignore: &str| {
        let r = repo();
        r.write(ignore, "gen.py\n");
        r.write("sub/a.py", "def function other 1 1\n");
        r.commit("ignore");
        r.write("gen.py", "def function gen 1 1\n");
        r.write("sub/gen.py", "def function gen_sub 1 1\n");
        settle();
        r
    };
    // Rewriting a file in place moves its mtime only.
    let r = start(".gitignore");
    assert_eq!(names(&r), Vec::<String>::new());
    r.write(".gitignore", "other\n");
    assert_eq!(names(&r).len(), 2);
    r.write(".gitignore", "gen.py\n");
    assert_eq!(names(&r), Vec::<String>::new());

    let r = start("sub/.gitignore");
    assert_eq!(names(&r), ["gen"]);
    r.write("sub/.gitignore", "other\n");
    assert_eq!(names(&r).len(), 2);

    // One that git itself ignores still counts.
    let r = start("sub/.gitignore");
    r.write("sub/.gitignore", ".gitignore\ngen.py\n");
    r.git(&["rm", "-q", "--cached", "sub/.gitignore"]);
    settle();
    assert_eq!(names(&r), ["gen"]);
    r.write("sub/.gitignore", ".gitignore\n");
    assert_eq!(names(&r).len(), 2);

    let r = start(".git/info/exclude");
    assert_eq!(names(&r), Vec::<String>::new());
    r.write(".git/info/exclude", "");
    assert_eq!(names(&r).len(), 2);

    let r = start(".gitignore");
    assert_eq!(names(&r), Vec::<String>::new());
    r.git(&["add", "-f", "gen.py"]);
    assert_eq!(names(&r), ["gen"]);
    r.git(&["rm", "-q", "--cached", "gen.py"]);
    assert_eq!(names(&r), Vec::<String>::new());
}

/// Let clocks move past the files just written, so that their mtimes are not "too recent".
fn settle() {
    std::thread::sleep(std::time::Duration::from_millis(30));
}

#[test]
fn an_index_git_writes_again_does_not_list_the_repo_every_time() {
    let r = repo();
    r.index();
    r.write("a.py", "def function changed 1 1\n");
    r.git(&["add", "a.py"]);
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let line = || rusqlite::Connection::open(r.db()).unwrap().query_row("SELECT value FROM meta WHERE key='git_index'", [], |r| r.get::<_, String>(0)).unwrap();
    let before = line();
    r.run(query_cmd()).unwrap();
    let after = line();
    assert_ne!(before, after, "the index has another stat");
    assert_eq!(before.rsplit(' ').next(), after.rsplit(' ').next(), "and tracks the same");
    let m = std::fs::metadata(r.root().join(".git/index")).unwrap();
    assert!(after.starts_with(&format!("{} {} ", aigraph::index::mtime_ns(&m), m.len())));
}

/// A file made while the gate lists the repo: the listing may not have it, so its directory
/// must not be remembered as seen.
#[test]
fn a_file_made_during_the_listing_is_found_next_time() {
    use aigraph::{fresh, index, store::Store};
    let r = repo();
    r.index();
    settle();
    r.write("one.py", "def function one 1 1\n");
    let git = aigraph::git::Repo::discover(r.root()).unwrap();
    let mut st = Store::open(&r.db()).unwrap();
    let stamp = st.stamp().unwrap();
    let d = fresh::drift(&git, &st, &stamp).unwrap();
    r.write("two.py", "def function two 1 1\n");
    settle();
    let (listing, look) = d.plan();
    index::update(&git, &mut st, listing, Some(&look), r.opts().extractors).unwrap();
    drop(st);
    assert_eq!(r.context("two").unwrap()["symbol"]["name"], "two");
}

#[test]
fn any_file_a_tsconfig_extends_is_watched() {
    let paths = |to: &str| format!("{{\"compilerOptions\":{{\"paths\":{{\"@/*\":[\"./{to}/*\"]}}}}}}");
    let callee = |r: &TestRepo| -> String {
        let v = r.run(Cmd::Context { name: "go".into(), file: None, content: false }).unwrap();
        v["callees"][0]["symbol"]["file"].as_str().unwrap_or("-").to_string()
    };
    for base in ["base.json", "config/base.json", ".nuxt/tsconfig.json"] {
        let up = if base.contains('/') { "../" } else { "" };
        let r = TestRepo::new();
        r.write(".gitignore", ".nuxt\n");
        r.write("tsconfig.json", &format!("{{\"extends\":\"./{base}\"}}"));
        r.write("one/lib.ts", "def function save 1 1 exported\n");
        r.write("two/lib.ts", "def function save 1 1 exported\n");
        r.write("main.ts", "import save @/lib imported=save\ndef function go 2 9\nref call save 3 from=go\n");
        if base != "base.json" {
            r.write(base, &paths(&format!("{up}one")));
        }
        r.commit("start");
        settle();
        if base == "base.json" {
            assert_eq!(callee(&r), "-", "it is missing, and that is remembered");
            r.write(base, &paths("one"));
        }
        assert_eq!(callee(&r), "one/lib.ts", "{base}");
        r.write(base, &paths(&format!("{up}two")));
        assert_eq!(run_cmd(&no_update(&r), &query_cmd()).unwrap_err().code, "stale", "{base}");
        assert_eq!(callee(&r), "two/lib.ts", "{base}");
        r.remove(base);
        assert_eq!(callee(&r), "-", "{base}");
    }
}

#[test]
fn a_config_too_large_to_be_one_is_not_read() {
    let r = TestRepo::new();
    let pad = " ".repeat(aigraph::index::MAX_FILE_BYTES as usize);
    r.write("tsconfig.json", &format!("{{\"compilerOptions\":{{\"paths\":{{\"@/*\":[\"./one/*\"]}}}}}}{pad}"));
    r.write("one/lib.ts", "def function save 1 1 exported\n");
    r.write("other/lib.ts", "def function save 1 1 exported\n");
    r.write("main.ts", "import save @/lib imported=save\ndef function go 2 9\nref call save 3 from=go\n");
    r.commit("start");
    let v = r.run(Cmd::Context { name: "go".into(), file: None, content: false }).unwrap();
    assert_eq!(v["callees"].as_array().unwrap().len(), 0);
}
