//! `aigraph impact`: BFS over edges, risk by distinct upstream symbols (contract).

use super::{ref_json, routes_of, sym_from_row, Sym, SYM_SELECT};
use crate::error::Res;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::HashSet;

/// Contract risk: LOW < 5, MEDIUM < 20, HIGH < 60, CRITICAL >= 60 callers; one level up when
/// a route or more than 10 files are reached.
pub fn level(upstream: usize, route: bool, files: usize) -> &'static str {
    const LEVELS: [&str; 4] = ["LOW", "MEDIUM", "HIGH", "CRITICAL"];
    let mut lvl = if upstream < 5 {
        0
    } else if upstream < 20 {
        1
    } else if upstream < 60 {
        2
    } else {
        3
    };
    if (route || files > 10) && lvl < 3 {
        lvl += 1;
    }
    LEVELS[lvl]
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    Up,
    Down,
}

pub struct Bfs {
    pub by_depth: Vec<Vec<(Sym, i64, String, String)>>,
    /// Distinct non-test symbols that count for risk (target excluded).
    pub counted: usize,
    pub files: usize,
    /// Files with production symbols reached, and with tests reached: in Rust a file may be both.
    pub production_files: usize,
    pub test_files: usize,
    pub tests: Vec<Sym>,
    pub route_reached: bool,
    pub routes: Vec<Value>,
    pub truncated: bool,
    pub direct: usize,
}

impl Bfs {
    /// A caller is a production symbol, or a whole test file: that is what breaks together,
    /// and writing one more test for a function must not make it look more dangerous.
    pub fn risk(&self) -> &'static str {
        level(self.counted + self.test_files, self.route_reached, self.production_files)
    }
}

/// Breadth-first walk from `target`. Module symbols are recorded (their file counts)
/// but never expanded: "whoever imports the importer" is file coupling, not impact.
/// A module reached only through an `imports` edge does not count as a symbol.
/// `stop_at` ends the walk early once that many callers are counted (risk saturates).
pub fn bfs(conn: &Connection, target: &Sym, dir: Dir, depth: u32, cap: usize, stop_at: Option<usize>) -> Res<Bfs> {
    let (from, to) = match dir {
        Dir::Up => ("dst_id", "src_id"),
        Dir::Down => ("src_id", "dst_id"),
    };
    // The symbol comes with the edge: a hub has thousands, one lookup each is what costs.
    let columns = "e.line, e.kind, e.confidence, EXISTS(SELECT 1 FROM routes r WHERE r.symbol_id = s.id AND r.side = 'serve')";
    let sql = SYM_SELECT.replacen(" FROM symbols s ", &format!(", {columns} FROM edges e CROSS JOIN symbols s ON s.id = e.{to} "), 1);
    let mut st = conn.prepare_cached(&format!("{sql} WHERE e.{from} = ?1 ORDER BY e.rowid"))?;
    let mut serve = conn.prepare_cached("SELECT 1 FROM routes WHERE symbol_id = ?1 AND side = 'serve' LIMIT 1")?;
    let mut out = Bfs {
        by_depth: Vec::new(),
        counted: 0,
        files: 0,
        production_files: 0,
        test_files: 0,
        tests: Vec::new(),
        route_reached: false,
        routes: Vec::new(),
        truncated: false,
        direct: 0,
    };
    let mut seen: HashSet<i64> = HashSet::from([target.id]);
    let mut files: HashSet<i64> = HashSet::new();
    let (mut production_files, mut test_files) = (HashSet::new(), HashSet::new());
    let mut counted: HashSet<i64> = HashSet::new();
    let mut frontier: Vec<Sym> = vec![target.clone()];
    if serve.exists([target.id])? {
        out.route_reached = true;
        out.routes.extend(routes_of(conn, target.id, "serve")?);
    }
    'outer: for _d in 0..depth {
        let mut next: Vec<Sym> = Vec::new();
        let mut level: Vec<(Sym, i64, String, String)> = Vec::new();
        for node in &frontier {
            if node.kind == "module" && node.id != target.id {
                continue;
            }
            let mut rows = st.query([node.id])?;
            while let Some(r) = rows.next()? {
                if !seen.insert(r.get(0)?) {
                    continue;
                }
                if seen.len() > cap {
                    out.truncated = true;
                    break 'outer;
                }
                let s = sym_from_row(r)?;
                let (line, kind, conf, serves): (i64, String, String, bool) = (r.get(11)?, r.get(12)?, r.get(13)?, r.get(14)?);
                files.insert(s.file_id);
                if s.is_test { &mut test_files } else { &mut production_files }.insert(s.file_id);
                let only_imports = s.kind == "module" && kind == "imports";
                let counts = !s.is_test && !only_imports;
                if s.is_test && !only_imports {
                    out.tests.push(s.clone());
                }
                if counts && counted.insert(s.id) && out.by_depth.is_empty() {
                    out.direct += 1;
                }
                if dir == Dir::Up && serves {
                    out.route_reached = true;
                    out.routes.extend(routes_of(conn, s.id, "serve")?);
                }
                level.push((s.clone(), line, kind, conf));
                next.push(s);
                if stop_at.is_some_and(|n| counted.len() + test_files.len() >= n) {
                    out.by_depth.push(level);
                    break 'outer;
                }
            }
        }
        if level.is_empty() {
            break;
        }
        out.by_depth.push(level);
        frontier = next;
    }
    out.counted = counted.len();
    out.files = files.len();
    out.production_files = production_files.len();
    out.test_files = test_files.len();
    Ok(out)
}

pub struct Args {
    pub dir: Dir,
    pub depth: u32,
}

pub const CAP: usize = 5000;

pub fn run(conn: &Connection, target: &Sym, a: &Args) -> Res<Value> {
    let walk = bfs(conn, target, a.dir, a.depth, CAP, None)?;
    // Risk is always by upstream symbols, whatever direction was asked for.
    let up = if a.dir == Dir::Up { None } else { Some(bfs(conn, target, Dir::Up, a.depth, CAP, None)?) };
    let r = up.as_ref().unwrap_or(&walk);
    let by_depth: Vec<Value> = walk
        .by_depth
        .iter()
        .map(|lvl| Value::Array(lvl.iter().map(|(s, line, k, c)| ref_json(s, *line, k, c)).collect()))
        .collect();
    Ok(json!({
        "target": target.to_json(),
        "direction": if a.dir == Dir::Up { "upstream" } else { "downstream" },
        "depth": a.depth,
        "risk": r.risk(),
        "upstream_symbols": r.counted,
        "test_files": r.test_files,
        "by_depth": by_depth,
        "files": walk.files,
        "tests": walk.tests.iter().map(|s| s.to_json()).collect::<Vec<_>>(),
        "routes": r.routes,
        "truncated": walk.truncated || r.truncated,
    }))
}
