//! Rust resolution, with the real extractor over small crates: modules, `use`, crates of a
//! workspace, methods, traits, macros, inline tests.
mod engine_support;
use aigraph::cli::{run_cmd, Cmd, Direction};
use aigraph::fresh::Opts;
use aigraph::index::Extractors;
use engine_support::{graph, TestRepo};
use serde_json::Value;

fn repo(files: &[(&str, &str)]) -> TestRepo {
    let r = TestRepo::new();
    for (p, t) in files {
        r.write(p, t);
    }
    if !files.iter().any(|f| f.0 == "Cargo.toml") {
        r.write("Cargo.toml", "[package]\nname = \"my-app\"\n");
    }
    r.commit("start");
    run(&r, Cmd::Index { full: true });
    r
}

fn opts(r: &TestRepo) -> Opts {
    Opts { extractors: Extractors::default(), ..r.opts() }
}

fn run(r: &TestRepo, cmd: Cmd) -> Value {
    run_cmd(&opts(r), &cmd).unwrap()
}

/// Edges between symbols (no imports), as `src -> dst kind confidence`, sorted, once each.
fn edges(r: &TestRepo) -> Vec<String> {
    let mut v: Vec<String> = graph(r)
        .iter()
        .filter_map(|l| {
            let w: Vec<&str> = l.split(' ').collect();
            let [src, kind, dst, conf, _line] = w[..] else { return None };
            (kind != "imports").then(|| format!("{src} -> {dst} {kind} {conf}"))
        })
        .collect();
    v.sort();
    v.dedup();
    v
}

/// The edges out of one symbol (`file:qualname`), without its name.
fn from(r: &TestRepo, src: &str) -> Vec<String> {
    let head = format!("{src} -> ");
    edges(r).iter().filter_map(|e| e.strip_prefix(&head)).map(String::from).collect()
}

fn context(r: &TestRepo, name: &str) -> Value {
    run(r, Cmd::Context { name: name.into(), file: None, content: false })
}

fn impact(r: &TestRepo, name: &str) -> Value {
    run(r, Cmd::Impact { name: name.into(), file: None, direction: Direction::Upstream, depth: 3 })
}

// ---- modules ---------------------------------------------------------------

const TREE: &[(&str, &str)] = &[
    ("src/lib.rs", "pub mod a;\npub mod deep;\npub fn root() {}\nmod inline {\n    pub mod leaf;\n    pub fn here() {}\n}\n"),
    ("src/a.rs", "pub mod b;\npub fn in_a() {}\n"),
    ("src/a/b.rs", "pub fn in_b() {}\nfn go() {\n    crate::root();\n    super::in_a();\n    self::in_b();\n    crate::deep::er::low();\n    super::super::root();\n    crate::inline::here();\n    crate::inline::leaf::blow();\n}\n"),
    ("src/deep/mod.rs", "pub mod er;\n"),
    ("src/deep/er.rs", "pub fn low() {}\n"),
    ("src/inline/leaf.rs", "pub fn blow() {}\nfn up() { super::here(); }\n"),
];

#[test]
fn paths_follow_the_module_tree() {
    let r = repo(TREE);
    assert_eq!(
        from(&r, "src/a/b.rs:go"),
        [
            "src/a.rs:in_a call exact",
            "src/a/b.rs:in_b call exact",
            "src/deep/er.rs:low call exact",
            "src/inline/leaf.rs:blow call exact",
            "src/lib.rs:inline.here call exact",
            "src/lib.rs:root call exact",
        ]
    );
    assert_eq!(from(&r, "src/inline/leaf.rs:up"), ["src/lib.rs:inline.here call exact"]);
}

#[test]
fn a_module_with_a_path_attribute() {
    let r = repo(&[
        ("src/lib.rs", "#[path = \"../odd/place.rs\"]\nmod named;\nfn go() { named::f(); }\nfn root() {}\n"),
        ("odd/place.rs", "pub fn f() { super::root(); crate::root(); }\n"),
        ("src/named.rs", "pub fn f() {}\n"),
    ]);
    assert_eq!(from(&r, "src/lib.rs:go"), ["odd/place.rs:f call exact"]);
    assert_eq!(from(&r, "odd/place.rs:f"), ["src/lib.rs:root call exact"]);
}

#[test]
fn imports_aliases_groups_and_globs() {
    let r = repo(&[
        ("src/lib.rs", "mod m;\nmod user;\nmod other;\n"),
        ("src/m.rs", "pub fn f() {}\npub fn g() {}\npub struct S;\npub mod sub { pub fn h() {} pub struct T; }\n"),
        ("src/other.rs", "pub fn f() {}\npub fn g() {}\npub fn h() {}\npub struct S;\n"),
        ("src/user.rs", "use crate::m::{self, f as ff, sub::{h, *}, S};\nfn one(s: S) { ff(); m::g(); h(); m::sub::h(); }\nfn two(t: T) {}\nfn three() { f(); g(); }\n"),
    ]);
    assert_eq!(
        from(&r, "src/user.rs:one"),
        ["src/m.rs:S reference exact", "src/m.rs:f call alias", "src/m.rs:g call exact", "src/m.rs:sub.h call exact"]
    );
    assert_eq!(from(&r, "src/user.rs:two"), ["src/m.rs:sub.T reference alias"]);
    // `f` was imported under another name and `g` not at all: a bare name must be in scope.
    assert_eq!(from(&r, "src/user.rs:three"), [""; 0]);
}

#[test]
fn re_exports_are_followed() {
    let r = repo(&[
        ("src/lib.rs", "mod a;\nmod b;\nmod user;\npub use a::Thing;\npub use b::*;\npub mod prelude { pub use crate::a::Thing as Renamed; pub use crate::b::late; }\n"),
        ("src/a.rs", "pub struct Thing;\nimpl Thing { pub fn make() -> Thing { Thing } }\n"),
        ("src/b.rs", "pub fn late() {}\npub fn early() {}\n"),
        ("src/user.rs", "use crate::Thing;\nuse crate::prelude::*;\nfn go() { Thing::make(); crate::early(); late(); Renamed::make(); crate::prelude::late(); }\n"),
    ]);
    assert_eq!(
        from(&r, "src/user.rs:go"),
        [
            "src/a.rs:Thing reference alias",
            "src/a.rs:Thing.make call alias",
            "src/b.rs:early call alias",
            "src/b.rs:late call alias",
        ]
    );
}

/// `mod parse; use parse::parse;`: a module and a function share the name.
#[test]
fn a_module_and_a_function_of_one_name() {
    let r = repo(&[
        ("src/lib.rs", "mod parse;\npub use parse::parse;\nmod user;\nfn a() { parse(); parse::other(); }\n"),
        ("src/parse.rs", "pub fn parse() {}\npub fn other() {}\n"),
        ("src/user.rs", "use crate::parse;\nfn b() { parse(); }\nfn c() { crate::parse::other(); }\n"),
    ]);
    assert_eq!(from(&r, "src/lib.rs:a"), ["src/parse.rs:other call exact", "src/parse.rs:parse call exact"]);
    assert_eq!(from(&r, "src/user.rs:b"), ["src/parse.rs:parse call alias"]);
    assert_eq!(from(&r, "src/user.rs:c"), ["src/parse.rs:other call exact"]);
}

#[test]
fn what_is_nearer_hides_what_is_farther() {
    let r = repo(&[
        ("src/lib.rs", "mod m;\nuse m::*;\nfn f() {}\nfn top() { f(); g(); }\nmod tests {\n    use super::*;\n    fn f() {}\n    fn t() { f(); g(); top(); }\n    fn u() { fn g() {} g(); }\n}\n"),
        ("src/m.rs", "pub fn f() {}\npub fn g() {}\n"),
    ]);
    assert_eq!(from(&r, "src/lib.rs:top"), ["src/lib.rs:f call exact", "src/m.rs:g call alias"]);
    assert_eq!(from(&r, "src/lib.rs:tests.t"), ["src/lib.rs:tests.f call exact", "src/lib.rs:top call exact", "src/m.rs:g call alias"]);
    assert_eq!(from(&r, "src/lib.rs:tests.u"), ["src/lib.rs:tests.u.g call exact"]);
}

/// A `use` of a name hides the same name from a glob, here and seen from outside.
#[test]
fn a_named_use_comes_before_a_glob() {
    let r = repo(&[
        ("src/lib.rs", "mod a;\nmod b;\nmod pass;\nmod user;\nmod own;\n"),
        ("src/a.rs", "pub fn f() {}\npub fn g() {}\n"),
        ("src/b.rs", "pub fn f() {}\npub fn g() {}\n"),
        ("src/pass.rs", "pub use crate::a::*;\npub use crate::b::f;\n"),
        ("src/user.rs", "fn go() { crate::pass::f(); crate::pass::g(); }\n"),
        ("src/own.rs", "use crate::a::*;\nuse crate::b::f;\nfn go() { f(); g(); }\n"),
    ]);
    assert_eq!(from(&r, "src/user.rs:go"), ["src/a.rs:g call alias", "src/b.rs:f call alias"]);
    assert_eq!(from(&r, "src/own.rs:go"), ["src/a.rs:g call alias", "src/b.rs:f call exact"]);
}

// ---- crates ----------------------------------------------------------------

const WORKSPACE: &[(&str, &str)] = &[
    ("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\n"),
    ("crates/core-lib/Cargo.toml", "[package]\nname = \"core-lib\"\n"),
    ("crates/core-lib/src/lib.rs", "pub mod api;\npub fn start() {}\n"),
    ("crates/core-lib/src/api.rs", "pub fn call() {}\n"),
    ("crates/core-lib/tests/it.rs", "mod common;\nuse core_lib::api::call;\nfn t() { call(); common::help(); }\n"),
    ("crates/core-lib/tests/common/mod.rs", "pub fn help() { core_lib::start(); }\n"),
    ("crates/app/Cargo.toml", "[package]\nname = \"app\"\n[lib]\nname = \"app_lib\"\npath = \"lib/entry.rs\"\n[[bin]]\nname = \"tool\"\npath = \"cmd/tool.rs\"\n[dependencies]\ncore-lib = { path = \"../core-lib\" }\nshort = { package = \"core-lib\", path = \"../core-lib\" }\n"),
    ("crates/app/lib/entry.rs", "mod inner;\npub fn from_lib() { core_lib::start(); short::api::call(); inner::x(); }\n"),
    ("crates/app/lib/inner.rs", "pub fn x() { crate::from_lib(); }\n"),
    ("crates/app/cmd/tool.rs", "mod args;\nfn main() { args::parse_all(); app_lib::from_lib(); }\n"),
    ("crates/app/cmd/args.rs", "pub fn parse_all() { crate::main(); }\n"),
    ("crates/app/src/main.rs", "fn main() { app_lib::from_lib(); std::api::call(); serde::start(); }\n"),
    ("crates/app/src/bin/extra.rs", "fn main() { crate::main(); app_lib::from_lib(); }\n"),
];

#[test]
fn crates_of_a_workspace() {
    let r = repo(WORKSPACE);
    let calls = |s: &str| from(&r, s).into_iter().filter(|e| e.contains(" call ")).collect::<Vec<_>>();
    assert_eq!(calls("crates/core-lib/tests/it.rs:t"), ["crates/core-lib/src/api.rs:call call exact", "crates/core-lib/tests/common/mod.rs:help call exact"]);
    assert_eq!(calls("crates/core-lib/tests/common/mod.rs:help"), ["crates/core-lib/src/lib.rs:start call exact"]);
    assert_eq!(
        calls("crates/app/lib/entry.rs:from_lib"),
        ["crates/app/lib/inner.rs:x call exact", "crates/core-lib/src/api.rs:call call exact", "crates/core-lib/src/lib.rs:start call exact"]
    );
    assert_eq!(calls("crates/app/lib/inner.rs:x"), ["crates/app/lib/entry.rs:from_lib call exact"]);
    assert_eq!(calls("crates/app/cmd/tool.rs:main"), ["crates/app/cmd/args.rs:parse_all call exact", "crates/app/lib/entry.rs:from_lib call exact"]);
    assert_eq!(calls("crates/app/cmd/args.rs:parse_all"), ["crates/app/cmd/tool.rs:main call exact"]);
    assert_eq!(calls("crates/app/src/main.rs:main"), ["crates/app/lib/entry.rs:from_lib call exact"]);
    assert_eq!(calls("crates/app/src/bin/extra.rs:main"), ["crates/app/lib/entry.rs:from_lib call exact", "crates/app/src/bin/extra.rs:main call exact"]);
}

/// A file declared by the library and by the binary belongs to the library.
#[test]
fn lib_and_main_side_by_side() {
    let r = repo(&[
        ("src/lib.rs", "pub mod shared;\npub fn who() {}\n"),
        ("src/main.rs", "mod shared;\nmod mine;\nfn who() {}\nfn main() { my_app::who(); who(); }\n"),
        ("src/shared.rs", "pub fn s() { crate::who(); }\n"),
        ("src/mine.rs", "pub fn m() { crate::who(); }\n"),
    ]);
    assert_eq!(from(&r, "src/shared.rs:s"), ["src/lib.rs:who call exact"]);
    assert_eq!(from(&r, "src/mine.rs:m"), ["src/main.rs:who call exact"]);
    assert_eq!(from(&r, "src/main.rs:main"), ["src/lib.rs:who call exact", "src/main.rs:who call exact"]);
}

// ---- types, methods, traits ------------------------------------------------

const STORE: &str = "pub struct Store { pub conn: Conn }\nimpl Store {\n    pub fn new() -> Self { Self::check(); Store { conn: Conn } }\n    fn check() {}\n    pub fn save(&self) { self.flush(); self.conn.send_all(); self.far(); }\n    fn flush(&self) {}\n}\npub struct Conn;\nimpl Conn { fn send_all(&self) {} pub fn save(&self) {} }\n";

#[test]
fn methods_are_found_through_their_type() {
    let r = repo(&[
        ("src/lib.rs", "mod store;\nmod more;\nmod user;\n"),
        ("src/store.rs", STORE),
        // The type's methods go on in another file.
        ("src/more.rs", "use crate::store::Store;\nimpl Store { pub fn far(&self) { self.flush(); } }\nimpl super::store::Conn { pub fn near(&self) {} }\n"),
        ("src/user.rs", "use crate::store::{Conn, Store};\nfn go(s: &Store, c: Conn) { s.save(); c.save(); c.near(); s.far(); let n = Store::new(); n.save(); Store::save(&n); s.missing(); }\n"),
    ]);
    assert_eq!(
        from(&r, "src/user.rs:go"),
        [
            "src/more.rs:Conn.near call exact",
            "src/more.rs:Store.far call exact",
            "src/store.rs:Conn reference exact",
            "src/store.rs:Conn.save call exact",
            "src/store.rs:Store reference exact",
            "src/store.rs:Store.new call exact",
            "src/store.rs:Store.save call exact",
        ]
    );
    assert_eq!(
        from(&r, "src/store.rs:Store.save"),
        ["src/more.rs:Store.far call exact", "src/store.rs:Conn.send_all call exact", "src/store.rs:Store.flush call exact"]
    );
    assert_eq!(from(&r, "src/more.rs:Store.far"), ["src/store.rs:Store.flush call exact"]);
    assert_eq!(
        from(&r, "src/store.rs:Store.new"),
        ["src/store.rs:Conn reference exact", "src/store.rs:Store instantiate exact", "src/store.rs:Store.check call exact"]
    );
}

#[test]
fn a_value_of_unknown_type_goes_to_the_only_method_of_that_name() {
    let r = repo(&[
        ("src/lib.rs", "mod a;\nmod b;\nfn go() { x().only_one(); x().shared(); x().len(); x().free(); x().next(); }\nfn x() {}\n"),
        ("src/a.rs", "pub struct A;\nimpl A { pub fn only_one(&self) {} pub fn shared(&self) {} pub fn len(&self) {} }\npub fn free() {}\n"),
        ("src/b.rs", "pub struct B;\nimpl B { pub fn shared(&self) {} }\nimpl Iterator for B { fn next(&mut self) {} }\n"),
    ]);
    // `len` is most likely the standard library's, `shared` has two, `free` is no method.
    assert_eq!(from(&r, "src/lib.rs:go"), ["src/a.rs:A.only_one call name", "src/lib.rs:x call exact"]);
}

/// The only method of a name is not what is meant where it cannot be called from.
#[test]
fn a_method_out_of_reach_is_not_the_one() {
    let r = repo(&[
        ("src/lib.rs", "mod a;\nmod b;\nfn up() { x().hidden(); x().helped(); x().shown(); }\n"),
        ("src/a.rs", "pub struct A;\nmod below;\nimpl A { fn hidden(&self) {} pub(crate) fn shown(&self) {} }\nfn here() { x().hidden(); }\n"),
        ("src/a/below.rs", "fn go() { x().hidden(); }\n"),
        ("src/b.rs", "fn go() { x().hidden(); x().shown(); }\n"),
        ("tests/common/mod.rs", "pub struct H;\nimpl H { pub fn helped(&self) {} }\n"),
        ("tests/one.rs", "mod common;\nfn go() { x().helped(); x().shown(); }\n"),
        ("tests/two.rs", "mod common;\nfn go() { x().helped(); }\n"),
    ]);
    assert_eq!(from(&r, "src/lib.rs:up"), ["src/a.rs:A.shown call name"]);
    assert_eq!(from(&r, "src/b.rs:go"), ["src/a.rs:A.shown call name"]);
    for f in ["src/a.rs:here", "src/a/below.rs:go"] {
        assert_eq!(from(&r, f), ["src/a.rs:A.hidden call name"], "{f}");
    }
    assert_eq!(from(&r, "tests/one.rs:go"), ["src/a.rs:A.shown call name", "tests/common/mod.rs:H.helped call name"]);
    assert_eq!(from(&r, "tests/two.rs:go"), ["tests/common/mod.rs:H.helped call name"]);
}

const TRAITS: &[(&str, &str)] = &[
    ("src/lib.rs", "mod load;\nmod py;\nmod rs;\nmod user;\n"),
    ("src/load.rs", "pub trait Loader: Base {\n    fn load(&self);\n    fn twice(&self) { self.load(); self.base(); }\n}\npub trait Base { fn base(&self) {} }\n"),
    ("src/py.rs", "use crate::load::Loader;\npub struct Py;\nimpl Loader for Py { fn load(&self) { self.twice(); } }\n"),
    ("src/rs.rs", "use crate::load::*;\npub struct Rs;\nimpl Loader for Rs { fn load(&self) {} }\nimpl std::fmt::Display for Rs { fn fmt(&self) {} }\nimpl std::fmt::Debug for Rs { fn fmt(&self) {} }\n"),
    ("src/user.rs", "use crate::{load::Loader, py::Py, rs::Rs};\nfn dynamic(l: &dyn Loader) { l.load(); }\nfn unknown() { pick().load(); pick().twice(); }\nfn known(p: Py) { p.load(); p.twice(); Rs::fmt(); }\nfn pick() {}\n"),
];

#[test]
fn traits_and_what_implements_them() {
    // `load` is a common name: a name that is only ours, to see the rule at work.
    let ours: Vec<(&str, String)> = TRAITS.iter().map(|(p, t)| (*p, t.replace("load()", "bring()").replace("fn load(", "fn bring("))).collect();
    let r = repo(&ours.iter().map(|(p, t)| (*p, t.as_str())).collect::<Vec<_>>());
    let inherits: Vec<String> = edges(&r).into_iter().filter(|e| e.contains(" inherits ")).collect();
    assert_eq!(
        inherits,
        [
            "src/load.rs:Loader -> src/load.rs:Base inherits exact",
            "src/py.rs:Py -> src/load.rs:Loader inherits exact",
            "src/py.rs:Py.bring -> src/load.rs:Loader.bring inherits exact",
            "src/rs.rs:Rs -> src/load.rs:Loader inherits alias",
            "src/rs.rs:Rs.bring -> src/load.rs:Loader.bring inherits alias",
        ]
    );
    assert_eq!(from(&r, "src/user.rs:dynamic"), ["src/load.rs:Loader reference exact", "src/load.rs:Loader.bring call exact"]);
    // Three methods are called `bring`, but only the trait's is what an unknown value has.
    assert_eq!(
        from(&r, "src/user.rs:unknown"),
        ["src/load.rs:Loader.bring call name", "src/load.rs:Loader.twice call name", "src/user.rs:pick call exact"]
    );
    // `Rs::fmt` could be either of two: nothing is claimed.
    assert_eq!(
        from(&r, "src/user.rs:known"),
        ["src/load.rs:Loader.twice call exact", "src/py.rs:Py reference exact", "src/py.rs:Py.bring call exact", "src/rs.rs:Rs reference exact"]
    );
    assert_eq!(from(&r, "src/load.rs:Loader.twice"), ["src/load.rs:Base.base call exact", "src/load.rs:Loader.bring call exact"]);
    assert!(from(&r, "src/py.rs:Py.bring").contains(&"src/load.rs:Loader.twice call exact".to_string()));
}

#[test]
fn a_variant_is_a_use_of_its_enum() {
    let r = repo(&[
        ("src/lib.rs", "mod kind;\nuse kind::Kind::{self, Plain};\nfn a() -> u8 { Kind::Boxed; Kind::parse_it() }\nfn b(k: Kind) { match k { Kind::Plain => 1, _ => 2 } }\nfn c() { Plain; }\nfn d() { kind::Kind::Plain; }\n"),
        ("src/kind.rs", "pub enum Kind { Plain, Boxed }\nimpl Kind { pub fn parse_it() {} }\n"),
    ]);
    assert_eq!(from(&r, "src/lib.rs:a"), ["src/kind.rs:Kind reference exact", "src/kind.rs:Kind.parse_it call exact"]);
    for f in ["b", "d"] {
        assert_eq!(from(&r, &format!("src/lib.rs:{f}")), ["src/kind.rs:Kind reference exact"], "{f}");
    }
    assert_eq!(from(&r, "src/lib.rs:c"), ["src/kind.rs:Kind reference alias"]);
}

// ---- macros, constants, tests ----------------------------------------------

#[test]
fn macros_are_a_namespace_of_their_own() {
    let r = repo(&[
        ("src/lib.rs", "#[macro_use]\nmod mac;\nmod json;\nfn a() { fields!(1); json!(2); fields(); }\nfn b() { crate::fields!(3); }\n"),
        ("src/mac.rs", "#[macro_export]\nmacro_rules! fields { ($x:expr) => { $crate::json::json($x) }; }\nfn own() { fields!(1); }\n"),
        ("src/json.rs", "pub fn json() {}\n"),
    ]);
    assert_eq!(from(&r, "src/lib.rs:a"), ["src/mac.rs:fields call name"]);
    assert_eq!(from(&r, "src/lib.rs:b"), ["src/mac.rs:fields call name"]);
    assert_eq!(from(&r, "src/mac.rs:own"), ["src/mac.rs:fields call exact"]);
    assert_eq!(from(&r, "src/mac.rs:fields"), ["src/json.rs:json call exact"]);
}

#[test]
fn inline_tests_are_tests() {
    let r = repo(&[(
        "src/lib.rs",
        "pub fn target() {}\nfn user() { target(); }\n#[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    fn checks() { helper(); }\n    fn helper() { target(); }\n}\nmod testsuite { fn real() { super::target(); } }\n",
    )]);
    let names = |v: &Value| v.as_array().unwrap().iter().map(|s| s["qualname"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    let v = context(&r, "target");
    assert_eq!(names(&v["tests"]), ["tests.helper"]);
    let v = impact(&r, "target");
    assert_eq!(v["upstream_symbols"], 2, "user and testsuite.real: {v}");
    let mut tests = names(&v["tests"]);
    tests.sort();
    assert_eq!(tests, ["tests.checks", "tests.helper"]);
}

/// In a repo of several languages no name crosses from one to the other.
#[test]
fn languages_do_not_mix() {
    let r = repo(&[
        ("src/lib.rs", "pub struct A;\nimpl A { pub fn compute_rs(&self) {} pub fn both(&self) {} }\nfn go() { x().compute_py(); x().both(); }\nfn x() {}\n"),
        ("app.py", "class P:\n    def compute_py(self): pass\n    def both(self): pass\n\ndef go(v):\n    v.compute_rs()\n    v.both()\n"),
    ]);
    assert_eq!(from(&r, "src/lib.rs:go"), ["src/lib.rs:A.both call name", "src/lib.rs:x call exact"]);
    assert_eq!(from(&r, "app.py:go"), ["app.py:P.both call name"]);
}

// ---- hostile, and what is not code -----------------------------------------

#[test]
fn cycles_end() {
    let r = repo(&[
        ("src/lib.rs", "mod a;\nmod b;\nmod lib;\npub use a::*;\npub use b::X;\nuse Y as Z;\nuse Z as Y;\nfn go() { X; Y; a::nothing(); crate::crate::x(); super::super::super::x(); }\n"),
        ("src/a.rs", "pub use crate::b::*;\npub use crate::a::a as a;\nuse a::a::a::a;\n#[path = \"lib.rs\"]\nmod up;\n"),
        ("src/b.rs", "pub use crate::a::*;\npub use crate::X;\n#[path = \"b.rs\"]\nmod b;\nfn go() { super::super::super::super::super::super::x(); b::b::b::b::go(); }\n"),
    ]);
    assert_eq!(from(&r, "src/b.rs:go"), [""; 0]); // (a module that is itself is an error)
    let many: String = (0..2000).map(|i| format!("pub use crate::m::x{} as x{i};\n", (i + 1) % 2000)).collect();
    let stars = "pub use crate::m::*;\npub use self::*;\npub use super::*;\n".repeat(300);
    let r = repo(&[("src/lib.rs", "mod m;\nuse m::*;\nfn go() { x7(); nope(); }\n"), ("src/m.rs", &format!("{many}{stars}"))]);
    assert_eq!(from(&r, "src/lib.rs:go"), [""; 0]);
}

/// Edits only `path`, asks, and gives the calls of `src/user.rs:go`.
fn after(r: &TestRepo, path: &str, text: &str) -> Vec<String> {
    std::thread::sleep(std::time::Duration::from_millis(20));
    r.write(path, text);
    let refused = run_cmd(&Opts { no_update: true, ..opts(r) }, &Cmd::Status).unwrap();
    assert_eq!(refused["staleness"]["fresh"], false, "an edit to {path} went unseen");
    let e = run_cmd(&Opts { no_update: true, ..opts(r) }, &Cmd::Context { name: "go".into(), file: None, content: false }).unwrap_err();
    assert_eq!(e.code, "stale");
    context(r, "go");
    assert_eq!(run(r, Cmd::Status)["staleness"]["fresh"], true);
    from(r, "src/user.rs:go")
}

/// Cargo.toml is not indexed, but it says what a crate name means.
#[test]
fn an_edit_to_cargo_toml_alone_is_seen() {
    let member = |lib: &str| format!("[package]\nname = \"other\"\n[lib]\nname = \"{lib}\"\n");
    let r = repo(&[
        ("src/lib.rs", "mod user;\n"),
        ("src/user.rs", "pub fn go() { first::hit(); second::hit(); }\n"),
        ("other/Cargo.toml", &member("first")),
        ("other/src/lib.rs", "pub fn hit() {}\n"),
        ("other/src/two.rs", "pub fn hit() {}\n"),
    ]);
    assert_eq!(from(&r, "src/user.rs:go"), ["other/src/lib.rs:hit call exact"]);
    assert_eq!(after(&r, "other/Cargo.toml", "[package]\nname = \"none\"\n"), [""; 0]);
    assert_eq!(after(&r, "other/Cargo.toml", "[package]\nname = \"second\"\n[lib]\npath = \"src/two.rs\"\n"), ["other/src/two.rs:hit call exact"]);
    // Broken, or gone: the conventions are left.
    assert_eq!(after(&r, "other/Cargo.toml", "[package\nname = "), [""; 0]);
    // A new one, where there was none.
    r.write("third/src/lib.rs", "pub fn hit() {}\n");
    context(&r, "go");
    assert_eq!(after(&r, "third/Cargo.toml", "[package]\nname = \"first\"\n"), ["third/src/lib.rs:hit call exact"]);
}

/// The same gate serves the tsconfig.
#[test]
fn an_edit_to_tsconfig_alone_is_seen() {
    let cfg = |to: &str| format!("{{\"compilerOptions\": {{\"paths\": {{\"@/*\": [\"./{to}/*\"]}}}}}}");
    let r = repo(&[
        ("web/tsconfig.json", &cfg("a")),
        ("web/a/x.ts", "export function hit() {}\n"),
        ("web/b/x.ts", "export function hit() {}\n"),
        ("web/user.ts", "import { hit } from \"@/x\";\nexport function go() { hit(); }\n"),
    ]);
    assert_eq!(from(&r, "web/user.ts:go"), ["web/a/x.ts:hit call exact"]);
    std::thread::sleep(std::time::Duration::from_millis(20));
    r.write("web/tsconfig.json", &cfg("b"));
    context(&r, "go");
    assert_eq!(from(&r, "web/user.ts:go"), ["web/b/x.ts:hit call exact"]);
}

#[test]
fn a_file_with_code_and_inline_tests_counts_on_both_sides_of_the_risk() {
    let mut files = vec![("src/lib.rs".to_string(), (0..11).map(|i| format!("mod m{i};\n")).collect::<String>() + "pub fn core() {}\n")];
    for i in 0..11 {
        let code = "use crate::core;\npub fn go() { core(); }\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() { crate::core(); }\n}\n";
        files.push((format!("src/m{i}.rs"), code.into()));
    }
    let r = repo(&files.iter().map(|(p, t)| (p.as_str(), t.as_str())).collect::<Vec<_>>());
    let v = run(&r, Cmd::Impact { name: "core".into(), file: None, direction: Direction::Upstream, depth: 1 });
    assert_eq!((v["upstream_symbols"].as_u64(), v["test_files"].as_u64(), v["files"].as_u64()), (Some(11), Some(11), Some(11)), "{v}");
    // 11 callers + 11 files with tests = HIGH, and production code in more than 10 files.
    assert_eq!(v["risk"], "CRITICAL");
}
