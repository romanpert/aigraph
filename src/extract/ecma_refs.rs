//! TS/JS refs (calls, `new`, JSX renders, value uses) and literals (strings, templates,
//! module-level string constants).

use tree_sitter::Node;

use super::common::{collapse_ws, is_capitalized, line};
use super::ecma::{is_pure, Scope, Walker, K};
use super::ecma_noise::*;
use crate::model::{RefFact, RefKind};

impl<'a> Walker<'a> {
    // ---- refs --------------------------------------------------------------

    pub(super) fn push_ref(&mut self, from: Option<usize>, kind: RefKind, name: String, receiver: Option<String>, line: u32) {
        self.facts.refs.push(RefFact { from, kind, name, receiver, line });
    }

    /// `(name, receiver)` for an identifier or a member chain.
    /// A receiver as written, calls as `()`, subscripts as `[]`: `this.repo`, `api.get().json`.
    pub(super) fn chain(&self, n: Node<'a>, depth: u32) -> String {
        if depth > 32 {
            return "?".into();
        }
        let f = &self.tb.f;
        let sub = |id: u16| n.child_by_field_id(id).map(|x| self.chain(x, depth + 1)).unwrap_or_else(|| "?".into());
        match self.k(n) {
            K::Ident | K::This => self.t(n).into_owned(),
            K::Member => {
                let prop = n.child_by_field_id(f.property).map(|p| self.t(p).into_owned()).unwrap_or_default();
                format!("{}.{prop}", sub(f.object))
            }
            K::Call => format!("{}()", sub(f.function)),
            K::Subscript => format!("{}[]", sub(f.object)),
            K::Wrap => n.named_child(0).map(|i| self.chain(i, depth + 1)).unwrap_or_else(|| "?".into()),
            _ => "?".into(),
        }
    }

    pub(super) fn name_recv(&self, x: Node<'a>) -> Option<(String, Option<String>)> {
        match self.k(x) {
            K::Ident => Some((self.t(x).into_owned(), None)),
            K::Member => {
                let prop = self.t(x.child_by_field_id(self.tb.f.property)?).into_owned();
                let obj = x.child_by_field_id(self.tb.f.object)?;
                Some((prop, Some(self.chain(obj, 0))))
            }
            _ => None,
        }
    }

    /// What the call itself says; `true` = an import, nothing in it to visit. (Apart from
    /// `call`, which recurses, so that its frame stays small.)
    fn call_facts(&mut self, n: Node<'a>, f: Option<Node<'a>>, args: Option<Node<'a>>, from: Option<usize>) -> bool {
        if let Some(m) = self.import_call_module(n) {
            // Unbound dynamic import / require: `dynamic(() => import("./X"))`.
            self.push_import(String::new(), m, None, line(n), false);
            return true;
        }
        if let Some((name, recv)) = f.and_then(|f| self.name_recv(f)) {
            let routed = self.http_call(n, &name, recv.as_deref(), args, from);
            if !routed && self.keep_call(&name, recv.as_deref()) {
                self.push_ref(from, RefKind::Call, name, recv.map(|r| self.hide_local(r)), line(n));
            }
        }
        if let Some(a) = args {
            self.call_args(a, from);
        }
        false
    }

    pub(super) fn call(&mut self, n: Node<'a>, sc: &Scope, depth: u32) {
        let f = n.child_by_field_id(self.tb.f.function);
        let args = n.child_by_field_id(self.tb.f.arguments);
        if self.call_facts(n, f, args, sc.sym) {
            return;
        }
        if let Some(f) = f {
            if f.kind() != "identifier" {
                self.visit(f, sc, depth + 1);
            }
        }
        if let Some(a) = args {
            self.visit(a, sc, depth + 1);
        }
        if let Some(ta) = n.child_by_field_id(self.tb.f.type_arguments) {
            self.visit(ta, sc, depth + 1);
        }
    }

    pub(super) fn new_expr(&mut self, n: Node<'a>, sc: &Scope, depth: u32) {
        if let Some(c) = n.child_by_field_id(self.tb.f.constructor) {
            if let Some((name, recv)) = self.name_recv(c) {
                if recv.is_none() {
                    self.http_new(n, &name, n.child_by_field_id(self.tb.f.arguments), sc.sym);
                }
                let noise = recv.is_none() && NOISE_CALLS.contains(&name.as_str());
                if !noise && !self.is_local(&name) {
                    self.push_ref(sc.sym, RefKind::Instantiate, name, recv, line(n));
                }
            }
        }
        if let Some(a) = n.child_by_field_id(self.tb.f.arguments) {
            self.call_args(a, sc.sym);
            self.visit(a, sc, depth + 1);
        }
        if let Some(ta) = n.child_by_field_id(self.tb.f.type_arguments) {
            self.visit(ta, sc, depth + 1);
        }
    }

    /// `logger.info()` where `logger` is a parameter: a value nobody knows, not the `logger`
    /// of the module. Written `?.info()`, it can only be found by a name that is unique.
    fn hide_local(&self, recv: String) -> String {
        let root = recv.find(['.', '(', '[']).unwrap_or(recv.len());
        if self.is_local(&recv[..root]) { format!("?{}", &recv[root..]) } else { recv }
    }

    pub(super) fn keep_call(&self, name: &str, recv: Option<&str>) -> bool {
        match recv {
            None => !NOISE_CALLS.contains(&name) && !self.is_local(name),
            Some(r) => {
                let root = r.split(['.', '(', '[']).next().unwrap_or(r);
                if NOISE_RECEIVERS.contains(&root) {
                    return false;
                }
                root == "this" || !NOISE_METHODS.contains(&name)
            }
        }
    }

    pub(super) fn call_args(&mut self, args: Node<'a>, from: Option<usize>) {
        if args.kind() != "arguments" {
            return;
        }
        let (b, e) = self.kids(args);
        for i in b..e {
            let a = self.at(i);
            if self.is_value_name(a) {
                self.value_ref(a, from);
            }
        }
        self.release(b);
    }

    pub(super) fn value_ref(&mut self, v: Node<'a>, from: Option<usize>) {
        let Some((name, recv)) = self.name_recv(v) else { return };
        match &recv {
            None => {
                if NOISE_VALUES.contains(&name.as_str()) || self.is_local(&name) {
                    return;
                }
            }
            Some(r) => {
                if !is_pure(r) {
                    return;
                }
                let root = r.split('.').next().unwrap_or(r);
                if root != "this" && (self.is_local(root) || NOISE_VALUES.contains(&root)) {
                    return;
                }
            }
        }
        self.push_ref(from, RefKind::Reference, name, recv, line(v));
    }

    pub(super) fn jsx_tag(&mut self, n: Node<'a>, sc: &Scope, depth: u32) {
        self.mark_jsx(sc);
        if let Some(nm) = n.child_by_field_id(self.tb.f.name) {
            let hit = match nm.kind() {
                "identifier" => {
                    let s = self.t(nm).into_owned();
                    is_capitalized(&s).then_some((s, None))
                }
                "member_expression" => self.name_recv(nm),
                _ => None,
            };
            if let Some((name, recv)) = hit {
                if !IGNORED_RENDERS.contains(&name.as_str()) && !(recv.is_none() && self.is_local(&name)) {
                    self.push_ref(sc.sym, RefKind::Render, name, recv, line(n));
                }
            }
        }
        let (b, e) = self.kids(n);
        for i in b..e {
            let ch = self.at(i);
            if matches!(self.k(ch), K::JsxAttr | K::JsxExpr | K::TypeArgs) {
                self.visit(ch, sc, depth + 1);
            }
        }
        self.release(b);
    }

    // ---- literals ----------------------------------------------------------

    pub(super) fn string_lit(&self, n: Node<'a>) -> Option<String> {
        if n.kind() != "string" {
            return None;
        }
        // Error recovery yields strings without their closing quote (a line break inside
        // the literal), so each quote is removed only if it is there.
        let s = self.t(n);
        let quote = s.chars().next().filter(|c| matches!(c, '"' | '\''))?;
        let body = &s[quote.len_utf8()..];
        Some(body.strip_suffix(quote).unwrap_or(body).to_string())
    }

    /// Module-level `const X = "lit"` (and templates of known consts), in source order.
    pub(super) fn fold_consts(&mut self, root: Node<'a>) {
        let mut c = root.walk();
        for st in root.named_children(&mut c) {
            let decl = match st.kind() {
                "lexical_declaration" | "variable_declaration" => Some(st),
                "export_statement" => st.child_by_field_id(self.tb.f.declaration),
                _ => None,
            };
            let Some(decl) = decl.filter(|d| matches!(d.kind(), "lexical_declaration" | "variable_declaration")) else {
                continue;
            };
            let mut c2 = decl.walk();
            for d in decl.named_children(&mut c2) {
                let name = d.child_by_field_id(self.tb.f.name).filter(|x| x.kind() == "identifier");
                let value = d.child_by_field_id(self.tb.f.value);
                if let (Some(nm), Some(v)) = (name, value) {
                    let v = if v.kind() == "as_expression" { v.named_child(0).unwrap_or(v) } else { v };
                    let folded = match v.kind() {
                        "string" => self.string_lit(v),
                        "template_string" => self.template(v).filter(|s| !s.contains("${")),
                        _ => None,
                    };
                    if let Some(s) = folded {
                        let k = self.t(nm).into_owned();
                        self.consts.insert(k, s);
                    }
                }
            }
        }
    }

    /// A template literal as written, with known consts folded in.
    pub(super) fn template(&self, n: Node<'a>) -> Option<String> {
        let mut out = String::new();
        let mut c = n.walk();
        for ch in n.named_children(&mut c) {
            match ch.kind() {
                "string_fragment" | "escape_sequence" => out.push_str(&self.t(ch)),
                "template_substitution" => {
                    let inner = ch.named_child(0);
                    let folded = inner
                        .filter(|i| i.kind() == "identifier")
                        .and_then(|i| self.consts.get(self.t(i).as_ref()));
                    match folded {
                        Some(v) => out.push_str(v),
                        None => {
                            out.push_str("${");
                            out.push_str(&inner.map(|i| collapse_ws(&self.t(i))).unwrap_or_default());
                            out.push('}');
                        }
                    }
                }
                _ => {}
            }
        }
        Some(out)
    }
}
