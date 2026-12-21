//! Run every extractor over a repo, read-only, and time it.
//!
//! cargo run --release --example scan -- <repo> [--dump <repo-relative file>] [--errors]
//!
//! Prints files and facts per language, files/s single-threaded and with rayon, and the
//! files with parse errors. Exits non-zero if nothing was scanned (the instrument must
//! have looked at something).

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Instant;

use aigraph::extract::{dump, for_lang};
use aigraph::model::{FileFacts, Lang, RouteSide, SymbolKind};
use rayon::prelude::*;

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// files, bytes, seconds, symbols, refs, imports, routes
type PerLang = (usize, usize, f64, usize, usize, usize, usize);

struct Src {
    rel: String,
    lang: Lang,
    bytes: Vec<u8>,
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let root = args.get(1).expect("usage: scan <repo> [--dump <file>] [--errors]");
    let root = Path::new(root);
    if let Some(i) = args.iter().position(|a| a == "--dump") {
        let rel = &args[i + 1];
        let bytes = std::fs::read(root.join(rel)).expect("read");
        let lang = Lang::from_path(rel).expect("indexed language");
        print!("{}", dump(&for_lang(lang).unwrap().extract(rel, &bytes)));
        return;
    }
    let show_errors = args.iter().any(|a| a == "--errors");
    let parse_only = args.iter().any(|a| a == "--parse-only");

    let t0 = Instant::now();
    let mut files = Vec::new();
    for e in ignore::WalkBuilder::new(root).hidden(false).build().flatten() {
        if !e.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let rel = e.path().strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
        if rel.starts_with(".git/") {
            continue;
        }
        if let Some(lang) = Lang::from_path(&rel) {
            let bytes = std::fs::read(e.path()).unwrap_or_default();
            files.push(Src { rel, lang, bytes });
        }
    }
    let walk_ms = t0.elapsed().as_millis();
    assert!(!files.is_empty(), "no indexed files under {}", root.display());

    if parse_only {
        let mut per: BTreeMap<&str, (usize, f64)> = BTreeMap::new();
        for f in &files {
            let t = Instant::now();
            let tree = aigraph::extract::common::parse(f.lang, &f.bytes);
            if args.iter().any(|a| a == "--walk") {
                if let Some(tree) = &tree {
                    let mut c = tree.walk();
                    let mut n = 0usize;
                    'outer: loop {
                        n += c.node().kind().len();
                        if c.goto_first_child() { continue; }
                        loop {
                            if c.goto_next_sibling() { break; }
                            if !c.goto_parent() { break 'outer; }
                        }
                    }
                    std::hint::black_box(n);
                }
            }
            let dt = t.elapsed().as_secs_f64();
            drop(tree);
            let e = per.entry(f.lang.as_str()).or_default();
            e.0 += 1;
            e.1 += dt;
        }
        for (lang, (n, dt)) in &per {
            println!("parse-only {lang:<11} {n:>6} files {:>8.0} ms {:>8.0} files/s", dt * 1e3, *n as f64 / dt);
        }
        return;
    }

    if let Some(i) = args.iter().position(|a| a == "--counts") {
        use std::io::Write;
        let mut out = std::io::BufWriter::new(std::fs::File::create(&args[i + 1]).unwrap());
        for f in &files {
            let x = for_lang(f.lang).unwrap().extract(&f.rel, &f.bytes);
            let k = |ks: &[SymbolKind]| x.symbols.iter().filter(|s| ks.contains(&s.kind)).count();
            let serve = x.routes.iter().filter(|r| r.side == RouteSide::Serve).count();
            writeln!(
                out,
                "{}\t{}\t{}\t{}\t{}\t{serve}\t{}",
                f.rel,
                f.lang.as_str(),
                k(&[SymbolKind::Function, SymbolKind::Method, SymbolKind::Component]),
                k(&[SymbolKind::Class]),
                x.imports.len(),
                x.errors.len()
            )
            .unwrap();
        }
        return;
    }
    if args.iter().any(|a| a == "--query-bench") {
        query_bench(&files);
        return;
    }

    // Single thread, per language.
    let mut per: BTreeMap<&str, PerLang> = BTreeMap::new();
    let mut all_facts: Vec<(usize, FileFacts)> = Vec::with_capacity(files.len());
    for (i, f) in files.iter().enumerate() {
        // Best of 3 per file: the machine is shared, the minimum is the code's cost.
        let ex = for_lang(f.lang).unwrap();
        let mut dt = f64::MAX;
        let mut facts = FileFacts::default();
        for _ in 0..3 {
            let t = Instant::now();
            facts = ex.extract(&f.rel, &f.bytes);
            dt = dt.min(t.elapsed().as_secs_f64());
        }
        let e = per.entry(f.lang.as_str()).or_default();
        e.0 += 1;
        e.1 += f.bytes.len();
        e.2 += dt;
        e.3 += facts.symbols.len();
        e.4 += facts.refs.len();
        e.5 += facts.imports.len();
        e.6 += facts.routes.len();
        all_facts.push((i, facts));
    }
    println!("walk+read: {} files in {walk_ms} ms", files.len());
    println!("{:<11} {:>6} {:>8} {:>9} {:>8} {:>8} {:>8} {:>7}", "lang", "files", "MB", "files/s", "symbols", "refs", "imports", "routes");
    let mut single = 0.0;
    for (lang, (n, b, dt, s, r, im, ro)) in &per {
        single += dt;
        println!(
            "{lang:<11} {n:>6} {:>8.1} {:>9.0} {s:>8} {r:>8} {im:>8} {ro:>7}",
            *b as f64 / 1e6,
            *n as f64 / dt
        );
    }
    println!("single thread total: {:.0} ms ({:.0} files/s)", single * 1e3, files.len() as f64 / single);

    // Rayon, all languages mixed (best of 3).
    let mut best = f64::MAX;
    let mut total_syms = 0;
    for _ in 0..3 {
        let t = Instant::now();
        total_syms = files
            .par_iter()
            .map(|f| for_lang(f.lang).unwrap().extract(&f.rel, &f.bytes).symbols.len())
            .sum::<usize>();
        best = best.min(t.elapsed().as_secs_f64());
    }
    println!(
        "rayon ({} threads): {:.0} ms ({:.0} files/s), symbols {total_syms}",
        rayon::current_num_threads(),
        best * 1e3,
        files.len() as f64 / best
    );

    let routes: usize = all_facts.iter().map(|(_, f)| f.routes.len()).sum();
    let routers: usize = all_facts.iter().map(|(_, f)| f.routers.len()).sum();
    let tests = all_facts.iter().filter(|(_, f)| f.is_test).count();
    println!("routes {routes}, routers {routers}, test files {tests}");
    let with_err: Vec<_> = all_facts.iter().filter(|(_, f)| !f.errors.is_empty()).collect();
    println!("files with parse errors: {}", with_err.len());
    for (i, f) in &with_err {
        if show_errors || with_err.len() <= 40 {
            let (l, m) = &f.errors[0];
            println!("  {}:{l} {m} ({} errors)", files[*i].rel, f.errors.len());
        }
    }
    assert!(total_syms > 0, "no symbols extracted");
}

/// Walk vs tree-sitter `Query` on the same trees: the query only captures defs, calls and
/// imports (less than the walk extracts), so a win for the walk is a clear win.
fn query_bench(files: &[Src]) {
    use tree_sitter::{Query, QueryCursor, StreamingIterator};
    let py = Query::new(
        &aigraph::extract::common::language(Lang::Python),
        "(function_definition name: (identifier) @f) (class_definition name: (identifier) @c)
         (call function: [(identifier) (attribute)] @call) (import_from_statement) @imp (import_statement) @imp",
    )
    .unwrap();
    let ts = Query::new(
        &aigraph::extract::common::language(Lang::Tsx),
        "(function_declaration name: (identifier) @f) (variable_declarator name: (identifier) @v)
         (class_declaration name: (type_identifier) @c) (call_expression function: [(identifier) (member_expression)] @call)
         (jsx_opening_element name: (_) @jsx) (jsx_self_closing_element name: (_) @jsx) (import_statement) @imp",
    )
    .unwrap();
    for (lang, q) in [(Lang::Python, &py), (Lang::Tsx, &ts)] {
        let sample: Vec<&Src> = files.iter().filter(|f| f.lang == lang).step_by(4).collect();
        let (mut parse, mut full, mut query) = (0.0, 0.0, 0.0);
        let ex = for_lang(lang).unwrap();
        for f in &sample {
            let (mut p, mut x, mut qy) = (f64::MAX, f64::MAX, f64::MAX);
            for _ in 0..3 {
                let t = Instant::now();
                let tree = aigraph::extract::common::parse(lang, &f.bytes).unwrap();
                p = p.min(t.elapsed().as_secs_f64());
                let t = Instant::now();
                std::hint::black_box(ex.extract(&f.rel, &f.bytes));
                x = x.min(t.elapsed().as_secs_f64());
                let t = Instant::now();
                let mut cur = QueryCursor::new();
                let mut n = 0usize;
                let mut it = cur.captures(q, tree.root_node(), f.bytes.as_slice());
                while it.next().is_some() {
                    n += 1;
                }
                std::hint::black_box(n);
                qy = qy.min(t.elapsed().as_secs_f64());
            }
            parse += p;
            full += x;
            query += qy;
        }
        println!(
            "{:<8} {} files: parse {:.0} ms | our walk (extract - parse) {:.0} ms | query subset {:.0} ms",
            lang.as_str(), sample.len(), parse * 1e3, (full - parse) * 1e3, query * 1e3
        );
    }
}
