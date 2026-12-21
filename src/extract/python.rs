//! Python extractor: symbols, imports (aliases, relative levels), refs, FastAPI routes
//! and router wiring, `__all__`, test detection. Imports and HTTP live in `python_http.rs`.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use tree_sitter::{Node, TreeCursor};

use super::common::{
    cap, collapse_ws, collect_errors, end_line, field_ids, first_line, is_capitalized, is_const_name,
    is_test_path, join_qual, kind_table, language, line, parse, text, Qualnames, MAX_DEPTH,
    skip_reason, MAX_DISPLAY,
};
use crate::model::{Extractor, FileFacts, Lang, RefFact, RefKind, SymbolFact, SymbolKind};

pub struct PythonExtractor;

impl Extractor for PythonExtractor {
    fn lang(&self) -> Lang {
        Lang::Python
    }

    fn extract(&self, path: &str, source: &[u8]) -> FileFacts {
        let mut facts = FileFacts { is_test: is_test_path(path), ..Default::default() };
        if let Some(why) = skip_reason(source) {
            facts.skipped = Some(why.into());
            return facts;
        }
        let Some(tree) = parse(Lang::Python, source) else {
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
            locals: Vec::new(),
            consts: HashMap::new(),
            is_init: path.rsplit('/').next() == Some("__init__.py"),
            depth_hit: false,
            all_unknown: false,
            member_seen: HashSet::new(),
            pending_handlers: Vec::new(),
            cursor: root.walk(),
            buf: Vec::with_capacity(256),
        };
        let top = Scope { sym: None, prefix: String::new(), kind: ScopeKind::Module };
        w.children(root, &top, 0);
        w.finish()
    }
}

/// Node kinds the walker dispatches on (everything else is `Other`).
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(super) enum K {
    #[default]
    Other,
    Decorated,
    FunctionDef,
    ClassDef,
    Import,
    ImportFrom,
    Skip,
    ExprStmt,
    Assignment,
    AugAssignment,
    Call,
    Type,
    For,
    Comprehension,
    ForInClause,
    AsPattern,
    NamedExpr,
    Identifier,
    Attribute,
    Subscript,
    /// `Color.RED` in a `case` pattern.
    DottedName,
    Paren,
    Await,
    Str,
    ConcatStr,
    Decorator,
    KeywordArg,
    Comment,
    ArgList,
    Lambda,
}

field_ids!(pub(super) struct F {
    definition = "definition", name = "name", superclasses = "superclasses", body = "body",
    parameters = "parameters", return_type = "return_type", ty = "type", value = "value",
    function = "function", arguments = "arguments", attribute = "attribute", object = "object",
    left = "left", right = "right", alias = "alias", module_name = "module_name",
});

pub(super) struct Tables {
    pub kinds: Vec<K>,
    pub f: F,
}

fn tables() -> &'static Tables {
    static T: OnceLock<Tables> = OnceLock::new();
    T.get_or_init(|| {
        use K::*;
        let kinds = kind_table(
            Lang::Python,
            &[
                ("decorated_definition", Decorated), ("function_definition", FunctionDef),
                ("class_definition", ClassDef), ("import_statement", Import),
                ("import_from_statement", ImportFrom), ("future_import_statement", Skip),
                ("expression_statement", ExprStmt), ("assignment", Assignment),
                ("augmented_assignment", AugAssignment), ("call", Call), ("type", Type),
                ("for_statement", For), ("list_comprehension", Comprehension),
                ("set_comprehension", Comprehension), ("dictionary_comprehension", Comprehension),
                ("generator_expression", Comprehension), ("for_in_clause", ForInClause),
                ("as_pattern", AsPattern), ("named_expression", NamedExpr),
                ("identifier", Identifier), ("attribute", Attribute), ("subscript", Subscript),
                ("dotted_name", DottedName),
                ("parenthesized_expression", Paren), ("await", Await), ("string", Str),
                ("concatenated_string", ConcatStr), ("decorator", Decorator),
                ("keyword_argument", KeywordArg), ("comment", Comment), ("argument_list", ArgList),
                ("lambda", Lambda), ("integer", Skip), ("float", Skip), ("true", Skip),
                ("false", Skip), ("none", Skip), ("pass_statement", Skip),
            ],
        );
        Tables { kinds, f: F::new(&language(Lang::Python)) }
    })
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
    pub tb: &'static Tables,
    pub facts: FileFacts,
    quals: Qualnames,
    /// One frame per enclosing function: params and assigned names.
    locals: Vec<Vec<String>>,
    /// Module-level string constants, for `APIRouter(prefix=PREFIX)`.
    pub consts: HashMap<String, String>,
    pub is_init: bool,
    depth_hit: bool,
    /// `__all__` is computed or changed by a method: its value is not known.
    pub all_unknown: bool,
    /// `Member` refs already made: (symbol, owner, receiver).
    pub member_seen: HashSet<(Option<usize>, String, Option<String>)>,
    /// `add_api_route(path, handler)`: (route index, handler name) resolved at the end.
    pub pending_handlers: Vec<(usize, String)>,
    /// One cursor and one child buffer for the whole walk (no allocation per node).
    cursor: TreeCursor<'a>,
    buf: Vec<Node<'a>>,
}

/// Bare callables and annotation names that are never project symbols.
pub(super) const BUILTINS: &[&str] = &[
    "print", "len", "str", "int", "float", "bool", "bytes", "dict", "list", "set", "frozenset",
    "tuple", "isinstance", "issubclass", "getattr", "setattr", "hasattr", "delattr", "range",
    "enumerate", "zip", "map", "filter", "sorted", "reversed", "min", "max", "sum", "any", "all",
    "abs", "round", "repr", "type", "super", "open", "iter", "next", "id", "hash", "format", "vars",
    "dir", "callable", "object", "divmod", "pow", "ord", "chr", "hex", "bin", "oct", "slice",
    "property", "staticmethod", "classmethod", "globals", "locals", "exec", "eval", "compile",
    "input", "memoryview", "bytearray", "complex", "aiter", "anext", "breakpoint", "NotImplemented",
    "Ellipsis", "__import__", "self", "cls", "__name__", "__file__", "__class__",
    "Exception", "BaseException", "ValueError", "TypeError", "KeyError", "IndexError",
    "RuntimeError", "NotImplementedError", "AttributeError", "StopIteration", "StopAsyncIteration",
    "AssertionError", "OSError", "IOError", "FileNotFoundError", "PermissionError", "TimeoutError",
    "ImportError", "ModuleNotFoundError", "LookupError", "ArithmeticError", "ZeroDivisionError",
    "UnicodeDecodeError", "UnicodeEncodeError", "ConnectionError", "RecursionError", "MemoryError",
    "SystemExit", "KeyboardInterrupt", "GeneratorExit", "Warning", "DeprecationWarning",
    "UserWarning", "RuntimeWarning", "FileExistsError", "IsADirectoryError", "NotADirectoryError",
    "OverflowError", "BufferError", "EOFError", "InterruptedError", "ProcessLookupError",
    "ChildProcessError", "BrokenPipeError", "ConnectionResetError", "ConnectionRefusedError",
    "UnboundLocalError", "NameError", "SyntaxError", "SystemError", "ReferenceError",
    "BlockingIOError", "ExceptionGroup", "BaseExceptionGroup",
    // FastAPI parameter markers and typing: everywhere, never a project symbol.
    "Depends", "Query", "Body", "Path", "Header", "Cookie", "Form", "File", "Security", "Field",
    "cast", "Any", "Optional", "Union", "List", "Dict", "Set", "Tuple", "Callable", "Literal",
    "Iterable", "Iterator", "Sequence", "Mapping", "Awaitable", "AsyncIterator", "AsyncGenerator",
    "Generator", "Annotated", "TypeVar", "ClassVar", "Final", "Self", "Type", "Coroutine",
    "MutableMapping", "TypedDict", "NamedTuple", "Protocol", "Generic", "ParamSpec", "None",
];

/// Receivers whose calls are logging/noise.
const NOISE_RECEIVERS: &[&str] = &["logger", "logging", "log", "_log", "_logger", "LOGGER", "LOG", "warnings"];

/// Container/str methods: skipped unless called on `self`/`cls`.
const NOISE_METHODS: &[&str] = &[
    "append", "extend", "insert", "pop", "items", "keys", "values", "get", "setdefault", "update",
    "copy", "clear", "remove", "discard", "add", "strip", "lstrip", "rstrip", "split", "rsplit",
    "join", "format", "startswith", "endswith", "lower", "upper", "replace", "encode", "decode",
    "isoformat", "splitlines", "count", "index", "find", "sort", "casefold", "title", "zfill",
    "partition", "rpartition", "isdigit", "isalpha", "isalnum", "isspace", "hex", "total_seconds",
    "timestamp",
];

impl<'a> Walker<'a> {
    fn finish(mut self) -> FileFacts {
        self.finish_http();
        if self.depth_hit {
            self.facts.errors.push((1, format!("nesting deeper than {MAX_DEPTH}: inner refs skipped")));
        }
        if self.all_unknown {
            self.facts.exports = None;
        }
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

    pub fn t(&self, n: Node) -> std::borrow::Cow<'a, str> {
        text(n, self.src)
    }

    /// Named children of `n` pushed on the shared buffer; returns their range.
    /// Callers read `self.buf[range]` and then `truncate(range.start)`.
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

    #[inline]
    pub fn at(&self, i: usize) -> Node<'a> {
        self.buf[i]
    }

    pub fn release(&mut self, base: usize) {
        self.buf.truncate(base);
    }

    fn children(&mut self, n: Node<'a>, sc: &Scope, depth: u32) {
        let (b, e) = self.kids(n);
        for i in b..e {
            let ch = self.at(i);
            self.visit(ch, sc, depth + 1);
        }
        self.release(b);
    }

    fn visit(&mut self, n: Node<'a>, sc: &Scope, depth: u32) {
        if depth > MAX_DEPTH {
            self.depth_hit = true;
            return;
        }
        let f = &self.tb.f;
        match self.k(n) {
            K::Identifier | K::Skip | K::Comment => {}
            K::Decorated => {
                let (b, e) = self.kids(n);
                let decos: Vec<Node<'a>> =
                    (b..e).map(|i| self.at(i)).filter(|c| self.k(*c) == K::Decorator).collect();
                self.release(b);
                if let Some(def) = self.fld(n, f.definition) {
                    self.definition(def, &decos, n, sc, depth);
                }
            }
            K::FunctionDef | K::ClassDef => self.definition(n, &[], n, sc, depth),
            K::Import => self.import(n),
            K::ImportFrom => self.import_from(n, sc.kind == ScopeKind::Module),
            K::ExprStmt if sc.kind != ScopeKind::Function => self.top_statement(n, sc, depth),
            K::Assignment | K::AugAssignment => self.assignment(n, sc, sc.sym, depth),
            K::Call => self.call(n, sc, sc.sym, depth),
            K::Attribute | K::Subscript | K::DottedName => {
                self.member_read(n, sc.sym);
                self.children(n, sc, depth);
            }
            K::Type => self.type_refs(n, sc.sym, depth),
            K::For => {
                if let Some(l) = self.fld(n, f.left) {
                    self.bind(l);
                }
                self.children(n, sc, depth);
            }
            K::Comprehension => {
                // `[f(p) for p in xs]`: the clause binds before the body is read.
                let (b, e) = self.kids(n);
                for i in b..e {
                    let ch = self.at(i);
                    if self.k(ch) == K::ForInClause {
                        if let Some(l) = self.fld(ch, f.left) {
                            self.bind(l);
                        }
                    }
                }
                self.release(b);
                self.children(n, sc, depth);
            }
            K::AsPattern => {
                if let Some(a) = self.fld(n, f.alias) {
                    self.bind(a);
                }
                self.children(n, sc, depth);
            }
            K::NamedExpr => {
                if let Some(a) = self.fld(n, f.name) {
                    self.bind(a);
                }
                self.children(n, sc, depth);
            }
            _ => self.children(n, sc, depth),
        }
    }

    // ---- definitions -------------------------------------------------------

    fn definition(&mut self, def: Node<'a>, decos: &[Node<'a>], outer: Node<'a>, sc: &Scope, depth: u32) {
        let f = &self.tb.f;
        let Some(name_node) = self.fld(def, f.name) else { return };
        let name = self.t(name_node).into_owned();
        let is_class = self.k(def) == K::ClassDef;
        let kind = if is_class {
            SymbolKind::Class
        } else if sc.kind == ScopeKind::Class {
            SymbolKind::Method
        } else {
            SymbolKind::Function
        };
        let qualname = self.quals.unique(join_qual(&sc.prefix, &name));
        let mut bases = Vec::new();
        if let Some(sup) = self.fld(def, f.superclasses).filter(|_| is_class) {
            let (b, e) = self.kids(sup);
            for i in b..e {
                let a = self.at(i);
                if !matches!(self.k(a), K::KeywordArg | K::Comment) {
                    bases.push(collapse_ws(&self.t(a)));
                }
            }
            self.release(b);
        }
        let decorators = decos.iter().map(|d| collapse_ws(self.t(*d).trim_start_matches('@'))).collect();
        let body = self.fld(def, f.body);
        let doc = body.and_then(|b| self.docstring(b));
        let idx = self.facts.symbols.len();
        self.facts.symbols.push(SymbolFact {
            kind,
            name: name.clone(),
            qualname: qualname.clone(),
            start_line: line(outer),
            end_line: end_line(def),
            parent: sc.sym,
            signature: first_line(def, self.src),
            doc,
            exported: !name.starts_with('_') && sc.kind != ScopeKind::Function,
            bases,
            decorators,
        });
        for d in decos {
            self.decorator(*d, idx, sc, depth);
        }
        let inner = Scope {
            sym: Some(idx),
            prefix: qualname,
            kind: if is_class { ScopeKind::Class } else { ScopeKind::Function },
        };
        if is_class {
            if let Some(b) = body {
                self.children(b, &inner, depth);
            }
            return;
        }
        self.locals.push(Vec::new());
        if let Some(params) = self.fld(def, f.parameters) {
            self.parameters(params, &inner, depth);
        }
        if let Some(rt) = self.fld(def, f.return_type) {
            self.type_refs(rt, Some(idx), depth);
        }
        if let Some(b) = body {
            self.children(b, &inner, depth);
        }
        self.locals.pop();
    }

    fn parameters(&mut self, params: Node<'a>, sc: &Scope, depth: u32) {
        let f = &self.tb.f;
        let (b, e) = self.kids(params);
        let ps: Vec<Node<'a>> = (b..e).map(|i| self.at(i)).collect();
        self.release(b);
        for p in ps {
            match p.kind() {
                "identifier" => self.bind(p),
                "typed_parameter" | "default_parameter" | "typed_default_parameter" => {
                    if let Some(nm) = self.fld(p, f.name).or_else(|| p.named_child(0)) {
                        self.bind(nm); // typed_parameter: first child is the name or splat
                    }
                    if let Some(t) = self.fld(p, f.ty) {
                        self.type_refs(t, sc.sym, depth);
                    }
                    if let Some(v) = self.fld(p, f.value) {
                        self.visit(v, sc, depth + 1);
                    }
                }
                "list_splat_pattern" | "dictionary_splat_pattern" => {
                    if let Some(first) = p.named_child(0) {
                        self.bind(first);
                    }
                }
                _ => {}
            }
        }
    }

    fn docstring(&self, body: Node<'a>) -> Option<String> {
        let first = body.named_child(0)?;
        if self.k(first) != K::ExprStmt {
            return None;
        }
        let s = first.named_child(0)?;
        if self.k(s) != K::Str {
            return None;
        }
        let content = self.string_value(s)?;
        content.lines().map(str::trim).find(|l| !l.is_empty()).map(|l| cap(l, MAX_DISPLAY))
    }

    fn decorator(&mut self, d: Node<'a>, idx: usize, sc: &Scope, depth: u32) {
        let Some(expr) = d.named_child(0) else { return };
        let here = Scope { sym: Some(idx), prefix: sc.prefix.clone(), kind: sc.kind };
        if self.k(expr) == K::Call {
            if self.route_decorator(d, expr, idx) {
                // response_model=Foo, dependencies=[Depends(x)]: still refs.
                if let Some(args) = self.fld(expr, self.tb.f.arguments) {
                    self.call_args(args, Some(idx));
                    self.children(args, &here, depth);
                }
                return;
            }
            self.call(expr, &here, Some(idx), depth);
            return;
        }
        // `@name` / `@mod.name`: a reference to the decorator function.
        if let Some((name, recv)) = self.name_recv(expr) {
            // `@property`, `@x.setter`: builtins, not project symbols.
            let noise = match &recv {
                None => BUILTINS.contains(&name.as_str()),
                Some(_) => matches!(name.as_str(), "setter" | "getter" | "deleter"),
            };
            if !noise {
                self.push_ref(Some(idx), RefKind::Reference, name, recv, line(d));
            }
        }
    }

    // ---- module/class level statements ------------------------------------

    fn top_statement(&mut self, n: Node<'a>, sc: &Scope, depth: u32) {
        let f = &self.tb.f;
        let Some(inner) = n.named_child(0) else { return };
        let ik = self.k(inner);
        if !matches!(ik, K::Assignment | K::AugAssignment) {
            self.visit(inner, sc, depth + 1);
            return;
        }
        let right = self.fld(inner, f.right);
        let name = self
            .fld(inner, f.left)
            .filter(|l| self.k(*l) == K::Identifier)
            .map(|l| self.t(l).into_owned());
        let Some(name) = name else {
            self.assignment(inner, sc, sc.sym, depth);
            return;
        };
        if name == "__all__" {
            if let Some(r) = right {
                self.dunder_all(r);
            }
            return;
        }
        if sc.kind == ScopeKind::Module {
            if let Some(v) = right.and_then(|r| self.str_or_const(r)) {
                self.consts.insert(name.clone(), v);
            }
        }
        let call_name = right.filter(|r| self.k(*r) == K::Call).and_then(|r| {
            let func = self.fld(r, f.function)?;
            self.name_recv(func).map(|(nm, _)| nm)
        });
        let mut from = sc.sym;
        let noteworthy = is_const_name(&name) || call_name.as_deref().is_some_and(is_capitalized);
        if noteworthy && ik == K::Assignment {
            let idx = self.facts.symbols.len();
            let qualname = self.quals.unique(join_qual(&sc.prefix, &name));
            self.facts.symbols.push(SymbolFact {
                kind: SymbolKind::Variable,
                name: name.clone(),
                qualname,
                start_line: line(n),
                end_line: end_line(n),
                parent: sc.sym,
                signature: first_line(n, self.src),
                doc: None,
                exported: !name.starts_with('_'),
                bases: Vec::new(),
                decorators: Vec::new(),
            });
            from = Some(idx);
        }
        if call_name.as_deref().is_some_and(|c| c.ends_with("APIRouter")) {
            if let Some(r) = right {
                self.router_def(n, r, name);
            }
        }
        self.assignment(inner, sc, from, depth);
    }

    fn assignment(&mut self, n: Node<'a>, sc: &Scope, from: Option<usize>, depth: u32) {
        let f = &self.tb.f;
        if let Some(l) = self.fld(n, f.left) {
            if sc.kind == ScopeKind::Function {
                self.bind(l);
            } else if self.k(l) != K::Identifier {
                // `a.b = x` / `x[k] = y` at module level: the target can call things.
                self.visit_from(l, sc, from, depth);
            }
        }
        if let Some(t) = self.fld(n, f.ty) {
            self.type_refs(t, from, depth);
        }
        if let Some(r) = self.fld(n, f.right) {
            if matches!(self.k(r), K::Identifier | K::Attribute) {
                self.value_ref(r, from);
            }
            self.visit_from(r, sc, from, depth);
        }
    }

    /// Visit with a different `from` than the scope's (a module-level Variable).
    fn visit_from(&mut self, n: Node<'a>, sc: &Scope, from: Option<usize>, depth: u32) {
        if from == sc.sym {
            self.visit(n, sc, depth + 1);
        } else {
            let s = Scope { sym: from, prefix: sc.prefix.clone(), kind: sc.kind };
            self.visit(n, &s, depth + 1);
        }
    }

    // ---- locals ----------------------------------------------------------

    /// Names bound by an assignment target. A worklist, not recursion.
    fn bind(&mut self, target: Node<'a>) {
        if self.locals.is_empty() {
            return;
        }
        let mut todo = vec![target];
        while let Some(t) = todo.pop() {
            if self.k(t) == K::Identifier {
                let s = self.t(t).into_owned();
                self.bind_name(&s);
            } else if matches!(
                t.kind(),
                "pattern_list" | "tuple_pattern" | "list_pattern" | "expression_list" | "tuple" | "list"
                    | "list_splat_pattern" | "dictionary_splat_pattern" | "parenthesized_expression"
                    | "as_pattern_target"
            ) {
                let mut c = t.walk();
                todo.extend(t.named_children(&mut c));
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

    pub fn is_local(&self, name: &str) -> bool {
        self.locals.iter().rev().any(|f| f.iter().any(|x| x == name))
    }

    // ---- refs --------------------------------------------------------------

    /// `(name, receiver)` for an identifier or an attribute chain.
    pub fn name_recv(&self, f: Node<'a>) -> Option<(String, Option<String>)> {
        match self.k(f) {
            K::Identifier => Some((self.t(f).into_owned(), None)),
            K::Attribute => {
                let attr = self.t(self.fld(f, self.tb.f.attribute)?).into_owned();
                let obj = self.fld(f, self.tb.f.object)?;
                Some((attr, Some(self.chain(obj, 0))))
            }
            _ => None,
        }
    }

    pub fn push_ref(&mut self, from: Option<usize>, kind: RefKind, name: String, receiver: Option<String>, line: u32) {
        self.facts.refs.push(RefFact { from, kind, name, receiver, line });
    }

    /// What the call itself says; `true` = a router include, nothing in it to visit. (Apart
    /// from `call`, which recurses, so that its frame stays small.)
    fn call_facts(&mut self, n: Node<'a>, func: Option<Node<'a>>, args: Option<Node<'a>>, from: Option<usize>) -> bool {
        if let Some((name, recv)) = func.and_then(|x| self.name_recv(x)) {
            if recv.as_deref() == Some("__all__") {
                self.all_unknown = true; // `__all__.extend(other.__all__)`
            }
            if name == "include_router" && recv.is_some() {
                self.include_router(n, args, recv);
                return true;
            }
            self.ws_client(n, &name, recv.as_deref(), args, from);
            let routed = match name.as_str() {
                "add_api_route" | "add_websocket_route" | "add_api_websocket_route" => {
                    recv.as_deref().is_some_and(is_pure)
                        && args.is_some_and(|a| self.add_api_route(n, a, recv.clone().unwrap_or_default(), from, &name))
                }
                // `WebSocketRoute("/x", endpoint)` in a `routes=[…]` list: no router.
                "WebSocketRoute" => args.is_some_and(|a| self.add_api_route(n, a, String::new(), from, &name)),
                _ => false,
            };
            if !routed && self.keep_call(&name, recv.as_deref()) {
                let kind = if is_capitalized(&name) { RefKind::Instantiate } else { RefKind::Call };
                self.push_ref(from, kind, name, recv, line(n));
            }
        }
        if let Some(a) = args {
            self.call_args(a, from);
        }
        false
    }

    pub fn call(&mut self, n: Node<'a>, sc: &Scope, from: Option<usize>, depth: u32) {
        let f = &self.tb.f;
        let func = self.fld(n, f.function);
        let args = self.fld(n, f.arguments);
        if self.call_facts(n, func, args, from) {
            return;
        }
        let s;
        let sc2 = if from == sc.sym {
            sc
        } else {
            s = Scope { sym: from, prefix: sc.prefix.clone(), kind: sc.kind };
            &s
        };
        if let Some(x) = func {
            // `foo(x).bar()`: the inner call is in the function's object.
            if self.k(x) != K::Identifier {
                self.visit(x, sc2, depth + 1);
            }
        }
        if let Some(a) = args {
            self.children(a, sc2, depth);
        }
    }

    fn keep_call(&self, name: &str, recv: Option<&str>) -> bool {
        match recv {
            None => !BUILTINS.contains(&name) && !self.is_local(name),
            Some(r) => {
                let root = r.split('.').next().unwrap_or(r);
                if NOISE_RECEIVERS.contains(&root) {
                    return false;
                }
                root == "self" || root == "cls" || !NOISE_METHODS.contains(&name)
            }
        }
    }

    /// Identifiers / dotted names passed as arguments: callbacks, `Depends(get_db)`.
    pub fn call_args(&mut self, args: Node<'a>, from: Option<usize>) {
        if self.k(args) != K::ArgList {
            return;
        }
        let (b, e) = self.kids(args);
        let vals: Vec<Node<'a>> = (b..e)
            .filter_map(|i| {
                let a = self.at(i);
                if self.k(a) == K::KeywordArg { self.fld(a, self.tb.f.value) } else { Some(a) }
            })
            .filter(|v| matches!(self.k(*v), K::Identifier | K::Attribute))
            .collect();
        self.release(b);
        for v in vals {
            self.value_ref(v, from);
        }
    }

    fn value_ref(&mut self, v: Node<'a>, from: Option<usize>) {
        let Some((name, recv)) = self.name_recv(v) else { return };
        match &recv {
            None => {
                if BUILTINS.contains(&name.as_str()) || self.is_local(&name) {
                    return;
                }
            }
            Some(r) => {
                if !is_pure(r) {
                    return;
                }
                let root = r.split('.').next().unwrap_or(r);
                if root != "self" && root != "cls" && self.is_local(root) {
                    return; // attribute of a local value: not resolvable
                }
            }
        }
        self.push_ref(from, RefKind::Reference, name, recv, line(v));
    }

    /// Names in a type annotation: `x: Foo`, `-> list[Bar]`, `y: mod.Baz | None`.
    fn type_refs(&mut self, n: Node<'a>, from: Option<usize>, depth: u32) {
        if depth > MAX_DEPTH {
            self.depth_hit = true;
            return;
        }
        match self.k(n) {
            K::Identifier | K::Attribute => {
                if let Some((name, recv)) = self.name_recv(n) {
                    let pure = recv.as_deref().is_none_or(is_pure);
                    if pure && (recv.is_some() || !BUILTINS.contains(&name.as_str())) {
                        self.push_ref(from, RefKind::Reference, name, recv, line(n));
                    }
                }
            }
            K::Str | K::ConcatStr => {}
            _ => {
                let (b, e) = self.kids(n);
                let ks: Vec<Node<'a>> = (b..e).map(|i| self.at(i)).collect();
                self.release(b);
                for ch in ks {
                    self.type_refs(ch, from, depth + 1);
                }
            }
        }
    }

    /// A receiver as written, calls as `()`, subscripts as `[]`:
    /// `self.repo` · `db.execute().mappings` · `x[]`.
    pub fn chain(&self, n: Node<'a>, depth: u32) -> String {
        if depth > 32 {
            return "?".into();
        }
        let f = &self.tb.f;
        let sub = |id: u16| self.fld(n, id).map(|x| self.chain(x, depth + 1)).unwrap_or_else(|| "?".into());
        match self.k(n) {
            K::Identifier => self.t(n).into_owned(),
            K::Attribute => {
                let attr = self.fld(n, f.attribute).map(|a| self.t(a).into_owned()).unwrap_or_default();
                format!("{}.{attr}", sub(f.object))
            }
            K::Call => format!("{}()", sub(f.function)),
            K::Subscript => format!("{}[]", sub(f.value)),
            K::Paren | K::Await => n.named_child(0).map(|i| self.chain(i, depth + 1)).unwrap_or_else(|| "?".into()),
            K::Str | K::ConcatStr => "\"\"".into(),
            _ => "?".into(),
        }
    }
}

/// Only identifiers and dots.
pub(super) fn is_pure(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.' || b >= 0x80)
}
