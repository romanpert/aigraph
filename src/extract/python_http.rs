//! Python: imports, string literals, `__all__`, and FastAPI (decorated routes,
//! `add_api_route`, `APIRouter(prefix=…)`, `include_router(…, prefix=…)`).

use tree_sitter::Node;

use super::common::{line, ws_path};
use super::python::{is_pure, Walker, K};
use crate::model::{ImportFact, RouteFact, RouteSide, RouterFact, SymbolKind};

const ROUTE_METHODS: &[&str] =
    &["get", "post", "put", "patch", "delete", "head", "options", "api_route", "websocket", "websocket_route"];

impl<'a> Walker<'a> {
    /// Fill `prefix_hint` from routers defined in this file and bind
    /// `add_api_route` handlers to their symbols.
    pub fn finish_http(&mut self) {
        let defs: Vec<(String, Option<String>)> = self
            .facts
            .routers
            .iter()
            .filter(|r| r.included_into.is_none())
            .map(|r| (r.router.clone(), r.prefix.clone()))
            .collect();
        for r in &mut self.facts.routes {
            if let Some(name) = &r.router {
                if let Some((_, p)) = defs.iter().rev().find(|(n, _)| n == name) {
                    r.prefix_hint = p.clone();
                }
            }
        }
        for (ri, handler) in std::mem::take(&mut self.pending_handlers) {
            let found = self.facts.symbols.iter().rposition(|s| {
                s.name == handler && matches!(s.kind, SymbolKind::Function | SymbolKind::Method)
            });
            if found.is_some() {
                self.facts.routes[ri].from = found;
            }
        }
    }

    /// `@X.get("/p", …)` … `@X.api_route("/p", methods=[…])`. `false` = not a route.
    pub fn route_decorator(&mut self, d: Node<'a>, call: Node<'a>, idx: usize) -> bool {
        let f = &self.tb.f;
        let Some(func) = self.fld(call, f.function).filter(|x| self.k(*x) == K::Attribute) else {
            return false;
        };
        let Some(verb) = self.fld(func, f.attribute).map(|a| self.t(a).into_owned()) else { return false };
        if !ROUTE_METHODS.contains(&verb.as_str()) {
            return false;
        }
        let Some(router) = self.fld(func, f.object).map(|o| self.chain(o, 0)).filter(|r| is_pure(r)) else {
            return false;
        };
        let Some(args) = self.fld(call, f.arguments) else { return false };
        let Some(path) = self.route_path(args) else { return false };
        for method in self.methods(args, &verb) {
            self.facts.routes.push(RouteFact {
                side: RouteSide::Serve,
                method,
                path: path.clone(),
                router: Some(router.clone()),
                prefix_hint: None,
                from: Some(idx),
                line: line(d),
            });
        }
        true
    }

    /// First positional string, or `path="…"`; must look like a path (`/…` or empty).
    fn route_path(&mut self, args: Node<'a>) -> Option<String> {
        let (b, e) = self.kids(args);
        let mut found = None;
        for i in b..e {
            let a = self.at(i);
            match self.k(a) {
                K::Comment => {}
                K::KeywordArg => {
                    if self.kw_name(a).as_deref() == Some("path") {
                        found = self.fld(a, self.tb.f.value).and_then(|v| self.str_or_const(v));
                    }
                }
                _ => {
                    found = self.str_or_const(a);
                    break;
                }
            }
        }
        self.release(b);
        found.filter(|p| p.is_empty() || p.starts_with('/'))
    }

    fn kw_name(&self, a: Node<'a>) -> Option<String> {
        self.fld(a, self.tb.f.name).map(|n| self.t(n).into_owned())
    }

    /// The verb, or `methods=[…]` for `api_route`/`add_api_route` (`ANY` when absent).
    fn methods(&mut self, args: Node<'a>, verb: &str) -> Vec<String> {
        if verb.to_ascii_lowercase().contains("websocket") {
            return vec!["WS".into()];
        }
        if !matches!(verb, "api_route" | "add_api_route") {
            return vec![verb.to_ascii_uppercase()];
        }
        let mut out = Vec::new();
        if let Some(v) = self.kwarg_node(args, "methods") {
            let (b, e) = self.kids(v);
            for i in b..e {
                let s = self.at(i);
                if let Some(m) = self.string_value(s) {
                    out.push(m.to_ascii_uppercase());
                }
            }
            self.release(b);
        }
        if out.is_empty() {
            out.push("ANY".into());
        }
        out
    }

    fn kwarg_node(&mut self, args: Node<'a>, key: &str) -> Option<Node<'a>> {
        let (b, e) = self.kids(args);
        let hit = (b..e).map(|i| self.at(i)).find(|a| {
            self.k(*a) == K::KeywordArg && self.kw_name(*a).as_deref() == Some(key)
        });
        self.release(b);
        hit.and_then(|a| self.fld(a, self.tb.f.value))
    }

    pub fn str_or_const(&self, n: Node<'a>) -> Option<String> {
        match self.k(n) {
            K::Str | K::ConcatStr => self.string_value(n),
            K::Identifier => self.consts.get(self.t(n).as_ref()).cloned(),
            _ => None,
        }
    }

    /// `router = APIRouter(prefix="/x")` (statement `n`, call `r`, bound to `name`).
    pub fn router_def(&mut self, n: Node<'a>, r: Node<'a>, name: String) {
        let prefix = self
            .fld(r, self.tb.f.arguments)
            .and_then(|a| self.kwarg_node(a, "prefix"))
            .and_then(|v| self.str_or_const(v));
        self.facts.routers.push(RouterFact { router: name, included_into: None, prefix, line: line(n) });
    }

    /// `parent.include_router(x.router, prefix="/y")`.
    pub fn include_router(&mut self, n: Node<'a>, args: Option<Node<'a>>, recv: Option<String>) {
        let Some(args) = args else { return };
        let (b, e) = self.kids(args);
        let first = (b..e).map(|i| self.at(i)).find(|a| !matches!(self.k(*a), K::KeywordArg | K::Comment));
        self.release(b);
        let Some(first) = first else { return };
        let router = self.chain(first, 0);
        let prefix = self.kwarg_node(args, "prefix").and_then(|v| self.str_or_const(v));
        self.facts.routers.push(RouterFact { router, included_into: recv, prefix, line: line(n) });
    }

    /// `websockets.connect(url)` / `session.ws_connect(url)`: a `WS` call.
    pub fn ws_client(&mut self, n: Node<'a>, name: &str, recv: Option<&str>, args: Option<Node<'a>>, from: Option<usize>) {
        let websockets = name == "connect" && recv.is_some_and(|r| r.split('.').next() == Some("websockets"));
        if !(websockets || name == "ws_connect") {
            return;
        }
        let Some(args) = args else { return };
        let (b, e) = self.kids(args);
        let first = (b..e).map(|i| self.at(i)).find(|a| !matches!(self.k(*a), K::KeywordArg | K::Comment));
        self.release(b);
        let url = first.and_then(|a| self.str_or_const(a));
        if let Some(path) = url.and_then(|u| ws_path(&u, "{")) {
            let method = "WS".into();
            self.facts.routes.push(RouteFact {
                side: RouteSide::Call,
                method,
                path,
                router: None,
                prefix_hint: None,
                from,
                line: line(n),
            });
        }
    }

    /// `router.add_api_route("/x", handler, methods=["GET"])`, `add_websocket_route("/x", handler)`.
    pub fn add_api_route(&mut self, n: Node<'a>, args: Node<'a>, router: String, from: Option<usize>, verb: &str) -> bool {
        let Some(path) = self.route_path(args) else { return false };
        let (b, e) = self.kids(args);
        let handler = (b..e)
            .map(|i| self.at(i))
            .filter(|a| !matches!(self.k(*a), K::KeywordArg | K::Comment))
            .nth(1)
            .or_else(|| self.kwarg_node(args, "endpoint"))
            .filter(|h| self.k(*h) == K::Identifier)
            .map(|h| self.t(h).into_owned());
        self.release(b);
        for method in self.methods(args, verb) {
            let ri = self.facts.routes.len();
            self.facts.routes.push(RouteFact {
                side: RouteSide::Serve,
                method,
                path: path.clone(),
                router: (!router.is_empty()).then(|| router.clone()),
                prefix_hint: None,
                from,
                line: line(n),
            });
            if let Some(h) = &handler {
                self.pending_handlers.push((ri, h.clone()));
            }
        }
        true
    }

    /// `__all__ = ["a", "b"]` / `__all__ += [...]`. Anything but a literal list of strings
    /// makes the whole list unknown.
    pub fn dunder_all(&mut self, r: Node<'a>) {
        let literal = matches!(r.kind(), "list" | "tuple");
        let (b, e) = self.kids(r);
        for i in b..e {
            let s = self.at(i);
            match self.string_value(s) {
                Some(v) => self.facts.exports.get_or_insert_default().push(v),
                None => self.all_unknown |= s.kind() != "comment",
            }
        }
        self.release(b);
        if literal {
            self.facts.exports.get_or_insert_default(); // `[]` is a list too
        } else {
            self.all_unknown = true;
        }
    }

    /// Literal text of a string node as written (f-string `{x}` kept, quotes and prefix
    /// dropped); concatenated strings are joined.
    pub fn string_value(&self, n: Node<'a>) -> Option<String> {
        match self.k(n) {
            K::Str => {
                let mut start = None;
                let mut end = None;
                let mut c = n.walk();
                for ch in n.children(&mut c) {
                    match ch.kind() {
                        "string_start" => start = Some(ch.end_byte()),
                        "string_end" => end = Some(ch.start_byte()),
                        _ => {}
                    }
                }
                let (Some(s), Some(e)) = (start, end) else { return None };
                let raw = String::from_utf8_lossy(self.src.get(s..e)?);
                // f"/{Z}/{{x}}" serves `/…/{x}`: the doubled braces are an escape.
                let fstring = self.src[n.start_byte()..s].iter().any(|b| matches!(b, b'f' | b'F'));
                Some(if fstring { raw.replace("{{", "{").replace("}}", "}") } else { raw.into_owned() })
            }
            K::ConcatStr => {
                let mut out = String::new();
                let mut c = n.walk();
                for ch in n.named_children(&mut c) {
                    out.push_str(&self.string_value(ch)?);
                }
                Some(out)
            }
            _ => None,
        }
    }

    // ---- imports -----------------------------------------------------------

    fn alias_pair(&self, nm: Node<'a>) -> Option<(String, String)> {
        if nm.kind() == "aliased_import" {
            let name = self.fld(nm, self.tb.f.name).map(|x| self.t(x).into_owned())?;
            let alias = self.fld(nm, self.tb.f.alias).map(|x| self.t(x).into_owned())?;
            Some((name, alias))
        } else {
            let s = self.t(nm).into_owned();
            Some((s.clone(), s))
        }
    }

    /// `import a.b` binds local `a.b` (as written, so `a.b.f()` matches it), `import a.b as c` binds `c`.
    pub fn import(&mut self, n: Node<'a>) {
        let l = line(n);
        let mut c = n.walk();
        let names: Vec<Node<'a>> = n.children_by_field_name("name", &mut c).collect();
        for nm in names {
            let Some((module, local)) = self.alias_pair(nm) else { continue };
            self.facts.imports.push(ImportFact { local, module, imported: None, level: 0, line: l, reexport: false });
        }
    }

    /// `from ..x import y as z`, `from . import m`, `from x import *`.
    /// In `__init__.py` every module-level from-import is a re-export; so is `x as x`.
    pub fn import_from(&mut self, n: Node<'a>, module_level: bool) {
        let Some(m) = self.fld(n, self.tb.f.module_name) else { return };
        let (module, level) = if m.kind() == "relative_import" {
            let mut level = 0;
            let mut module = String::new();
            let mut c = m.walk();
            for ch in m.named_children(&mut c) {
                match ch.kind() {
                    "import_prefix" => level = self.t(ch).bytes().filter(|&b| b == b'.').count() as u32,
                    "dotted_name" => module = self.t(ch).into_owned(),
                    _ => {}
                }
            }
            (module, level)
        } else {
            (self.t(m).into_owned(), 0)
        };
        let pkg_reexport = self.is_init && module_level;
        let l = line(n);
        let mut c = n.walk();
        let names: Vec<Node<'a>> = n.children_by_field_name("name", &mut c).collect();
        for nm in &names {
            let Some((imported, local)) = self.alias_pair(*nm) else { continue };
            let reexport = pkg_reexport || (nm.kind() == "aliased_import" && imported == local);
            self.facts.imports.push(ImportFact {
                local,
                module: module.clone(),
                imported: Some(imported),
                level,
                line: l,
                reexport,
            });
        }
        if names.is_empty() {
            let mut c = n.walk();
            let star = n.named_children(&mut c).any(|ch| ch.kind() == "wildcard_import");
            if star {
                self.facts.imports.push(ImportFact {
                    local: "*".into(),
                    module,
                    imported: Some("*".into()),
                    level,
                    line: l,
                    reexport: pkg_reexport,
                });
            }
        }
    }
}
