//! Resolver (contract rules 1, 2, 4). Each measurer starts from a good case; planted
//! faults (a changed constant, a swapped order, an input at a boundary) must flip it.
mod engine_support;
use aigraph::cli::Cmd;
use engine_support::{callers, graph, TestRepo};

const A: &str = "def function load 2 4 exported\n#\n#\n#\n";

/// `use` in b.py calls `load` through an import of a.py.
fn b(import: &str, call: &str) -> String {
    format!("{import}\ndef function use 2 4 exported\n{call}\n#\n")
}

fn two(import: &str, call: &str) -> TestRepo {
    let r = TestRepo::new();
    r.write("pkg/__init__.py", "");
    r.write("pkg/a.py", A);
    r.write("pkg/b.py", &b(import, call));
    r.commit("init");
    r
}

#[test]
fn good_import_resolves_exact() {
    let r = two("import load pkg.a imported=load line=1", "ref call load 3 from=use");
    assert_eq!(callers(&r.context("load").unwrap()), ["use:call:exact"]);
}

#[test]
fn fault_changed_import_name_is_not_resolved() {
    // The imported name does not exist in a.py; `load` is still unique repo-wide, so the
    // fallback answers, flagged low-confidence — never "exact".
    let r = two("import load pkg.a imported=loadx line=1", "ref call load 3 from=use");
    assert_eq!(callers(&r.context("load").unwrap()), ["use:call:name"]);
}

#[test]
fn fault_swapped_alias_flips_confidence() {
    // `import load as l` then calling `l()` -> alias; calling `load()` -> only the global guess.
    let r = two("import l pkg.a imported=load line=1", "ref call l 3 from=use");
    assert_eq!(callers(&r.context("load").unwrap()), ["use:call:alias"]);
    let r = two("import l pkg.a imported=load line=1", "ref call load 3 from=use");
    assert_eq!(callers(&r.context("load").unwrap()), ["use:call:name"]);
}

#[test]
fn ambiguous_global_name_stays_unresolved() {
    // Two `load` in the repo and no import: no guess.
    let r = two("# no import", "ref call load 3 from=use");
    assert_eq!(callers(&r.context("load").unwrap()), ["use:call:name"]);
    r.write("pkg/c.py", A);
    let v = r.run(aigraph::cli::Cmd::Context { name: "load".into(), file: Some("pkg/a.py".into()), content: false }).unwrap();
    assert!(callers(&v).is_empty(), "{:?}", callers(&v));
}

/// `n` re-export files between the importer and the definition.
fn chain(n: usize) -> TestRepo {
    let r = TestRepo::new();
    r.write("m0.py", A);
    for i in 1..=n {
        r.write(&format!("m{i}.py"), &format!("import load m{} imported=load reexport\n", i - 1));
    }
    r.write("use.py", &b(&format!("import load m{n} imported=load line=1"), "ref call load 3 from=use"));
    r.write("other.py", "def function load 1 1\n"); // a second `load`: no global fallback
    r.commit("init");
    r
}

#[test]
fn reexports_boundary_five_hops() {
    let at = |n: usize| {
        let r = chain(n);
        let v = r.run(aigraph::cli::Cmd::Context { name: "load".into(), file: Some("m0.py".into()), content: false }).unwrap();
        callers(&v)
    };
    assert_eq!(at(1), ["use:call:alias"]);
    assert_eq!(at(5), ["use:call:alias"], "5 hops must resolve");
    assert!(at(6).is_empty(), "6 hops must not resolve");
}

fn classes(child_base: &str) -> TestRepo {
    let r = TestRepo::new();
    r.write("base.py", "def class Base 1 6 exported\ndef method Base.run 2 4\n#\n#\n#\n#\n");
    r.write("other.py", "def class Other 1 6 exported\ndef method Other.run 2 4\n#\n#\n#\n#\n");
    r.write(
        "child.py",
        &format!(
            "import Base base imported=Base\nimport Other other imported=Other\ndef class Child 3 9 bases={child_base}\ndef method Child.go 5 8\n#\nref call run 6 from=Child.go recv=self\n#\n#\n#\n"
        ),
    );
    r.commit("init");
    r
}

#[test]
fn self_method_through_base() {
    let r = classes("Base");
    assert_eq!(callers(&r.context("Base.run").unwrap()), ["Child.go:call:exact"]);
    // Fault: swap the base — the edge must move to the other class.
    let r = classes("Other");
    assert!(callers(&r.context("Base.run").unwrap()).is_empty());
    assert_eq!(callers(&r.context("Other.run").unwrap()), ["Child.go:call:exact"]);
    // Fault: no base — `run` is ambiguous repo-wide, so nothing is claimed.
    let r = classes("Unknown");
    assert!(callers(&r.context("Base.run").unwrap()).is_empty());
}

#[test]
fn module_receiver_and_ts_paths() {
    let r = TestRepo::new();
    r.write("apps/web/tsconfig.json", "{ // jsonc\n \"compilerOptions\": {\"baseUrl\": \".\", \"paths\": {\"@/*\": [\"./src/*\"],}} }");
    r.write("apps/web/src/lib/api.ts", "def function get 1 2 exported\n#\n");
    r.write(
        "apps/web/src/page.tsx",
        "import api @/lib/api imported=* line=1\ndef component Page 2 4 exported\nref call get 3 from=Page recv=api\n#\n",
    );
    r.write("apps/web/src/other.ts", "def function get 1 1\n");
    r.commit("init");
    let v = r.run(aigraph::cli::Cmd::Context { name: "get".into(), file: Some("api.ts".into()), content: false }).unwrap();
    assert_eq!(callers(&v), ["Page:call:exact"]);
    // Fault: the alias points at another directory -> no edge (and no silent guess).
    r.write("apps/web/tsconfig.json", "{\"compilerOptions\": {\"baseUrl\": \".\", \"paths\": {\"@/*\": [\"./app/*\"]}}}");
    r.write("apps/web/src/page.tsx", "import api @/lib/api imported=* line=1\ndef component Page 2 4 exported\nref call get 3 from=Page recv=api\n#\n#\n");
    let v = r.run(aigraph::cli::Cmd::Context { name: "get".into(), file: Some("api.ts".into()), content: false }).unwrap();
    assert!(callers(&v).is_empty(), "{:?}", callers(&v));
}

#[test]
fn incremental_equals_full() {
    // Edit, add, delete, move a class's method: after each step the incremental edges
    // must be exactly those of a rebuild.
    let r = TestRepo::new();
    r.write("pkg/__init__.py", "import load a level=1 imported=load reexport\n");
    r.write("pkg/a.py", A);
    r.write("pkg/base.py", "def class Base 1 4 exported\ndef method Base.run 2 3\n#\n#\n");
    r.write("svc.py", "import load pkg imported=load\nimport Base pkg.base imported=Base\ndef class Child 3 9 bases=Base exported\ndef method Child.go 4 8\nref call load 5 from=Child.go\nref call run 6 from=Child.go recv=self\n#\n#\n#\n");
    r.write("x.py", "def function helper 1 2\nref call go 2 from=helper recv=obj\n");
    r.commit("init");
    r.index();
    let edges = |r: &TestRepo| {
        let c = rusqlite::Connection::open(r.db()).unwrap();
        let mut st = c
            .prepare(
                "SELECT s.qualname, d.qualname, df.path, e.kind, e.line, e.confidence FROM edges e
                 JOIN symbols s ON s.id=e.src_id JOIN symbols d ON d.id=e.dst_id JOIN files df ON df.id=d.file_id",
            )
            .unwrap();
        let mut v: Vec<String> = st
            .query_map([], |r| {
                Ok(format!(
                    "{}->{}@{} {} {} {}",
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, String>(5)?
                ))
            })
            .unwrap()
            .map(|x| x.unwrap())
            .collect();
        v.sort();
        v
    };
    type Step = Box<dyn Fn(&TestRepo)>;
    let steps: Vec<Step> = vec![
        // changed constant: `load` renamed -> svc's import dangles
        Box::new(|r| r.write("pkg/a.py", "def function loadx 2 4 exported\n#\n#\n#\n")),
        // the re-export moves to another module
        Box::new(|r| {
            r.write("pkg/a2.py", A);
            r.write("pkg/__init__.py", "import load a2 level=1 imported=load reexport\n");
        }),
        // base method disappears; a second `run` appears elsewhere
        Box::new(|r| {
            r.write("pkg/base.py", "def class Base 1 4 exported\n#\n#\n#\n");
            r.write("run.py", "def function run 1 1\n");
        }),
        // file removed
        Box::new(|r| r.remove("run.py")),
        // a second `go` makes the global guess in x.py ambiguous
        Box::new(|r| r.write("y.py", "def class K 1 3\ndef method K.go 2 3\n#\n")),
    ];
    let mut min_edges = usize::MAX;
    for (i, step) in steps.iter().enumerate() {
        step(&r);
        r.run(aigraph::cli::Cmd::Update).unwrap();
        let inc = edges(&r);
        r.index();
        let full = edges(&r);
        assert_eq!(inc, full, "step {i}");
        min_edges = min_edges.min(full.len());
    }
    // The comparison looked at something: every step kept several edges.
    assert!(min_edges >= 3, "min edges {min_edges}");
}

/// `use.py` star-imports `m.py`, which starts with `head`; who reaches `real` and `_low`.
/// `other.py` defines both too, so neither resolves by its name alone.
fn through_star(head: &str) -> (Vec<String>, Vec<String>) {
    let r = TestRepo::new();
    let defs = "def function real 1 1\ndef function _low 1 1\n";
    r.write("m.py", &format!("{head}\n{defs}"));
    r.write("other.py", defs);
    r.write("use.py", "import * m imported=*\ndef function use 1 4\nref call real 3 from=use\nref call _low 4 from=use\n");
    r.commit("init");
    let of = |n: &str| callers(&r.run(Cmd::Context { name: n.into(), file: Some("m.py".into()), content: false }).unwrap());
    (of("real"), of("_low"))
}

#[test]
fn star_import_gives_what_dunder_all_says() {
    let hit = || vec!["use:call:alias".to_string()];
    assert_eq!(through_star(""), (hit(), vec![]), "no list: the public names");
    assert_eq!(through_star("all"), (vec![], vec![]), "an empty list gives nothing");
    assert_eq!(through_star("all real"), (hit(), vec![]));
    assert_eq!(through_star("all _low"), (vec![], hit()), "a listed private name is given");
}

#[test]
fn a_dotted_import_is_used_by_its_dotted_name() {
    let r = TestRepo::new();
    for p in ["a/__init__.py", "ns/deep/__init__.py"] {
        r.write(p, "#\n");
    }
    for p in ["a/b.py", "ns/deep/c.py", "decoy.py"] {
        r.write(p, "def function f 1 1\ndef class K 1 3\ndef method K.make 2 2\n");
    }
    r.write(
        "use.py",
        "import a.b a.b\nimport ns.deep.c ns.deep.c\ndef function use 1 9\nref call f 4 from=use recv=a.b\n\
         ref call make 5 from=use recv=a.b.K\nref call f 6 from=use recv=ns.deep.c\nref call f 7 from=use recv=a.nope\n\
         ref call make 8 from=use recv=ns.deep.c.K\n", // `ns` is no package: only the bound prefix finds it
    );
    r.commit("init");
    r.index();
    let g: Vec<String> = graph(&r).into_iter().filter(|e| e.contains(" call ")).collect();
    assert_eq!(
        g,
        [
            "use.py:use call a/b.py:K.make exact 5",
            "use.py:use call a/b.py:f exact 4",
            "use.py:use call ns/deep/c.py:K.make exact 8",
            "use.py:use call ns/deep/c.py:f exact 6",
        ]
    );
}

#[test]
fn a_side_effect_import_binds_no_name() {
    let r = TestRepo::new();
    r.write("setup.ts", "def function run 1 1 exported\n");
    r.write("other.ts", "def function run 1 1 exported\n");
    r.write("use.ts", "import '' ./setup\ndef function use 1 4\nref call run 3 from=use\nref call run 4 from=use recv=setup\nref call '' 4 from=use\n");
    r.commit("init");
    r.index();
    let g = graph(&r);
    assert!(g.iter().any(|e| e == "use.ts imports  setup.ts"), "the file edge is kept: {g:?}");
    assert!(!g.iter().any(|e| e.contains(" call ")), "{g:?}");
}

#[test]
fn update_finds_the_same_graph_as_a_full_index() {
    let r = TestRepo::new();
    r.write("a.py", "def function f 1 1\ndef function g 1 1\n");
    r.write("dup.py", "def function f 1 1\ndef function g 1 1\ndef function late 1 1\n");
    r.write("dup2.py", "def function f 1 1\ndef function g 1 1\ndef function late 1 1\n");
    r.write("hub/__init__.py", "all\n");
    r.write("top.py", "import * hub imported=*\n");
    r.write("use.py", "import * top imported=*\ndef function use 1 9\nref call f 3 from=use\nref call g 4 from=use\nref call late 5 from=use\n");
    r.write("dot.py", "import hub hub\ndef function dot 1 9\nref call g 3 from=dot recv=hub\nref call late 4 from=dot recv=hub\n");
    r.commit("init");
    r.index();
    let calls = |g: &[String]| g.iter().filter(|e| e.contains(" call ")).count();
    assert_eq!(calls(&graph(&r)), 0);
    // Each step edits files `use.py` and `dot.py` do not define names for:
    // (path, new content or removed, call edges afterwards).
    let steps = [
        ("hub/__init__.py", Some("import f a imported=f\nall f\n"), 1),
        ("hub/__init__.py", Some("import f a imported=f\nimport g a imported=g\nall f g\n"), 3),
        ("hub/__init__.py", Some("import f a imported=f\nimport g a imported=g\nall g\n"), 2),
        // The same without a list: what was imported before matters too.
        ("hub/__init__.py", Some("import f a imported=f\nimport g a imported=g\n"), 3),
        ("hub/__init__.py", Some("import g a imported=g\n"), 2),
        ("hub/__init__.py", Some("import * a imported=*\n"), 3),
        ("a.py", Some("def function f 1 1\ndef function late 1 1\n"), 3),
        ("top.py", Some("#\n"), 1),
        ("top.py", Some("import * hub imported=*\n#\n"), 3),
        ("a.py", None, 0),
        ("a.py", Some("def function late 1 1\n"), 2),
        ("hub/__init__.py", None, 0),
    ];
    for (i, (path, content, want)) in steps.into_iter().enumerate() {
        match content {
            Some(c) => r.write(path, c),
            None => r.remove(path),
        }
        r.run(Cmd::Update).unwrap();
        let inc = graph(&r);
        r.index();
        let full = graph(&r);
        assert_eq!(inc, full, "step {i}");
        assert_eq!(calls(&full), want, "step {i}: {full:?}");
    }
}

#[test]
fn a_name_imported_from_outside_is_not_ours() {
    let r = TestRepo::new();
    // Each name is defined once in the repo: the unique-name fallback would take it.
    r.write("eng.py", "def class E 1 9\ndef method E.loads 2 2\ndef function UTC 3 3\ndef function helper 4 4\ndef method E.join 5 5\n");
    r.write(
        "use.py",
        "import json json\nimport os.path os.path\nimport UTC datetime imported=UTC\nimport helper gone level=1 imported=helper\n\
         def function use 1 9\nref call loads 4 from=use recv=json\nref call UTC 5 from=use\nref call join 6 from=use recv=os.path\n\
         ref call helper 7 from=use\nref call loads 8 from=use recv=thing\n",
    );
    r.write("web/tsconfig.json", r#"{"compilerOptions": {"paths": {"@/*": ["./src/*"]}}}"#);
    r.write("web/src/x.ts", "def function each 1 1 exported\ndef function cn 2 2 exported\n");
    r.write(
        "web/src/y.ts",
        "import each vitest imported=each\nimport cn @/lib/gone imported=cn\ndef function t 1 9\nref call each 4 from=t\nref call cn 5 from=t\n",
    );
    r.commit("init");
    r.index();
    let g: Vec<String> = graph(&r).into_iter().filter(|e| e.contains(" call ")).collect();
    // Left: the two imports that point inside the repo but lead nowhere, and an unknown receiver.
    assert_eq!(
        g,
        [
            "use.py:use call eng.py:E.loads name 8",
            "use.py:use call eng.py:helper name 7",
            "web/src/y.ts:t call web/src/x.ts:cn name 5",
        ]
    );
}

#[test]
fn a_module_knows_who_imports_it_through_its_package() {
    // `from pkg import a` names the module, though its target file is `pkg/__init__.py`.
    let r = two("import a pkg imported=a line=1", "ref call load 3 from=use recv=a");
    r.write("pkg/c.py", "import load pkg.a imported=load line=1\n");
    r.write("pkg/d.py", "import other pkg imported=other line=1\n"); // the package, not `a`
    r.write("pkg/e.py", "import more pkg.a imported=more line=1\n"); // the file, not `load`
    let by = |file: &str, name: &str| {
        r.run(Cmd::Context { name: name.into(), file: Some(file.into()), content: false }).unwrap()["imported_by"].clone()
    };
    assert_eq!(by("pkg/a.py", "a"), serde_json::json!(["pkg/b.py", "pkg/c.py", "pkg/e.py"]));
    // A symbol still counts only the files that import that very name.
    assert_eq!(by("pkg/a.py", "load"), serde_json::json!(["pkg/c.py"]));
}

#[test]
fn every_edge_has_the_line_it_was_written_on() {
    let r = classes("Base");
    r.index();
    let c = rusqlite::Connection::open(r.db()).unwrap();
    let (n, zero): (i64, i64) =
        c.query_row("SELECT count(*), count(*) FILTER (WHERE line < 1) FROM edges WHERE kind = 'inherits'", [], |x| Ok((x.get(0)?, x.get(1)?))).unwrap();
    assert!(n > 0 && zero == 0, "{zero} of {n} inheritance edges have no line");
}

/// Who a call by unique name reaches: `target` in `file`, called from `caller` as `rcv.name()`.
fn by_name(file: &str, target: &str, caller: &str, rcv: &str) -> usize {
    let r = TestRepo::new();
    r.write(file, &format!("def function outer 1 9\ndef class outer.K 2 8\n{target}\n"));
    let recv = if rcv.is_empty() { String::new() } else { format!(" recv={rcv}") };
    r.write(caller, &format!("def function use 1 3\nref call zeros 2 from=use{recv}\n"));
    r.commit("init");
    callers(&r.context("zeros").unwrap()).len()
}

#[test]
fn a_unique_name_is_a_guess_only_where_it_can_be_seen() {
    const TOP: &str = "def function zeros 9 9";
    const LOCAL: &str = "def function outer.zeros 3 4";
    const DEEP: &str = "def method outer.K.zeros 3 4";
    assert_eq!(by_name("a.py", TOP, "b.py", "np"), 1);
    // A function inside a function cannot be called from another file...
    assert_eq!(by_name("a.py", LOCAL, "b.py", "np"), 0);
    assert_eq!(by_name("a.py", LOCAL, "b.py", ""), 0);
    assert_eq!(by_name("a.py", DEEP, "b.py", "np"), 0);
    // ...but in TS a function returns an object that carries it: `makeApi().zeros()`.
    assert_eq!(by_name("a.ts", LOCAL, "b.tsx", "api"), 1);
    assert_eq!(by_name("a.ts", LOCAL, "b.tsx", ""), 0);
    // Python does not call TypeScript, nor the other way round.
    assert_eq!(by_name("a.ts", TOP, "b.py", "np"), 0);
    assert_eq!(by_name("a.py", TOP, "b.ts", "np"), 0);
    // Production code does not call a test's helper; a test may.
    assert_eq!(by_name("tests/test_a.py", TOP, "b.py", "np"), 0);
    assert_eq!(by_name("tests/test_a.py", TOP, "tests/test_b.py", "np"), 1);
    assert_eq!(by_name("a.py", TOP, "tests/test_b.py", "np"), 1);
}

#[test]
fn a_name_that_stops_being_local_is_found_by_an_update() {
    let r = TestRepo::new();
    let outer = |kind: &str| format!("def {kind} outer 1 9\ndef class outer.K 2 8\ndef method outer.K.zeros 3 4\n");
    r.write("a.py", &outer("class"));
    r.write("b.py", "def function use 1 3\nref call zeros 2 from=use recv=x\n");
    r.commit("init");
    let n = || callers(&r.context("zeros").unwrap()).len();
    assert_eq!(n(), 1);
    r.write("a.py", &outer("function")); // `zeros` itself keeps its id and its parent
    assert_eq!(n(), 0);
    r.write("a.py", &outer("class"));
    assert_eq!(n(), 1);
}
