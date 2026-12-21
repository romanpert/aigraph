//! Read commands. Each takes a fresh store (see `fresh::ready`) and returns the JSON the
//! contract names; `cli` adds the `index` stamp and prints.

pub mod context;
pub mod detect_changes;
pub mod filtered;
pub mod impact;
pub mod routes;
pub mod search;
pub mod status;

use crate::error::{Fail, Res};
use rusqlite::{Connection, OptionalExtension, Row};
use serde_json::{json, Value};

#[derive(Debug, Clone)]
pub struct Sym {
    pub id: i64,
    pub kind: String,
    pub name: String,
    pub qualname: String,
    pub file: String,
    pub file_id: i64,
    pub start_line: i64,
    pub end_line: i64,
    pub signature: String,
    pub is_test: bool,
    pub parent_id: Option<i64>,
}

/// Is symbol `s` of file `f` a test? The whole file is one, or (Rust) it is inside `mod tests`.
macro_rules! is_test_sql {
    () => {
        "(f.is_test OR (f.lang = 'rust' AND (instr('.' || s.qualname || '.', '.tests.') > 0
          OR instr('.' || s.qualname || '.', '.test.') > 0)))"
    };
}
pub(crate) use is_test_sql;

pub const SYM_SELECT: &str = concat!(
    "SELECT s.id, s.kind, s.name, s.qualname, f.path, s.file_id, s.start_line, s.end_line, s.signature, ",
    is_test_sql!(),
    ", s.parent_id FROM symbols s JOIN files f ON f.id = s.file_id"
);

pub fn sym_from_row(r: &Row) -> rusqlite::Result<Sym> {
    Ok(Sym {
        id: r.get(0)?,
        kind: r.get(1)?,
        name: r.get(2)?,
        qualname: r.get(3)?,
        file: r.get(4)?,
        file_id: r.get(5)?,
        start_line: r.get(6)?,
        end_line: r.get(7)?,
        signature: r.get(8)?,
        is_test: r.get::<_, i64>(9)? != 0,
        parent_id: r.get(10)?,
    })
}

impl Sym {
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "kind": self.kind,
            "name": self.name,
            "qualname": self.qualname,
            "file": self.file,
            "start_line": self.start_line,
            "end_line": self.end_line,
            "signature": self.signature,
        })
    }
}

pub fn get_sym(conn: &Connection, id: i64) -> Res<Option<Sym>> {
    let mut st = conn.prepare_cached(&format!("{SYM_SELECT} WHERE s.id = ?1"))?;
    Ok(st.query_row([id], sym_from_row).optional()?)
}

pub fn ref_json(s: &Sym, line: i64, kind: &str, conf: &str) -> Value {
    json!({ "symbol": s.to_json(), "line": line, "kind": kind, "confidence": conf })
}

/// Name lookup: bare name, qualname (`Foo.bar`), `file:qualname`, or `--file`.
pub fn find_symbol(conn: &Connection, name: &str, file: Option<&str>) -> Res<Sym> {
    let (file, q) = match name.split_once(':') {
        Some((f, q)) if file.is_none() && (f.contains('/') || f.contains('.')) && !q.is_empty() => (Some(f), q),
        _ => (file, name),
    };
    if q.trim().is_empty() {
        return Err(Fail::usage("empty symbol name"));
    }
    let file = file.map(|f| f.replace('\\', "/"));
    let mut sql = format!("{SYM_SELECT} WHERE (s.name = ?1 OR s.qualname = ?1)");
    if file.is_some() {
        sql.push_str(" AND (f.path = ?2 OR f.path LIKE '%/' || ?2)");
    }
    sql.push_str(" ORDER BY f.path, s.start_line LIMIT 200");
    let mut st = conn.prepare_cached(&sql)?;
    let rows: Vec<Sym> = match &file {
        Some(f) => st.query_map(rusqlite::params![q, f], sym_from_row)?.collect::<Result<_, _>>()?,
        None => st.query_map([q], sym_from_row)?.collect::<Result<_, _>>()?,
    };
    let non_module: Vec<&Sym> = rows.iter().filter(|s| s.kind != "module").collect();
    let pool: Vec<&Sym> = if non_module.is_empty() { rows.iter().collect() } else { non_module };
    match pool.len() {
        0 => {
            let sugg = search::suggest(conn, q, 5).unwrap_or_default();
            Err(Fail::not_found(format!("no symbol named {q:?}{}", file.map(|f| format!(" in {f}")).unwrap_or_default()))
                .with("name", json!(q))
                .with("suggestions", json!(sugg)))
        }
        1 => Ok(pool[0].clone()),
        n => Err(Fail::new("ambiguous", 2, format!("{n} symbols match {q:?}; pass --file or file:qualname"))
            .with("candidates", Value::Array(pool.iter().take(20).map(|s| s.to_json()).collect()))
            .with("total", json!(n))),
    }
}

/// Serve routes handled by a symbol, as `{method, path, file, line}`.
pub fn routes_of(conn: &Connection, sym_id: i64, side: &str) -> Res<Vec<Value>> {
    let mut st = conn.prepare_cached(
        "SELECT r.method, COALESCE(rp.path_norm, r.path_norm), f.path, r.line, r.path_raw, r.truncated FROM routes r
         JOIN files f ON f.id = r.file_id LEFT JOIN route_paths rp ON rp.route_id = r.id
         WHERE r.symbol_id = ?1 AND r.side = ?2",
    )?;
    let rows = st.query_map(rusqlite::params![sym_id, side], |r| {
        let mut v = json!({
            "method": r.get::<_, String>(0)?,
            "path": r.get::<_, String>(1)?,
            "file": r.get::<_, String>(2)?,
            "line": r.get::<_, i64>(3)?,
            "path_raw": r.get::<_, String>(4)?,
            "side": side,
        });
        if r.get::<_, i64>(5)? != 0 {
            v["truncated"] = json!(true); // some mount paths are missing
        }
        Ok(v)
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}
