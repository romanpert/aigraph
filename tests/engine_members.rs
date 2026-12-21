//! `Color.RED` reads link to the enum, and only to an enum (rule 2, kind `member`).
mod engine_support;
use engine_support::{callers, graph, TestRepo};

/// `enum_file` defines `Color`; `b.py` reads a member of it as `use` does.
fn repo(enum_file: &str, import: &str, read: &str) -> TestRepo {
    let r = TestRepo::new();
    r.write("pkg/__init__.py", "");
    r.write("pkg/a.py", enum_file);
    r.write("pkg/b.py", &format!("{import}\ndef function use 2 4 exported\n{read}\n#\n"));
    r.commit("init");
    r
}

const PY_ENUM: &str = "def class Color 1 5 bases=Enum exported\ndef function other 6 7\n";
const READ: &str = "ref member Color 3 from=use";
const IMPORT: &str = "import Color pkg.a imported=Color line=1";

fn readers(r: &TestRepo) -> Vec<String> {
    callers(&r.context("Color").unwrap())
}

#[test]
fn an_imported_enum_is_read_by_the_symbol_that_reads_a_member() {
    assert_eq!(readers(&repo(PY_ENUM, IMPORT, READ)), ["use:reference:exact"]);
}

#[test]
fn a_ts_enum_kind_counts() {
    let r = repo("def enum Color 1 5 exported\n", IMPORT, READ);
    assert_eq!(readers(&r), ["use:reference:exact"]);
}

#[test]
fn an_alias_and_a_module_path_reach_it() {
    let r = repo(PY_ENUM, "import C pkg.a imported=Color line=1", "ref member C 3 from=use");
    assert_eq!(readers(&r), ["use:reference:alias"]);
    let r = repo(PY_ENUM, "import a pkg.a line=1", "ref member Color 3 from=use recv=a");
    assert_eq!(readers(&r), ["use:reference:exact"]);
}

#[test]
fn a_class_that_is_not_an_enum_is_not_linked() {
    assert!(readers(&repo("def class Color 1 5 bases=Base exported\n", IMPORT, READ)).is_empty());
    assert!(readers(&repo("def class Color 1 5 exported\n", IMPORT, READ)).is_empty());
    assert!(readers(&repo("def interface Color 1 5 exported\n", IMPORT, READ)).is_empty());
}

#[test]
fn the_enum_base_may_be_qualified_or_one_of_several() {
    for bases in ["enum.Enum", "str,Enum", "IntFlag", "models.TextChoices"] {
        let r = repo(&format!("def class Color 1 5 bases={bases} exported\n"), IMPORT, READ);
        assert_eq!(readers(&r), ["use:reference:exact"], "{bases}");
    }
    assert!(readers(&repo("def class Color 1 5 bases=Enumerate exported\n", IMPORT, READ)).is_empty());
}

#[test]
fn without_an_import_only_a_unique_enum_is_linked_by_name() {
    assert_eq!(readers(&repo(PY_ENUM, "# no import", READ)), ["use:reference:name"]);
    let r = repo(PY_ENUM, "# no import", READ);
    r.write("pkg/c.py", PY_ENUM);
    let v = r.run(aigraph::cli::Cmd::Context { name: "Color".into(), file: Some("pkg/a.py".into()), content: false }).unwrap();
    assert!(callers(&v).is_empty(), "two enums named Color: no guess");
}

#[test]
fn an_enum_read_from_outside_the_repo_is_not_ours() {
    assert!(readers(&repo(PY_ENUM, "import Color enum imported=Color line=1", READ)).is_empty());
}

#[test]
fn the_enum_reading_its_own_members_is_no_edge() {
    let r = TestRepo::new();
    r.write("e.ts", "def enum Color 1 5 exported\nref member Color 2 from=Color\n");
    r.write("f.ts", "def function f 1 2\nref member Color 2 from=f\n");
    r.commit("init");
    assert_eq!(readers(&r), ["f:reference:name"]);
}

// ---- real extractors, end to end ----------------------------------------------------

use aigraph::cli::{run_cmd, Cmd};
use aigraph::fresh::Opts;
use aigraph::index::Extractors;

/// The files written, committed and asked about with the real extractors.
fn real(files: &[(&str, &str)], name: &str, file: &str) -> Vec<String> {
    let r = TestRepo::new();
    for (p, t) in files {
        r.write(p, t);
    }
    r.commit("init");
    let opts = Opts { extractors: Extractors(aigraph::extract::for_lang), ..r.opts() };
    let v = run_cmd(&opts, &Cmd::Context { name: name.into(), file: Some(file.into()), content: false }).unwrap();
    callers(&v)
}

const API: &str = "export const api = { list() { return 1; }, nested: { del() {} }, name: 'x' };\n";

#[test]
fn a_method_of_an_object_literal_is_called_from_another_file() {
    let user = "import { api } from './api';\nexport function f() { api.list(); api.nested.del(); }\n";
    let files = [("src/api.ts", API), ("src/use.ts", user)];
    assert_eq!(real(&files, "list", "src/api.ts"), ["f:call:exact"]);
    assert_eq!(real(&files, "del", "src/api.ts"), ["f:call:exact"]);
}

#[test]
fn a_default_exported_object_is_what_the_default_import_names() {
    let files = [
        ("src/api.ts", "export default { run() {} };\n"),
        ("src/use.ts", "import client from './api';\nexport function f() { client.run(); }\n"),
    ];
    assert_eq!(real(&files, "run", "src/api.ts"), ["f:call:import"]);
}

#[test]
fn an_enum_member_read_links_the_reader_to_the_enum_in_both_languages() {
    let ts = [
        ("src/c.ts", "export enum Color { Red, Green }\n"),
        ("src/use.ts", "import { Color as C } from './c';\nexport function f(x: number) { return x === C.Red; }\n"),
    ];
    assert_eq!(real(&ts, "Color", "src/c.ts"), ["f:reference:alias"]);
    let py = [
        ("app/__init__.py", ""),
        ("app/c.py", "from enum import Enum\nclass Color(Enum):\n    RED = 1\n"),
        ("app/use.py", "from app import c\ndef f(x):\n    return x == c.Color.RED\n"),
    ];
    assert_eq!(real(&py, "Color", "app/c.py"), ["f:reference:exact"]);
}

#[test]
fn a_method_of_an_object_does_not_see_its_sibling_keys_as_names() {
    let src = "export function tuft() {}\nexport const K = {\n  tuft: () => tuft(),\n  other() { return tuft(); },\n  nested: { deep() { tuft(); } },\n  inner() { function h() {} h(); },\n};\n";
    let r = TestRepo::new();
    r.write("src/k.ts", src);
    r.commit("init");
    let opts = Opts { extractors: Extractors(aigraph::extract::for_lang), ..r.opts() };
    run_cmd(&opts, &Cmd::Index { full: true }).unwrap();
    let g = graph(&r);
    for from in ["K.tuft", "K.other", "K.nested.deep"] {
        assert!(g.iter().any(|e| e.starts_with(&format!("src/k.ts:{from} call src/k.ts:tuft exact"))), "{from} in {g:#?}");
    }
    assert!(g.iter().any(|e| e.starts_with("src/k.ts:K.inner call src/k.ts:K.inner.h exact")), "{g:#?}");
    assert!(!g.iter().any(|e| e.contains("call src/k.ts:K.") && !e.contains("K.inner.h")), "{g:#?}");
}

#[test]
fn a_key_of_an_object_is_not_what_a_bare_name_guess_finds() {
    let files = [
        ("src/a.ts", "export const percent = { format(n) { return n; } };\n"),
        ("src/b.ts", "export function f(n) { return new Intl.NumberFormat('es').format(n); }\n"),
    ];
    assert!(real(&files, "format", "src/a.ts").is_empty());
    // through its object it is found
    let files = [files[0], ("src/b.ts", "import { percent } from './a';\nexport function f(n) { return percent.format(n); }\n")];
    assert_eq!(real(&files, "format", "src/a.ts"), ["f:call:exact"]);
}

#[test]
fn a_property_called_default_is_not_the_default_exported_object() {
    let files = [
        ("src/a.ts", "export default { run() {} };\n"),
        ("src/b.ts", "export function f(o) { check(o.errors.default); }\n"),
    ];
    assert!(real(&files, "(default)", "src/a.ts").is_empty());
}

#[test]
fn a_local_of_the_same_name_is_not_the_object() {
    let api = "export const logger = {\n  info(x) { return x; },\n};\n";
    let used = |code: &str| {
        let text = format!("import {{ logger }} from \"./api\";\n{code}\n");
        !real(&[("web/api.ts", api), ("web/use.ts", &text)], "logger.info", "web/api.ts").is_empty()
    };
    assert!(used("export function go(other) { return logger.info(1); }"));
    for shadow in [
        "export function go(logger) { return logger.info(1); }",
        "export function go({ logger }) { return logger.info(1); }",
        "export function go() { const logger = make(); return logger.info(1); }",
        "export function go() { const [logger] = make(); return logger.info(1); }",
        "export const go = (logger) => logger.info(1);",
        "export const go = (logger) => () => logger.info(1);",
        "export function go(logger) { return logger[0].info(1); }",
    ] {
        assert!(!used(shadow), "{shadow}");
    }
    assert!(used("export const a = (logger) => 1;\nexport const go = () => logger.info(1);"), "out of its scope");
}
