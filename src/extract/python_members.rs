//! Python `Enum.Member` reads: `Color.RED`, `mod.Color.RED.value`, `Color["RED"]` and the
//! `case Color.RED:` pattern are a `Member` ref to what is before the last dot.

use tree_sitter::Node;

use super::common::{is_enum_like, line, member_owner};
use super::python::{Walker, BUILTINS, K};
use crate::model::RefKind;

impl<'a> Walker<'a> {
    pub(super) fn member_read(&mut self, n: Node<'a>, from: Option<usize>) {
        let f = &self.tb.f;
        let chain = match self.k(n) {
            K::Attribute => {
                let Some(obj) = self.fld(n, f.object) else { return };
                if !matches!(self.k(obj), K::Identifier | K::Attribute) {
                    return;
                }
                // `Color.make()` is a call ref already.
                if n.parent().is_some_and(|p| self.k(p) == K::Call && self.fld(p, f.function).is_some_and(|c| c.id() == n.id())) {
                    return;
                }
                self.chain(obj, 0)
            }
            K::Subscript => {
                let (Some(obj), Some(idx)) = (self.fld(n, f.value), n.named_child(1)) else { return };
                if self.k(idx) != K::Str || !matches!(self.k(obj), K::Identifier | K::Attribute) {
                    return;
                }
                self.chain(obj, 0)
            }
            _ => {
                // `case a.Color.RED:` has no `attribute` node.
                let mut c = n.walk();
                let parts: Vec<String> = n.named_children(&mut c).filter(|x| self.k(*x) == K::Identifier).map(|x| self.t(x).into_owned()).collect();
                if parts.len() < 2 {
                    return;
                }
                parts[..parts.len() - 1].join(".")
            }
        };
        let Some((name, recv)) = member_owner(&chain).filter(|(name, _)| is_enum_like(name)) else { return };
        let root = chain.split('.').next().unwrap_or("");
        if matches!(root, "self" | "cls") || BUILTINS.contains(&root) || self.is_local(root) {
            return;
        }
        if self.member_seen.insert((from, name.to_string(), recv.map(String::from))) {
            self.push_ref(from, RefKind::Member, name.to_string(), recv.map(String::from), line(n));
        }
    }
}
