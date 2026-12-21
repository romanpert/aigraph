//! Resolution after an edit, with only the files it can reach in memory.
//!
//! The searches are the ones in the parent module: here they run on a context that starts
//! empty. A search that needs a file (or a name, or the bases of a class) that is not in
//! memory notes it and gives up; the note is read, the file loaded, and the search repeated,
//! until one runs with nothing missing. So there is one set of rules, not two.
//!
//! What else an edit can change is worked out by NAME: `names` holds every name whose meaning
//! may differ, and grows until it is closed over imports (`import x as y`) and inheritance.
//! It may hold too many names, never too few. A file that is new or gone matters to the
//! imports whose module names it (`Moved`). Past the limits below, and where a path changes
//! what other paths mean (`__init__.py`, `index.ts`), `run` declines and the parent resolves
//! with everything loaded.
//! `tests/engine_differential.rs` holds both to the graph of a full index.

use super::*;
use std::collections::BTreeSet;

const MAX_FILES: usize = 6_000;
const MAX_IMPORTS: usize = 40_000;
const MAX_REFS: usize = 60_000;
const TOO_MANY_FILES: &str = "it reaches too many files";

// ---------------------------------------------------------------------------------------
// What a file shows

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct Sym {
    id: i64,
    kind: String,
    name: String,
    parent: Option<i64>,
    bases: String,
    exported: bool,
    /// Inside a function, at any depth: a guess by name may not reach it.
    local: bool,
}

/// Everything about a file that the rest of the graph, or its own global edges, depend on.
#[derive(Debug, Clone, Default)]
pub struct Iface {
    exports: Option<String>,
    rust: bool,
    syms: BTreeSet<Sym>,
    /// `(local, "module, imported, level, reexport")`, in file order.
    imports: Vec<(String, String)>,
    star: Vec<String>,
    routed: bool,
    is_test: bool,
    inherits: Vec<(i64, i64)>,
}

impl Iface {
    pub fn read(tx: &Transaction, file_id: i64) -> Result<Iface> {
        let (exports, is_test, rust) = tx
            .prepare_cached("SELECT exports, is_test, lang = 'rust' FROM files WHERE id=?1")?
            .query_row([file_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        let mut f = Iface { exports, is_test, rust, ..Default::default() };
        let mut st = tx.prepare_cached("SELECT id, kind, name, parent_id, bases, exported FROM symbols WHERE file_id=?1")?;
        let rows = st.query_map([file_id], |r| {
            Ok(Sym { id: r.get(0)?, kind: r.get(1)?, name: r.get(2)?, parent: r.get(3)?, bases: r.get(4)?, exported: r.get(5)?, local: false })
        })?;
        let mut syms = rows.collect::<rusqlite::Result<Vec<Sym>>>()?;
        let up: FxMap<i64, (Option<i64>, bool)> =
            syms.iter().map(|s| (s.id, (s.parent, kind_from_str(&s.kind).is_some_and(is_function)))).collect();
        for s in &mut syms {
            let above = std::iter::successors(s.parent, |p| up.get(p)?.0);
            s.local = above.into_iter().any(|p| up.get(&p).is_some_and(|x| x.1));
        }
        f.syms.extend(syms);
        let mut st = tx.prepare_cached(
            "SELECT local, module, imported, level, reexport FROM imports WHERE file_id=?1 ORDER BY id",
        )?;
        let rows = st.query_map([file_id], |r| {
            let (local, module, what) = (r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?);
            let star = what.as_deref() == Some("*") && matches!(local.as_str(), "" | "*");
            Ok((star, local, format!("{module}\0{what:?}\0{}\0{}", r.get::<_, i64>(3)?, r.get::<_, i64>(4)?)))
        })?;
        for row in rows {
            let (star, local, what) = row?;
            if star {
                f.star.push(what);
            } else {
                f.imports.push((local, what));
            }
        }
        f.routed = tx
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM routes WHERE file_id=?1) OR EXISTS(SELECT 1 FROM routers WHERE file_id=?1)")?
            .query_row([file_id], |r| r.get(0))?;
        let mut st = tx.prepare_cached("SELECT src_id, dst_id FROM edges WHERE file_id=?1 AND kind='inherits'")?;
        for e in st.query_map([file_id], |r| Ok((r.get(0)?, r.get(1)?)))? {
            f.inherits.push(e?);
        }
        Ok(f)
    }

    /// Names of its symbols: what a file that is new or gone changes by itself. What it
    /// passes on is only seen through imports that name it.
    fn symbol_names(&self) -> impl Iterator<Item = String> + '_ {
        self.syms.iter().map(|s| s.name.clone())
    }

    /// Names that may mean something else after the edit; `None` = any name may.
    fn changed_names(&self, new: &Iface) -> Option<FxSet<String>> {
        if self.star != new.star || self.exports.is_some() != new.exports.is_some() {
            return None;
        }
        let mut out: FxSet<String> = self.syms.symmetric_difference(&new.syms).map(|s| s.name.clone()).collect();
        if self.is_test != new.is_test {
            out.extend(self.symbol_names().chain(new.symbol_names()));
        }
        let list = |e: &Option<String>| e.iter().flat_map(|e| e.split('\n')).map(String::from).collect::<FxSet<_>>();
        out.extend(list(&self.exports).symmetric_difference(&list(&new.exports)).cloned());
        let binds = |f: &Iface| {
            let mut m: FxMap<String, Vec<String>> = FxMap::default();
            for (l, w) in &f.imports {
                m.entry(l.clone()).or_default().push(w.clone());
            }
            m
        };
        let (a, b) = (binds(self), binds(new));
        out.extend(a.iter().filter(|(l, w)| b.get(*l) != Some(w)).map(|(l, _)| l.clone()));
        out.extend(b.keys().filter(|l| !a.contains_key(*l)).cloned());
        // `import a.b` binds `a.b` and shows `a` as well.
        let heads: Vec<String> = out.iter().filter_map(|n| Some(n.split_once('.')?.0.to_string())).collect();
        out.extend(heads);
        Some(out)
    }
}

// ---------------------------------------------------------------------------------------
// Files that are new or gone

/// How imports may name the files that are new or gone.
#[derive(Default)]
struct Moved {
    /// Last part of a module or path that can mean one of them.
    stems: FxSet<String>,
    /// Absolute Python names (`c`, `b.c`, `a.b.c`), and paths without extension.
    dotted: FxSet<String>,
    paths: FxSet<String>,
    /// Files that are new, and ids of those gone.
    new: FxSet<usize>,
    gone: FxSet<i64>,
}

fn last(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

impl Moved {
    /// `None`: one of them changes what other paths mean.
    fn read(c: &Ctx, change: &Change, gone: FxSet<i64>) -> Option<Moved> {
        let mut m = Moved { gone, ..Default::default() };
        for path in &change.moved {
            if let Some(&i) = c.file_by_path.get(path) {
                m.new.insert(i);
            }
            let name = last(path);
            if let Some(bare) = path.strip_suffix(".py").or_else(|| path.strip_suffix(".pyi")) {
                // `from . import x` in a package `bare/` reads `bare.py` first.
                let inside = format!("{bare}/");
                if last(bare) == "__init__" || c.files.iter().any(|f| f.path.starts_with(&inside)) {
                    return None;
                }
                m.paths.insert(bare.to_string());
                let segs: Vec<&str> = bare.split('/').collect();
                m.dotted.extend((0..segs.len()).map(|k| segs[k..].join(".")));
                m.stems.insert(last(bare).to_string());
            }
            m.stems.insert(name.to_string());
            for bare in TS_EXTS.iter().filter_map(|e| name.strip_suffix(e)) {
                if bare == "index" {
                    return None;
                }
                m.stems.insert(bare.to_string());
                m.stems.extend(["js", "jsx", "mjs", "cjs"].map(|e| format!("{bare}.{e}")));
            }
        }
        // An alias whose target does not end as the module does hides the name.
        let hidden = |cfg: &Rc2<TsCfg>| {
            cfg.paths.iter().any(|(pat, targets)| {
                let plain = pat == "*" || pat.ends_with("/*");
                targets.iter().any(|t| match last(t) {
                    "*" => !plain,
                    l => l.contains('*') || m.stems.contains(l),
                })
            })
        };
        let ts = change.moved.iter().any(|p| Lang::from_path(p).is_some_and(|l| l != Lang::Python));
        (!ts || !c.ts_cfgs.values().any(hidden)).then_some(m)
    }

    /// Could a module written like this mean one of them?
    fn may_mean(&self, module: &str) -> bool {
        let tail = last(module);
        matches!(tail, "" | "." | "..") || self.stems.contains(tail) || module.rsplit('.').next().is_some_and(|t| self.stems.contains(t))
    }

    /// Does the module of an import mean another file now?
    fn alters(&self, c: &Ctx, file: usize, module: &str, level: u32, old_target: Option<i64>) -> bool {
        if c.files[file].lang != Lang::Python {
            return old_target.is_some_and(|t| self.gone.contains(&t))
                || c.resolve_module(file, module, level).is_some_and(|t| self.new.contains(&t));
        }
        if level == 0 {
            return self.dotted.contains(module);
        }
        let mut dir = parent_dir(&c.files[file].path);
        for _ in 1..level {
            dir = parent_dir(dir);
        }
        self.paths.contains(&join_norm(dir, &module.replace('.', "/")))
    }
}

// ---------------------------------------------------------------------------------------
// The partial context

#[derive(Default)]
struct Want {
    files: BTreeSet<usize>,
    names: BTreeSet<String>,
    bases: BTreeSet<usize>,
}

impl Want {
    fn is_empty(&self) -> bool {
        self.files.is_empty() && self.names.is_empty() && self.bases.is_empty()
    }
}

#[derive(Default)]
pub(super) struct Part {
    loaded: FxSet<usize>,
    /// Symbols of a name, at most two of each kind: `(kind, id, file)`.
    named: FxMap<String, Vec<(SymbolKind, i64, usize)>>,
    /// Files edited, and names whose meaning may have changed: imports of either are
    /// resolved again; the others stand as stored.
    edited: FxSet<usize>,
    names: FxSet<String>,
    /// Imports whose module may mean another file now.
    imports: FxSet<i64>,
    /// While bases are resolved no class has bases yet, as in a full run.
    in_bases: bool,
    want: Mutex<Want>,
}

impl Part {
    fn note(&self, f: impl FnOnce(&mut Want)) {
        f(&mut self.want.lock().unwrap_or_else(|e| e.into_inner()));
    }

    pub(super) fn want_name(&self, name: &str) {
        self.note(|w| {
            w.names.insert(name.to_string());
        });
    }

    pub(super) fn unique(&self, c: &Ctx, name: &str, kinds: &[SymbolKind]) -> Option<usize> {
        let Some(all) = self.named.get(name) else {
            self.want_name(name);
            return None;
        };
        let mut hits = all.iter().filter(|s| kinds.contains(&s.0));
        let (&(_, id, file), None) = (hits.next()?, hits.next()) else { return None };
        c.has(file).then(|| c.sym_by_id.get(&id).copied())?
    }

    fn stale(&self, c: &Ctx, j: usize) -> bool {
        let im = &c.imps[j];
        self.edited.contains(&im.file)
            || self.imports.contains(&im.id)
            || match im.imported.as_deref() {
                Some("default") if c.files[im.file].lang != Lang::Python => c.targets[j].is_some_and(|t| self.edited.contains(&t)),
                Some(n) => self.names.contains(n),
                None => false,
            }
    }

    pub(super) fn imported(&self, c: &Ctx, j: usize) -> Option<ImpRes> {
        if self.stale(c, j) {
            return Some(c.compute_import(j));
        }
        let im = &c.imps[j];
        let file = im.old_file.and_then(|f| c.file_by_id.get(&f).copied());
        let sym = im.old_sym_file.and_then(|f| c.file_by_id.get(&f).copied()).and_then(|f| {
            c.has(f).then(|| im.old_sym.and_then(|s| c.sym_by_id.get(&s).copied()))?
        });
        Some(ImpRes { file, sym, conf: im.old_conf.unwrap_or(Conf::Import) })
    }
}

/// Too much to be worth doing in parts.
struct TooMuch;

impl Ctx {
    /// Are the symbols and imports of `file` in memory? If not, that is noted.
    #[inline]
    pub(super) fn has(&self, file: usize) -> bool {
        let Some(p) = &self.part else { return true };
        let yes = p.loaded.contains(&file);
        if !yes {
            p.note(|w| {
                w.files.insert(file);
            });
        }
        yes
    }

    /// Does class `cls` have bases to search? (In parts: resolved, or noted to be.)
    #[inline]
    pub(super) fn has_bases(&self, cls: usize) -> bool {
        match &self.part {
            None => self.bases_res.contains_key(&cls),
            Some(p) if p.in_bases || self.syms[cls].bases.is_empty() => false,
            Some(p) => {
                let known = self.bases_res.get(&cls);
                if known.is_none() {
                    p.note(|w| {
                        w.bases.insert(cls);
                    });
                }
                known.is_some_and(|b| !b.is_empty())
            }
        }
    }

    fn part(&mut self) -> &mut Part {
        self.part.get_or_insert_with(Part::default)
    }

    fn take_want(&mut self) -> Want {
        std::mem::take(self.part().want.get_mut().unwrap_or_else(|e| e.into_inner()))
    }

    fn load_files(&mut self, tx: &Transaction, files: impl IntoIterator<Item = usize>) -> Result<()> {
        for f in files {
            if !self.part().loaded.insert(f) {
                continue;
            }
            let (id, first) = (self.files[f].id, self.imps.len());
            self.read_symbols(tx, "WHERE file_id = ?1", &[id])?;
            self.read_imports(tx, "WHERE i.file_id = ?1", &[id])?;
            for j in first..self.imps.len() {
                let t = self.resolve_module(f, &self.imps[j].module, self.imps[j].level);
                self.targets.push(t);
            }
            self.fan_out(f);
        }
        Ok(())
    }

    fn load_name(&mut self, tx: &Transaction, name: String) -> Result<()> {
        let mut all: Vec<(SymbolKind, i64, usize)> = Vec::new();
        {
            let mut st = tx.prepare_cached(
                "SELECT id, file_id, kind, parent_id, bases, (SELECT kind FROM symbols p WHERE p.id = symbols.parent_id)
                 FROM symbols WHERE name = ?1 ORDER BY id",
            )?;
            let mut rows = st.query([&name])?;
            while let Some(r) = rows.next()? {
                let kind = kind_from_str(&r.get::<_, String>(2)?).unwrap_or(SymbolKind::Variable);
                let is_module = kind == SymbolKind::Module && r.get::<_, Option<i64>>(3)?.is_none();
                if let Some(&file) = self.file_by_id.get(&r.get(1)?).filter(|&&f| self.files[f].lang == Lang::Rust) {
                    self.rust.add_symbol(&name, kind, r.get_ref(4)?.as_str()?, r.get(0)?, file);
                    continue;
                }
                let object_key = kind == SymbolKind::Method && r.get::<_, Option<String>>(5)?.as_deref() == Some("variable");
                if is_module || object_key || all.iter().filter(|s| s.0 == kind).count() == 2 {
                    continue;
                }
                if let Some(&file) = self.file_by_id.get(&r.get(1)?) {
                    all.push((kind, r.get(0)?, file));
                }
            }
        }
        self.rust.seen_name(&name);
        self.part().named.insert(name, all);
        Ok(())
    }

    /// Run `f` until it needs nothing that is not in memory.
    fn settle<T>(&mut self, tx: &Transaction, f: impl Fn(&Ctx) -> T) -> Result<std::result::Result<T, TooMuch>> {
        loop {
            self.cache = Cache::default(); // it may hold misses for want of a file
            let out = f(self);
            let want = self.take_want();
            if want.is_empty() {
                return Ok(Ok(out));
            }
            self.load_files(tx, want.files)?;
            for n in want.names {
                self.load_name(tx, n)?;
            }
            self.resolve_bases_of(tx, want.bases)?;
            if self.part().loaded.len() > MAX_FILES {
                return Ok(Err(TooMuch));
            }
        }
    }

    fn resolve_bases_of(&mut self, tx: &Transaction, classes: BTreeSet<usize>) -> Result<()> {
        self.part().in_bases = true;
        let mut left: Vec<usize> = classes.into_iter().filter(|c| !self.bases_res.contains_key(c)).collect();
        while !left.is_empty() {
            self.cache = Cache::default();
            let mut again = Vec::new();
            for c in left {
                let found = self.bases_of(c);
                let want = self.take_want();
                if want.is_empty() {
                    self.bases_res.insert(c, found);
                    continue;
                }
                self.load_files(tx, want.files)?;
                for n in want.names {
                    self.load_name(tx, n)?;
                }
                self.cache = Cache::default();
                again.push(c);
            }
            left = again;
        }
        self.part().in_bases = false;
        self.cache = Cache::default();
        Ok(())
    }

    fn row(&self, r: ImpRes) -> (Option<i64>, Option<i64>, Option<Conf>) {
        let sym = r.sym.map(|s| self.syms[s].id);
        (r.file.map(|f| self.files[f].id), sym, sym.map(|_| r.conf))
    }
}

// ---------------------------------------------------------------------------------------
// The update

pub(super) fn fill(tx: &Transaction, table: &str, names: impl IntoIterator<Item = impl rusqlite::ToSql>) -> Result<()> {
    tx.execute_batch(&format!("CREATE TEMP TABLE IF NOT EXISTS {table}(v PRIMARY KEY) WITHOUT ROWID; DELETE FROM {table};"))?;
    let mut st = tx.prepare_cached(&format!("INSERT OR IGNORE INTO {table}(v) VALUES(?1)"))?;
    for n in names {
        st.execute([n])?;
    }
    Ok(())
}

fn ids(tx: &Transaction, sql: &str) -> Result<Vec<(i64, i64)>> {
    let mut st = tx.prepare_cached(sql)?;
    let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Names of the members of `classes` and of all their ancestors, by the stored edges and `more`.
fn member_names(tx: &Transaction, classes: Vec<i64>, more: &FxMap<i64, Vec<i64>>) -> Result<Vec<String>> {
    let mut up = tx.prepare_cached("SELECT dst_id FROM edges WHERE src_id = ?1 AND kind = 'inherits'")?;
    let mut members = tx.prepare_cached(
        "SELECT name FROM symbols WHERE file_id = (SELECT file_id FROM symbols WHERE id = ?1) AND parent_id = ?1",
    )?;
    let (mut seen, mut left, mut out) = (FxSet::default(), classes, Vec::new());
    while let Some(c) = left.pop() {
        if !seen.insert(c) {
            continue;
        }
        left.extend(more.get(&c).into_iter().flatten());
        for b in up.query_map([c], |r| r.get::<_, i64>(0))? {
            left.push(b?);
        }
        for n in members.query_map([c], |r| r.get::<_, String>(0))? {
            out.push(n?);
        }
    }
    Ok(out)
}

/// Do any of the names in a dotted text appear in `names`?
pub(super) fn mentions(names: &FxSet<String>, dotted: &str) -> bool {
    dotted.split('.').any(|s| names.contains(s))
}

type Bases = Vec<(i64, Vec<(i64, Conf)>)>;

/// Why an edit was resolved with the whole graph instead.
type Why = &'static str;

/// Resolve an edit in parts. `Err(why)`: not possible or not worth it, nothing was written.
pub(super) fn run(tx: &Transaction, change: &Change, root: &Path) -> Result<std::result::Result<Stats, Why>> {
    let Some(edited) = change.edited.as_ref() else { return Ok(Err("many files changed")) };
    let trace = crate::fresh::tracer("partial");
    let mut c = Ctx::skeleton(tx, root)?;
    if crate::store::get_meta(tx, "ts_config")?.as_deref() != Some(&c.ts_print()) {
        return Ok(Err("a tsconfig or package.json changed")); // any module may mean another file
    }
    if crate::store::get_meta(tx, "rust_tree")?.unwrap_or_default() != c.rust_print() {
        return Ok(Err("a Rust module or a Cargo.toml changed"));
    }
    let own: FxSet<i64> = edited.iter().map(|e| e.0).collect();
    c.part().edited = own.iter().filter_map(|f| c.file_by_id.get(f).copied()).collect();
    let gone: FxSet<i64> = own.iter().filter(|f| !c.file_by_id.contains_key(f)).copied().collect();
    let Some(moved_files) = Moved::read(&c, change, gone) else { return Ok(Err("a new or gone path changes what others mean")) };
    let mut names: FxSet<String> = moved_files.stems.clone();
    for (id, old, new) in edited {
        let is_new = c.file_by_id.get(id).is_none_or(|f| moved_files.new.contains(f));
        if is_new {
            names.extend(old.symbol_names().chain(new.symbol_names()));
        } else {
            let Some(n) = old.changed_names(new) else { return Ok(Err("a star import or an export list changed")) };
            names.extend(n);
        }
    }
    trace("skeleton");
    let mut dirty: FxSet<i64> = own.iter().copied().collect();
    if !change.moved.is_empty() {
        let Some((locals, files, again)) = retargeted(tx, &c, &moved_files)? else { return Ok(Err("a star import means another file")) };
        names.extend(locals);
        dirty.extend(files);
        fill(tx, "part_imports", &again)?;
        c.part().imports = again;
        trace("modules");
    } else {
        fill(tx, "part_imports", std::iter::empty::<i64>())?;
    }

    // Bases as they were in the edited files (their edges are gone), and classes in both.
    let mut old_bases: FxMap<i64, Vec<i64>> = FxMap::default();
    let mut rewritten: FxSet<i64> = FxSet::default();
    for (_, old, new) in edited {
        for &(s, d) in &old.inherits {
            old_bases.entry(s).or_default().push(d);
        }
        let texts: FxMap<i64, &str> = old.syms.iter().map(|s| (s.id, s.bases.as_str())).collect();
        rewritten.extend(new.syms.iter().filter(|s| texts.get(&s.id).is_some_and(|b| *b != s.bases)).map(|s| s.id));
    }
    let was: FxSet<i64> = edited.iter().flat_map(|e| e.1.syms.iter().map(|s| s.id)).collect();
    let with_bases: Vec<(i64, i64, String)> = {
        let mut st = tx.prepare_cached("SELECT id, file_id, bases FROM symbols INDEXED BY symbols_bases WHERE bases <> ''")?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };

    let rust_paths = RustPaths::read(tx, edited)?;

    // Grow `names` until nothing new can change.
    let (imports, bases): (Vec<usize>, Bases) = loop {
        loop {
            let before = names.len();
            fill(tx, "part_names", &names)?;
            let Some((locals, again)) = rust_paths.through(tx, &names)? else { return Ok(Err("a star import means another module")) };
            names.extend(locals);
            c.part().imports.extend(again);
            let mut st = tx.prepare_cached("SELECT DISTINCT local FROM imports WHERE imported IN (SELECT v FROM part_names)")?;
            for l in st.query_map([], |r| r.get::<_, String>(0))? {
                names.insert(l?);
            }
            fill(tx, "part_files", &own)?;
            let mut st = tx.prepare_cached(
                "SELECT DISTINCT local FROM imports WHERE imported = 'default' AND target_file_id IN (SELECT v FROM part_files)",
            )?;
            for l in st.query_map([], |r| r.get::<_, String>(0))? {
                names.insert(l?);
            }
            names.remove("");
            if names.len() == before {
                break;
            }
        }
        c.part().names = names.clone();
        fill(tx, "part_imports", &c.part().imports)?;
        c.bases_res = FxMap::default();
        let touched = ids(
            tx,
            "SELECT file_id, id FROM imports WHERE imported IN (SELECT v FROM part_names)
             UNION SELECT file_id, id FROM imports WHERE imported = 'default' AND target_file_id IN (SELECT v FROM part_files)
             UNION SELECT file_id, id FROM imports WHERE file_id IN (SELECT v FROM part_files)
             UNION SELECT file_id, id FROM imports WHERE id IN (SELECT v FROM part_imports)",
        )?;
        if touched.len() > MAX_IMPORTS {
            return Ok(Err("it reaches too many imports"));
        }
        let files: BTreeSet<usize> = touched.iter().filter_map(|t| c.file_by_id.get(&t.0).copied()).collect();
        if files.len() > MAX_FILES {
            return Ok(Err(TOO_MANY_FILES));
        }
        c.load_files(tx, files)?;
        let again: FxSet<i64> = touched.iter().map(|t| t.1).collect();
        let imports: Vec<usize> = (0..c.imps.len()).filter(|&j| again.contains(&c.imps[j].id)).collect();
        let Ok(res) = c.settle(tx, |c| imports.iter().map(|&j| c.imported(j)).collect::<Vec<_>>())? else { return Ok(Err(TOO_MANY_FILES)) };
        let moved: FxSet<i64> = imports
            .iter()
            .zip(&res)
            .filter(|(&j, r)| r.map(|r| c.row(r)) != Some((c.imps[j].old_file, c.imps[j].old_sym, c.imps[j].old_conf)))
            .map(|(&j, _)| c.files[c.imps[j].file].id)
            .collect();
        trace("imports");

        let classes: Vec<&(i64, i64, String)> = with_bases
            .iter()
            .filter(|(_, f, b)| {
                own.contains(f) || moved.contains(f) || b.split('\n').filter_map(base_name).any(|b| mentions(&names, b))
            })
            .collect();
        let files: BTreeSet<usize> = classes.iter().filter_map(|k| c.file_by_id.get(&k.1).copied()).collect();
        if files.len() > MAX_FILES {
            return Ok(Err(TOO_MANY_FILES));
        }
        c.load_files(tx, files)?;
        let syms: BTreeSet<usize> = classes.iter().filter_map(|k| c.sym_by_id.get(&k.0).copied()).collect();
        c.resolve_bases_of(tx, syms.clone())?;
        let bases: Bases = syms
            .iter()
            .map(|s| (c.syms[*s].id, c.bases_res[s].iter().map(|&(b, conf)| (c.syms[b].id, conf)).collect()))
            .collect();
        // A class that stays but inherits something else: so do its heirs, in any file.
        let mut more = old_bases.clone();
        let mut heirs = Vec::new();
        for (k, new) in &bases {
            let mine = own.contains(&c.files[c.syms[c.sym_by_id[k]].file].id);
            let mut old: Vec<i64> = match mine {
                true => old_bases.get(k).cloned().unwrap_or_default(),
                false => {
                    let mut st = tx.prepare_cached("SELECT dst_id FROM edges WHERE src_id = ?1 AND kind = 'inherits'")?;
                    let rows = st.query_map([k], |r| r.get(0))?;
                    rows.collect::<rusqlite::Result<_>>()?
                }
            };
            let mut now: Vec<i64> = new.iter().map(|b| b.0).collect();
            more.entry(*k).or_default().extend(&now);
            // The edges do not keep the order: with two or more, a named one counts as moved.
            let swapped = now.len() > 1 && c.syms[c.sym_by_id[k]].bases.iter().filter_map(|b| base_name(b)).any(|b| mentions(&names, b));
            old.sort_unstable();
            now.sort_unstable();
            if (old != now || swapped || rewritten.contains(k)) && (!mine || was.contains(k)) {
                heirs.push(*k);
            }
        }
        // Classes of the edited files that no longer have bases are not in `bases`.
        heirs.extend(old_bases.keys().filter(|k| rewritten.contains(k)));
        let before = names.len();
        names.extend(member_names(tx, heirs, &more)?);
        if rust_paths.any() {
            // What an `impl` holds, when its type may be another now.
            let held = with_bases.iter().filter(|k| rust::owner_text(&k.2).is_some_and(|o| mentions(&names, o)));
            for (id, file, _) in held.collect::<Vec<_>>() {
                names.insert(tx.prepare_cached("SELECT name FROM symbols WHERE id = ?1")?.query_row([id], |r| r.get(0))?);
                dirty.insert(*file);
            }
        }
        trace("bases");
        if names.len() == before {
            break (imports, bases);
        }
    };

    // The refs that may resolve otherwise.
    let Ok(res) = c.settle(tx, |c| imports.iter().map(|&j| c.imported(j)).collect::<Vec<_>>())? else { return Ok(Err(TOO_MANY_FILES)) };
    for (&j, r) in imports.iter().zip(&res) {
        if r.map(|r| c.row(r)) != Some((c.imps[j].old_file, c.imps[j].old_sym, c.imps[j].old_conf)) {
            dirty.insert(c.files[c.imps[j].file].id);
        }
    }
    let heirs = with_bases.iter().map(|k| k.1).collect();
    let Some(others) = Sight::new(tx, edited, heirs)?.refs(tx, &names, &own, &dirty)? else {
        return Ok(Err("it reaches too many refs"));
    };
    fill(tx, "part_files", &dirty)?;
    fill(tx, "part_refs", &others)?;
    trace("which refs");
    let refs = {
        const COLS: &str = "SELECT r.id, r.file_id, r.from_symbol_id, r.kind, r.name, r.receiver, r.line, e.rowid, e.dst_id, e.confidence";
        let mut st = tx.prepare_cached(&format!(
            "{COLS} FROM (SELECT id FROM refs WHERE file_id IN (SELECT v FROM part_files)
                    UNION SELECT v FROM part_refs
             ) p JOIN refs r ON r.id = p.id LEFT JOIN edges e ON e.ref_id = r.id"
        ))?;
        let mut out = Vec::new();
        let mut others = 0;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let r = RefRow::read(r)?;
            others += usize::from(!own.contains(&r.file_id));
            if others > MAX_REFS {
                return Ok(Err("it reaches too many refs"));
            }
            out.push(r);
        }
        out
    };
    trace("load refs");
    let files: BTreeSet<usize> = refs.iter().filter_map(|r| c.file_by_id.get(&r.file_id).copied()).collect();
    if files.len() > MAX_FILES {
        return Ok(Err(TOO_MANY_FILES));
    }
    c.load_files(tx, files)?;
    let Ok(resolved) = c.settle(tx, |c| refs.iter().map(|r| r.resolve(c)).collect::<Vec<_>>())? else { return Ok(Err(TOO_MANY_FILES)) };
    trace("refs");

    // Routes: joined as a whole, but only when a file that has some may have changed.
    let mut st = Stats { refs_considered: refs.len() as u64, ..Default::default() };
    let routed = edited.iter().any(|e| e.1.routed || e.2.routed) || {
        let mut q = tx.prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM routers WHERE file_id IN (SELECT v FROM part_files))
                 OR EXISTS(SELECT 1 FROM routes WHERE file_id IN (SELECT v FROM part_files) AND router IS NOT NULL)",
        )?;
        q.query_row([], |r| r.get(0))?
    };
    let http = if routed {
        let rows = HttpRows::read(tx, &c)?;
        c.load_files(tx, rows.routed_files())?;
        let Ok(out) = c.settle(tx, |c| rows.join(c))? else { return Ok(Err(TOO_MANY_FILES)) };
        Some(out)
    } else {
        None
    };
    trace("http");

    // Nothing above wrote to the graph; from here on, only the difference is written.
    let mut now = FxMap::default();
    for (&j, r) in imports.iter().zip(res) {
        let (im, Some(r)) = (&c.imps[j], r) else { continue };
        let (file, sym, conf) = c.row(r);
        if (file, sym, conf) != (im.old_file, im.old_sym, im.old_conf) {
            set_import(tx, im.id, file, sym, conf)?;
        }
        now.insert(j, (sym, conf));
    }
    for (&j, &(sym, conf)) in &now {
        let im = &c.imps[j];
        let (f, mine) = (&c.files[im.file], own.contains(&c.files[im.file].id));
        if (!mine && (sym, conf) == (im.old_sym, im.old_conf)) || f.module_sym == usize::MAX {
            continue;
        }
        let src = c.syms[f.module_sym].id;
        let edge = |dst: i64, conf: Conf| EdgeRow { src, dst, kind: "imports", line: im.line as i64, conf: conf.as_str(), file_id: f.id };
        if let (false, Some(d), Some(k)) = (mine, im.old_sym, im.old_conf) {
            edge(d, k).delete(tx, &mut st)?;
        }
        if let (Some(d), Some(k)) = (sym, conf) {
            edge(d, k).insert(tx, &mut st)?;
        }
    }
    for (k, new) in &bases {
        let s = &c.syms[c.sym_by_id[k]];
        let file_id = c.files[s.file].id;
        let new = new.iter().map(|&(dst, conf)| EdgeRow { src: *k, dst, kind: "inherits", line: s.start, conf: conf.as_str(), file_id });
        diff_edges(tx, EdgeRow::of_class(tx, *k)?, new.collect(), &mut st)?;
    }
    if let Some(h) = http {
        h.write(tx, &mut st)?;
    }
    write_refs(tx, &refs, resolved, &mut st)?;
    st.imports_total = imports.len() as u64;
    st.partial_files = c.part().loaded.len() as u64;
    c.count_work(&mut st);
    trace("write");
    Ok(Ok(st))
}

/// A symbol of some name.
type Known = (i64, SymbolKind, rust::Class);

/// Which refs outside the edited files can see a changed name. Most refs to a common name
/// (`x.get()`) cannot: nothing in their file leads to a definition in the repo, and the name
/// was not unique before or after.
struct Sight {
    old: FxMap<String, Vec<Known>>,
    new: FxSet<i64>,
    /// Names of symbols that stay, but can be seen from more or fewer places.
    moved: FxSet<String>,
    /// Files in Rust.
    rust: FxSet<i64>,
    /// Files with star imports, and with classes that inherit.
    stars: FxSet<i64>,
    heirs: FxSet<i64>,
    roots: FxMap<(i64, String), bool>,
}

impl Sight {
    fn new(tx: &Transaction, edited: &[(i64, Iface, Iface)], heirs: FxSet<i64>) -> Result<Sight> {
        let mut s = Sight {
            old: FxMap::default(),
            new: FxSet::default(),
            moved: FxSet::default(),
            rust: FxSet::default(),
            stars: FxSet::default(),
            heirs,
            roots: FxMap::default(),
        };
        for (_, old, new) in edited {
            let vars: FxSet<i64> = old.syms.iter().filter(|y| y.kind == "variable").map(|y| y.id).collect();
            for y in &old.syms {
                let kind = kind_from_str(&y.kind).unwrap_or(SymbolKind::Variable);
                // Keys of object literals are not found by name (see `Ctx::is_object_key`).
                let key = kind == SymbolKind::Method && y.parent.is_some_and(|p| vars.contains(&p));
                if kind != SymbolKind::Module && !key {
                    let class = if old.rust { rust::Class::of(kind, &y.bases) } else { rust::Class::Foreign };
                    s.old.entry(y.name.clone()).or_default().push((y.id, kind, class));
                }
            }
            s.new.extend(new.syms.iter().map(|y| y.id));
            // (`pub` only counts in Rust: see `Ctx::reaches`.)
            let sight = |y: &Sym, f: &Iface| (y.local, f.is_test, f.rust && y.exported);
            let was: FxMap<i64, _> = old.syms.iter().map(|y| (y.id, sight(y, old))).collect();
            let moved = new.syms.iter().filter(|y| was.get(&y.id).is_some_and(|w| *w != sight(y, new)));
            s.moved.extend(moved.map(|y| y.name.clone()));
        }
        let mut st = tx.prepare_cached("SELECT DISTINCT file_id FROM imports WHERE imported = '*' AND local IN ('', '*')")?;
        for f in st.query_map([], |r| r.get(0))? {
            s.stars.insert(f?);
        }
        let mut st = tx.prepare_cached("SELECT id FROM files WHERE lang = 'rust'")?;
        for f in st.query_map([], |r| r.get(0))? {
            s.rust.insert(f?);
        }
        Ok(s)
    }

    /// Is the symbol a bare `name` falls back to another one now (or none, or one at last)?
    fn unique_changed(&self, tx: &Transaction, name: &str) -> Result<bool> {
        if self.moved.contains(name) {
            return Ok(true);
        }
        let mut st = tx.prepare_cached(
            "SELECT id, kind, file_id, bases FROM symbols WHERE name = ?1
               AND NOT (kind = 'method' AND (SELECT kind FROM symbols p WHERE p.id = symbols.parent_id) = 'variable')",
        )?;
        let mut rows = st.query([name])?;
        let mut now: Vec<Known> = Vec::new();
        while let Some(r) = rows.next()? {
            let kind = kind_from_str(r.get_ref(1)?.as_str()?).unwrap_or(SymbolKind::Variable);
            let rust = self.rust.contains(&r.get(2)?);
            let class = if rust { rust::Class::of(kind, r.get_ref(3)?.as_str()?) } else { rust::Class::Foreign };
            now.push((r.get(0)?, kind, class));
        }
        let kept = now.iter().filter(|s| !self.new.contains(&s.0));
        let was: Vec<Known> = kept.chain(self.old.get(name).into_iter().flatten()).copied().collect();
        let only = |all: &[Known], is: &dyn Fn(&Known) -> bool| {
            let mut hits = all.iter().filter(|s| is(s)).map(|s| s.0);
            hits.next().filter(|_| hits.next().is_none())
        };
        let differ = |is: &dyn Fn(&Known) -> bool| only(&was, is) != only(&now, is);
        Ok(FALLBACK.iter().any(|kinds| differ(&|s| s.2 == rust::Class::Foreign && kinds.contains(&s.1)))
            || rust::Class::LISTS.iter().any(|list| differ(&|s| list.contains(&s.2))))
    }

    /// Does the file define `name`, or import it from inside the repo?
    fn leads_in(&mut self, tx: &Transaction, file: i64, name: &str) -> Result<bool> {
        if let Some(&known) = self.roots.get(&(file, name.to_string())) {
            return Ok(known);
        }
        let mut st = tx.prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM symbols WHERE file_id = ?1 AND name = ?2)
                 OR EXISTS(SELECT 1 FROM imports WHERE file_id = ?1
                           AND ((local = ?2 AND target_symbol_id IS NOT NULL) OR substr(local, 1, length(?2) + 1) = ?2 || '.'))",
        )?;
        let yes = st.query_row(params![file, name], |r| r.get(0))?;
        self.roots.insert((file, name.to_string()), yes);
        Ok(yes)
    }

    fn sees(&mut self, tx: &Transaction, file: i64, receiver: Option<&str>) -> Result<bool> {
        let Some(rcv) = receiver.filter(|r| !r.is_empty()) else { return Ok(self.stars.contains(&file)) };
        if self.rust.contains(&file) {
            return Ok(rcv != "?"); // a path or `self` may lead to it; a value of unknown type, only by its name
        }
        if !rcv.split('.').all(is_ident) {
            return Ok(false);
        }
        let head = rcv.split('.').next().unwrap_or(rcv);
        if is_self(head) {
            return Ok(head == rcv && self.heirs.contains(&file));
        }
        self.leads_in(tx, file, head)
    }

    /// Ids of the refs outside `own` (and `dirty`, which are read whole). `None`: too many.
    fn refs(&mut self, tx: &Transaction, names: &FxSet<String>, own: &FxSet<i64>, dirty: &FxSet<i64>) -> Result<Option<Vec<i64>>> {
        let mut out = Vec::new();
        let mut st = tx.prepare_cached("SELECT id, file_id, receiver, kind FROM refs WHERE name = ?1")?;
        for name in names {
            let mut all: Option<bool> = None;
            let mut rows = st.query([name])?;
            while let Some(r) = rows.next()? {
                let file: i64 = r.get(1)?;
                if own.contains(&file) || dirty.contains(&file) {
                    continue;
                }
                let every = match all {
                    Some(a) => a,
                    None => *all.insert(self.unique_changed(tx, name)?),
                };
                // A member read depends on what its owner is (an enum or not), not on a binding.
                if every || r.get_ref(3)?.as_str()? == "member" || self.sees(tx, file, r.get_ref(2)?.as_str_or_null()?)? {
                    out.push(r.get(0)?);
                }
            }
            if out.len() > MAX_REFS {
                return Ok(None);
            }
        }
        // `a.K.f()` for `K`: only past the first part, which is the file's own business.
        let mut st = tx.prepare_cached("SELECT id, file_id FROM refs WHERE instr(receiver, '.') > 0 AND receiver = ?1")?;
        // (A Rust path ends with a dot, and its first part may be another type now.)
        let past = |r: &str| r.split('.').skip(usize::from(!r.ends_with('.'))).any(|s| names.contains(s));
        for rcv in dotted_receivers(tx, past)? {
            let mut rows = st.query([&rcv])?;
            while let Some(r) = rows.next()? {
                if self.sees(tx, r.get(1)?, Some(&rcv))? {
                    out.push(r.get(0)?);
                }
            }
        }
        Ok((out.len() <= MAX_REFS).then_some(out))
    }
}

/// The paths of Rust imports, when an edit touches Rust: `use a::b::c` means something else
/// when `a` or `b` do.
struct RustPaths(Vec<String>);

impl RustPaths {
    fn read(tx: &Transaction, edited: &[(i64, Iface, Iface)]) -> Result<RustPaths> {
        if !edited.iter().any(|e| e.1.rust || e.2.rust) {
            return Ok(RustPaths(Vec::new()));
        }
        let mut st = tx.prepare_cached("SELECT DISTINCT module FROM imports WHERE file_id IN (SELECT id FROM files WHERE lang = 'rust')")?;
        let rows = st.query_map([], |r| r.get(0))?;
        Ok(RustPaths(rows.collect::<rusqlite::Result<_>>()?))
    }

    fn any(&self) -> bool {
        !self.0.is_empty()
    }

    /// What the imports through `names` bind, and their ids. `None`: one is a glob.
    fn through(&self, tx: &Transaction, names: &FxSet<String>) -> Result<Option<(Vec<String>, Vec<i64>)>> {
        let (mut locals, mut again) = (Vec::new(), Vec::new());
        let mut st = tx.prepare_cached(
            "SELECT i.id, i.local FROM imports i JOIN files f ON f.id = i.file_id WHERE i.module = ?1 AND f.lang = 'rust'",
        )?;
        for path in self.0.iter().filter(|p| rust::path_mentions(names, p)) {
            for row in st.query_map([path], |r| Ok((r.get(0)?, r.get::<_, String>(1)?)))? {
                let (id, local) = row?;
                if local == "*" {
                    return Ok(None);
                }
                again.push(id);
                locals.push(local);
            }
        }
        Ok(Some((locals, again)))
    }
}

/// The imports whose module means another file now: names they bind, files that hold them (or
/// use a package they name), and their ids. `None`: one is a star import.
#[allow(clippy::type_complexity)]
fn retargeted(tx: &Transaction, c: &Ctx, m: &Moved) -> Result<Option<(Vec<String>, Vec<i64>, FxSet<i64>)>> {
    let mut modules: Vec<String> = Vec::new();
    {
        let mut st = tx.prepare_cached("SELECT DISTINCT module FROM imports")?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let text = r.get_ref(0)?.as_str()?;
            // `import a.b` also shows `a`, read as a module of its own.
            let head = text.split_once('.').is_some_and(|(a, _)| m.dotted.contains(a));
            if head || m.may_mean(text) {
                modules.push(text.to_string());
            }
        }
    }
    fill(tx, "part_modules", &modules)?;
    let (mut locals, mut files, mut again) = (Vec::new(), Vec::new(), FxSet::default());
    let mut st = tx.prepare_cached(
        "SELECT id, file_id, local, module, imported, level, target_file_id FROM imports WHERE module IN (SELECT v FROM part_modules)",
    )?;
    let mut rows = st.query([])?;
    while let Some(r) = rows.next()? {
        let (id, fid): (i64, i64) = (r.get(0)?, r.get(1)?);
        let Some(&file) = c.file_by_id.get(&fid) else { continue };
        let (local, module, what): (String, String, Option<String>) = (r.get(2)?, r.get(3)?, r.get(4)?);
        if what.is_none() && module.split_once('.').is_some_and(|(a, _)| m.dotted.contains(a)) {
            files.push(fid);
        }
        if !m.alters(c, file, &module, r.get(5)?, r.get(6)?) {
            continue;
        }
        if what.as_deref() == Some("*") && matches!(local.as_str(), "" | "*") {
            return Ok(None);
        }
        again.insert(id);
        files.push(fid);
        if let Some((pkg, _)) = local.split_once('.') {
            locals.push(pkg.to_string());
        }
        locals.push(local);
    }
    Ok(Some((locals, files, again)))
}

/// Dotted receivers (`a.K`) that `pick` wants.
pub(super) fn dotted_receivers(tx: &Transaction, pick: impl Fn(&str) -> bool) -> Result<Vec<String>> {
    let mut st = tx.prepare_cached("SELECT DISTINCT receiver FROM refs INDEXED BY refs_dotted WHERE instr(receiver, '.') > 0")?;
    let mut rows = st.query([])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let text = r.get_ref(0)?.as_str()?;
        if pick(text) {
            out.push(text.to_string());
        }
    }
    Ok(out)
}

/// For the whole-graph update: names reached through a class that now inherits otherwise.
pub(super) fn inherited_names(
    tx: &Transaction,
    c: &Ctx,
    change: &Change,
    old: &[(i64, EdgeRow)],
    new: &[EdgeRow],
    names: &FxSet<String>,
) -> Result<Vec<String>> {
    let group = |it: &mut dyn Iterator<Item = (i64, i64)>| {
        let mut m: FxMap<i64, Vec<i64>> = FxMap::default();
        for (s, d) in it {
            m.entry(s).or_default().push(d);
        }
        m.values_mut().for_each(|v| v.sort_unstable());
        m
    };
    let was = group(&mut old.iter().map(|(_, e)| (e.src, e.dst)).chain(change.old_inherits.iter().copied()));
    let now = group(&mut new.iter().map(|e| (e.src, e.dst)));
    let mut heirs: Vec<i64> = change.old_inherits.iter().map(|e| e.0).collect();
    for k in was.keys().chain(now.keys()) {
        let sym = c.sym_by_id.get(k).map(|&s| &c.syms[s]);
        let own = sym.is_some_and(|s| change.changed_files.contains(&c.files[s.file].id));
        let several = sym.is_some_and(|s| s.bases.len() > 1 && s.bases.iter().filter_map(|b| base_name(b)).any(|b| mentions(names, b)));
        if own || several || was.get(k) != now.get(k) {
            heirs.push(*k);
        }
    }
    let mut more = now;
    for (s, d) in &change.old_inherits {
        more.entry(*s).or_default().push(*d);
    }
    member_names(tx, heirs, &more)
}
