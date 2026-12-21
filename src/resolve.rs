//! Global resolution, in memory (contract rules 1-4). Imports, class bases and HTTP
//! routes are re-resolved globally on every run (they are small); refs (the big table)
//! are re-resolved only where something they depend on changed, and only the edge rows
//! that differ are written.

use crate::index::kind_from_str;
use crate::model::{Lang, RefKind, SymbolKind};
use crate::mounts::{self, Includes};
use crate::paths::{normalize_path, ServeIndex};
use crate::safe_fs::Root;
use anyhow::Result;
use rayon::prelude::*;
use rusqlite::{params, Connection, Transaction};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::hash::{BuildHasherDefault, Hasher};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc as Rc2, Mutex};

pub mod partial;
mod rust;
mod rust_tree;
use partial::{Iface, Part};

/// FxHash: the resolver does millions of string-keyed lookups; SipHash is the cost there.
#[derive(Default)]
pub struct Fx(u64);
impl Hasher for Fx {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut b = [0u8; 8];
            b[..chunk.len()].copy_from_slice(chunk);
            self.0 = (self.0.rotate_left(5) ^ u64::from_le_bytes(b)).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
        }
    }
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
    fn write_usize(&mut self, i: usize) {
        self.write_u64(i as u64)
    }
}
pub type FxMap<K, V> = HashMap<K, V, BuildHasherDefault<Fx>>;
pub type FxSet<K> = HashSet<K, BuildHasherDefault<Fx>>;

pub struct Change {
    pub full: bool,
    /// Files re-extracted in this update (new or modified).
    pub changed_files: HashSet<i64>,
    /// Every name defined, imported or exported, before or after, in the changed/removed files.
    pub names: HashSet<String>,
    /// Changed/removed files that have, or had, a star import: they pass on unlisted names.
    pub barrels: HashSet<i64>,
    /// Paths added or removed.
    pub moved: Vec<String>,
    /// `(class, base)` edges the changed and removed files had.
    pub old_inherits: Vec<(i64, i64)>,
    /// What each changed file shows to the rest, before and after (a file that is new or
    /// gone shows nothing on that side). `None` when too many changed to compare.
    pub edited: Option<Vec<(i64, Iface, Iface)>>,
}

#[derive(Debug, Default, Serialize, Clone)]
pub struct Stats {
    /// Files read to resolve the change; 0 = the whole graph was loaded.
    pub partial_files: u64,
    /// Why the whole graph was loaded for an update.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub whole_because: Option<&'static str>,
    pub refs_considered: u64,
    pub refs_resolved: u64,
    pub by_confidence: BTreeMap<String, u64>,
    pub imports_total: u64,
    pub imports_resolved: u64,
    pub serve_routes: u64,
    pub http_edges: u64,
    pub edges_inserted: u64,
    pub edges_deleted: u64,
    /// Work done by the graph searches (tests hold them to a linear bound).
    pub lookup_steps: u64,
    pub member_steps: u64,
    pub mount_steps: u64,
    pub tsconfig_reads: u64,
    /// Name searches cut by a work limit: their refs may be unresolved for that reason.
    pub lookups_truncated: u64,
    /// Serve routes whose list of mount paths is incomplete (include cycle or cap).
    pub routes_truncated: u64,
    /// Calls that match more handlers than are joined to one call.
    pub http_truncated: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Conf {
    Exact,
    Alias,
    Import,
    Name,
}
impl Conf {
    pub fn as_str(self) -> &'static str {
        match self {
            Conf::Exact => "exact",
            Conf::Alias => "alias",
            Conf::Import => "import",
            Conf::Name => "name",
        }
    }
    fn parse(s: &str) -> Conf {
        match s {
            "exact" => Conf::Exact,
            "alias" => Conf::Alias,
            "import" => Conf::Import,
            _ => Conf::Name,
        }
    }
    fn worst(self, o: Conf) -> Conf {
        self.max(o)
    }
}

pub fn ref_kind_str(k: RefKind) -> &'static str {
    match k {
        RefKind::Call => "call",
        RefKind::Instantiate => "instantiate",
        RefKind::Render => "render",
        RefKind::Reference => "reference",
        RefKind::Member => "member",
    }
}

// ---------------------------------------------------------------------------------------
// Context

struct FileI {
    id: i64,
    path: String,
    lang: Lang,
    is_test: bool,
    module_sym: usize,
}

struct SymI {
    id: i64,
    file: usize,
    kind: SymbolKind,
    name: String,
    parent: Option<usize>,
    bases: Vec<String>,
    exported: bool,
    is_module: bool,
    start: i64,
}

struct ImpI {
    id: i64,
    file: usize,
    local: String,
    module: String,
    imported: Option<String>,
    level: u32,
    line: u32,
    reexport: bool,
    old_file: Option<i64>,
    old_sym: Option<i64>,
    old_conf: Option<Conf>,
    /// File of `old_sym` (partial contexts only).
    old_sym_file: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ImpRes {
    file: Option<usize>,
    sym: Option<usize>,
    conf: Conf,
}

#[derive(Clone, Debug)]
struct TsCfg {
    base_url: Option<String>,
    paths: Vec<(String, Vec<String>)>,
    paths_base: String,
}

/// Hard limits on searches over an untrusted repo. Far above real code (a 13k-file monorepo needs a
/// few million steps in all); when one is hit the lookup is a miss and is counted.
const MAX_STATES: usize = 10_000;
const MAX_TOTAL_STEPS: u64 = 500_000_000;

#[derive(Default)]
pub(crate) struct Work {
    lookup: AtomicU64,
    member: AtomicU64,
    tsconfig: u64,
    truncated: AtomicU64,
}

impl Work {
    fn exhausted(&self) -> bool {
        self.lookup.load(Relaxed) + self.member.load(Relaxed) > MAX_TOTAL_STEPS
    }
}

/// Symbol and the re-exports followed to reach it.
type Hit = Option<(usize, u32)>;

/// Results of searches, misses included. Every search starts at hop 0, so a cached miss
/// never means "too many hops from where that search happened to start".
struct Cache(Vec<Mutex<FxMap<(usize, String), Hit>>>);

impl Default for Cache {
    fn default() -> Self {
        Cache((0..64).map(|_| Mutex::new(FxMap::default())).collect())
    }
}

impl Cache {
    fn shard(&self, key: usize, name: &str) -> &Mutex<FxMap<(usize, String), Hit>> {
        &self.0[(key.wrapping_mul(31) ^ name.len() ^ name.as_bytes().last().copied().unwrap_or(0) as usize) & 63]
    }
    fn get(&self, key: usize, name: &str) -> Option<Hit> {
        self.shard(key, name).lock().ok()?.get(&(key, name.to_string())).copied()
    }
    fn put(&self, key: usize, name: &str, hit: Hit) {
        if let Ok(mut m) = self.shard(key, name).lock() {
            m.insert((key, name.to_string()), hit);
        }
    }
}

pub(crate) struct Ctx {
    files: Vec<FileI>,
    file_by_id: FxMap<i64, usize>,
    file_by_path: FxMap<String, usize>,
    all_paths: FxSet<String>,
    syms: Vec<SymI>,
    sym_by_id: FxMap<i64, usize>,
    members: FxMap<usize, FxMap<String, Vec<usize>>>,
    by_name: FxMap<String, Vec<usize>>,
    imps: Vec<ImpI>,
    binds: FxMap<usize, FxMap<String, usize>>,
    /// Files with a dotted binding (`import a.b`), and the packages it also binds (`a`).
    dotted: FxMap<usize, FxSet<String>>,
    /// Python `__all__` where there is one.
    all: FxMap<usize, FxSet<String>>,
    stars: FxMap<usize, Vec<usize>>,
    /// Import -> target file (rule 1), and what star imports open up, deduplicated:
    /// for code in the file itself, and for whoever looks a name up in it.
    targets: Vec<Option<usize>>,
    own_stars: FxMap<usize, Vec<usize>>,
    open_stars: FxMap<usize, Vec<usize>>,
    /// Every name some module could answer to: anything else is a miss without a search.
    known: FxSet<String>,
    cache: Cache,
    pub(crate) work: Work,
    py_mod: FxMap<String, Vec<usize>>,
    py_suffix: FxMap<String, Vec<usize>>,
    /// tsconfig per directory (the nearest one up from a file applies).
    ts_cfgs: FxMap<String, Rc2<TsCfg>>,
    pkgs: FxMap<String, String>,
    imp_res: Vec<Option<ImpRes>>,
    bases_res: FxMap<usize, Vec<(usize, Conf)>>,
    /// Set when only some files are in memory (see `partial`).
    part: Option<Part>,
    rust: rust::Rust,
}

fn parent_dir(p: &str) -> &str {
    p.rfind('/').map(|i| &p[..i]).unwrap_or("")
}

fn join_norm(dir: &str, rel: &str) -> String {
    let mut parts: Vec<&str> = if dir.is_empty() { Vec::new() } else { dir.split('/').collect() };
    for seg in rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

fn common_prefix_len(a: &str, b: &str) -> usize {
    a.split('/').zip(b.split('/')).take_while(|(x, y)| x == y).count()
}

/// Strip `//` and `/* */` comments and trailing commas (tsconfig is JSONC).
pub fn strip_jsonc(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    let mut in_str = false;
    while i < b.len() {
        let c = b[i];
        if in_str {
            out.push(c as char);
            if c == b'\\' && i + 1 < b.len() {
                out.push(b[i + 1] as char);
                i += 2;
                continue;
            }
            if c == b'"' {
                in_str = false;
            }
            i += 1;
        } else if c == b'"' {
            in_str = true;
            out.push('"');
            i += 1;
        } else if c == b'/' && i + 1 < b.len() && b[i + 1] == b'/' {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if c == b'/' && i + 1 < b.len() && b[i + 1] == b'*' {
            i += 2;
            while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                i += 1;
            }
            i += 2;
        } else if c == b',' {
            let mut j = i + 1;
            while j < b.len() && (b[j] as char).is_whitespace() {
                j += 1;
            }
            if j < b.len() && (b[j] == b'}' || b[j] == b']') {
                i += 1;
            } else {
                out.push(',');
                i += 1;
            }
        } else {
            out.push(c as char);
            i += 1;
        }
    }
    // Re-decode: we pushed bytes as chars; rebuild from bytes to keep UTF-8 intact.
    let bytes: Vec<u8> = out.chars().map(|c| c as u32 as u8).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Reads each config once however many others extend it.
struct TsLoader<'a> {
    root: &'a Root,
    /// `None` = unreadable, or being loaded (an `extends` cycle: that link is ignored).
    seen: FxMap<String, Option<Rc2<TsCfg>>>,
    reads: u64,
}

impl TsLoader<'_> {
    fn load(&mut self, rel: &str, depth: u32) -> Option<Rc2<TsCfg>> {
        if let Some(c) = self.seen.get(rel) {
            return c.clone();
        }
        if depth > 32 {
            return None;
        }
        self.seen.insert(rel.to_string(), None);
        let cfg = self.parse(rel, depth).map(Rc2::new);
        self.seen.insert(rel.to_string(), cfg.clone());
        cfg
    }

    fn parse(&mut self, rel: &str, depth: u32) -> Option<TsCfg> {
        self.reads += 1;
        let text = self.root.read_config(rel)?;
        let v: serde_json::Value = serde_json::from_str(&strip_jsonc(&text)).ok()?;
        let dir = parent_dir(rel).to_string();
        let mut cfg = TsCfg { base_url: None, paths: Vec::new(), paths_base: dir.clone() };
        let ext: Vec<String> = match v.get("extends") {
            Some(serde_json::Value::String(s)) => vec![s.clone()],
            Some(serde_json::Value::Array(a)) => a.iter().filter_map(|x| x.as_str().map(String::from)).collect(),
            _ => Vec::new(),
        };
        for e in ext {
            if !(e.starts_with('.') || e.starts_with('/')) {
                continue;
            }
            let mut p = join_norm(&dir, &e);
            if !p.ends_with(".json") {
                p.push_str(".json");
            }
            if let Some(parent) = self.load(&p, depth + 1) {
                if parent.base_url.is_some() {
                    cfg.base_url = parent.base_url.clone();
                }
                if !parent.paths.is_empty() {
                    cfg.paths = parent.paths.clone();
                    cfg.paths_base = parent.paths_base.clone();
                }
            }
        }
        apply_options(&mut cfg, &v, &dir);
        Some(cfg)
    }
}

fn apply_options(cfg: &mut TsCfg, v: &serde_json::Value, dir: &str) {
    if let Some(co) = v.get("compilerOptions") {
        if let Some(b) = co.get("baseUrl").and_then(|x| x.as_str()) {
            let bu = join_norm(dir, b);
            cfg.base_url = Some(bu.clone());
            cfg.paths_base = bu;
        }
        if let Some(p) = co.get("paths").and_then(|x| x.as_object()) {
            cfg.paths = p
                .iter()
                .map(|(k, v)| {
                    let t = v.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
                    (k.clone(), t)
                })
                .collect();
            if cfg.base_url.is_none() {
                cfg.paths_base = dir.to_string();
            }
        }
    }
}

/// Re-exports followed from an import to the definition (contract rule 2).
const MAX_HOPS: u32 = 5;

/// Python bases that make a class an enum, as the last part of the name.
const ENUM_BASES: [&str; 8] = ["Enum", "IntEnum", "StrEnum", "Flag", "IntFlag", "ReprEnum", "TextChoices", "IntegerChoices"];

/// What a name that is unique in the repo may be, by how it is used.
const FALLBACK: [&[SymbolKind]; 5] = [
    &[SymbolKind::Class, SymbolKind::Interface],
    &[SymbolKind::Component, SymbolKind::Function, SymbolKind::Class],
    &[SymbolKind::Function, SymbolKind::Class, SymbolKind::Component],
    &[SymbolKind::Method, SymbolKind::Function],
    &[
        SymbolKind::Function,
        SymbolKind::Class,
        SymbolKind::Component,
        SymbolKind::Method,
        SymbolKind::Interface,
        SymbolKind::TypeAlias,
        SymbolKind::Enum,
        SymbolKind::Variable,
    ],
];

const TS_EXTS: &[&str] = &[".ts", ".tsx", ".d.ts", ".js", ".jsx", ".mjs", ".cjs", ".mts", ".cts"];

impl Ctx {
    /// Every file, but no symbols or imports yet.
    fn skeleton(conn: &Connection, root: &Path) -> Result<Ctx> {
        let mut c = Ctx {
            files: Vec::new(),
            file_by_id: FxMap::default(),
            file_by_path: FxMap::default(),
            all_paths: FxSet::default(),
            syms: Vec::new(),
            sym_by_id: FxMap::default(),
            members: FxMap::default(),
            by_name: FxMap::default(),
            imps: Vec::new(),
            binds: FxMap::default(),
            dotted: FxMap::default(),
            all: FxMap::default(),
            stars: FxMap::default(),
            targets: Vec::new(),
            own_stars: FxMap::default(),
            open_stars: FxMap::default(),
            known: FxSet::default(),
            cache: Cache::default(),
            work: Work::default(),
            py_mod: FxMap::default(),
            py_suffix: FxMap::default(),
            ts_cfgs: FxMap::default(),
            pkgs: FxMap::default(),
            imp_res: Vec::new(),
            bases_res: FxMap::default(),
            part: None,
            rust: rust::Rust::default(),
        };
        {
            let mut st = conn.prepare("SELECT id, path, lang, exports, is_test FROM files ORDER BY id")?;
            let rows = st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?, r.get::<_, bool>(4)?)))?;
            for row in rows {
                let (id, path, lang, exports, is_test) = row?;
                let lang = match lang.as_str() {
                    "python" => Lang::Python,
                    "typescript" => Lang::TypeScript,
                    "tsx" => Lang::Tsx,
                    "rust" => Lang::Rust,
                    _ => Lang::JavaScript,
                };
                let i = c.files.len();
                if let (Lang::Python, Some(all)) = (lang, exports) {
                    c.all.insert(i, all.split('\n').filter(|n| !n.is_empty()).map(String::from).collect());
                }
                c.file_by_id.insert(id, i);
                c.file_by_path.insert(path.clone(), i);
                c.all_paths.insert(path.clone());
                c.files.push(FileI { id, path, lang, is_test, module_sym: usize::MAX });
            }
            let mut st = conn.prepare("SELECT path FROM unmapped")?;
            for p in st.query_map([], |r| r.get::<_, String>(0))? {
                c.all_paths.insert(p?);
            }
        }
        c.build_py_modules();
        let root = Root::new(root);
        crate::configs::set_read(conn, c.load_ts(&root))?;
        c.load_rust(conn, &root)?;
        Ok(c)
    }

    pub(crate) fn load(conn: &Connection, root: &Path) -> Result<Ctx> {
        let mut c = Ctx::skeleton(conn, root)?;
        c.read_symbols(conn, "", &[])?;
        c.read_imports(conn, "", &[])?;
        for i in 0..c.syms.len() {
            let s = &c.syms[i];
            if c.files[s.file].lang == Lang::Rust {
                c.rust.add_symbol(&s.name, s.kind, &s.bases.join("\n"), s.id, s.file);
            } else if !s.is_module && !c.is_object_key(i) {
                // Two of a kind already mean "not unique": keep the list short.
                let v = c.by_name.entry(c.syms[i].name.clone()).or_default();
                if v.iter().filter(|&&s| c.syms[s].kind == c.syms[i].kind).count() < 2 {
                    v.push(i);
                }
            }
        }
        Ok(c)
    }

    /// Add the symbols `cond` picks, in id order (the first of a name is the one it means).
    fn read_symbols(&mut self, conn: &Connection, cond: &str, args: &[i64]) -> Result<()> {
        let mut st = conn.prepare_cached(&format!(
            "SELECT id, file_id, kind, name, parent_id, bases, exported, start_line FROM symbols {cond} ORDER BY id"
        ))?;
        let rows = st.query_map(rusqlite::params_from_iter(args), |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<i64>>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, i64>(6)?,
                r.get::<_, i64>(7)?,
            ))
        })?;
        let first = self.syms.len();
        let mut parents: Vec<Option<i64>> = Vec::new();
        for row in rows {
            let (id, fid, kind, name, parent, bases, exported, start) = row?;
            let Some(&file) = self.file_by_id.get(&fid) else { continue };
            let kind = kind_from_str(&kind).unwrap_or(SymbolKind::Variable);
            let is_module = kind == SymbolKind::Module && parent.is_none();
            let i = self.syms.len();
            self.sym_by_id.insert(id, i);
            if is_module {
                self.files[file].module_sym = i;
            }
            if self.files[file].lang == Lang::Rust {
                self.rust.add_scope(file, id, i);
            }
            self.syms.push(SymI {
                id,
                file,
                kind,
                name,
                parent: None,
                bases: if bases.is_empty() { Vec::new() } else { bases.split('\n').map(String::from).collect() },
                exported: exported != 0,
                is_module,
                start,
            });
            parents.push(parent);
        }
        for (k, p) in parents.into_iter().enumerate() {
            if let Some(p) = p.and_then(|p| self.sym_by_id.get(&p).copied()) {
                let i = first + k;
                self.syms[i].parent = Some(p);
                self.members.entry(p).or_default().entry(self.syms[i].name.clone()).or_default().push(i);
            }
        }
        Ok(())
    }

    /// Add the imports `cond` picks, in id order (the last binding of a name wins).
    fn read_imports(&mut self, conn: &Connection, cond: &str, args: &[i64]) -> Result<()> {
        // The symbol's file is only read when the rest of the graph is not in memory.
        let (col, join) = if self.part.is_some() {
            ("s.file_id", "LEFT JOIN symbols s ON s.id = i.target_symbol_id")
        } else {
            ("NULL", "")
        };
        let mut st = conn.prepare_cached(&format!(
            "SELECT i.id, i.file_id, i.local, i.module, i.imported, i.level, i.line, i.reexport, i.target_file_id,
                    i.target_symbol_id, i.confidence, {col} FROM imports i {join} {cond} ORDER BY i.id"
        ))?;
        let rows = st.query_map(rusqlite::params_from_iter(args), |r| {
            Ok((
                r.get::<_, i64>(1)?,
                ImpI {
                    id: r.get(0)?,
                    file: usize::MAX,
                    local: r.get(2)?,
                    module: r.get(3)?,
                    imported: r.get(4)?,
                    level: r.get(5)?,
                    line: r.get(6)?,
                    reexport: r.get::<_, i64>(7)? != 0,
                    old_file: r.get(8)?,
                    old_sym: r.get(9)?,
                    old_conf: r.get::<_, Option<String>>(10)?.map(|c| Conf::parse(&c)),
                    old_sym_file: r.get(11)?,
                },
            ))
        })?;
        for row in rows {
            let (fid, mut im) = row?;
            let Some(&file) = self.file_by_id.get(&fid) else { continue };
            im.file = file;
            let i = self.imps.len();
            if self.files[file].lang == Lang::Rust {
                self.rust.add_import(self.files[file].module_sym, i, &im);
                self.imps.push(im);
                continue;
            }
            // `from m import *` / `export * from` spread names; `import * as ns` binds ns.
            if im.imported.as_deref() == Some("*") && matches!(im.local.as_str(), "" | "*") {
                self.stars.entry(file).or_default().push(i);
            } else if !im.local.is_empty() {
                // (`""` is a side-effect import: it binds nothing.)
                if im.imported.is_none() {
                    if let Some((pkg, _)) = im.local.split_once('.') {
                        self.dotted.entry(file).or_default().insert(pkg.to_string());
                    }
                }
                self.binds.entry(file).or_default().insert(im.local.clone(), i);
            }
            self.imps.push(im);
        }
        Ok(())
    }

    fn build_py_modules(&mut self) {
        for (i, f) in self.files.iter().enumerate() {
            if f.lang != Lang::Python {
                continue;
            }
            let path = f.path.as_str();
            let no_ext = path.strip_suffix(".py").or_else(|| path.strip_suffix(".pyi")).unwrap_or(path);
            let mut segs: Vec<&str> = no_ext.split('/').collect();
            if segs.last() == Some(&"__init__") {
                segs.pop();
            }
            // Root: walk up while the directory is a package (holds __init__.py).
            let mut dir = parent_dir(path);
            let mut depth = 0usize; // number of package dirs above the file
            while !dir.is_empty() && self.all_paths.contains(&format!("{dir}/__init__.py")) {
                depth += 1;
                dir = parent_dir(dir);
            }
            let file_is_init = no_ext.ends_with("__init__");
            let keep = if file_is_init { depth } else { depth + 1 };
            if keep > 0 && keep <= segs.len() {
                let m = segs[segs.len() - keep..].join(".");
                self.py_mod.entry(m).or_default().push(i);
            }
            for k in 1..=segs.len() {
                self.py_suffix.entry(segs[segs.len() - k..].join(".")).or_default().push(i);
            }
        }
    }

    /// Returns every tsconfig asked for, found or not.
    fn load_ts(&mut self, root: &Root) -> Vec<String> {
        let mut loader = TsLoader { root, seen: FxMap::default(), reads: 0 };
        let mut cfgs: FxMap<String, Rc2<TsCfg>> = FxMap::default();
        let mut pkgs = FxMap::default();
        // Sorted: with two candidates for one key the choice must not depend on hashing.
        let mut all: Vec<&String> = self.all_paths.iter().filter(|p| p.ends_with("config.json") || p.ends_with("package.json")).collect();
        all.sort_unstable();
        for p in all {
            let name = p.rsplit('/').next().unwrap_or(p);
            if p.contains("node_modules/") {
                continue;
            }
            if name == "tsconfig.json" || name == "jsconfig.json" {
                // jsconfig sorts first, so a tsconfig beside it wins.
                if let Some(c) = loader.load(p, 0) {
                    cfgs.insert(parent_dir(p).to_string(), c);
                }
            } else if name == "package.json" {
                if let Some(t) = root.read_config(p) {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&t) {
                        if let Some(n) = v.get("name").and_then(|x| x.as_str()) {
                            pkgs.insert(n.to_string(), parent_dir(p).to_string());
                        }
                    }
                }
            }
        }
        self.work.tsconfig = loader.reads;
        self.ts_cfgs = cfgs;
        self.pkgs = pkgs;
        loader.seen.into_keys().collect()
    }

    fn pick_nearest(&self, cands: &[usize], from: usize) -> Option<usize> {
        if cands.len() == 1 {
            return Some(cands[0]);
        }
        let fp = &self.files[from].path;
        let mut best: Option<(usize, usize)> = None;
        let mut tie = false;
        for &c in cands {
            let l = common_prefix_len(&self.files[c].path, fp);
            match best {
                None => best = Some((c, l)),
                Some((_, bl)) if l > bl => {
                    best = Some((c, l));
                    tie = false;
                }
                Some((_, bl)) if l == bl => tie = true,
                _ => {}
            }
        }
        if tie {
            None
        } else {
            best.map(|b| b.0)
        }
    }

    fn py_file(&self, p: &str) -> Option<usize> {
        for cand in [format!("{p}.py"), format!("{p}/__init__.py"), format!("{p}.pyi"), format!("{p}/__init__.pyi")] {
            if let Some(&i) = self.file_by_path.get(&cand) {
                return Some(i);
            }
        }
        None
    }

    fn ts_file(&self, p: &str) -> Option<usize> {
        if let Some(&i) = self.file_by_path.get(p) {
            return Some(i);
        }
        let stems: Vec<&str> = match p.rsplit_once('.') {
            Some((s, "js" | "jsx" | "mjs" | "cjs")) => vec![p, s],
            _ => vec![p],
        };
        for s in stems {
            for e in TS_EXTS {
                if let Some(&i) = self.file_by_path.get(&format!("{s}{e}")) {
                    return Some(i);
                }
            }
            for e in TS_EXTS {
                if let Some(&i) = self.file_by_path.get(&format!("{s}/index{e}")) {
                    return Some(i);
                }
            }
        }
        None
    }

    fn ts_cfg_of(&self, path: &str) -> Option<&TsCfg> {
        let mut dir = parent_dir(path);
        loop {
            if let Some(c) = self.ts_cfgs.get(dir) {
                return Some(c);
            }
            if dir.is_empty() {
                return None;
            }
            dir = parent_dir(dir);
        }
    }

    /// Rule 1: module string -> file.
    fn resolve_module(&self, from: usize, module: &str, level: u32) -> Option<usize> {
        let f = &self.files[from];
        if f.lang == Lang::Rust {
            return None; // `rust::rust_import`
        }
        if f.lang == Lang::Python {
            if level > 0 {
                let mut dir = parent_dir(&f.path).to_string();
                for _ in 1..level {
                    dir = parent_dir(&dir).to_string();
                }
                let rel = module.replace('.', "/");
                let p = join_norm(&dir, &rel);
                return self.py_file(&p);
            }
            if let Some(c) = self.py_mod.get(module) {
                if let Some(i) = self.pick_nearest(c, from) {
                    return Some(i);
                }
            }
            return self.py_suffix.get(module).and_then(|c| self.pick_nearest(c, from));
        }
        if module.starts_with("./") || module.starts_with("../") || module == "." || module == ".." {
            return self.ts_file(&join_norm(parent_dir(&f.path), module));
        }
        if let Some(cfg) = self.ts_cfg_of(&f.path) {
            for (pat, targets) in &cfg.paths {
                let hit = match pat.split_once('*') {
                    Some((pre, suf)) => module
                        .strip_prefix(pre)
                        .and_then(|r| r.strip_suffix(suf))
                        .map(|star| (star.to_string(), true)),
                    None => (module == pat).then(|| (String::new(), false)),
                };
                if let Some((star, has_star)) = hit {
                    for t in targets {
                        let t = if has_star { t.replacen('*', &star, 1) } else { t.clone() };
                        if let Some(i) = self.ts_file(&join_norm(&cfg.paths_base, &t)) {
                            return Some(i);
                        }
                    }
                }
            }
            if let Some(b) = &cfg.base_url {
                if let Some(i) = self.ts_file(&join_norm(b, module)) {
                    return Some(i);
                }
            }
        }
        // Workspace packages: `@scope/pkg/sub` -> <pkg dir>/sub, or its src/index.
        let (pkg, sub) = {
            let parts: Vec<&str> = module.splitn(3, '/').collect();
            if module.starts_with('@') && parts.len() >= 2 {
                (format!("{}/{}", parts[0], parts[1]), parts.get(2).map(|s| s.to_string()))
            } else {
                let mut it = module.splitn(2, '/');
                (it.next().unwrap_or("").to_string(), it.next().map(String::from))
            }
        };
        if let Some(dir) = self.pkgs.get(&pkg) {
            return match sub {
                Some(s) => self.ts_file(&join_norm(dir, &s)).or_else(|| self.ts_file(&join_norm(dir, &format!("src/{s}")))),
                None => self.ts_file(&join_norm(dir, "src/index")).or_else(|| self.ts_file(&join_norm(dir, "index"))),
            };
        }
        None
    }

    fn top(&self, file: usize, name: &str) -> Option<&Vec<usize>> {
        if !self.has(file) {
            return None;
        }
        let m = self.files[file].module_sym;
        if m == usize::MAX {
            return None;
        }
        self.members.get(&m)?.get(name)
    }

    fn default_symbol(&self, file: usize, local: &str) -> Option<(usize, Conf)> {
        if let Some(v) = self.top(file, local) {
            return Some((v[0], Conf::Alias));
        }
        let m = self.files[file].module_sym;
        let mut exported: Vec<usize> = Vec::new();
        if let Some(mem) = self.members.get(&m) {
            for v in mem.values() {
                for &s in v {
                    let k = self.syms[s].kind;
                    // `export default { … }` is a variable named `(default)`.
                    let object = k == SymbolKind::Variable && self.syms[s].name == "(default)";
                    if self.syms[s].exported
                        && (object || matches!(k, SymbolKind::Component | SymbolKind::Function | SymbolKind::Class))
                    {
                        exported.push(s);
                    }
                }
            }
        }
        if exported.len() == 1 {
            return Some((exported[0], Conf::Import));
        }
        (m != usize::MAX).then_some((m, Conf::Import))
    }

    /// Files that can see names through one of `barrels`: its importers, and theirs as long
    /// as each passes on what it imports.
    fn see_through(&self, barrels: FxSet<usize>) -> FxSet<usize> {
        let mut out = barrels;
        let mut level: Vec<usize> = out.iter().copied().collect();
        if level.is_empty() {
            return out;
        }
        let mut importers: FxMap<usize, Vec<(usize, bool)>> = FxMap::default();
        for (j, t) in self.targets.iter().enumerate() {
            if let Some(t) = t {
                let f = self.imps[j].file;
                let passes = self.files[f].lang == Lang::Python || self.imps[j].reexport;
                importers.entry(*t).or_default().push((f, passes));
            }
        }
        for _ in 0..=MAX_HOPS {
            let mut next = Vec::new();
            for &(f, passes) in level.iter().filter_map(|m| importers.get(m)).flatten() {
                if out.insert(f) && passes {
                    next.push(f);
                }
            }
            level = next;
        }
        out
    }

    fn module_of(&self, file: usize) -> Option<usize> {
        if !self.has(file) {
            return None;
        }
        let m = self.files[file].module_sym;
        (m != usize::MAX).then_some(m)
    }

    /// Does a star import of module `m` bring `name`? Python: what `__all__` lists, or the
    /// names without a leading underscore. TS: everything but the default export.
    fn star_gives(&self, m: usize, name: &str) -> bool {
        match self.all.get(&m) {
            Some(all) => all.contains(name),
            None if self.files[m].lang == Lang::Python => !name.starts_with('_'),
            None => name != "default",
        }
    }

    fn is_star(&self, j: usize) -> bool {
        self.imps[j].imported.as_deref() == Some("*") && matches!(self.imps[j].local.as_str(), "" | "*")
    }

    /// The modules the star imports of `file` open up.
    fn fan_out(&mut self, file: usize) {
        let Some(js) = self.stars.get(&file) else { return };
        let py = self.files[file].lang == Lang::Python;
        let dedup = |keep: &dyn Fn(usize) -> bool| {
            let mut seen = FxSet::default();
            let t = |j: &usize| self.targets[*j].filter(|&t| t != file);
            js.iter().filter(|j| keep(**j)).filter_map(t).filter(|t| seen.insert(*t)).collect::<Vec<usize>>()
        };
        let (own, open) = (dedup(&|_| true), dedup(&|j| py || self.imps[j].reexport));
        self.own_stars.insert(file, own);
        self.open_stars.insert(file, open);
    }

    /// Everything the searches need, resolved once: import targets, star fan-out, names.
    fn prepare_lookup(&mut self) {
        self.targets = self.imps.par_iter().map(|im| self.resolve_module(im.file, &im.module, im.level)).collect();
        for file in self.stars.keys().copied().collect::<Vec<_>>() {
            self.fan_out(file);
        }
        let mut known: FxSet<String> = self.by_name.keys().cloned().collect();
        known.extend(self.binds.values().flat_map(|b| b.keys().cloned()));
        // Submodules answer to their file or directory name.
        for f in self.files.iter().filter(|f| f.lang == Lang::Python) {
            known.extend(f.path.split('/').map(|s| s.split('.').next().unwrap_or(s).to_string()));
        }
        self.known = known;
    }

    /// A name as seen from module `file`: definitions, then bindings, then star imports,
    /// then submodules.
    fn lookup_in_module(&self, file: usize, name: &str) -> Hit {
        if let Some(v) = self.top(file, name) {
            return Some((v[0], 0));
        }
        self.search(file, &[file], false, name)
    }

    /// Breadth-first by re-export hops from `seeds` (all at hop 0): each (module, name) is
    /// expanded at its smallest hop count, so a long way round never hides a shorter one.
    /// Bindings are followed before star imports; `key` names the seeds in the cache, and
    /// `star` says they are reached by a star import.
    fn search<'a>(&'a self, key: usize, seeds: &[usize], star: bool, name: &'a str) -> Hit {
        if self.part.is_none() && !self.known.contains(name) {
            return None;
        }
        if let Some(hit) = self.cache.get(key, name) {
            return hit;
        }
        enum Item<'a> {
            Look(usize, &'a str, u32),
            Found(usize, u32),
        }
        let mut queue: VecDeque<Item<'a>> = seeds
            .iter()
            .filter(|&&m| !star || self.star_gives(m, name))
            .map(|&m| Item::Look(m, name, 0))
            .collect();
        let mut best: FxMap<(usize, &'a str), u32> = FxMap::default();
        // Star imports of modules that also bind the name: only if the binding leads nowhere.
        let mut later: VecDeque<(usize, &'a str, u32)> = VecDeque::new();
        // Submodules, the last resort: (package, name) or an import to read as one.
        let mut subs: Vec<(Result<usize, usize>, &'a str, u32)> = Vec::new();
        let (mut steps, mut cut) = (0u64, false);
        let mut hit = None;
        loop {
            let Some(item) = queue.pop_front() else {
                let Some((m, n, h)) = later.pop_front() else { break };
                let stars = self.open_stars.get(&m).map(Vec::as_slice).unwrap_or(&[]);
                steps += stars.len() as u64;
                queue.extend(stars.iter().filter(|&&t| self.star_gives(t, n)).map(|&t| Item::Look(t, n, h + 1)));
                continue;
            };
            steps += 1;
            let (m, n, h) = match item {
                Item::Found(s, h) => {
                    hit = Some((s, h));
                    break;
                }
                Item::Look(m, n, h) => (m, n, h),
            };
            if best.get(&(m, n)).is_some_and(|&b| b <= h) {
                continue;
            }
            if best.len() >= MAX_STATES || self.work.exhausted() {
                cut = true;
                break;
            }
            best.insert((m, n), h);
            if let Some(v) = self.top(m, n) {
                hit = Some((v[0], h));
                break;
            }
            let py = self.files[m].lang == Lang::Python;
            if py && self.files[m].path.ends_with("__init__.py") {
                subs.push((Ok(m), n, h));
            }
            if h == MAX_HOPS {
                continue;
            }
            let bound = self.binds.get(&m).and_then(|b| b.get(n)).copied().filter(|&j| py || self.imps[j].reexport);
            if let Some(j) = bound {
                match (self.targets[j], self.imps[j].imported.as_deref()) {
                    (Some(t), None | Some("*")) => queue.extend(self.module_of(t).map(|s| Item::Found(s, h + 1))),
                    (Some(t), Some("default")) if !py => {
                        queue.extend(self.default_symbol(t, n).map(|(s, _)| Item::Found(s, h + 1)))
                    }
                    (t, Some(orig)) => {
                        queue.extend(t.map(|t| Item::Look(t, orig, h + 1)));
                        if py {
                            subs.push((Err(j), orig, h + 1));
                        }
                    }
                    (None, None) => {}
                }
            }
            if let Some(stars) = self.open_stars.get(&m) {
                if bound.is_some() {
                    later.push_back((m, n, h));
                } else {
                    steps += stars.len() as u64;
                    let new = |t: &&usize| best.get(&(**t, n)).is_none_or(|&b| b > h + 1) && self.star_gives(**t, n);
                    queue.extend(stars.iter().filter(new).map(|&t| Item::Look(t, n, h + 1)));
                }
            }
        }
        if hit.is_none() && !cut {
            hit = subs.into_iter().find_map(|(at, n, h)| {
                let file = match at {
                    Ok(pkg) => self.py_file(&join_norm(parent_dir(&self.files[pkg].path), n)),
                    Err(j) => self.import_as_submodule(j, n),
                };
                Some((self.module_of(file?)?, h))
            });
        }
        self.work.lookup.fetch_add(steps, Relaxed);
        if cut {
            self.work.truncated.fetch_add(1, Relaxed);
        }
        self.cache.put(key, name, hit);
        hit
    }

    /// `from a.b import n` where `n` is not a name of `a.b` but the module `a.b.n`.
    fn import_as_submodule(&self, j: usize, n: &str) -> Option<usize> {
        let im = &self.imps[j];
        let m = if im.module.is_empty() { n.to_string() } else { format!("{}.{n}", im.module) };
        self.resolve_module(im.file, &m, im.level)
    }

    fn compute_import(&self, i: usize) -> ImpRes {
        let im = &self.imps[i];
        if self.files[im.file].lang == Lang::Rust {
            return self.rust_import(i);
        }
        let target = self.targets[i];
        let py = self.files[im.file].lang == Lang::Python;
        let res = |file, sym, conf| ImpRes { file, sym, conf };
        match im.imported.as_deref() {
            Some("*") if self.is_star(i) => res(target, None, Conf::Import),
            None | Some("*") => res(target, target.and_then(|t| self.module_of(t)), Conf::Exact),
            Some("default") if !py => match target.and_then(|t| self.default_symbol(t, &im.local)) {
                Some((s, c)) => res(target, Some(s), c),
                None => res(target, None, Conf::Import),
            },
            Some(n) => {
                let named = if n == im.local { Conf::Exact } else { Conf::Alias };
                if let Some((s, hops)) = target.and_then(|t| self.lookup_in_module(t, n)) {
                    return res(target, Some(s), if hops > 0 { Conf::Alias } else { named });
                }
                match py.then(|| self.import_as_submodule(i, n)).flatten() {
                    Some(f) => res(Some(f), self.module_of(f), named),
                    None => res(target, None, Conf::Import),
                }
            }
        }
    }

    fn resolve_all_imports(&mut self) {
        self.prepare_lookup();
        self.imp_res = (0..self.imps.len()).into_par_iter().map(|i| Some(self.compute_import(i))).collect();
    }

    /// Member `name` of class `cls`, then of its bases, left to right and depth first. Each
    /// class is visited once, so diamonds and cycles cost nothing extra.
    fn member(&self, cls: usize, name: &str) -> Option<usize> {
        let own = |c: usize| self.members.get(&c).and_then(|m| m.get(name)).map(|v| v[0]);
        if let Some(s) = own(cls) {
            return Some(s);
        }
        if !self.has_bases(cls) || (self.part.is_none() && !self.by_name.contains_key(name) && !self.rust.has_name(name)) {
            return None;
        }
        // Keys past the files are free: files + files (star seeds) + symbols.
        let key = 2 * self.files.len() + cls;
        if let Some(hit) = self.cache.get(key, name) {
            return hit.map(|h| h.0);
        }
        let mut seen: FxSet<usize> = FxSet::default();
        let mut stack = vec![cls];
        let (mut steps, mut hit, mut cut) = (0u64, None, false);
        while let Some(c) = stack.pop() {
            steps += 1;
            if !seen.insert(c) {
                continue;
            }
            if seen.len() > MAX_STATES || self.work.exhausted() {
                cut = true;
                break;
            }
            hit = own(c);
            if hit.is_some() {
                break;
            }
            if !self.has_bases(c) {
                continue;
            }
            let bases = self.bases_res.get(&c).map(Vec::as_slice).unwrap_or(&[]);
            steps += bases.len() as u64;
            stack.extend(bases.iter().rev().map(|b| b.0).filter(|b| !seen.contains(b)));
        }
        self.work.member.fetch_add(steps, Relaxed);
        if cut {
            self.work.truncated.fetch_add(1, Relaxed);
        }
        self.cache.put(key, name, hit.map(|s| (s, 0)));
        hit
    }

    fn enclosing_class(&self, mut s: Option<usize>) -> Option<usize> {
        while let Some(i) = s {
            if matches!(self.syms[i].kind, SymbolKind::Class | SymbolKind::Interface) {
                return Some(i);
            }
            s = self.syms[i].parent;
        }
        None
    }

    /// Bare-name lookup through enclosing scopes (class bodies are scopes only for code
    /// written directly in them), then module level.
    fn scope_lookup(&self, file: usize, from: Option<usize>, name: &str) -> Option<usize> {
        let mut s = from;
        let mut first = true;
        // In a method of an object literal (and the objects around it), the other keys are not names.
        let mut in_object = false;
        while let Some(i) = s {
            let sym = &self.syms[i];
            if sym.is_module {
                break;
            }
            let var_parent = sym.parent.is_some_and(|p| self.syms[p].kind == SymbolKind::Variable);
            in_object = (in_object && sym.kind == SymbolKind::Variable) || (sym.kind == SymbolKind::Method && var_parent);
            let is_class = matches!(sym.kind, SymbolKind::Class | SymbolKind::Interface) || (in_object && !first);
            if !is_class || first {
                if let Some(v) = self.members.get(&i).and_then(|m| m.get(name)) {
                    return Some(v[0]);
                }
            }
            first = false;
            s = sym.parent;
        }
        self.top(file, name).map(|v| v[0])
    }

    fn unique_global(&self, name: &str, kinds: &[SymbolKind]) -> Option<usize> {
        if let Some(p) = &self.part {
            return p.unique(self, name, kinds);
        }
        let v = self.by_name.get(name)?;
        let mut hit = None;
        for &s in v {
            if kinds.contains(&self.syms[s].kind) {
                if hit.is_some() {
                    return None;
                }
                hit = Some(s);
            }
        }
        hit
    }

    /// The last resort for a ref of `file`: the only symbol of that name in the repo, if it can
    /// be what `file` means. Production code does not use tests, a language does not call
    /// another, and a function inside a function is only seen from outside in TS/JS, as part
    /// of the object it returns (`makeApi().f()`).
    fn guess(&self, file: usize, name: &str, receiver: bool, kinds: &[SymbolKind]) -> Option<(usize, Conf)> {
        let s = self.unique_global(name, kinds)?;
        let (from, to) = (&self.files[file], &self.files[self.syms[s].file]);
        let python = to.lang == Lang::Python;
        let seen = self.syms[s].file == file
            || (from.is_test || !to.is_test)
                && (from.lang == Lang::Python) == python
                && ((receiver && !python) || !self.is_local(s));
        seen.then_some((s, Conf::Name))
    }

    /// Is `s` defined inside a function?
    fn is_local(&self, s: usize) -> bool {
        std::iter::successors(self.syms[s].parent, |&p| self.syms[p].parent).any(|p| is_function(self.syms[p].kind))
    }

    fn bind(&self, file: usize, name: &str) -> Option<ImpRes> {
        if !self.has(file) {
            return None;
        }
        self.imported(*self.binds.get(&file)?.get(name)?)
    }

    /// What import `j` brings.
    fn imported(&self, j: usize) -> Option<ImpRes> {
        match &self.part {
            None => self.imp_res[j],
            Some(p) => p.imported(self, j),
        }
    }

    /// Is `name` (or the start of a dotted name) imported from outside the repo? Then no
    /// symbol here is what it means, however unique its name: `json.loads` is not ours.
    /// An import that looks internal but was not found (relative, or a tsconfig alias) is
    /// not outside: the unique-name fallback may still help there.
    fn outside(&self, file: usize, segs: &[&str]) -> bool {
        let Some(binds) = self.binds.get(&file) else { return false };
        let bound = binds.get(segs[0]).copied().or_else(|| {
            let dotted = self.dotted.get(&file)?;
            dotted.contains(segs[0]).then(|| (2..=segs.len()).rev().find_map(|k| binds.get(&segs[..k].join(".")).copied()))?
        });
        let Some(j) = bound else { return false };
        let im = &self.imps[j];
        self.targets[j].is_none()
            && self.imported(j).is_none_or(|r| r.sym.is_none())
            && im.level == 0
            && !im.module.starts_with(['.', '/'])
            && !self.is_ts_alias(file, &im.module)
    }

    fn is_ts_alias(&self, file: usize, module: &str) -> bool {
        self.files[file].lang != Lang::Python
            && self.ts_cfg_of(&self.files[file].path).is_some_and(|cfg| {
                cfg.paths.iter().any(|(pat, _)| {
                    let pre = pat.split('*').next().unwrap_or("");
                    !pre.is_empty() && module.starts_with(pre)
                })
            })
    }

    /// A function at a key of an object literal: found through its object, never by its name
    /// alone (`format`, `get`, `threads` are keys of a hundred objects).
    fn is_object_key(&self, i: usize) -> bool {
        self.syms[i].kind == SymbolKind::Method && self.syms[i].parent.is_some_and(|p| self.syms[p].kind == SymbolKind::Variable)
    }

    /// Rule 2 for one ref.
    fn resolve_ref(&self, file: usize, from: Option<usize>, name: &str, receiver: Option<&str>, kind: &str) -> Option<(usize, Conf)> {
        if self.files[file].lang == Lang::Rust {
            return self.rust_ref(file, from, name, receiver, kind);
        }
        if kind == "member" {
            // `Color.RED` reads `Color`, but only an enum is read that way.
            let hit = self.resolve_as(file, from, name, receiver, &[SymbolKind::Class, SymbolKind::Enum])?;
            return (self.is_enum(hit.0) && Some(hit.0) != from).then_some(hit);
        }
        let fallback_kinds = FALLBACK[match (kind, receiver.is_some()) {
            ("instantiate" | "inherits", _) => 0,
            ("render", _) => 1,
            ("call", false) => 2,
            ("call", true) => 3,
            _ => 4,
        }];
        self.resolve_as(file, from, name, receiver, fallback_kinds)
    }

    fn is_enum(&self, s: usize) -> bool {
        let sym = &self.syms[s];
        sym.kind == SymbolKind::Enum
            || (sym.kind == SymbolKind::Class
                && sym.bases.iter().filter_map(|b| base_name(b)).any(|b| ENUM_BASES.contains(&b.rsplit('.').next().unwrap_or(b))))
    }

    fn resolve_as(&self, file: usize, from: Option<usize>, name: &str, receiver: Option<&str>, fallback_kinds: &[SymbolKind]) -> Option<(usize, Conf)> {
        let Some(rcv) = receiver.filter(|r| !r.is_empty()) else {
            if let Some(r) = self.bind(file, name) {
                if let Some(s) = r.sym {
                    return Some((s, r.conf));
                }
            }
            if let Some(s) = self.scope_lookup(file, from, name) {
                return Some((s, Conf::Exact));
            }
            if let Some(stars) = self.own_stars.get(&file) {
                if let Some((s, _)) = self.search(self.files.len() + file, stars, true, name) {
                    return Some((s, Conf::Alias));
                }
            }
            if self.outside(file, &[name]) {
                return None;
            }
            return self.guess(file, name, false, fallback_kinds);
        };
        let segs: Vec<&str> = rcv.split('.').collect();
        if segs.iter().all(|s| is_ident(s)) {
            if is_self(segs[0]) {
                if segs.len() == 1 {
                    if let Some(c) = self.enclosing_class(from) {
                        if let Some(s) = self.member(c, name) {
                            return Some((s, Conf::Exact));
                        }
                    }
                }
            } else if let Some(hit) = self.resolve_dotted(file, from, &segs, name) {
                return Some(hit);
            } else if self.outside(file, &segs) {
                return None;
            }
        }
        self.guess(file, name, true, fallback_kinds)
    }

    /// `a.b.name` where `a` is a binding or a local definition: descend modules/classes.
    fn resolve_dotted(&self, file: usize, from: Option<usize>, segs: &[&str], name: &str) -> Option<(usize, Conf)> {
        #[derive(Clone, Copy)]
        enum T {
            Module(usize),
            Sym(usize),
        }
        let to_t = |s: usize| if self.syms[s].is_module { T::Module(self.syms[s].file) } else { T::Sym(s) };
        let mut conf = Conf::Exact;
        // The longest bound prefix: `import a.b` binds `a.b`, and also the package `a`.
        let dotted = self.dotted.get(&file);
        let whole = (2..=segs.len())
            .rev()
            .filter(|_| dotted.is_some())
            .find_map(|k| Some((self.bind(file, &segs[..k].join("."))?, k)))
            .and_then(|(r, k)| Some((r.sym?, r.conf, k)));
        let (mut cur, start) = if let Some((s, c, k)) = whole {
            conf = conf.worst(c);
            (to_t(s), k)
        } else if let Some(r) = self.bind(file, segs[0]) {
            conf = conf.worst(r.conf);
            (to_t(r.sym?), 1)
        } else if let Some(s) = self.scope_lookup(file, from, segs[0]) {
            (to_t(s), 1)
        } else {
            dotted.filter(|d| d.contains(segs[0]))?;
            (T::Module(self.resolve_module(file, segs[0], 0)?), 1)
        };
        let step = |t: T, seg: &str, conf: &mut Conf| -> Option<T> {
            match t {
                T::Module(m) => {
                    let (s, used) = self.lookup_in_module(m, seg)?;
                    if used > 0 {
                        *conf = conf.worst(Conf::Alias);
                    }
                    Some(to_t(s))
                }
                T::Sym(c) => self.member(c, seg).map(to_t),
            }
        };
        for seg in &segs[start..] {
            cur = step(cur, seg, &mut conf)?;
        }
        match step(cur, name, &mut conf)? {
            T::Module(m) => Some((self.files[m].module_sym, conf)),
            T::Sym(s) => Some((s, conf)),
        }
    }

    fn resolve_bases(&mut self) {
        let mut out: FxMap<usize, Vec<(usize, Conf)>> = FxMap::default();
        for i in (0..self.syms.len()).filter(|&i| !self.syms[i].bases.is_empty()) {
            let found = self.bases_of(i);
            if !found.is_empty() {
                out.insert(i, found);
            }
        }
        self.bases_res = out;
    }

    /// What tsconfigs and package.json files say, in short.
    fn ts_print(&self) -> String {
        let mut all: Vec<String> = self.ts_cfgs.iter().map(|(d, c)| format!("{d}\0{c:?}")).collect();
        all.extend(self.pkgs.iter().map(|(n, d)| format!("{n}\0{d}")));
        all.sort_unstable();
        crate::store::sha1_hex(all.join("\n").as_bytes())
    }

    fn count_work(&self, st: &mut Stats) {
        st.lookup_steps = self.work.lookup.load(Relaxed);
        st.member_steps = self.work.member.load(Relaxed);
        st.tsconfig_reads = self.work.tsconfig;
        st.lookups_truncated = self.work.truncated.load(Relaxed);
    }

    /// The base classes written on class `i`, in order. No inherited names are searched here.
    fn bases_of(&self, i: usize) -> Vec<(usize, Conf)> {
        let s = &self.syms[i];
        let hits = s.bases.iter().filter_map(|b| {
            let clean = base_name(b)?;
            let (rcv, name) = match clean.rsplit_once('.') {
                Some((r, n)) => (Some(r), n),
                None => (None, clean),
            };
            self.resolve_ref(s.file, s.parent, name, rcv, "inherits")
        });
        hits.filter(|h| h.0 != i).collect()
    }
}

fn is_function(k: SymbolKind) -> bool {
    matches!(k, SymbolKind::Function | SymbolKind::Method | SymbolKind::Component)
}

fn is_ident(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$')
}

fn is_self(s: &str) -> bool {
    matches!(s, "self" | "cls" | "this")
}

/// The dotted name in a base as written: `Generic[T]` -> `Generic`. `None`: not a base.
fn base_name(b: &str) -> Option<&str> {
    let clean = b.split(['[', '<', '(']).next().unwrap_or("").trim();
    let clean = clean.trim_start_matches("extends ").trim_start_matches("implements ").trim();
    (!clean.is_empty() && !clean.contains('=')).then_some(clean)
}

// ---------------------------------------------------------------------------------------
// Edges

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct EdgeRow {
    src: i64,
    dst: i64,
    kind: &'static str,
    line: i64,
    conf: &'static str,
    file_id: i64,
}

fn static_kind(s: &str) -> &'static str {
    match s {
        "call" => "call",
        "instantiate" => "instantiate",
        "render" => "render",
        "reference" => "reference",
        "http" => "http",
        "inherits" => "inherits",
        "imports" => "imports",
        _ => "reference",
    }
}

fn static_conf(s: &str) -> &'static str {
    match s {
        "exact" => "exact",
        "alias" => "alias",
        "import" => "import",
        _ => "name",
    }
}

impl EdgeRow {
    fn insert(&self, tx: &Transaction, st: &mut Stats) -> Result<()> {
        st.edges_inserted += 1;
        tx.prepare_cached(
            "INSERT INTO edges(src_id,dst_id,kind,line,confidence,file_id,ref_id) VALUES(?1,?2,?3,?4,?5,?6,NULL)",
        )?
        .execute(params![self.src, self.dst, self.kind, self.line, self.conf, self.file_id])?;
        Ok(())
    }

    /// Delete ONE edge like this: a file may import a symbol twice on a line.
    fn delete(&self, tx: &Transaction, st: &mut Stats) -> Result<()> {
        st.edges_deleted += tx
            .prepare_cached(
                "DELETE FROM edges WHERE rowid = (SELECT rowid FROM edges WHERE src_id=?1 AND dst_id=?2 AND kind=?3
                 AND line=?4 AND confidence=?5 AND file_id=?6 LIMIT 1)",
            )?
            .execute(params![self.src, self.dst, self.kind, self.line, self.conf, self.file_id])? as u64;
        Ok(())
    }

    fn read(tx: &Transaction, cond: &str, arg: &dyn rusqlite::ToSql) -> Result<Vec<(i64, EdgeRow)>> {
        let mut q = tx.prepare_cached(&format!("SELECT rowid, src_id, dst_id, kind, line, confidence, file_id FROM edges WHERE {cond}"))?;
        let rows = q.query_map([arg], |r| {
            Ok((
                r.get(0)?,
                EdgeRow {
                    src: r.get(1)?,
                    dst: r.get(2)?,
                    kind: static_kind(r.get_ref(3)?.as_str()?),
                    line: r.get(4)?,
                    conf: static_conf(r.get_ref(5)?.as_str()?),
                    file_id: r.get(6)?,
                },
            ))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    fn of_kind(tx: &Transaction, kind: &str) -> Result<Vec<(i64, EdgeRow)>> {
        EdgeRow::read(tx, "kind = ?1", &kind)
    }

    /// The edges to the bases of a class.
    fn of_class(tx: &Transaction, id: i64) -> Result<Vec<(i64, EdgeRow)>> {
        EdgeRow::read(tx, "src_id = ?1 AND kind = 'inherits'", &id)
    }
}

/// Replace the edges `old` with `new`, writing only the difference. Returns the file ids
/// whose edges changed.
fn diff_edges(tx: &Transaction, old: Vec<(i64, EdgeRow)>, new: Vec<EdgeRow>, st: &mut Stats) -> Result<FxSet<i64>> {
    let mut left: FxMap<EdgeRow, Vec<i64>> = FxMap::default();
    for (rowid, e) in old {
        left.entry(e).or_default().push(rowid);
    }
    let mut touched = FxSet::default();
    for e in new {
        if left.get_mut(&e).and_then(Vec::pop).is_none() {
            e.insert(tx, st)?;
            touched.insert(e.file_id);
        }
    }
    let mut del = tx.prepare_cached("DELETE FROM edges WHERE rowid=?1")?;
    for (e, rows) in left {
        for r in rows {
            del.execute([r])?;
            touched.insert(e.file_id);
            st.edges_deleted += 1;
        }
    }
    Ok(touched)
}

struct RefRow {
    id: i64,
    file_id: i64,
    from: i64,
    kind: String,
    name: String,
    receiver: Option<String>,
    line: i64,
    old: Option<(i64, i64, String)>, // (edge rowid, dst, conf)
}

impl RefRow {
    fn read(r: &rusqlite::Row) -> rusqlite::Result<RefRow> {
        let rowid: Option<i64> = r.get(7)?;
        Ok(RefRow {
            id: r.get(0)?,
            file_id: r.get(1)?,
            from: r.get::<_, Option<i64>>(2)?.unwrap_or(0),
            kind: r.get(3)?,
            name: r.get(4)?,
            receiver: r.get(5)?,
            line: r.get(6)?,
            old: match rowid {
                Some(rid) => Some((rid, r.get(8)?, r.get(9)?)),
                None => None,
            },
        })
    }

    fn resolve(&self, c: &Ctx) -> Option<(i64, Conf)> {
        let file = *c.file_by_id.get(&self.file_id)?;
        let from = c.sym_by_id.get(&self.from).copied();
        c.resolve_ref(file, from, &self.name, self.receiver.as_deref(), &self.kind).map(|(s, conf)| (c.syms[s].id, conf))
    }
}

/// Write what the refs resolve to now, where it is not what they had.
fn write_refs(tx: &Transaction, refs: &[RefRow], resolved: Vec<Option<(i64, Conf)>>, st: &mut Stats) -> Result<()> {
    #[cfg(test)]
    crate::guard::fail::resolve_point();
    let mut ins = tx.prepare_cached(
        "INSERT INTO edges(src_id,dst_id,kind,line,confidence,file_id,ref_id) VALUES(?1,?2,?3,?4,?5,?6,?7)",
    )?;
    let mut del = tx.prepare_cached("DELETE FROM edges WHERE rowid=?1")?;
    for (r, res) in refs.iter().zip(resolved) {
        if let Some((_, conf)) = res {
            st.refs_resolved += 1;
            *st.by_confidence.entry(conf.as_str().to_string()).or_default() += 1;
        }
        let new = res.map(|(d, conf)| (d, conf.as_str()));
        let old = r.old.as_ref().map(|(_, d, c)| (*d, c.as_str()));
        if new == old {
            continue;
        }
        if let Some((rowid, _, _)) = &r.old {
            del.execute([rowid])?;
            st.edges_deleted += 1;
        }
        if let Some((dst, conf)) = new {
            ins.execute(params![r.from, dst, static_kind(&r.kind), r.line, conf, r.file_id, r.id])?;
            st.edges_inserted += 1;
        }
    }
    Ok(())
}

fn set_import(tx: &Transaction, id: i64, file: Option<i64>, sym: Option<i64>, conf: Option<Conf>) -> Result<()> {
    tx.prepare_cached("UPDATE imports SET target_file_id=?2, target_symbol_id=?3, confidence=?4 WHERE id=?1")?
        .execute(params![id, file, sym, conf.map(Conf::as_str)])?;
    Ok(())
}

/// Resolve what `change` may have altered: in parts when that is enough, else with the whole
/// graph in memory.
pub fn run(tx: &Transaction, change: &Change, root: &Path) -> Result<Stats> {
    let mut st = Stats::default();
    if !change.full {
        match partial::run(tx, change, root)? {
            Ok(st) => return Ok(st),
            Err(why) => st.whole_because = Some(why),
        }
    }
    let trace = crate::fresh::tracer("resolve");
    let mut c = Ctx::load(tx, root)?;
    trace("load");
    c.resolve_all_imports();
    trace("imports");
    c.resolve_bases();
    trace("bases");

    // --- imports: target columns + `imports` edges.
    let mut dirty: FxSet<i64> = change.changed_files.iter().copied().collect();
    let mut imp_edges = Vec::new();
    let mut names: FxSet<String> = change.names.iter().cloned().collect();
    let mut barrels: FxSet<usize> = change.barrels.iter().filter_map(|id| c.file_by_id.get(id).copied()).collect();
    for (i, im) in c.imps.iter().enumerate() {
        st.imports_total += 1;
        let r = c.imp_res[i];
        let tf = r.and_then(|r| r.file).map(|f| c.files[f].id);
        let ts = r.and_then(|r| r.sym).map(|s| c.syms[s].id);
        let conf = r.filter(|r| r.sym.is_some()).map(|r| r.conf);
        if tf.is_some() {
            st.imports_resolved += 1;
        }
        if (tf, ts, conf) != (im.old_file, im.old_sym, im.old_conf) {
            set_import(tx, im.id, tf, ts, conf)?;
            dirty.insert(c.files[im.file].id);
            if c.is_star(i) {
                barrels.insert(im.file);
            } else {
                names.insert(im.local.clone());
            }
        }
        if let (Some(r), Some(s)) = (r, r.and_then(|r| r.sym)) {
            let ms = c.files[im.file].module_sym;
            if ms != usize::MAX {
                imp_edges.push(EdgeRow {
                    src: c.syms[ms].id,
                    dst: c.syms[s].id,
                    kind: "imports",
                    line: im.line as i64,
                    conf: r.conf.as_str(),
                    file_id: c.files[im.file].id,
                });
            }
        }
    }
    trace("import targets");
    dirty.extend(diff_edges(tx, EdgeRow::of_kind(tx, "imports")?, imp_edges, &mut st)?);
    trace("import edges");

    // --- inherits.
    let mut inh = Vec::new();
    for (&cls, bases) in &c.bases_res {
        for &(b, conf) in bases {
            inh.push(EdgeRow {
                src: c.syms[cls].id,
                dst: c.syms[b].id,
                kind: "inherits",
                line: c.syms[cls].start,
                conf: conf.as_str(),
                file_id: c.files[c.syms[cls].file].id,
            });
        }
    }
    let old = EdgeRow::of_kind(tx, "inherits")?;
    if !change.full {
        names.extend(partial::inherited_names(tx, &c, change, &old, &inh, &names)?);
    }
    dirty.extend(diff_edges(tx, old, inh, &mut st)?);

    // --- http routes (rule 3).
    HttpRows::read(tx, &c)?.join(&c).write(tx, &mut st)?;
    trace("http");

    // --- refs: only those whose resolution may have changed.
    if !change.full {
        dirty.extend(c.see_through(barrels).into_iter().map(|f| c.files[f].id));
        dirty.extend(c.rust_files());
    }
    let refs = load_refs(tx, change, &names, &dirty)?;
    st.refs_considered = refs.len() as u64;
    trace("load refs");
    let resolved: Vec<Option<(i64, Conf)>> = refs.par_iter().map(|r| r.resolve(&c)).collect();
    write_refs(tx, &refs, resolved, &mut st)?;
    trace("refs");
    c.count_work(&mut st);
    crate::store::set_meta(tx, "http_truncated", &st.http_truncated.to_string())?;
    crate::store::set_meta(tx, "lookups_truncated", &st.lookups_truncated.to_string())?;
    crate::store::set_meta(tx, "ts_config", &c.ts_print())?;
    crate::store::set_meta(tx, "rust_tree", &c.rust_print())?;
    Ok(st)
}

fn load_refs(tx: &Transaction, change: &Change, names: &FxSet<String>, dirty: &FxSet<i64>) -> Result<Vec<RefRow>> {
    let mut out = Vec::new();
    if change.full {
        // No ref has an edge yet: skip the join.
        let mut q = tx.prepare(
            "SELECT id, file_id, from_symbol_id, kind, name, receiver, line, NULL, NULL, NULL FROM refs",
        )?;
        for row in q.query_map([], RefRow::read)? {
            out.push(row?);
        }
        return Ok(out);
    }
    partial::fill(tx, "part_names", names)?;
    partial::fill(tx, "part_files", dirty)?;
    partial::fill(tx, "part_dotted", partial::dotted_receivers(tx, |r| partial::mentions(names, r))?)?;
    // A module that appears or goes may be what a plain receiver (`pkg.f()`) means.
    let modules: FxSet<&str> = change.moved.iter().flat_map(|p| p.split('/')).map(|s| s.split('.').next().unwrap_or(s)).collect();
    let plain = if modules.is_empty() { "" } else { "OR r.receiver IN (SELECT v FROM part_modules)" };
    partial::fill(tx, "part_modules", modules)?;
    let mut q = tx.prepare(&format!(
        "SELECT r.id, r.file_id, r.from_symbol_id, r.kind, r.name, r.receiver, r.line, e.rowid, e.dst_id, e.confidence
         FROM refs r LEFT JOIN edges e ON e.ref_id = r.id
         WHERE r.file_id IN (SELECT v FROM part_files) OR r.name IN (SELECT v FROM part_names)
            OR (instr(r.receiver, '.') > 0 AND r.receiver IN (SELECT v FROM part_dotted)) {plain}"
    ))?;
    for row in q.query_map([], RefRow::read)? {
        out.push(row?);
    }
    Ok(out)
}

struct RouteRow {
    id: i64,
    file: usize,
    side: String,
    method: String,
    path_raw: String,
    symbol: Option<i64>,
    router: Option<String>,
    prefix_hint: Option<String>,
    line: i64,
}

/// `ANY` is compatible with every method but `WS`: a socket is never a plain request.
pub fn method_ok(a: &str, b: &str) -> bool {
    a == b || (a == "ANY" && b != "WS") || (b == "ANY" && a != "WS")
}

/// Routes and router wiring as stored: `(file, router, included into, prefix)`.
struct HttpRows {
    routes: Vec<RouteRow>,
    routers: Vec<(usize, String, Option<String>, Option<String>)>,
}

/// What joining them gives. Nothing is written until `write`.
#[derive(Default)]
struct HttpOut {
    edges: Vec<EdgeRow>,
    paths: Vec<(i64, String)>,
    truncated: Vec<i64>,
    serve_routes: u64,
    calls_cut: u64,
    mount_steps: u64,
}

impl HttpRows {
    fn read(tx: &Transaction, c: &Ctx) -> Result<HttpRows> {
        let mut out = HttpRows { routes: Vec::new(), routers: Vec::new() };
        let mut q = tx.prepare_cached("SELECT id, file_id, side, method, path_raw, symbol_id, router, prefix_hint, line FROM routes")?;
        let rows = q.query_map([], |r| {
            Ok((
                r.get::<_, i64>(1)?,
                RouteRow {
                    id: r.get(0)?,
                    file: usize::MAX,
                    side: r.get(2)?,
                    method: r.get(3)?,
                    path_raw: r.get(4)?,
                    symbol: r.get(5)?,
                    router: r.get(6)?,
                    prefix_hint: r.get(7)?,
                    line: r.get(8)?,
                },
            ))
        })?;
        for row in rows {
            let (fid, route) = row?;
            if let Some(&file) = c.file_by_id.get(&fid) {
                out.routes.push(RouteRow { file, ..route });
            }
        }
        let mut q = tx.prepare_cached("SELECT file_id, router, included_into, prefix FROM routers ORDER BY rowid")?;
        let rows = q.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        for row in rows {
            let (fid, router, into, prefix) = row?;
            if let Some(&file) = c.file_by_id.get(&fid) {
                out.routers.push((file, router, into, prefix));
            }
        }
        Ok(out)
    }

    /// The files whose imports say what a router expression names.
    fn routed_files(&self) -> std::collections::BTreeSet<usize> {
        let served = self.routes.iter().filter(|r| r.side == "serve" && r.router.is_some()).map(|r| r.file);
        self.routers.iter().map(|r| r.0).chain(served).collect()
    }

    /// Routers, prefixes (transitive), normalisation, call -> serve joining.
    fn join(&self, c: &Ctx) -> HttpOut {
        let mut out = HttpOut::default();
        let routes = &self.routes;
        // Router graph: node = (file, local name).
        let mut defs: FxMap<(usize, String), Option<String>> = FxMap::default();
        for (file, router, into, prefix) in &self.routers {
            if into.is_none() {
                defs.insert((*file, router.clone()), prefix.clone());
            }
        }
        let mut includes: Includes = FxMap::default();
        let mut seen_includes = FxSet::default();
        for (file, router, into, prefix) in &self.routers {
            let Some(parent) = into else { continue };
            let child = router_node(c, *file, router, &defs);
            let par = router_node(c, *file, parent, &defs);
            if seen_includes.insert((child.clone(), par.clone(), prefix.clone())) {
                includes.entry(child).or_default().push((par, prefix.clone()));
            }
        }
        let def_prefix = |n: &(usize, String)| defs.get(n).cloned().flatten();
        let mounted = mounts::compute(&includes, &def_prefix, &mut out.mount_steps);
        let mut serve: Vec<(usize, Vec<String>)> = Vec::new();
        let mut calls: Vec<(usize, String)> = Vec::new();
        for (i, r) in routes.iter().enumerate() {
            if r.side == "serve" {
                let full: Vec<String> = match &r.router {
                    Some(rt) => {
                        let node = router_node(c, r.file, rt, &defs);
                        let own = defs.get(&node).cloned().flatten().or_else(|| r.prefix_hint.clone()).unwrap_or_default();
                        let own_path = |m: &str| normalize_path(&format!("{m}/{own}/{}", r.path_raw));
                        let mut v: Vec<String> = match mounted.get(&node) {
                            Some(m) => {
                                if m.truncated {
                                    out.truncated.push(r.id);
                                }
                                m.paths.iter().map(|m| own_path(m)).collect()
                            }
                            None => vec![own_path("")], // included nowhere: a root of its own
                        };
                        v.sort();
                        v.dedup();
                        v
                    }
                    None => vec![normalize_path(&format!("{}/{}", r.prefix_hint.clone().unwrap_or_default(), r.path_raw))],
                };
                for p in &full {
                    out.paths.push((r.id, p.clone()));
                }
                serve.push((i, full));
                out.serve_routes += 1;
            } else {
                let p = normalize_path(&r.path_raw);
                out.paths.push((r.id, p.clone()));
                calls.push((i, p));
            }
        }
        let mut index = ServeIndex::default();
        for (i, ps) in &serve {
            ps.iter().for_each(|p| index.add(*i, p));
        }
        let mut seen: FxSet<(i64, i64)> = FxSet::default();
        // One edge per (caller, handler), at its first call: the row order of an update differs.
        calls.sort_by(|(a, p), (b, q)| (routes[*a].symbol, routes[*a].line, p).cmp(&(routes[*b].symbol, routes[*b].line, q)));
        for (ci, cp) in &calls {
            let call = &routes[*ci];
            let Some(src) = call.symbol else { continue };
            let (hits, cut) = index.find(cp, &|s| method_ok(&routes[s].method, &call.method));
            out.calls_cut += u64::from(cut);
            for (si, conf) in hits {
                let Some(dst) = routes[si].symbol else { continue };
                if seen.insert((src, dst)) {
                    out.edges.push(EdgeRow { src, dst, kind: "http", line: call.line, conf: conf.as_str(), file_id: c.files[call.file].id });
                }
            }
        }
        out
    }
}

impl HttpOut {
    fn write(self, tx: &Transaction, st: &mut Stats) -> Result<()> {
        st.serve_routes = self.serve_routes;
        st.routes_truncated = self.truncated.len() as u64;
        st.http_truncated = self.calls_cut;
        st.http_edges = self.edges.len() as u64;
        st.mount_steps = self.mount_steps;
        tx.execute("UPDATE routes SET truncated = 0 WHERE truncated != 0", [])?;
        let mut up = tx.prepare_cached("UPDATE routes SET truncated = 1 WHERE id = ?1")?;
        for id in &self.truncated {
            up.execute([id])?;
        }
        let mut old: FxMap<(i64, String), Vec<i64>> = FxMap::default();
        {
            let mut q = tx.prepare_cached("SELECT rowid, route_id, path_norm FROM route_paths")?;
            for row in q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))? {
                let (rowid, id, path): (i64, i64, String) = row?;
                old.entry((id, path)).or_default().push(rowid);
            }
        }
        let mut ins = tx.prepare_cached("INSERT INTO route_paths(route_id, path_norm) VALUES(?1,?2)")?;
        for key in self.paths {
            if old.get_mut(&key).and_then(Vec::pop).is_none() {
                ins.execute(params![key.0, key.1])?;
            }
        }
        let mut del = tx.prepare_cached("DELETE FROM route_paths WHERE rowid = ?1")?;
        for rowid in old.into_values().flatten() {
            del.execute([rowid])?;
        }
        diff_edges(tx, EdgeRow::of_kind(tx, "http")?, self.edges, st)?;
        Ok(())
    }
}

/// The router node a written router expression names, as seen from `file`.
fn router_node(c: &Ctx, file: usize, expr: &str, defs: &FxMap<(usize, String), Option<String>>) -> (usize, String) {
    let expr = expr.trim();
    if let Some((head, rest)) = expr.split_once('.') {
        if let Some(r) = c.bind(file, head) {
            if let Some(tf) = r.sym.filter(|&s| c.syms[s].is_module).map(|s| c.syms[s].file).or(r.file) {
                return (tf, rest.to_string());
            }
        }
        return (file, expr.to_string());
    }
    if defs.contains_key(&(file, expr.to_string())) {
        return (file, expr.to_string());
    }
    if let Some(j) = c.binds.get(&file).filter(|_| c.has(file)).and_then(|b| b.get(expr)) {
        let im = &c.imps[*j];
        let res = c.imported(*j);
        if let Some(tf) = res.and_then(|r| r.file) {
            let name = im.imported.clone().unwrap_or_else(|| expr.to_string());
            if let Some(s) = res.and_then(|r| r.sym) {
                if c.syms[s].is_module {
                    return (c.syms[s].file, "router".to_string());
                }
            }
            return (tf, name);
        }
    }
    (file, expr.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn jsonc() {
        let s = "{ // c\n \"a\": \"//x\", /* b */ \"b\": [1,2,], }";
        let v: serde_json::Value = serde_json::from_str(&strip_jsonc(s)).unwrap();
        assert_eq!(v["a"], "//x");
        assert_eq!(v["b"][1], 2);
    }
}
