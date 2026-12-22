//! The indexes older versions left at the default location: removed once nobody has used
//! them for a while, and never while somebody has one open.
mod engine_support;
use aigraph::cli::{run_cmd, Cmd};
use aigraph::fresh::Opts;
use aigraph::store::{Store, SCHEMA_VERSION};
use engine_support::TestRepo;
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const DAY: Duration = Duration::from_secs(86_400);

fn repo() -> TestRepo {
    let r = TestRepo::new();
    r.write("a.py", "def function load 1 1\n");
    r.commit("init");
    r
}

fn dir(r: &TestRepo) -> PathBuf {
    r.root().join(".git").join("aigraph")
}

fn age(p: &Path, by: Duration) {
    std::fs::File::options().write(true).open(p).unwrap().set_modified(SystemTime::now() - by).unwrap();
}

fn with_tables(p: &Path) -> Store {
    let s = Store::create(p).unwrap();
    aigraph::store::reset(&s.conn, None).unwrap();
    s
}

/// An index as `schema` left it, last written `days` ago.
fn leave(r: &TestRepo, name: &str, schema: &str, by: Duration) -> PathBuf {
    let p = dir(r).join(name);
    let s = with_tables(&p);
    aigraph::store::set_meta(&s.conn, "schema_version", schema).unwrap();
    drop(s);
    age(&p, by);
    p
}

/// What is in the index directory, sorted.
fn names(r: &TestRepo) -> Vec<String> {
    let mut v: Vec<String> =
        std::fs::read_dir(dir(r)).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    v.sort();
    v
}

fn current() -> String {
    format!("index-{SCHEMA_VERSION}.db")
}

#[test]
fn old_indexes_go_once_the_new_one_is_built() {
    let r = repo();
    for (name, schema) in [("index.db", "2"), ("index-1.db", "1"), ("index-2.db", "2")] {
        leave(&r, name, schema, 8 * DAY);
    }
    r.index();
    assert_eq!(names(&r), [current()]);
    assert_eq!(r.context("load").unwrap()["symbol"]["name"], "load");
}

#[test]
fn one_used_lately_stays_until_an_update_finds_it_idle() {
    let r = repo();
    let old = leave(&r, "index-2.db", "2", 7 * DAY - Duration::from_secs(60));
    assert!(r.context("load").is_ok()); // builds the index
    assert!(old.exists());
    let v = r.run(Cmd::Status).unwrap();
    assert_eq!(v["old_indexes"][0]["file"], "index-2.db", "{v}");
    assert_eq!(v["old_indexes"][0]["idle_days"], 6);
    assert_eq!(v["old_indexes"][0]["bytes"], std::fs::metadata(&old).unwrap().len());
    // Later the week is over. A read that changes nothing does not look; the next update does.
    age(&old, 7 * DAY + Duration::from_secs(60));
    r.context("load").unwrap();
    assert!(old.exists());
    std::thread::sleep(Duration::from_millis(20));
    r.write("a.py", "def function load 1 1\n# more\n");
    r.context("load").unwrap();
    assert_eq!(names(&r), [current()]);
    assert_eq!(r.run(Cmd::Status).unwrap()["old_indexes"], serde_json::json!([]));
}

#[test]
fn a_young_wal_means_it_is_in_use() {
    let r = repo();
    let old = leave(&r, "index-2.db", "2", 30 * DAY);
    std::fs::write(dir(&r).join("index-2.db-wal"), "").unwrap();
    r.index();
    assert!(old.exists());
    age(&dir(&r).join("index-2.db-wal"), 30 * DAY);
    r.index();
    assert_eq!(names(&r), [current()], "the -wal and -shm go with it");
}

#[test]
fn one_that_is_open_is_never_touched() {
    let r = repo();
    let old = leave(&r, "index-2.db", "2", 30 * DAY);
    // What an older aigraph holds during a call, however long ago the last write was.
    let held = Store::open(&old).unwrap();
    assert_eq!(held.stamp().unwrap().schema_version, "2");
    age(&dir(&r).join("index-2.db-wal"), 30 * DAY);
    r.index();
    assert!(old.exists());
    // Still whole, and still writable by whoever holds it.
    aigraph::store::set_meta(&held.conn, "x", "y").unwrap();
    assert_eq!(held.meta("x").unwrap().as_deref(), Some("y"));
    drop(held);
    age(&old, 30 * DAY);
    r.index();
    assert_eq!(names(&r), [current()]);
}

#[test]
fn an_older_version_starts_again_from_nothing() {
    // What it does when its file is gone: a new one at the same path.
    let r = repo();
    let old = leave(&r, "index-2.db", "2", 30 * DAY);
    r.index();
    assert!(!old.exists());
    let again = with_tables(&old);
    aigraph::store::set_meta(&again.conn, "schema_version", "2").unwrap();
    drop(again);
    r.index();
    assert!(old.exists(), "written just now");
}

/// An older aigraph calls in a loop while its file is made to look idle and swept. It must
/// read its own data every time, or find no file; never half of one.
#[test]
fn a_session_that_keeps_calling_never_reads_a_broken_index() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let r = repo();
    let path = leave(&r, "index-2.db", "2", 30 * DAY);
    let done = AtomicBool::new(false);
    let (mut read, mut built, mut vanished, mut swept) = (0, 0, 0, 0);
    std::thread::scope(|s| {
        s.spawn(|| {
            let (repo, opts) = (aigraph::git::Repo::discover(r.root()).unwrap(), r.opts());
            for round in 0..20_000 {
                if round >= 400 && swept > 0 {
                    break;
                }
                if let Ok(f) = std::fs::File::options().write(true).open(&path) {
                    let _ = f.set_modified(SystemTime::now() - 30 * DAY);
                }
                let before = path.exists();
                aigraph::old_index::sweep(&repo, &opts);
                swept += usize::from(before && !path.exists());
            }
            done.store(true, Ordering::Relaxed);
        });
        for turn in 0u64.. {
            if done.load(Ordering::Relaxed) {
                break;
            }
            std::thread::sleep(Duration::from_micros(turn * 137 % 5000)); // each side wins some
            if !path.exists() {
                let st = with_tables(&path);
                aigraph::store::set_meta(&st.conn, "schema_version", "2").unwrap();
                built += 1;
                continue;
            }
            match Store::open(&path) {
                Ok(st) => {
                    assert_eq!(st.stamp().unwrap().schema_version, "2");
                    let ok: String = st.conn.query_row("PRAGMA integrity_check", [], |r| r.get(0)).unwrap();
                    assert_eq!(ok, "ok");
                    read += 1;
                }
                // Gone between looking and opening: one failed call, and the next builds.
                Err(_) => vanished += 1,
            }
        }
    });
    eprintln!("read {read}, built {built}, vanished {vanished}, swept {swept}");
    assert!(read > 0 && swept > 0, "both sides really ran: read {read}, swept {swept}");
}

#[test]
fn anything_else_in_the_directory_stays() {
    let r = repo();
    let newer = format!("index-{}.db", SCHEMA_VERSION.parse::<u32>().unwrap() + 1);
    let mut keep = vec![current()];
    for name in [newer.as_str(), "index-02.db", "index-+1.db", "index-.db", "index-x.db", "my.db", "index-2.db.bak", "Index-2.db2"] {
        leave(&r, name, "1", 30 * DAY);
        keep.push(name.into());
    }
    // An old name that holds something else: the current schema (somebody's `--db`), no
    // schema at all, not a database, or a directory.
    leave(&r, "index.db", SCHEMA_VERSION, 30 * DAY);
    leave(&r, "index-0.db", "", 30 * DAY);
    std::fs::write(dir(&r).join("index-1.db"), "not a database, but long enough to be read as one").unwrap();
    age(&dir(&r).join("index-1.db"), 30 * DAY);
    std::fs::create_dir(dir(&r).join("index-2.db")).unwrap();
    keep.extend(["index.db", "index-0.db", "index-1.db", "index-2.db"].map(String::from));
    r.index();
    keep.sort();
    assert_eq!(names(&r), keep);
    // Those that will not go on their own are not hidden.
    let v = r.run(Cmd::Status).unwrap();
    let listed: Vec<&str> = v["old_indexes"].as_array().unwrap().iter().map(|o| o["file"].as_str().unwrap()).collect();
    assert_eq!(listed, ["index-0.db", "index-1.db", "index.db"]);
}

#[test]
fn an_index_kept_elsewhere_removes_nothing() {
    let r = repo();
    let old = leave(&r, "index-2.db", "2", 30 * DAY);
    let elsewhere = tempfile::tempdir().unwrap();
    let beside = elsewhere.path().join("index-1.db");
    drop(with_tables(&beside));
    age(&beside, 30 * DAY);
    let opts = Opts { db: Some(elsewhere.path().join("mine.db")), ..r.opts() };
    run_cmd(&opts, &Cmd::Index { full: true }).unwrap();
    assert!(old.exists() && beside.exists());
}

#[test]
fn a_linked_index_directory_is_left_alone() {
    let r = repo();
    let real = tempfile::tempdir().unwrap();
    let link = dir(&r);
    #[cfg(unix)]
    std::os::unix::fs::symlink(real.path(), &link).unwrap();
    #[cfg(windows)]
    {
        // A junction needs no privilege.
        let out = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&link).arg(real.path()).output().unwrap();
        assert!(out.status.success());
    }
    let old = leave(&r, "index-2.db", "2", 30 * DAY);
    r.index();
    assert!(old.exists());
}

#[test]
fn a_read_only_old_index_does_not_fail_the_command() {
    let r = repo();
    let old = leave(&r, "index-2.db", "2", 30 * DAY);
    let mut p = std::fs::metadata(&old).unwrap().permissions();
    p.set_readonly(true);
    std::fs::set_permissions(&old, p.clone()).unwrap();
    // Root writes a read-only file all the same: then the old index may go, as any other.
    let can_write = std::fs::OpenOptions::new().write(true).open(&old).is_ok();
    let v = r.run(Cmd::Index { full: true });
    if old.exists() {
        #[allow(clippy::permissions_set_readonly_false)]
        p.set_readonly(false);
        std::fs::set_permissions(&old, p).unwrap();
    }
    assert_eq!(v.unwrap()["index"]["fresh"], true);
    if !can_write {
        assert!(Connection::open(&old).is_ok() && old.exists());
    }
}
