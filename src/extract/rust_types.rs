//! What a Rust file tells about types: enough to know whose method `x.save()` is when `x` is
//! a parameter, a field of a struct of the file, or made by `Type::new()`. Nothing is
//! inferred past that: a value of unknown type stays unknown.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use tree_sitter::Node;

use super::common::{is_capitalized, join_qual};
use super::rust::{Scope, Walker, K};
use super::rust_noise::{is_prelude, DEREFS, SAME};
use super::rust_use::MAX_SEGMENTS;

/// Links of a chain (`a.b().c`) looked at for the type of a value.
const MAX_HINT: u32 = 8;

/// What the file itself tells about the type of a value.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Ty {
    Unknown,
    /// Primitive or of the standard library: no method of it is ours.
    Std,
    /// `self`.
    Own,
    /// A path as a receiver: `store.Store.`.
    Path(Rc<str>),
    /// Most likely that: what `Type::new()` of another file gives.
    Guess(Rc<str>),
    /// `Option` or `Result` of it.
    Maybe(Rc<Ty>),
}

impl Ty {
    fn path(path: &str) -> Ty {
        Ty::Path(format!("{path}.").into())
    }

    /// The same type with its path rewritten.
    fn map(&self, f: &dyn Fn(&Ty) -> Ty) -> Ty {
        match self {
            Ty::Maybe(t) => Ty::Maybe(t.map(f).into()),
            t => f(t),
        }
    }

    fn guessed(&self) -> Ty {
        self.map(&|t| match t {
            Ty::Path(p) => Ty::Guess(p.clone()),
            t => t.clone(),
        })
    }

    /// After `?` or `unwrap()`.
    fn content(self) -> Ty {
        match self {
            Ty::Maybe(t) => (*t).clone(),
            Ty::Guess(p) => Ty::Guess(p), // of `Type::new()`, whatever it is wrapped in
            _ => Ty::Unknown,
        }
    }

    /// As written in the inline module `from`, for a type written in module `at`.
    fn seen_from(&self, at: &str, from: &str) -> Ty {
        if at == from {
            return self.clone();
        }
        let mods = |m: &'_ str| m.split('.').filter(|s| !s.is_empty()).map(String::from).collect::<Vec<_>>();
        let (at, from) = (mods(at), mods(from));
        let both = at.iter().zip(&from).take_while(|(a, b)| a == b).count();
        let up = if from.len() == both { "self.".to_string() } else { "super.".repeat(from.len() - both) };
        let to = at[both..].iter().fold(up, |s, m| s + m + ".");
        let moved = |p: &str| match p.split('.').next() {
            Some("crate" | "") => p.into(),
            _ => format!("{to}{}", p.strip_prefix("self.").unwrap_or(p)).into(),
        };
        self.map(&|t| match t {
            Ty::Path(p) => Ty::Path(moved(p)),
            t => t.clone(),
        })
    }
}

/// The types of a file and what it tells about them. A type goes by its place, `module.Type`.
#[derive(Default)]
pub(super) struct Known<'a> {
    pub mods: HashSet<String>,
    pub types: HashSet<String>,
    /// What modules see of the one above, by `use super::name` or `*`: `module:name`.
    pub ups: HashSet<String>,
    /// Structs, and `impl` and `trait` blocks, with their module.
    pub structs: Vec<(String, Node<'a>)>,
    pub impls: Vec<(String, Node<'a>)>,
    /// The imports each `use` of a module made (a range), until its scope is known.
    pub uses: HashMap<usize, std::ops::Range<usize>>,
    /// Symbols with a `use` inside, and the `level` of those imports.
    pub scopes: HashMap<usize, u32>,
    /// Names that mean something else in the function being read, and their order.
    hidden: HashSet<&'a str>,
    trail: Vec<&'a str>,
    fields: HashMap<String, HashMap<&'a str, Ty>>,
    /// What the functions of a type without `self` give, and the module that says so.
    makes: HashMap<String, HashMap<&'a str, (String, Ty)>>,
}

impl<'a> Known<'a> {
    pub fn hide(&mut self, name: &'a str) {
        if self.hidden.insert(name) {
            self.trail.push(name);
        }
    }

    pub fn hidden(&self) -> usize {
        self.trail.len()
    }

    /// Back to the first `n` hidden names.
    pub fn show(&mut self, n: usize) {
        for name in self.trail.drain(n..) {
            self.hidden.remove(name);
        }
    }
}

/// First words of the names of functions that give their own type (or it in a `Result`): in
/// some 3,400 files of published crates, nine of ten do.
const CONSTRUCTORS: [&str; 8] = ["new", "default", "from", "with", "open", "try", "empty", "load"];

fn is_constructor(name: &str) -> bool {
    CONSTRUCTORS.contains(&name.split('_').next().unwrap_or(name))
}

/// The module above.
fn up(module: &mut String) -> Option<()> {
    if module.is_empty() {
        return None;
    }
    module.truncate(module.rfind('.').unwrap_or(0));
    Some(())
}

fn segs(path: &str) -> Vec<&str> {
    path.trim_end_matches('.').split('.').collect()
}

impl<'a> Walker<'a> {
    /// The fields of the structs, and what the functions of `impl` and `trait` blocks give.
    pub fn learn(&mut self) {
        let f = &self.tb.f;
        for (module, s) in std::mem::take(&mut self.known.structs) {
            let (Some(name), Some(body)) = (self.fld(s, f.name), self.fld(s, f.body)) else { continue };
            let owner = self.t(name);
            self.push_generics(s);
            for c in self.kids(body, false) {
                if let (Some(n), Some(t)) = (self.fld(c, f.name), self.fld(c, f.ty)) {
                    let field = self.t(n);
                    let ty = self.type_hint(t, 0).map(&|t| if *t == Ty::Own { Ty::path(owner) } else { t.clone() });
                    let all = self.known.fields.entry(join_qual(&module, owner)).or_default();
                    // Two of one name (`#[cfg]`) that differ: not known.
                    all.entry(field).and_modify(|x| if *x != ty { *x = Ty::Unknown }).or_insert(ty);
                }
            }
            self.generics.pop();
        }
        for (module, b) in std::mem::take(&mut self.known.impls) {
            let of = self.fld(b, if self.k(b) == K::Trait { f.name } else { f.ty });
            let Some(of) = of.and_then(|t| self.path_text(t)).and_then(|p| self.key(&module, &segs(&p))) else { continue };
            let Some(body) = self.fld(b, f.body) else { continue };
            self.push_generics(b);
            for c in self.kids(body, false) {
                let name = self.fld(c, f.name).filter(|_| self.k(c) == K::Fn);
                let (Some(name), Some(params)) = (name, self.fld(c, f.params)) else { continue };
                if self.kids(params, false).iter().any(|p| p.kind() == "self_parameter") {
                    continue;
                }
                self.push_generics(c);
                let ty = self.fld(c, f.ret).map_or(Ty::Std, |t| self.type_hint(t, 0));
                self.generics.pop();
                // `Self` is the same from any module.
                let at = if ty.seen_from("a", "b") == ty { String::new() } else { module.clone() };
                let (make, gives) = (self.t(name), (at, ty));
                let all = self.known.makes.entry(of.clone()).or_default();
                all.entry(make).and_modify(|x| if *x != gives { x.1 = Ty::Unknown }).or_insert(gives);
            }
            self.generics.pop();
        }
    }

    /// The type of this file that a path in `module` means.
    fn place(&self, module: &str, path: &[&str]) -> Option<String> {
        let (name, path) = path.split_last()?;
        let mut at = module.to_string();
        for s in path {
            match *s {
                "self" => {}
                "super" => up(&mut at)?,
                s => {
                    at = join_qual(&at, s);
                    self.known.mods.get(&at)?;
                }
            }
        }
        loop {
            let place = join_qual(&at, name);
            if self.known.types.contains(&place) {
                return Some(place);
            }
            let ups = &self.known.ups;
            if !path.is_empty() || !(ups.contains(&format!("{at}:{name}")) || ups.contains(&format!("{at}:*"))) {
                return None;
            }
            up(&mut at)?;
        }
    }

    /// What a type goes by in `makes`: its place, or the path when it is of another file.
    fn key(&self, module: &str, path: &[&str]) -> Option<String> {
        if self.known.hidden.contains(path.first()?) {
            return None;
        }
        Some(self.place(module, path).unwrap_or_else(|| format!("{module}:{}", path.join("."))))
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
            path.filter(|p| !is_prelude(p)).map_or(Ty::Unknown, |p| Ty::path(&p))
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
                    None => Ty::path(name),
                },
            },
            K::ScopedType => self.path_text(n).map_or(Ty::Unknown, |p| Ty::path(&p)),
            K::GenericType => {
                let Some(t) = self.fld(n, f.ty) else { return Ty::Unknown };
                let name = self.path_text(t).unwrap_or_default();
                let name = name.rsplit('.').next().unwrap_or("");
                let maybe = matches!(name, "Option" | "Result");
                if !maybe && !DEREFS.contains(&name) {
                    return self.type_hint(t, depth + 1);
                }
                let args = self.fld(n, f.targs);
                let mut c = n.walk();
                let first = args.and_then(|a| a.named_children(&mut c).find(|x| self.k(*x) != K::Skip));
                let ty = first.map_or(Ty::Unknown, |x| self.type_hint(x, depth + 1));
                // `Box<T>` has the methods of `T`.
                if maybe { Ty::Maybe(ty.into()) } else { ty }
            }
            _ => match n.kind() {
                "tuple_type" | "array_type" | "unit_type" | "function_type" | "never_type" => Ty::Std,
                _ => self.unwrapped(n).map_or(Ty::Unknown, |t| self.type_hint(t, depth + 1)),
            },
        }
    }

    /// The type of `value.field`, when its struct is in this file.
    pub fn field_hint(&self, of: &Ty, field: &str, sc: &Scope) -> Ty {
        let path = match of {
            Ty::Own => sc.owner.as_ref().map(|o| o.path()),
            Ty::Path(p) | Ty::Guess(p) => Some(&**p),
            _ => None,
        };
        let place = path.map(segs).filter(|p| !self.known.hidden.contains(p[0])).and_then(|p| self.place(&sc.module, &p));
        let Some((mut at, ty)) = place.and_then(|p| Some((p.clone(), self.known.fields.get(&p)?.get(field)?))) else {
            return Ty::Unknown;
        };
        up(&mut at);
        let ty = ty.seen_from(&at, &sc.module);
        if matches!(of, Ty::Guess(_)) { ty.guessed() } else { ty }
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
                    K::Scoped => self.segments(func).map_or(Ty::Unknown, |(segs, _)| self.made_by(&segs, sc)),
                    K::Ident if is_capitalized(self.t(func)) && !self.is_std_name(self.t(func)) => Ty::path(self.t(func)),
                    K::Field => match self.fld(func, f.field).map_or("", |m| self.t(m)) {
                        "unwrap" | "expect" => inner(self.fld(func, f.value)).content(),
                        // Of a `RefCell<T>` it gives a `T`: not known here.
                        m if SAME.contains(&m) => Some(inner(self.fld(func, f.value))).filter(|t| *t != Ty::Std).unwrap_or(Ty::Unknown),
                        _ => Ty::Unknown,
                    },
                    _ => Ty::Unknown,
                }
            }
            _ => match n.kind() {
                "try_expression" => inner(n.named_child(0)).content(),
                "unary_expression" => {
                    let of = n.named_child(0);
                    let twice = of.is_some_and(|x| x.kind() == "unary_expression");
                    // `**self` is what `Self` leads to.
                    Some(inner(of)).filter(|t| !twice || *t != Ty::Own).unwrap_or(Ty::Unknown)
                }
                "await_expression" | "parenthesized_expression" => inner(n.named_child(0)),
                "reference_expression" => inner(self.fld(n, f.value)),
                "type_cast_expression" => self.fld(n, f.ty).map_or(Ty::Unknown, |t| self.type_hint(t, 0)),
                _ => Ty::Unknown,
            },
        }
    }

    /// What `Type::make(…)` gives: what `make` declares when it is in this file; else, a
    /// guess for the names of constructors.
    pub fn made_by(&self, path: &[&'a str], sc: &Scope) -> Ty {
        let [head @ .., ty, make] = path else { return Ty::Unknown };
        if is_capitalized(make) || !is_capitalized(ty) || head.is_empty() && self.is_std_name(ty) {
            return Ty::Unknown;
        }
        let of = match self.generic(ty).filter(|_| head.is_empty()) {
            Some(bound) => bound.clone(),
            None if head.is_empty() && *ty == "Self" => match &sc.owner {
                Some(o) => Ty::path(o.path()),
                None => return Ty::Unknown,
            },
            None => Ty::path(&path[..path.len() - 1].join(".")),
        };
        let Ty::Path(p) = &of else { return Ty::Unknown };
        let made = self.key(&sc.module, &segs(p)).and_then(|k| self.known.makes.get(&k)?.get(make));
        match made {
            Some((at, ty)) => ty.seen_from(at, &sc.module).map(&|t| if *t == Ty::Own { of.clone() } else { t.clone() }),
            None if is_constructor(make) => of.guessed(),
            None => Ty::Unknown,
        }
    }
}
