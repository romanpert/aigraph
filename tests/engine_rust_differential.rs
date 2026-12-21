//! `update` must leave the graph of `index --full` for Rust too, with the real extractor:
//! random crates of few names, random edits of code, modules and Cargo.toml.
//! A failure prints the seed, the edits and the lines that differ.
mod engine_support;
use aigraph::cli::{run_cmd, Cmd};
use aigraph::fresh::Opts;
use aigraph::index::Extractors;
use engine_support::{dump, TestRepo};
use rayon::prelude::*;

/// xorshift: the same cases on every machine.
struct Rng(u64);
impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 16) % n as u64) as usize
    }
    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }
    fn pick<'a>(&mut self, v: &[&'a str]) -> &'a str {
        v[self.below(v.len())]
    }
}

const FILES: &[&str] = &[
    "src/lib.rs", "src/a.rs", "src/a/b.rs", "src/c/mod.rs", "src/c/d.rs", "src/main.rs", "src/b.rs", "tests/t.rs",
    "other/src/lib.rs", "other/src/a.rs", "app.py",
];
const MANIFESTS: &[&str] = &["Cargo.toml", "other/Cargo.toml"];

/// Names in use: in one story of two each comes in several, so that some are unique.
struct Gen {
    r: Rng,
    rare: bool,
}

impl Gen {
    fn name(&mut self, of: &[&str]) -> String {
        let n = self.r.pick(of).to_string();
        if self.rare && !self.r.one_in(3) {
            return format!("{n}{}", self.r.pick(&["1", "2"]));
        }
        n
    }
    fn func(&mut self) -> String {
        self.name(&["f", "g", "h"])
    }
    fn ty(&mut self) -> String {
        self.name(&["K", "L"])
    }
    fn tr(&mut self) -> String {
        self.name(&["Tr", "Us"])
    }
    fn method(&mut self) -> String {
        self.name(&["m", "p", "q"])
    }
    /// Who may see an item.
    fn vis(&mut self) -> &'static str {
        self.r.pick(&["pub ", "pub(crate) ", "", "pub "])
    }
    /// What a function gives.
    fn ret(&mut self) -> String {
        match self.r.below(5) {
            0 | 1 => "-> Self".into(),
            2 => format!("-> {}", self.a_type()),
            3 => format!("-> Option<{}>", self.a_type()),
            _ => String::new(),
        }
    }
    fn module(&mut self) -> &'static str {
        self.r.pick(&[
            "crate", "crate::a", "crate::a::b", "crate::c", "crate::c::d", "super", "self", "a", "b", "inner", "crate::inner",
            "my_app", "my_app::a", "other", "other::a", "short", "super::super", "crate::b", "std", "self::a",
        ])
    }
    /// A path to `last`, or `last` alone.
    fn path(&mut self, last: String) -> String {
        if self.r.one_in(2) {
            last
        } else {
            format!("{}::{last}", self.module())
        }
    }
    fn a_type(&mut self) -> String {
        let t = if self.r.one_in(5) { self.tr() } else { self.ty() };
        self.path(t)
    }

    fn statement(&mut self) -> String {
        match self.r.below(14) {
            12 => { let (f, m) = (self.func(), self.module()); format!("use {m}::{f}; {f}();") }
            13 => format!("{}::{}().{}();", self.a_type(), self.r.pick(&["new", "new", "m", "p"]), self.method()),
            0 | 1 => { let f = self.func(); format!("{}();", self.path(f)) }
            2 => format!("{}::{}();", self.a_type(), self.method()),
            3 | 4 => format!("x.{}();", self.method()),
            5 | 6 => format!("self.{}();", self.method()),
            7 => format!("y().{}();", self.method()),
            8 => format!("{}!();", self.r.pick(&["mk", "mk1", "crate::mk", "other::mk"])),
            9 => format!("let z = {}::{}(); z.{}();", self.a_type(), self.func(), self.method()),
            10 => format!("Self::{}(); {}::Var;", self.method(), self.a_type()),
            _ => { let f = self.func(); format!("assert_eq!({}(1), x.{}());", self.path(f), self.method()) }
        }
    }
    fn body(&mut self) -> String {
        (0..1 + self.r.below(3)).map(|_| self.statement()).collect::<Vec<_>>().join(" ")
    }

    fn item(&mut self, nested: bool) -> String {
        match self.r.below(if nested { 13 } else { 19 }) {
            0 | 1 => format!("{}fn {}(x: &{}) {{ {} }}", self.vis(), self.func(), self.a_type(), self.body()),
            2 => format!("{}struct {} {{ v: {} }}", self.vis(), self.ty(), self.a_type()),
            3 => format!("{}enum {} {{ Var, Other({}) }}", self.vis(), self.ty(), self.a_type()),
            4 if self.r.one_in(2) => format!("impl {} {{ {}fn {}() {} {{ {} }} }}", self.a_type(), self.vis(), self.r.pick(&["new", "m", "p"]), self.ret(), self.body()),
            4 | 5 => format!("impl {} {{ {}fn {}(&self, x: {}) {{ {} }} }}", self.a_type(), self.vis(), self.method(), self.a_type(), self.body()),
            6 | 7 => {
                let tr = self.tr();
                format!("impl {} for {} {{ fn {}(&self) {{ {} }} }}", self.path(tr), self.a_type(), self.method(), self.body())
            }
            8 => {
                let up = if self.r.one_in(2) { format!(": {}", self.a_type()) } else { String::new() };
                format!("{}trait {}{up} {{ fn {}(&self); fn {}(&self) {{ {} }} }}", self.vis(), self.tr(), self.method(), self.method(), self.body())
            }
            9 => format!("macro_rules! {} {{ () => {{ {}() }}; }}", self.r.pick(&["mk", "mk1"]), self.func()),
            10 | 11 => {
                let what = match self.r.below(3) { 0 => self.func(), 1 => self.ty(), _ => self.tr() };
                let local = match self.r.below(3) { 0 => format!(" as {}", self.ty()), 1 => format!(" as {}", self.func()), _ => String::new() };
                format!("{}use {}::{what}{local};", self.r.pick(&["", "pub "]), self.module())
            }
            12 => {
                let t = self.ty();
                match self.r.below(3) {
                    0 => format!("{}use {}::*;", self.r.pick(&["", "pub "]), self.module()),
                    1 => format!("use {}::{t}::{{self, Var}};", self.module()),
                    _ => format!("use {};", self.module()),
                }
            }
            13 | 14 => {
                let first = self.r.pick(&["use super::*;", "use super::*;", "use super::{f, K};", ""]);
                format!("{}mod {} {{ {first} {} {} }}", self.vis(), self.r.pick(&["inner", "tests", "a"]), self.item(true), self.item(true))
            }
            15 | 16 => format!("pub mod {};", self.r.pick(&["a", "b", "c", "d"])),
            17 => format!("#[path = \"{}\"] mod {};", self.r.pick(&["c/d.rs", "b.rs", "../a.rs", "a/b.rs"]), self.r.pick(&["a", "z"])),
            _ => format!("pub type {} = {};", self.ty(), self.a_type()),
        }
    }

    fn python(&mut self) -> String {
        match self.r.below(3) {
            0 => format!("def {}(v):\n    v.{}()\n", self.func(), self.method()),
            1 => format!("class {}:\n    def {}(self): self.{}()\n", self.ty(), self.method(), self.method()),
            _ => format!("from other import {}\n", self.func()),
        }
    }

    fn line(&mut self, path: &str) -> String {
        if path.ends_with(".py") {
            self.python()
        } else {
            self.item(false) + "\n"
        }
    }

    fn manifest(&mut self, path: &str) -> String {
        if self.r.one_in(8) {
            return "[broken".into();
        }
        if path == "Cargo.toml" {
            let dep = self.r.pick(&["", "[dependencies]\nshort = { package = \"other\" }\n", "[dependencies]\nshort = { package = \"my-app\" }\n"]);
            return format!("[package]\nname = \"{}\"\n{dep}", self.r.pick(&["my-app", "my_app", "short"]));
        }
        let lib = self.r.pick(&["", "[lib]\npath = \"src/a.rs\"\n", "[lib]\nname = \"short\"\n"]);
        format!("[package]\nname = \"{}\"\n{lib}", self.r.pick(&["other", "my-app"]))
    }

    fn edit(&mut self, path: &str, lines: &mut Vec<String>) -> &'static str {
        let at = self.r.below(lines.len() + 1);
        match self.r.below(9) {
            7 | 8 => {
                let fns: Vec<usize> = (0..lines.len()).filter(|&i| lines[i].contains("fn ")).collect();
                if fns.is_empty() {
                    return "nothing";
                }
                let l = &mut lines[fns[self.r.below(fns.len())]];
                *l = if l.contains("pub fn ") { l.replacen("pub fn ", "fn ", 1) } else { l.replacen("fn ", "pub fn ", 1) };
                "show or hide"
            }
            0 => {
                lines.insert(at, "\n".into());
                "pad"
            }
            1 | 2 => {
                lines.insert(at, self.line(path));
                "add"
            }
            3 | 4 if at < lines.len() => {
                lines.remove(at);
                "remove"
            }
            _ if at < lines.len() => {
                lines[at] = self.line(path);
                "replace"
            }
            _ => "nothing",
        }
    }
}

#[derive(Default, Debug)]
struct Seen {
    edges: usize,
    partial: usize,
    whole: usize,
}

/// The modules every story starts with, so that paths lead somewhere.
fn mods(path: &str) -> &'static [&'static str] {
    match path {
        "src/lib.rs" => &["pub mod a;\n", "pub mod c;\n", "pub mod b;\n"],
        "src/a.rs" => &["pub mod b;\n"],
        "src/c/mod.rs" => &["pub mod d;\n"],
        "other/src/lib.rs" => &["pub mod a;\n"],
        _ => &[],
    }
}

fn story(seed: u64, steps: usize) -> Result<Seen, String> {
    let mut g = Gen { r: Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1), rare: seed % 2 == 1 };
    for _ in 0..8 {
        g.r.below(2);
    }
    let mut seen = Seen::default();
    let repo = TestRepo::new();
    let mut files: Vec<Vec<String>> = Vec::new();
    for p in FILES {
        let mut v: Vec<String> = mods(p).iter().map(|m| m.to_string()).collect();
        v.extend((0..6 + g.r.below(8)).map(|_| g.line(p)));
        repo.write(p, &v.concat());
        files.push(v);
    }
    for m in MANIFESTS {
        repo.write(m, &g.manifest(m));
    }
    repo.commit("start");
    let mine = Opts { extractors: Extractors::default(), ..repo.opts() };
    let full = Opts { db: Some(repo.root().join(".git/full.db")), ..mine.clone() };
    run_cmd(&mine, &Cmd::Index { full: true }).unwrap();
    let mut log = Vec::new();
    for step in 0..steps {
        let i = g.r.below(FILES.len());
        let p = FILES[i];
        if g.r.one_in(12) {
            let m = g.r.pick(MANIFESTS);
            // The time is what tells an edit of the same size.
            std::thread::sleep(std::time::Duration::from_millis(20));
            repo.write(m, &g.manifest(m));
            log.push(format!("step {step}: edit {m}"));
        } else if g.r.one_in(10) {
            let there = repo.root().join(p).exists();
            if there {
                repo.remove(p);
            } else {
                repo.write(p, &files[i].concat());
            }
            log.push(format!("step {step}: {} {p}", if there { "delete" } else { "restore" }));
        } else {
            let what = g.edit(p, &mut files[i]);
            repo.write(p, &files[i].concat());
            log.push(format!("step {step}: {what} {p}"));
        }
        // The gate, not `update`: it must notice by itself.
        let rep = run_cmd(&mine, &Cmd::Update).map_err(|e| format!("seed {seed} step {step}: update failed: {e:?}"))?;
        let in_parts = rep["resolve"]["partial_files"].as_u64().unwrap() > 0;
        if in_parts {
            seen.partial += 1;
        } else if rep["resolve"]["imports_total"].as_u64().unwrap() > 0 {
            seen.whole += 1;
        }
        run_cmd(&full, &Cmd::Index { full: true }).unwrap();
        let (a, b) = (dump(&repo.db()), dump(full.db.as_ref().unwrap()));
        if a != b {
            let only = |x: &[String], y: &[String], tag: &str| {
                let y: std::collections::HashSet<&String> = y.iter().collect();
                x.iter().filter(|l| !y.contains(l)).take(6).map(|l| format!("  {tag} {l}\n")).collect::<String>()
            };
            let there = FILES.iter().zip(&files).filter(|(p, _)| repo.root().join(p).exists());
            let src: String = there.map(|(p, f)| format!("--- {p}\n{}", f.concat())).collect();
            let mode = if in_parts { "in parts" } else { "whole graph" };
            let (x, y) = (only(&a, &b, "update only:"), only(&b, &a, "full only:  "));
            return Err(format!("seed {seed} ({mode}): {}\n{x}{y}{src}", log.join("\n  ")));
        }
    }
    seen.edges = dump(&repo.db()).iter().filter(|l| l.starts_with("edge") && !l.contains(" imports ")).count();
    Ok(seen)
}

#[test]
fn update_leaves_the_graph_of_a_full_index_of_rust() {
    let env = |k: &str, d: u64| std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d);
    let (first, seeds, steps) = (env("AIGRAPH_SEED", 1), env("AIGRAPH_SEEDS", 24), env("AIGRAPH_STEPS", 12) as usize);
    let out: Vec<Result<Seen, String>> = (first..first + seeds).into_par_iter().map(|s| story(s, steps)).collect();
    let bad: Vec<&String> = out.iter().filter_map(|r| r.as_ref().err()).collect();
    if !bad.is_empty() {
        panic!("{} of {seeds} stories differ; the first:\n{}", bad.len(), bad[0]);
    }
    let sum = |f: fn(&Seen) -> usize| out.iter().filter_map(|r| r.as_ref().ok()).map(f).sum::<usize>();
    let (edges, partial, whole) = (sum(|s| s.edges), sum(|s| s.partial), sum(|s| s.whole));
    println!("{seeds} stories of {steps} edits: {edges} edges, {partial} updates in parts, {whole} with the whole graph");
    assert!(partial > 2 * seeds as usize && whole > seeds as usize, "one path went untested: {partial} in parts, {whole} whole");
    assert!(edges > 40 * seeds as usize, "only {edges} edges in {seeds} repos: the generator links nothing");
}

/// Update in parts against a full index, after one edit that must change an edge.
fn same_after(files: &[(&str, &str)], path: &str, text: &str) {
    let r = TestRepo::new();
    for (p, t) in files {
        r.write(p, t);
    }
    r.commit("start");
    let mine = Opts { extractors: Extractors::default(), ..r.opts() };
    let full = Opts { db: Some(r.root().join(".git/full.db")), ..mine.clone() };
    run_cmd(&mine, &Cmd::Index { full: true }).unwrap();
    let edges = |v: &[String]| v.iter().filter(|l| l.starts_with("edge") && !l.contains(" imports ")).cloned().collect::<Vec<_>>();
    let before = edges(&dump(&r.db()));
    r.write(path, text);
    let rep = run_cmd(&mine, &Cmd::Update).unwrap();
    assert!(rep["resolve"]["partial_files"].as_u64().unwrap() > 0, "resolved whole: it proves nothing");
    run_cmd(&full, &Cmd::Index { full: true }).unwrap();
    let want = dump(full.db.as_ref().unwrap());
    assert_ne!(before, edges(&want), "the edit changes no edge: it proves nothing");
    assert_eq!(dump(&r.db()), want);
}

const LIB: (&str, &str) = ("src/lib.rs", "mod x;\nmod y;\nmod pass;\nmod more;\nmod user;\n");
const Y: (&str, &str) = ("src/y.rs", "pub struct K;\nimpl K { pub fn m(&self) {} }\n");

#[test]
fn an_impl_whose_type_is_another_now_takes_its_methods_along() {
    let files = [
        LIB,
        Y,
        ("src/x.rs", "pub struct K;\nimpl K { fn here(&self) { self.far(); } }\n"),
        ("src/pass.rs", "pub use crate::x::K;\n"),
        ("src/more.rs", "use crate::pass::K;\nimpl K { pub fn far(&self) {} }\n"),
        ("src/user.rs", ""),
    ];
    same_after(&files, "src/pass.rs", "pub use crate::y::K;\n");
}

#[test]
fn a_type_seen_through_a_glob_is_another_now() {
    let files = [
        LIB,
        Y,
        ("src/x.rs", "pub struct K;\nimpl crate::more::Tr for K {}\n"),
        ("src/pass.rs", "pub use crate::x::K;\n"),
        ("src/more.rs", "pub trait Tr { fn given(&self) {} }\npub trait Us { fn given(&self) {} }\n"),
        ("src/user.rs", "use crate::pass::*;\nfn go(k: &K) { k.given(); }\n"),
    ];
    same_after(&files, "src/pass.rs", "pub use crate::y::K;\n");
}

/// A value of unknown type goes to the only method of a name it can call, and what it can call
/// depends on `pub`.
#[test]
fn a_method_becomes_public_or_private() {
    let files = |k: &'static str| {
        [("src/lib.rs", "mod a;\nmod b;\n"), ("src/a.rs", k), ("src/b.rs", "fn go() { y().zap(); }\nfn y() {}\n")]
    };
    let private = "pub struct K;\nimpl K { fn zap(&self) {} }\n";
    for public in ["pub struct K;\nimpl K { pub fn zap(&self) {} }\n", "pub struct K;\nimpl K { pub(crate) fn zap(&self) {} }\n"] {
        same_after(&files(private), "src/a.rs", public);
        same_after(&files(public), "src/a.rs", private);
    }
}

/// A `use` that moves from one scope of a file to another.
#[test]
fn a_use_moves_to_another_scope() {
    let file = |u: &str, w: &str| format!("mod u {{ {u} fn p() {{ open(); }} }}\nmod w {{ {w} fn q() {{ open(); }} }}\n");
    let (here, there) = (file("use crate::y::open;", ""), file("", "use crate::y::open;"));
    let files = [LIB, ("src/y.rs", "pub fn open() {}\n"), ("src/user.rs", here.as_str())];
    same_after(&files, "src/user.rs", &there);
}

/// What `use super::*` shows inside a file comes from another one.
#[test]
fn an_inline_module_sees_an_import_change() {
    let files = [
        LIB,
        Y,
        ("src/x.rs", "pub struct K;\nimpl K { pub fn m(&self) {} }\n"),
        ("src/pass.rs", "pub use crate::x::K;\n"),
        ("src/user.rs", "use crate::pass::K;\nmod tests { use super::*; fn go(k: K) { k.m(); } }\nmod one { use super::K; fn go(k: K) { k.m(); } }\n"),
    ];
    same_after(&files, "src/pass.rs", "pub use crate::y::K;\n");
}

/// A name is the only one among those of its own language.
#[test]
fn a_python_name_becomes_the_only_one_though_rust_has_it() {
    let one = "class A:\n    def both(self): pass\n";
    let files = [
        ("src/lib.rs", "pub struct R;\nimpl R { pub fn both(&self) {} }\n"),
        ("a.py", one),
        ("b.py", one),
        ("user.py", "def go(v):\n    v.both()\n"),
    ];
    same_after(&files, "b.py", "class A:\n    def other(self): pass\n");
}
