//! TS/JS module edges: `import`, `export` (clauses, re-exports, defaults), dynamic
//! `import()` and CommonJS `require`.

use tree_sitter::Node;

use super::common::line;
use super::ecma::{Scope, ScopeKind, Walker};
use crate::model::{ImportFact, SymbolKind};

impl<'a> Walker<'a> {
    pub(super) fn export(&mut self, n: Node<'a>, sc: &Scope, depth: u32) {
        let source = n.child_by_field_id(self.tb.f.source).and_then(|s| self.string_lit(s));
        if let Some(d) = n.child_by_field_id(self.tb.f.declaration) {
            match d.kind() {
                "function_declaration" | "generator_function_declaration" => {
                    let first = self.facts.symbols.len();
                    self.function_decl(d, n, true, sc, depth);
                    if self.next_pages && self.is_default_export(n) && self.facts.symbols.len() > first {
                        self.push_serve(Some(first), "ANY", line(n));
                    }
                }
                "class_declaration" | "abstract_class_declaration" => self.class_decl(d, n, None, true, sc, depth),
                "interface_declaration" | "type_alias_declaration" | "enum_declaration" => {
                    self.type_decl(d, n, true, sc, depth);
                }
                "lexical_declaration" | "variable_declaration" => self.declaration(d, n, true, sc, depth),
                _ => self.visit(d, sc, depth + 1),
            }
            return;
        }
        if let Some(v) = n.child_by_field_id(self.tb.f.value) {
            // export default <expr>
            match v.kind() {
                "identifier" => {
                    let local = self.t(v).into_owned();
                    self.clause_exports.push((local, "default".into(), line(n)));
                }
                "call_expression" if self.next_pages => {
                    self.wrapped_default.push((self.wrapped_handler(v, 0), line(n)));
                    self.visit(v, sc, depth + 1);
                }
                "function_expression" | "function" | "arrow_function" | "generator_function" => {
                    let name = v.child_by_field_id(self.tb.f.name).map(|x| self.t(x).into_owned());
                    let name = name.unwrap_or_else(|| "default".into());
                    let idx = self.push_symbol(SymbolKind::Function, &name, n, v, true, sc, Vec::new(), Vec::new());
                    let inner = self.inner_scope(idx, ScopeKind::Function);
                    self.locals.push(Vec::new());
                    self.fn_inner(v, &inner, depth);
                    self.locals.pop();
                }
                "class" => self.class_decl(v, n, None, true, sc, depth),
                _ => self.visit(v, sc, depth + 1),
            }
            return;
        }
        let l = line(n);
        let mut c = n.walk();
        let mut saw_clause = false;
        for ch in n.named_children(&mut c) {
            match ch.kind() {
                "export_clause" => {
                    saw_clause = true;
                    let mut c2 = ch.walk();
                    for spec in ch.named_children(&mut c2) {
                        if spec.kind() != "export_specifier" {
                            continue;
                        }
                        let Some(nm) = spec.child_by_field_id(self.tb.f.name).map(|x| self.name_or_str(x)) else {
                            continue;
                        };
                        let outer = spec.child_by_field_id(self.tb.f.alias).map(|x| self.name_or_str(x));
                        let outer = outer.unwrap_or_else(|| nm.clone());
                        match &source {
                            Some(m) => self.facts.imports.push(ImportFact {
                                local: outer,
                                module: m.clone(),
                                imported: Some(nm),
                                level: 0,
                                line: l,
                                reexport: true,
                            }),
                            None => self.clause_exports.push((nm, outer, line(spec))),
                        }
                    }
                }
                "namespace_export" => {
                    saw_clause = true;
                    let ns = ch.named_child(0).map(|x| self.name_or_str(x)).unwrap_or_else(|| "*".into());
                    if let Some(m) = &source {
                        self.facts.imports.push(ImportFact {
                            local: ns,
                            module: m.clone(),
                            imported: Some("*".into()),
                            level: 0,
                            line: l,
                            reexport: true,
                        });
                    }
                }
                _ => {}
            }
        }
        if !saw_clause {
            if let Some(m) = source {
                // export * from "./x"
                self.facts.imports.push(ImportFact {
                    local: "*".into(),
                    module: m,
                    imported: Some("*".into()),
                    level: 0,
                    line: l,
                    reexport: true,
                });
            }
        }
    }

    fn is_default_export(&self, n: Node<'a>) -> bool {
        let mut c = n.walk();
        let found = n.children(&mut c).any(|ch| ch.kind() == "default");
        found
    }

    /// The first identifier argument of `wrap(wrap2(handler), opts)`: the handler it wraps.
    fn wrapped_handler(&self, call: Node<'a>, depth: u32) -> Option<String> {
        let args = call.child_by_field_id(self.tb.f.arguments).filter(|_| depth < 4)?;
        let mut c = args.walk();
        let found = args.named_children(&mut c).find_map(|a| match a.kind() {
            "identifier" => Some(self.t(a).into_owned()),
            "call_expression" => self.wrapped_handler(a, depth + 1),
            _ => None,
        });
        found
    }

    pub(super) fn name_or_str(&self, n: Node<'a>) -> String {
        if n.kind() == "string" {
            self.string_lit(n).unwrap_or_default()
        } else {
            self.t(n).into_owned()
        }
    }

    // ---- imports -----------------------------------------------------------

    pub(super) fn import(&mut self, n: Node<'a>) {
        let l = line(n);
        let module = n.child_by_field_id(self.tb.f.source).and_then(|s| self.string_lit(s));
        let mut c = n.walk();
        let mut bound = false;
        for ch in n.named_children(&mut c) {
            match ch.kind() {
                "import_clause" => {
                    let Some(m) = &module else { continue };
                    let mut c2 = ch.walk();
                    for b in ch.named_children(&mut c2) {
                        match b.kind() {
                            "identifier" => {
                                bound = true;
                                self.push_import(self.t(b).into_owned(), m.clone(), Some("default".into()), l, false);
                            }
                            "namespace_import" => {
                                if let Some(id) = b.named_child(0) {
                                    bound = true;
                                    self.push_import(self.t(id).into_owned(), m.clone(), Some("*".into()), l, false);
                                }
                            }
                            "named_imports" => {
                                let mut c3 = b.walk();
                                for spec in b.named_children(&mut c3) {
                                    if spec.kind() != "import_specifier" {
                                        continue;
                                    }
                                    let Some(nm) = spec.child_by_field_id(self.tb.f.name).map(|x| self.name_or_str(x)) else {
                                        continue;
                                    };
                                    let local = spec.child_by_field_id(self.tb.f.alias).map(|x| self.t(x).into_owned());
                                    bound = true;
                                    self.push_import(local.unwrap_or_else(|| nm.clone()), m.clone(), Some(nm), l, false);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                "import_require_clause" => {
                    // import x = require("y")
                    let id = ch.named_child(0).map(|x| self.t(x).into_owned());
                    let src = ch.child_by_field_id(self.tb.f.source).and_then(|s| self.string_lit(s));
                    if let (Some(id), Some(src)) = (id, src) {
                        bound = true;
                        self.push_import(id, src, Some("*".into()), l, false);
                    }
                }
                _ => {}
            }
        }
        if !bound {
            if let Some(m) = module {
                self.push_import(String::new(), m, None, l, false); // side effect
            }
        }
    }

    pub(super) fn push_import(&mut self, local: String, module: String, imported: Option<String>, line: u32, reexport: bool) {
        self.facts.imports.push(ImportFact { local, module, imported, level: 0, line, reexport });
    }

    /// `const x = require("y")` / `const m = await import("y")`: an import bound to `name`.
    pub(super) fn import_binding(&mut self, v: Node<'a>, name: &str) -> bool {
        let call = if v.kind() == "await_expression" { v.named_child(0) } else { Some(v) };
        let Some(call) = call.filter(|c| c.kind() == "call_expression") else { return false };
        let Some(module) = self.import_call_module(call) else { return false };
        self.push_import(name.to_string(), module, Some("*".into()), line(call), false);
        true
    }

    /// `const { a, b: c } = require("x")`, `const { POST } = await import("./route")`.
    pub(super) fn require_destructure(&mut self, pattern: Node<'a>, v: Node<'a>) -> bool {
        let call = if v.kind() == "await_expression" { v.named_child(0) } else { Some(v) };
        let Some(v) = call.filter(|c| c.kind() == "call_expression" && pattern.kind() == "object_pattern") else {
            return false;
        };
        let Some(module) = self.import_call_module(v) else { return false };
        let l = line(v);
        let mut c = pattern.walk();
        for p in pattern.named_children(&mut c) {
            match p.kind() {
                "shorthand_property_identifier_pattern" => {
                    let s = self.t(p).into_owned();
                    self.push_import(s.clone(), module.clone(), Some(s), l, false);
                }
                "pair_pattern" => {
                    let k = p.child_by_field_id(self.tb.f.key).map(|x| self.t(x).into_owned());
                    let val = p.child_by_field_id(self.tb.f.value).filter(|x| x.kind() == "identifier");
                    if let (Some(k), Some(val)) = (k, val) {
                        let local = self.t(val).into_owned();
                        self.push_import(local, module.clone(), Some(k), l, false);
                    }
                }
                _ => {}
            }
        }
        true
    }

    /// Module of `require("x")` or `import("x")` with a literal argument.
    pub(super) fn import_call_module(&self, call: Node<'a>) -> Option<String> {
        let f = call.child_by_field_id(self.tb.f.function)?;
        let is_import = f.kind() == "import" || (f.kind() == "identifier" && self.t(f) == "require");
        if !is_import {
            return None;
        }
        let args = call.child_by_field_id(self.tb.f.arguments)?;
        let first = args.named_child(0)?;
        self.string_lit(first)
    }
}
