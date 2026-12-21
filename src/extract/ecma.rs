//! TypeScript, TSX and JavaScript (JSX included): one walker, three grammars.
//! Symbols (functions, arrow consts, classes, React components, interfaces, type
//! aliases, enums), imports (ESM, re-exports, dynamic `import()`, CommonJS `require`),
//! refs (calls, `new`, JSX renders, callbacks, type uses) and HTTP routes (web call
//! side and Next.js `app/**/route.ts` serve side).

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use tree_sitter::{Node, TreeCursor};

use super::common::{
    cap, collapse_ws, collect_errors, end_line, field_ids, first_line, is_capitalized, is_test_path,
    join_qual, kind_table, language, line, parse, text, Qualnames, MAX_DEPTH, MAX_DISPLAY,
    skip_reason,
};
use super::ecma_http::{next_pages_path, next_route_path, HTTP_VERBS};
use super::ecma_noise::*;
use crate::model::{
    Extractor, FileFacts, Lang, RefKind, RouteFact, RouteSide, SymbolFact,
    SymbolKind,
};

pub struct EcmaExtractor {
    pub lang: Lang,
}

impl Extractor for EcmaExtractor {
    fn lang(&self) -> Lang {
        self.lang
    }

    fn extract(&self, path: &str, source: &[u8]) -> FileFacts {
        let mut facts = FileFacts { is_test: is_test_path(path), ..Default::default() };
        if let Some(why) = skip_reason(source) {
            facts.skipped = Some(why.into());
            return facts;
        }
        let Some(tree) = parse(self.lang, source) else {
            facts.errors.push((1, "parser refused the file".into()));
            return facts;
        };
        let root = tree.root_node();
        collect_errors(root, &mut facts.errors);
        let mut w = Walker {
            src: source,
            facts,
            quals: Qualnames::default(),
            locals: Vec::new(),
            consts: HashMap::new(),
            has_jsx: Vec::new(),
            next_path: next_route_path(path).or_else(|| next_pages_path(path)),
            next_pages: next_route_path(path).is_none() && next_pages_path(path).is_some(),
            wrapped_default: Vec::new(),
            clause_exports: Vec::new(),
            member_seen: HashSet::new(),
            depth_hit: false,
            tb: tables(self.lang),
            cursor: root.walk(),
            buf: Vec::with_capacity(256),
        };
        w.fold_consts(root);
        let top = Scope { sym: None, prefix: String::new(), kind: ScopeKind::Module };
        w.children(root, &top, 0);
        w.finish()
    }
}

/// Node kinds the walker dispatches on (everything else is `Other`: children visited).
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(super) enum K {
    #[default]
    Other,
    /// Leaves and nodes with nothing to say (comments, plain strings, literals).
    Skip,
    Import,
    Export,
    FunctionDecl,
    ClassDecl,
    TypeDecl,
    Declaration,
    FnExpr,
    Call,
    New,
    JsxContainer,
    JsxTag,
    JsxExpr,
    JsxAttr,
    Pair,
    AssignExpr,
    ForIn,
    Catch,
    TypeIdent,
    NestedTypeIdent,
    TypeParam,
    Namespace,
    Ident,
    Member,
    Subscript,
    /// `(x)`, `x!`, `await x`, `x as T`, `x satisfies T`: transparent for receivers.
    Wrap,
    This,
    TypeArgs,
    /// `{ onError }` in an object literal: a value use.
    Shorthand,
    /// `{ … }`: its methods are symbols when it is bound to a name (`ecma_objects`).
    Object,
    /// `class { … }` as an expression.
    ClassExpr,
}

field_ids!(pub(super) struct F {
    name = "name", value = "value", ty = "type", body = "body", parameters = "parameters",
    parameter = "parameter", return_type = "return_type", type_parameters = "type_parameters",
    function = "function", arguments = "arguments", object = "object", property = "property",
    constructor = "constructor", key = "key", left = "left", right = "right", source = "source",
    declaration = "declaration", pattern = "pattern", alias = "alias", constraint = "constraint",
    type_arguments = "type_arguments",
});

pub(super) struct Tables {
    pub kinds: Vec<K>,
    pub f: F,
}

fn build_tables(lang: Lang) -> Tables {
    use K::*;
    let kinds = kind_table(
        lang,
        &[
            ("comment", Skip), ("string", Skip), ("string_fragment", Skip), ("number", Skip),
            ("regex", Skip), ("true", Skip), ("false", Skip), ("null", Skip), ("undefined", Skip),
            ("jsx_closing_element", Skip), ("jsx_text", Skip), ("predefined_type", Skip),
            ("property_identifier", Skip), ("import_statement", Import), ("export_statement", Export),
            ("function_declaration", FunctionDecl), ("generator_function_declaration", FunctionDecl),
            ("class_declaration", ClassDecl), ("abstract_class_declaration", ClassDecl),
            ("interface_declaration", TypeDecl), ("type_alias_declaration", TypeDecl),
            ("enum_declaration", TypeDecl), ("lexical_declaration", Declaration),
            ("variable_declaration", Declaration), ("arrow_function", FnExpr),
            ("function_expression", FnExpr), ("function", FnExpr), ("generator_function", FnExpr),
            ("call_expression", Call), ("new_expression", New), ("jsx_element", JsxContainer),
            ("jsx_fragment", JsxContainer), ("jsx_opening_element", JsxTag),
            ("jsx_self_closing_element", JsxTag), ("jsx_expression", JsxExpr),
            ("jsx_attribute", JsxAttr), ("pair", Pair), ("assignment_expression", AssignExpr),
            ("for_in_statement", ForIn), ("catch_clause", Catch), ("type_identifier", TypeIdent),
            ("nested_type_identifier", NestedTypeIdent), ("type_parameter", TypeParam),
            ("internal_module", Namespace), ("module", Namespace), ("identifier", Ident),
            ("member_expression", Member), ("subscript_expression", Subscript),
            ("non_null_expression", Wrap), ("parenthesized_expression", Wrap),
            ("await_expression", Wrap), ("as_expression", Wrap), ("satisfies_expression", Wrap),
            ("this", This), ("super", This), ("type_arguments", TypeArgs),
            ("shorthand_property_identifier", Shorthand), ("object", Object), ("class", ClassExpr),
        ],
    );
    Tables { kinds, f: F::new(&language(lang)) }
}

fn tables(lang: Lang) -> &'static Tables {
    static TS: OnceLock<Tables> = OnceLock::new();
    static TSX: OnceLock<Tables> = OnceLock::new();
    static JS: OnceLock<Tables> = OnceLock::new();
    match lang {
        Lang::TypeScript => TS.get_or_init(|| build_tables(lang)),
        Lang::Tsx => TSX.get_or_init(|| build_tables(lang)),
        _ => JS.get_or_init(|| build_tables(Lang::JavaScript)),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ScopeKind {
    Module,
    Class,
    Function,
}

pub(super) struct Scope {
    pub sym: Option<usize>,
    pub prefix: String,
    pub kind: ScopeKind,
}

pub(super) struct Walker<'a> {
    pub src: &'a [u8],
    pub facts: FileFacts,
    quals: Qualnames,
    pub locals: Vec<Vec<String>>,
    /// Module-level string constants (`const BASE = "api/v1/x"`), folded into paths.
    pub consts: HashMap<String, String>,
    has_jsx: Vec<bool>,
    next_path: Option<String>,
    /// `next_path` is a Pages Router API file: the default export serves, as `ANY`.
    pub next_pages: bool,
    /// `export default wrap(handler)`: (name of the wrapped handler, line).
    pub wrapped_default: Vec<(Option<String>, u32)>,
    /// `export { local as outer }` without a source: (local, outer, line).
    pub clause_exports: Vec<(String, String, u32)>,
    /// `Member` refs already made: (symbol, owner, receiver).
    pub member_seen: HashSet<(Option<usize>, String, Option<String>)>,
    depth_hit: bool,
    pub tb: &'static Tables,
    /// One cursor and one child buffer for the whole walk (no allocation per node).
    cursor: TreeCursor<'a>,
    buf: Vec<Node<'a>>,
}

impl<'a> Walker<'a> {
    /// The method an export serves in a Next.js route file: its name in the App Router, the
    /// `default` handler (any method) in the Pages Router.
    fn serve_method(&self, export: &str) -> Option<&'static str> {
        if self.next_pages {
            return (export == "default").then_some("ANY");
        }
        HTTP_VERBS.iter().find(|v| **v == export).copied()
    }

    pub(super) fn push_serve(&mut self, from: Option<usize>, method: &str, line: u32) {
        let Some(path) = self.next_path.clone() else { return };
        let method = method.into();
        self.facts.routes.push(RouteFact { side: RouteSide::Serve, method, path, router: None, prefix_hint: None, from, line });
    }

    fn finish(mut self) -> FileFacts {
        for (local, outer, l) in std::mem::take(&mut self.clause_exports) {
            let idx = self
                .facts
                .symbols
                .iter()
                .position(|s| s.parent.is_none() && s.name == local);
            if let Some(i) = idx {
                self.facts.symbols[i].exported = true;
            }
            self.facts.exports.get_or_insert_default().push(outer.clone());
            if let (Some(p), Some(method)) = (&self.next_path, self.serve_method(&outer)) {
                self.facts.routes.push(RouteFact {
                    side: RouteSide::Serve,
                    method: method.into(),
                    path: p.clone(),
                    router: None,
                    prefix_hint: None,
                    from: idx,
                    line: l,
                });
            }
        }
        for (name, l) in std::mem::take(&mut self.wrapped_default) {
            let idx = name.and_then(|n| self.facts.symbols.iter().position(|s| s.parent.is_none() && s.name == n));
            self.push_serve(idx, "ANY", l);
        }
        for (i, s) in self.facts.symbols.iter_mut().enumerate() {
            if s.kind == SymbolKind::Function && is_capitalized(&s.name) && self.has_jsx[i] {
                s.kind = SymbolKind::Component;
            }
        }
        if self.depth_hit {
            self.facts.errors.push((1, format!("nesting deeper than {MAX_DEPTH}: inner refs skipped")));
        }
        self.facts
    }

    pub fn t(&self, n: Node<'a>) -> std::borrow::Cow<'a, str> {
        text(n, self.src)
    }

    #[inline]
    pub fn k(&self, n: Node<'a>) -> K {
        self.tb.kinds.get(n.kind_id() as usize).copied().unwrap_or_default()
    }

    /// Named children of `n` pushed on the shared buffer; returns their range.
    /// Callers read `self.buf[range]` and then `release(range.0)`.
    pub fn kids(&mut self, n: Node<'a>) -> (usize, usize) {
        let base = self.buf.len();
        self.cursor.reset(n);
        if self.cursor.goto_first_child() {
            loop {
                let c = self.cursor.node();
                if c.is_named() {
                    self.buf.push(c);
                }
                if !self.cursor.goto_next_sibling() {
                    break;
                }
            }
        }
        (base, self.buf.len())
    }

    pub fn at(&self, i: usize) -> Node<'a> {
        self.buf[i]
    }

    pub fn release(&mut self, base: usize) {
        self.buf.truncate(base);
    }

    pub(super) fn children(&mut self, n: Node<'a>, sc: &Scope, depth: u32) {
        let (b, e) = self.kids(n);
        for i in b..e {
            let ch = self.at(i);
            self.visit(ch, sc, depth + 1);
        }
        self.release(b);
    }

    pub(super) fn visit(&mut self, n: Node<'a>, sc: &Scope, depth: u32) {
        if depth > MAX_DEPTH {
            self.depth_hit = true;
            return;
        }
        let f = &self.tb.f;
        match self.k(n) {
            K::Skip | K::Ident | K::This => {}
            K::Import => self.import(n),
            K::Export => self.export(n, sc, depth),
            K::FunctionDecl => self.function_decl(n, n, false, sc, depth),
            K::ClassDecl => self.class_decl(n, n, None, false, sc, depth),
            K::TypeDecl => self.type_decl(n, n, false, sc, depth),
            K::Declaration => self.declaration(n, n, false, sc, depth),
            K::FnExpr => {
                self.locals.push(Vec::new());
                self.fn_inner(n, sc, depth);
                self.locals.pop();
            }
            K::Call => self.call(n, sc, depth),
            K::New => self.new_expr(n, sc, depth),
            K::JsxContainer => {
                self.mark_jsx(sc);
                self.children(n, sc, depth);
            }
            K::JsxTag => self.jsx_tag(n, sc, depth),
            K::JsxExpr => {
                if n.named_child_count() == 1 {
                    if let Some(v) = n.named_child(0).filter(|v| self.is_value_name(*v)) {
                        self.value_ref(v, sc.sym);
                    }
                }
                self.children(n, sc, depth);
            }
            K::Pair => {
                if let Some(v) = n.child_by_field_id(f.value) {
                    if self.is_value_name(v) {
                        self.value_ref(v, sc.sym);
                    }
                    self.visit(v, sc, depth + 1);
                }
            }
            K::AssignExpr => {
                if let Some(r) = n.child_by_field_id(f.right).filter(|r| self.is_value_name(*r)) {
                    self.value_ref(r, sc.sym);
                }
                self.children(n, sc, depth);
            }
            K::ForIn => {
                if let Some(l) = n.child_by_field_id(f.left) {
                    self.bind_pattern(l);
                }
                self.children(n, sc, depth);
            }
            K::Catch => {
                if let Some(p) = n.child_by_field_id(f.parameter) {
                    self.bind_pattern(p);
                }
                self.children(n, sc, depth);
            }
            K::Object => self.object_lit(n, sc, depth),
            K::ClassExpr => self.class_expr(n, sc, depth),
            K::Member | K::Subscript => {
                self.member_read(n, sc);
                self.children(n, sc, depth);
            }
            K::Shorthand => {
                let name = self.t(n).into_owned();
                if !NOISE_VALUES.contains(&name.as_str()) && !self.is_local(&name) {
                    self.push_ref(sc.sym, RefKind::Reference, name, None, line(n));
                }
            }
            K::TypeIdent => {
                let name = self.t(n).into_owned();
                if self.keep_type(&name) {
                    self.push_ref(sc.sym, RefKind::Reference, name, None, line(n));
                }
            }
            K::NestedTypeIdent => {
                let s = self.t(n).into_owned();
                if let Some((recv, name)) = s.rsplit_once('.') {
                    let root = recv.split('.').next().unwrap_or(recv);
                    if !NOISE_TYPES.contains(&root) {
                        self.push_ref(sc.sym, RefKind::Reference, name.to_string(), Some(recv.to_string()), line(n));
                    }
                }
            }
            K::TypeParam => {
                if let Some(nm) = n.child_by_field_id(f.name) {
                    let s = self.t(nm).into_owned();
                    self.bind_name(&s);
                }
                for id in [f.constraint, f.value] {
                    if let Some(c) = n.child_by_field_id(id) {
                        self.visit(c, sc, depth + 1);
                    }
                }
            }
            K::Namespace => {
                if let Some(b) = n.child_by_field_id(f.body) {
                    self.children(b, sc, depth);
                }
            }
            _ => self.children(n, sc, depth),
        }
    }

    pub(super) fn is_value_name(&self, v: Node<'a>) -> bool {
        matches!(self.k(v), K::Ident | K::Member)
    }

    pub(super) fn mark_jsx(&mut self, sc: &Scope) {
        if let Some(i) = sc.sym {
            self.has_jsx[i] = true;
        }
    }

    // ---- symbols -----------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub(super) fn push_symbol(
        &mut self,
        kind: SymbolKind,
        name: &str,
        outer: Node<'a>,
        node: Node<'a>,
        exported: bool,
        sc: &Scope,
        bases: Vec<String>,
        decorators: Vec<String>,
    ) -> usize {
        let qualname = self.quals.unique(join_qual(&sc.prefix, name));
        let idx = self.facts.symbols.len();
        self.facts.symbols.push(SymbolFact {
            kind,
            name: name.to_string(),
            qualname,
            start_line: line(outer),
            end_line: end_line(outer).max(end_line(node)),
            parent: sc.sym,
            signature: first_line(outer, self.src),
            doc: self.jsdoc(outer),
            exported,
            bases,
            decorators,
        });
        self.has_jsx.push(false);
        if let Some(method) = self.serve_method(name).filter(|_| exported && sc.kind == ScopeKind::Module) {
            self.push_serve(Some(idx), method, line(outer));
        }
        idx
    }

    pub(super) fn inner_scope(&self, idx: usize, kind: ScopeKind) -> Scope {
        Scope { sym: Some(idx), prefix: self.facts.symbols[idx].qualname.clone(), kind }
    }

    /// `/** First line. */` right above `outer`.
    fn jsdoc(&self, outer: Node<'a>) -> Option<String> {
        let prev = outer.prev_named_sibling()?;
        if prev.kind() != "comment" || end_line(prev) + 1 < line(outer) {
            return None;
        }
        let s = self.t(prev);
        if !s.starts_with("/**") {
            return None;
        }
        s.trim_start_matches("/**")
            .trim_end_matches("*/")
            .lines()
            .map(|l| l.trim().trim_start_matches('*').trim())
            .find(|l| !l.is_empty() && !l.starts_with('@'))
            .map(|l| cap(l, MAX_DISPLAY))
    }

    fn decorators_of(&self, n: Node<'a>) -> Vec<String> {
        let mut out = Vec::new();
        let mut c = n.walk();
        for ch in n.children_by_field_name("decorator", &mut c) {
            out.push(collapse_ws(self.t(ch).trim_start_matches('@')));
        }
        out
    }

    pub(super) fn function_decl(&mut self, n: Node<'a>, outer: Node<'a>, exported: bool, sc: &Scope, depth: u32) {
        let name = n
            .child_by_field_id(self.tb.f.name)
            .map(|x| self.t(x).into_owned())
            .unwrap_or_else(|| "default".into());
        let kind = if sc.kind == ScopeKind::Class { SymbolKind::Method } else { SymbolKind::Function };
        let idx = self.push_symbol(kind, &name, outer, n, exported, sc, Vec::new(), Vec::new());
        let inner = self.inner_scope(idx, ScopeKind::Function);
        self.locals.push(Vec::new());
        self.fn_inner(n, &inner, depth);
        self.locals.pop();
    }

    /// Params (bound as locals, their types and defaults visited), return type, body.
    pub(super) fn fn_inner(&mut self, f: Node<'a>, sc: &Scope, depth: u32) {
        if let Some(tp) = f.child_by_field_id(self.tb.f.type_parameters) {
            self.visit(tp, sc, depth + 1);
        }
        if let Some(p) = f.child_by_field_id(self.tb.f.parameter) {
            self.bind_pattern(p);
        }
        if let Some(ps) = f.child_by_field_id(self.tb.f.parameters) {
            self.bind_pattern(ps);
            self.visit(ps, sc, depth + 1);
        }
        if let Some(rt) = f.child_by_field_id(self.tb.f.return_type) {
            self.visit(rt, sc, depth + 1);
        }
        if let Some(b) = f.child_by_field_id(self.tb.f.body) {
            self.visit(b, sc, depth + 1);
        }
    }

    /// `bound`: the name of the const a class expression is assigned to, if any.
    pub(super) fn class_decl(
        &mut self,
        n: Node<'a>,
        outer: Node<'a>,
        bound: Option<String>,
        exported: bool,
        sc: &Scope,
        depth: u32,
    ) {
        let name = bound
            .or_else(|| n.child_by_field_id(self.tb.f.name).map(|x| self.t(x).into_owned()))
            .unwrap_or_else(|| "default".into());
        let mut bases = Vec::new();
        let mut c = n.walk();
        for h in n.named_children(&mut c) {
            if h.kind() != "class_heritage" {
                continue;
            }
            let mut c2 = h.walk();
            for cl in h.named_children(&mut c2) {
                match cl.kind() {
                    "extends_clause" => {
                        if let Some(v) = cl.child_by_field_id(self.tb.f.value) {
                            bases.push(collapse_ws(&self.t(v)));
                        }
                    }
                    "implements_clause" => {
                        let mut c3 = cl.walk();
                        for ty in cl.named_children(&mut c3) {
                            bases.push(collapse_ws(&self.t(ty)));
                        }
                    }
                    "comment" => {}
                    _ => bases.push(collapse_ws(&self.t(cl))), // JS: `extends Expr`
                }
            }
        }
        let is_component = bases.iter().any(|b| {
            let last = b.rsplit('.').next().unwrap_or(b);
            let last = last.split('<').next().unwrap_or(last);
            matches!(last, "Component" | "PureComponent")
        });
        let kind = if is_component { SymbolKind::Component } else { SymbolKind::Class };
        let mut decos = self.decorators_of(n);
        if outer.id() != n.id() {
            decos.extend(self.decorators_of(outer));
        }
        let idx = self.push_symbol(kind, &name, outer, n, exported, sc, bases, decos);
        let inner = self.inner_scope(idx, ScopeKind::Class);
        self.locals.push(Vec::new());
        if let Some(tp) = n.child_by_field_id(self.tb.f.type_parameters) {
            self.visit(tp, &inner, depth + 1);
        }
        let mut c = n.walk();
        for h in n.named_children(&mut c) {
            if h.kind() == "class_heritage" {
                self.heritage_args(h, &inner, depth + 1);
            }
        }
        if let Some(body) = n.child_by_field_id(self.tb.f.body) {
            self.class_body(body, &inner, exported, depth);
        }
        self.locals.pop();
    }

    fn class_body(&mut self, body: Node<'a>, sc: &Scope, class_exported: bool, depth: u32) {
        let mut c = body.walk();
        for m in body.named_children(&mut c) {
            match m.kind() {
                "method_definition" | "abstract_method_signature" | "method_signature" => {
                    self.method(m, m, None, sc, class_exported, depth);
                }
                "public_field_definition" | "field_definition" => {
                    let value = m.child_by_field_id(self.tb.f.value);
                    let name_node = m.child_by_field_id(self.tb.f.name).or_else(|| m.child_by_field_id(self.tb.f.property));
                    if let (Some(v), Some(nm)) = (value, name_node) {
                        if matches!(v.kind(), "arrow_function" | "function_expression" | "function") {
                            self.method(m, nm, Some(v), sc, class_exported, depth);
                            continue;
                        }
                    }
                    self.children(m, sc, depth);
                }
                _ => self.visit(m, sc, depth + 1),
            }
        }
    }

    /// A method, or an arrow-function field (`handle = () => {}`).
    fn method(&mut self, m: Node<'a>, name_from: Node<'a>, func: Option<Node<'a>>, sc: &Scope, class_exported: bool, depth: u32) {
        let name_node = if func.is_some() { Some(name_from) } else { m.child_by_field_id(self.tb.f.name) };
        let Some(name_node) = name_node else { return };
        let name = self.t(name_node).into_owned();
        let mut private = name.starts_with('#');
        let mut c = m.walk();
        for ch in m.children(&mut c) {
            if ch.kind() == "accessibility_modifier" && self.t(ch) != "public" {
                private = true;
            }
        }
        let decos = self.decorators_of(m);
        let idx = self.push_symbol(SymbolKind::Method, &name, m, m, class_exported && !private, sc, Vec::new(), decos);
        let inner = self.inner_scope(idx, ScopeKind::Function);
        self.locals.push(Vec::new());
        self.fn_inner(func.unwrap_or(m), &inner, depth);
        self.locals.pop();
    }

    pub(super) fn type_decl(&mut self, n: Node<'a>, outer: Node<'a>, exported: bool, sc: &Scope, depth: u32) {
        let Some(name) = n.child_by_field_id(self.tb.f.name).map(|x| self.t(x).into_owned()) else { return };
        let kind = match n.kind() {
            "interface_declaration" => SymbolKind::Interface,
            "enum_declaration" => SymbolKind::Enum,
            _ => SymbolKind::TypeAlias,
        };
        let mut bases = Vec::new();
        let mut c = n.walk();
        for ch in n.named_children(&mut c) {
            if ch.kind() == "extends_type_clause" {
                let mut c2 = ch.walk();
                for ty in ch.named_children(&mut c2) {
                    bases.push(collapse_ws(&self.t(ty)));
                }
            }
        }
        let idx = self.push_symbol(kind, &name, outer, n, exported, sc, bases, Vec::new());
        let inner = self.inner_scope(idx, ScopeKind::Class);
        self.locals.push(Vec::new());
        let mut c = n.walk();
        let name_id = n.child_by_field_id(self.tb.f.name).map(|x| x.id());
        for ch in n.named_children(&mut c) {
            if ch.kind() == "extends_type_clause" {
                self.heritage_args(ch, &inner, depth + 1);
            } else if Some(ch.id()) != name_id {
                self.visit(ch, &inner, depth + 1);
            }
        }
        self.locals.pop();
    }

    /// `extends Base<Props>, mixin(Foo)`: the bases themselves are in `bases`
    /// (the resolver links them as `inherits`); only type args and calls are refs.
    fn heritage_args(&mut self, n: Node<'a>, sc: &Scope, depth: u32) {
        match n.kind() {
            "type_arguments" | "call_expression" => self.visit(n, sc, depth),
            "class_heritage" | "extends_clause" | "implements_clause" | "extends_type_clause"
            | "generic_type" => {
                let (b, e) = self.kids(n);
                for i in b..e {
                    let ch = self.at(i);
                    self.heritage_args(ch, sc, depth + 1);
                }
                self.release(b);
            }
            _ => {}
        }
    }

    pub(super) fn declaration(&mut self, n: Node<'a>, outer: Node<'a>, exported: bool, sc: &Scope, depth: u32) {
        let mut c = n.walk();
        for d in n.named_children(&mut c) {
            if d.kind() == "variable_declarator" {
                self.declarator(d, outer, exported, sc, depth);
            }
        }
    }

    fn declarator(&mut self, d: Node<'a>, outer: Node<'a>, exported: bool, sc: &Scope, depth: u32) {
        let Some(name_node) = d.child_by_field_id(self.tb.f.name) else { return };
        let value = d.child_by_field_id(self.tb.f.value);
        let ty = d.child_by_field_id(self.tb.f.ty);
        if name_node.kind() != "identifier" {
            // Destructuring: `const { a, b: c } = require("x")` or locals.
            if let Some(v) = value {
                if self.require_destructure(name_node, v) {
                    return;
                }
            }
            if sc.kind == ScopeKind::Function {
                self.bind_pattern(name_node);
            }
            if let Some(v) = value {
                self.visit(v, sc, depth + 1);
            }
            return;
        }
        let name = self.t(name_node).into_owned();
        if let Some(v) = value.filter(|v| v.kind() == "class") {
            self.class_decl(v, outer, Some(name), exported, sc, depth);
            return;
        }
        let func = value.and_then(|v| self.function_value(v, &name));
        if let Some(f) = func {
            let idx = self.push_symbol(SymbolKind::Function, &name, outer, d, exported, sc, Vec::new(), Vec::new());
            let wraps_component = value
                .filter(|v| v.kind() == "call_expression")
                .and_then(|v| v.child_by_field_id(self.tb.f.function))
                .is_some_and(|c| COMPONENT_WRAPPERS.contains(&self.t(c).rsplit('.').next().unwrap_or("")));
            if wraps_component {
                self.has_jsx[idx] = true; // `dynamic(() => import("./X"))` renders X
            }
            let inner = self.inner_scope(idx, ScopeKind::Function);
            if let Some(t) = ty {
                self.visit(t, &inner, depth + 1);
            }
            let v = value.unwrap_or(f);
            if v.id() == f.id() {
                self.locals.push(Vec::new());
                self.fn_inner(f, &inner, depth);
                self.locals.pop();
            } else {
                self.visit(v, &inner, depth + 1); // memo(() => …): the call and its arrow
            }
            return;
        }
        if let Some(v) = value {
            if self.import_binding(v, &name) {
                return;
            }
        }
        if sc.kind == ScopeKind::Function {
            self.bind_name(&name);
            if let Some(t) = ty {
                self.visit(t, sc, depth + 1);
            }
            if let Some(v) = value {
                if self.is_value_name(v) {
                    self.value_ref(v, sc.sym);
                }
                self.visit(v, sc, depth + 1);
            }
            return;
        }
        let from = if sc.kind == ScopeKind::Module {
            Some(self.push_symbol(SymbolKind::Variable, &name, outer, d, exported, sc, Vec::new(), Vec::new()))
        } else {
            sc.sym
        };
        let s = Scope { sym: from, prefix: sc.prefix.clone(), kind: sc.kind };
        if let Some(t) = ty {
            self.visit(t, &s, depth + 1);
        }
        if let Some(v) = value {
            if self.is_value_name(v) {
                self.value_ref(v, from);
            }
            self.visit(v, &s, depth + 1);
        }
    }

    /// The function a declarator binds: `() => …`, `function () {}`, or a capitalized
    /// name wrapping one (`memo(() => …)`, `forwardRef((p, ref) => …)`).
    fn function_value(&self, mut v: Node<'a>, name: &str) -> Option<Node<'a>> {
        while matches!(v.kind(), "as_expression" | "satisfies_expression" | "parenthesized_expression") {
            v = v.named_child(0)?;
        }
        match v.kind() {
            "arrow_function" | "function_expression" | "function" | "generator_function" => Some(v),
            "call_expression" if is_capitalized(name) => {
                let args = v.child_by_field_id(self.tb.f.arguments)?;
                let first = args.named_child(0)?;
                matches!(first.kind(), "arrow_function" | "function_expression" | "function").then_some(first)
            }
            _ => None,
        }
    }

    // ---- locals ----------------------------------------------------------

    /// Names bound by a parameter list or a destructuring pattern. A worklist, not
    /// recursion: the nesting is the input's to choose.
    fn bind_pattern(&mut self, p: Node<'a>) {
        if self.locals.is_empty() {
            return;
        }
        let f = &self.tb.f;
        let mut todo = vec![p];
        while let Some(p) = todo.pop() {
            match p.kind() {
                "identifier" | "shorthand_property_identifier_pattern" => {
                    let s = self.t(p).into_owned();
                    self.bind_name(&s);
                }
                "required_parameter" | "optional_parameter" => todo.extend(p.child_by_field_id(f.pattern)),
                "assignment_pattern" | "object_assignment_pattern" => todo.extend(p.child_by_field_id(f.left)),
                "pair_pattern" => todo.extend(p.child_by_field_id(f.value)),
                "variable_declarator" => todo.extend(p.child_by_field_id(f.name)),
                "formal_parameters" | "object_pattern" | "array_pattern" | "rest_pattern"
                | "lexical_declaration" | "variable_declaration" => {
                    let mut c = p.walk();
                    todo.extend(p.named_children(&mut c));
                }
                _ => {}
            }
        }
    }

    fn bind_name(&mut self, s: &str) {
        if let Some(f) = self.locals.last_mut() {
            if !f.iter().any(|x| x == s) {
                f.push(s.to_string());
            }
        }
    }

    pub(super) fn is_local(&self, name: &str) -> bool {
        self.locals.iter().rev().any(|f| f.iter().any(|x| x == name))
    }

    fn keep_type(&self, name: &str) -> bool {
        name.len() > 1
            && !NOISE_TYPES.contains(&name)
            && !name.starts_with("HTML")
            && !name.starts_with("SVG")
            && !self.is_local(name)
    }
}

pub(super) fn is_pure(s: &str) -> bool {
    !s.is_empty()
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.' || b == b'$' || b == b'#' || b >= 0x80)
}
