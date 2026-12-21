//! Rust extractor: the facts each fixture must give, written by hand from its source, then
//! planted faults (constant, swap, boundary) that must each change the output.

#[path = "fixtures/support.rs"]
mod support;
use support::{assert_golden, assert_moved, facts, out, plant, read};

const P: &str = "src/x.rs";

/// Every line of `want` is in the output, and no line of the output holds a word of `never`.
fn has(got: &str, want: &[&str], never: &[&str]) {
    for w in want {
        assert!(got.lines().any(|l| l == *w || l.strip_prefix(w).is_some_and(|r| r.starts_with(' '))), "missing {w:?} in\n{got}");
    }
    for n in never {
        assert!(!got.contains(n), "{n:?} must not be in\n{got}");
    }
}

/// Only the refs made in `from`, short: `kind receiver name`.
fn refs(src: &str, from: &str) -> Vec<String> {
    let f = facts(P, src.as_bytes());
    let mut v: Vec<String> = f
        .refs
        .iter()
        .filter(|r| r.from.map_or("-", |i| f.symbols[i].qualname.as_str()) == from)
        .map(|r| format!("{:?} {}{}", r.kind, r.receiver.as_deref().map(|r| format!("{r} ")).unwrap_or_default(), r.name))
        .collect();
    v.dedup();
    v
}

/// All the facts, reviewed line by line against the fixture.
#[test]
fn goldens() {
    for f in ["symbols", "imports", "refs"] {
        assert_golden(&out(P, &read(&format!("rust/{f}.rs"))), &format!("golden/{f}.rs.txt"));
    }
}

// ---- symbols ---------------------------------------------------------------

#[test]
fn symbols_good() {
    let src = read("rust/symbols.rs");
    let got = out(P, &src);
    has(
        &got,
        &[
            "sym Class Store 7-11 parent=- exported bases=[\"fmt.Display\", \"fmt.Debug\"] doc=\"A store of rows.\" sig=\"pub struct Store<T> {\"",
            "sym Class Unit 13-13 parent=- exported bases=[\"Marker\"]",
            "sym Class Pair 14-14 parent=- sig=\"struct Pair(Kind, u32);\"",
            "sym Class Bits 16-19 parent=-",
            "sym Enum Kind 22-25 parent=- exported doc=\"Block doc.\"",
            "sym TypeAlias Rows 27-27 parent=- exported",
            "sym Variable LIMIT 28-28 parent=- exported",
            "sym Variable COUNT 29-29 parent=- sig=\"static mut COUNT: u32 = 0;\"",
            "sym Interface Loader 31-39 parent=- exported bases=[\"Send\"]",
            "sym Variable Loader.NAME 32-32 parent=Loader exported",
            "sym Method Loader.load 34-34 parent=Loader exported",
            "sym Method Loader.twice 36-38 parent=Loader exported doc=\"Has a body.\"",
            "sym Variable Store.EMPTY 42-42 parent=- exported bases=[\"impl=Store\"]",
            "sym Method Store.new 45-49 parent=- exported bases=[\"impl=Store\"] doc=\"Makes one.\"",
            "sym Function Store.new.inner 46-46 parent=Store.new sig=\"fn inner() {}\"",
            "sym Method Store.len 51-53 parent=- bases=[\"impl=Store\"]",
            "sym Method Store.only_u8 57-57 parent=- bases=[\"impl=Store\"]",
            "sym Method Store.fmt 61-63 parent=- exported bases=[\"impl=Store\", \"fmt.Display.fmt\"]",
            "sym Method Store.fmt#2 67-69 parent=- exported bases=[\"impl=Store\", \"fmt.Debug.fmt\"]",
            "sym Variable Far.NAME 73-73 parent=- exported bases=[\"impl=super.other.Far\", \"Loader.NAME\"]",
            "sym Method Far.load 75-77 parent=- exported bases=[\"impl=super.other.Far\", \"Loader.load\"]",
            "sym Macro shout 82-87 parent=- exported sig=\"macro_rules! shout {\"",
            "sym Function from_c 90-90 parent=-",
            "sym Module nested 93-101 parent=- exported",
            "sym Class nested.Deep 94-94 parent=nested exported",
            "sym Method nested.Deep.go 96-96 parent=nested exported bases=[\"impl=Deep\"]",
            "sym Module nested.more 98-100 parent=nested exported",
            "sym Function nested.more.leaf 99-99 parent=nested.more exported",
            "sym Function type 103-103 parent=- exported",
            "sym Module tests 105-113 parent=-",
            "sym Function tests.works 109-112 parent=tests",
        ],
        &["error", "is_test"],
    );
    assert_eq!(got.lines().filter(|l| l.starts_with("sym ")).count(), 31, "{got}");
}

#[test]
fn symbols_faults() {
    let src = read("rust/symbols.rs");
    let good = out(P, &src);
    // Constant: one more line above moves everything below it.
    assert_moved(
        &good,
        &out(P, &plant(&src, "struct Pair(Kind, u32);\n", "struct Pair(Kind, u32);\n\n")),
        "sym Function nested.more.leaf 99-99 parent=nested.more exported sig=\"pub fn leaf() {}\"",
        "sym Function nested.more.leaf 100-100 parent=nested.more exported sig=\"pub fn leaf() {}\"",
    );
    // Swap: the trait and the type of an impl.
    assert_moved(
        &good,
        &out(P, &plant(&src, "impl Loader for super::other::Far", "impl super::other::Far for Loader")),
        "sym Method Far.load 75-77 parent=- exported bases=[\"impl=super.other.Far\", \"Loader.load\"] sig=\"fn load(&self, _: &str) -> Kind {\"",
        "sym Method Loader.load#2 75-77 parent=- exported bases=[\"impl=Loader\", \"super.other.Far.load\"] sig=\"fn load(&self, _: &str) -> Kind {\"",
    );
    // Boundary: a trait method with no body is still a method; outside a trait, a function.
    assert_moved(
        &good,
        &out(P, &plant(&src, "        pub fn leaf() {}\n", "        pub fn leaf();\n")),
        "sym Function nested.more.leaf 99-99 parent=nested.more exported sig=\"pub fn leaf() {}\"",
        "sym Function nested.more.leaf 99-99 parent=nested.more exported sig=\"pub fn leaf();\"",
    );
}

#[test]
fn an_impl_for_something_that_is_not_a_name() {
    let got = out(P, "impl T for &str {\n fn a(&self) {}\n}\nimpl T for (A, B) {\n fn a(&self) {}\n}\nimpl T for [u8] {\n fn a(&self) {}\n}\nimpl<F> T for Box<F> {\n fn a(&self) {}\n}\n");
    has(&got, &["sym Method str.a 2-2", "sym Method (A, B).a 5-5", "sym Method [u8].a 8-8", "sym Method Box.a 11-11"], &["error"]);
}

// ---- imports ---------------------------------------------------------------

/// `level` is a number made from the symbol around the `use`: by its name it can be read.
fn scopes_by_name(got: &str) -> String {
    let level = |l: &'_ str| Some(l.split_once(" level=")?.1.split(' ').next()?.to_string()).filter(|l| l != "0");
    let mut seen: Vec<String> = got.lines().filter_map(level).collect();
    seen.dedup();
    assert_eq!(seen.len(), 3, "one number per scope: {seen:?}");
    seen.iter().zip(["inline", "again", "body"]).fold(got.to_string(), |s, (n, to)| s.replace(&format!("level={n} "), &format!("level={to} ")))
}

#[test]
fn imports_good() {
    let got = scopes_by_name(&out(P, &read("rust/imports.rs")));
    let imports: Vec<&str> = got.lines().filter_map(|l| l.strip_prefix("import ")).collect();
    assert_eq!(
        imports,
        [
            "local=HashMap module=std::collections imported=HashMap level=0 line=1",
            "local=model module=crate imported=model level=0 line=2",
            "local=Lang module=crate::model imported=Lang level=0 line=2",
            "local=Kind module=crate::model imported=SymbolKind level=0 line=2",
            "local=Far module=crate::model::deep imported=Far level=0 line=2",
            "local=N module=crate::model::deep imported=Near level=0 line=2",
            "local=thing module=self::local imported=thing level=0 line=3",
            "local=up module=super imported=up level=0 line=4",
            "local=top module=super::super imported=top level=0 line=4",
            "local=Repo module=crate::git imported=Repo level=0 line=5 reexport",
            "local=field_ids module=field_ids imported=- level=0 line=6 reexport",
            "local=* module=crate::prelude imported=* level=0 line=7",
            "local=b module=crate::a imported=b level=0 line=8",
            "local=c module=crate imported=c level=0 line=8",
            "local=serde module=serde imported=- level=0 line=9",
            "local=json module=serde_json imported=- level=0 line=10",
            "local= module=crate::traits imported=Ext level=0 line=11",
            "local=Item module=::rooted imported=Item level=0 line=12",
            "local=fn module=type imported=fn level=0 line=13",
            "local=alloc module=::alloc imported=- level=0 line=14",
            "local=base module=::core imported=- level=0 line=15",
            "local=plain module=self::plain imported=- level=0 line=17",
            "local=shown module=self::shown imported=- level=0 line=18 reexport",
            "local=odd module=self::../odd/place.rs imported=- level=0 line=20",
            // Inside `mod inline`, paths are as written; `mod x;` starts at the file's module.
            "local=up_one module=super imported=up_one level=inline line=23",
            "local=up_two module=super::super imported=up_two level=inline line=24",
            "local=X module=self::own imported=X level=inline line=25",
            "local=* module=super imported=* level=inline line=26",
            "local=* module=crate::other imported=* level=inline line=27",
            "local=below module=self::inline::below imported=- level=0 line=28",
            "local=sibling module=super imported=sibling level=again line=30",
            "local=lowest module=self::inline::again::lowest imported=- level=0 line=31",
            "local=Late module=crate::late imported=Late level=body line=36",
        ]
    );
}

#[test]
fn imports_faults() {
    let src = read("rust/imports.rs");
    let good = scopes_by_name(&out(P, &src));
    let bad = |from: &str, to: &str| scopes_by_name(&out(P, &plant(&src, from, to)));
    let at = |s: &str| format!("import local=up_two module=super::super imported=up_two level={s}");
    // Constant: one line more, and only the line moves: not the scope.
    assert_moved(&good, &bad("mod inline {\n", "mod inline {\n\n"), &at("inline line=24"), &at("inline line=25"));
    // Swap: name and alias.
    assert_moved(
        &good,
        &bad("SymbolKind as Kind", "Kind as SymbolKind"),
        "import local=Kind module=crate::model imported=SymbolKind level=0 line=2",
        "import local=SymbolKind module=crate::model imported=Kind level=0 line=2",
    );
    // Boundary: the first line inside the next module down.
    let bad = plant(&src, "    use super::super::up_two;\n", "");
    let bad = scopes_by_name(&out(P, &plant(&bad, "    mod again {\n", "    mod again {\n        use super::super::up_two;\n")));
    assert_moved(&good, &bad, &at("inline line=24"), &at("again line=29"));
}

// ---- refs ------------------------------------------------------------------

#[test]
fn receivers_say_what_is_known() {
    let src = read("rust/refs.rs");
    assert_eq!(
        refs(&src, "Runner.go"),
        [
            "Reference Store",
            "Reference Result",
            "Reference Kind",
            "Reference Fail",
            "Call self step",
            "Call self make",
            "Call Store. save",  // self.store: a field declared in this file
            // `Box` gives way to what it holds; the methods of an `Option` are its own.
            "Call Store. save",
            "Call Store. save",  // other: &Store
            "Call helper",
            "Call open",
            "Reference MAX",
            "Call crate.a. run",
            "Reference Store",
            "Call Store. new",
            "Reference Store",
            "Call Store. open",
            "Call Store.?. save", // let made = Store::open()?, most likely a Store
            "Reference Store",
            "Call unknown",
            "Call Store. save",  // let written: Store
            "Reference helper_two",
            "Reference Row",
            "Reference nobody", // no local of that name
            "Call ? save",
            "Call thing",
            "Call ? save",
            "Reference Kind",
        ]
        .into_iter()
        .fold(Vec::new(), |mut v: Vec<&str>, x| {
            if v.last() != Some(&x) {
                v.push(x);
            }
            v
        })
    );
}

#[test]
fn patterns_bind_names_and_use_types() {
    let src = read("rust/refs.rs");
    assert_eq!(
        refs(&src, "kinds"),
        ["Reference Kind", "Call kinds", "Reference Kind", "Reference MAX", "Reference Fields", "Reference MAX", "Call check"]
    );
    // A name is local from its `let` to the end of its block, no further.
    assert_eq!(refs(&src, "shadows"), ["Call open"]);
}

#[test]
fn generics_paths_and_values() {
    let src = read("rust/refs.rs");
    assert_eq!(
        refs(&src, "generic"),
        [
            "Reference Loader",
            "Reference Bound",
            "Call Loader. load",
            "Call Bound. other",
            "Call Loader. build",
            "Reference Store",
            "Reference Loader",
            "Call Store. load",
            "Instantiate Wrapper",
            "Instantiate paths. Wrapper",
            "Reference Row",
            "Instantiate Row",
            "Reference MAX",
            "Call Row. touch",
            "Instantiate paths. Row",
            "Reference id",
            "Call walk",
            "Call ? visit",
            "Call find",
            "Call ? visit",
            "Reference CALLBACK",
            "Call ? visit",
        ]
    );
    assert_eq!(refs(&src, "TABLE"), ["Reference first", "Reference paths. second"]);
}

#[test]
fn calls_inside_macros() {
    let src = read("rust/refs.rs");
    assert_eq!(
        refs(&src, "macros"),
        [
            "Reference Store",
            "Call helper",
            "Call Store. save",
            "Reference Store",
            "Call Store. new",
            "Call helper",
            "Call crate.a. run",
            "Call thing",
            "Call ? save",
            "Call ! shout",
            "Call open",
            "Call made",
            "Call crate.!. shout",
            "Reference Kind",
        ]
    );
}

#[test]
fn refs_faults() {
    let src = read("rust/refs.rs");
    let good = out(P, &src);
    // Constant: another field type.
    assert_moved(
        &good,
        &out(P, &plant(&src, "    store: Store,\n", "    store: Other,\n")),
        "ref Call save recv=Store. from=Runner.go line=20",
        "ref Call save recv=Other. from=Runner.go line=20",
    );
    // Swap: the shadowing `let` after the call instead of before it.
    let bad = plant(&src, "        helper(n);\n        let helper = 1;\n        n.min(helper);\n", "        let helper = 1;\n        n.min(helper);\n        helper(n);\n");
    assert!(good.contains("ref Call helper recv=- from=Runner.go line=25"));
    assert!(!out(P, &bad).contains("ref Call helper recv=- from=Runner.go"), "a local is not a function");
    // Boundary: the last statement of a block still sees its `let`, the next one does not.
    let bad = plant(&src, "        open;\n    }\n    open(2);\n", "        open;\n        open(2);\n    }\n");
    assert!(good.contains("ref Call open recv=- from=shadows line=60"));
    assert!(!out(P, &bad).contains("from=shadows"), "{}", out(P, &bad));
}

#[test]
fn a_path_with_type_arguments_inside_a_macro() {
    let src = "fn f() { assert!(Store::<u8, Vec<Row>>::new(1).fill(), <Xa as Ya>::make(2), run::<u8>(3)); }\n";
    let want = ["Call Store. new", "Reference Row", "Call Store.?. fill", "Reference Xa", "Reference Ya", "Call run"];
    let got = refs(src, "f");
    for w in want {
        assert!(got.iter().any(|g| g == w), "missing {w:?} in {got:?}");
    }
    assert!(!got.iter().any(|g| g == "Call new" || g == "Call make"), "the end of a path is no bare name: {got:?}");
}

/// `impl Type { … }` beside its type is no use of it; in another file it is.
#[test]
fn the_head_of_an_impl() {
    assert_eq!(refs("struct A;\nimpl A {}\nimpl T<Row> for A {}\n", "-"), ["Reference Row"]);
    assert_eq!(refs("use super::*;\nimpl A {}\nimpl T for b::A {}\n", "-"), ["Reference A", "Reference T", "Reference b. A"]);
}

/// What the standard library gives to everything is no use of ours, unless the file says so.
#[test]
fn prelude_names_are_skipped_unless_the_file_defines_them() {
    let body = "fn f(x: Option<Vec<String>>) -> Box<u8> { Some(x.clone()); Ok(drop(x)); Vec::new(); x.len() }\n";
    assert_eq!(refs(body, "f"), [""; 0]);
    assert_eq!(refs(&format!("use crate::mine::Vec;\n{body}"), "f"), ["Reference Vec", "Call Vec. new"]);
    assert_eq!(refs(&format!("struct Box;\n{body}"), "f"), ["Reference Box"]);
}

#[test]
fn test_files_by_name_and_place() {
    for (p, want) in [
        ("tests/api.rs", true),
        ("crates/a/tests/common/mod.rs", true),
        ("benches/speed.rs", true),
        ("src/store/tests.rs", true),
        ("src/store_test.rs", true),
        ("src/store/test_util.rs", true),
        ("src/contests.rs", false),
        ("src/benches.rs", false),
        ("src/testing.rs", false),
        ("examples/scan.rs", false),
        ("src/latest.rs", false),
    ] {
        assert_eq!(facts(p, b"").is_test, want, "{p}");
    }
    assert!(facts("src/helpers.rs", b"#![cfg(test)]\nfn f() {}\n").is_test);
    assert!(!facts("src/helpers.rs", b"#![cfg(unix)]\nfn f() {}\n").is_test);
}
