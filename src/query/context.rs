//! `aigraph context`: one symbol with its callers, callees, imports, importers, routes,
//! tests and (with `--content`) its source lines.

use super::{get_sym, ref_json, routes_of, Sym};
use crate::error::Res;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::Path;

const LIMIT: usize = 200;

fn edges(conn: &Connection, sql: &str, id: i64) -> Res<(Vec<Value>, usize)> {
    let mut st = conn.prepare_cached(sql)?;
    let rows: Vec<(i64, i64, String, String)> =
        st.query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<Result<_, _>>()?;
    let total = rows.len();
    let mut out = Vec::new();
    for (other, line, kind, conf) in rows.into_iter().take(LIMIT) {
        if let Some(s) = get_sym(conn, other)? {
            out.push(ref_json(&s, line, &kind, &conf));
        }
    }
    Ok((out, total))
}

pub fn source_lines(root: &Path, s: &Sym) -> Option<String> {
    let text = crate::safe_fs::Root::new(root).read(&s.file).ok()?;
    let text = String::from_utf8_lossy(&text);
    let a = (s.start_line.max(1) - 1) as usize;
    let b = s.end_line.max(s.start_line) as usize;
    Some(text.lines().skip(a).take(b - a).collect::<Vec<_>>().join("\n"))
}

pub fn run(conn: &Connection, root: &Path, s: &Sym, content: bool) -> Res<Value> {
    let (callers, n_callers) = edges(
        conn,
        "SELECT src_id, line, kind, confidence FROM edges WHERE dst_id = ?1 AND kind != 'imports' ORDER BY file_id, line",
        s.id,
    )?;
    let (callees, n_callees) = edges(
        conn,
        "SELECT dst_id, line, kind, confidence FROM edges WHERE src_id = ?1 AND kind != 'imports' ORDER BY line",
        s.id,
    )?;
    let imports: Vec<Value> = {
        let mut st = conn.prepare_cached(
            "SELECT i.local, i.module, i.imported, i.line, tf.path, i.target_symbol_id FROM imports i
             LEFT JOIN files tf ON tf.id = i.target_file_id WHERE i.file_id = ?1 ORDER BY i.line",
        )?;
        let rows = st.query_map([s.file_id], |r| {
            Ok(json!({
                "local": r.get::<_, String>(0)?,
                "module": r.get::<_, String>(1)?,
                "imported": r.get::<_, Option<String>>(2)?,
                "line": r.get::<_, i64>(3)?,
                "target_file": r.get::<_, Option<String>>(4)?,
                "target_symbol_id": r.get::<_, Option<i64>>(5)?,
            }))
        })?;
        rows.take(LIMIT).collect::<Result<_, _>>()?
    };
    let imported_by: Vec<String> = {
        // `from pkg import mod` targets the file of `pkg`: only the edge names `mod` itself.
        // A module is also imported by whoever imports a name from its file.
        let file = if s.kind == "module" { s.file_id } else { -1 };
        let mut st = conn.prepare_cached(
            "SELECT f.path FROM edges e JOIN files f ON f.id = e.file_id WHERE e.dst_id = ?1 AND e.kind = 'imports'
             UNION SELECT f.path FROM imports i JOIN files f ON f.id = i.file_id WHERE i.target_file_id = ?2 ORDER BY 1",
        )?;
        let rows = st.query_map([s.id, file], |r| r.get::<_, String>(0))?;
        rows.collect::<Result<_, _>>()?
    };
    let mut routes = routes_of(conn, s.id, "serve")?;
    routes.extend(routes_of(conn, s.id, "call")?);
    let tests: Vec<Value> = {
        let mut st = conn.prepare_cached(
            concat!(
                "SELECT DISTINCT e.src_id FROM edges e JOIN symbols s ON s.id = e.src_id JOIN files f ON f.id = s.file_id
                 WHERE e.dst_id = ?1 AND e.kind != 'imports' AND ",
                super::is_test_sql!()
            ),
        )?;
        let ids: Vec<i64> = st.query_map([s.id], |r| r.get(0))?.collect::<Result<_, _>>()?;
        let mut v = Vec::new();
        for id in ids {
            if let Some(t) = get_sym(conn, id)? {
                v.push(t.to_json());
            }
        }
        v
    };
    let mut out = json!({
        "symbol": s.to_json(),
        "callers": callers,
        "callees": callees,
        "callers_total": n_callers,
        "callees_total": n_callees,
        "imports": imports,
        "imported_by": imported_by,
        "routes": routes,
        "tests": tests,
    });
    if content {
        out["code"] = json!(source_lines(root, s));
    }
    Ok(out)
}
