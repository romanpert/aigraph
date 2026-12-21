//! `update` must leave the same graph as `index --full`, whatever was edited. Random repos of
//! few names (so that everything collides), random edits, both graphs compared after each one.
//! A failure prints the seed, the step, the edit and the lines that differ.
mod engine_support;
use aigraph::cli::{run_cmd, Cmd};
use aigraph::fresh::Opts;
use engine_support::*;
use rayon::prelude::*;
use std::path::Path;

/// xorshift: the same cases on every machine.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        ((self.next() >> 16) % n as u64) as usize
    }
    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }
    fn pick<'a>(&mut self, v: &[&'a str]) -> &'a str {
        v[self.below(v.len())]
    }
}

const PY: &[&str] = &["pkg/__init__.py", "pkg/a.py", "pkg/b.py", "pkg/c.py", "pkg/sub/__init__.py", "pkg/sub/d.py", "main.py", "other/a.py", "other/x.py", "pkg/sub/x.py", "tests/test_t.py"];
const TS: &[&str] = &["web/index.ts", "web/t.test.ts", "web/a.ts", "web/b.tsx", "web/c.ts", "web/x/a.ts", "web/x/b.ts", "web/a.js"];
const CLASSES: &[&str] = &["K", "L", "M"];
const FUNCS: &[&str] = &["f", "g", "h", "_p"];
const LOCALS: &[&str] = &["K", "L", "f", "g", "x", "y", "a", "b"];
const PY_MODULES: &[&str] = &["pkg", "pkg.a", "pkg.b", "pkg.c", "pkg.sub", "pkg.sub.d", "main", "json", "a", "x", "sub.x", "other.a", "pkg.sub.x"];
const TS_MODULES: &[&str] = &["./index", "./a", "./b", "./c", "react", "./x/a", "./x/b", "../a", "@/a", "@/x/b", "~a", "./a.js"];
const RECEIVERS: &[&str] = &["self", "a", "b", "x", "K", "L", "a.K", "x.L", "b.a", "pkg.a", "pkg.sub.d", "x.K.L"];

/// One line of a file: a fact without its own line number, so that padding can move it.
#[derive(Clone, Debug)]
enum Line {
    Pad,
    Fact(String),
}

/// The same fact with rarer names: a name shared by everything hides an edge left behind.
fn rarer(r: &mut Rng, f: String) -> String {
    let mut out = String::new();
    for (i, w) in f.split(' ').enumerate() {
        if i > 0 {
            out.push(' ');
        }
        let (key, val) = w.split_once('=').map_or(("", w), |(k, v)| (&w[..k.len() + 1], v));
        let named = matches!(key, "" | "from=" | "recv=" | "bases=" | "imported=");
        let short = |p: &str| CLASSES.contains(&p) || FUNCS.contains(&p) || matches!(p, "x" | "y");
        if !named || !val.split(['.', ',']).any(short) {
            out.push_str(w);
            continue;
        }
        out.push_str(key);
        for part in val.split_inclusive(['.', ',']) {
            let bare = part.trim_end_matches(['.', ',']);
            out.push_str(bare);
            if short(bare) && !r.one_in(3) {
                out.push_str(r.pick(&["1", "2", "3"]));
            }
            out.push_str(&part[bare.len()..]);
        }
    }
    out
}

fn fact(r: &mut Rng, path: &str, rare: bool) -> String {
    let f = common(r, path);
    if rare {
        rarer(r, f)
    } else {
        f
    }
}

fn common(r: &mut Rng, path: &str) -> String {
    let py = path.ends_with(".py");
    match r.below(20) {
        0 | 1 => {
            let bases = match r.below(4) {
                0 => String::new(),
                1 => format!(" bases={}", r.pick(CLASSES)),
                2 => format!(" bases={},{}", r.pick(CLASSES), r.pick(&["a.K", "x.L", "x", "y"])),
                _ => format!(" bases={}", r.pick(&["a.K", "b.L", "x", "y", "x.K", "Enum", "enum.Enum"])),
            };
            format!("def class {} # #{bases}{}", r.pick(CLASSES), if r.one_in(2) { " exported" } else { "" })
        }
        2 => format!("def method {}.{} # #", r.pick(CLASSES), r.pick(FUNCS)),
        3 => match r.below(4) {
            // Inside a function: its class, then a method of that class.
            0 => format!("def {} f.{} # #", r.pick(&["class", "function"]), r.pick(CLASSES)),
            1 => format!("def method f.{}.{} # #", r.pick(CLASSES), r.pick(FUNCS)),
            2 => "def class f # #".to_string(),
            _ => format!("def class {}.{} # #", r.pick(CLASSES), r.pick(CLASSES)),
        },
        4 => format!("def function {} # #{}", r.pick(FUNCS), if r.one_in(2) { " exported" } else { "" }),
        5..=8 => {
            let module = r.pick(if py { PY_MODULES } else { TS_MODULES });
            let re = if r.one_in(2) { " reexport" } else { "" };
            match r.below(6) {
                0 => format!("import * {module} imported=* line=#{re}"),
                1 if py => format!("import {module} {module} line=#"),
                1 => format!("import {} {module} imported=default line=#{re}", r.pick(LOCALS)),
                2 if py => format!("import {} {module} line=#", r.pick(&["a", "b", "x"])),
                2 => format!("import {} {module} imported=* line=#", r.pick(&["a", "b", "x"])),
                3 if py => format!("import {0} {1} imported={0} level={2} line=#", r.pick(&["a", "b", "c", "x"]), r.pick(&["-", "-", "sub", "a"]), 1 + r.below(2)),
                _ => format!("import {} {module} imported={} line=#{re}", r.pick(LOCALS), r.pick(LOCALS)),
            }
        }
        9 | 10 => format!("ref call {} #{}", r.pick(FUNCS), from(r)),
        11 => format!("ref instantiate {} #{}", r.pick(CLASSES), from(r)),
        12 => format!("ref call {} # recv={}{}", r.pick(FUNCS), r.pick(RECEIVERS), from(r)),
        13 if py => match r.below(3) {
            0 => format!("router {} prefix=/{}", r.pick(&["r", "s"]), r.pick(&["p", "q"])),
            1 => format!("router {} into={} prefix=/{}", r.pick(&["r", "a.r", "b.s"]), r.pick(&["r", "s"]), r.pick(&["p", "q"])),
            _ => format!("route serve {} /{} router={}{} line=#", r.pick(&["GET", "GET", "WS", "ANY"]), r.pick(&["u", "v", "u/{id}"]), r.pick(&["r", "s"]), from(r)),
        },
        13 => format!("route call {} /{}{} line=#", r.pick(&["GET", "GET", "WS", "ANY"]), r.pick(&["u", "p/u", "q/v", "p/q/u", "u/7"]), from(r)),
        14 => format!("all {} {}", r.pick(LOCALS), r.pick(FUNCS)),
        // Enum reads: what is read is an enum by its kind or by its base.
        16 => format!("ref member {} #{}{}", r.pick(CLASSES), r.pick(&["", "", " recv=a", " recv=x", " recv=pkg.a", " recv=a.K"]), from(r)),
        17 => format!("def enum {} # #{}", r.pick(CLASSES), if r.one_in(2) { " exported" } else { "" }),
        // A key of an object literal: found through its object, not by its name.
        18 => format!("def variable {} # #", r.pick(&["O", "P"])),
        19 => format!("def method {}.{} # #", r.pick(&["O", "P"]), r.pick(FUNCS)),
        _ => format!("ref reference {} # recv={}", r.pick(&["K", "L", "f"]), r.pick(RECEIVERS)),
    }
}

fn from(r: &mut Rng) -> String {
    match r.below(4) {
        0 => String::new(),
        1 => format!(" from={}", r.pick(FUNCS)),
        _ => format!(" from={}.{}", r.pick(CLASSES), r.pick(FUNCS)),
    }
}

fn text(lines: &[Line]) -> String {
    let mut out = String::new();
    for (i, l) in lines.iter().enumerate() {
        match l {
            Line::Pad => out.push_str("~\n"),
            Line::Fact(f) => {
                let n = (i + 1).to_string();
                out.push_str(&f.replace('#', &n));
                out.push('\n');
            }
        }
    }
    out
}

/// Symbols before what names them: the fake extractor finds a parent among those already read.
fn order(lines: &mut [Line]) {
    let rank = |l: &Line| match l {
        Line::Fact(f) if f.starts_with("def variable") => 0,
        Line::Fact(f) if f.starts_with("def class") && !f.contains('.') => 0,
        Line::Fact(f) if f.starts_with("def class") && !f.split(' ').nth(2).unwrap().contains('.') => 0,
        Line::Fact(f) if f.starts_with("def") => 1,
        _ => 2,
    };
    lines.sort_by_key(rank);
}

fn edit(r: &mut Rng, path: &str, lines: &mut Vec<Line>, rare: bool) -> &'static str {
    let at = r.below(lines.len() + 1);
    let some = |r: &mut Rng, n: usize| r.below(n.max(1));
    match r.below(8) {
        0 | 1 => {
            lines.insert(at, Line::Pad);
            "pad"
        }
        2 | 3 => {
            let f = fact(r, path, rare);
            let i = if f.starts_with("def class") || f.starts_with("def variable") { 0 } else { lines.len() };
            lines.insert(i, Line::Fact(f));
            "add"
        }
        4 | 5 if !lines.is_empty() => {
            let i = some(r, lines.len());
            lines.remove(i);
            "remove"
        }
        6 if !lines.is_empty() => {
            let i = some(r, lines.len());
            lines[i] = Line::Fact(fact(r, path, rare));
            order(lines);
            "replace"
        }
        _ => {
            lines.retain(|l| matches!(l, Line::Fact(_)));
            "unpad"
        }
    }
}

/// Everything resolution writes, by path and name.
fn dump(db: &Path) -> Vec<String> {
    let c = rusqlite::Connection::open(db).unwrap();
    let mut out: Vec<String> = Vec::new();
    for sql in [
        "SELECT 'edge '||sf.path||':'||s.qualname||'@'||s.id||' '||e.kind||' '||df.path||':'||d.qualname||'@'||d.id||' '||e.confidence||' '||e.line||' '||ef.path||' '||(e.ref_id IS NOT NULL)
         FROM edges e LEFT JOIN symbols s ON s.id=e.src_id LEFT JOIN files sf ON sf.id=s.file_id
         LEFT JOIN symbols d ON d.id=e.dst_id LEFT JOIN files df ON df.id=d.file_id LEFT JOIN files ef ON ef.id=e.file_id",
        "SELECT 'import '||f.path||' '||i.line||' '||i.local||' '||i.module||' '||COALESCE(i.imported,'-')||' -> '||COALESCE(t.path,'-')||' '||COALESCE(i.target_symbol_id,'-')
         FROM imports i JOIN files f ON f.id=i.file_id LEFT JOIN files t ON t.id=i.target_file_id",
        "SELECT 'symbol '||f.path||' '||s.id||' '||s.kind||' '||s.qualname||' '||s.start_line||' '||s.end_line||' '||COALESCE(s.parent_id,'-')||' '||s.signature||' '||s.exported||' '||s.bases
         FROM symbols s JOIN files f ON f.id=s.file_id",
        "SELECT 'ref '||f.path||' '||r.line||' '||r.kind||' '||r.name||' '||COALESCE(r.receiver,'-')||' '||r.from_symbol_id||' '||(SELECT COUNT(*) FROM edges e WHERE e.ref_id=r.id)
         FROM refs r JOIN files f ON f.id=r.file_id",
        "SELECT 'route '||f.path||' '||r.line||' '||r.side||' '||r.method||' '||r.path_raw||' '||r.symbol_id||' '||r.truncated||' '||COALESCE(p.path_norm,'-')
         FROM routes r JOIN files f ON f.id=r.file_id LEFT JOIN route_paths p ON p.route_id=r.id",
        "SELECT 'router '||f.path||' '||r.router||' '||COALESCE(r.included_into,'-')||' '||COALESCE(r.prefix,'-') FROM routers r JOIN files f ON f.id=r.file_id",
        "SELECT 'fts '||s.id FROM symbols_fts x JOIN symbols s ON s.id=x.rowid",
        "SELECT 'count '||key||' '||value FROM meta WHERE key LIKE 'count_%' OR key IN ('dirty_fingerprint','head_commit')",
    ] {
        let mut st = c.prepare(sql).unwrap();
        out.extend(st.query_map([], |x| x.get::<_, Option<String>>(0)).unwrap().map(|x| x.unwrap().unwrap_or_else(|| format!("NULL in {sql}"))));
    }
    out.sort();
    out
}

#[derive(Default, Debug)]
struct Seen {
    edges: usize,
    /// Updates resolved in parts, and with the whole graph.
    partial: usize,
    whole: usize,
    /// In parts, with files that came or went.
    moved: usize,
    /// Reads of enum members that ended with an edge.
    members: usize,
}

/// One random repo and `steps` edits. `Err` says what differed first.
fn story(seed: u64, steps: usize) -> Result<Seen, String> {
    let mut seen = Seen::default();
    let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    for _ in 0..8 {
        r.next();
    }
    let rare = seed % 2 == 1;
    let repo = TestRepo::new();
    let paths: Vec<&str> = PY.iter().chain(TS).copied().collect();
    let mut files: Vec<Vec<Line>> = paths
        .iter()
        .map(|p| {
            let mut v: Vec<Line> = (0..14 + r.below(16)).map(|_| if r.one_in(5) { Line::Pad } else { Line::Fact(fact(&mut r, p, rare)) }).collect();
            order(&mut v);
            v
        })
        .collect();
    for (p, f) in paths.iter().zip(&files) {
        repo.write(p, &text(f));
    }
    repo.write("web/tsconfig.json", r#"{"compilerOptions": {"baseUrl": ".", "paths": {"@/*": ["./*"], "~a": ["./x/a.ts"]}}}"#);
    // One story in three is mostly files that come and go.
    let churn = if seed % 3 == 0 { 2 } else { 10 };
    repo.commit("start");
    repo.index();
    let full = Opts { db: Some(repo.root().join(".git/full.db")), ..repo.opts() };
    let mut log = Vec::new();
    for step in 0..steps {
        let mut came_or_went = false;
        for _ in 0..1 + r.below(4) / 3 {
            let i = r.below(paths.len());
            if r.one_in(churn) {
                came_or_went = true;
                let there = repo.root().join(paths[i]).exists();
                if there {
                    repo.remove(paths[i]);
                } else {
                    repo.write(paths[i], &text(&files[i]));
                }
                log.push(format!("step {step}: {} {}", if there { "delete" } else { "restore" }, paths[i]));
                continue;
            }
            let what = edit(&mut r, paths[i], &mut files[i], rare);
            repo.write(paths[i], &text(&files[i]));
            log.push(format!("step {step}: {what} {}", paths[i]));
        }
        let rep = repo.run(Cmd::Update).map_err(|e| format!("seed {seed} step {step}: update failed: {e:?}"))?;
        if rep["resolve"]["partial_files"].as_u64().unwrap() > 0 {
            seen.partial += 1;
            seen.moved += usize::from(came_or_went);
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
            let src: String = paths.iter().zip(&files).filter(|(p, _)| repo.root().join(p).exists()).map(|(p, f)| format!("--- {p}\n{}", text(f))).collect();
            let mode = if rep["resolve"]["partial_files"].as_u64().unwrap() > 0 { "in parts" } else { "whole graph" };
            return Err(format!("seed {seed} ({mode}): {}\n{}{}{src}", log.join("\n  "), only(&a, &b, "update only:"), only(&b, &a, "full only:  ")));
        }
    }
    let last = dump(&repo.db());
    seen.edges = last.iter().filter(|l| l.starts_with("edge")).count();
    seen.members = last.iter().filter(|l| l.starts_with("ref ") && l.contains(" member ") && l.ends_with(" 1")).count();
    Ok(seen)
}

#[test]
fn update_leaves_the_graph_of_a_full_index() {
    let env = |k: &str, d: u64| std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d);
    let (first, seeds, steps) = (env("AIGRAPH_SEED", 1), env("AIGRAPH_SEEDS", 24), env("AIGRAPH_STEPS", 12) as usize);
    let out: Vec<Result<Seen, String>> = (first..first + seeds).into_par_iter().map(|s| story(s, steps)).collect();
    let bad: Vec<&String> = out.iter().filter_map(|r| r.as_ref().err()).collect();
    if !bad.is_empty() {
        panic!("{} of {seeds} stories differ; the first:\n{}", bad.len(), bad[0]);
    }
    let sum = |f: fn(&Seen) -> usize| out.iter().filter_map(|r| r.as_ref().ok()).map(f).sum::<usize>();
    let (edges, partial, whole, moved) = (sum(|s| s.edges), sum(|s| s.partial), sum(|s| s.whole), sum(|s| s.moved));
    let members = sum(|s| s.members);
    println!("{seeds} stories of {steps} edits: {members} reads of enum members linked, {edges} edges, {partial} updates in parts ({moved} with files that came or went), {whole} with the whole graph");
    assert!(partial > 2 * seeds as usize && moved > seeds as usize / 2 && whole > seeds as usize, "one path went untested: {partial} in parts, {whole} whole");
    assert!(members > seeds as usize / 2, "only {members} enum reads linked in {seeds} repos: the generator does not test them");
    assert!(edges > 40 * seeds as usize, "only {edges} edges in {seeds} repos: the generator links nothing");
}

/// Update against a full index after writing `edits`, one after another.
fn same_after(files: &[(&str, &str)], edits: &[(&str, &str)]) {
    let r = TestRepo::new();
    for (p, t) in files {
        r.write(p, t);
    }
    r.commit("start");
    r.index();
    let full = Opts { db: Some(r.root().join(".git/full.db")), ..r.opts() };
    for (p, t) in edits {
        let before = dump(&r.db());
        r.write(p, t);
        r.run(Cmd::Update).unwrap();
        run_cmd(&full, &Cmd::Index { full: true }).unwrap();
        let want = dump(full.db.as_ref().unwrap());
        let resolved = |v: &[String]| v.iter().filter(|l| l.starts_with("edge")).cloned().collect::<Vec<_>>();
        assert_ne!(resolved(&before), resolved(&want), "the edit to {p} changes no edge: it proves nothing");
        assert_eq!(dump(&r.db()), want, "after the edit to {p}");
    }
}

const TWO_X: [(&str, &str); 2] = [
    ("a.py", "def class X 1 9\ndef method X.foo 2 3\n"),
    ("b.py", "def class X 1 9\ndef method X.foo 2 3\n"),
];

#[test]
fn a_method_found_through_a_base_two_files_away_follows_that_base() {
    let child = "import Base c imported=Base line=1\ndef class C 2 9 bases=Base\ndef method C.m 3 9\nref call foo 4 from=C.m recv=self\n";
    let base = |m: &str| format!("import X {m} imported=X line=1\ndef class Base 2 3 bases=X\n");
    same_after(&[TWO_X[0], TWO_X[1], ("c.py", &base("a")), ("d.py", child)], &[("c.py", &base("b")), ("c.py", &base("a"))]);
}

#[test]
fn a_new_file_is_what_the_head_of_a_dotted_import_means() {
    let defs = [("y.py", "def function f 1 2\n"), ("z.py", "def function f 1 2\n")];
    let user = ("d.py", "import x.k x.k line=1\ndef function u 2 9\nref call f 3 from=u recv=x\n");
    same_after(&[defs[0], defs[1], user], &[("x.py", "import f y imported=f line=1\n")]);
}

#[test]
fn a_star_import_follows_the_list_of_what_it_brings() {
    let user = "import * a imported=* line=1\nref call _f 3\nref call g 4\n";
    let defs = "def function _f 1 2\ndef function g 4 5\ndef function X._f 7 8\n";
    let list = |names: &str| format!("{defs}all {names}\n");
    let files = [("a.py", &*list("g")), ("b.py", "def function _f 1 2\ndef function g 1 2\n"), ("d.py", user)];
    same_after(&files, &[("a.py", &list("_f g")), ("a.py", &list("_f"))]);
}

#[test]
fn a_name_in_the_middle_of_a_receiver_follows_what_it_names() {
    let user = "import c c line=1\ndef function u 2 9\nref call foo 3 from=u recv=c.X\n";
    let pass = |m: &str| format!("import X {m} imported=X line=1\n");
    same_after(&[TWO_X[0], TWO_X[1], ("c.py", &pass("a")), ("d.py", user)], &[("c.py", &pass("b")), ("c.py", &pass("a"))]);
}

#[test]
fn a_class_that_becomes_an_enum_is_read_by_what_reads_a_member_of_it() {
    let user = "import Color a imported=Color line=1\ndef function u 2 9\nref member Color 3 from=u\n";
    let class = |def: &str| format!("{def}\n");
    let files = [("a.py", &*class("def class Color 1 9")), ("d.py", user), ("e.ts", "def class Color 1 2\n")];
    same_after(&files, &[("a.py", &class("def class Color 1 9 bases=Enum")), ("a.py", &class("def class Color 1 9")), ("a.py", &class("def enum Color 1 9"))]);
}

#[test]
fn an_enum_that_moves_between_files_is_followed_by_the_reads_of_its_members() {
    let user = "import Color a imported=Color line=1\ndef function u 2 9\nref member Color 3 from=u\n";
    let pass = |m: &str| format!("import Color {m} imported=Color line=1\n");
    let enum_ = "def class Color 1 9 bases=Enum exported\n";
    same_after(&[("a.py", enum_), ("b.py", enum_), ("c.py", &pass("a")), ("d.py", &user.replace("import Color a", "import Color c"))], &[("c.py", &pass("b")), ("c.py", &pass("a"))]);
}

#[test]
fn a_key_of_an_object_does_not_make_a_method_name_ambiguous() {
    let user = "def function u 2 9\nref call g 3 from=u recv=x\n";
    let holder = |kind: &str| format!("def {kind} P 1 9\ndef method P.g 2 3\n");
    let files = [("a.py", "def class K 1 9\ndef method K.g 2 3\n"), ("d.py", user), ("p.py", &*holder("class"))];
    same_after(&files, &[("p.py", &holder("variable")), ("p.py", &holder("class"))]);
}
