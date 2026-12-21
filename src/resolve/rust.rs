//! Rust names. A path means a place in the module tree (`rust_tree`), so nothing is guessed
//! from paths alone: `crate::a::b` is followed segment by segment through definitions, `mod`
//! files, `use` and globs. How the extractor writes receivers is told in `extract/rust.rs`.
//!
//! Only two things may fall back to a name that is unique in the repo: a method of a value
//! whose type is not known, and a macro. A bare name or a path must be in scope.
//! Rust and the other languages never see each other's names.

use super::rust_tree::Tree;
use super::*;
use crate::extract::rust_use::scope_key;

/// Lookups nested in one another: `use` of a `use` of a `use`…
const MAX_DEPTH: u32 = 40;

/// What a name is wanted for: names of modules and types, of values, and of macros live apart.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum Want {
    /// To go on: `name::…`.
    Space,
    /// A type or a value, the end of a path.
    Item,
    Macro,
}

/// Which names a symbol may be found by when only its name is known.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Class {
    /// Not Rust.
    Foreign,
    /// In no such list.
    Other,
    /// A method of `impl Type`, and one declared by a trait.
    Inherent,
    Declared,
    Macro,
}

impl Class {
    pub(super) fn of(kind: SymbolKind, bases: &str) -> Class {
        match kind {
            SymbolKind::Macro => Class::Macro,
            SymbolKind::Method if bases.is_empty() => Class::Declared,
            // What implements a trait is called through the trait.
            SymbolKind::Method if !bases.contains('\n') => Class::Inherent,
            _ => Class::Other,
        }
    }

    /// The lists in which a name must be the only one.
    pub(super) const LISTS: [&'static [Class]; 3] = [&[Class::Inherent, Class::Declared], &[Class::Declared], &[Class::Macro]];
}

/// Kinds of answers kept about a symbol (`Ctx::slot`), and the mark of `Ctx::share_out`.
const ITEM: usize = 0;
const SPACE: usize = 1;
const OWNER: usize = 2;
const MEMBER: usize = 3;
const DONE: usize = usize::MAX;

const METHODS: &[Class] = Class::LISTS[0];
const DECLARED: &[Class] = Class::LISTS[1];
const MACROS: &[Class] = Class::LISTS[2];

/// The Rust side of the context.
#[derive(Default)]
pub(super) struct Rust {
    pub(super) tree: Tree,
    /// Symbols by file and `scope_key`, and the one each `use` is written in: a module or a
    /// function.
    scopes: FxMap<(usize, u32), usize>,
    homes: FxMap<usize, usize>,
    /// `use` by the name it binds, and globs, per scope. Several may bind one name.
    binds: FxMap<usize, FxMap<String, Vec<usize>>>,
    stars: FxMap<usize, Vec<usize>>,
    /// By name, two of a class at most: `(class, id, file)`.
    named: FxMap<String, Vec<(Class, i64, usize)>>,
    /// Members of `impl` blocks, as `Type.name`: `(id, file)`.
    owned: FxMap<String, Vec<(i64, usize)>>,
    /// Held to go through a long list of those, so that threads do not all do it.
    long: Mutex<()>,
}

impl Rust {
    pub(super) fn add_scope(&mut self, file: usize, id: i64, sym: usize) {
        self.scopes.insert((file, scope_key(id)), sym);
    }

    /// `top`: the module of the file.
    pub(super) fn add_import(&mut self, top: usize, j: usize, im: &ImpI) {
        let home = self.scopes.get(&(im.file, im.level)).copied().unwrap_or(top);
        self.homes.insert(j, home);
        if im.imported.as_deref() == Some("*") {
            self.stars.entry(home).or_default().push(j);
        } else if !im.local.is_empty() && !is_mod(im) {
            self.binds.entry(home).or_default().entry(im.local.clone()).or_default().push(j);
        }
    }

    /// Does a `use` in `scope` bind `name`?
    fn bound(&self, scope: usize, name: &str) -> bool {
        self.binds.get(&scope).is_some_and(|b| b.contains_key(name))
    }

    pub(super) fn has_name(&self, name: &str) -> bool {
        self.named.contains_key(name)
    }

    /// `name` was looked for: nothing more of that name exists than what `add_symbol` adds.
    pub(super) fn seen_name(&mut self, name: &str) {
        self.named.entry(name.to_string()).or_default();
    }

    pub(super) fn add_symbol(&mut self, name: &str, kind: SymbolKind, bases: &str, id: i64, file: usize) {
        let class = Class::of(kind, bases);
        let all = self.named.entry(name.to_string()).or_default();
        if class != Class::Other && all.iter().filter(|s| s.0 == class).count() < 2 {
            all.push((class, id, file));
        }
        if let Some(o) = owner_text(bases) {
            self.owned.entry(format!("{}.{name}", last_seg(o))).or_default().push((id, file));
        }
    }
}

/// `mod x;`: kept in the tree.
fn is_mod(im: &ImpI) -> bool {
    im.imported.is_none() && im.module.starts_with("self::")
}

/// The type whose `impl` holds a symbol, as written there.
pub(super) fn owner_text(bases: &str) -> Option<&str> {
    bases.strip_prefix("impl=").map(|b| b.split('\n').next().unwrap_or(b))
}

fn last_seg(path: &str) -> &str {
    path.rsplit('.').next().unwrap_or(path)
}

/// Is any segment of a Rust path one of `names`?
pub(super) fn path_mentions(names: &FxSet<String>, path: &str) -> bool {
    path.split("::").any(|s| names.contains(s))
}

/// The symbol a search found, and whether it went through a rename, a re-export or a glob.
type Found = Option<(usize, bool)>;

fn conf(via: bool) -> Conf {
    if via {
        Conf::Alias
    } else {
        Conf::Exact
    }
}

/// One question, from a clean slate: what is found never depends on what was asked before.
struct Search<'a> {
    c: &'a Ctx,
    /// Imports are resolved already: use what they gave.
    resolved: bool,
    /// Results, and `None` for what is being looked up (a cycle finds nothing).
    seen: FxMap<(usize, &'a str, Want), Found>,
    seen_imports: FxMap<(usize, Want), Found>,
    seen_containers: FxMap<usize, Option<usize>>,
    depth: u32,
    steps: usize,
    cut: bool,
}

impl<'a> Search<'a> {
    fn new(c: &'a Ctx, resolved: bool) -> Search<'a> {
        Search {
            c,
            resolved,
            seen: FxMap::default(),
            seen_imports: FxMap::default(),
            seen_containers: FxMap::default(),
            depth: 0,
            steps: 0,
            cut: false,
        }
    }

    /// Count a step; `false`: too many, or too deep.
    fn step(&mut self) -> bool {
        self.steps += 1;
        let go = self.steps < MAX_STATES && self.depth < MAX_DEPTH && !self.c.work.exhausted();
        self.cut |= !go;
        go
    }

    fn fits(&self, s: usize, want: Want) -> bool {
        let sym = &self.c.syms[s];
        use SymbolKind::*;
        match want {
            Want::Space => matches!(sym.kind, Module | Class | Enum | Interface | TypeAlias),
            Want::Macro => sym.kind == Macro,
            Want::Item => {
                !matches!(sym.kind, Module | Macro | Method) && !sym.bases.first().is_some_and(|b| b.starts_with("impl="))
            }
        }
    }

    /// What is defined right inside `scope`.
    fn defined(&self, scope: usize, name: &str, want: Want) -> Option<usize> {
        let all = self.c.members.get(&scope)?.get(name)?;
        all.iter().copied().filter(|&s| self.fits(s, want)).min_by_key(|&s| self.c.syms[s].start)
    }

    /// `mod name;` in module `scope`.
    fn child(&self, scope: usize, name: &str) -> Option<usize> {
        let file = self.c.rust.tree.child(self.c.syms[scope].file, &self.c.inner_path(scope), name)?;
        self.c.module_of(file)
    }

    /// `name` as seen from outside `scope`, a module (or a type, which only shows itself).
    fn lookup(&mut self, scope: usize, name: &'a str, want: Want) -> Found {
        let c = self.c;
        if c.syms[scope].kind != SymbolKind::Module || !c.has(c.syms[scope].file) {
            return None;
        }
        if let Some(s) = self.defined(scope, name, want) {
            return Some((s, false));
        }
        if let Some(&known) = self.seen.get(&(scope, name, want)) {
            return known;
        }
        if !self.step() {
            return None;
        }
        self.seen.insert((scope, name, want), None);
        self.depth += 1;
        let hit = self.look(scope, name, want);
        self.depth -= 1;
        self.seen.insert((scope, name, want), hit);
        hit
    }

    fn look(&mut self, scope: usize, name: &'a str, want: Want) -> Found {
        if want == Want::Space {
            if let Some(m) = self.child(scope, name) {
                return Some((m, false));
            }
        }
        if self.c.rust.bound(scope, name) {
            return self.binding(scope, name, want).map(|(s, _)| (s, true));
        }
        self.globs(scope, name, want).map(|(s, _)| (s, true))
    }

    fn binding(&mut self, scope: usize, name: &str, want: Want) -> Found {
        let c = self.c;
        let all = c.rust.binds.get(&scope)?.get(name)?;
        all.iter().find_map(|&j| {
            let known = if self.resolved { c.imported(j) } else { None };
            match known.map(|r| (r.sym, r.conf)) {
                Some((None, _)) if known.and_then(|r| r.file) != Some(c.imps[j].file) => None,
                Some((Some(s), conf)) if self.fits(s, want) => Some((s, conf != Conf::Exact)),
                _ => self.import(j, want),
            }
        })
    }

    fn globs(&mut self, scope: usize, name: &'a str, want: Want) -> Found {
        let c = self.c;
        for &j in c.rust.stars.get(&scope)? {
            let Some(t) = self.container(j) else { continue };
            if let Some((s, via)) = self.lookup(t, name, want) {
                // `use super::*` in inline tests is as good as being there.
                return Some((s, via || c.syms[t].file != c.syms[scope].file));
            }
        }
        None
    }

    /// The module or type the path of import `j` names, without its last segment.
    fn container(&mut self, j: usize) -> Option<usize> {
        if let Some(&known) = self.seen_containers.get(&j) {
            return known;
        }
        if !self.step() {
            return None;
        }
        self.seen_containers.insert(j, None);
        self.depth += 1;
        let hit = self.whole_path(j, Want::Space).map(|f| f.0);
        self.depth -= 1;
        self.seen_containers.insert(j, hit);
        hit
    }

    /// The path before the imported name (all of it when that is `None`).
    fn whole_path(&mut self, j: usize, want: Want) -> Found {
        let c = self.c;
        let im = &c.imps[j];
        c.module_of(im.file)?;
        let home = *c.rust.homes.get(&j)?;
        let segs: Vec<&'a str> = im.module.split("::").collect();
        self.path(im.file, home, &segs, want).or_else(|| {
            // Before the 2018 edition, paths of `use` start at the crate.
            let plain = !matches!(segs[0], "crate" | "self" | "super" | "");
            let root = plain.then(|| c.module_of(c.rust.tree.root(im.file))).flatten()?;
            self.walk((root, false), &segs, want)
        })
    }

    /// What import `j` brings.
    fn import(&mut self, j: usize, want: Want) -> Found {
        if let Some(&known) = self.seen_imports.get(&(j, want)) {
            return known;
        }
        if !self.step() {
            return None;
        }
        self.seen_imports.insert((j, want), None);
        self.depth += 1;
        let hit = self.import_now(j, want);
        self.depth -= 1;
        self.seen_imports.insert((j, want), hit);
        hit
    }

    fn import_now(&mut self, j: usize, want: Want) -> Found {
        let im = &self.c.imps[j];
        let Some(name) = im.imported.as_deref() else {
            return self.whole_path(j, want).map(|(s, via)| (s, via || last_segment(&im.module) != im.local));
        };
        let t = self.container(j)?;
        if self.c.syms[t].kind == SymbolKind::Enum {
            return (want == Want::Item).then_some((t, true)); // a variant: a use of its enum
        }
        self.lookup(t, name, want).map(|(s, via)| (s, via || name != im.local))
    }

    /// A path written in `file`, in code of the symbol `from`.
    fn path(&mut self, file: usize, from: usize, segs: &[&'a str], want: Want) -> Found {
        let c = self.c;
        let at = |i: usize| if i + 1 == segs.len() { want } else { Want::Space };
        let here = c.enclosing_module(from);
        let (start, used) = match segs[0] {
            "crate" => ((c.module_of(c.rust.tree.root(file))?, false), 1),
            "self" => ((here, false), 1),
            "super" => ((c.module_above(here)?, false), 1),
            "" => ((self.crate_named(file, segs.get(1)?)?, false), 2),
            name => (self.first(file, from, name, at(0))?, 1),
        };
        self.walk(start, &segs[used..], want)
    }

    /// The place a receiver names.
    fn dotted(&mut self, file: usize, from: usize, path: &'a str) -> Found {
        let segs: Vec<&'a str> = path.split('.').collect();
        self.path(file, from, &segs, Want::Space)
    }

    fn walk(&mut self, start: (usize, bool), segs: &[&'a str], want: Want) -> Found {
        let (mut cur, mut via) = start;
        for (i, seg) in segs.iter().enumerate() {
            if *seg == "super" {
                cur = self.c.module_above(cur)?;
                continue;
            }
            let (s, v) = self.lookup(cur, seg, if i + 1 == segs.len() { want } else { Want::Space })?;
            (cur, via) = (s, via || v);
        }
        Some((cur, via))
    }

    fn crate_named(&self, file: usize, name: &str) -> Option<usize> {
        self.c.module_of(self.c.rust.tree.extern_crate(self.c, file, name)?)
    }

    /// A name alone, as code of `from` sees it: enclosing scopes, `use`, globs, crates.
    fn first(&mut self, file: usize, from: usize, name: &'a str, want: Want) -> Found {
        let c = self.c;
        let (mut at, mut inside) = (Some(from), true);
        while let Some(s) = at.filter(|_| inside || want == Want::Macro) {
            // The members of a trait are not in scope inside it.
            if c.syms[s].kind != SymbolKind::Interface {
                if let Some(d) = self.defined(s, name, want) {
                    return Some((d, false));
                }
            }
            at = c.syms[s].parent;
            if !inside {
                continue;
            }
            // Past its module only a macro is seen, by its place in the text.
            inside = c.syms[s].kind != SymbolKind::Module;
            if want == Want::Space && !inside {
                if let Some(m) = self.child(s, name) {
                    return Some((m, false));
                }
            }
            let bound = c.rust.bound(s, name);
            let found = if bound { self.binding(s, name, want) } else { self.globs_near(s, name, want) };
            if found.is_some() {
                return found;
            }
            if bound {
                break;
            }
        }
        (want == Want::Space).then(|| self.crate_named(file, name))?.map(|m| (m, false))
    }

    /// `globs`, where code begins to look for a name.
    fn globs_near(&mut self, scope: usize, name: &'a str, want: Want) -> Found {
        let c = self.c;
        if !self.resolved || self.steps > 0 || want == Want::Macro || !c.rust.stars.contains_key(&scope) {
            return self.globs(scope, name, want);
        }
        // The start of a question, asked again and again: kept for the next one.
        let key = c.slot(scope, if want == Want::Item { ITEM } else { SPACE });
        if let Some(hit) = c.cache.get(key, name) {
            return hit.map(|(s, via)| (s, via > 0));
        }
        let hit = Search::new(c, true).answer(|s| s.globs(scope, name, want));
        c.cache.put(key, name, hit.map(|(s, via)| (s, u32::from(via))));
        hit
    }

    /// Ask, and count the work.
    fn answer<T>(mut self, ask: impl FnOnce(&mut Self) -> T) -> T {
        let out = ask(&mut self);
        self.c.work.lookup.fetch_add(self.steps as u64, Relaxed);
        self.c.work.truncated.fetch_add(u64::from(self.cut), Relaxed);
        out
    }
}

fn last_segment(module: &str) -> &str {
    module.rsplit("::").next().unwrap_or(module)
}

impl Ctx {
    fn is_rust(&self, file: usize) -> bool {
        self.files[file].lang == Lang::Rust
    }

    /// The inline modules around `scope`, itself included: `a::b`.
    fn inner_path(&self, scope: usize) -> String {
        let mut names = Vec::new();
        let mut at = Some(scope);
        while let Some(s) = at.filter(|&s| !self.syms[s].is_module) {
            if self.syms[s].kind == SymbolKind::Module {
                names.push(self.syms[s].name.as_str());
            }
            at = self.syms[s].parent;
        }
        names.reverse();
        names.join("::")
    }

    fn enclosing_module(&self, mut s: usize) -> usize {
        while self.syms[s].kind != SymbolKind::Module {
            match self.syms[s].parent {
                Some(p) => s = p,
                None => break,
            }
        }
        s
    }

    /// `super` of a module.
    fn module_above(&self, m: usize) -> Option<usize> {
        if let Some(p) = self.syms[m].parent {
            return Some(self.enclosing_module(p));
        }
        let (file, inner) = self.rust.tree.parent(self.syms[m].file)?;
        let mut at = self.module_of(file)?;
        for name in inner.split("::").filter(|n| !n.is_empty()) {
            let all = self.members.get(&at)?.get(name)?;
            at = all.iter().copied().find(|&s| self.syms[s].kind == SymbolKind::Module)?;
        }
        Some(at)
    }

    pub(super) fn rust_import(&self, j: usize) -> ImpRes {
        let im = &self.imps[j];
        let res = |file, sym, conf| ImpRes { file, sym, conf };
        if is_mod(im) {
            let file = self.rust.tree.declared(im.file, &im.module["self::".len()..]);
            return res(file, file.and_then(|f| self.module_of(f)), Conf::Exact);
        }
        Search::new(self, false).answer(|s| {
            let open = |s: &mut Search| s.container(j).map(|t| self.syms[t].file);
            if im.imported.as_deref() == Some("*") {
                return res(open(s), None, Conf::Import);
            }
            match [Want::Item, Want::Space, Want::Macro].into_iter().find_map(|w| s.import(j, w)) {
                // `use super::f` in inline tests: a file does not import itself.
                Some((sym, _)) if self.syms[sym].file == im.file => res(Some(im.file), None, Conf::Import),
                Some((sym, via)) => res(Some(self.syms[sym].file), Some(sym), conf(via)),
                None => res(im.imported.as_ref().and_then(|_| open(s)), None, Conf::Import),
            }
        })
    }

    /// Rule 2 for one Rust ref.
    pub(super) fn rust_ref<'a>(
        &'a self,
        file: usize,
        from: Option<usize>,
        name: &'a str,
        receiver: Option<&'a str>,
        kind: &str,
    ) -> Option<(usize, Conf)> {
        let from = from.or_else(|| self.module_of(file))?;
        let ask = |f: &dyn Fn(&mut Search<'a>) -> Found| Search::new(self, true).answer(|s| f(s)).map(|(s, via)| (s, conf(via)));
        let by_name = |list| self.rust_unique(name, list).filter(|&s| self.reaches(from, s)).map(|s| (s, Conf::Name));
        let base = kind == "inherits";
        match receiver.filter(|r| !r.is_empty()) {
            None => ask(&|s| s.first(file, from, name, Want::Item)),
            Some("?") => by_name(METHODS),
            Some("self") if !base => self.own_member(file, from, name).or_else(|| by_name(DECLARED).filter(|_| kind == "call")),
            Some("!") => {
                let up = std::iter::successors(Some(from), |&s| self.syms[s].parent.filter(|_| self.syms[s].kind != SymbolKind::Module));
                let bound = up.into_iter().any(|s| self.rust.bound(s, name));
                ask(&|s| s.first(file, from, name, Want::Macro)).or_else(|| by_name(MACROS).filter(|_| !bound))
            }
            Some(path) => {
                if let Some(path) = path.strip_suffix(".!.") {
                    let (at, _) = ask(&|s| s.dotted(file, from, path))?;
                    return ask(&|s| s.lookup(at, name, Want::Macro)).or_else(|| by_name(MACROS));
                }
                // `Type.?.`: a guess, by name whatever it finds.
                let (path, sure) = match path.strip_suffix(".?.") {
                    Some(p) => (p, false),
                    None => (path.strip_suffix('.').unwrap_or(path), true),
                };
                let (at, via) = ask(&|s| s.dotted(file, from, path))?;
                let via = if sure { via } else { Conf::Name };
                if self.syms[at].kind == SymbolKind::Module {
                    return ask(&|s| s.lookup(at, name, Want::Item)).map(|(s, c)| (s, c.worst(via)));
                }
                // The type is known: what it has not may still come from a trait.
                let member = self.type_member(at, name).map(|s| (s, via));
                member.or_else(|| by_name(DECLARED).filter(|_| kind == "call"))
            }
        }
    }

    /// `name` in `impl` blocks of type `t`, or among what its traits give.
    fn type_member(&self, t: usize, name: &str) -> Option<usize> {
        self.know(name)?;
        self.share_out(&self.syms[t].name, name);
        let mine = self.cache.get(self.slot(t, MEMBER), name).flatten();
        mine.map(|h| h.0).or_else(|| self.member(t, name))
    }

    /// Work out once, for all the types called `ty`, which member `name` each one has: many
    /// types may share both names. Also by the text after `impl` in each file, for the types
    /// that are not ours.
    fn share_out(&self, ty: &str, name: &str) {
        let of = format!("{ty}.{name}");
        let done = || self.cache.get(DONE, &of).is_some();
        let Some(all) = self.rust.owned.get(&of).filter(|_| !done()) else { return };
        let _held = (all.len() > 64).then(|| self.rust.long.lock());
        if done() {
            return;
        }
        let mut whose: FxMap<(usize, String), Vec<usize>> = FxMap::default();
        for &(id, file) in all {
            self.work.member.fetch_add(1, Relaxed);
            let Some(s) = self.has(file).then(|| self.sym_by_id.get(&id).copied()).flatten() else { continue };
            // (Not `impl Alias`: what a type has must not depend on which name was asked first.)
            if let Some(t) = self.owner_of(s).filter(|&t| self.syms[t].name == ty) {
                whose.entry((self.slot(t, MEMBER), name.to_string())).or_default().push(s);
            }
            let text = format!("{} {name}", self.syms[s].bases[0]);
            whose.entry((self.slot(self.files[file].module_sym, MEMBER), text)).or_default().push(s);
        }
        for ((slot, key), mine) in whose {
            self.cache.put(slot, &key, self.best_member(&mine).map(|s| (s, 0)));
        }
        self.cache.put(DONE, &of, None);
    }

    /// Where answers about a symbol are kept: past the keys of `search` (files, twice) and of
    /// `member` (symbols).
    fn slot(&self, sym: usize, about: usize) -> usize {
        2 * self.files.len() + self.syms.len() + 4 * sym + about
    }

    /// Of a type's own members of one name: the first that is not of a trait, or the only one.
    fn best_member(&self, mine: &[usize]) -> Option<usize> {
        let place = |s: &usize| (&self.files[self.syms[*s].file].path, self.syms[*s].start);
        let own = mine.iter().filter(|&&s| self.syms[s].bases.len() == 1).min_by_key(|s| place(s));
        own.or(mine.first().filter(|_| mine.len() == 1)).copied()
    }

    /// The type in whose `impl` symbol `s` is written.
    fn owner_of(&self, s: usize) -> Option<usize> {
        let sym = &self.syms[s];
        let text = owner_text(sym.bases.first()?)?;
        let key = self.slot(s, OWNER);
        if let Some(hit) = self.cache.get(key, "") {
            return hit.map(|h| h.0);
        }
        let hit = Search::new(self, true).answer(|q| q.dotted(sym.file, sym.parent?, text));
        self.cache.put(key, "", hit.map(|(t, _)| (t, 0)));
        hit.map(|h| h.0)
    }

    /// `self.name` or `Self::name` in code of `from`.
    fn own_member(&self, file: usize, from: usize, name: &str) -> Option<(usize, Conf)> {
        let mut at = from;
        let found = loop {
            let sym = &self.syms[at];
            if sym.kind == SymbolKind::Interface {
                break self.member(at, name);
            }
            let Some(text) = sym.bases.first().filter(|b| b.starts_with("impl=")) else {
                at = sym.parent?;
                continue;
            };
            if let Some(s) = self.owner_of(at).and_then(|t| self.type_member(t, name)) {
                break Some(s);
            }
            // `impl Trait for u8`: no type of ours, but the block is.
            self.know(name)?;
            self.share_out(last_seg(&text["impl=".len()..]), name);
            let mine = self.cache.get(self.slot(self.files[file].module_sym, MEMBER), &format!("{text} {name}")).flatten();
            break mine.map(|h| h.0).or_else(|| {
                let (tr, _) = sym.bases.get(1)?.rsplit_once('.')?;
                let (tr, _) = Search::new(self, true).answer(|q| q.dotted(file, sym.parent?, tr))?;
                self.member(tr, name)
            });
        };
        found.map(|s| (s, Conf::Exact))
    }

    /// Are the symbols called `name` in memory? If not, that is noted.
    fn know(&self, name: &str) -> Option<()> {
        if let Some(p) = self.part.as_ref().filter(|_| !self.rust.has_name(name)) {
            p.want_name(name);
            return None;
        }
        Some(())
    }

    fn rust_unique(&self, name: &str, list: &[Class]) -> Option<usize> {
        self.know(name)?;
        let mut hits = self.rust.named.get(name)?.iter().filter(|s| list.contains(&s.0));
        let (&(_, id, file), None) = (hits.next()?, hits.next()) else { return None };
        self.has(file).then(|| self.sym_by_id.get(&id).copied())?
    }

    /// Can code of `from` name `s`? Not what a library is tested with, nor what is private
    /// to a module it is not in.
    fn reaches(&self, from: usize, s: usize) -> bool {
        let tree = &self.rust.tree;
        if tree.in_library(self.syms[from].file) && !tree.in_library(self.syms[s].file) {
            return false;
        }
        if self.syms[s].exported || self.syms[s].kind == SymbolKind::Macro {
            return true;
        }
        let private_to = self.enclosing_module(s);
        let mut at = Some(self.enclosing_module(from));
        for _ in 0..MAX_DEPTH {
            match at {
                Some(m) if m == private_to => return true,
                Some(m) => at = self.module_above(m),
                None => return false,
            }
        }
        false
    }

    /// Everything that says which file a Rust module path means, in short.
    pub(super) fn rust_print(&self) -> String {
        self.rust.tree.print.clone()
    }

    pub(super) fn rust_files(&self) -> impl Iterator<Item = i64> + '_ {
        self.files.iter().filter(|f| f.lang == Lang::Rust).map(|f| f.id)
    }

    pub(super) fn load_rust(&mut self, conn: &Connection, root: &Root) -> Result<()> {
        if (0..self.files.len()).any(|f| self.is_rust(f)) {
            self.rust.tree = Tree::read(self, conn, root)?;
        }
        Ok(())
    }
}

