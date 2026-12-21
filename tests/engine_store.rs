//! The database file: never somebody else's, never half built, and shared by processes.
mod engine_support;
use aigraph::cli::{run_cmd, Cmd};
use aigraph::fresh::Opts;
use engine_support::TestRepo;
use rusqlite::Connection;

fn repo() -> TestRepo {
    let r = TestRepo::new();
    r.write("a.py", "def function load 1 1\n");
    r.commit("init");
    r
}

fn query() -> Cmd {
    Cmd::Query { text: "load".into(), limit: 5, kind: None, path_prefix: None }
}

/// Every command, on a database that belongs to another program.
#[test]
fn another_programs_database_is_left_alone() {
    let r = repo();
    let dir = tempfile::tempdir().unwrap();
    for (name, sql) in [
        ("app.sqlite", "CREATE TABLE clients(id INTEGER); INSERT INTO clients VALUES(7)"),
        // One that even keeps a schema version the way we do.
        ("meta.sqlite", "CREATE TABLE meta(key TEXT, value TEXT); INSERT INTO meta VALUES('schema_version','4'),('tool_version','0.2.0')"),
        ("other.sqlite", "CREATE TABLE meta(id INTEGER)"),
    ] {
        let db = dir.path().join(name);
        Connection::open(&db).unwrap().execute_batch(sql).unwrap();
        let before = std::fs::read(&db).unwrap();
        for cmd in [Cmd::Index { full: false }, Cmd::Index { full: true }, Cmd::Update, Cmd::Status, query()] {
            let e = run_cmd(&Opts { db: Some(db.clone()), ..r.opts() }, &cmd).unwrap_err();
            assert_eq!((e.code, e.exit), ("usage", 2), "{name} {cmd:?}: {e}");
        }
        assert_eq!(std::fs::read(&db).unwrap(), before, "{name}");
    }
}

#[test]
fn a_build_cut_short_is_no_index() {
    // What is left when the first build dies: the file, without a table.
    for bytes in [&b""[..], &blank()] {
        let r = repo();
        let start = || {
            std::fs::create_dir_all(r.db().parent().unwrap()).unwrap();
            std::fs::write(r.db(), bytes).unwrap();
        };
        start();
        let e = run_cmd(&Opts { no_update: true, ..r.opts() }, &query()).unwrap_err();
        assert_eq!((e.code, e.exit), ("stale", 3));
        assert_eq!(r.run(Cmd::Status).unwrap_err().code, "stale");
        assert_eq!(r.run(query()).unwrap()["results"][0]["name"], "load");
    }
}

/// A database in WAL mode with nothing in it.
fn blank() -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("x.db");
    let c = Connection::open(&p).unwrap();
    c.pragma_update(None, "journal_mode", "WAL").unwrap();
    drop(c);
    std::fs::read(p).unwrap()
}

/// How many built it, and that everybody got the answer.
fn all_at_once(r: &TestRepo, cmd: impl Fn() -> Cmd + Sync) -> usize {
    let gate = std::sync::Barrier::new(8);
    std::thread::scope(|s| {
        let calls: Vec<_> = (0..8).map(|_| s.spawn(|| { gate.wait(); r.run(cmd()) })).collect();
        let answers: Vec<_> = calls.into_iter().map(|c| c.join().unwrap()).collect();
        for a in &answers {
            let a = a.as_ref().unwrap_or_else(|e| panic!("{e}"));
            assert_eq!((a["index"]["fresh"].as_bool(), a["index"]["files"].as_i64()), (Some(true), Some(1)), "{a}");
        }
        answers.iter().filter(|a| a.as_ref().is_ok_and(|a| a["files_parsed"] == 1)).count()
    })
}

#[test]
fn the_first_calls_of_many_sessions_all_answer() {
    for _ in 0..5 {
        all_at_once(&repo(), query);
        // Only one of them builds.
        assert_eq!(all_at_once(&repo(), || Cmd::Index { full: false }), 1);
    }
}

#[test]
fn many_sessions_replace_the_index_of_another_version() {
    for _ in 0..5 {
        let r = repo();
        r.index();
        let c = Connection::open(r.db()).unwrap();
        c.execute_batch("UPDATE meta SET value='0.0.1' WHERE key='tool_version'; DROP TABLE routers; CREATE TABLE was_there(x)").unwrap();
        drop(c);
        assert_eq!(all_at_once(&r, || Cmd::Index { full: false }), 1);
        let c = Connection::open(r.db()).unwrap();
        let left: i64 = c.query_row("SELECT COUNT(*) FROM sqlite_master WHERE name='was_there'", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 0, "nothing of the old schema stays");
    }
}

/// Somebody reads while the index is built again: the old one, whole, or the new one.
#[test]
fn a_rebuild_is_never_seen_half_done() {
    let r = repo();
    for i in 0..60 {
        r.write(&format!("m{i}.py"), "def function f 1 1\n");
    }
    r.index();
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            (0..10).for_each(|_| drop(r.index()));
            done.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        let c = Connection::open(r.db()).unwrap();
        let mut reads = 0;
        while !done.load(std::sync::atomic::Ordering::Relaxed) || reads == 0 {
            let n: i64 = c.query_row("SELECT COUNT(*) FROM files", [], |r| r.get(0)).unwrap();
            assert_eq!(n, 61);
            reads += 1;
        }
    });
}
