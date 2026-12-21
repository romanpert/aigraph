//! TS/JS: methods of object literals, anonymous classes, and `Enum.Member` reads.
//!
//! An object literal is a namespace when something names it: a module-level variable
//! (`api`), `export default` (`default`), or a call it is passed to (`defineX()`; a call that
//! is itself the variable's value uses the variable, as in `const useStore = create(…)`).
//! `export default {…}` is `(default)`: a name no code can write, so no guess by name lands on it.
//! Its functions become methods `api.list`; nested objects that hold functions become
//! variables (`api.nested`), so `api.nested.del()` resolves one step at a time. Plain data
//! makes no symbol. Qualnames are as long as the code nests, bounded by the two limits below.

use tree_sitter::Node;

use super::common::{cap, line, member_owner};
use super::ecma::{Scope, ScopeKind, Walker, K};
use super::ecma_noise::*;
use crate::model::{RefKind, SymbolKind};

/// Levels of nested objects that are symbols (`a.b.c.d`); deeper ones are data.
const MAX_LEVELS: u32 = 4;
/// Entries looked at when deciding whether an object holds functions.
const MAX_SCAN: u32 = 100_000;
/// Keys are cut here, so a qualname stays short whatever the input.
const MAX_KEY: usize = 80;

enum Owner {
    /// The variable being declared: `sc.sym`.
    Var,
    /// `export default {…}`.
    Default,
    /// An argument of a call named `name()`.
    Call(String),
}

fn is_wrap(kind: &str) -> bool {
    matches!(kind, "as_expression" | "satisfies_expression" | "parenthesized_expression" | "non_null_expression")
}

fn is_function(kind: &str) -> bool {
    matches!(kind, "arrow_function" | "function_expression" | "function" | "generator_function")
}

/// Is `n` code of the module itself, not inside a function (a test callback, a handler)?
fn top_level(n: Node<'_>) -> bool {
    let mut node = n;
    while let Some(p) = node.parent() {
        match p.kind() {
            "program" => return true,
            "lexical_declaration" | "variable_declaration" | "variable_declarator" | "export_statement" | "expression_statement"
            | "call_expression" | "new_expression" | "arguments" => node = p,
            k if is_wrap(k) => node = p,
            _ => return false,
        }
    }
    false
}

fn unwrap(mut n: Node<'_>) -> Node<'_> {
    while is_wrap(n.kind()) {
        match n.named_child(0) {
            Some(c) => n = c,
            None => break,
        }
    }
    n
}

impl<'a> Walker<'a> {
    // ---- object literals ---------------------------------------------------

    pub(super) fn object_lit(&mut self, n: Node<'a>, sc: &Scope, depth: u32) {
        if let Some((owner, outer)) = self.object_owner(n) {
            if self.holds_functions(n, 0, &mut 0) {
                if let Some(idx) = self.owner_symbol(owner, outer, n, sc) {
                    self.members(n, idx, 0, depth);
                    return;
                }
            }
        }
        self.children(n, sc, depth);
    }

    /// What names the object at `n`, and the node whose lines the owner symbol takes.
    fn object_owner(&self, n: Node<'a>) -> Option<(Owner, Node<'a>)> {
        let f = &self.tb.f;
        let mut node = n;
        loop {
            let p = node.parent()?;
            match p.kind() {
                k if is_wrap(k) => node = p,
                "variable_declarator" => {
                    let value = p.child_by_field_id(f.value)?.id() == node.id();
                    return (value && top_level(p)).then_some((Owner::Var, n));
                }
                "export_statement" => return Some((Owner::Default, p)),
                "arrow_function" if p.child_by_field_id(f.body).is_some_and(|b| b.id() == node.id()) => node = p,
                "arguments" => return self.call_owner(p.parent()?, n),
                _ => return None,
            }
        }
    }

    /// The object (or class) `n` is an argument of `call`.
    fn call_owner(&self, call: Node<'a>, n: Node<'a>) -> Option<(Owner, Node<'a>)> {
        let mut c = call;
        let up = loop {
            let p = c.parent()?;
            if !is_wrap(p.kind()) {
                break p;
            }
            c = p;
        };
        if !top_level(call) {
            return None;
        }
        match up.kind() {
            "variable_declarator" => Some((Owner::Var, n)),
            "export_statement" => Some((Owner::Default, up)),
            _ => {
                let callee = call.child_by_field_id(self.tb.f.function).or_else(|| call.child_by_field_id(self.tb.f.constructor))?;
                let (name, recv) = self.name_recv(callee)?;
                (self.keep_call(&name, recv.as_deref()) && !NOISE_CALLS.contains(&name.as_str()))
                    .then(|| (Owner::Call(format!("{}()", cap(&name, MAX_KEY))), call))
            }
        }
    }

    /// The symbol the members hang from, made here unless it is the declared variable.
    fn owner_symbol(&mut self, owner: Owner, outer: Node<'a>, n: Node<'a>, sc: &Scope) -> Option<usize> {
        let (name, exported) = match owner {
            Owner::Var => {
                let i = sc.sym.filter(|&i| sc.kind == ScopeKind::Module && self.facts.symbols[i].kind == SymbolKind::Variable)?;
                return Some(i);
            }
            Owner::Default => ("(default)".to_string(), true),
            Owner::Call(name) if !self.facts.is_test => (name, false),
            _ => return None,
        };
        let at = self.scope_at(sc);
        Some(self.push_symbol(SymbolKind::Variable, &name, outer, n, exported, &at, Vec::new(), Vec::new()))
    }

    /// The scope as its symbol sees it: a variable's initializer has the prefix of the
    /// variable's parent, but what is made there is made under the variable.
    fn scope_at(&self, sc: &Scope) -> Scope {
        match sc.sym {
            Some(i) => self.inner_scope(i, sc.kind),
            None => Scope { sym: None, prefix: String::new(), kind: sc.kind },
        }
    }

    /// Does the object have a function at a nameable key, here or in the objects it nests?
    fn holds_functions(&self, obj: Node<'a>, level: u32, seen: &mut u32) -> bool {
        let f = &self.tb.f;
        let mut c = obj.walk();
        for ch in obj.named_children(&mut c) {
            *seen += 1;
            if *seen > MAX_SCAN {
                return false;
            }
            match ch.kind() {
                "method_definition" => {
                    if ch.child_by_field_id(f.name).and_then(|k| self.key_name(k)).is_some() {
                        return true;
                    }
                }
                "pair" => {
                    let named = ch.child_by_field_id(f.key).and_then(|k| self.key_name(k)).is_some();
                    let Some(v) = ch.child_by_field_id(f.value).map(unwrap).filter(|_| named) else { continue };
                    if is_function(v.kind()) || (v.kind() == "object" && level + 1 < MAX_LEVELS && self.holds_functions(v, level + 1, seen)) {
                        return true;
                    }
                }
                _ => {}
            }
        }
        false
    }

    /// A property key as a name: `list`, `'a-b'`, `1`, `["lit"]`; `None` for `[dyn]`.
    fn key_name(&self, k: Node<'a>) -> Option<String> {
        let name = match k.kind() {
            "property_identifier" | "identifier" | "number" => self.t(k).into_owned(),
            "string" => self.string_lit(k)?,
            "computed_property_name" => self.string_lit(k.named_child(0)?)?,
            _ => return None,
        };
        (!name.is_empty()).then(|| cap(&name, MAX_KEY))
    }

    fn members(&mut self, obj: Node<'a>, owner: usize, level: u32, depth: u32) {
        let f = &self.tb.f;
        // Data inside the object is read as part of the owner, as for any variable.
        let data = Scope { sym: Some(owner), prefix: self.facts.symbols[owner].qualname.clone(), kind: ScopeKind::Module };
        let (b, e) = self.kids(obj);
        for i in b..e {
            let ch = self.at(i);
            match ch.kind() {
                "method_definition" => match ch.child_by_field_id(f.name).and_then(|k| self.key_name(k)) {
                    Some(name) => self.object_fn(ch, ch, &name, owner, depth),
                    None => self.visit(ch, &data, depth + 1),
                },
                "pair" => self.pair(ch, owner, level, &data, depth),
                _ => self.visit(ch, &data, depth + 1),
            }
        }
        self.release(b);
    }

    fn pair(&mut self, p: Node<'a>, owner: usize, level: u32, data: &Scope, depth: u32) {
        let f = &self.tb.f;
        let (key, value) = (p.child_by_field_id(f.key), p.child_by_field_id(f.value));
        let name = key.and_then(|k| self.key_name(k));
        if let (Some(name), Some(v)) = (&name, value.map(unwrap)) {
            if is_function(v.kind()) {
                return self.object_fn(p, v, name, owner, depth);
            }
            if v.kind() == "object" && level + 1 < MAX_LEVELS && self.holds_functions(v, level + 1, &mut 0) {
                let sc = self.inner_scope(owner, ScopeKind::Class);
                let exported = self.facts.symbols[owner].exported;
                let idx = self.push_symbol(SymbolKind::Variable, name, p, v, exported, &sc, Vec::new(), Vec::new());
                return self.members(v, idx, level + 1, depth);
            }
        }
        if name.is_none() {
            if let Some(k) = key {
                self.visit(k, data, depth + 1);
            }
        }
        if let Some(v) = value {
            if self.is_value_name(v) {
                self.value_ref(v, Some(owner));
            }
            self.visit(v, data, depth + 1);
        }
    }

    /// A method of the object: `list() {}` (`outer == func`) or `get: async () => {}`.
    fn object_fn(&mut self, outer: Node<'a>, func: Node<'a>, name: &str, owner: usize, depth: u32) {
        let sc = self.inner_scope(owner, ScopeKind::Class);
        let exported = self.facts.symbols[owner].exported;
        let idx = self.push_symbol(SymbolKind::Method, name, outer, func, exported, &sc, Vec::new(), Vec::new());
        let inner = self.inner_scope(idx, ScopeKind::Function);
        self.locals.push(Vec::new());
        self.fn_inner(func, &inner, depth);
        self.locals.pop();
    }

    // ---- anonymous classes -------------------------------------------------

    /// `foo(class {…})` is `foo()`; `return class extends B {…}` is `(anonymous)`.
    pub(super) fn class_expr(&mut self, n: Node<'a>, sc: &Scope, depth: u32) {
        let mut node = n;
        let name = loop {
            let Some(p) = node.parent() else { break None };
            match p.kind() {
                k if is_wrap(k) => node = p,
                "return_statement" => break Some("(anonymous)".to_string()),
                "arguments" => {
                    break match p.parent().and_then(|c| self.call_owner(c, n)) {
                        Some((Owner::Call(name), _)) => Some(name),
                        _ => None,
                    };
                }
                _ => break None,
            }
        };
        match name {
            Some(name) => {
                let at = self.scope_at(sc);
                self.class_decl(n, n, Some(name), false, &at, depth);
            }
            None => self.children(n, sc, depth),
        }
    }

    // ---- Enum.Member -------------------------------------------------------

    /// `Color.Red`, `ns.Color.Red`, `Color["Red"]`: a `Member` ref to what is before the dot.
    pub(super) fn member_read(&mut self, n: Node<'a>, sc: &Scope) {
        let f = &self.tb.f;
        let Some(obj) = n.named_child(0) else { return };
        if n.kind() == "subscript_expression" && n.named_child(1).is_none_or(|i| i.kind() != "string") {
            return;
        }
        let call_fn = n.parent().is_some_and(|p| p.kind() == "call_expression" && p.child_by_field_id(f.function).is_some_and(|c| c.id() == n.id()));
        let last = match self.k(obj) {
            K::Ident => self.t(obj),
            K::Member => match obj.child_by_field_id(f.property) {
                Some(p) => self.t(p),
                None => return,
            },
            _ => return,
        };
        if call_fn || !super::common::is_enum_like(&last) {
            return;
        }
        let chain = self.chain(obj, 0);
        let Some((name, recv)) = member_owner(&chain) else { return };
        let root = chain.split('.').next().unwrap_or("");
        if root == "this" || NOISE_RECEIVERS.contains(&root) || NOISE_VALUES.contains(&root) || self.is_local(root) {
            return;
        }
        if self.member_seen.insert((sc.sym, name.to_string(), recv.map(String::from))) {
            self.push_ref(sc.sym, RefKind::Member, name.to_string(), recv.map(String::from), line(n));
        }
    }
}
