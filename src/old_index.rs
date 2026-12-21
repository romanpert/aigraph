//! The indexes older versions left behind. The schema is in the file name, so a new one
//! starts its own file and the old one, hundreds of MB, would stay for ever.
//!
//! An older aigraph may still be running in another session. It opens its index once per
//! call, so "nobody has it open" is not "nobody uses it": an old index only goes after a
//! week without a write, and only with the file locked against everybody else. Should that
//! older version come back later, it builds its index again.
//!
//! A failure never reaches the answer. What is still there is listed by `aigraph status`,
//! and `AIGRAPH_TRACE=1` says why.

use crate::fresh::{custom_db, default_dir, tracer, Opts};
use crate::git::Repo;
use crate::index::mtime_ns;
use crate::store::{get_meta, SCHEMA_VERSION};
use anyhow::{bail, ensure, Context, Result};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

const IDLE: Duration = Duration::from_secs(7 * 86_400);

/// Remove the old indexes nobody uses. Only at the default location of this work tree.
pub fn sweep(repo: &Repo, opts: &Opts) {
    let lap = tracer("old index");
    for path in list(repo, opts) {
        match remove(&path) {
            Ok(()) => lap(&format!("{} removed", path.display())),
            Err(e) => lap(&format!("{} kept, {e:#}", path.display())),
        }
    }
}

/// For `status`: those still there.
pub fn report(repo: &Repo, opts: &Opts) -> Value {
    let one = |p: PathBuf| {
        json!({
            "file": p.file_name().unwrap_or_default().to_string_lossy(),
            "bytes": std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0),
            "idle_days": idle_for(&p).map(|d| d.as_secs() / 86_400).unwrap_or(0),
        })
    };
    list(repo, opts).into_iter().map(one).collect()
}

/// Regular files (no links, no directories) with the name of an older schema's index.
fn list(repo: &Repo, opts: &Opts) -> Vec<PathBuf> {
    let dir = default_dir(repo);
    if custom_db(opts).is_some() || !std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
        return Vec::new();
    }
    let entries = std::fs::read_dir(&dir).into_iter().flatten().flatten();
    let mut v: Vec<PathBuf> = entries
        .filter(|e| e.file_name().to_str().is_some_and(is_old_name) && e.file_type().is_ok_and(|t| t.is_file()))
        .map(|e| e.path())
        .collect();
    v.sort();
    v
}

/// `index.db` (before the schema was in the name) or `index-<n>.db` with an older `n`.
fn is_old_name(name: &str) -> bool {
    let number = |s: &str| s.parse::<u32>().ok().filter(|n| n.to_string() == s);
    let schema = name.strip_prefix("index-").and_then(|r| number(r.strip_suffix(".db")?));
    name == "index.db" || schema.is_some_and(is_older)
}

fn is_older(schema: u32) -> bool {
    SCHEMA_VERSION.parse().is_ok_and(|now: u32| schema < now)
}

fn since_written(p: &Path) -> Option<Duration> {
    let m = std::fs::symlink_metadata(p).ok()?;
    let age = crate::index::now_ns().checked_sub(mtime_ns(&m))?;
    Some(Duration::from_nanos(age.try_into().unwrap_or(0))) // from the future: just now
}

/// Time since the last write, to the database or to its write-ahead log.
fn idle_for(db: &Path) -> Option<Duration> {
    let wal = PathBuf::from(format!("{}-wal", db.display()));
    Some(since_written(db)?.min(since_written(&wal).unwrap_or(Duration::MAX)))
}

fn remove(db: &Path) -> Result<()> {
    ensure!(idle_for(db).context("gone")? >= IDLE, "written lately");
    let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    conn.busy_timeout(Duration::ZERO)?;
    conn.pragma_update(None, "locking_mode", "EXCLUSIVE")?;
    // This read takes the lock, and fails if anybody else has the file open.
    let schema = get_meta(&conn, "schema_version")?.unwrap_or_default();
    ensure!(schema.parse().is_ok_and(is_older), "it holds schema {schema:?}");
    // Between the first look and the lock, the file may have been replaced by a new one.
    ensure!(since_written(db).context("gone")? >= IDLE, "written lately");
    // Folds the log into the database and removes the -wal and the -shm.
    let mode: String = conn.pragma_update_and_check(None, "journal_mode", "DELETE", |r| r.get(0))?;
    if mode != "delete" {
        bail!("journal mode is still {mode}");
    }
    conn.execute_batch("BEGIN EXCLUSIVE")?;
    // Windows refuses to remove a file anybody has open, us included. Unix does not, so
    // there it goes while we hold the lock.
    #[cfg(windows)]
    drop(conn);
    std::fs::remove_file(db)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_older_schemas_have_an_old_name() {
        let now: u32 = SCHEMA_VERSION.parse().unwrap();
        assert!(is_old_name("index.db") && is_old_name("index-1.db"));
        assert!(is_old_name(&format!("index-{}.db", now - 1)));
        assert!(!is_old_name(&format!("index-{now}.db")));
        assert!(!is_old_name(&format!("index-{}.db", now + 1)));
        for other in ["index-.db", "index--1.db", "index-+1.db", "index-01.db", "index-1.db-wal", "index-1", "x-1.db", "index-99999999999.db"] {
            assert!(!is_old_name(other), "{other}");
        }
    }
}
