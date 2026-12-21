//! Rust extractor: items and code. Imports are in `rust_use.rs`, what the file tells about
//! types in `rust_types.rs`, paths and macro calls in `rust_refs.rs`, and names that are
//! never ours in `rust_noise.rs`.
//!
//! How facts are written, for `resolve/rust.rs`:
//! - A method is `Type.method` and its first base says whose it is: `impl=super.Type`. In
//!   `impl Trait for Type` a second base names what it implements: `Trait.method`.
//! - Receivers: `a.Type.` (with the last dot) is a path, or a value of a type the file tells;
//!   `self` a method of the enclosing type; `?` a value of unknown type; `!` a macro.
//! - Paths of imports start at the file's own module, also those inside `mod x { … }`.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::OnceLock;

use tree_sitter::{Node, TreeCursor};

use super::common::{
    cap, collapse_ws, collect_errors, end_line, field_ids, first_line, is_capitalized, is_test_path, join_qual,
    kind_table, language, line, parse, skip_reason, Qualnames, MAX_DEPTH, MAX_DISPLAY,
};
use crate::model::{Extractor, FileFacts, Lang, SymbolFact, SymbolKind};

pub struct RustExtractor;

impl Extractor for RustExtractor {
    fn lang(&self) -> Lang {
        Lang::Rust
    }

    fn extract(&self, path: &str, source: &[u8]) -> FileFacts {
        let mut facts = FileFacts { is_test: is_test_path(path), ..Default::default() };
        if let Some(why) = skip_reason(source) {
            facts.skipped = Some(why.into());
            return facts;
        }
        let Some(tree) = parse(Lang::Rust, source) else {
            facts.errors.push((1, "parser refused the file".into()));
            return facts;
        };
        let root = tree.root_node();
        collect_errors(root, &mut facts.errors);
        let mut w = Walker {
            src: source,
            tb: tables(),
            facts,
            quals: Qualnames::default(),
            own: HashSet::new(),
            fields: HashMap::new(),
            structs: Vec::new(),
            locals: Locals::default(),
            generics: Vec::new(),
            impls: Vec::new(),
            heads: Vec::new(),
            depth_hit: false,
            cursor: root.walk(),
        };
        w.survey(root, &[], 0);
        w.field_types();
        let top = Scope { sym: None, prefix: String::new(), kind: ScopeKind::Module, owner: None };
        w.items(root, &top, 0);
        w.finish()
    }
}

/// Node kinds the walker dispatches on (everything else is `Other`: visit the children).
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(super) enum K {
    #[default]
    Other,
    Skip,
    Comment,
    Attr,
    InnerAttr,
    Fn,
    Struct,
    Enum,
    Trait,
    TypeItem,
    AssocType,
    Const,
    Mod,
    Impl,
    MacroDef,
    Use,
    ExternCrate,
    Block,
    Let,
    LetCondition,
    Closure,
    MatchArm,
    If,
    For,
    Call,
    Macro,
    StructExpr,
    Field,
    Ident,
    Scoped,
    TypeIdent,
    ScopedType,
    GenericType,
    Bracketed,
    TypeBinding,
    TypeParams,
    Tokens,
    This,
    Crate,
    Super,
    Meta,
    Primitive,
}

field_ids!(pub(super) struct F {
    name = "name", body = "body", ty = "type", value = "value", params = "parameters",
    ret = "return_type", tparams = "type_parameters", tr = "trait", bounds = "bounds",
    path = "path", list = "list", alias = "alias", argument = "argument", function = "function",
    arguments = "arguments", targs = "type_arguments", pattern = "pattern", condition = "condition",
    consequence = "consequence", alternative = "alternative", field = "field", mac = "macro",
    left = "left", right = "right", doc = "doc", outer = "outer",
});

pub(super) struct Tables {
    kinds: Vec<K>,
    pub f: F,
}

fn tables() -> &'static Tables {
    static T: OnceLock<Tables> = OnceLock::new();
    T.get_or_init(|| {
        use K::*;
        let kinds = kind_table(
            Lang::Rust,
            &[
                ("line_comment", Comment), ("block_comment", Comment), ("attribute_item", Attr),
                ("inner_attribute_item", InnerAttr), ("function_item", Fn), ("function_signature_item", Fn),
                ("struct_item", Struct), ("union_item", Struct), ("enum_item", Enum), ("trait_item", Trait),
                ("type_item", TypeItem), ("associated_type", AssocType), ("const_item", Const),
                ("static_item", Const), ("mod_item", Mod), ("impl_item", Impl), ("macro_definition", MacroDef),
                ("use_declaration", Use), ("extern_crate_declaration", ExternCrate), ("block", Block),
                ("let_declaration", Let), ("let_condition", LetCondition), ("closure_expression", Closure),
                ("match_arm", MatchArm), ("if_expression", If), ("while_expression", If), ("for_expression", For),
                ("call_expression", Call), ("macro_invocation", Macro), ("struct_expression", StructExpr),
                ("field_expression", Field), ("identifier", Ident), ("scoped_identifier", Scoped),
                ("type_identifier", TypeIdent), ("scoped_type_identifier", ScopedType),
                ("generic_type", GenericType), ("generic_type_with_turbofish", GenericType),
                ("bracketed_type", Bracketed), ("type_binding", TypeBinding), ("type_parameters", TypeParams),
                ("token_tree", Tokens), ("token_repetition", Tokens), ("self", This), ("crate", Crate),
                ("super", Super), ("metavariable", Meta), ("primitive_type", Primitive),
                ("visibility_modifier", Skip), ("string_literal", Skip), ("raw_string_literal", Skip),
                ("char_literal", Skip), ("integer_literal", Skip), ("float_literal", Skip),
                ("boolean_literal", Skip), ("lifetime", Skip), ("label", Skip), ("field_identifier", Skip),
            ],
        );
        Tables { kinds, f: F::new(&language(Lang::Rust)) }
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ScopeKind {
    Module,
    Fn,
    Impl,
    Trait,
}

pub(super) struct Scope {
    pub sym: Option<usize>,
    prefix: String,
    kind: ScopeKind,
    /// In `impl Type`: the type.
    pub owner: Option<Rc<Owner>>,
}

pub(super) struct Owner {
    pub name: String,
    /// The bases of each method: whose it is, and the trait.
    whose: String,
    of_trait: Option<String>,
}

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
}

/// The names bound by `let`, parameters and patterns, each until its block ends.
#[derive(Default)]
pub(super) struct Locals<'a> {
    all: HashMap<&'a str, Vec<(usize, Ty)>>,
    order: Vec<&'a str>,
    /// A nested `fn` does not see the locals below this.
    floor: usize,
}

impl<'a> Locals<'a> {
    fn bind(&mut self, name: &'a str, ty: Ty) {
        self.all.entry(name).or_default().push((self.order.len(), ty));
        self.order.push(name);
    }
    pub fn get(&self, name: &str) -> Option<&Ty> {
        self.all.get(name)?.last().filter(|l| l.0 >= self.floor).map(|l| &l.1)
    }
    fn release(&mut self, mark: usize) {
        for name in self.order.drain(mark..) {
            if let Some(v) = self.all.get_mut(name) {
                v.pop();
            }
        }
    }
}

/// Attributes and doc comments before an item.
#[derive(Default)]
pub(super) struct Lead {
    start: Option<u32>,
    doc: Option<String>,
    pub path: Option<String>,
    macro_export: bool,
}

pub(super) struct Walker<'a> {
    pub src: &'a [u8],
    pub tb: &'static Tables,
    pub facts: FileFacts,
    quals: Qualnames,
    /// Names of the prelude that this file defines or imports: here they are ours.
    pub own: HashSet<&'a str>,
    /// `(struct, field)` -> its type.
    pub fields: HashMap<(&'a str, &'a str), Ty>,
    pub structs: Vec<Node<'a>>,
    pub locals: Locals<'a>,
    pub generics: Vec<HashMap<&'a str, Ty>>,
    /// `impl Trait for Type`: the qualname `Type` has if it is in this file, and the trait.
    impls: Vec<(String, String)>,
    /// The refs in the head of an `impl` (a range), and the qualname of its type as above.
    heads: Vec<(std::ops::Range<usize>, String)>,
    pub depth_hit: bool,
    /// One cursor for every listing of children.
    cursor: TreeCursor<'a>,
}

/// How a path is used.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Use {
    Call,
    Value,
    Type,
    Build,
}

impl<'a> Walker<'a> {
    fn finish(mut self) -> FileFacts {
        if self.depth_hit {
            self.facts.errors.push((1, format!("nesting deeper than {MAX_DEPTH}: inner refs skipped")));
        }
        if !self.heads.is_empty() {
            let is_type = |s: &SymbolFact| matches!(s.kind, SymbolKind::Class | SymbolKind::Enum | SymbolKind::Interface);
            let all = self.facts.symbols.iter().enumerate().filter(|(_, s)| is_type(s));
            let types: HashMap<String, usize> = all.map(|(i, s)| (s.qualname.clone(), i)).collect();
            // `impl Type` beside its type is no use of it.
            for (refs, _) in self.heads.iter().filter(|h| types.contains_key(&h.1)) {
                self.facts.refs[refs.clone()].iter_mut().for_each(|r| r.name.clear());
            }
            for (of, base) in std::mem::take(&mut self.impls) {
                let ours = types.get(&of).map(|&i| &mut self.facts.symbols[i]);
                if let Some(s) = ours.filter(|s| !s.bases.contains(&base)) {
                    s.bases.push(base);
                }
            }
        }
        self.facts.imports.sort_by_key(|i| i.line);
        // What comes from the standard library is no use of ours.
        let is_std = |m: &str| matches!(m.trim_start_matches("::").split("::").next(), Some("std" | "core" | "alloc"));
        let std: HashSet<&str> =
            self.facts.imports.iter().filter(|i| is_std(&i.module)).map(|i| i.local.as_str()).collect();
        self.facts.refs.retain(|r| {
            let head = r.receiver.as_deref().map_or(Some(r.name.as_str()), |v| v.split_once('.').map(|(h, _)| h));
            !r.name.is_empty() && !head.is_some_and(|h| std.contains(h))
        });
        self.facts
    }

    #[inline]
    pub fn k(&self, n: Node) -> K {
        self.tb.kinds.get(n.kind_id() as usize).copied().unwrap_or_default()
    }

    #[inline]
    pub fn fld(&self, n: Node<'a>, id: u16) -> Option<Node<'a>> {
        n.child_by_field_id(id)
    }

    /// An identifier, without `r#`.
    pub fn t(&self, n: Node) -> &'a str {
        let s = std::str::from_utf8(&self.src[n.byte_range()]).unwrap_or("");
        s.strip_prefix("r#").unwrap_or(s)
    }

    /// The children of a node; `all` also gives the punctuation.
    pub fn kids(&mut self, n: Node<'a>, all: bool) -> Vec<Node<'a>> {
        let mut out = Vec::new();
        self.cursor.reset(n);
        if self.cursor.goto_first_child() {
            loop {
                let c = self.cursor.node();
                if all || c.is_named() {
                    out.push(c);
                }
                if !self.cursor.goto_next_sibling() {
                    break;
                }
            }
        }
        out
    }

    // ---- items -------------------------------------------------------------

    /// Is `n` an attribute or a comment? Then `lead` takes it.
    pub fn lead(&self, n: Node<'a>, lead: &mut Lead) -> bool {
        let f = &self.tb.f;
        match self.k(n) {
            K::Attr => {
                lead.start.get_or_insert(line(n));
                let Some(a) = n.named_child(0) else { return true };
                match a.named_child(0).map_or("", |x| self.t(x)) {
                    "path" => {
                        let lit = self.fld(a, f.value).map_or("", |v| self.t(v));
                        lead.path = Some(lit.trim_matches('"').replace("\\\\", "/")).filter(|p| !p.is_empty());
                    }
                    "macro_export" => lead.macro_export = true,
                    _ => {}
                }
                true
            }
            K::Comment => {
                let doc = self.fld(n, f.doc).filter(|_| lead.doc.is_none() && self.fld(n, f.outer).is_some());
                if let Some(d) = doc {
                    let text = String::from_utf8_lossy(&self.src[d.byte_range()]);
                    let mut lines = text.lines().map(|l| l.trim().trim_start_matches('*').trim());
                    lead.doc = lines.find(|l| !l.is_empty()).map(|l| cap(l, MAX_DISPLAY));
                }
                true
            }
            _ => false,
        }
    }

    /// The items or statements inside `n`, in order.
    fn items(&mut self, n: Node<'a>, sc: &Scope, depth: u32) {
        let mut lead = Lead::default();
        for c in self.kids(n, false) {
            if self.lead(c, &mut lead) {
                continue;
            }
            let attrs = std::mem::take(&mut lead);
            if !self.item(c, &attrs, sc, depth + 1) {
                self.visit(c, sc, depth + 1);
            }
        }
    }

    fn item(&mut self, n: Node<'a>, lead: &Lead, sc: &Scope, depth: u32) -> bool {
        if depth > MAX_DEPTH {
            self.depth_hit = true;
            return true;
        }
        match self.k(n) {
            K::Fn => self.function(n, lead, sc, depth),
            K::Struct | K::Enum | K::Trait | K::TypeItem => self.type_item(n, lead, sc, depth),
            K::Const => self.constant(n, lead, sc, depth),
            K::Mod => self.module(n, lead, sc, depth),
            K::Impl => self.implementation(n, sc, depth),
            K::MacroDef => self.macro_def(n, lead, sc, depth),
            // Those of a module were read by `survey`.
            K::Use if sc.kind != ScopeKind::Module => self.import(n, &[]),
            K::Use | K::ExternCrate => {}
            K::InnerAttr => {
                if sc.sym.is_none() && n.named_child(0).is_some_and(|a| collapse_ws(self.t(a)) == "cfg(test)") {
                    self.facts.is_test = true;
                }
            }
            _ => return false,
        }
        true
    }

    pub fn is_public(&self, n: Node<'a>) -> bool {
        n.named_child(0).is_some_and(|c| c.kind() == "visibility_modifier")
    }

    fn symbol(&mut self, n: Node<'a>, name: &str, kind: SymbolKind, lead: &Lead, sc: &Scope) -> usize {
        let owner = sc.owner.as_ref().filter(|_| sc.kind == ScopeKind::Impl);
        let of_trait = owner.and_then(|o| o.of_trait.as_ref());
        let bases = owner.map(|o| o.whose.clone()).into_iter().chain(of_trait.map(|t| format!("{t}.{name}"))).collect();
        let exported = self.is_public(n) || of_trait.is_some() || sc.kind == ScopeKind::Trait || lead.macro_export;
        self.facts.symbols.push(SymbolFact {
            kind,
            name: name.to_string(),
            qualname: self.quals.unique(join_qual(&sc.prefix, name)),
            start_line: lead.start.unwrap_or(line(n)),
            end_line: end_line(n),
            parent: sc.sym,
            signature: first_line(n, self.src),
            doc: lead.doc.clone(),
            exported,
            bases,
            decorators: Vec::new(),
        });
        self.facts.symbols.len() - 1
    }

    /// The scope of what is written inside symbol `idx`.
    fn within(&self, idx: usize, kind: ScopeKind, sc: &Scope) -> Scope {
        Scope { sym: Some(idx), prefix: self.facts.symbols[idx].qualname.clone(), kind, owner: sc.owner.clone() }
    }

    fn function(&mut self, n: Node<'a>, lead: &Lead, sc: &Scope, depth: u32) {
        let f = &self.tb.f;
        let Some(name) = self.fld(n, f.name).filter(|x| self.k(*x) == K::Ident).map(|x| self.t(x)) else { return };
        let kind = match sc.kind {
            ScopeKind::Impl | ScopeKind::Trait => SymbolKind::Method,
            _ => SymbolKind::Function,
        };
        let idx = self.symbol(n, name, kind, lead, sc);
        let here = self.within(idx, ScopeKind::Fn, sc);
        let (mark, floor) = (self.locals.order.len(), self.locals.floor);
        self.locals.floor = mark;
        self.push_generics(n);
        if let Some(p) = self.fld(n, f.tparams) {
            self.visit(p, &here, depth + 1);
        }
        if let Some(p) = self.fld(n, f.params) {
            for p in self.kids(p, false) {
                self.param(p, &here, depth);
            }
        }
        if let Some(r) = self.fld(n, f.ret) {
            self.visit(r, &here, depth + 1);
        }
        self.where_clause(n, &here, depth);
        if let Some(b) = self.fld(n, f.body) {
            self.visit(b, &here, depth + 1);
        }
        self.generics.pop();
        self.locals.release(mark);
        self.locals.floor = floor;
    }

    fn param(&mut self, p: Node<'a>, sc: &Scope, depth: u32) {
        let f = &self.tb.f;
        let (pat, ty) = (self.fld(p, f.pattern), self.fld(p, f.ty));
        if self.k(p) == K::Attr || p.kind() == "self_parameter" {
            return;
        }
        let hint = ty.map_or(Ty::Unknown, |t| self.type_hint(t, 0));
        if let Some(t) = ty {
            self.visit(t, sc, depth + 1);
        }
        // A closure parameter without a type is a bare pattern.
        self.pattern(pat.unwrap_or(p), hint, sc, depth + 1);
    }

    fn where_clause(&mut self, n: Node<'a>, sc: &Scope, depth: u32) {
        for c in self.kids(n, false) {
            if c.kind() == "where_clause" {
                self.visit(c, sc, depth + 1);
            }
        }
    }

    fn type_item(&mut self, n: Node<'a>, lead: &Lead, sc: &Scope, depth: u32) {
        let f = &self.tb.f;
        let kind = match self.k(n) {
            K::Struct => SymbolKind::Class,
            K::Enum => SymbolKind::Enum,
            K::Trait => SymbolKind::Interface,
            _ => SymbolKind::TypeAlias,
        };
        self.push_generics(n);
        if kind == SymbolKind::TypeAlias && sc.kind == ScopeKind::Impl {
            if let Some(t) = self.fld(n, f.ty) {
                self.visit(t, sc, depth + 1); // `type Item = X;`: a use, not a definition
            }
        } else if let Some(name) = self.fld(n, f.name).map(|x| self.t(x)) {
            let idx = self.symbol(n, name, kind, lead, sc);
            let mut here = self.within(idx, sc.kind, sc);
            if let Some(b) = self.fld(n, f.bounds).filter(|_| kind == SymbolKind::Interface) {
                let bounds = self.kids(b, false);
                self.facts.symbols[idx].bases = bounds.into_iter().filter_map(|b| self.path_text(b)).collect();
            }
            if let Some(p) = self.fld(n, f.tparams) {
                self.visit(p, &here, depth + 1);
            }
            self.where_clause(n, &here, depth);
            for part in [self.fld(n, f.ty), self.fld(n, f.body)].into_iter().flatten() {
                if kind == SymbolKind::Interface {
                    here.kind = ScopeKind::Trait;
                    here.owner = None;
                    self.items(part, &here, depth + 1);
                } else {
                    self.visit(part, &here, depth + 1);
                }
            }
        }
        self.generics.pop();
    }

    fn constant(&mut self, n: Node<'a>, lead: &Lead, sc: &Scope, depth: u32) {
        let f = &self.tb.f;
        let name = self.fld(n, f.name).map_or("_", |x| self.t(x));
        let inner;
        let here = if name == "_" {
            sc
        } else {
            let idx = self.symbol(n, name, SymbolKind::Variable, lead, sc);
            inner = self.within(idx, ScopeKind::Fn, sc);
            &inner
        };
        for part in [self.fld(n, f.ty), self.fld(n, f.value)].into_iter().flatten() {
            self.visit(part, here, depth + 1);
        }
    }

    fn module(&mut self, n: Node<'a>, lead: &Lead, sc: &Scope, depth: u32) {
        let f = &self.tb.f;
        let (Some(name), Some(body)) = (self.fld(n, f.name).map(|x| self.t(x)), self.fld(n, f.body)) else { return };
        let idx = self.symbol(n, name, SymbolKind::Module, lead, sc);
        let here = self.within(idx, ScopeKind::Module, sc);
        self.items(body, &here, depth + 1);
    }

    fn implementation(&mut self, n: Node<'a>, sc: &Scope, depth: u32) {
        let f = &self.tb.f;
        let Some(ty) = self.fld(n, f.ty) else { return };
        self.push_generics(n);
        let whole = self.path_text(ty).unwrap_or_else(|| {
            // `impl T for (A, B)`: as written, without what would read as a path.
            let shown = String::from_utf8_lossy(&self.src[ty.byte_range()]).replace('.', "");
            cap(&collapse_ws(shown.trim_start_matches('&')), 40)
        });
        let name = whole.rsplit('.').next().unwrap_or("").to_string();
        let of_trait = self.fld(n, f.tr).and_then(|t| self.path_text(t));
        if let Some(t) = of_trait.as_ref().filter(|_| !whole.contains('.')) {
            self.impls.push((join_qual(&sc.prefix, &name), t.clone()));
        }
        let here = Scope {
            sym: sc.sym,
            prefix: join_qual(&sc.prefix, &name),
            kind: ScopeKind::Impl,
            owner: Some(Rc::new(Owner { whose: format!("impl={whole}"), of_trait, name })),
        };
        // Outside any method: the types named here belong to whoever holds the impl.
        for part in [self.fld(n, f.tr), Some(ty)].into_iter().flatten() {
            let head = self.head(part);
            if let Some(args) = self.fld(part, f.targs) {
                self.visit(args, sc, depth + 1);
            }
            let first = self.facts.refs.len();
            self.visit(head, sc, depth + 1);
            if !whole.contains('.') {
                self.heads.push((first..self.facts.refs.len(), here.prefix.clone()));
            }
        }
        if let Some(p) = self.fld(n, f.tparams) {
            self.visit(p, sc, depth + 1);
        }
        self.where_clause(n, sc, depth);
        if let Some(b) = self.fld(n, f.body) {
            self.items(b, &here, depth + 1);
        }
        self.generics.pop();
    }

    /// `Type<A>` without its arguments.
    fn head(&self, n: Node<'a>) -> Node<'a> {
        self.fld(n, self.tb.f.ty).filter(|_| self.k(n) == K::GenericType).unwrap_or(n)
    }

    fn macro_def(&mut self, n: Node<'a>, lead: &Lead, sc: &Scope, depth: u32) {
        let f = &self.tb.f;
        let Some(name) = self.fld(n, f.name).map(|x| self.t(x)) else { return };
        let idx = self.symbol(n, name, SymbolKind::Macro, lead, sc);
        let here = self.within(idx, ScopeKind::Fn, sc);
        for r in self.kids(n, false) {
            if let Some(t) = self.fld(r, f.right) {
                self.tokens(t, &here, depth + 1);
            }
        }
    }

    // ---- code --------------------------------------------------------------

    pub fn children(&mut self, n: Node<'a>, sc: &Scope, depth: u32) {
        for c in self.kids(n, false) {
            self.visit(c, sc, depth + 1);
        }
    }

    pub fn visit(&mut self, n: Node<'a>, sc: &Scope, depth: u32) {
        if depth > MAX_DEPTH {
            self.depth_hit = true;
            return;
        }
        match self.k(n) {
            K::Skip | K::Comment | K::Attr | K::Primitive | K::This | K::Crate | K::Super | K::Meta | K::Tokens => {}
            K::Ident | K::Scoped => self.path(n, Use::Value, sc, depth),
            K::TypeIdent | K::ScopedType => self.path(n, Use::Type, sc, depth),
            K::Call => self.call(n, sc, depth),
            K::Macro => self.macro_call(n, sc, depth),
            K::Field => {
                if let Some(v) = self.fld(n, self.tb.f.value) {
                    self.visit(v, sc, depth + 1);
                }
            }
            K::StructExpr => self.build(n, sc, depth),
            K::Let | K::LetCondition => self.binding(n, sc, depth),
            K::Block => {
                let mark = self.locals.order.len();
                self.items(n, sc, depth);
                self.locals.release(mark);
            }
            K::Closure | K::MatchArm | K::If | K::For => self.scoped(n, sc, depth),
            K::TypeBinding | K::AssocType | K::TypeParams => self.type_names(n, sc, depth),
            K::Bracketed | K::GenericType | K::Other => self.other(n, sc, depth),
            _ => {
                self.item(n, &Lead::default(), sc, depth);
            }
        }
    }

    /// Forms that define a type's name: only what they say about it is a use.
    fn type_names(&mut self, n: Node<'a>, sc: &Scope, depth: u32) {
        let holders = if self.k(n) == K::TypeParams { self.kids(n, false) } else { vec![n] };
        for h in holders {
            let name = self.fld(h, self.tb.f.name);
            for c in self.kids(h, false) {
                if Some(c) != name {
                    self.visit(c, sc, depth + 1);
                }
            }
        }
    }

    fn other(&mut self, n: Node<'a>, sc: &Scope, depth: u32) {
        let f = &self.tb.f;
        let parts = match n.kind() {
            "declaration_list" => return self.items(n, sc, depth),
            "enum_variant" => [self.fld(n, f.body), self.fld(n, f.value)],
            "parameter" => [self.fld(n, f.ty), None], // of a `fn(x: T)` type: it binds nothing
            _ => return self.children(n, sc, depth),
        };
        for part in parts.into_iter().flatten() {
            self.visit(part, sc, depth + 1);
        }
    }

    fn build(&mut self, n: Node<'a>, sc: &Scope, depth: u32) {
        let f = &self.tb.f;
        if let Some(t) = self.fld(n, f.name) {
            self.path(t, Use::Build, sc, depth);
        }
        if let Some(b) = self.fld(n, f.body) {
            self.children(b, sc, depth);
        }
    }

    /// `let p: T = v else { … };` and `let p = v` in a condition: the value does not see `p`.
    fn binding(&mut self, n: Node<'a>, sc: &Scope, depth: u32) {
        let f = &self.tb.f;
        let (ty, value) = (self.fld(n, f.ty), self.fld(n, f.value));
        let hint = match (ty, value) {
            (Some(t), _) => self.type_hint(t, 0),
            (None, Some(v)) => self.value_hint(v, sc, 0),
            _ => Ty::Unknown,
        };
        for part in [ty, value, self.fld(n, f.alternative)].into_iter().flatten() {
            self.visit(part, sc, depth + 1);
        }
        if let Some(p) = self.fld(n, f.pattern) {
            self.pattern(p, hint, sc, depth + 1);
        }
    }

    /// Forms whose names end with them.
    fn scoped(&mut self, n: Node<'a>, sc: &Scope, depth: u32) {
        let f = &self.tb.f;
        let mark = self.locals.order.len();
        let parts = match self.k(n) {
            K::Closure => {
                self.closure_params(n, sc, depth);
                [f.ret, f.body]
            }
            K::MatchArm => {
                self.arm_pattern(n, sc, depth);
                [f.value, f.value]
            }
            K::For => {
                self.for_head(n, sc, depth);
                [f.body, f.body]
            }
            _ => {
                self.visit_field(n, f.condition, sc, depth);
                [f.consequence, f.body]
            }
        };
        self.visit_field(n, parts[0], sc, depth);
        if parts[1] != parts[0] {
            self.visit_field(n, parts[1], sc, depth);
        }
        self.locals.release(mark);
        self.visit_field(n, f.alternative, sc, depth);
    }

    #[inline(always)]
    fn visit_field(&mut self, n: Node<'a>, field: u16, sc: &Scope, depth: u32) {
        if let Some(c) = self.fld(n, field) {
            self.visit(c, sc, depth + 1);
        }
    }

    fn closure_params(&mut self, n: Node<'a>, sc: &Scope, depth: u32) {
        let Some(params) = self.fld(n, self.tb.f.params) else { return };
        for p in self.kids(params, false) {
            self.param(p, sc, depth);
        }
    }

    fn for_head(&mut self, n: Node<'a>, sc: &Scope, depth: u32) {
        self.visit_field(n, self.tb.f.value, sc, depth);
        if let Some(p) = self.fld(n, self.tb.f.pattern) {
            self.pattern(p, Ty::Unknown, sc, depth + 1);
        }
    }

    /// `pattern if condition`.
    fn arm_pattern(&mut self, n: Node<'a>, sc: &Scope, depth: u32) {
        let Some(p) = self.fld(n, self.tb.f.pattern) else { return };
        let guard = self.fld(p, self.tb.f.condition);
        if let Some(first) = p.named_child(0).filter(|x| Some(*x) != guard) {
            self.pattern(first, Ty::Unknown, sc, depth + 1);
        }
        if let Some(g) = guard {
            self.visit(g, sc, depth + 1);
        }
    }

    /// Bind the names of a pattern and count the types it takes apart. `ty`: of the whole.
    fn pattern(&mut self, n: Node<'a>, ty: Ty, sc: &Scope, depth: u32) {
        if depth > MAX_DEPTH {
            self.depth_hit = true;
            return;
        }
        match self.k(n) {
            K::Ident if !is_capitalized(self.t(n)) => self.locals.bind(self.t(n), ty),
            K::Ident | K::Scoped | K::ScopedType | K::TypeIdent => self.path(n, Use::Value, sc, depth),
            K::Skip => {}
            K::Macro | K::Closure | K::Block => self.visit(n, sc, depth + 1),
            _ => match n.kind() {
                "struct_pattern" => self.fields_pattern(n, sc, depth),
                "type_arguments" => self.children(n, sc, depth),
                "mutable_specifier" | "remaining_field_pattern" => {}
                // A reference to it, a name for it, or one of two forms of it: the same type.
                kind => {
                    let same = ["mut_pattern", "ref_pattern", "reference_pattern", "captured_pattern", "or_pattern"];
                    let ty = if same.contains(&kind) { ty } else { Ty::Unknown };
                    for c in self.kids(n, false) {
                        self.pattern(c, ty.clone(), sc, depth + 1);
                    }
                }
            },
        }
    }

    /// `Type { a, b: pattern, .. }`.
    fn fields_pattern(&mut self, n: Node<'a>, sc: &Scope, depth: u32) {
        let f = &self.tb.f;
        let head = self.fld(n, f.ty);
        let of = head.map_or(Ty::Unknown, |t| self.type_hint(t, 0));
        if let Some(t) = head {
            self.path(t, Use::Type, sc, depth);
        }
        for c in self.kids(n, false) {
            let Some(name) = self.fld(c, f.name).filter(|_| c.kind() == "field_pattern") else { continue };
            let ty = self.field_hint(&of, self.t(name), sc);
            match self.fld(c, f.pattern) {
                Some(p) => self.pattern(p, ty, sc, depth + 1),
                None => self.locals.bind(self.t(name), ty),
            }
        }
    }
}
