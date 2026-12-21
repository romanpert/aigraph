//! `aigraph status`: the stamp, counts, staleness (measured, not updated), parse errors.

use crate::error::Res;
use crate::fresh::Drift;
use crate::store::{Stamp, Store};
use rusqlite::Connection;
use serde_json::{json, Map, Value};

fn group(conn: &Connection, sql: &str) -> Res<Value> {
    let mut st = conn.prepare(sql)?;
    let mut m = Map::new();
    for row in st.query_map([], |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, i64>(1)?)))? {
        let (k, v) = row?;
        m.insert(k.unwrap_or_else(|| "null".into()), json!(v));
    }
    Ok(Value::Object(m))
}

pub fn run(store: &Store, stamp: &Stamp, d: &Drift) -> Res<Value> {
    let conn = &store.conn;
    let mut st = conn.prepare(
        "SELECT path, parse_errors, first_error FROM files WHERE parse_errors > 0 ORDER BY parse_errors DESC, path LIMIT 10",
    )?;
    let errors: Vec<Value> = st
        .query_map([], |r| {
            Ok(json!({"path": r.get::<_, String>(0)?, "errors": r.get::<_, i64>(1)?, "first": r.get::<_, Option<String>>(2)?}))
        })?
        .collect::<Result<_, _>>()?;
    let total_errors: i64 = conn.query_row("SELECT COALESCE(SUM(parse_errors),0) FROM files", [], |r| r.get(0))?;
    let mut st = conn.prepare("SELECT path FROM files WHERE panicked != 0 ORDER BY path")?;
    let panicked: Vec<String> = st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
    Ok(json!({
        "db": store.path.to_string_lossy(),
        "read_only": store.read_only,
        "stamp": {
            "head_commit": stamp.head_commit,
            "dirty_fingerprint": stamp.dirty_fingerprint,
            "indexed_at": stamp.indexed_at,
            "tool_version": stamp.tool_version,
            "schema_version": stamp.schema_version,
            "org_id": stamp.org_id,
        },
        "staleness": {
            "fresh": d.is_fresh(),
            "head": d.head,
            "head_changed": d.head_changed,
            "changed_files": d.changed.len(),
            "changed_sample": d.changed.iter().take(20).collect::<Vec<_>>(),
            "fix": if d.is_fresh() { Value::Null } else { json!("aigraph update") },
        },
        "files_by_lang": group(conn, "SELECT lang, COUNT(*) FROM files GROUP BY lang")?,
        "symbols_by_kind": group(conn, "SELECT kind, COUNT(*) FROM symbols GROUP BY kind")?,
        "edges_by_kind": group(conn, "SELECT kind, COUNT(*) FROM edges GROUP BY kind")?,
        "edges_by_confidence": group(conn, "SELECT confidence, COUNT(*) FROM edges GROUP BY confidence")?,
        "unmapped": group(conn, "SELECT reason, COUNT(*) FROM unmapped GROUP BY reason")?,
        "refs": conn.query_row("SELECT COUNT(*) FROM refs", [], |r| r.get::<_, i64>(0))?,
        "refs_unresolved": conn.query_row(
            "SELECT COUNT(*) FROM refs r WHERE NOT EXISTS (SELECT 1 FROM edges e WHERE e.ref_id = r.id)", [], |r| r.get::<_, i64>(0))?,
        "routes_truncated": conn.query_row("SELECT COUNT(*) FROM routes WHERE truncated != 0", [], |r| r.get::<_, i64>(0))?,
        "http_truncated": store.meta("http_truncated")?.and_then(|v| v.parse::<i64>().ok()).unwrap_or(0),
        "lookups_truncated": store.meta("lookups_truncated")?.and_then(|v| v.parse::<i64>().ok()).unwrap_or(0),
        "extract_panics": {"total": panicked.len(), "files": panicked.iter().take(20).collect::<Vec<_>>()},
        "parse_errors": {"total": total_errors, "top": errors},
    }))
}
