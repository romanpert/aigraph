//! Indexing: discover files, detect what changed (mtime+size, then content sha1 of the
//! working-tree bytes), extract in parallel (rayon), write with ONE writer in ONE
//! transaction, resolve, stamp. Every file that is not indexed gets a reason.

use crate::guard;
use crate::paths;
use crate::git::{blob_ids, Files, Repo};
use crate::model::{Extractor, FileFacts, Lang, SymbolKind};
use crate::resolve;
use crate::safe_fs::{Blocked, Root};
use crate::store::{self, sha1_hex, stable_id, Store};
use anyhow::Result;
use rayon::prelude::*;
use rusqlite::{params, Transaction};
use serde::Serialize;
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Where extractors come from: `extract::for_lang` in production, a fake in tests.
#[derive(Clone, Copy)]
pub struct Extractors(pub fn(Lang) -> Option<&'static dyn Extractor>);

impl Default for Extractors {
    fn default() -> Self {
        Extractors(crate::extract::for_lang)
    }
}

impl std::fmt::Debug for Extractors {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Extractors")
    }
}

pub const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Debug, Default, Serialize)]
pub struct Report {
    pub files_parsed: u64,
    pub files_skipped: u64,
    pub files_removed: u64,
    pub unmapped: BTreeMap<String, u64>,
    pub parse_errors: u64,
    /// Files whose extractor panicked: kept, with a parse error and no symbols of their own.
    pub extract_panics: u64,
    pub ms: BTreeMap<&'static str, u64>,
    pub resolve: resolve::Stats,
}

/// How the update was asked for.
pub enum Listing {
    /// Re-discover files (`git ls-files`): needed when the directory set may have changed.
    Discover,
    /// Reuse the stored file list (only content may have changed).
    Stored,
    /// A listing already computed by the caller (the freshness gate).
    Given(Files),
}

#[derive(Clone)]
pub(crate) struct Stored {
    pub file_id: Option<i64>,
    pub sha: String,
    pub mtime: i64,
    pub size: i64,
    pub reason: Option<String>,
}

pub fn mtime_ns(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0)
}

pub fn now_ns() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as i64).unwrap_or(0)
}

/// Discover the repo's files. `git ls-files -co --exclude-standard` (see README for the
/// measurement against the `ignore` crate walk).
pub fn discover(repo: &Repo) -> Result<Files> {
    repo.ls_files()
}

/// Parallel gitignore-aware walk (`ignore` crate); kept for the discovery benchmark.
pub fn discover_walk(root: &Path) -> Vec<String> {
    use std::sync::Mutex;
    let out = Mutex::new(Vec::new());
    ignore::WalkBuilder::new(root)
        .hidden(false)
        .git_ignore(true)
        .git_exclude(true)
        .git_global(true)
        .require_git(false)
        .filter_entry(|e| e.file_name() != ".git")
        .build_parallel()
        .run(|| {
            let out = &out;
            Box::new(move |e| {
                if let Ok(e) = e {
                    if e.file_type().is_some_and(|t| t.is_file()) {
                        if let Ok(rel) = e.path().strip_prefix(root) {
                            let s = rel.to_string_lossy().replace('\\', "/");
                            out.lock().unwrap().push(s);
                        }
                    }
                }
                ignore::WalkState::Continue
            })
        });
    let mut v = out.into_inner().unwrap();
    v.sort_unstable();
    v
}

/// Load what the store knows about every listed file (mapped and unmapped).
/// With `only`, about those paths and no others.
pub(crate) fn load_stored(tx: &rusqlite::Connection, only: Option<&[String]>) -> Result<HashMap<String, Stored>> {
    let mut m = HashMap::new();
    let args = match only {
        None => vec![None],
        Some(paths) => paths.iter().map(Some).collect(),
    };
    for path in args {
        read_stored(tx, path, &mut m)?;
    }
    Ok(m)
}

fn read_stored(tx: &rusqlite::Connection, path: Option<&String>, m: &mut HashMap<String, Stored>) -> Result<()> {
    let cond = if path.is_some() { " WHERE path = ?1" } else { "" };
    let mut st = tx.prepare_cached(&format!("SELECT path, id, blob_sha, mtime_ns, size FROM files{cond}"))?;
    let rows = st.query_map(rusqlite::params_from_iter(path), |r| {
        Ok((
            r.get::<_, String>(0)?,
            Stored { file_id: Some(r.get(1)?), sha: r.get(2)?, mtime: r.get(3)?, size: r.get(4)?, reason: None },
        ))
    })?;
    for row in rows {
        let (p, s) = row?;
        m.insert(p, s);
    }
    let mut st = tx.prepare_cached(&format!("SELECT path, reason, blob_sha, mtime_ns, size FROM unmapped{cond}"))?;
    let rows = st.query_map(rusqlite::params_from_iter(path), |r| {
        Ok((
            r.get::<_, String>(0)?,
            Stored {
                file_id: None,
                sha: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                mtime: r.get::<_, Option<i64>>(3)?.unwrap_or(0),
                size: r.get::<_, Option<i64>>(4)?.unwrap_or(0),
                reason: Some(r.get(1)?),
            },
        ))
    })?;
    for row in rows {
        let (p, s) = row?;
        m.insert(p, s);
    }
    Ok(())
}

enum Work {
    Unchanged,
    Touch { mtime: i64, size: i64 },
    Mapped(Box<NewFile>),
    Unmapped {
        reason: Cow<'static, str>,
        lang: Option<Lang>,
        sha: String,
        mtime: i64,
        size: i64,
        git: Option<(String, Option<String>)>,
    },
    Gone,
}

struct NewFile {
    sha: String,
    mtime: i64,
    size: i64,
    git: (String, Option<String>),
    lines: u32,
    panicked: bool,
    facts: FileFacts,
}

/// Why a file with an indexed extension is not indexed, judged from its bytes.
pub fn content_reason(path: &str, bytes: &[u8]) -> Option<&'static str> {
    let head = &bytes[..bytes.len().min(8192)];
    if head.contains(&0) {
        return Some("binary");
    }
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    const GEN_NAMES: &[&str] = &[".min.js", ".min.mjs", ".min.cjs", "-min.js", ".bundle.js", "_pb2.py", "_pb2_grpc.py", "_pb2.pyi"];
    if GEN_NAMES.iter().any(|s| name.ends_with(s)) {
        return Some("generated");
    }
    let first: String = String::from_utf8_lossy(&bytes[..bytes.len().min(1024)])
        .lines()
        .take(5)
        .collect::<Vec<_>>()
        .join("\n")
        .to_ascii_lowercase();
    const GEN_MARKS: &[&str] = &["@generated", "do not edit", "auto-generated", "autogenerated", "code generated by"];
    let bindgen = name.ends_with(".rs") && first.contains("automatically generated");
    if bindgen || GEN_MARKS.iter().any(|m| first.contains(m)) {
        return Some("generated");
    }
    let lines = bytes.iter().filter(|&&b| b == b'\n').count() + 1;
    if bytes.len() > 4096 && bytes.len() / lines > 400 {
        return Some("minified");
    }
    None
}

/// Content id used by the freshness gate. Links are identified by their target text and
/// oversized files by their stat, so neither is ever read whole.
pub(crate) fn content_sha(root: &Root, path: &str, meta: &std::fs::Metadata) -> String {
    if meta.is_file() && meta.len() > MAX_FILE_BYTES {
        return format!("stat:{}:{}", meta.len(), mtime_ns(meta));
    }
    match root.read(path) {
        Ok(b) => sha1_hex(&b),
        Err(b) => blocked_sha(&b),
    }
}

fn blocked_sha(b: &Blocked) -> String {
    format!("{}:{}", b.reason(), b.link_text().unwrap_or(""))
}

fn process(root: &Root, path: &str, lang: Lang, stored: Option<&Stored>, force: bool, sha256: bool, ex: Extractors) -> Work {
    let settled = |s: &&Stored| !force && s.reason.as_deref() != Some("extractor_unavailable");
    if stored.filter(settled).is_some_and(|s| root.quick_same(path, s.mtime, s.size)) {
        return Work::Unchanged;
    }
    let Ok(meta) = root.stat(path) else { return Work::Gone };
    if meta.is_dir() {
        return Work::Unmapped { reason: "not_a_file".into(), lang: None, sha: String::new(), mtime: 0, size: 0, git: None };
    }
    let (mtime, size) = (mtime_ns(&meta), meta.len() as i64);
    let extractor = (ex.0)(lang);
    // A file skipped only because its extractor was missing is retried once one exists.
    let upgrade = stored.is_some_and(|s| s.reason.as_deref() == Some("extractor_unavailable")) && extractor.is_some();
    let known = stored.filter(|_| !force && !upgrade);
    if known.is_some_and(|s| s.mtime == mtime && s.size == size) {
        return Work::Unchanged;
    }
    if meta.is_file() && meta.len() > MAX_FILE_BYTES {
        let sha = content_sha(root, path, &meta);
        return Work::Unmapped { reason: "too_large".into(), lang: Some(lang), sha, mtime, size, git: None };
    }
    let bytes = match root.read(path) {
        Ok(b) => b,
        Err(Blocked::Gone) => return Work::Gone,
        Err(b) => {
            let git = b.link_text().map(|t| blob_ids(t.as_bytes(), sha256));
            return Work::Unmapped { reason: b.reason().into(), lang: Some(lang), sha: blocked_sha(&b), mtime, size, git };
        }
    };
    let sha = sha1_hex(&bytes);
    if known.is_some_and(|s| s.sha == sha) {
        return Work::Touch { mtime, size };
    }
    let git = blob_ids(&bytes, sha256);
    if let Some(reason) = content_reason(path, &bytes) {
        return Work::Unmapped { reason: reason.into(), lang: Some(lang), sha, mtime, size, git: Some(git) };
    }
    let Some(ex) = extractor else {
        return Work::Unmapped { reason: "extractor_unavailable".into(), lang: Some(lang), sha, mtime, size, git: Some(git) };
    };
    let facts = guard::extract(ex, path, &bytes);
    if let Some(reason) = facts.as_ref().and_then(|f| f.skipped.clone()) {
        return Work::Unmapped { reason: reason.into(), lang: Some(lang), sha, mtime, size, git: Some(git) };
    }
    let panicked = facts.is_none();
    let facts = facts.unwrap_or_else(|| FileFacts { errors: vec![(1, guard::PANIC_ERROR.into())], ..Default::default() });
    let lines = line_count(&bytes);
    Work::Mapped(Box::new(NewFile { sha, mtime, size, git, lines, panicked, facts }))
}

/// Lines in a file (a trailing newline does not open one more), at least 1.
pub fn line_count(b: &[u8]) -> u32 {
    let n = b.iter().filter(|&&c| c == b'\n').count() as u32;
    (n + u32::from(b.last().is_some_and(|&c| c != b'\n'))).max(1)
}

/// Display name of a file's module symbol: `a/b/c.py` -> `c`, `a/b/__init__.py` -> `b`.
pub fn module_name(path: &str) -> String {
    let mut parts: Vec<&str> = path.split('/').collect();
    let file = parts.pop().unwrap_or(path);
    let stem = file.split('.').next().unwrap_or(file);
    if (stem == "__init__" || stem == "index" || file == "mod.rs") && !parts.is_empty() {
        return parts.last().unwrap().to_string();
    }
    stem.to_string()
}

pub fn kind_str(k: SymbolKind) -> &'static str {
    match k {
        SymbolKind::Module => "module",
        SymbolKind::Class => "class",
        SymbolKind::Interface => "interface",
        SymbolKind::TypeAlias => "type_alias",
        SymbolKind::Enum => "enum",
        SymbolKind::Function => "function",
        SymbolKind::Method => "method",
        SymbolKind::Variable => "variable",
        SymbolKind::Component => "component",
        SymbolKind::Macro => "macro",
    }
}

pub fn kind_from_str(s: &str) -> Option<SymbolKind> {
    Some(match s {
        "module" => SymbolKind::Module,
        "class" => SymbolKind::Class,
        "interface" => SymbolKind::Interface,
        "type_alias" => SymbolKind::TypeAlias,
        "enum" => SymbolKind::Enum,
        "function" => SymbolKind::Function,
        "method" => SymbolKind::Method,
        "variable" => SymbolKind::Variable,
        "component" => SymbolKind::Component,
        "macro" => SymbolKind::Macro,
        _ => return None,
    })
}

/// Identifier split for FTS: `loadPieces` / `load_pieces` / `HTTPServer` -> words.
pub fn split_ident(s: &str) -> Vec<String> {
    let mut words = Vec::new();
    for chunk in s.split(|c: char| !c.is_alphanumeric()) {
        if chunk.is_empty() {
            continue;
        }
        let chars: Vec<char> = chunk.chars().collect();
        let mut cur = String::new();
        for i in 0..chars.len() {
            let c = chars[i];
            if !cur.is_empty() {
                let prev = chars[i - 1];
                let next_lower = chars.get(i + 1).is_some_and(|n| n.is_lowercase());
                let boundary = (prev.is_lowercase() && c.is_uppercase())
                    || (prev.is_uppercase() && c.is_uppercase() && next_lower)
                    || (prev.is_ascii_digit() != c.is_ascii_digit());
                if boundary {
                    words.push(cur.to_lowercase());
                    cur.clear();
                }
            }
            cur.push(c);
        }
        if !cur.is_empty() {
            words.push(cur.to_lowercase());
        }
    }
    words
}

pub fn name_tokens(name: &str) -> String {
    let mut w = split_ident(name);
    let whole = name.to_lowercase();
    if !w.contains(&whole) {
        w.push(whole);
    }
    w.join(" ")
}

struct FileRows<'a> {
    tx: &'a Transaction<'a>,
    full: bool,
    fts: Vec<(i64, String, String, String, String, String)>,
    taken: HashSet<i64>,
    /// Files that have, or had, a star import.
    barrels: HashSet<i64>,
    /// `(class, base)` edges of the files deleted or replaced.
    old_inherits: Vec<(i64, i64)>,
    edges_deleted: i64,
    symbols_added: i64,
    /// Compare what the files show before and after? If so, the files gone, as they were.
    compare: bool,
    gone: Vec<(i64, resolve::partial::Iface)>,
}

impl FileRows<'_> {
    /// Is this symbol id free? Then it is taken.
    fn claim(&mut self, id: i64) -> Result<bool> {
        if !self.taken.insert(id) {
            return Ok(false);
        }
        Ok(self.full || !self.tx.prepare_cached("SELECT 1 FROM symbols WHERE id=?1")?.exists([id])?)
    }

    fn passes_on(&mut self, file_id: i64, local: String, names: &mut HashSet<String>) {
        if matches!(local.as_str(), "" | "*") {
            self.barrels.insert(file_id);
        } else {
            names.insert(local);
        }
    }

    fn delete_file_rows(&mut self, file_id: i64, names: &mut HashSet<String>) -> Result<()> {
        let tx = self.tx;
        {
            let mut st = tx.prepare_cached("SELECT src_id, dst_id FROM edges WHERE file_id=?1 AND kind='inherits'")?;
            for e in st.query_map([file_id], |r| Ok((r.get(0)?, r.get(1)?)))? {
                self.old_inherits.push(e?);
            }
            let mut st = tx.prepare_cached("SELECT id, name FROM symbols WHERE file_id=?1")?;
            let rows = st.query_map([file_id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
            let mut del = tx.prepare_cached("DELETE FROM symbols_fts WHERE rowid=?1")?;
            for row in rows {
                let (id, name) = row?;
                del.execute([id])?;
                names.insert(name);
            }
            // Names the file only passes on, and whether it passes on names not listed.
            let mut st = tx.prepare_cached("SELECT local FROM imports WHERE file_id=?1")?;
            for local in st.query_map([file_id], |r| r.get::<_, String>(0))? {
                self.passes_on(file_id, local?, names);
            }
            let mut st = tx.prepare_cached("SELECT exports FROM files WHERE id=?1")?;
            let all: Option<String> = st.query_row([file_id], |r| r.get(0))?;
            names.extend(all.iter().flat_map(|a| a.split('\n')).map(String::from));
        }
        for sql in [
            "DELETE FROM symbols WHERE file_id=?1",
            "DELETE FROM refs WHERE file_id=?1",
            "DELETE FROM imports WHERE file_id=?1",
            "DELETE FROM edges WHERE file_id=?1",
            "DELETE FROM route_paths WHERE route_id IN (SELECT id FROM routes WHERE file_id=?1)",
            "DELETE FROM routes WHERE file_id=?1",
            "DELETE FROM routers WHERE file_id=?1",
        ] {
            let n = tx.prepare_cached(sql)?.execute([file_id])? as i64;
            match sql {
                s if s.starts_with("DELETE FROM edges") => self.edges_deleted += n,
                s if s.starts_with("DELETE FROM symbols") => self.symbols_added -= n,
                _ => {}
            }
        }
        Ok(())
    }

    fn insert_facts(&mut self, file_id: i64, path: &str, nf: &NewFile, names: &mut HashSet<String>) -> Result<()> {
        let tx = self.tx;
        let facts = &nf.facts;
        // Symbol ids: stable hash of (path, qualname, kind, occurrence).
        let mut ids: Vec<i64> = Vec::with_capacity(facts.symbols.len());
        let mut seen: HashMap<(String, &'static str), u32> = HashMap::new();
        // The file's own module symbol; made up below if the extractor gave none.
        let own = facts.symbols.iter().position(|s| s.kind == SymbolKind::Module && s.qualname == "<module>");
        let has_module = own.is_some();
        for s in &facts.symbols {
            let k = kind_str(s.kind);
            let n = seen.entry((s.qualname.clone(), k)).or_insert(0);
            let occ = n.to_string();
            *n += 1;
            let mut id = stable_id(&[path, &s.qualname, k, &occ]);
            let mut salt = 0u32;
            while !self.claim(id)? {
                salt += 1;
                id = stable_id(&[path, &s.qualname, k, &occ, &salt.to_string()]);
            }
            ids.push(id);
        }
        let module_id = if let Some(&id) = own.and_then(|i| ids.get(i)) {
            id
        } else {
            let mut id = stable_id(&[path, "<module>", "module", "0"]);
            let mut salt = 0u32;
            while !self.claim(id)? {
                salt += 1;
                id = stable_id(&[path, "<module>", "module", "0", &salt.to_string()]);
            }
            id
        };
        let mut ins = tx.prepare_cached(
            "INSERT INTO symbols(id,file_id,kind,name,qualname,start_line,end_line,parent_id,signature,doc,exported,bases)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
        )?;
        self.symbols_added += facts.symbols.len() as i64 + i64::from(!has_module);
        if !has_module {
            let name = module_name(path);
            ins.execute(params![module_id, file_id, "module", name, "<module>", 1, nf.lines, Option::<i64>::None, path, Option::<String>::None, 1, ""])?;
            self.fts.push((module_id, name_tokens(&name), "<module>".into(), path.into(), path.into(), String::new()));
            names.insert(name);
        }
        for (i, s) in facts.symbols.iter().enumerate() {
            let parent = s.parent.and_then(|p| ids.get(p).copied()).or(Some(module_id));
            let parent = if ids[i] == module_id { None } else { parent };
            ins.execute(params![
                ids[i],
                file_id,
                kind_str(s.kind),
                s.name,
                s.qualname,
                s.start_line,
                s.end_line.max(s.start_line),
                parent,
                s.signature,
                s.doc,
                s.exported as i64,
                s.bases.join("\n"),
            ])?;
            self.fts.push((
                ids[i],
                name_tokens(&s.name),
                s.qualname.clone(),
                path.to_string(),
                s.signature.clone(),
                s.doc.clone().unwrap_or_default(),
            ));
            names.insert(s.name.clone());
        }
        let sym = |idx: Option<usize>| idx.and_then(|i| ids.get(i).copied()).unwrap_or(module_id);
        let mut ins = tx.prepare_cached(
            "INSERT INTO imports(file_id,local,module,imported,level,line,reexport) VALUES(?1,?2,?3,?4,?5,?6,?7)",
        )?;
        names.extend(facts.exports.iter().flatten().cloned());
        for im in &facts.imports {
            self.passes_on(file_id, im.local.clone(), names);
            ins.execute(params![file_id, im.local, im.module, im.imported, im.level, im.line, im.reexport as i64])?;
        }
        let mut ins = tx.prepare_cached(
            "INSERT INTO refs(file_id,from_symbol_id,kind,name,receiver,line) VALUES(?1,?2,?3,?4,?5,?6)",
        )?;
        for r in &facts.refs {
            ins.execute(params![file_id, sym(r.from), resolve::ref_kind_str(r.kind), r.name, r.receiver, r.line])?;
        }
        let mut ins = tx.prepare_cached(
            "INSERT INTO routes(file_id,side,method,path_raw,path_norm,symbol_id,line,router,prefix_hint)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        )?;
        for r in &facts.routes {
            let side = match r.side {
                crate::model::RouteSide::Serve => "serve",
                crate::model::RouteSide::Call => "call",
            };
            ins.execute(params![
                file_id,
                side,
                r.method.to_ascii_uppercase(),
                r.path,
                paths::normalize_path(&r.path),
                sym(r.from),
                r.line,
                r.router,
                r.prefix_hint
            ])?;
        }
        let mut ins = tx.prepare_cached(
            "INSERT INTO routers(file_id,router,included_into,prefix,line) VALUES(?1,?2,?3,?4,?5)",
        )?;
        for r in &facts.routers {
            ins.execute(params![file_id, r.router, r.included_into, r.prefix, r.line])?;
        }
        Ok(())
    }
}

/// Files edited at once past which their interfaces are not compared: resolve everything.
const MAX_EDITED: usize = 200;

/// Bring the store up to date with the working tree. `look`: the only files whose content may
/// have changed, when the caller has already compared them.
pub fn update(repo: &Repo, store: &mut Store, listing: Listing, look: Option<&[String]>, ex: Extractors) -> Result<Report> {
    Ok(write(repo, store, listing, look, None, ex)?.unwrap_or_default())
}

/// What a build from nothing needs to know.
pub struct Build<'a> {
    pub org: Option<&'a str>,
    /// Build even if another process has just done it.
    pub again: bool,
}

/// How long a build waits for the one another process is making.
const BUILD_WAIT: Duration = Duration::from_secs(600);

/// A new index in place of whatever the store holds, all in one transaction: other processes
/// see what was there, then the whole of it, never a part. `None`: nothing to do, another
/// process built one in the meantime.
pub fn build(repo: &Repo, store: &mut Store, b: &Build, ex: Extractors) -> Result<Option<Report>> {
    store.conn.busy_timeout(BUILD_WAIT)?;
    let rep = write(repo, store, Listing::Discover, None, Some(b), ex);
    store.conn.busy_timeout(store::BUSY)?;
    rep
}

fn write(
    repo: &Repo,
    store: &mut Store,
    listing: Listing,
    look: Option<&[String]>,
    build: Option<&Build>,
    ex: Extractors,
) -> Result<Option<Report>> {
    let full = build.is_some();
    let t_all = Instant::now();
    let mut rep = Report::default();
    let t0_ns = now_ns();
    let t = Instant::now();
    let mut files = match listing {
        Listing::Discover => Some(discover(repo)?),
        Listing::Given(f) => Some(f),
        Listing::Stored => None,
    };
    let discovered = files.is_some();
    let paths = match &mut files {
        Some(f) => std::mem::take(&mut f.paths),
        None if look.is_some() => look.unwrap_or_default().to_vec(),
        None => {
            let mut v: Vec<String> = Vec::new();
            let mut st = store.conn.prepare("SELECT path FROM files UNION ALL SELECT path FROM unmapped")?;
            for p in st.query_map([], |r| r.get::<_, String>(0))? {
                v.push(p?);
            }
            v.sort_unstable();
            v
        }
    };
    rep.ms.insert("discover", t.elapsed().as_millis() as u64);

    let tx = store.conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if let Some(b) = build {
        if !b.again && store::Stamp::load(&tx)?.is_current() {
            return Ok(None);
        }
        store::reset(&tx, b.org)?;
    }
    // A rebuild loads the tables bare and builds each index once, sorted.
    let indexes = if full { store::drop_indexes(&tx)? } else { Vec::new() };
    let stored = load_stored(&tx, look.filter(|_| !discovered))?;
    let t = Instant::now();
    let root = Root::new(&repo.root);
    let candidates: Vec<(usize, Lang)> =
        paths.iter().enumerate().filter_map(|(i, p)| Lang::from_path(p).map(|l| (i, l))).collect();
    let candidates: Vec<(usize, Lang)> = match look {
        None => candidates,
        Some(l) => {
            let l: HashSet<&str> = l.iter().map(String::as_str).collect();
            candidates.into_iter().filter(|c| l.contains(paths[c.0].as_str())).collect()
        }
    };
    let works: Vec<Work> = candidates
        .par_iter()
        .map(|&(i, lang)| process(&root, &paths[i], lang, stored.get(&paths[i]), full, repo.sha256, ex))
        .collect();
    rep.ms.insert("read_extract", t.elapsed().as_millis() as u64);

    let t = Instant::now();
    let mut names: HashSet<String> = HashSet::new();
    let mut changed_files: HashSet<i64> = HashSet::new();
    let mut rows = FileRows {
        tx: &tx,
        full,
        fts: Vec::new(),
        taken: HashSet::new(),
        barrels: HashSet::new(),
        old_inherits: Vec::new(),
        edges_deleted: 0,
        symbols_added: 0,
        compare: !full && works.iter().filter(|w| matches!(w, Work::Mapped(_))).count() <= MAX_EDITED,
        gone: Vec::new(),
    };
    // Paths that appeared or went, and what each edited file shows, before and after.
    let mut moved: Vec<String> = Vec::new();
    let mut edited: Vec<(i64, resolve::partial::Iface, resolve::partial::Iface)> = Vec::new();
    let listed: HashSet<&str> = paths.iter().map(String::as_str).collect();
    // Files gone from the listing.
    if discovered {
        for (p, s) in &stored {
            if !listed.contains(p.as_str()) {
                remove_path(&mut rows, p, s, &mut names)?;
                if Lang::from_path(p).is_some() {
                    moved.push(p.clone());
                }
                if s.reason.is_none() {
                    rep.files_removed += 1;
                }
            }
        }
    }
    // Files without an indexed extension: recorded once, never stat-ed.
    {
        let mut ins = tx.prepare_cached("INSERT OR IGNORE INTO unmapped(path,reason) VALUES(?1,'unsupported_extension')")?;
        for p in &paths {
            if Lang::from_path(p).is_none() && !stored.contains_key(p) {
                ins.execute([p])?;
            }
        }
    }
    for (w, &(i, lang)) in works.iter().zip(candidates.iter()) {
        let path = &paths[i];
        let prev = stored.get(path);
        match w {
            Work::Unchanged => rep.files_skipped += 1,
            Work::Touch { mtime, size } => {
                rep.files_skipped += 1;
                tx.prepare_cached("UPDATE files SET mtime_ns=?2, size=?3 WHERE path=?1")?.execute(params![path, mtime, size])?;
                tx.prepare_cached("UPDATE unmapped SET mtime_ns=?2, size=?3 WHERE path=?1")?.execute(params![path, mtime, size])?;
            }
            Work::Gone => {
                if let Some(s) = prev {
                    remove_path(&mut rows, path, s, &mut names)?;
                    moved.push(path.clone());
                    if s.reason.is_none() {
                        rep.files_removed += 1;
                    }
                }
            }
            Work::Unmapped { reason, lang: l, sha, mtime, size, git } => {
                if let Some(s) = prev {
                    if s.file_id.is_some() {
                        remove_path(&mut rows, path, s, &mut names)?;
                        rep.files_removed += 1;
                    }
                }
                if prev.is_none_or(|s| s.file_id.is_some()) {
                    moved.push(path.clone());
                }
                tx.prepare_cached(
                    "INSERT INTO unmapped(path,reason,lang,blob_sha,size,mtime_ns,git_sha,git_sha_lf) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)
                     ON CONFLICT(path) DO UPDATE SET reason=excluded.reason, lang=excluded.lang,
                     blob_sha=excluded.blob_sha, size=excluded.size, mtime_ns=excluded.mtime_ns,
                     git_sha=excluded.git_sha, git_sha_lf=excluded.git_sha_lf, git_proven=NULL",
                )?
                .execute(params![
                    path,
                    reason,
                    l.map(|l| l.as_str()),
                    sha,
                    size,
                    mtime,
                    git.as_ref().map(|g| &g.0),
                    git.as_ref().and_then(|g| g.1.as_ref())
                ])?;
            }
            Work::Mapped(nf) => {
                rep.files_parsed += 1;
                rep.parse_errors += nf.facts.errors.len() as u64;
                rep.extract_panics += u64::from(nf.panicked);
                let first_error = nf.facts.errors.first().map(|(l, m)| format!("{l}: {m}"));
                let mut before = None;
                let file_id = match prev.and_then(|s| s.file_id) {
                    Some(id) => {
                        if rows.compare {
                            before = Some(resolve::partial::Iface::read(&tx, id)?);
                        }
                        rows.delete_file_rows(id, &mut names)?;
                        tx.prepare_cached(
                            "UPDATE files SET lang=?2, blob_sha=?3, size=?4, mtime_ns=?5, is_test=?6, parse_errors=?7,
                             first_error=?8, exports=?9, git_sha=?10, git_sha_lf=?11, git_proven=NULL, panicked=?12 WHERE id=?1",
                        )?
                        .execute(params![
                            id,
                            lang.as_str(),
                            nf.sha,
                            nf.size,
                            nf.mtime,
                            nf.facts.is_test as i64,
                            nf.facts.errors.len() as i64,
                            first_error,
                            nf.facts.exports.as_ref().map(|e| e.join("\n")),
                            nf.git.0,
                            nf.git.1,
                            nf.panicked
                        ])?;
                        id
                    }
                    None => {
                        tx.prepare_cached("DELETE FROM unmapped WHERE path=?1")?.execute([path])?;
                        tx.prepare_cached(
                            "INSERT INTO files(path,lang,blob_sha,size,mtime_ns,is_test,parse_errors,first_error,exports,git_sha,git_sha_lf,panicked)
                             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
                        )?
                        .execute(params![
                            path,
                            lang.as_str(),
                            nf.sha,
                            nf.size,
                            nf.mtime,
                            nf.facts.is_test as i64,
                            nf.facts.errors.len() as i64,
                            first_error,
                            nf.facts.exports.as_ref().map(|e| e.join("\n")),
                            nf.git.0,
                            nf.git.1,
                            nf.panicked
                        ])?;
                        tx.last_insert_rowid()
                    }
                };
                rows.insert_facts(file_id, path, nf, &mut names)?;
                changed_files.insert(file_id);
                if before.is_none() && !prev.is_some_and(|s| s.file_id.is_some()) {
                    moved.push(path.clone());
                }
                if rows.compare {
                    edited.push((file_id, before.unwrap_or_default(), resolve::partial::Iface::read(&tx, file_id)?));
                }
            }
        }
    }
    drop(works);
    let t_fts = Instant::now();
    // FTS5 flushes its buffer whenever a rowid goes backwards: insert them in order.
    rows.fts.sort_unstable_by_key(|r| r.0);
    {
        let mut ins = tx.prepare_cached(
            "INSERT INTO symbols_fts(rowid,name_tokens,qualname,path,signature,doc) VALUES(?1,?2,?3,?4,?5,?6)",
        )?;
        for (id, a, b, c, d, e) in &rows.fts {
            ins.execute(params![id, a, b, c, d, e])?;
        }
    }
    rep.ms.insert("fts", t_fts.elapsed().as_millis() as u64);
    let barrels = std::mem::take(&mut rows.barrels);
    let old_inherits = std::mem::take(&mut rows.old_inherits);
    let (edges_deleted, symbols_added) = (rows.edges_deleted, rows.symbols_added);
    let compare = rows.compare;
    edited.extend(rows.gone.drain(..).map(|(id, was)| (id, was, Default::default())));
    drop(rows);
    rep.ms.insert("write", t.elapsed().as_millis() as u64);

    if let Some(f) = &files {
        // The attributes may be others now, and with them what git stores.
        if write_dirs(&tx, repo, &paths, f.at)? {
            for t in ["files", "unmapped"] {
                tx.execute(&format!("UPDATE {t} SET git_proven=NULL WHERE git_proven IS NOT NULL"), [])?;
            }
        }
        write_git_index(&tx, f)?;
    }

    let t = Instant::now();
    let configs = crate::configs::refresh(&root, &tx, (discovered || look.is_none()).then_some(&paths[..]))?;
    let structural = configs || rep.files_removed > 0 || !changed_files.is_empty() || full;
    let edited = compare.then_some(edited);
    rep.resolve = if structural {
        resolve::run(&tx, &resolve::Change { full, changed_files, names, barrels, moved, old_inherits, edited }, &repo.root)?
    } else {
        resolve::Stats::default()
    };
    crate::configs::follow(&root, &tx, t0_ns)?;
    rep.ms.insert("resolve", t.elapsed().as_millis() as u64);
    let t = Instant::now();
    for sql in &indexes {
        tx.execute_batch(sql)?;
    }
    rep.ms.insert("btree_indexes", t.elapsed().as_millis() as u64);

    {
        let mut st = tx.prepare("SELECT reason, COUNT(*) FROM unmapped GROUP BY reason")?;
        for row in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
            let (k, v) = row?;
            rep.unmapped.insert(k, v as u64);
        }
    }
    let t = Instant::now();
    let added = (symbols_added, rep.resolve.edges_inserted as i64 - rep.resolve.edges_deleted as i64 - edges_deleted);
    write_stamp(&tx, repo, (!full).then_some(added))?;
    tx.commit()?;
    rep.ms.insert("commit", t.elapsed().as_millis() as u64);
    rep.ms.insert("total", t_all.elapsed().as_millis() as u64);
    Ok(Some(rep))
}

fn remove_path(rows: &mut FileRows, path: &str, s: &Stored, names: &mut HashSet<String>) -> Result<()> {
    if let Some(id) = s.file_id {
        if rows.compare {
            rows.gone.push((id, resolve::partial::Iface::read(rows.tx, id)?));
        }
        rows.delete_file_rows(id, names)?;
        rows.tx.prepare_cached("DELETE FROM files WHERE id=?1")?.execute([id])?;
    }
    rows.tx.prepare_cached("DELETE FROM unmapped WHERE path=?1")?.execute([path])?;
    Ok(())
}

/// Every directory holding a listed file, with its mtime: a new or removed entry changes
/// the directory's mtime, which is how the gate notices new files without listing. With them,
/// the files that say what is ignored and what is converted, even if git ignores those.
/// What was modified after the listing started is stored as 0 (re-checked next time).
/// Returns whether an attributes file may have changed.
fn write_dirs(tx: &Transaction, repo: &Repo, paths: &[String], t0_ns: i64) -> Result<bool> {
    let mut dirs: HashSet<&str> = HashSet::new();
    dirs.insert("");
    for p in paths {
        let mut s = p.as_str();
        while let Some(i) = s.rfind('/') {
            s = &s[..i];
            if !dirs.insert(s) {
                break;
            }
        }
    }
    let dirs: Vec<&str> = dirs.into_iter().collect();
    let settled = |m: i64| if is_settled(m, t0_ns) { m } else { 0 };
    let mut stats: Vec<(String, i64)> = dirs
        .par_iter()
        .flat_map_iter(|d| {
            let rules = [".gitignore", ".gitattributes"].map(|f| if d.is_empty() { f.into() } else { format!("{d}/{f}") });
            let rules = rules.map(|p| (mtime_of(&repo.root.join(&p)), p)).into_iter().filter(|r| r.0 != NO_FILE);
            let dir = (mtime_of(&repo.root.join(d)), d.to_string());
            std::iter::once(dir).chain(rules).map(|(m, p)| (p, settled(m)))
        })
        .collect();
    stats.extend(repo.info_files().iter().map(|p| (p.to_string_lossy().into_owned(), settled(mtime_of(p)))));
    let attributes = |rows: Vec<(String, i64)>| -> BTreeMap<String, i64> {
        rows.into_iter().filter(|r| r.0.ends_with("attributes")).collect()
    };
    let was = attributes(
        tx.prepare("SELECT path, mtime_ns FROM dirs")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?,
    );
    let now = attributes(stats.clone());
    // A 0 is "not known": it counts as a change.
    let moved = was != now || now.values().any(|&m| m == 0);
    tx.execute("DELETE FROM dirs", [])?;
    let mut ins = tx.prepare_cached("INSERT INTO dirs(path, mtime_ns) VALUES(?1,?2)")?;
    for (d, m) in stats {
        ins.execute(params![d, m])?;
    }
    Ok(moved)
}

pub const NO_FILE: i64 = -1;

/// File systems stamp files from a coarser clock than ours (Linux: up to a tick, ~10 ms), and
/// a network share from the server's: an mtime a little before `at` may still be after it.
const CLOCK_SLACK: i64 = 2_000_000_000;

/// Was a file last written well before `at`, so that a later write must show in its mtime?
pub fn is_settled(mtime: i64, at: i64) -> bool {
    mtime < at.saturating_sub(CLOCK_SLACK)
}

pub fn mtime_of(p: &Path) -> i64 {
    let quick = crate::quick_stat::quick_stat(p).map(|s| s.0);
    quick.or_else(|| std::fs::metadata(p).ok().map(|m| mtime_ns(&m))).unwrap_or(NO_FILE)
}

/// Git's index as it was when the files were listed: `mtime size tracked`.
fn write_git_index(conn: &rusqlite::Connection, f: &Files) -> Result<()> {
    let mtime = if is_settled(f.index.0, f.at) { f.index.0 } else { 0 };
    store::set_meta(conn, "git_index", &format!("{mtime} {} {}", f.index.1, f.tracked))
}

/// sha1 over sorted `path\0sha\n` of every indexed-language file (mapped or not).
pub fn fingerprint(conn: &rusqlite::Connection) -> Result<String> {
    let mut st = conn.prepare(
        "SELECT path, blob_sha FROM files UNION ALL SELECT path, blob_sha FROM unmapped WHERE lang IS NOT NULL ORDER BY 1",
    )?;
    let mut buf = Vec::new();
    for row in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)))? {
        let (p, s) = row?;
        buf.extend_from_slice(p.as_bytes());
        buf.push(0);
        buf.extend_from_slice(s.unwrap_or_default().as_bytes());
        buf.push(b'\n');
    }
    Ok(sha1_hex(&buf))
}

/// `added`: symbols and edges added since the last stamp (counting them all is slow).
pub fn write_stamp(tx: &rusqlite::Connection, repo: &Repo, added: Option<(i64, i64)>) -> Result<()> {
    let head = repo.head()?.unwrap_or_default();
    let count = |sql: &str| -> Result<i64> { Ok(tx.query_row(sql, [], |r| r.get(0))?) };
    let files = count("SELECT COUNT(*) FROM files")?;
    let last = store::Stamp::load(tx)?;
    let (symbols, edges) = match added {
        Some((s, e)) => (last.symbols + s, last.edges + e),
        None => (count("SELECT COUNT(*) FROM symbols")?, count("SELECT COUNT(*) FROM edges")?),
    };
    store::set_meta(tx, "head_commit", &head)?;
    store::set_meta(tx, "dirty_fingerprint", &fingerprint(tx)?)?;
    store::set_meta(tx, "indexed_at", &store::now_rfc3339())?;
    store::set_meta(tx, "tool_version", store::TOOL_VERSION)?;
    store::set_meta(tx, "schema_version", store::SCHEMA_VERSION)?;
    store::set_meta(tx, "count_files", &files.to_string())?;
    store::set_meta(tx, "count_symbols", &symbols.to_string())?;
    store::set_meta(tx, "count_edges", &edges.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn splits_identifiers() {
        assert_eq!(split_ident("loadPieces"), vec!["load", "pieces"]);
        assert_eq!(split_ident("load_pieces"), vec!["load", "pieces"]);
        assert_eq!(split_ident("HTTPServer2"), vec!["http", "server", "2"]);
    }
    #[test]
    fn reasons() {
        assert_eq!(content_reason("a.py", b"x\0y"), Some("binary"));
        assert_eq!(content_reason("a.min.js", b"x"), Some("generated"));
        assert_eq!(content_reason("a.py", b"# @generated\nx=1\n"), Some("generated"));
        let long = vec![b'a'; 5000];
        assert_eq!(content_reason("a.js", &long), Some("minified"));
        assert_eq!(content_reason("a.py", b"def f():\n    pass\n"), None);
        let bindgen = b"/* automatically generated by rust-bindgen 0.70.1 */\n";
        assert_eq!((content_reason("a.rs", bindgen), content_reason("a.py", bindgen)), (Some("generated"), None));
    }
    #[test]
    fn module_names() {
        assert_eq!(module_name("a/b/c.py"), "c");
        assert_eq!(module_name("a/b/__init__.py"), "b");
        assert_eq!(module_name("src/index.tsx"), "src");
        assert_eq!((module_name("src/a/mod.rs"), module_name("src/lib.rs")), ("a".into(), "lib".into()));
    }
}

#[cfg(test)]
mod clock_tests {
    use super::*;

    #[test]
    fn a_write_just_before_the_listing_is_not_taken_as_seen() {
        let at = 10_000_000_000;
        assert!(!is_settled(at - 10_000_000, at), "one tick of a coarse clock before");
        assert!(!is_settled(at - 1_999_999_999, at) && !is_settled(at - 2_000_000_000, at));
        assert!(is_settled(at - 2_000_000_001, at));
        assert!(!is_settled(at + 1, at) && !is_settled(0, i64::MIN));
    }
}
