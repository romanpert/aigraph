//! Language extractors. Each one implements `model::Extractor` for one `Lang`.
use crate::model::{Extractor, FileFacts, Lang};

pub mod common;
mod ecma;
mod ecma_http;
mod ecma_modules;
mod ecma_noise;
mod ecma_objects;
mod ecma_refs;
mod python;
mod python_http;
mod python_members;
mod rust;
pub(crate) mod rust_noise;
mod rust_refs;
mod rust_types;
pub(crate) mod rust_use;

pub use ecma::EcmaExtractor;
pub use python::PythonExtractor;
pub use rust::RustExtractor;

static PYTHON: PythonExtractor = PythonExtractor;
static TYPESCRIPT: EcmaExtractor = EcmaExtractor { lang: Lang::TypeScript };
static TSX: EcmaExtractor = EcmaExtractor { lang: Lang::Tsx };
static JAVASCRIPT: EcmaExtractor = EcmaExtractor { lang: Lang::JavaScript };
static RUST: RustExtractor = RustExtractor;

/// The extractor for a language, or `None` if not supported yet.
pub fn for_lang(lang: Lang) -> Option<&'static dyn Extractor> {
    Some(match lang {
        Lang::Python => &PYTHON,
        Lang::TypeScript => &TYPESCRIPT,
        Lang::Tsx => &TSX,
        Lang::JavaScript => &JAVASCRIPT,
        Lang::Rust => &RUST,
    })
}

/// Canonical one-fact-per-line text of `FileFacts` (tests, `examples/scan.rs`, debugging).
/// Symbols are named by qualname, `from` by the enclosing symbol's qualname (`-` = module).
pub fn dump(f: &FileFacts) -> String {
    use std::fmt::Write;
    let q = |i: Option<usize>| i.and_then(|i| f.symbols.get(i)).map(|s| s.qualname.as_str()).unwrap_or("-");
    let o = |s: &Option<String>| s.clone().unwrap_or_else(|| "-".into());
    let mut out = String::new();
    for s in &f.symbols {
        let _ = write!(
            out,
            "sym {:?} {} {}-{} parent={}{}",
            s.kind,
            s.qualname,
            s.start_line,
            s.end_line,
            q(s.parent),
            if s.exported { " exported" } else { "" }
        );
        if !s.bases.is_empty() {
            let _ = write!(out, " bases={:?}", s.bases);
        }
        if !s.decorators.is_empty() {
            let _ = write!(out, " decorators={:?}", s.decorators);
        }
        if let Some(d) = &s.doc {
            let _ = write!(out, " doc={d:?}");
        }
        let _ = writeln!(out, " sig={:?}", s.signature);
    }
    for i in &f.imports {
        let _ = writeln!(
            out,
            "import local={} module={} imported={} level={} line={}{}",
            i.local,
            i.module,
            o(&i.imported),
            i.level,
            i.line,
            if i.reexport { " reexport" } else { "" }
        );
    }
    for r in &f.refs {
        let _ = writeln!(out, "ref {:?} {} recv={} from={} line={}", r.kind, r.name, o(&r.receiver), q(r.from), r.line);
    }
    for r in &f.routes {
        let _ = writeln!(
            out,
            "route {:?} {} {} router={} prefix={} from={} line={}",
            r.side,
            r.method,
            r.path,
            o(&r.router),
            o(&r.prefix_hint),
            q(r.from),
            r.line
        );
    }
    for r in &f.routers {
        let _ = writeln!(out, "router {} into={} prefix={} line={}", r.router, o(&r.included_into), o(&r.prefix), r.line);
    }
    if let Some(e) = &f.exports {
        let _ = writeln!(out, "exports {e:?}");
    }
    if let Some(why) = &f.skipped {
        let _ = writeln!(out, "skipped {why}");
    }
    if f.is_test {
        let _ = writeln!(out, "is_test");
    }
    for (l, m) in &f.errors {
        let _ = writeln!(out, "error {l} {m}");
    }
    out
}
