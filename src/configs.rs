//! Files that are not indexed but say what an import means: tsconfig, package.json and
//! Cargo.toml. An edit to one of them alone must also make the graph stale, so their stat
//! and content id are kept in the store, one per line.

use crate::index::{content_sha, mtime_ns};
use crate::safe_fs::Root;
use crate::store::{get_meta, set_meta};
use anyhow::Result;
use rayon::prelude::*;
use rusqlite::Connection;
use std::collections::BTreeMap;

fn is_config(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    let ts = (name.starts_with("tsconfig") || name.starts_with("jsconfig")) && name.ends_with(".json");
    (ts || matches!(name, "package.json" | "Cargo.toml")) && !path.contains("node_modules/")
}

#[derive(Clone, PartialEq)]
struct Seen {
    mtime: i64,
    size: i64,
    sha: String,
}

fn stored(conn: &Connection) -> Result<BTreeMap<String, Seen>> {
    let text = get_meta(conn, "configs")?.unwrap_or_default();
    let line = |l: &str| {
        let mut w = l.splitn(4, ' ');
        let (mtime, size, sha) = (w.next()?.parse().ok()?, w.next()?.parse().ok()?, w.next()?.to_string());
        Some((w.next()?.to_string(), Seen { mtime, size, sha }))
    };
    Ok(text.lines().filter_map(line).collect())
}

/// The file as it is now; its content is only read if its stat is another.
fn look(root: &Root, path: &str, was: Option<&Seen>) -> Option<Seen> {
    if let Some(w) = was.filter(|w| root.quick_same(path, w.mtime, w.size)) {
        return Some(w.clone());
    }
    let m = root.stat(path).ok()?;
    let (mtime, size) = (mtime_ns(&m), m.len() as i64);
    match was.filter(|w| (w.mtime, w.size) == (mtime, size)) {
        Some(w) => Some(w.clone()),
        None => Some(Seen { mtime, size, sha: content_sha(root, path, &m) }),
    }
}

fn now(root: &Root, was: &BTreeMap<String, Seen>, listing: Option<&[String]>) -> BTreeMap<String, Seen> {
    let paths: Vec<&String> = match listing {
        Some(l) => l.iter().filter(|p| is_config(p)).collect(),
        None => was.keys().collect(),
    };
    paths.into_par_iter().filter_map(|p| Some((p.clone(), look(root, p, was.get(p))?))).collect()
}

/// Paths of those whose content is another in `a` and `b`.
fn differ(a: &BTreeMap<String, Seen>, b: &BTreeMap<String, Seen>) -> Vec<String> {
    let sha = |m: &BTreeMap<String, Seen>, p: &String| m.get(p).map(|s| s.sha.clone());
    let mut all: Vec<String> = a.keys().chain(b.keys()).filter(|p| sha(a, p) != sha(b, p)).cloned().collect();
    all.sort_unstable();
    all.dedup();
    all
}

/// The configs that changed, appeared or went. `listing`: the files there are, if known.
pub fn changed(root: &Root, conn: &Connection, listing: Option<&[String]>) -> Result<Vec<String>> {
    let was = stored(conn)?;
    Ok(differ(&was, &now(root, &was, listing)))
}

/// Remember them as they are now. Did any change?
pub fn refresh(root: &Root, conn: &Connection, listing: Option<&[String]>) -> Result<bool> {
    let was = stored(conn)?;
    let now = now(root, &was, listing);
    if was == now {
        return Ok(false);
    }
    // (A path with a line break cannot be written down: it is not watched.)
    let lines = now.iter().filter(|(p, _)| !p.contains('\n')).map(|(p, s)| format!("{} {} {} {p}\n", s.mtime, s.size, s.sha));
    set_meta(conn, "configs", &lines.collect::<String>())?;
    Ok(!differ(&was, &now).is_empty())
}
