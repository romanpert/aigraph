//! SQLite store: schema, open (read-write or read-only), meta and the stamp.
//! One writer at a time (`BEGIN IMMEDIATE`), WAL so readers never block.

use crate::error::{Fail, Res};
use anyhow::{Context, Result};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub const SCHEMA_VERSION: &str = "4";
pub const TOOL_VERSION: &str = env!("CARGO_PKG_VERSION");

pub struct Store {
    pub conn: Connection,
    pub read_only: bool,
    pub path: PathBuf,
    /// Do the ids in `git_proven` still hold? Not when the attributes files changed since
    /// and the index could not be written.
    pub proven: bool,
}

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS files(
  id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE, lang TEXT NOT NULL, blob_sha TEXT NOT NULL,
  size INTEGER NOT NULL, mtime_ns INTEGER NOT NULL, is_test INTEGER NOT NULL,
  parse_errors INTEGER NOT NULL, first_error TEXT, exports TEXT,
  panicked INTEGER NOT NULL DEFAULT 0,
  git_sha TEXT, git_sha_lf TEXT, git_proven TEXT);
CREATE TABLE IF NOT EXISTS unmapped(
  path TEXT PRIMARY KEY, reason TEXT NOT NULL, lang TEXT, blob_sha TEXT, size INTEGER, mtime_ns INTEGER,
  git_sha TEXT, git_sha_lf TEXT, git_proven TEXT);
CREATE TABLE IF NOT EXISTS dirs(path TEXT PRIMARY KEY, mtime_ns INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS symbols(
  id INTEGER PRIMARY KEY, file_id INTEGER NOT NULL, kind TEXT NOT NULL, name TEXT NOT NULL,
  qualname TEXT NOT NULL, start_line INTEGER NOT NULL, end_line INTEGER NOT NULL, parent_id INTEGER,
  signature TEXT NOT NULL, doc TEXT, exported INTEGER NOT NULL, bases TEXT NOT NULL DEFAULT '');
CREATE INDEX IF NOT EXISTS symbols_name ON symbols(name);
CREATE INDEX IF NOT EXISTS symbols_qualname ON symbols(qualname);
CREATE INDEX IF NOT EXISTS symbols_file ON symbols(file_id);
CREATE INDEX IF NOT EXISTS symbols_bases ON symbols(file_id, bases) WHERE bases <> '';
CREATE TABLE IF NOT EXISTS imports(
  id INTEGER PRIMARY KEY, file_id INTEGER NOT NULL, local TEXT NOT NULL, module TEXT NOT NULL,
  imported TEXT, level INTEGER NOT NULL, line INTEGER NOT NULL, reexport INTEGER NOT NULL,
  target_file_id INTEGER, target_symbol_id INTEGER, confidence TEXT);
CREATE INDEX IF NOT EXISTS imports_file ON imports(file_id);
CREATE INDEX IF NOT EXISTS imports_target ON imports(target_file_id);
CREATE INDEX IF NOT EXISTS imports_imported ON imports(imported);
CREATE INDEX IF NOT EXISTS imports_module ON imports(module);
CREATE TABLE IF NOT EXISTS refs(
  id INTEGER PRIMARY KEY, file_id INTEGER NOT NULL, from_symbol_id INTEGER, kind TEXT NOT NULL,
  name TEXT NOT NULL, receiver TEXT, line INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS refs_file ON refs(file_id);
CREATE INDEX IF NOT EXISTS refs_name ON refs(name, receiver, file_id);
CREATE INDEX IF NOT EXISTS refs_dotted ON refs(receiver, file_id) WHERE instr(receiver, '.') > 0;
CREATE TABLE IF NOT EXISTS edges(
  src_id INTEGER NOT NULL, dst_id INTEGER NOT NULL, kind TEXT NOT NULL, line INTEGER NOT NULL,
  confidence TEXT NOT NULL, file_id INTEGER NOT NULL, ref_id INTEGER);
CREATE INDEX IF NOT EXISTS edges_dst ON edges(dst_id);
CREATE INDEX IF NOT EXISTS edges_src ON edges(src_id);
CREATE INDEX IF NOT EXISTS edges_file ON edges(file_id);
CREATE INDEX IF NOT EXISTS edges_ref ON edges(ref_id);
CREATE TABLE IF NOT EXISTS routes(
  id INTEGER PRIMARY KEY, file_id INTEGER NOT NULL, side TEXT NOT NULL, method TEXT NOT NULL,
  path_raw TEXT NOT NULL, path_norm TEXT NOT NULL, symbol_id INTEGER, line INTEGER NOT NULL,
  router TEXT, prefix_hint TEXT, truncated INTEGER NOT NULL DEFAULT 0);
CREATE INDEX IF NOT EXISTS routes_file ON routes(file_id);
CREATE INDEX IF NOT EXISTS routes_symbol ON routes(symbol_id);
CREATE TABLE IF NOT EXISTS route_paths(route_id INTEGER NOT NULL, path_norm TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS route_paths_route ON route_paths(route_id);
CREATE TABLE IF NOT EXISTS routers(
  file_id INTEGER NOT NULL, router TEXT NOT NULL, included_into TEXT, prefix TEXT, line INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS routers_file ON routers(file_id);
CREATE VIRTUAL TABLE IF NOT EXISTS symbols_fts USING fts5(
  name_tokens, qualname, path, signature, doc, content='', contentless_delete=1);
"#;

/// Empty tables, whatever schema was there. Only for a file that holds an index, or nothing.
pub fn reset(conn: &Connection, org: Option<&str>) -> Result<()> {
    conn.execute_batch("DROP TABLE IF EXISTS symbols_fts")?; // first: it owns other tables
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for t in tables {
        conn.execute_batch(&format!("DROP TABLE \"{t}\""))?;
    }
    conn.execute_batch(SCHEMA)?;
    if let Some(org) = org {
        set_meta(conn, "org_id", org)?;
    }
    Ok(())
}

/// No tables: a file just made, or one whose first build was cut short.
fn is_blank(conn: &Connection) -> Result<bool> {
    Ok(!conn.prepare("SELECT 1 FROM sqlite_master")?.exists([])?)
}

/// `--db` can name any file: one that is not ours is never written.
fn refuse_foreign(conn: &Connection, path: &Path) -> Res<()> {
    let ours = || -> Result<bool> {
        let fts = conn.prepare("SELECT 1 FROM sqlite_master WHERE name='symbols_fts'")?.exists([])?;
        Ok(fts && get_meta(conn, "schema_version")?.is_some_and(|v| !v.is_empty()))
    };
    if is_blank(conn)? || ours()? {
        return Ok(());
    }
    Err(Fail::usage(format!("{} is a database, but not an aigraph index: it is left as it is", path.display())))
}

/// Drop the secondary indexes for a bulk load; returns the SQL that recreates them.
pub fn drop_indexes(conn: &Connection) -> Result<Vec<String>> {
    let rows: Vec<(String, String)> = conn
        .prepare("SELECT name, sql FROM sqlite_master WHERE type='index' AND sql IS NOT NULL")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    for (name, _) in &rows {
        conn.execute_batch(&format!("DROP INDEX \"{name}\""))?;
    }
    Ok(rows.into_iter().map(|r| r.1).collect())
}

/// How long to wait for another process that is writing.
pub const BUSY: std::time::Duration = std::time::Duration::from_secs(10);

fn pragmas(conn: &Connection, rw: bool) -> Result<()> {
    conn.busy_timeout(BUSY)?;
    if rw {
        // (With several processes on a new file, this one does not wait its turn by itself.)
        let mut tries = 0;
        while let Err(e) = conn.pragma_update(None, "journal_mode", "WAL") {
            tries += 1;
            if tries > 100 || e.sqlite_error_code() != Some(rusqlite::ErrorCode::DatabaseBusy) {
                return Err(e.into());
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    conn.pragma_update(None, "cache_size", -65536)?;
    conn.pragma_update(None, "mmap_size", 268_435_456i64)?;
    Ok(())
}

impl Store {
    /// Open an existing DB (read-write when the file allows it, else read-only).
    pub fn open(path: &Path) -> Res<Store> {
        Store::open_with(path, OpenFlags::empty())
    }

    /// Open a DB, or an empty file where there is none: its tables come with the first build.
    pub fn create(path: &Path) -> Res<Store> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("mkdir {}", dir.display()))?;
        }
        Store::open_with(path, OpenFlags::SQLITE_OPEN_CREATE)
    }

    fn open_with(path: &Path, extra: OpenFlags) -> Res<Store> {
        let store = |conn, read_only| Store { conn, read_only, path: path.to_path_buf(), proven: true };
        let ro_file = std::fs::metadata(path).map(|m| m.permissions().readonly()).unwrap_or(false);
        if !ro_file {
            if let Ok(conn) = Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX | extra,
            ) {
                refuse_foreign(&conn, path)?;
                if pragmas(&conn, true).is_ok() {
                    return Ok(store(conn, false));
                }
            }
        }
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .with_context(|| format!("open {}", path.display()))?;
        refuse_foreign(&conn, path)?;
        pragmas(&conn, false)?;
        Ok(store(conn, true))
    }

    pub fn is_blank(&self) -> Result<bool> {
        is_blank(&self.conn)
    }

    pub fn meta(&self, key: &str) -> Result<Option<String>> {
        get_meta(&self.conn, key)
    }

    pub fn stamp(&self) -> Result<Stamp> {
        Stamp::load(&self.conn)
    }
}

pub fn get_meta(conn: &Connection, key: &str) -> Result<Option<String>> {
    let has_meta: bool = conn
        .query_row("SELECT 1 FROM sqlite_master WHERE type='table' AND name='meta'", [], |_| Ok(true))
        .optional()?
        .unwrap_or(false);
    if !has_meta {
        return Ok(None);
    }
    Ok(conn.query_row("SELECT value FROM meta WHERE key=?1", [key], |r| r.get(0)).optional()?)
}

pub fn set_meta(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO meta(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![key, value],
    )?;
    Ok(())
}

/// What the index describes. `head_commit` empty = unborn branch.
#[derive(Debug, Clone, Default)]
pub struct Stamp {
    pub head_commit: Option<String>,
    pub dirty_fingerprint: String,
    pub indexed_at: String,
    pub tool_version: String,
    pub schema_version: String,
    pub org_id: Option<String>,
    pub files: i64,
    pub symbols: i64,
    pub edges: i64,
}

impl Stamp {
    pub fn load(conn: &Connection) -> Result<Stamp> {
        let g = |k: &str| get_meta(conn, k).map(|v| v.unwrap_or_default());
        let head = g("head_commit")?;
        let org = g("org_id")?;
        Ok(Stamp {
            head_commit: if head.is_empty() { None } else { Some(head) },
            dirty_fingerprint: g("dirty_fingerprint")?,
            indexed_at: g("indexed_at")?,
            tool_version: g("tool_version")?,
            schema_version: g("schema_version")?,
            org_id: if org.is_empty() { None } else { Some(org) },
            files: g("count_files")?.parse().unwrap_or(0),
            symbols: g("count_symbols")?.parse().unwrap_or(0),
            edges: g("count_edges")?.parse().unwrap_or(0),
        })
    }

    /// Written by this very version?
    pub fn is_current(&self) -> bool {
        self.schema_version == SCHEMA_VERSION && self.tool_version == TOOL_VERSION
    }

    pub fn to_json(&self, fresh: bool) -> Value {
        json!({
            "commit": self.head_commit,
            "indexed_at": self.indexed_at,
            "fresh": fresh,
            "files": self.files,
            "symbols": self.symbols,
            "edges": self.edges,
        })
    }
}

/// RFC 3339 UTC timestamp without external crates.
pub fn now_rfc3339() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    // Civil from days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mo <= 2 { y + 1 } else { y };
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}

pub fn sha1_hex(bytes: &[u8]) -> String {
    use sha1::{Digest, Sha1};
    hex(&Sha1::digest(bytes))
}

pub fn hex(bytes: &[u8]) -> String {
    const D: &[u8; 16] = b"0123456789abcdef";
    bytes.iter().flat_map(|b| [D[(b >> 4) as usize] as char, D[(b & 15) as usize] as char]).collect()
}

/// Stable 63-bit id from text (symbol ids survive re-extraction of an unchanged symbol).
pub fn stable_id(parts: &[&str]) -> i64 {
    use sha1::{Digest, Sha1};
    let mut h = Sha1::new();
    for p in parts {
        h.update(p.as_bytes());
        h.update([0u8]);
    }
    let out = h.finalize();
    let mut b = [0u8; 8];
    b.copy_from_slice(&out[..8]);
    (u64::from_le_bytes(b) >> 1) as i64
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rfc3339_shape() {
        let s = now_rfc3339();
        assert_eq!(s.len(), 20);
        assert!(s.ends_with('Z'));
    }
    #[test]
    fn sha1_known() {
        assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
    }
}
