//! What a Rust file tells about types: enough to know whose method `x.save()` is when `x` is
//! a parameter, a field of a struct of the file, or made by `Type::new()`. Nothing is
//! inferred past that: a value of unknown type stays unknown.

use std::collections::HashMap;

use tree_sitter::Node;

use super::common::is_capitalized;
use super::rust::{Scope, Ty, Walker, K};
use super::rust_noise::{is_prelude, DEREFS, SAME};
use super::rust_use::MAX_SEGMENTS;

/// Links of a chain (`a.b().c`) looked at for the type of a value.
const MAX_HINT: u32 = 8;

fn path_ty(path: &str) -> Ty {
    Ty::Path(format!("{path}.").into())
}

impl<'a> Walker<'a> {
    pub fn field_types(&mut self) {
        for s in std::mem::take(&mut self.structs) {
            let (Some(name), Some(body)) = (self.fld(s, self.tb.f.name), self.fld(s, self.tb.f.body)) else { continue };
            let owner = self.t(name);
            self.push_generics(s);
            for c in self.kids(body, false) {
                if let (Some(n), Some(t)) = (self.fld(c, self.tb.f.name), self.fld(c, self.tb.f.ty)) {
                    let ty = self.type_hint(t, 0);
                    self.fields.insert((owner, self.t(n)), ty);
                }
            }
            self.generics.pop();
        }
    }

    /// The generic names of an item, each as its first bound: `T: Store` is a `Store`.
    pub fn push_generics(&mut self, n: Node<'a>) {
        let f = &self.tb.f;
        let mut names: HashMap<&'a str, Ty> = HashMap::new();
        let Some(params) = self.fld(n, f.tparams) else {
            self.generics.push(names);
            return;
        };
        let bound = |w: &Self, b: Option<Node<'a>>| {
            let path = b.and_then(|b| b.named_child(0)).and_then(|b| w.path_text(b));
            path.filter(|p| !is_prelude(p)).map_or(Ty::Unknown, |p| path_ty(&p))
        };
        for c in self.kids(params, false) {
            if let Some(name) = self.fld(c, f.name).filter(|x| self.k(*x) == K::TypeIdent) {
                names.insert(self.t(name), bound(self, self.fld(c, f.bounds)));
            }
        }
        for w in self.kids(n, false).into_iter().filter(|w| w.kind() == "where_clause").collect::<Vec<_>>() {
            for c in self.kids(w, false) {
                let Some(left) = self.fld(c, f.left) else { continue };
                // Only its own names: `where Store: Clone` does not make `Store` generic.
                if let Some(ty) = names.get_mut(self.t(left)).filter(|t| **t == Ty::Unknown) {
                    *ty = bound(self, self.fld(c, f.bounds));
                }
            }
        }
        self.generics.push(names);
    }

    pub fn generic(&self, name: &str) -> Option<&Ty> {
        self.generics.iter().rev().find_map(|g| g.get(name))
    }

    /// Is `name` the prelude's in this file?
    pub fn is_std_name(&self, name: &str) -> bool {
        is_prelude(name) && !self.own.contains(name)
    }

    /// The type a type node is about, without what wraps it.
    fn unwrapped(&self, n: Node<'a>) -> Option<Node<'a>> {
        let f = &self.tb.f;
        match n.kind() {
            "reference_type" | "higher_ranked_trait_bound" => self.fld(n, f.ty),
            "dynamic_type" | "abstract_type" => self.fld(n, f.tr),
            "bounded_type" => n.named_child(0),
            _ => None,
        }
    }

    /// The dotted path of a type, without its arguments: `&fmt::Foo<T>` -> `fmt.Foo`.
    pub fn path_text(&self, n: Node<'a>) -> Option<String> {
        let mut at = n;
        for _ in 0..MAX_SEGMENTS {
            at = match self.k(at) {
                K::TypeIdent | K::Ident | K::Primitive => return Some(self.t(at).to_string()),
                K::ScopedType | K::Scoped => return self.segments(at).map(|(segs, _)| segs.join(".")),
                K::GenericType => self.fld(at, self.tb.f.ty)?,
                _ => self.unwrapped(at)?,
            };
        }
        None
    }

    /// What methods a value of this type has.
    pub fn type_hint(&self, n: Node<'a>, depth: u32) -> Ty {
        let f = &self.tb.f;
        if depth > MAX_HINT {
            return Ty::Unknown;
        }
        match self.k(n) {
            K::Primitive => Ty::Std,
            K::TypeIdent => match self.t(n) {
                "Self" => Ty::Own,
                name => match self.generic(name) {
                    Some(t) => t.clone(),
                    None if self.is_std_name(name) => Ty::Std,
                    None => path_ty(name),
                },
            },
            K::ScopedType => self.path_text(n).map_or(Ty::Unknown, |p| path_ty(&p)),
            K::GenericType => {
                let Some(t) = self.fld(n, f.ty) else { return Ty::Unknown };
                let name = self.path_text(t).unwrap_or_default();
                // `Box<T>` has the methods of `T`.
                if DEREFS.contains(&name.rsplit('.').next().unwrap_or("")) {
                    let args = self.fld(n, f.targs);
                    let mut c = n.walk();
                    let first = args.and_then(|a| a.named_children(&mut c).find(|x| self.k(*x) != K::Skip));
                    return first.map_or(Ty::Unknown, |x| self.type_hint(x, depth + 1));
                }
                self.type_hint(t, depth + 1)
            }
            _ => match n.kind() {
                "tuple_type" | "array_type" | "unit_type" | "function_type" | "never_type" => Ty::Std,
                _ => self.unwrapped(n).map_or(Ty::Unknown, |t| self.type_hint(t, depth + 1)),
            },
        }
    }

    /// The type of `value.field`, when its struct is in this file.
    pub fn field_hint(&self, of: &Ty, field: &str, sc: &Scope) -> Ty {
        let owner = match of {
            Ty::Own => sc.owner.as_ref().map(|o| o.name.as_str()),
            Ty::Path(p) => p.trim_end_matches('.').rsplit('.').next(),
            _ => None,
        };
        owner.and_then(|o| self.fields.get(&(o, field))).cloned().unwrap_or(Ty::Unknown)
    }

    pub fn name_hint(&self, name: &str) -> Ty {
        self.locals.get(name).cloned().unwrap_or(Ty::Unknown)
    }

    /// The type of a value, as far as the file tells it.
    pub fn value_hint(&self, n: Node<'a>, sc: &Scope, depth: u32) -> Ty {
        let f = &self.tb.f;
        if depth > MAX_HINT {
            return Ty::Unknown;
        }
        let inner = |x: Option<Node<'a>>| x.map_or(Ty::Unknown, |x| self.value_hint(x, sc, depth + 1));
        match self.k(n) {
            K::This => Ty::Own,
            K::Skip => Ty::Std, // a literal
            K::Ident => self.name_hint(self.t(n)),
            K::Field => self.field_hint(&inner(self.fld(n, f.value)), self.fld(n, f.field).map_or("", |x| self.t(x)), sc),
            K::StructExpr => self.fld(n, f.name).map_or(Ty::Unknown, |t| self.type_hint(t, 0)),
            K::Call => {
                let Some(func) = self.fld(n, f.function) else { return Ty::Unknown };
                match self.k(func) {
                    K::Scoped => self.segments(func).map_or(Ty::Unknown, |(segs, _)| self.made_by(&segs)),
                    K::Ident if is_capitalized(self.t(func)) && !self.is_std_name(self.t(func)) => path_ty(self.t(func)),
                    K::Field if self.fld(func, f.field).is_some_and(|m| SAME.contains(&self.t(m))) => {
                        // Of an `Option<T>` it gives a `T`: not known here.
                        Some(inner(self.fld(func, f.value))).filter(|t| *t != Ty::Std).unwrap_or(Ty::Unknown)
                    }
                    _ => Ty::Unknown,
                }
            }
            _ => match n.kind() {
                "try_expression" | "await_expression" | "parenthesized_expression" | "unary_expression" => inner(n.named_child(0)),
                "reference_expression" => inner(self.fld(n, f.value)),
                "type_cast_expression" => self.fld(n, f.ty).map_or(Ty::Unknown, |t| self.type_hint(t, 0)),
                _ => Ty::Unknown,
            },
        }
    }

    /// What `Type::make(…)` gives, by the path called: most often a `Type`. When it is not,
    /// the method is not found on `Type` and nothing exact is claimed.
    pub fn made_by(&self, segs: &[&'a str]) -> Ty {
        let [head @ .., ty, make] = segs else { return Ty::Unknown };
        match *ty {
            "Self" => Ty::Own,
            t if !is_capitalized(t) || is_capitalized(make) => Ty::Unknown,
            t if head.is_empty() && self.is_std_name(t) => Ty::Unknown,
            t => match self.generic(t).filter(|_| head.is_empty()) {
                Some(bound) => bound.clone(),
                None => path_ty(&segs[..segs.len() - 1].join(".")),
            },
        }
    }
}
