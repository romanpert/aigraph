//! Shared types: the contract between the extractors (`extract/`) and the engine
//! (`store`, `index`, `resolve`, `query`). An extractor turns ONE file into `FileFacts`
//! with no knowledge of any other file; `resolve` links facts across files.
//!
//! Paths are always repo-relative with forward slashes (`apps/core/src/x.py`), never
//! absolute: an index built on Windows must answer on Linux and in another org's checkout.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    Python,
    TypeScript,
    Tsx,
    JavaScript,
    Rust,
}

impl Lang {
    /// Language by file extension; `None` = not indexed (reported, never silently dropped).
    pub fn from_path(path: &str) -> Option<Lang> {
        let ext = path.rsplit('.').next()?.to_ascii_lowercase();
        match ext.as_str() {
            "py" | "pyi" => Some(Lang::Python),
            "ts" | "mts" | "cts" => Some(Lang::TypeScript),
            "tsx" => Some(Lang::Tsx),
            "js" | "mjs" | "cjs" | "jsx" => Some(Lang::JavaScript),
            "rs" => Some(Lang::Rust),
            _ => None,
        }
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            Lang::Python => "python",
            Lang::TypeScript => "typescript",
            Lang::Tsx => "tsx",
            Lang::JavaScript => "javascript",
            Lang::Rust => "rust",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SymbolKind {
    Module,
    Class,
    Interface,
    TypeAlias,
    Enum,
    Function,
    Method,
    Variable,
    /// A React component (function or class returning JSX).
    Component,
    /// Rust `macro_rules!`: a namespace of its own (`json!` is not `json`).
    Macro,
}

/// A definition. `qualname` is unique within its file: `Class.method`, `outer.inner`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SymbolFact {
    pub kind: SymbolKind,
    pub name: String,
    pub qualname: String,
    pub start_line: u32,
    pub end_line: u32,
    /// Index into `FileFacts::symbols` of the enclosing symbol, if any.
    pub parent: Option<usize>,
    /// First line of the signature, trimmed (for display and FTS).
    pub signature: String,
    /// First line of the docstring / JSDoc, if any.
    pub doc: Option<String>,
    /// Exported / public (TS `export`, Python name not starting with `_`).
    pub exported: bool,
    /// Bases / `extends` / `implements`, as written (resolved later).
    pub bases: Vec<String>,
    /// Decorators as written, without `@` (e.g. `router.get("/x")`).
    pub decorators: Vec<String>,
}

/// One import binding as the file sees it. Aliases are first-class: `import a.b as c`
/// gives `local = "c"`, `module = "a.b"`, `imported = None`;
/// `from a.b import x as y` gives `local = "y"`, `module = "a.b"`, `imported = Some("x")`;
/// TS `import { x as y } from "@/lib/z"` gives `local = "y"`, `module = "@/lib/z"`,
/// `imported = Some("x")`; `import * as ns from "./m"` gives `imported = Some("*")`;
/// default import gives `imported = Some("default")`.
///
/// `local` is what the file can write to use the import: `import a.b` gives `"a.b"` (used
/// as `a.b.f()`); a star import gives `"*"`; an import only for its side effects
/// (`import "./setup"`) binds nothing and gives `""`, which no name ever matches.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportFact {
    pub local: String,
    pub module: String,
    pub imported: Option<String>,
    /// Python relative level (`from ..x import y` = 2); 0 for absolute and for TS. In Rust, the
    /// module or function it is written in (`extract::rust_use::scope_key`).
    pub level: u32,
    pub line: u32,
    /// Re-export (`export { x } from "./y"`, `from .y import x` inside `__init__.py`
    /// listed in `__all__` or not): lets barrels and packages resolve through.
    pub reexport: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefKind {
    Call,
    /// Constructor call / `new X()`.
    Instantiate,
    /// JSX element `<Foo />`.
    Render,
    /// A name used as a value (passed as callback, assigned), not called.
    Reference,
    /// `Color.RED` read: `name` is the owner (`Color`), `receiver` the path to it. It links only
    /// where the owner is an enum, because the extractor cannot tell what an imported name is.
    Member,
}

/// A use of a name inside a symbol. `name` is the last identifier, `receiver` the
/// dotted prefix as written: `self.repo.save(x)` -> receiver `self.repo`, name `save`;
/// `svc.load_pieces()` -> receiver `svc`, name `load_pieces`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefFact {
    /// Index into `FileFacts::symbols` of the enclosing symbol; `None` = module level.
    pub from: Option<usize>,
    pub kind: RefKind,
    pub name: String,
    pub receiver: Option<String>,
    pub line: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteSide {
    /// The handler side: FastAPI `@router.get("/x")`, Next.js `app/api/**/route.ts` exports.
    Serve,
    /// The client side: `api.get("/x")`, `fetch("/api/v1/x")`, ky/axios calls.
    Call,
}

/// An HTTP route fact. `path` is as written (may contain `{id}`, `${id}`, `:id`);
/// `resolve` normalises and joins router prefixes. `prefix_hint` carries a prefix
/// known locally (`APIRouter(prefix="/smm")` bound to the decorator's router).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteFact {
    pub side: RouteSide,
    /// Upper-case method, or `ANY` when unknown (`fetch` without options).
    pub method: String,
    pub path: String,
    /// The local name of the router object for `Serve` (`router` in `@router.get`).
    pub router: Option<String>,
    pub prefix_hint: Option<String>,
    /// Enclosing symbol (handler for `Serve`, caller for `Call`).
    pub from: Option<usize>,
    pub line: u32,
}

/// Router wiring: `app.include_router(x.router, prefix="/api/v1")`,
/// `router = APIRouter(prefix="/smm")`, `api_router.include_router(smm.router)`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouterFact {
    /// Local name of the router being defined or included.
    pub router: String,
    /// `Some(parent)` for an include, `None` for a definition.
    pub included_into: Option<String>,
    pub prefix: Option<String>,
    pub line: u32,
}

/// Everything one extractor run produces for one file.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FileFacts {
    pub symbols: Vec<SymbolFact>,
    pub imports: Vec<ImportFact>,
    pub refs: Vec<RefFact>,
    pub routes: Vec<RouteFact>,
    pub routers: Vec<RouterFact>,
    /// Python `__all__`: what `from m import *` gives. `Some(vec![])` is an explicit empty
    /// list; `None` is no list, or one that is computed (then the public names apply).
    /// TS/JS: the outer names of `export { … }` clauses; `None` if there is no clause.
    pub exports: Option<Vec<String>>,
    /// Why the file was not extracted at all (`minified`, `too_large`): a stable code, listed
    /// under `unmapped`. Nothing else is filled in then.
    pub skipped: Option<String>,
    /// File is a test (pytest/vitest/playwright naming or location).
    pub is_test: bool,
    /// Parse errors as (line, message): surfaced in `status`, never swallowed.
    pub errors: Vec<(u32, String)>,
}

/// Contract every language implements. Must be pure (no I/O, no globals) and
/// `Send + Sync`: the engine calls it from many threads at once.
pub trait Extractor: Send + Sync {
    fn lang(&self) -> Lang;
    /// `path` is repo-relative (used for test detection and module naming only).
    fn extract(&self, path: &str, source: &[u8]) -> FileFacts;
}
