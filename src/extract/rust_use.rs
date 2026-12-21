//! What a Rust file names from outside: `use` trees, `mod x;`, `extern crate`. Read before
//! the code, with the types the file defines, because they can come after their uses.
//!
//! `mod x;` is an import of module `self::x`; with `#[path = "y.rs"]`, of `self::y.rs`.

use std::collections::HashMap;

use tree_sitter::Node;

use super::common::{join_qual, line, MAX_DEPTH};
use super::rust::{Lead, Scope, Walker, K};
use super::rust_noise::is_prelude;
use crate::index::kind_str;
use crate::model::{ImportFact, SymbolKind};
use crate::store::stable_id;

/// Segments of a path past which it is not followed.
pub(super) const MAX_SEGMENTS: usize = 32;

/// How an import says where it is written: by the id of the symbol around it, cut short.
/// 0: in no symbol, at the top of the file.
pub(crate) fn scope_key(id: i64) -> u32 {
    (id as u32).max(1)
}

impl<'a> Walker<'a> {
    /// Imports, `mod x;` and the types defined, in the file and in its inline modules.
    /// `inside`: these, as `a.b`.
    pub fn survey(&mut self, n: Node<'a>, inside: &str, depth: u32) {
        if depth > MAX_DEPTH {
            self.depth_hit = true;
            return;
        }
        let mut lead = Lead::default();
        for c in self.kids(n, false) {
            if self.lead(c, &mut lead) {
                continue;
            }
            let attrs = std::mem::take(&mut lead);
            let f = &self.tb.f;
            let name = self.fld(c, f.name).map_or("", |x| self.t(x));
            match self.k(c) {
                K::Use => {
                    let first = self.facts.imports.len();
                    self.import(c, Some(inside));
                    self.known.uses.insert(c.id(), first..self.facts.imports.len());
                }
                K::ExternCrate => {
                    let local = self.fld(c, f.alias).map_or(name, |a| self.t(a));
                    let first = self.facts.imports.len();
                    self.push_import(c, local, format!("::{name}"), None);
                    self.known.uses.insert(c.id(), first..first + 1);
                }
                K::Mod => {
                    if let Some(body) = self.fld(c, f.body) {
                        let path = join_qual(inside, name);
                        self.known.mods.insert(path.clone());
                        self.survey(body, &path, depth + 1);
                        continue;
                    }
                    let path = join_qual(inside, "").replace('.', "::");
                    self.push_import(c, name, format!("self::{path}{}", attrs.path.as_deref().unwrap_or(name)), None);
                }
                K::Struct | K::Enum | K::Trait | K::TypeItem => {
                    self.defines(name);
                    self.known.types.insert(join_qual(inside, name));
                    match self.k(c) {
                        K::Struct => self.known.structs.push((inside.to_string(), c)),
                        K::Trait => self.known.impls.push((inside.to_string(), c)),
                        _ => {}
                    }
                }
                K::Impl => self.known.impls.push((inside.to_string(), c)),
                _ => {}
            }
        }
    }

    /// A `use` where it is written: those of modules were read by `survey`.
    pub fn use_in(&mut self, n: Node<'a>, sc: &Scope) {
        let made = self.known.uses.remove(&n.id()).unwrap_or_else(|| {
            let first = self.facts.imports.len();
            self.import(n, None);
            first..self.facts.imports.len()
        });
        let Some(idx) = sc.sym else { return };
        let s = &self.facts.symbols[idx];
        let level = *self.known.scopes.entry(idx).or_insert_with(|| {
            scope_key(stable_id(&[self.path, &s.qualname, kind_str(s.kind), "0"])) // as the index does
        });
        self.facts.imports[made].iter_mut().for_each(|i| i.level = level);
    }

    /// What comes from the standard library is no use of ours, where the name means that.
    pub fn drop_std_refs(&mut self) {
        let is_std = |m: &str| matches!(m.trim_start_matches("::").split("::").next(), Some("std" | "core" | "alloc"));
        let mut bound: HashMap<&str, HashMap<u32, bool>> = HashMap::new();
        for i in &self.facts.imports {
            let std = is_std(&i.module);
            *bound.entry(&i.local).or_default().entry(i.level).or_insert(std) &= std;
        }
        bound.retain(|_, scopes| scopes.values().any(|std| *std));
        let (symbols, scopes) = (&self.facts.symbols, &self.known.scopes);
        self.facts.refs.retain(|r| {
            let head = r.receiver.as_deref().map_or(Some(r.name.as_str()), |v| v.split_once('.').map(|(h, _)| h));
            let Some(all) = head.and_then(|h| bound.get(h)) else { return !r.name.is_empty() };
            // The nearest scope that binds it, up to the module.
            let mut at = r.from;
            loop {
                let level = at.map_or(Some(0), |s| scopes.get(&s).copied());
                if let Some(std) = level.and_then(|l| all.get(&l)) {
                    return !std && !r.name.is_empty();
                }
                match at.map(|s| &symbols[s]) {
                    Some(s) if s.kind != SymbolKind::Module => at = s.parent,
                    _ => return !r.name.is_empty(),
                }
            }
        });
    }

    fn defines(&mut self, name: &'a str) {
        if is_prelude(name) {
            self.own.insert(name);
        }
    }

    fn push_import(&mut self, at: Node<'a>, local: &'a str, module: String, imported: Option<&str>) {
        self.defines(local);
        self.facts.imports.push(ImportFact {
            local: local.to_string(),
            module,
            imported: imported.map(String::from),
            level: 0,
            line: line(at),
            reexport: self.is_public(at),
        });
    }

    /// `inside`: the module it is in; `None`: it is in a function.
    fn import(&mut self, n: Node<'a>, inside: Option<&str>) {
        let Some(arg) = self.fld(n, self.tb.f.argument) else { return };
        // A worklist: `use a::{b::{c::{…}}}` nests as deep as the file wants.
        let mut todo = vec![(arg, Vec::new())];
        while let Some((c, base)) = todo.pop() {
            let f = &self.tb.f;
            if base.len() > MAX_SEGMENTS {
                continue;
            }
            match c.kind() {
                "use_list" => {
                    let parts = self.kids(c, false);
                    todo.extend(parts.into_iter().rev().filter(|x| self.k(*x) != K::Comment).map(|x| (x, base.clone())));
                }
                "scoped_use_list" => {
                    let base = self.joined(base, self.fld(c, f.path), c);
                    todo.extend(self.fld(c, f.list).map(|l| (l, base)));
                }
                "use_wildcard" => {
                    let path = c.named_child(0);
                    let base = self.joined(base, path, c);
                    self.use_leaf(n, base, "*", inside);
                }
                "use_as_clause" => {
                    let alias = self.fld(c, f.alias).map_or("", |a| self.t(a));
                    let full = self.joined(base, self.fld(c, f.path), c);
                    self.use_leaf(n, full, if alias == "_" { "" } else { alias }, inside);
                }
                _ => {
                    let full = self.joined(base, Some(c), c);
                    let local = full.iter().rev().find(|s| **s != "self").copied().unwrap_or("");
                    self.use_leaf(n, full, local, inside);
                }
            }
        }
    }

    /// `base` and the segments of `path`; a leading `::` is kept as an empty segment.
    fn joined(&self, mut base: Vec<&'a str>, path: Option<Node<'a>>, whole: Node<'a>) -> Vec<&'a str> {
        let mut segs = Vec::new();
        let mut at = path;
        while let Some(p) = at.filter(|_| segs.len() <= MAX_SEGMENTS) {
            let scoped = self.k(p) == K::Scoped;
            segs.push(if scoped { self.fld(p, self.tb.f.name).map_or("", |n| self.t(n)) } else { self.t(p) });
            at = if scoped { self.fld(p, self.tb.f.path) } else { None };
        }
        if base.is_empty() && self.src[whole.byte_range()].starts_with(b"::") {
            segs.push("");
        }
        base.extend(segs.into_iter().rev());
        base
    }

    /// One name (or `*`) of a `use`, with its whole path.
    fn use_leaf(&mut self, at: Node<'a>, mut path: Vec<&'a str>, local: &'a str, inside: Option<&str>) {
        let star = local == "*";
        if path.last() == Some(&"self") && path.len() > 1 && !star {
            path.pop(); // `a::b::{self}`
        }
        if path.is_empty() || path.len() > MAX_SEGMENTS {
            return;
        }
        match inside {
            None => self.known.hide(local),
            Some(m) if path == ["super"] && star || path == ["super", local] => {
                self.known.ups.insert(format!("{m}:{local}"));
            }
            _ => {}
        }
        let last = if star { "*" } else { path[path.len() - 1] };
        if !star {
            path.pop();
        }
        match path[..] {
            // `use name;` and `use ::name;`: a crate, or a name of the file passed on.
            [] => self.push_import(at, local, last.to_string(), None),
            [""] => self.push_import(at, local, format!("::{last}"), None),
            _ => self.push_import(at, local, path.join("::"), Some(last)),
        }
    }
}
