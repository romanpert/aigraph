//! Rust refs: paths, method calls, and what a macro call holds. The grammar gives tokens for
//! the inside of a macro, not code, so only what cannot be anything else is taken there:
//! `name(`, `a::b(`, `.method(`, `name!(`, types and constants.

use tree_sitter::Node;

use super::common::{is_capitalized, is_const_name, line, MAX_DEPTH};
use super::rust::{Scope, Use, Walker, K};
use super::rust_noise::{is_primitive, is_std_method, STD_MACROS};
use super::rust_types::Ty;
use super::rust_use::MAX_SEGMENTS;
use crate::model::{RefFact, RefKind};

impl<'a> Walker<'a> {
    /// The segments of a path, and the nodes on the way that hold types (`Vec::<T>`,
    /// `<A as B>`). `None`: too long, or it starts with something that is no name.
    #[allow(clippy::type_complexity)]
    pub fn segments(&self, n: Node<'a>) -> Option<(Vec<&'a str>, Vec<Node<'a>>)> {
        let f = &self.tb.f;
        let (mut segs, mut sides, mut at) = (Vec::new(), Vec::new(), n);
        for _ in 0..2 * MAX_SEGMENTS {
            match self.k(at) {
                K::Scoped | K::ScopedType => {
                    segs.push(self.t(self.fld(at, f.name)?));
                    match self.fld(at, f.path) {
                        Some(p) => at = p,
                        None => {
                            segs.push(""); // `::name`
                            segs.reverse();
                            return Some((segs, sides));
                        }
                    }
                }
                K::GenericType => {
                    sides.extend(self.fld(at, f.targs));
                    at = self.fld(at, f.ty)?;
                }
                K::Bracketed => {
                    // `<Type as Trait>::name`: a member of `Type`.
                    sides.push(at);
                    at = at.named_child(0)?;
                    if at.kind() == "qualified_type" {
                        at = self.fld(at, f.ty)?;
                    }
                }
                K::Ident | K::TypeIdent | K::This | K::Crate | K::Super | K::Primitive | K::Meta => {
                    segs.push(match self.t(at) {
                        "$crate" => "crate",
                        t if t.starts_with('$') => return None,
                        t => t,
                    });
                    segs.reverse();
                    return Some((segs, sides));
                }
                _ if at.kind() == "reference_type" => at = self.fld(at, f.ty)?,
                _ => return None,
            }
        }
        None
    }

    fn push_ref(&mut self, sc: &Scope, kind: RefKind, name: &str, receiver: Option<String>, line: u32) {
        self.facts.refs.push(RefFact { from: sc.sym, kind, name: name.to_string(), receiver, line });
    }

    pub fn path(&mut self, n: Node<'a>, how: Use, sc: &Scope, depth: u32) {
        let Some((segs, sides)) = self.segments(n) else {
            // Not a path we can write: its parts may still hold types.
            return self.children(n, sc, depth);
        };
        let typed = sides.iter().any(|s| self.k(*s) == K::Bracketed);
        for s in sides {
            self.children(s, sc, depth);
        }
        self.path_refs(&segs, how, typed, sc, line(n));
    }

    /// The refs a path makes. `typed`: its type was already counted.
    fn path_refs(&mut self, segs: &[&'a str], how: Use, typed: bool, sc: &Scope, line: u32) {
        let Some((&name, before)) = segs.split_last() else { return };
        let kind = match how {
            Use::Call if !is_capitalized(name) => RefKind::Call,
            Use::Call | Use::Build => RefKind::Instantiate,
            Use::Value | Use::Type => RefKind::Reference,
        };
        let Some((&ty, path)) = before.split_last() else {
            let skip = matches!(name, "" | "_" | "Self") || self.is_std_name(name) || is_primitive(name);
            if !skip && self.generic(name).is_none() && self.locals.get(name).is_none() {
                self.push_ref(sc, kind, name, None, line);
            }
            return;
        };
        let first = segs[0];
        if matches!(first, "std" | "core" | "alloc") || is_primitive(first) || self.is_std_name(first) {
            return;
        }
        // `Kind::Plain`, a variant or an associated type, is a use of `Kind`.
        let variant = is_capitalized(ty) && is_capitalized(name) && (name.len() == 1 || !is_const_name(name));
        if first == "Self" {
            if path.is_empty() && !variant {
                self.push_ref(sc, kind, name, Some("self".into()), line);
            }
            return;
        }
        if let Some(bound) = self.generic(first).cloned() {
            if let (Ty::Path(p), true, false) = (bound, path.is_empty(), variant) {
                self.push_ref(sc, kind, name, Some(p.to_string()), line);
            }
            return;
        }
        let recv = |segs: &[&str]| segs.iter().fold(String::new(), |s, x| s + x + ".");
        if is_capitalized(ty) && !typed {
            self.push_ref(sc, RefKind::Reference, ty, (!path.is_empty()).then(|| recv(path)), line);
        }
        if !variant {
            self.push_ref(sc, kind, name, Some(recv(before)), line);
        }
    }

    pub fn call(&mut self, n: Node<'a>, sc: &Scope, depth: u32) {
        let f = &self.tb.f;
        let (mut func, args) = (self.fld(n, f.function), self.fld(n, f.arguments));
        let turbofish = func.filter(|x| x.kind() == "generic_function");
        if let Some(g) = turbofish {
            func = self.fld(g, f.function);
        }
        match func {
            Some(x) if matches!(self.k(x), K::Ident | K::Scoped) => self.path(x, Use::Call, sc, depth),
            Some(x) if self.k(x) == K::Field => {
                let value = self.fld(x, f.value);
                if let Some(v) = value {
                    self.visit(v, sc, depth + 1);
                }
                if let Some(m) = self.fld(x, f.field).filter(|m| m.kind() == "field_identifier") {
                    let of = value.map_or(Ty::Unknown, |v| self.value_hint(v, sc, 0));
                    self.method(self.t(m), &of, sc, line(m));
                }
            }
            Some(x) => self.visit(x, sc, depth + 1),
            None => {}
        }
        if let Some(t) = turbofish.and_then(|g| self.fld(g, f.targs)) {
            self.children(t, sc, depth);
        }
        if let Some(a) = args {
            self.children(a, sc, depth);
        }
    }

    /// `value.name(…)`, by what is known of the value.
    fn method(&mut self, name: &str, of: &Ty, sc: &Scope, line: u32) {
        let recv = match of {
            Ty::Own => "self".to_string(),
            Ty::Path(p) => p.to_string(),
            Ty::Guess(p) => format!("{p}?."),
            Ty::Unknown if !is_std_method(name) => "?".to_string(),
            _ => return,
        };
        self.push_ref(sc, RefKind::Call, name, Some(recv), line);
    }

    // ---- macros ------------------------------------------------------------

    pub fn macro_call(&mut self, n: Node<'a>, sc: &Scope, depth: u32) {
        if let Some((segs, _)) = self.fld(n, self.tb.f.mac).and_then(|m| self.segments(m)) {
            self.macro_ref(&segs, sc, line(n));
        }
        for c in self.kids(n, false) {
            if self.k(c) == K::Tokens {
                self.tokens(c, sc, depth + 1);
            }
        }
    }

    /// `name!(…)` or `a::name!(…)`.
    fn macro_ref(&mut self, segs: &[&'a str], sc: &Scope, line: u32) {
        let Some((name, path)) = segs.split_last() else { return };
        let recv = match path.first() {
            None if STD_MACROS.contains(name) => return,
            None => "!".to_string(),
            Some(&("std" | "core" | "alloc")) => return,
            Some(_) => format!("{}.!.", path.join(".")),
        };
        self.push_ref(sc, RefKind::Call, name, Some(recv), line);
    }

    /// A token that can be a segment of a path.
    fn word(&self, n: Node<'a>) -> Option<&'a str> {
        match self.k(n) {
            K::Ident | K::This | K::Crate | K::Super | K::Primitive => Some(self.t(n)),
            K::Meta if self.t(n) == "$crate" => Some("crate"),
            _ => None,
        }
    }

    pub fn tokens(&mut self, tree: Node<'a>, sc: &Scope, depth: u32) {
        let all = self.kids(tree, true);
        self.token_list(&all, sc, depth);
    }

    fn token_list(&mut self, all: &[Node<'a>], sc: &Scope, depth: u32) {
        if depth > MAX_DEPTH {
            self.depth_hit = true;
            return;
        }
        let is = |j: usize, s: &str| all.get(j).is_some_and(|n| !n.is_named() && n.kind() == s);
        // Does a `(` open right after token `j - 1`?
        let opens = |w: &Self, j: usize| {
            let next = all.get(j).filter(|n| w.k(**n) == K::Tokens && n.start_byte() == all[j - 1].end_byte());
            next.is_some_and(|n| w.src[n.start_byte()] == b'(')
        };
        const DEFINES: [&str; 7] = ["fn", "struct", "enum", "trait", "type", "mod", "let"];
        // The type of what a `.` may follow.
        let mut value = Ty::Unknown;
        let mut i = 0;
        while i < all.len() {
            let n = all[i];
            let Some(first) = self.word(n) else {
                match self.k(n) {
                    K::Tokens => self.tokens(n, sc, depth + 1),
                    K::Skip => value = Ty::Std,
                    _ if is(i, ".") || is(i, "?") => {}
                    _ => value = Ty::Unknown,
                }
                i += 1;
                continue;
            };
            let at = line(n);
            let mut j = i + 1;
            if i > 0 && is(i - 1, ".") {
                value = if opens(self, j) {
                    self.method(first, &value, sc, at);
                    Ty::Unknown
                } else {
                    self.field_hint(&value, first, sc)
                };
                i = j;
                continue;
            }
            let mut segs = vec![first];
            while is(j, "::") {
                // `Type::<A, B>::new(`
                let past = angles(all, j + 1);
                self.token_list(&all[(j + 1).min(past)..past], sc, depth + 1);
                let next = if is(past, "::") && past > j + 1 { past + 1 } else { j + 1 };
                match all.get(next).and_then(|n| self.word(*n)) {
                    Some(w) => segs.push(w),
                    None => {
                        j = past.max(j);
                        break;
                    }
                }
                j = next + 1;
            }
            let tail = i > 0 && is(i - 1, "::"); // of `<A as B>::name`
            value = match segs[..] {
                ["self"] => Ty::Own,
                [one] => self.name_hint(one),
                _ => Ty::Unknown,
            };
            let last = segs[segs.len() - 1];
            if tail || (i > 0 && DEFINES.iter().any(|k| is(i - 1, k))) {
                // The end of a path that is not known, or a definition.
            } else if is(j, "!") && all.get(j + 1).is_some_and(|n| self.k(*n) == K::Tokens) {
                self.macro_ref(&segs, sc, at);
                j += 1;
            } else if opens(self, j) {
                self.path_refs(&segs, Use::Call, false, sc, at);
                value = self.made_by(&segs, sc);
            } else if segs.len() > 1 || (is_capitalized(last) && last.len() > 1) {
                self.path_refs(&segs, Use::Value, false, sc, at);
            }
            i = j;
        }
    }
}

/// The token after `<…>` when one opens at `j`; else `j`.
fn angles(all: &[Node], j: usize) -> usize {
    let mut open = 0i32;
    for (k, n) in all.iter().enumerate().skip(j).take(64) {
        open += match n.kind() {
            "<" => 1,
            ">" => -1,
            ">>" => -2,
            _ => 0,
        };
        if open <= 0 {
            return if k == j { j } else { k + 1 };
        }
    }
    j
}
