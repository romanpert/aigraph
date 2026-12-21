//! Broken input must never panic: one bad file would take the whole index run down
//! (release builds abort). Deterministic: every truncation, plus seeded damage.

#[path = "fixtures/support.rs"]
mod support;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicUsize, Ordering};

use support::{facts, read};

/// Every fixture under every language that can plausibly read it.
const INPUTS: &[(&str, &[&str])] = &[
    ("python/symbols.py", &["a/x.py"]),
    ("python/imports.py", &["a/x.py"]),
    ("python/pkg/__init__.py", &["a/__init__.py"]),
    ("python/refs.py", &["a/x.py"]),
    ("python/routes.py", &["a/x.py"]),
    ("web/symbols.tsx", &["a/x.tsx", "a/x.js"]),
    ("web/imports.ts", &["a/x.ts", "a/x.js"]),
    ("web/refs.tsx", &["a/x.tsx", "a/x.js"]),
    ("web/calls.ts", &["a/x.ts", "a/x.tsx", "a/x.js"]),
    ("web/route.ts", &["app/x/route.ts", "app/x/route.js"]),
    ("rust/symbols.rs", &["a/x.rs"]),
    ("rust/imports.rs", &["a/x.rs"]),
    ("rust/refs.rs", &["a/x.rs"]),
];

/// Runs the cases on all cores, returns how many ran; fails listing the inputs that panicked.
fn no_panic(cases: Vec<(String, Vec<u8>)>) -> usize {
    use rayon::prelude::*;
    let ran = AtomicUsize::new(0);
    let bad: Vec<String> = cases
        .par_iter()
        .filter_map(|(p, src)| {
            ran.fetch_add(1, Ordering::Relaxed);
            let r = catch_unwind(AssertUnwindSafe(|| facts(p, src)));
            let tail = &src[src.len().saturating_sub(40)..];
            r.is_err().then(|| format!("{p} ({} bytes) …{:?}", src.len(), String::from_utf8_lossy(tail)))
        })
        .collect();
    assert!(bad.is_empty(), "{} of {} panicked, e.g. {:#?}", bad.len(), cases.len(), &bad[..bad.len().min(8)]);
    ran.into_inner()
}

/// xorshift64: a fixed seed, no dependency.
struct Rng(u64);
impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

#[test]
fn unterminated_string_ending_in_a_multibyte_char() {
    let mut cases = Vec::new();
    for tail in ["é", "«", "🛑", "a", "", "\\", "${", "é\\"] {
        for q in ['"', '\'', '`'] {
            for p in ["a/x.ts", "a/x.tsx", "a/x.js"] {
                for head in ["import ", "export * from ", "fetch(", "require(", "const B = ", "api.get(", "import(", "import { "] {
                    cases.push((p.to_string(), format!("{head}{q}{tail}").into_bytes()));
                    cases.push((p.to_string(), format!("{head}{q}{tail}\nf();").into_bytes()));
                }
            }
            for head in ["X = ", "@r.get(", "__all__ = [", "def f():\n    ", "r = APIRouter(prefix=f", "f(b"] {
                cases.push(("a/x.py".into(), format!("{head}{q}{tail}").into_bytes()));
                cases.push(("a/x.py".into(), format!("{head}{q}{q}{q}{tail}").into_bytes()));
            }
            for head in ["#[path = ", "/// ", "fn f() { g(", "m!(a(", "use a::", "impl A for "] {
                cases.push(("a/x.rs".into(), format!("{head}{q}{tail}").into_bytes()));
                cases.push(("a/x.rs".into(), format!("{head}r#{q}{tail}\nmod x;").into_bytes()));
            }
        }
    }
    assert!(no_panic(cases) > 1000);
}

/// Found by `seeded_damage`: a line break inside a literal makes tree-sitter close the
/// `string` node without its quote. With a multi-byte last char this used to panic.
#[test]
fn string_broken_by_a_newline_keeps_its_last_char() {
    let mut cases = Vec::new();
    for ctx in ["const m = await import(@);\nf();\n", "import a from @;\nf();\n", "fetch(@);\n", "const B = @;\n", "const x = require(@);\n", "export * from @;\n", "api.get(@).json();\n"] {
        for q in ['"', '\''] {
            for tail in ["é", ".é", "🛑", "«", "."] {
                for brk in ["\r", "\n", "\r\n", "\u{2028}"] {
                    for p in ["a/x.ts", "a/x.tsx", "a/x.js"] {
                        cases.push((p.to_string(), ctx.replace('@', &format!("{q}{tail}{brk}/heavy{q}")).into_bytes()));
                    }
                }
            }
        }
    }
    assert_eq!(no_panic(cases), 840);

    for p in ["a/x.ts", "a/x.tsx", "a/x.js"] {
        for (tail, want) in [("./é", "./é"), ("./ab", "./ab")] {
            let src = format!("async function load() {{\n  const mod = await import(\"{tail}\n);\n}}\n");
            let f = facts(p, src.as_bytes());
            let got: Vec<_> = f.imports.iter().map(|i| i.module.as_str()).collect();
            assert_eq!(got, [want], "{p}");
            assert!(!f.errors.is_empty(), "{p}: the damage is reported");
        }
    }
}

#[test]
fn truncated_at_every_byte() {
    let mut cases = Vec::new();
    for (fx, paths) in INPUTS {
        let src = read(fx).into_bytes();
        for p in *paths {
            cases.extend((0..=src.len()).map(|i| (p.to_string(), src[..i].to_vec())));
        }
    }
    let ran = no_panic(cases);
    assert!(ran > 9_000, "only {ran} cases ran");
}

#[test]
fn seeded_damage() {
    const JUNK: &[&[u8]] = &["é".as_bytes(), "«»".as_bytes(), "🛑".as_bytes(), b"\xff", b"\xc3", b"\xf0\x9f", b"\0", b"\r"];
    let mut rng = Rng(0x5eed_a19a);
    let mut cases = Vec::new();
    for (fx, paths) in INPUTS {
        let src = read(fx).into_bytes();
        let is = |set: &'static [u8]| -> Vec<usize> { (0..src.len()).filter(|&i| set.contains(&src[i])).collect() };
        let (quotes, closers) = (is(b"\"'`"), is(b"\"'`)]}>"));
        assert!(!closers.is_empty(), "{fx}"); // imports.py has no quotes
        for p in *paths {
            // Junk right before each quote; each quote or closing bracket dropped.
            for &q in &quotes {
                for j in JUNK {
                    cases.push((p.to_string(), [&src[..q], j, &src[q..]].concat()));
                }
            }
            for &q in &closers {
                cases.push((p.to_string(), [&src[..q], &src[q + 1..]].concat()));
            }
            // Several faults at once.
            for _ in 0..150 {
                let mut s = src.clone();
                for _ in 0..1 + rng.below(6) {
                    if s.is_empty() {
                        break;
                    }
                    let at = rng.below(s.len());
                    match rng.below(3) {
                        0 => drop(s.remove(at)),
                        1 => drop(s.splice(at..at, JUNK[rng.below(JUNK.len())].iter().copied())),
                        _ => s.truncate(at.max(1)),
                    }
                }
                cases.push((p.to_string(), s));
            }
        }
    }
    let ran = no_panic(cases);
    assert!(ran > 4_000, "only {ran} cases ran");
}

/// A stack overflow cannot be caught, so the walks are capped. Rayon's default stack is
/// what the indexer uses; 1 MB is the Windows main thread.
#[test]
fn a_hundred_thousand_levels() {
    for (levels, stack) in [(100_000, None), (20_000, Some(1 << 20))] {
        let mut pool = rayon::ThreadPoolBuilder::new();
        if let Some(bytes) = stack {
            pool = pool.stack_size(bytes);
        }
        pool.build().unwrap().install(|| nested(levels));
    }
}

fn nested(levels: usize) {
    use rayon::prelude::*;
    // A break per level: on one line the minified skip would answer first.
    let nest = |open: &str, mid: &str, close: &str| {
        format!("{}{mid}{}", format!("{open}\n").repeat(levels), format!("{close}\n").repeat(levels))
    };
    let (parens, lists) = (nest("(", "a", ")"), nest("[", "a", "]"));
    let mut cases = vec![
        ("a/x.py", format!("y = {parens}")),
        ("a/x.py", format!("y = {lists}")),
        ("a/x.py", format!("y = {}", nest("f(", "a", ")"))),
    ];
    for p in ["a/x.ts", "a/x.tsx", "a/x.js"] {
        cases.push((p, format!("const y = {parens};")));
        cases.push((p, format!("const y = {lists};")));
    }
    for p in ["a/x.tsx", "a/x.js"] {
        cases.push((p, format!("const J = () => {};\n", nest("<A>", "x", "</A>"))));
    }
    cases.push(("a/x.rs", format!("fn y() {{ {parens} }}")));
    cases.push(("a/x.rs", format!("fn y() {{ m!{parens} }}")));
    cases.push(("a/x.rs", format!("fn y() {{ {} }}", nest("f(", "a", ")"))));
    cases.par_iter().for_each(|(p, src)| {
        let f = facts(p, src.as_bytes());
        assert!(f.errors.iter().any(|(_, m)| m.contains("nesting deeper")), "{p} {}: {:?}", &src[..12], f.errors);
    });
}
