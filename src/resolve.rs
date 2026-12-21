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
}

#[derive(Debug, Default, Serialize, Clone)]
pub struct Stats {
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
    }
}

// ---------------------------------------------------------------------------------------
// Context

struct FileI {
    id: i64,
    path: String,
    lang: Lang,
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ImpRes {
    file: Option<usize>,
    sym: Option<usize>,
    conf: Conf,
}

#[derive(Clone)]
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
        let text = self.root.read_to_string(rel)?;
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

const TS_EXTS: &[&str] = &[".ts", ".tsx", ".d.ts", ".js", ".jsx", ".mjs", ".cjs", ".mts", ".cts"];

impl Ctx {
    pub(crate) fn load(conn: &Connection, root: &Path) -> Result<Ctx> {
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
        };
        {
            let mut st = conn.prepare("SELECT id, path, lang, exports FROM files ORDER BY id")?;
            let rows = st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?)))?;
            for row in rows {
                let (id, path, lang, exports) = row?;
                let lang = match lang.as_str() {
                    "python" => Lang::Python,
                    "typescript" => Lang::TypeScript,
                    "tsx" => Lang::Tsx,
                    _ => Lang::JavaScript,
                };
                let i = c.files.len();
                if let (Lang::Python, Some(all)) = (lang, exports) {
                    c.all.insert(i, all.split('\n').filter(|n| !n.is_empty()).map(String::from).collect());
                }
                c.file_by_id.insert(id, i);
                c.file_by_path.insert(path.clone(), i);
                c.all_paths.insert(path.clone());
                c.files.push(FileI { id, path, lang, module_sym: usize::MAX });
            }
            let mut st = conn.prepare("SELECT path FROM unmapped")?;
            for p in st.query_map([], |r| r.get::<_, String>(0))? {
                c.all_paths.insert(p?);
            }
        }
        {
            let mut st = conn.prepare(
                "SELECT id, file_id, kind, name, parent_id, bases, exported, start_line FROM symbols",
            )?;
            let rows = st.query_map([], |r| {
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
            let mut parents: Vec<Option<i64>> = Vec::new();
            for row in rows {
                let (id, fid, kind, name, parent, bases, exported, start) = row?;
                let Some(&file) = c.file_by_id.get(&fid) else { continue };
                let kind = kind_from_str(&kind).unwrap_or(SymbolKind::Variable);
                let is_module = kind == SymbolKind::Module && parent.is_none();
                let i = c.syms.len();
                c.sym_by_id.insert(id, i);
                if is_module {
                    c.files[file].module_sym = i;
                }
                c.syms.push(SymI {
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
            for (i, p) in parents.into_iter().enumerate() {
                if let Some(p) = p.and_then(|p| c.sym_by_id.get(&p).copied()) {
                    c.syms[i].parent = Some(p);
                    c.members.entry(p).or_default().entry(c.syms[i].name.clone()).or_default().push(i);
                }
                if !c.syms[i].is_module {
                    // Two of a kind already mean "not unique": keep the list short.
                    let v = c.by_name.entry(c.syms[i].name.clone()).or_default();
                    if v.iter().filter(|&&s| c.syms[s].kind == c.syms[i].kind).count() < 2 {
                        v.push(i);
                    }
                }
            }
        }
        {
            let mut st = conn.prepare(
                "SELECT id, file_id, local, module, imported, level, line, reexport, target_file_id, target_symbol_id
                 FROM imports ORDER BY id",
            )?;
            let rows = st.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, i64>(6)?,
                    r.get::<_, i64>(7)?,
                    r.get::<_, Option<i64>>(8)?,
                    r.get::<_, Option<i64>>(9)?,
                ))
            })?;
            for row in rows {
                let (id, fid, local, module, imported, level, line, reexport, of, os) = row?;
                let Some(&file) = c.file_by_id.get(&fid) else { continue };
                let i = c.imps.len();
                // `from m import *` / `export * from` spread names; `import * as ns` binds ns.
                if imported.as_deref() == Some("*") && matches!(local.as_str(), "" | "*") {
                    c.stars.entry(file).or_default().push(i);
                } else if !local.is_empty() {
                    // (`""` is a side-effect import: it binds nothing.)
                    if imported.is_none() {
                        if let Some((pkg, _)) = local.split_once('.') {
                            c.dotted.entry(file).or_default().insert(pkg.to_string());
                        }
                    }
                    c.binds.entry(file).or_default().insert(local.clone(), i);
                }
                c.imps.push(ImpI {
                    id,
                    file,
                    local,
                    module,
                    imported,
                    level: level as u32,
                    line: line as u32,
                    reexport: reexport != 0,
                    old_file: of,
                    old_sym: os,
                });
            }
        }
        c.build_py_modules();
        c.load_ts(&Root::new(root));
        Ok(c)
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

    fn load_ts(&mut self, root: &Root) {
        let mut loader = TsLoader { root, seen: FxMap::default(), reads: 0 };
        let mut cfgs: FxMap<String, Rc2<TsCfg>> = FxMap::default();
        let mut pkgs = FxMap::default();
        // Sorted: with two candidates for one key the choice must not depend on hashing.
        let mut all: Vec<&String> = self.all_paths.iter().collect();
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
                if let Some(t) = root.read_to_string(p) {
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
                    if self.syms[s].exported
                        && matches!(k, SymbolKind::Component | SymbolKind::Function | SymbolKind::Class)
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

    /// Everything the searches need, resolved once: import targets, star fan-out, names.
    fn prepare_lookup(&mut self) {
        self.targets = self.imps.par_iter().map(|im| self.resolve_module(im.file, &im.module, im.level)).collect();
        for (&file, js) in &self.stars {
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
        if !self.known.contains(name) {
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
        if !self.bases_res.contains_key(&cls) || !self.by_name.contains_key(name) {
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
        while let Some(i) = s {
            let sym = &self.syms[i];
            if sym.is_module {
                break;
            }
            let is_class = matches!(sym.kind, SymbolKind::Class | SymbolKind::Interface);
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

    fn bind(&self, file: usize, name: &str) -> Option<ImpRes> {
        let j = *self.binds.get(&file)?.get(name)?;
        self.imp_res[j]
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
            && self.imp_res[j].is_none_or(|r| r.sym.is_none())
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

    /// Rule 2 for one ref. `kinds` = acceptable kinds for the unique-name fallback.
    fn resolve_ref(&self, file: usize, from: Option<usize>, name: &str, receiver: Option<&str>, kind: &str) -> Option<(usize, Conf)> {
        let fallback_kinds: &[SymbolKind] = match (kind, receiver.is_some()) {
            ("instantiate", _) | ("inherits", _) => &[SymbolKind::Class, SymbolKind::Interface],
            ("render", _) => &[SymbolKind::Component, SymbolKind::Function, SymbolKind::Class],
            ("call", false) => &[SymbolKind::Function, SymbolKind::Class, SymbolKind::Component],
            ("call", true) => &[SymbolKind::Method, SymbolKind::Function],
            _ => &[
                SymbolKind::Function,
                SymbolKind::Class,
                SymbolKind::Component,
                SymbolKind::Method,
                SymbolKind::Interface,
                SymbolKind::TypeAlias,
                SymbolKind::Enum,
                SymbolKind::Variable,
            ],
        };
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
            return self.unique_global(name, fallback_kinds).map(|s| (s, Conf::Name));
        };
        let segs: Vec<&str> = rcv.split('.').collect();
        let ident = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$');
        if segs.iter().all(|s| ident(s)) {
            if matches!(segs[0], "self" | "cls" | "this") {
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
        self.unique_global(name, fallback_kinds).map(|s| (s, Conf::Name))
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
        for (i, s) in self.syms.iter().enumerate() {
            if s.bases.is_empty() {
                continue;
            }
            for b in &s.bases {
                let clean: String = b
                    .split(['[', '<', '('])
                    .next()
                    .unwrap_or("")
                    .trim()
                    .trim_start_matches("extends ")
                    .trim_start_matches("implements ")
                    .trim()
                    .to_string();
                if clean.is_empty() || clean.contains('=') {
                    continue;
                }
                let (rcv, name) = match clean.rsplit_once('.') {
                    Some((r, n)) => (Some(r), n),
                    None => (None, clean.as_str()),
                };
                if let Some((t, c)) = self.resolve_ref(s.file, s.parent, name, rcv, "inherits") {
                    if t != i {
                        out.entry(i).or_default().push((t, c));
                    }
                }
            }
        }
        self.bases_res = out;
    }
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

/// Replace the edges of `kind` (global passes) with `new`, writing only the difference.
/// Returns the file ids whose edges changed.
fn diff_kind(tx: &Transaction, kind: &str, new: Vec<EdgeRow>, st: &mut Stats) -> Result<FxSet<i64>> {
    let mut old: FxMap<EdgeRow, Vec<i64>> = FxMap::default();
    {
        let mut q = tx.prepare_cached("SELECT rowid, src_id, dst_id, line, confidence, file_id FROM edges WHERE kind=?1")?;
        let rows = q.query_map([kind], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, i64>(5)?,
            ))
        })?;
        for row in rows {
            let (rowid, src, dst, line, conf, file_id) = row?;
            let e = EdgeRow { src, dst, kind: static_kind(kind), line, conf: static_conf(&conf), file_id };
            old.entry(e).or_default().push(rowid);
        }
    }
    let mut touched = FxSet::default();
    let mut ins = tx.prepare_cached(
        "INSERT INTO edges(src_id,dst_id,kind,line,confidence,file_id,ref_id) VALUES(?1,?2,?3,?4,?5,?6,NULL)",
    )?;
    for e in new {
        match old.get_mut(&e) {
            Some(v) if !v.is_empty() => {
                v.pop();
            }
            _ => {
                ins.execute(params![e.src, e.dst, e.kind, e.line, e.conf, e.file_id])?;
                touched.insert(e.file_id);
                st.edges_inserted += 1;
            }
        }
    }
    let mut del = tx.prepare_cached("DELETE FROM edges WHERE rowid=?1")?;
    for (e, rows) in old {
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

pub fn run(tx: &Transaction, change: &Change, root: &Path) -> Result<Stats> {
    let mut st = Stats::default();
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
    let mut names = change.names.clone();
    let mut barrels: FxSet<usize> = change.barrels.iter().filter_map(|id| c.file_by_id.get(id).copied()).collect();
    {
        let mut up = tx.prepare_cached("UPDATE imports SET target_file_id=?2, target_symbol_id=?3 WHERE id=?1")?;
        for (i, im) in c.imps.iter().enumerate() {
            st.imports_total += 1;
            let r = c.imp_res[i];
            let tf = r.and_then(|r| r.file).map(|f| c.files[f].id);
            let ts = r.and_then(|r| r.sym).map(|s| c.syms[s].id);
            if tf.is_some() {
                st.imports_resolved += 1;
            }
            if tf != im.old_file || ts != im.old_sym {
                up.execute(params![im.id, tf, ts])?;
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
    }
    trace("import targets");
    dirty.extend(diff_kind(tx, "imports", imp_edges, &mut st)?);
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
    dirty.extend(diff_kind(tx, "inherits", inh, &mut st)?);

    // --- http routes (rule 3).
    let http = http_pass(tx, &c, &mut st)?;
    diff_kind(tx, "http", http, &mut st)?;
    trace("http");

    // --- refs: only those whose resolution may have changed.
    if !change.full {
        dirty.extend(c.see_through(barrels).into_iter().map(|f| c.files[f].id));
    }
    let refs = load_refs(tx, change.full, &names, &dirty)?;
    st.refs_considered = refs.len() as u64;
    trace("load refs");
    let resolved: Vec<Option<(i64, Conf)>> = refs
        .par_iter()
        .map(|r| {
            let file = *c.file_by_id.get(&r.file_id)?;
            let from = c.sym_by_id.get(&r.from).copied();
            c.resolve_ref(file, from, &r.name, r.receiver.as_deref(), &r.kind).map(|(s, conf)| (c.syms[s].id, conf))
        })
        .collect();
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
            ins.execute(params![r.from, dst, r.kind, r.line, conf, r.file_id, r.id])?;
            st.edges_inserted += 1;
        }
    }
    trace("refs");
    st.lookup_steps = c.work.lookup.load(Relaxed);
    st.member_steps = c.work.member.load(Relaxed);
    st.tsconfig_reads = c.work.tsconfig;
    st.lookups_truncated = c.work.truncated.load(Relaxed);
    crate::store::set_meta(tx, "http_truncated", &st.http_truncated.to_string())?;
    crate::store::set_meta(tx, "lookups_truncated", &st.lookups_truncated.to_string())?;
    Ok(st)
}

fn load_refs(tx: &Transaction, full: bool, names: &HashSet<String>, dirty: &FxSet<i64>) -> Result<Vec<RefRow>> {
    let map = |r: &rusqlite::Row| -> rusqlite::Result<RefRow> {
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
    };
    const COLS: &str = "SELECT r.id, r.file_id, r.from_symbol_id, r.kind, r.name, r.receiver, r.line,
                        e.rowid, e.dst_id, e.confidence FROM refs r LEFT JOIN edges e ON e.ref_id = r.id";
    let mut out = Vec::new();
    if full {
        // No ref has an edge yet: skip the join.
        let mut q = tx.prepare(
            "SELECT id, file_id, from_symbol_id, kind, name, receiver, line, NULL, NULL, NULL FROM refs",
        )?;
        for row in q.query_map([], map)? {
            out.push(row?);
        }
        return Ok(out);
    }
    tx.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS tmp_names(name TEXT PRIMARY KEY);
         CREATE TEMP TABLE IF NOT EXISTS tmp_files(id INTEGER PRIMARY KEY);
         DELETE FROM tmp_names; DELETE FROM tmp_files;",
    )?;
    {
        let mut a = tx.prepare_cached("INSERT OR IGNORE INTO tmp_names(name) VALUES(?1)")?;
        for n in names {
            a.execute([n])?;
        }
        let mut b = tx.prepare_cached("INSERT OR IGNORE INTO tmp_files(id) VALUES(?1)")?;
        for f in dirty {
            b.execute([f])?;
        }
    }
    let sql = format!(
        "{COLS} WHERE r.file_id IN (SELECT id FROM tmp_files) OR r.name IN (SELECT name FROM tmp_names)"
    );
    let mut q = tx.prepare(&sql)?;
    for row in q.query_map([], map)? {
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

pub fn method_ok(a: &str, b: &str) -> bool {
    a == b || a == "ANY" || b == "ANY"
}

/// Routers, prefixes (transitive), normalisation, call -> serve joining.
fn http_pass(tx: &Transaction, c: &Ctx, st: &mut Stats) -> Result<Vec<EdgeRow>> {
    let mut routes: Vec<RouteRow> = Vec::new();
    {
        let mut q = tx.prepare("SELECT id, file_id, side, method, path_raw, symbol_id, router, prefix_hint, line FROM routes")?;
        let rows = q.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<i64>>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, i64>(8)?,
            ))
        })?;
        for row in rows {
            let (id, fid, side, method, path_raw, symbol, router, prefix_hint, line) = row?;
            let Some(&file) = c.file_by_id.get(&fid) else { continue };
            routes.push(RouteRow { id, file, side, method, path_raw, symbol, router, prefix_hint, line });
        }
    }
    // Router graph: node = (file, local name).
    let mut defs: FxMap<(usize, String), Option<String>> = FxMap::default();
    let mut includes: Includes = FxMap::default();
    {
        let mut q = tx.prepare("SELECT file_id, router, included_into, prefix FROM routers")?;
        let rows = q.query_map([], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, Option<String>>(3)?))
        })?;
        let mut incl_raw = Vec::new();
        let mut seen_includes = FxSet::default();
        for row in rows {
            let (fid, router, into, prefix) = row?;
            let Some(&file) = c.file_by_id.get(&fid) else { continue };
            match into {
                None => {
                    defs.insert((file, router), prefix);
                }
                Some(parent) => incl_raw.push((file, router, parent, prefix)),
            }
        }
        for (file, router, parent, prefix) in incl_raw {
            let child = router_node(c, file, &router, &defs);
            let par = router_node(c, file, &parent, &defs);
            if seen_includes.insert((child.clone(), par.clone(), prefix.clone())) {
                includes.entry(child).or_default().push((par, prefix));
            }
        }
    }
    let def_prefix = |n: &(usize, String)| defs.get(n).cloned().flatten();
    let mounted = mounts::compute(&includes, &def_prefix, &mut st.mount_steps);
    let mut truncated: Vec<i64> = Vec::new();
    let mut serve: Vec<(usize, Vec<String>)> = Vec::new();
    let mut calls: Vec<(usize, String)> = Vec::new();
    let mut paths_rows: Vec<(i64, String)> = Vec::new();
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
                                truncated.push(r.id);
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
                paths_rows.push((r.id, p.clone()));
            }
            serve.push((i, full));
            st.serve_routes += 1;
        } else {
            let p = normalize_path(&r.path_raw);
            paths_rows.push((r.id, p.clone()));
            calls.push((i, p));
        }
    }
    st.routes_truncated = truncated.len() as u64;
    tx.execute("UPDATE routes SET truncated = 0 WHERE truncated != 0", [])?;
    {
        let mut up = tx.prepare_cached("UPDATE routes SET truncated = 1 WHERE id = ?1")?;
        for id in &truncated {
            up.execute([id])?;
        }
    }
    tx.execute("DELETE FROM route_paths", [])?;
    #[cfg(test)]
    crate::guard::fail::resolve_point();
    {
        let mut ins = tx.prepare_cached("INSERT INTO route_paths(route_id, path_norm) VALUES(?1,?2)")?;
        for (id, p) in &paths_rows {
            ins.execute(params![id, p])?;
        }
    }
    let mut index = ServeIndex::default();
    for (i, ps) in &serve {
        ps.iter().for_each(|p| index.add(*i, p));
    }
    let mut edges = Vec::new();
    let mut seen: FxSet<(i64, i64)> = FxSet::default();
    // One edge per (caller, handler), at its first call: the row order of an update differs.
    calls.sort_by(|(a, p), (b, q)| (routes[*a].symbol, routes[*a].line, p).cmp(&(routes[*b].symbol, routes[*b].line, q)));
    for (ci, cp) in &calls {
        let call = &routes[*ci];
        let Some(src) = call.symbol else { continue };
        let (hits, cut) = index.find(cp, &|s| method_ok(&routes[s].method, &call.method));
        st.http_truncated += u64::from(cut);
        for (si, conf) in hits {
            let Some(dst) = routes[si].symbol else { continue };
            if seen.insert((src, dst)) {
                edges.push(EdgeRow {
                    src,
                    dst,
                    kind: "http",
                    line: call.line,
                    conf: conf.as_str(),
                    file_id: c.files[call.file].id,
                });
                st.http_edges += 1;
            }
        }
    }
    Ok(edges)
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
    if let Some(j) = c.binds.get(&file).and_then(|b| b.get(expr)) {
        let im = &c.imps[*j];
        if let Some(tf) = c.imp_res[*j].and_then(|r| r.file) {
            let name = im.imported.clone().unwrap_or_else(|| expr.to_string());
            if let Some(s) = c.imp_res[*j].and_then(|r| r.sym) {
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
