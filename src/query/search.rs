//! `aigraph query`: FTS5 BM25 over name tokens (snake/camel split), qualname, path,
//! signature and doc.

use super::{sym_from_row, SYM_SELECT};
use crate::error::{Fail, Res};
use crate::index::split_ident;
use rusqlite::Connection;
use serde_json::{json, Value};

pub struct Args<'a> {
    pub text: &'a str,
    pub limit: usize,
    pub kind: Option<&'a str>,
    pub path_prefix: Option<&'a str>,
}

/// The FTS5 MATCH expression for free text: every word split like identifiers, prefix
/// matched, OR-ed (BM25 ranks documents that hold more of them first).
pub fn match_expr(text: &str) -> Option<String> {
    let mut toks: Vec<String> = Vec::new();
    for w in text.split_whitespace() {
        for t in split_ident(w) {
            if !toks.contains(&t) {
                toks.push(t);
            }
        }
        let whole: String = w.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase();
        if !whole.is_empty() && !toks.contains(&whole) {
            toks.push(whole);
        }
    }
    if toks.is_empty() {
        return None;
    }
    Some(toks.iter().map(|t| format!("\"{t}\"*")).collect::<Vec<_>>().join(" OR "))
}

pub fn run(conn: &Connection, a: &Args) -> Res<Value> {
    let Some(expr) = match_expr(a.text) else {
        return Err(Fail::usage("query text has no searchable words"));
    };
    let base = SYM_SELECT.replacen(" FROM symbols s", ", m.score FROM symbols s", 1);
    let mut sql = format!(
        "{base} JOIN (SELECT rowid AS rid, bm25(symbols_fts, 10.0, 5.0, 2.0, 1.0, 0.5) AS score
         FROM symbols_fts WHERE symbols_fts MATCH ?1) m ON m.rid = s.id WHERE 1=1"
    );
    let mut params: Vec<String> = vec![expr];
    if let Some(k) = a.kind {
        params.push(k.to_string());
        sql.push_str(&format!(" AND s.kind = ?{}", params.len()));
    }
    if let Some(p) = a.path_prefix {
        params.push(format!("{}%", p.replace('\\', "/")));
        sql.push_str(&format!(" AND f.path LIKE ?{}", params.len()));
    }
    let fetch = a.limit.max(1) * 3;
    sql.push_str(&format!(" ORDER BY m.score LIMIT {fetch}"));
    let mut st = conn.prepare_cached(&sql)?;
    let mut rows: Vec<(super::Sym, f64)> = st
        .query_map(rusqlite::params_from_iter(params.iter()), |r| {
            // score follows the 11 symbol columns.
            Ok((sym_from_row(r)?, r.get::<_, f64>(11)?))
        })?
        .collect::<Result<_, _>>()?;
    // Exact name hits first, then BM25 (bm25() is lower-is-better; reported negated).
    let q = a.text.trim().to_lowercase();
    rows.sort_by(|x, y| {
        let ex = (x.0.name.to_lowercase() == q) as i32;
        let ey = (y.0.name.to_lowercase() == q) as i32;
        ey.cmp(&ex).then(x.1.partial_cmp(&y.1).unwrap_or(std::cmp::Ordering::Equal))
    });
    rows.truncate(a.limit.max(1));
    let results: Vec<Value> = rows
        .into_iter()
        .map(|(s, score)| {
            let mut v = s.to_json();
            v["score"] = json!((-score * 1000.0).round() / 1000.0);
            v
        })
        .collect();
    Ok(json!({ "results": results }))
}

/// Names close to `q` for a not_found error.
pub fn suggest(conn: &Connection, q: &str, n: usize) -> Res<Vec<Value>> {
    let v = run(conn, &Args { text: q, limit: n, kind: None, path_prefix: None })?;
    Ok(v["results"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|r| json!({"qualname": r["qualname"], "file": r["file"]}))
        .collect())
}
