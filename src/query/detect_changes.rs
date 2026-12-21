//! `aigraph detect-changes`: changed line hunks -> the symbols they touch (innermost per
//! line), symbols deleted since the base (by extracting the base version), and changed
//! files that are not indexed, each with its reason.
//!
//! No `git diff`: it runs programs the repo names (clean filters, textconv). Trees and the
//! index are listed as object ids, compared with the ids stored at indexing time, and only
//! files that differ are read and diffed here.

use super::impact::{bfs, Dir};
use super::filtered::{self, Verdict};
use super::{sym_from_row, Sym, SYM_SELECT};
use crate::guard;
use crate::error::{Fail, Res};
use crate::git::{blob_id_stream, blob_ids, diff_lines, Entry, Hunk, Repo};
use crate::index::{content_reason, kind_str, mtime_ns, Extractors, MAX_FILE_BYTES};
use crate::model::{FileFacts, Lang};
use crate::safe_fs::Root;
use crate::store::Store;
use rayon::prelude::*;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};

pub struct Args<'a> {
    pub base: &'a str,
    pub staged: bool,
    pub extractors: Extractors,
}

/// A span of lines a hunk touches on one side: `(start, end)` inclusive. A pure insertion
/// or deletion (`len == 0`) sits between line `start` and `start + 1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Span {
    Lines(u32, u32),
    Between(u32),
}

pub fn new_side(h: &Hunk) -> Span {
    if h.new_len == 0 {
        Span::Between(h.new_start)
    } else {
        Span::Lines(h.new_start, h.new_start + h.new_len - 1)
    }
}

pub fn old_side(h: &Hunk) -> Span {
    if h.old_len == 0 {
        Span::Between(h.old_start)
    } else {
        Span::Lines(h.old_start, h.old_start + h.old_len - 1)
    }
}

/// Map spans onto symbols `(index, start, end, is_module)`: each touched line goes to the
/// innermost symbol holding it; a `Between(n)` goes to the innermost symbol holding both
/// `n` and `n + 1`. Returns `index -> (first, last)` touched line.
pub fn map_spans(syms: &[(usize, u32, u32, bool)], spans: &[Span]) -> BTreeMap<usize, (u32, u32)> {
    let innermost = |a: u32, b: u32| -> Option<usize> {
        syms.iter()
            .filter(|(_, s, e, _)| *s <= a && b <= *e)
            .min_by_key(|(_, s, e, m)| (*m, e - s))
            .map(|x| x.0)
    };
    let mut out: BTreeMap<usize, (u32, u32)> = BTreeMap::new();
    let mut put = |i: usize, a: u32, b: u32| {
        let e = out.entry(i).or_insert((a, b));
        e.0 = e.0.min(a);
        e.1 = e.1.max(b);
    };
    for sp in spans {
        match *sp {
            Span::Lines(a, b) => {
                // Walk symbol boundaries instead of every line: one lookup per distinct
                // innermost symbol run.
                let mut l = a;
                while l <= b {
                    let Some(i) = innermost(l, l) else {
                        l += 1;
                        continue;
                    };
                    let end = syms.iter().find(|x| x.0 == i).map(|x| x.2).unwrap_or(l);
                    // Children starting inside [l, end] break the run.
                    let next_child = syms
                        .iter()
                        .filter(|(j, s, _, _)| *j != i && *s > l && *s <= end.min(b))
                        .map(|x| x.1)
                        .min();
                    let stop = next_child.map(|c| c - 1).unwrap_or(end.min(b)).min(b);
                    put(i, l, stop);
                    l = stop + 1;
                }
            }
            Span::Between(n) => {
                if let Some(i) = innermost(n.max(1), n + 1) {
                    put(i, n.max(1), n.max(1));
                }
            }
        }
    }
    out
}

fn file_syms(conn: &Connection, file_id: i64) -> Res<Vec<Sym>> {
    let mut st = conn.prepare_cached(&format!("{SYM_SELECT} WHERE s.file_id = ?1 ORDER BY s.start_line"))?;
    let v: Vec<Sym> = st.query_map([file_id], sym_from_row)?.collect::<Result<_, _>>()?;
    Ok(v)
}

/// One changed path: base and new object ids (`None` = absent on that side).
struct Change {
    path: String,
    base: Option<String>,
    new: Option<New>,
    /// Git stores it through a filter, and only that filter knows whether it changed.
    filtered: bool,
}

/// The new side of a change.
enum New {
    /// Working tree: indexed (its file id).
    Indexed(i64),
    /// Working tree: not indexed, with its reason.
    Unmapped(String),
    /// Index entry (`--staged`).
    Blob(Entry),
}

/// Every file git knows on the new side of a working-tree comparison comes from the store,
/// which the gate has just made fresh: no listing, and no process unless a file that
/// differs may be stored through a filter.
fn worktree_changes(store: &Store, repo: &Repo, root: &Root, base: &HashMap<String, Entry>) -> Res<Vec<Change>> {
    let conn = &store.conn;
    let differs = |path: &str, ids: [&Option<String>; 3]| match base.get(path) {
        None => true,
        Some(e) => ids.iter().all(|id| id.as_ref() != Some(&e.sha)),
    };
    let proven = |id: Option<String>| id.filter(|_| store.proven);
    let base_sha = |p: &str| base.get(p).map(|e| e.sha.clone());
    let mut out = Vec::new();
    let mut listed: HashSet<String> = HashSet::new();
    {
        let mut st = conn.prepare_cached("SELECT path, id, git_sha, git_sha_lf, git_proven FROM files")?;
        let rows = st.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get(2)?, r.get(3)?, proven(r.get(4)?)))
        })?;
        for row in rows {
            let (path, id, git, lf, ok) = row?;
            if differs(&path, [&git, &lf, &ok]) {
                out.push(Change { base: base_sha(&path), new: Some(New::Indexed(id)), path: path.clone(), filtered: false });
            }
            listed.insert(path);
        }
    }
    struct Other {
        path: String,
        reason: String,
        size: Option<i64>,
        mtime: Option<i64>,
        git: Option<String>,
        lf: Option<String>,
        /// What git was found to store for these bytes, through a filter.
        proven: Option<String>,
    }
    let others: Vec<Other> = {
        let mut st = conn.prepare_cached("SELECT path, reason, size, mtime_ns, git_sha, git_sha_lf, git_proven FROM unmapped")?;
        let rows = st.query_map([], |r| {
            Ok(Other {
                path: r.get(0)?,
                reason: r.get(1)?,
                size: r.get(2)?,
                mtime: r.get(3)?,
                git: r.get(4)?,
                lf: r.get(5)?,
                proven: proven(r.get(6)?),
            })
        })?;
        rows.collect::<Result<_, _>>()?
    };
    // Not-indexed files: their ids are cached here by mtime+size, so only the first
    // detect-changes after a change hashes them.
    enum Seen {
        Gone,
        Same,
        Hashed { size: i64, mtime: i64, git: Option<String>, lf: Option<String>, reason: Option<&'static str> },
    }
    let seen: Vec<Seen> = others
        .par_iter()
        .map(|o| {
            if base.get(&o.path).is_some_and(Entry::is_submodule) {
                return Seen::Same;
            }
            if let (Some(_), Some(size), Some(mtime)) = (&o.git, o.size, o.mtime) {
                if root.quick_same(&o.path, mtime, size) {
                    return Seen::Same;
                }
            }
            let Ok(m) = root.stat(&o.path) else { return Seen::Gone };
            let (size, mtime) = (m.len() as i64, mtime_ns(&m));
            if o.git.is_some() && o.size == Some(size) && o.mtime == Some(mtime) {
                return Seen::Same;
            }
            if !base.contains_key(&o.path) {
                return Seen::Same; // new file: reported as changed whatever it holds
            }
            if m.is_file() && m.len() > MAX_FILE_BYTES {
                let git = root.open(&o.path).ok().and_then(|(mut f, m)| blob_id_stream(&mut f, m.len(), repo.sha256).ok());
                return Seen::Hashed { size, mtime, git, lf: None, reason: None };
            }
            match root.read(&o.path) {
                Ok(b) => {
                    let (git, lf) = blob_ids(&b, repo.sha256);
                    Seen::Hashed { size, mtime, git: Some(git), lf, reason: None }
                }
                Err(b) => Seen::Hashed {
                    size,
                    mtime,
                    git: b.link_text().map(|t| blob_ids(t.as_bytes(), repo.sha256).0),
                    lf: None,
                    reason: Some(b.reason()),
                },
            }
        })
        .collect();
    let mut cache = Vec::new();
    for (o, seen) in others.into_iter().zip(seen) {
        let sub = base.get(&o.path).is_some_and(Entry::is_submodule);
        let (git, lf, ok, reason) = match seen {
            Seen::Gone => continue, // not in `listed`: deleted if the base has it
            Seen::Same => (o.git, o.lf, o.proven, o.reason),
            Seen::Hashed { size, mtime, git, lf, reason } => {
                let ok = o.proven.filter(|_| git == o.git); // the same bytes as last time
                if git.is_some() {
                    cache.push((o.path.clone(), size, mtime, git.clone(), lf.clone(), ok.clone()));
                }
                (git, lf, ok, reason.map(String::from).unwrap_or(o.reason))
            }
        };
        if !sub && differs(&o.path, [&git, &lf, &ok]) {
            out.push(Change {
                base: base_sha(&o.path),
                new: Some(New::Unmapped(reason)),
                path: o.path.clone(),
                filtered: false,
            });
        }
        listed.insert(o.path);
    }
    // The gate watches them, with the directories.
    let attributes: Vec<String> = conn
        .prepare_cached("SELECT path FROM dirs WHERE path LIKE '%attributes' AND mtime_ns <> -1")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let asked: Vec<(&str, &str)> = out.iter().filter_map(|c| Some((c.path.as_str(), c.base.as_deref()?))).collect();
    let verdicts = filtered::judge(repo, root, &attributes, &asked)?;
    // What git stores for these bytes is now known: kept, so the next call need not ask.
    let mut stored: Vec<(String, String)> = Vec::new();
    out.retain_mut(|c| match verdicts.get(&c.path) {
        Some(Verdict::Same) => {
            stored.extend(c.base.take().map(|b| (std::mem::take(&mut c.path), b)));
            false
        }
        v => {
            c.filtered = v == Some(&Verdict::Unknown);
            true
        }
    });
    if !store.read_only && !(cache.is_empty() && stored.is_empty()) {
        let tx = conn.unchecked_transaction()?;
        {
            let mut up = tx.prepare(
                "UPDATE unmapped SET size=?2, mtime_ns=?3, git_sha=?4, git_sha_lf=?5, git_proven=?6 WHERE path=?1",
            )?;
            for (p, size, mtime, git, lf, ok) in &cache {
                up.execute(params![p, size, mtime, git, lf, ok])?;
            }
            for table in ["files", "unmapped"] {
                let mut up = tx.prepare(&format!("UPDATE {table} SET git_proven=?2 WHERE path=?1"))?;
                for (p, sha) in &stored {
                    up.execute(params![p, sha])?;
                }
            }
        }
        tx.commit()?;
    }
    let gone: Vec<(&String, &Entry)> = base.iter().filter(|(p, e)| !listed.contains(*p) && !e.is_submodule()).collect();
    let left_out = if gone.is_empty() { HashSet::new() } else { repo.left_out()? };
    let gone = gone.into_iter().filter(|g| !left_out.contains(g.0));
    out.extend(gone.map(|(p, e)| Change { path: p.clone(), base: Some(e.sha.clone()), new: None, filtered: false }));
    Ok(out)
}

fn staged_changes(base: &HashMap<String, Entry>, index: HashMap<String, Entry>) -> Vec<Change> {
    let mut out: Vec<Change> = base
        .iter()
        .filter(|(p, e)| !index.contains_key(*p) && !e.is_submodule())
        .map(|(p, e)| Change { path: p.clone(), base: Some(e.sha.clone()), new: None, filtered: false })
        .collect();
    for (path, e) in index {
        let old = base.get(&path);
        if e.is_submodule() || old.is_some_and(|b| b.sha == e.sha) {
            continue;
        }
        out.push(Change { base: old.map(|b| b.sha.clone()), new: Some(New::Blob(e)), path, filtered: false });
    }
    out
}

/// Facts of a blob, or the reason it cannot be mapped.
fn extract_blob(path: &str, bytes: &[u8], ex: Extractors) -> Result<FileFacts, Cow<'static, str>> {
    let lang = Lang::from_path(path).ok_or("unsupported_extension")?;
    if let Some(r) = content_reason(path, bytes) {
        return Err(r.into());
    }
    let ex = (ex.0)(lang).ok_or("extractor_unavailable")?;
    let facts = guard::extract(ex, path, bytes).ok_or(guard::PANIC_REASON)?;
    match facts.skipped {
        Some(why) => Err(why.into()),
        None => Ok(facts),
    }
}

fn changed_json(conn: &Connection, s: &Sym, lines: (u32, u32)) -> Res<Value> {
    let w = bfs(conn, s, Dir::Up, 3, 2000, Some(60))?;
    Ok(json!({
        "symbol": s.to_json(),
        "lines": [lines.0, lines.1],
        "impact": {"risk": w.risk(), "callers": w.direct},
    }))
}

pub fn run(store: &Store, repo: &Repo, a: &Args) -> Res<Value> {
    let conn = &store.conn;
    let root = Root::new(&repo.root);
    let commit = if a.base == "HEAD" {
        repo.head()?
    } else {
        Some(repo.resolve_ref(a.base).map_err(|e| Fail::usage(format!("{e:#}")))?)
    };
    let tree = || match &commit {
        Some(c) => repo.ls_tree(c),
        None => Ok(HashMap::new()), // unborn branch: everything is new
    };
    let mut changes = if a.staged {
        let (base, index) = rayon::join(tree, || repo.ls_stage());
        staged_changes(&base?, index?)
    } else {
        worktree_changes(store, repo, &root, &tree()?)?
    };
    changes.sort_by(|x, y| x.path.cmp(&y.path));

    // Fetch every blob needed with one git process.
    let mut want: Vec<String> = Vec::new();
    for c in &changes {
        if Lang::from_path(&c.path).is_some() {
            want.extend(c.base.clone());
            if let Some(New::Blob(e)) = &c.new {
                want.push(e.sha.clone());
            }
        }
    }
    want.sort_unstable();
    want.dedup();
    let blobs: HashMap<String, Option<Vec<u8>>> =
        want.iter().cloned().zip(repo.blobs(&want, MAX_FILE_BYTES)?).collect();
    let blob = |sha: &Option<String>| sha.as_ref().and_then(|s| blobs.get(s)).and_then(|b| b.as_deref());

    let mut changed: Vec<Value> = Vec::new();
    let mut unmapped: Vec<Value> = Vec::new();
    let mut deleted: Vec<Value> = Vec::new();
    for c in &changes {
        let path = c.path.as_str();
        let mut skip = |reason: &str| unmapped.push(json!({"path": path, "reason": reason}));
        if c.filtered {
            // An indexed file is mapped all the same: against the stored form, which can
            // list too much, never too little.
            skip(filtered::REASON);
            if !matches!(c.new, Some(New::Indexed(_))) {
                continue;
            }
        }
        let old: &[u8] = match (&c.base, blob(&c.base)) {
            (None, _) => b"",
            (Some(_), Some(b)) => b,
            (Some(_), None) => {
                skip(match &c.new {
                    Some(New::Unmapped(r)) => r,
                    _ if Lang::from_path(path).is_none() => "unsupported_extension",
                    _ => "base_unavailable", // missing object or larger than the size limit
                });
                continue;
            }
        };
        // Names the new side defines, and the hunks between both sides.
        let (current, hunks): (HashSet<(String, String)>, Vec<Hunk>) = match &c.new {
            None => {
                if Lang::from_path(path).is_none() {
                    skip("unsupported_extension");
                    continue;
                }
                (HashSet::new(), Vec::new())
            }
            Some(New::Unmapped(r)) => {
                skip(r);
                continue;
            }
            Some(New::Indexed(fid)) => {
                let mut st = conn.prepare_cached("SELECT panicked FROM files WHERE id=?1")?;
                if st.query_row([fid], |r| r.get::<_, bool>(0))? {
                    skip(guard::PANIC_REASON); // its symbols are unknown, not deleted
                    continue;
                }
                let bytes = match root.read(path) {
                    Ok(b) => b,
                    Err(b) => {
                        skip(b.reason());
                        continue;
                    }
                };
                let hunks = diff_lines(old, &bytes);
                let syms = file_syms(conn, *fid)?;
                let idx: Vec<(usize, u32, u32, bool)> = syms
                    .iter()
                    .enumerate()
                    .map(|(i, s)| (i, s.start_line as u32, s.end_line as u32, s.kind == "module"))
                    .collect();
                for (i, lines) in map_spans(&idx, &hunks.iter().map(new_side).collect::<Vec<_>>()) {
                    changed.push(changed_json(conn, &syms[i], lines)?);
                }
                (syms.into_iter().map(|s| (s.qualname, s.kind)).collect(), hunks)
            }
            Some(New::Blob(e)) => {
                if Lang::from_path(path).is_none() {
                    skip("unsupported_extension");
                    continue;
                }
                if e.mode == "120000" {
                    skip("symlink");
                    continue;
                }
                let Some(bytes) = blob(&Some(e.sha.clone())) else {
                    skip("too_large");
                    continue;
                };
                if filtered::is_pointer(bytes) {
                    skip(filtered::REASON);
                    continue;
                }
                // Line numbers are those of the STAGED version, which may not be the
                // indexed one: map them on its own symbols, then find each in the index.
                let facts = match extract_blob(path, bytes, a.extractors) {
                    Ok(f) => f,
                    Err(r) => {
                        skip(&r);
                        continue;
                    }
                };
                let hunks = diff_lines(old, bytes);
                let n = facts.symbols.len();
                let mut idx: Vec<(usize, u32, u32, bool)> = facts
                    .symbols
                    .iter()
                    .enumerate()
                    .map(|(i, s)| (i, s.start_line, s.end_line, kind_str(s.kind) == "module"))
                    .collect();
                idx.push((n, 1, crate::index::line_count(bytes), true));
                let indexed = file_syms_by_path(conn, path)?;
                for (i, lines) in map_spans(&idx, &hunks.iter().map(new_side).collect::<Vec<_>>()) {
                    let (kind, qual) =
                        facts.symbols.get(i).map(|s| (kind_str(s.kind), s.qualname.as_str())).unwrap_or(("module", "<module>"));
                    let hit = indexed.iter().find(|s| s.kind == kind && s.qualname == qual);
                    match (hit, facts.symbols.get(i)) {
                        (Some(s), _) => changed.push(changed_json(conn, s, lines)?),
                        // Staged but no longer in the working tree: there is no graph to
                        // measure, so no risk is claimed.
                        (None, s) => changed.push(json!({
                            "symbol": {
                                "id": null, "kind": kind, "name": s.map(|s| s.name.as_str()).unwrap_or(path),
                                "qualname": qual, "file": path,
                                "start_line": s.map(|s| s.start_line).unwrap_or(1),
                                "end_line": s.map(|s| s.end_line).unwrap_or(1),
                                "signature": s.map(|s| s.signature.as_str()).unwrap_or(path),
                            },
                            "lines": [lines.0, lines.1],
                            "impact": null,
                            "note": "staged only: not in the working tree",
                        })),
                    }
                }
                (facts.symbols.iter().map(|s| (s.qualname.clone(), kind_str(s.kind).to_string())).collect(), hunks)
            }
        };
        if c.base.is_none() {
            continue;
        }
        if filtered::is_pointer(old) {
            unmapped.push(json!({"path": path, "reason": filtered::REASON, "side": "base"}));
            continue;
        }
        let facts = match extract_blob(path, old, a.extractors) {
            Ok(f) => f,
            Err(r) => {
                unmapped.push(json!({"path": path, "reason": r, "side": "base"}));
                continue;
            }
        };
        let spans: Vec<Span> = hunks.iter().map(old_side).collect();
        for s in &facts.symbols {
            if current.contains(&(s.qualname.clone(), kind_str(s.kind).to_string())) {
                continue;
            }
            let touched = c.new.is_none()
                || spans.iter().any(|sp| match *sp {
                    Span::Lines(a, b) => s.start_line <= b && a <= s.end_line,
                    Span::Between(n) => s.start_line <= n && n < s.end_line,
                });
            if touched {
                deleted.push(json!({
                    "kind": kind_str(s.kind), "name": s.name, "qualname": s.qualname,
                    "file": path, "start_line": s.start_line, "end_line": s.end_line,
                }));
            }
        }
    }
    Ok(json!({
        "base": a.base,
        "staged": a.staged,
        "changed": changed,
        "unmapped_files": unmapped,
        "deleted_symbols": deleted,
    }))
}

fn file_syms_by_path(conn: &Connection, path: &str) -> Res<Vec<Sym>> {
    let fid: Option<i64> =
        conn.prepare_cached("SELECT id FROM files WHERE path = ?1")?.query_row([path], |r| r.get(0)).optional()?;
    fid.map_or(Ok(Vec::new()), |f| file_syms(conn, f))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn h(os: u32, ol: u32, ns: u32, nl: u32) -> Hunk {
        Hunk { old_start: os, old_len: ol, new_start: ns, new_len: nl }
    }
    // module 1..30, f 3..10, Class 12..25 with method m 14..20
    fn syms() -> Vec<(usize, u32, u32, bool)> {
        vec![(0, 1, 30, true), (1, 3, 10, false), (2, 12, 25, false), (3, 14, 20, false)]
    }

    #[test]
    fn good_case_maps_to_innermost() {
        let m = map_spans(&syms(), &[new_side(&h(0, 0, 15, 2))]);
        assert_eq!(m.keys().copied().collect::<Vec<_>>(), vec![3]);
        assert_eq!(m[&3], (15, 16));
    }

    #[test]
    fn hunk_ending_exactly_on_last_line() {
        // Lines 9..10: inside f, ends on f's last line -> only f.
        let m = map_spans(&syms(), &[new_side(&h(0, 0, 9, 2))]);
        assert_eq!(m.keys().copied().collect::<Vec<_>>(), vec![1]);
        // One more line (11) leaves f: module-level line 11 is now touched too.
        let m = map_spans(&syms(), &[new_side(&h(0, 0, 9, 3))]);
        assert_eq!(m.keys().copied().collect::<Vec<_>>(), vec![0, 1]);
    }

    #[test]
    fn class_lines_outside_method_go_to_class() {
        let m = map_spans(&syms(), &[new_side(&h(0, 0, 21, 1))]);
        assert_eq!(m.keys().copied().collect::<Vec<_>>(), vec![2]);
        let m = map_spans(&syms(), &[new_side(&h(0, 0, 13, 3))]);
        assert_eq!(m.keys().copied().collect::<Vec<_>>(), vec![2, 3]);
    }

    #[test]
    fn pure_deletion_between_lines() {
        // Deletion after line 10 (f's last): between 10 and 11 -> module, not f.
        let m = map_spans(&syms(), &[new_side(&h(5, 2, 10, 0))]);
        assert_eq!(m.keys().copied().collect::<Vec<_>>(), vec![0]);
        // Deletion after line 9 (inside f) -> f.
        let m = map_spans(&syms(), &[new_side(&h(5, 2, 9, 0))]);
        assert_eq!(m.keys().copied().collect::<Vec<_>>(), vec![1]);
    }
}
