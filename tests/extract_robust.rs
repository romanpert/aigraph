//! Test-file detection, hostile input, thread safety, and a full-repo sweep (ignored).

#[path = "fixtures/support.rs"]
mod support;
use aigraph::extract::{common::MAX_ERRORS, dump, for_lang};
use aigraph::model::Lang;
use support::{facts, out, read};

const EXTS: [&str; 5] = ["py", "ts", "tsx", "js", "rs"];

#[test]
fn test_detection() {
    let cases = [
        // good
        ("apps/core/tests/helpers.py", true),
        ("src/test_smm.py", true),
        ("src/smm_test.py", true),
        ("apps/web/src/lib/api.test.ts", true),
        ("apps/web/src/lib/card.spec.tsx", true),
        ("apps/web/e2e/login.ts", true),
        ("apps/core/src/services/smm_overview.py", false),
        ("apps/web/src/lib/api.ts", false),
        // constant changed
        ("src/tast_smm.py", false),
        ("apps/web/src/lib/api.tests.ts", false),
        // sides swapped
        ("src/smm_test_.py", false),
        ("apps/web/src/lib/test.api/x.ts", false),
        // boundary: the word is there, but not as a whole component
        ("src/latest_test_data.py", false),
        ("src/contest.py", false),
        ("apps/e2e-utils/x.ts", false),
        ("src/tests.py", false),
    ];
    for (p, want) in cases {
        assert_eq!(facts(p, b"").is_test, want, "{p}");
    }
}

#[test]
fn empty_files_yield_nothing() {
    for e in EXTS {
        assert_eq!(out(&format!("src/x.{e}"), ""), "", "{e}");
    }
}

#[test]
fn invalid_utf8_and_guillemets() {
    let f = facts("x.py", b"X = \"\xff\xfe\"\ndef f():\n    \"\"\"\xc2\xabhola\xc2\xbb \xff\"\"\"\n    g()\n");
    assert_eq!(f.symbols.len(), 2);
    assert!(f.symbols[1].doc.as_deref().unwrap().starts_with("«hola»"));
    assert_eq!(f.refs.len(), 1);
    let f = facts("x.ts", b"/** \xff \xc2\xabx\xc2\xbb */\nexport const f = () => g(\"\xfe\");\n");
    assert_eq!((f.symbols.len(), f.refs.len()), (1, 1));
    let f = facts("x.rs", b"/// \xc2\xabhola\xc2\xbb \xff\nfn f() { g(\"\xfe\"); \xff\xfe(); }\n");
    assert_eq!((f.symbols.len(), f.symbols[0].doc.as_deref().unwrap().starts_with("«hola»")), (1, true));
}

#[test]
fn bom_and_crlf_do_not_change_facts() {
    for (path, fx) in [("a/x.py", "python/routes.py"), ("a/x.tsx", "web/symbols.tsx"), ("a/x.ts", "web/calls.ts"), ("a/x.rs", "rust/symbols.rs"), ("a/x.rs", "rust/refs.rs")] {
        let src = read(fx);
        let good = out(path, &src);
        assert!(good.lines().count() > 10, "{fx} must produce facts");
        assert_eq!(out(path, &src.replace('\n', "\r\n")), good, "{fx} CRLF");
        assert_eq!(out(path, &format!("\u{feff}{src}")), good, "{fx} BOM");
    }
}

#[test]
fn broken_code_reports_capped_errors_and_keeps_going() {
    let mut py = "def good():\n    pass\n".to_string();
    let mut ts = "export function good() {}\n".to_string();
    let mut rs = "fn good() {}\n".to_string();
    for i in 0..60 {
        py.push_str(&format!("x{i} = = )\nok{i} = 1\n"));
        ts.push_str(&format!("const x{i} = = );\nconst ok{i} = 1;\n"));
        rs.push_str(&format!("const X{i} = = );\nconst OK{i}: u8 = 1;\n"));
    }
    for (p, s) in [("x.py", &py), ("x.ts", &ts), ("x.rs", &rs)] {
        let f = facts(p, s.as_bytes());
        assert!(!f.errors.is_empty() && f.errors.len() <= MAX_ERRORS, "{p}: {}", f.errors.len());
        assert!(f.symbols.iter().any(|s| s.name == "good"), "{p}");
    }
}

#[test]
fn deep_nesting_is_capped_and_said() {
    // 1 MB: the Windows main thread, the smallest stack the extractor can meet.
    std::thread::Builder::new().stack_size(1 << 20).spawn(deep_nesting).unwrap().join().unwrap();
}

fn deep_nesting() {
    // One term per line: on a single line the minified skip would answer first.
    let sum = format!("({})", vec!["f(a)"; 5000].join(" +\n"));
    let calls = format!("{}1{}", "f(\n".repeat(4000), ")".repeat(4000));
    let arrows = format!("{}1", "() =>\n".repeat(4000));
    let types = format!("let t: {}X{};", "A<\n".repeat(2000), ">".repeat(2000));
    let jsx = format!("const J = () => {}{};", "<A>\n".repeat(2000), "</A>".repeat(2000));
    let py_types = format!("def f(x: {}X{}): pass\n", "A[\n".repeat(2000), "]".repeat(2000));
    for (p, s) in [
        ("x.py", format!("y = {sum}\n")),
        ("x.py", format!("y = {calls}\n")),
        ("x.py", py_types),
        ("x.ts", format!("const y = {sum};\n")),
        ("x.ts", format!("const y = {calls};\n")),
        ("x.ts", format!("const y = {arrows};\n")),
        ("x.ts", types),
        ("x.tsx", jsx),
        ("x.rs", format!("const Y: u8 = {sum};\n")),
        ("x.rs", format!("fn y() {{ {calls} }}\n")),
        ("x.rs", format!("fn y() {{ m!({calls}) }}\n")),
        ("x.rs", format!("fn y() {{ {} }}\n", "{\n".repeat(2000) + &"}".repeat(2000))),
        ("x.rs", format!("fn y() {{ {}1 }}\n", "|a|\n".repeat(2000))),
        ("x.rs", format!("fn y() {{ if a {{}} {} }}\n", "else if b {}\n".repeat(2000))),
        ("x.rs", format!("fn y(a: {}X{}) {{}}\n", "A<\n".repeat(2000), ">".repeat(2000))),
        ("x.rs", format!("fn y() {{ let {}a{} = 1; }}\n", "(\n".repeat(2000), ",)".repeat(2000))),
        ("x.rs", "mod a {\n".repeat(2000) + &"}".repeat(2000)),
        ("x.rs", "fn a() {\n".repeat(2000) + &"}".repeat(2000)),
    ] {
        let f = facts(p, s.as_bytes());
        assert!(f.errors.iter().any(|(_, m)| m.contains("nesting deeper")), "{p} {:.20}: {:?}", s, f.errors);
    }
    // Long, not nested: cut without a word, for no real path or `use` is like this.
    for s in [
        format!("fn y() {{ {}f() }}\n", "a::\n".repeat(20_000)),
        format!("fn y() {{ x{} }}\n", ".a()\n".repeat(200)),
        format!("use {}b;\n", "a::\n".repeat(20_000)),
        format!("use {}b{};\n", "a::{\n".repeat(5_000), "}".repeat(5_000)),
        format!("impl {}A {{}}\n", "&\n".repeat(5_000)),
        format!("fn y() {{ {} }}\n", "let a = 1;\n".repeat(20_000)),
    ] {
        assert!(facts("x.rs", s.as_bytes()).symbols.len() < 2, "{:.20}", s);
    }
    for e in EXTS {
        let p = format!("x.{e}");
        facts(&p, "(\n".repeat(5_000).as_bytes());
        facts(&p, format!("{}a{} = b\n", "[\n".repeat(3000), "]".repeat(3000)).as_bytes());
        facts(&p, format!("const F = {}() => 1{};\n", "(\n".repeat(3000), ")".repeat(3000)).as_bytes());
    }
}

#[test]
fn minified_is_skipped_and_said_but_a_data_uri_is_not() {
    let min = "function a(b){return c(b)};".repeat(40_000); // ~1 MB, one line
    let f = facts("x.js", min.as_bytes());
    assert!(f.symbols.is_empty());
    assert_eq!((f.skipped.as_deref(), f.errors.len()), (Some("minified"), 0));

    let normal = "export const pad = 1;\n".repeat(400);
    let uri = format!("export const IMG = \"data:image/png;base64,{}\";\n{normal}", "A".repeat(60_000));
    let f = facts("x.ts", uri.as_bytes());
    assert!(f.errors.is_empty(), "{:?}", f.errors);
    assert_eq!(f.symbols[0].name, "IMG");
    assert!(f.symbols[0].signature.chars().count() <= 200);
}

#[test]
fn same_facts_from_many_threads() {
    let set = [("a/x.py", "python/refs.py"), ("a/x.tsx", "web/refs.tsx"), ("a/x.ts", "web/calls.ts"), ("a/x.rs", "rust/refs.rs")];
    let want: Vec<String> = set.iter().map(|(p, fx)| out(p, &read(fx))).collect();
    std::thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(|| {
                for _ in 0..20 {
                    for ((p, fx), w) in set.iter().zip(&want) {
                        assert_eq!(&out(p, &read(fx)), w);
                    }
                }
            });
        }
    });
}

/// Read-only sweep: `AIGRAPH_SWEEP_REPO=<repo> cargo test --release --test extract_robust -- --ignored --nocapture`
#[test]
#[ignore = "needs a large checkout in AIGRAPH_SWEEP_REPO"]
fn sweep_repo() {
    use rayon::prelude::*;
    let root = std::env::var("AIGRAPH_SWEEP_REPO").expect("AIGRAPH_SWEEP_REPO");
    let files: Vec<_> = ignore::WalkBuilder::new(&root)
        .build()
        .flatten()
        .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
        .filter_map(|e| Lang::from_path(&e.path().to_string_lossy()).map(|l| (l, e.into_path())))
        .collect();
    assert!(files.len() > 6000, "only {} files looked at", files.len());
    let res: Vec<_> = files
        .par_iter()
        .map(|(l, p)| {
            let rel = p.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
            let f = for_lang(*l).unwrap().extract(&rel, &std::fs::read(p).unwrap());
            let n = f.symbols.len();
            assert!(f.refs.iter().all(|r| r.from.is_none_or(|i| i < n)), "{rel}");
            for (i, s) in f.symbols.iter().enumerate() {
                assert!(s.start_line <= s.end_line && s.parent.is_none_or(|p| p < i), "{rel}: {}", s.qualname);
            }
            let mut q: Vec<_> = f.symbols.iter().map(|s| &s.qualname).collect();
            q.sort();
            q.dedup();
            assert_eq!(q.len(), n, "duplicate qualname in {rel}");
            std::hint::black_box(dump(&f));
            (rel, n, f.errors)
        })
        .collect();
    let symbols: usize = res.iter().map(|r| r.1).sum();
    let bad: Vec<_> = res.iter().filter(|r| !r.2.is_empty()).collect();
    println!("{} files, {symbols} symbols, {} with errors", files.len(), bad.len());
    for (p, _, e) in &bad {
        println!("  {p}:{} {}", e[0].0, e[0].1);
    }
    assert!(symbols > 100_000, "{symbols}");
    assert!(bad.len() * 100 < files.len(), "more than 1 % of files with errors");
}
