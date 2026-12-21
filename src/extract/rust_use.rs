//! What a Rust file names from outside: `use` trees, `mod x;`, `extern crate`. Read before
//! the code, with the types the file defines, because they can come after their uses.
//!
//! `mod x;` is an import of module `self::x`; with `#[path = "y.rs"]`, of `self::y.rs`.

use tree_sitter::Node;

use super::common::{line, MAX_DEPTH};
use super::rust::{Lead, Walker, K};
use super::rust_noise::is_prelude;
use crate::model::ImportFact;

/// Segments of a path past which it is not followed.
pub(super) const MAX_SEGMENTS: usize = 32;

impl<'a> Walker<'a> {
    /// Imports, `mod x;` and the types defined, in the file and in its inline modules.
    pub fn survey(&mut self, n: Node<'a>, inside: &[&'a str], depth: u32) {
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
                K::Use => self.import(c, inside),
                K::ExternCrate => {
                    let local = self.fld(c, f.alias).map_or(name, |a| self.t(a));
                    self.push_import(c, local, format!("::{name}"), None);
                }
                K::Mod => {
                    if let Some(body) = self.fld(c, f.body) {
                        let path = [inside, &[name]].concat();
                        self.survey(body, &path, depth + 1);
                        continue;
                    }
                    let path = [&["self"], inside, &[attrs.path.as_deref().unwrap_or(name)]].concat();
                    self.push_import(c, name, path.join("::"), None);
                }
                K::Struct | K::Enum | K::Trait | K::TypeItem => {
                    self.defines(name);
                    if self.k(c) == K::Struct {
                        self.structs.push(c);
                    }
                }
                _ => {}
            }
        }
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

    pub fn import(&mut self, n: Node<'a>, inside: &[&'a str]) {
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
    fn use_leaf(&mut self, at: Node<'a>, mut path: Vec<&'a str>, local: &'a str, inside: &[&'a str]) {
        let star = local == "*";
        if path.last() == Some(&"self") && path.len() > 1 && !star {
            path.pop(); // `a::b::{self}`
        }
        if path.is_empty() || path.len() > MAX_SEGMENTS {
            return;
        }
        if !inside.is_empty() && matches!(path[0], "self" | "super") {
            path = from_file(&path, inside);
            // `use super::*` in `mod tests`: the names of the file are seen from there anyway.
            let same = if star { path == ["self"] } else { path == ["self", local] };
            if same {
                return;
            }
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

/// A path written inside the inline modules `inside`, from the file's own module.
fn from_file<'a>(path: &[&'a str], inside: &[&'a str]) -> Vec<&'a str> {
    let selfs = path.iter().take_while(|s| **s == "self").count();
    let ups = path[selfs..].iter().take_while(|s| **s == "super").count();
    let mut out = if ups > inside.len() { vec!["super"; ups - inside.len()] } else { vec!["self"] };
    out.extend(&inside[..inside.len().saturating_sub(ups)]);
    out.extend(&path[selfs + ups..]);
    out
}
