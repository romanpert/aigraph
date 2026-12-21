//! `aigraph routes`: serve routes (prefixes joined) with the calls that reach them, and
//! calls that reach no known route.

use super::get_sym;
use crate::error::Res;
use crate::paths::{normalize_path, ServeIndex};
use crate::resolve::method_ok;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub struct Args<'a> {
    pub path: Option<&'a str>,
    pub method: Option<&'a str>,
}

struct R {
    side: String,
    method: String,
    path: String,
    symbol: Option<i64>,
    /// Some mount paths of this route are missing.
    truncated: bool,
    /// `path` is a full path (not just what the decorator says).
    complete: bool,
}

#[derive(Default)]
struct Group {
    serve: Vec<i64>,
    call: Vec<i64>,
    truncated: bool,
    complete: bool,
}

pub fn run(conn: &Connection, a: &Args) -> Res<Value> {
    let mut st = conn.prepare_cached(
        "SELECT r.side, r.method, COALESCE(rp.path_norm, r.path_norm), r.symbol_id, r.truncated, rp.path_norm IS NOT NULL FROM routes r
         LEFT JOIN route_paths rp ON rp.route_id = r.id",
    )?;
    let rows: Vec<R> = st
        .query_map([], |r| Ok(R { side: r.get(0)?, method: r.get(1)?, path: r.get(2)?, symbol: r.get(3)?, truncated: r.get(4)?, complete: r.get(5)? }))?
        .collect::<Result<_, _>>()?;
    let want_path = a.path.map(normalize_path);
    let want_method = a.method.map(|m| m.to_ascii_uppercase());
    let keep = |path: &str, method: &str| {
        want_path.as_deref().is_none_or(|p| path.contains(p.trim_end_matches('/')))
            && want_method.as_deref().is_none_or(|m| method == m || method == "ANY")
    };
    let (serve, calls): (Vec<&R>, Vec<&R>) = rows.iter().partition(|r| r.side == "serve");
    let mut groups: BTreeMap<(String, String), Group> = BTreeMap::new();
    for s in &serve {
        let g = groups.entry((s.path.clone(), s.method.clone())).or_default();
        if let Some(id) = s.symbol {
            if !g.serve.contains(&id) {
                g.serve.push(id);
            }
        }
        g.truncated |= s.truncated;
        g.complete |= s.complete;
    }
    let mut groups: Vec<((String, String), Group)> = groups.into_iter().collect();
    let mut joined: Vec<(usize, i64)> = Vec::new();
    let mut unmatched: BTreeMap<(String, String), Vec<i64>> = BTreeMap::new();
    let mut index = ServeIndex::default();
    for (i, ((path, _), _)) in groups.iter().enumerate().filter(|(_, (_, g))| g.complete) {
        index.add(i, path);
    }
    for c in &calls {
        let (hits, _) = index.find(&c.path, &|i| method_ok(&groups[i].0 .1, &c.method));
        joined.extend(hits.iter().filter_map(|h| Some((h.0, c.symbol?))));
        let hit = !hits.is_empty();
        if !hit && keep(&c.path, &c.method) {
            let e = unmatched.entry((c.path.clone(), c.method.clone())).or_default();
            if let Some(id) = c.symbol {
                if !e.contains(&id) {
                    e.push(id);
                }
            }
        }
    }
    drop(index);
    joined.sort_unstable();
    joined.dedup();
    for (i, id) in joined {
        groups[i].1.call.push(id);
    }
    let syms = |ids: &[i64]| -> Res<Vec<Value>> {
        let mut v = Vec::new();
        for id in ids {
            if let Some(s) = get_sym(conn, *id)? {
                v.push(s.to_json());
            }
        }
        Ok(v)
    };
    let mut out = Vec::new();
    for ((path, method), g) in groups.iter().filter(|((p, m), _)| keep(p, m)) {
        let mut v = json!({"method": method, "path": path, "serve": syms(&g.serve)?, "call": syms(&g.call)?});
        if g.truncated {
            v["truncated"] = json!(true);
        }
        out.push(v);
    }
    for ((path, method), cl) in &unmatched {
        out.push(json!({"method": method, "path": path, "serve": [], "call": syms(cl)?}));
    }
    Ok(json!({ "routes": out }))
}
