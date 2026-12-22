//! Files that are not indexed but say what an import means: tsconfig (and whatever it
//! extends, of any name, ignored by git or not), package.json and Cargo.toml. An edit to one
//! of them alone must also make the graph stale, so their stat and content id are kept in
//! the store, one per line.

use crate::index::{content_sha, mtime_ns};
use crate::safe_fs::Root;
use crate::store::{get_meta, set_meta};
use anyhow::Result;
use rayon::prelude::*;
use rusqlite::Connection;
use std::collections::{BTreeMap, BTreeSet};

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

/// The tsconfigs the resolver asked for, found or not (one that appears counts as well).
pub fn set_read(conn: &Connection, mut paths: Vec<String>) -> Result<()> {
    paths.sort_unstable();
    set_meta(conn, "configs_read", &paths.join("\n"))
}

fn read(conn: &Connection) -> Result<Vec<String>> {
    Ok(get_meta(conn, "configs_read")?.unwrap_or_default().lines().map(String::from).collect())
}

fn now(root: &Root, conn: &Connection, was: &BTreeMap<String, Seen>, listing: Option<&[String]>) -> Result<BTreeMap<String, Seen>> {
    let mut paths: BTreeSet<String> = read(conn)?.into_iter().collect();
    match listing {
        Some(l) => paths.extend(l.iter().filter(|p| is_config(p)).cloned()),
        None => paths.extend(was.keys().cloned()),
    }
    Ok(paths.into_par_iter().filter_map(|p| look(root, &p, was.get(&p)).map(|s| (p, s))).collect())
}

fn store(conn: &Connection, all: &BTreeMap<String, Seen>) -> Result<()> {
    // (A path with a line break cannot be written down: it is not watched.)
    let lines = all.iter().filter(|(p, _)| !p.contains('\n')).map(|(p, s)| format!("{} {} {} {p}\n", s.mtime, s.size, s.sha));
    set_meta(conn, "configs", &lines.collect::<String>())
}

/// After resolving: remember those it read for the first time. One written since `t0` may
/// have been read before that: it is kept as changed, to be looked at again.
pub fn follow(root: &Root, conn: &Connection, t0: i64) -> Result<()> {
    let mut all = stored(conn)?;
    let before = all.len();
    for p in read(conn)? {
        if let (false, Some(mut s)) = (all.contains_key(&p), look(root, &p, None)) {
            if !crate::index::is_settled(s.mtime, t0) {
                s = Seen { mtime: 0, size: 0, sha: "-".into() };
            }
            all.insert(p, s);
        }
    }
    if all.len() > before { store(conn, &all) } else { Ok(()) }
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
    Ok(differ(&was, &now(root, conn, &was, listing)?))
}

/// Remember them as they are now. Did any change?
pub fn refresh(root: &Root, conn: &Connection, listing: Option<&[String]>) -> Result<bool> {
    let was = stored(conn)?;
    let now = now(root, conn, &was, listing)?;
    if was == now {
        return Ok(false);
    }
    store(conn, &now)?;
    Ok(!differ(&was, &now).is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_written_while_it_was_read_is_looked_at_again() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("base.json"), "{}").unwrap();
        let root = Root::new(dir.path());
        for (t0, again) in [(i64::MAX, 0), (0, 1)] {
            let conn = Connection::open_in_memory().unwrap();
            crate::store::reset(&conn, None).unwrap();
            set_read(&conn, vec!["base.json".into(), "missing.json".into()]).unwrap();
            follow(&root, &conn, t0).unwrap();
            assert_eq!(changed(&root, &conn, None).unwrap().len(), again);
        }
    }
}
