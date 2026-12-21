//! HTTP facts for TS/JS: the web call side (`api.get("…")`, `ky`/`axios`, `fetch`) and
//! the Next.js App Router serve side (`app/**/route.ts` exporting `GET`, `POST`…).

use tree_sitter::Node;

use super::ecma::Walker;
use crate::model::{RouteFact, RouteSide};

/// Next.js route handler exports.
pub const HTTP_VERBS: &[&str] = &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];

const CLIENT_METHODS: &[&str] = &["get", "post", "put", "patch", "delete", "head"];

/// Callables that take `(url, init?)`.
const URL_CALLS: &[&str] = &["fetch", "ky", "axios", "api", "$fetch", "ofetch"];

/// A receiver that is an HTTP client instance: `api`, `ky`, `axios`, `this.http`, `coreApi`.
fn is_http_client(recv: &str) -> bool {
    let last = recv.rsplit('.').next().unwrap_or(recv);
    matches!(last, "api" | "ky" | "axios" | "http" | "apiClient" | "httpClient" | "$api")
        || last.ends_with("Api")
        || last.ends_with("Http")
}

/// `app/api/foo/[id]/route.ts` → `/api/foo/{id}`; route groups `(x)` and slots `@x`
/// dropped; `[...x]` → `{...x}`, `[[...x]]` → `{...x?}`; private folders `_x` are not routes.
pub fn next_route_path(path: &str) -> Option<String> {
    let parts: Vec<&str> = path.split('/').collect();
    let file = *parts.last()?;
    let stem_ok = matches!(file, "route.ts" | "route.tsx" | "route.js" | "route.jsx" | "route.mjs");
    if !stem_ok {
        return None;
    }
    let app = parts.iter().position(|p| *p == "app")?;
    let mut out = String::new();
    for seg in &parts[app + 1..parts.len() - 1] {
        if seg.starts_with('(') && seg.ends_with(')') || seg.starts_with('@') {
            continue;
        }
        if seg.starts_with('_') {
            return None;
        }
        out.push('/');
        let inner = seg.trim_start_matches('[').trim_end_matches(']');
        if seg.starts_with('[') {
            out.push('{');
            out.push_str(inner);
            if seg.starts_with("[[") {
                out.push('?');
            }
            out.push('}');
        } else {
            out.push_str(seg);
        }
    }
    if out.is_empty() {
        out.push('/');
    }
    Some(out)
}

impl<'a> Walker<'a> {
    /// Emit a call-side route for an HTTP client call. `true` = it was one (no plain ref).
    pub(super) fn http_call(
        &mut self,
        n: Node<'a>,
        name: &str,
        recv: Option<&str>,
        args: Option<Node<'a>>,
        from: Option<usize>,
    ) -> bool {
        let Some(args) = args.filter(|a| a.kind() == "arguments") else { return false };
        let method = match recv {
            Some(r) if CLIENT_METHODS.contains(&name) && is_http_client(r) => name.to_ascii_uppercase(),
            None if URL_CALLS.contains(&name) => self.init_method(args),
            _ => return false,
        };
        let Some(first) = args.named_child(0) else { return name == "fetch" };
        let path = match self.path_arg(first, 0) {
            Some(p) => p,
            None => return name == "fetch",
        };
        let path = strip_base(&path);
        let lower = path.to_ascii_lowercase();
        let ok = has_literal(&path)
            && !lower.starts_with("http:")
            && !lower.starts_with("https:")
            && !lower.starts_with("//")
            && (recv.is_some() || path.starts_with('/') || path.starts_with("api/"));
        if ok {
            self.facts.routes.push(RouteFact {
                side: RouteSide::Call,
                method,
                path,
                router: None,
                prefix_hint: None,
                from,
                line: super::common::line(n),
            });
            return true;
        }
        name == "fetch"
    }

    /// `method: "POST"` in the init object (second argument); `ANY` when absent or dynamic.
    fn init_method(&self, args: Node<'a>) -> String {
        let Some(init) = args.named_child(1).filter(|o| o.kind() == "object") else {
            return "ANY".into();
        };
        let mut c = init.walk();
        for p in init.named_children(&mut c) {
            if p.kind() != "pair" {
                continue;
            }
            let key = p.child_by_field_id(self.tb.f.key).map(|k| {
                let s = self.t(k).into_owned();
                s.trim_matches(|c| c == '"' || c == '\'').to_string()
            });
            if key.as_deref() == Some("method") {
                return p
                    .child_by_field_id(self.tb.f.value)
                    .and_then(|v| self.string_lit(v))
                    .map(|m| m.to_ascii_uppercase())
                    .unwrap_or_else(|| "ANY".into());
            }
        }
        "ANY".into()
    }

    /// A path argument: string, template, known const, or `A + "/x"`.
    fn path_arg(&self, n: Node<'a>, depth: u32) -> Option<String> {
        if depth > 8 {
            return None;
        }
        match n.kind() {
            "string" => self.string_lit(n),
            "template_string" => self.template(n),
            "identifier" => self.consts.get(self.t(n).as_ref()).cloned(),
            "binary_expression" => {
                let l = n.child_by_field_id(self.tb.f.left)?;
                let r = n.child_by_field_id(self.tb.f.right)?;
                let part = |x: Node<'a>| {
                    self.path_arg(x, depth + 1)
                        .unwrap_or_else(|| format!("${{{}}}", super::common::collapse_ws(&self.t(x))))
                };
                Some(format!("{}{}", part(l), part(r)))
            }
            "as_expression" | "parenthesized_expression" => self.path_arg(n.named_child(0)?, depth + 1),
            _ => None,
        }
    }
}

/// `${apiBase()}/api/v1/x` → `/api/v1/x`: an unresolved leading base URL is dropped.
fn strip_base(p: &str) -> String {
    if let Some(rest) = p.strip_prefix("${") {
        if let Some(close) = rest.find('}') {
            let after = &rest[close + 1..];
            if after.starts_with('/') {
                return after.to_string();
            }
        }
    }
    p.to_string()
}

/// Some alphanumeric text outside `${…}`: a template made only of params is no path.
fn has_literal(p: &str) -> bool {
    let mut depth = 0u32;
    let b = p.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if depth == 0 && b[i] == b'$' && b.get(i + 1) == Some(&b'{') {
            depth = 1;
            i += 2;
            continue;
        }
        if depth > 0 {
            match b[i] {
                b'{' => depth += 1,
                b'}' => depth -= 1,
                _ => {}
            }
        } else if b[i].is_ascii_alphanumeric() {
            return true;
        }
        i += 1;
    }
    false
}
