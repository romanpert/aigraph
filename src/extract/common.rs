//! Helpers shared by every extractor: thread-local parsers, text and line helpers,
//! parse-error collection, test-file detection and qualname de-duplication.
//!
//! Nothing here does I/O. Parsers are per thread (a tree-sitter `Parser` is not `Sync`).

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;

use tree_sitter::{Language, Node, Parser, Tree};

use crate::model::Lang;

/// Files above this size are not parsed (generated bundles, dumps); reported as an error.
pub const MAX_FILE_BYTES: usize = 4 * 1024 * 1024;
/// A minified bundle: one line over this and the average line over `MINIFIED_AVG`.
pub const MINIFIED_LINE: usize = 20_000;
pub const MINIFIED_AVG: usize = 300;
/// Recursion cap for the AST walks (left-deep `a + b + c …` chains in generated code).
/// Sized so that a debug build fits a 1 MB stack (`tests/extract_robust.rs`).
pub const MAX_DEPTH: u32 = 256;
/// Parse errors kept per file.
pub const MAX_ERRORS: usize = 20;
/// Display strings (signature, decorator, doc) are cut at this many chars.
pub const MAX_DISPLAY: usize = 200;

pub fn language(lang: Lang) -> Language {
    match lang {
        Lang::Python => tree_sitter_python::LANGUAGE.into(),
        Lang::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        Lang::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
        Lang::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
        Lang::Rust => tree_sitter_rust::LANGUAGE.into(),
    }
}

fn slot(lang: Lang) -> usize {
    match lang {
        Lang::Python => 0,
        Lang::TypeScript => 1,
        Lang::Tsx => 2,
        Lang::JavaScript => 3,
        Lang::Rust => 4,
    }
}

thread_local! {
    static PARSERS: RefCell<[Option<Parser>; 5]> = const { RefCell::new([None, None, None, None, None]) };
}

/// Why a file is not worth parsing (size, minified bundle): the `skipped` code.
/// A data URI in one long line of an otherwise normal file is parsed.
pub fn skip_reason(src: &[u8]) -> Option<&'static str> {
    if src.len() > MAX_FILE_BYTES {
        return Some("too_large");
    }
    if src.len() < MINIFIED_LINE {
        return None;
    }
    let (mut lines, mut longest) = (0usize, 0usize);
    for l in src.split(|&b| b == b'\n') {
        lines += 1;
        longest = longest.max(l.len());
    }
    let avg = src.len() / lines.max(1);
    (longest > MINIFIED_LINE && avg > MINIFIED_AVG).then_some("minified")
}

/// Parse `src` with this thread's parser for `lang`. `None` only if tree-sitter refuses.
pub fn parse(lang: Lang, src: &[u8]) -> Option<Tree> {
    PARSERS.with(|cell| {
        let mut parsers = cell.borrow_mut();
        let p = &mut parsers[slot(lang)];
        if p.is_none() {
            let mut parser = Parser::new();
            parser.set_language(&language(lang)).ok()?;
            *p = Some(parser);
        }
        let parser = p.as_mut()?;
        let tree = parser.parse(src, None);
        if tree.is_none() {
            parser.reset();
        }
        tree
    })
}

/// Node text, lossy on invalid UTF-8 (borrowed when the bytes are valid).
pub fn text<'a>(n: Node, src: &'a [u8]) -> Cow<'a, str> {
    String::from_utf8_lossy(&src[n.byte_range()])
}

/// 1-based start line.
pub fn line(n: Node) -> u32 {
    n.start_position().row as u32 + 1
}

/// 1-based inclusive end line (a node ending at column 0 ends on the previous line).
pub fn end_line(n: Node) -> u32 {
    let s = n.start_position();
    let e = n.end_position();
    if e.column == 0 && e.row > s.row {
        e.row as u32
    } else {
        e.row as u32 + 1
    }
}

/// Cut a string at `max` chars, on a char boundary.
pub fn cap(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => s[..i].to_string(),
        None => s.to_string(),
    }
}

/// First line of the node's text, trimmed and capped.
pub fn first_line(n: Node, src: &[u8]) -> String {
    let start = n.start_byte();
    // One char more than `cap` keeps, so a char cut in half here is never shown.
    let end = n.end_byte().min(start + 4 * (MAX_DISPLAY + 1));
    let bytes = &src[start..end];
    let cut = bytes.iter().position(|&b| b == b'\n').unwrap_or(bytes.len());
    cap(String::from_utf8_lossy(&bytes[..cut]).trim(), MAX_DISPLAY)
}

/// Collapse every whitespace run to one space and cap (decorators spanning lines).
pub fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len().min(MAX_DISPLAY));
    let mut space = false;
    for c in s.trim().chars() {
        if c.is_whitespace() {
            space = true;
            continue;
        }
        if space {
            out.push(' ');
            space = false;
        }
        out.push(c);
        if out.len() >= MAX_DISPLAY * 2 {
            break;
        }
    }
    cap(&out, MAX_DISPLAY)
}

/// ERROR and MISSING nodes, at most `MAX_ERRORS`, one per line, never descending
/// into an ERROR (its insides repeat the same fault).
pub fn collect_errors(root: Node, out: &mut Vec<(u32, String)>) {
    if !root.has_error() {
        return;
    }
    let mut cursor = root.walk();
    loop {
        let n = cursor.node();
        let msg = if n.is_error() {
            Some("syntax error".to_string())
        } else if n.is_missing() {
            Some(format!("missing {}", n.kind()))
        } else {
            None
        };
        if let Some(m) = msg {
            let l = line(n);
            if out.last().map(|(pl, _)| *pl) != Some(l) {
                out.push((l, m));
                if out.len() >= MAX_ERRORS {
                    return;
                }
            }
        }
        if !n.is_error() && n.has_error() && cursor.goto_first_child() {
            continue;
        }
        loop {
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return;
            }
        }
    }
}

/// Path of a WebSocket URL: scheme and host dropped, a leading base placeholder too (`open` is
/// `${` for templates, `{` for f-strings), the query cut. `None` when no literal path is left,
/// or when the host is written out and is not this machine: someone else serves that path.
pub fn ws_path(url: &str, open: &str) -> Option<String> {
    let u = url.trim();
    let rest = match u.find("://").filter(|&i| !u[..i].contains('/')) {
        Some(i) => {
            let (host, _) = u[i + 3..].split_once('/')?;
            if !host.contains('{') && !is_this_machine(host) {
                return None;
            }
            &u[i + 3 + host.len()..]
        }
        None => match u.strip_prefix(open) {
            Some(r) => &r[r.find('}')? + 1..],
            None => u,
        },
    };
    let rest = &rest[..rest.find(['?', '#']).unwrap_or(rest.len())];
    (rest.starts_with('/') && has_text(rest)).then(|| rest.to_string())
}

fn is_this_machine(host: &str) -> bool {
    let port = host.rfind(':').filter(|&i| host[i + 1..].bytes().all(|b| b.is_ascii_digit()));
    matches!(&host[..port.unwrap_or(host.len())], "localhost" | "127.0.0.1" | "[::1]" | "0.0.0.0")
}

/// Some alphanumeric text outside `{…}`.
fn has_text(p: &str) -> bool {
    let mut depth = 0u32;
    for b in p.bytes() {
        match b {
            b'{' => depth += 1,
            b'}' => depth = depth.saturating_sub(1),
            _ if depth == 0 && b.is_ascii_alphanumeric() => return true,
            _ => {}
        }
    }
    false
}

/// Test file by name or location (pytest, vitest/jest, playwright, cargo).
pub fn is_test_path(path: &str) -> bool {
    let p = path.replace('\\', "/");
    let mut parts = p.split('/').collect::<Vec<_>>();
    let file = parts.pop().unwrap_or("");
    if parts
        .iter()
        .any(|d| matches!(*d, "tests" | "test" | "__tests__" | "e2e" | "__mocks__" | "__fixtures__"))
    {
        return true;
    }
    let lower = file.to_ascii_lowercase();
    if lower.ends_with(".py") || lower.ends_with(".pyi") {
        let stem = lower.trim_end_matches(".pyi").trim_end_matches(".py");
        return stem.starts_with("test_") || stem.ends_with("_test") || stem == "conftest";
    }
    if let Some(stem) = lower.strip_suffix(".rs") {
        let named = matches!(stem, "test" | "tests") || stem.starts_with("test_");
        return named || stem.ends_with("_test") || stem.ends_with("_tests") || parts.contains(&"benches");
    }
    // foo.test.ts, foo.spec.tsx, foo.test.mjs, foo.e2e.ts
    let mut segs = lower.split('.');
    segs.next();
    segs.any(|s| matches!(s, "test" | "spec" | "e2e"))
}

/// Make qualnames unique within a file: the second `Foo.x` (a property setter,
/// a redefinition under `if TYPE_CHECKING`) becomes `Foo.x#2`.
#[derive(Default)]
pub struct Qualnames {
    seen: HashMap<String, u32>,
}

impl Qualnames {
    pub fn unique(&mut self, q: String) -> String {
        let n = self.seen.entry(q.clone()).or_insert(0);
        *n += 1;
        if *n == 1 {
            q
        } else {
            format!("{q}#{n}")
        }
    }
}

/// `prefix.name`, or `name` at the top.
pub fn join_qual(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_string()
    } else {
        format!("{prefix}.{name}")
    }
}

/// UPPER_CASE constant name (leading underscores allowed, at least one letter).
pub fn is_const_name(name: &str) -> bool {
    let core = name.trim_start_matches('_');
    !core.is_empty()
        && core.bytes().any(|b| b.is_ascii_uppercase())
        && core
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

pub fn is_capitalized(name: &str) -> bool {
    name.as_bytes().first().is_some_and(|b| b.is_ascii_uppercase())
}

/// A name that reads as a class or an enum: `Color`, `C`; not `RED`, `color`.
pub fn is_enum_like(name: &str) -> bool {
    let b = name.as_bytes();
    b.first().is_some_and(|c| c.is_ascii_uppercase()) && (b.len() == 1 || b.iter().any(|c| c.is_ascii_lowercase()))
}

/// The owner in a read of `owner.member`, given what is left of the dot: `mod.Color` gives
/// (`Color`, `mod`). `None` unless every part is a plain name and the last reads as a class.
pub fn member_owner(chain: &str) -> Option<(&str, Option<&str>)> {
    let plain = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$') || b >= 0x80);
    if !chain.split('.').all(plain) {
        return None;
    }
    let (recv, name) = match chain.rsplit_once('.') {
        Some((r, n)) => (Some(r), n),
        None => (None, chain),
    };
    is_enum_like(name).then_some((name, recv))
}

/// `kind_id → K` for every node kind of the grammar whose name is in `pairs`
/// (aliases share a name with several ids, so all ids are scanned). Dispatching on
/// this table instead of `Node::kind()` strings is the hot path of every walker.
pub fn kind_table<K: Copy + Default>(lang: Lang, pairs: &[(&str, K)]) -> Vec<K> {
    let l = language(lang);
    let n = l.node_kind_count();
    let mut out = vec![K::default(); n + 1];
    for (id, slot) in out.iter_mut().enumerate().take(n) {
        let id = id as u16;
        if !l.node_kind_is_named(id) {
            continue;
        }
        if let Some(name) = l.node_kind_for_id(id) {
            if let Some((_, k)) = pairs.iter().find(|(p, _)| *p == name) {
                *slot = *k;
            }
        }
    }
    out
}

/// Field id by name, 0 (= "no field", `child_by_field_id` returns `None`) if absent.
pub fn field_id(lang: &Language, name: &str) -> u16 {
    lang.field_id_for_name(name).map(|f| f.get()).unwrap_or(0)
}

/// A struct of field ids, resolved once per grammar.
macro_rules! field_ids {
    ($vis:vis struct $name:ident { $($f:ident = $s:literal),* $(,)? }) => {
        $vis struct $name { $(pub $f: u16),* }
        impl $name {
            pub fn new(lang: &tree_sitter::Language) -> Self {
                Self { $($f: $crate::extract::common::field_id(lang, $s)),* }
            }
        }
    };
}
pub(crate) use field_ids;
