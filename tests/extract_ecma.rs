//! TS/TSX/JS extractor: good fixtures with exact facts plus planted faults.

#[path = "fixtures/support.rs"]
mod support;
use support::{assert_golden, assert_moved, out, plant, read};

const TS: &str = "apps/web/src/x.ts";
const TSX: &str = "apps/web/src/x.tsx";
const ROUTE: &str = "apps/web/src/app/api/(group)/foo/[id]/route.ts";

// ---- symbols ---------------------------------------------------------------

#[test]
fn symbols_good() {
    assert_golden(&out(TSX, &read("web/symbols.tsx")), "golden/symbols.tsx.txt");
}

#[test]
fn symbols_fault_constant_line_shift() {
    let src = read("web/symbols.tsx");
    assert_moved(
        &out(TSX, &src),
        &out(TSX, &plant(&src, "enum Level {\n", "\nenum Level {\n")),
        "sym Enum Level 9-12 parent=- sig=\"enum Level {\"",
        "sym Enum Level 10-13 parent=- sig=\"enum Level {\"",
    );
}

#[test]
fn symbols_fault_branch_without_jsx_is_no_component() {
    let src = read("web/symbols.tsx");
    let sig = "18-20 parent=- exported doc=\"A card for one piece.\" sig=\"export function PieceCard({ id }: Props) {\"";
    assert_moved(
        &out(TSX, &src),
        &out(TSX, &plant(&src, "return <div>{id}</div>;", "return id;")),
        &format!("sym Component PieceCard {sig}"),
        &format!("sym Function PieceCard {sig}"),
    );
}

#[test]
fn symbols_fault_boundary_three_deep() {
    let src = read("web/symbols.tsx");
    let bad = plant(&src, "const inner = () => Level.Low;", "const mid = () => { const inner = () => 1; return inner; };");
    assert_moved(
        &out(TSX, &src),
        &out(TSX, &bad),
        "sym Function useLevel.inner 39-39 parent=useLevel sig=\"const inner = () => Level.Low;\"",
        "sym Function useLevel.mid.inner 39-39 parent=useLevel.mid sig=\"const inner = () => 1;\"",
    );
}

// ---- imports ---------------------------------------------------------------

#[test]
fn imports_good() {
    assert_golden(&out(TS, &read("web/imports.ts")), "golden/imports.ts.txt");
}

#[test]
fn imports_fault_constant_module() {
    let src = read("web/imports.ts");
    assert_moved(
        &out(TS, &src),
        &out(TS, &plant(&src, "@/lib/geo", "@/lib/geometry")),
        "import local=geo module=@/lib/geo imported=* level=0 line=2",
        "import local=geo module=@/lib/geometry imported=* level=0 line=2",
    );
}

#[test]
fn imports_fault_swapped_alias() {
    let src = read("web/imports.ts");
    assert_moved(
        &out(TS, &src),
        &out(TS, &plant(&src, "api as client", "client as api")),
        "import local=client module=@/lib/api imported=api level=0 line=5 reexport",
        "import local=api module=@/lib/api imported=client level=0 line=5 reexport",
    );
}

#[test]
fn imports_fault_boundary_star_without_name() {
    let src = read("web/imports.ts");
    assert_moved(
        &out(TS, &src),
        &out(TS, &plant(&src, "export * as ns from", "export * from")),
        "import local=ns module=./ns imported=* level=0 line=7 reexport",
        "import local=* module=./ns imported=* level=0 line=7 reexport",
    );
}

// ---- refs ------------------------------------------------------------------

#[test]
fn refs_good() {
    assert_golden(&out(TSX, &read("web/refs.tsx")), "golden/refs.tsx.txt");
}

#[test]
fn refs_fault_constant_receiver() {
    let src = read("web/refs.tsx");
    assert_moved(
        &out(TSX, &src),
        &out(TSX, &plant(&src, "repo.save(x)", "store.save(x)")),
        "ref Call save recv=repo from=Panel line=9",
        "ref Call save recv=store from=Panel line=9",
    );
}

#[test]
fn refs_fault_swapped_jsx_namespace() {
    let src = read("web/refs.tsx");
    assert_moved(
        &out(TSX, &src),
        &out(TSX, &plant(&src, "<Icons.Row", "<Row.Icons")),
        "ref Render Row recv=Icons from=Panel line=15",
        "ref Render Icons recv=Row from=Panel line=15",
    );
}

#[test]
fn refs_fault_boundary_callback_becomes_a_prop() {
    // `handleHover` stops being a reference once it is a destructured param.
    let src = read("web/refs.tsx");
    let good = out(TSX, &src);
    let bad = out(TSX, &plant(&src, "{ rows, onPick }", "{ rows, onPick, handleHover }"));
    assert!(good.contains("ref Reference handleHover"));
    assert!(!bad.contains("ref Reference handleHover"));
}

// ---- routes: call side -----------------------------------------------------

#[test]
fn calls_good() {
    assert_golden(&out(TS, &read("web/calls.ts")), "golden/calls.ts.txt");
}

#[test]
fn calls_fault_constant_base() {
    let src = read("web/calls.ts");
    assert_moved(
        &out(TS, &src),
        &out(TS, &plant(&src, "\"api/v1/academy/compliance\"", "\"api/v2/academy\"")),
        "route Call GET api/v1/academy/compliance/courses/${courseId}/fundae router=- prefix=- from=report line=11",
        "route Call GET api/v2/academy/courses/${courseId}/fundae router=- prefix=- from=report line=11",
    );
}

#[test]
fn calls_fault_swapped_method_and_path() {
    let src = read("web/calls.ts");
    let good = out(TS, &src);
    let bad = out(
        TS,
        &plant(
            &src,
            "fetch(\"/api/academy/auth/exchange\", { method: \"POST\"",
            "fetch(\"POST\", { method: \"/api/academy/auth/exchange\"",
        ),
    );
    assert!(good.contains("route Call POST /api/academy/auth/exchange "));
    assert!(!bad.contains("/api/academy/auth/exchange"), "\"POST\" is no path");
}

#[test]
fn calls_fault_boundary_template_with_only_a_param() {
    let src = read("web/calls.ts");
    let good = out(TS, &src);
    let bad = out(TS, &plant(&src, "`/api/v1/items/${id}`", "`${id}`"));
    assert_eq!(good.matches("route Call").count(), 7);
    assert_eq!(bad.matches("route Call").count(), 6, "nothing literal to link");
}

// ---- routes: Next.js serve side --------------------------------------------

#[test]
fn next_route_good() {
    assert_golden(&out(ROUTE, &read("web/route.ts")), "golden/route.ts.txt");
}

#[test]
fn next_route_fault_constant_path() {
    let src = read("web/route.ts");
    assert_moved(
        &out(ROUTE, &src),
        &out("apps/web/src/app/api/(group)/foo/[slug]/route.ts", &src),
        "route Serve GET /api/foo/{id} router=- prefix=- from=GET line=7",
        "route Serve GET /api/foo/{slug} router=- prefix=- from=GET line=7",
    );
}

#[test]
fn next_route_fault_swapped_alias() {
    let src = read("web/route.ts");
    let good = out(ROUTE, &src);
    let bad = out(ROUTE, &plant(&src, "handle as POST", "POST as handle"));
    assert!(good.contains("route Serve POST /api/foo/{id} router=- prefix=- from=handle line=11"));
    assert!(!bad.contains("route Serve POST"));
}

#[test]
fn next_route_boundaries() {
    let src = read("web/route.ts");
    let serve = |p: &str| out(p, &src).matches("route Serve").count();
    assert!(out("app/(g)/route.ts", &src).contains("route Serve GET / "), "only a group = root");
    assert!(out("app/[...all]/route.ts", &src).contains("route Serve GET /{...all} "));
    assert!(out("app/[[...all]]/route.ts", &src).contains("route Serve GET /{...all?} "));
    assert_eq!(serve("app/_private/route.ts"), 0);
    assert_eq!(serve("app/api/foo/router.ts"), 0);
    assert_eq!(serve("apps/web/src/api/route.ts"), 0, "`apps` is not `app`");
}

// ---- JavaScript shares the walker --------------------------------------------

#[test]
fn javascript_jsx_class_and_commonjs() {
    let src = "const { a: b } = require('./m');\nclass X extends React.Component { render() { return <Y on={b}/>; } }\nmodule.exports = X;\n";
    let got = out("x.jsx", src);
    let want = [
        "sym Component X 2-2 parent=- bases=[\"React.Component\"] sig=\"class X extends React.Component { render() { return <Y on={b}/>; } }\"",
        "sym Method X.render 2-2 parent=X sig=\"render() { return <Y on={b}/>; }\"",
        "import local=b module=./m imported=a level=0 line=1",
        "ref Render Y recv=- from=X.render line=2",
        "ref Reference b recv=- from=X.render line=2",
        "ref Reference X recv=- from=- line=3",
    ];
    assert_eq!(got.lines().collect::<Vec<_>>(), want);
}

#[test]
fn awaited_import_binds_names_and_their_calls() {
    // The shape of a Next.js route test: without the binding, `POST()` links to nothing.
    let src = "it(\"x\", async () => {\n  const { POST, default: mw } = await import(\"@/app/api/x/route\");\n  await POST(req);\n  mw();\n});\n";
    let got = out("apps/web/src/x.test.ts", src);
    for want in [
        "import local=POST module=@/app/api/x/route imported=POST level=0 line=2",
        "import local=mw module=@/app/api/x/route imported=default level=0 line=2",
        "ref Call POST recv=- from=- line=3",
        "ref Call mw recv=- from=- line=4",
    ] {
        assert!(got.lines().any(|l| l == want), "{want}\n{got}");
    }
    // Not an import: a plain destructuring binds locals, whose calls are not refs.
    let plain = out(TS, "function f() {\n  const { run } = load();\n  run();\n}\n");
    assert!(!plain.contains("Call run") && !plain.contains("import "), "{plain}");
}

#[test]
fn class_expression_bound_to_a_const() {
    let got = out(TS, "export const P = class extends Q {\n  go() {}\n};\n");
    assert!(got.contains("sym Class P 1-3 parent=- exported bases=[\"Q\"]"), "{got}");
    assert!(got.contains("sym Method P.go 2-2 parent=P exported"), "{got}");
}
