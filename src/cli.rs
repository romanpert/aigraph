//! Command line (clap derive) and the one dispatcher both the CLI and the MCP server use.

use crate::error::{Fail, Res};
use crate::fresh::{self, Opts};
use crate::git::Repo;
use crate::index::{self, Listing};
use crate::old_index;
use crate::query::{self, impact::Dir};
use crate::store::Store;
use clap::{Parser, Subcommand, ValueEnum};
use serde_json::{json, Value};
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(name = "aigraph", version, about = "Fast, honest code graph for agents")]
pub struct Cli {
    /// Run as if started in <dir>.
    #[arg(short = 'C', global = true, value_name = "DIR")]
    pub dir: Option<PathBuf>,
    /// Index database (default: <git-dir>/aigraph/index-<schema>.db; env AIGRAPH_DB).
    #[arg(long, global = true)]
    pub db: Option<PathBuf>,
    /// Organisation id stored in the index; opening with another one fails.
    #[arg(long, global = true)]
    pub org: Option<String>,
    /// Never update a stale index: exit 3 instead.
    #[arg(long, global = true)]
    pub no_update: bool,
    #[arg(long, global = true, value_enum, default_value_t = Format::Json)]
    pub format: Format,
    #[command(subcommand)]
    pub cmd: Cmd,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum Format {
    Json,
    Text,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum Direction {
    Upstream,
    Downstream,
}

#[derive(Subcommand, Debug, Clone)]
pub enum Cmd {
    /// Build or refresh the index (`--full` rebuilds from scratch).
    Index {
        #[arg(long)]
        full: bool,
    },
    /// Incremental update (only changed files).
    Update,
    /// Stamp, counts, staleness, parse errors.
    Status,
    /// Full-text search over symbols (BM25).
    Query {
        text: String,
        #[arg(long, default_value_t = 20)]
        limit: usize,
        #[arg(long)]
        kind: Option<String>,
        #[arg(long)]
        path_prefix: Option<String>,
    },
    /// One symbol: callers, callees, imports, routes, tests (and code with --content).
    Context {
        name: String,
        #[arg(long)]
        file: Option<String>,
        #[arg(long)]
        content: bool,
    },
    /// Blast radius of a symbol.
    Impact {
        name: String,
        #[arg(long)]
        file: Option<String>,
        #[arg(long, value_enum, default_value_t = Direction::Upstream)]
        direction: Direction,
        #[arg(long, default_value_t = 3)]
        depth: u32,
    },
    /// Symbols touched by the working tree (or the index with --staged) against a base.
    DetectChanges {
        #[arg(long, default_value = "HEAD")]
        base: String,
        #[arg(long)]
        staged: bool,
    },
    /// HTTP routes: serve side with prefixes joined, and the calls that reach them.
    Routes {
        #[arg(long)]
        path: Option<String>,
        #[arg(long)]
        method: Option<String>,
    },
    /// Stdio MCP server exposing query, context, impact, detect_changes, routes, status.
    Mcp,
    /// Measure file discovery: git ls-files vs the `ignore` crate walk.
    #[command(hide = true)]
    BenchDiscover {
        #[arg(long, default_value_t = 5)]
        runs: u32,
    },
}

pub fn opts_of(cli: &Cli) -> Opts {
    Opts {
        dir: cli.dir.clone().unwrap_or_else(|| PathBuf::from(".")),
        db: cli.db.clone(),
        org: cli.org.clone(),
        no_update: cli.no_update,
        extractors: Default::default(),
    }
}

fn with_index(mut v: Value, index: Value) -> Value {
    if let Value::Object(m) = &mut v {
        m.insert("index".into(), index);
    }
    v
}

fn report_json(rep: &index::Report) -> Value {
    serde_json::to_value(rep).unwrap_or(Value::Null)
}

/// Run one command and return its JSON (always carrying `index`).
pub fn run_cmd(opts: &Opts, cmd: &Cmd) -> Res<Value> {
    match cmd {
        Cmd::Index { full } => run_index(opts, *full, true),
        Cmd::Update => run_index(opts, false, false),
        Cmd::Status => {
            let (repo, store, stamp, d) = fresh::inspect(opts)?;
            let mut v = query::status::run(&store, &stamp, &d)?;
            v["old_indexes"] = old_index::report(&repo, opts);
            Ok(with_index(v, stamp.to_json(d.is_fresh())))
        }
        Cmd::Query { text, limit, kind, path_prefix } => {
            let r = fresh::ready(opts)?;
            let v = query::search::run(
                &r.store.conn,
                &query::search::Args { text, limit: *limit, kind: kind.as_deref(), path_prefix: path_prefix.as_deref() },
            )?;
            Ok(with_index(v, r.index_json()))
        }
        Cmd::Context { name, file, content } => {
            let r = fresh::ready(opts)?;
            let s = query::find_symbol(&r.store.conn, name, file.as_deref())?;
            let v = query::context::run(&r.store.conn, &r.repo.root, &s, *content)?;
            Ok(with_index(v, r.index_json()))
        }
        Cmd::Impact { name, file, direction, depth } => {
            let r = fresh::ready(opts)?;
            let s = query::find_symbol(&r.store.conn, name, file.as_deref())?;
            let dir = if *direction == Direction::Upstream { Dir::Up } else { Dir::Down };
            let v = query::impact::run(&r.store.conn, &s, &query::impact::Args { dir, depth: (*depth).clamp(1, 10) })?;
            Ok(with_index(v, r.index_json()))
        }
        Cmd::DetectChanges { base, staged } => {
            let r = fresh::ready(opts)?;
            let v = query::detect_changes::run(&r.store, &r.repo, &query::detect_changes::Args { base, staged: *staged, extractors: opts.extractors })?;
            Ok(with_index(v, r.index_json()))
        }
        Cmd::Routes { path, method } => {
            let r = fresh::ready(opts)?;
            let v = query::routes::run(&r.store.conn, &query::routes::Args { path: path.as_deref(), method: method.as_deref() })?;
            Ok(with_index(v, r.index_json()))
        }
        Cmd::BenchDiscover { runs } => bench_discover(opts, *runs),
        Cmd::Mcp => Err(Fail::usage("mcp is not a query")),
    }
}

/// `run_cmd`, with a panic turned into the `internal` error. An open transaction rolls back
/// as the stack unwinds, so the index stays what it was.
pub fn run_guarded(opts: &Opts, cmd: &Cmd) -> Res<Value> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_cmd(opts, cmd)))
        .unwrap_or_else(|_| Err(Fail::internal("aigraph panicked on this command; the index was not modified")))
}

fn run_index(opts: &Opts, full: bool, is_index: bool) -> Res<Value> {
    let repo = fresh::open_repo(opts)?;
    let v = build_index(&repo, opts, full, is_index)?;
    old_index::sweep(&repo, opts);
    Ok(v)
}

fn build_index(repo: &Repo, opts: &Opts, full: bool, is_index: bool) -> Res<Value> {
    let path = fresh::db_path(repo, opts);
    if !path.exists() {
        let (store, rep) = fresh::create(repo, &path, opts)?;
        return Ok(with_index(report_json(&rep), store.stamp()?.to_json(true)));
    }
    let mut store = Store::open(&path)?;
    if store.read_only {
        return Err(Fail::new("read_only", 1, format!("{} is read-only", path.display())));
    }
    let stamp = store.stamp()?;
    fresh::check_org(&stamp, opts)?;
    let mismatch = fresh::check_versions(&stamp).is_err();
    if mismatch && !full && !is_index {
        fresh::check_versions(&stamp)?;
    }
    if full || mismatch {
        if mismatch {
            // A different schema may not even have the tables: start from an empty file.
            drop(store);
            for suffix in ["", "-wal", "-shm"] {
                let p = PathBuf::from(format!("{}{suffix}", path.display()));
                if p.exists() {
                    std::fs::remove_file(&p)?;
                }
            }
            let opts2 = Opts { org: opts.org.clone().or(stamp.org_id.clone()), ..opts.clone() };
            let (store, rep) = fresh::create(repo, &path, &opts2)?;
            return Ok(with_index(report_json(&rep), store.stamp()?.to_json(true)));
        }
        let rep = index::update(repo, &mut store, Listing::Discover, None, true, opts.extractors)?;
        return Ok(with_index(report_json(&rep), store.stamp()?.to_json(true)));
    }
    let (listing, look) = match is_index {
        true => (Listing::Discover, None),
        false => {
            let (listing, look) = fresh::drift(repo, &store, &stamp)?.plan();
            (listing, Some(look))
        }
    };
    let rep = index::update(repo, &mut store, listing, look.as_deref(), false, opts.extractors)?;
    Ok(with_index(report_json(&rep), store.stamp()?.to_json(true)))
}

fn bench_discover(opts: &Opts, runs: u32) -> Res<Value> {
    let repo = fresh::open_repo(opts)?;
    let mut git_ms = Vec::new();
    let mut walk_ms = Vec::new();
    let (mut a, mut b) = (Vec::new(), Vec::new());
    for _ in 0..runs.max(1) {
        let t = std::time::Instant::now();
        a = index::discover(&repo)?;
        git_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        let t = std::time::Instant::now();
        b = index::discover_walk(&repo.root);
        walk_ms.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    let med = |v: &mut Vec<f64>| {
        v.sort_by(|x, y| x.partial_cmp(y).unwrap());
        v[v.len() / 2]
    };
    let sa: std::collections::HashSet<&String> = a.iter().collect();
    let sb: std::collections::HashSet<&String> = b.iter().collect();
    Ok(json!({
        "git_ls_files": {"median_ms": med(&mut git_ms), "files": a.len()},
        "ignore_walk": {"median_ms": med(&mut walk_ms), "files": b.len()},
        "only_in_git": sa.difference(&sb).take(10).collect::<Vec<_>>(),
        "only_in_git_count": sa.difference(&sb).count(),
        "only_in_walk": sb.difference(&sa).take(10).collect::<Vec<_>>(),
        "only_in_walk_count": sb.difference(&sa).count(),
    }))
}

// ---------------------------------------------------------------------------------------
// Text rendering (for humans; agents read JSON).

fn sym_line(s: &Value) -> String {
    format!(
        "{} {}  {}:{}-{}",
        s["kind"].as_str().unwrap_or(""),
        s["qualname"].as_str().unwrap_or(""),
        s["file"].as_str().unwrap_or(""),
        s["start_line"],
        s["end_line"]
    )
}

fn ref_line(r: &Value) -> String {
    format!(
        "{}  [{} {} @{}]",
        sym_line(&r["symbol"]),
        r["kind"].as_str().unwrap_or(""),
        r["confidence"].as_str().unwrap_or(""),
        r["line"]
    )
}

pub fn render_text(v: &Value) -> String {
    let mut o = String::new();
    if let Some(e) = v.get("error") {
        o.push_str(&format!("error: {} - {}\n", e.as_str().unwrap_or(""), v["message"].as_str().unwrap_or("")));
        if let Some(c) = v.get("candidates").and_then(|c| c.as_array()) {
            for s in c {
                o.push_str(&format!("  {}\n", sym_line(s)));
            }
        }
        if let Some(f) = v.get("fix") {
            o.push_str(&format!("fix: {}\n", f.as_str().unwrap_or("")));
        }
        return o;
    }
    let idx = &v["index"];
    if !idx.is_null() {
        let commit = idx["commit"].as_str().unwrap_or("-");
        o.push_str(&format!(
            "index {} fresh={} files={} symbols={} edges={}\n",
            &commit[..commit.len().min(10)],
            idx["fresh"],
            idx["files"],
            idx["symbols"],
            idx["edges"]
        ));
    }
    if let Some(rs) = v.get("results").and_then(|x| x.as_array()) {
        for r in rs {
            o.push_str(&format!("{:>8}  {}\n", r["score"], sym_line(r)));
        }
    } else if let Some(t) = v.get("target") {
        o.push_str(&format!(
            "{}\nrisk {}  upstream {}  test files {}  files {}  truncated {}\n",
            sym_line(t),
            v["risk"].as_str().unwrap_or(""),
            v["upstream_symbols"],
            v["test_files"],
            v["files"],
            v["truncated"]
        ));
        for (d, lvl) in v["by_depth"].as_array().into_iter().flatten().enumerate() {
            o.push_str(&format!("depth {}\n", d + 1));
            for r in lvl.as_array().into_iter().flatten() {
                o.push_str(&format!("  {}\n", ref_line(r)));
            }
        }
    } else if let Some(s) = v.get("symbol").filter(|_| v.get("callers").is_some()) {
        o.push_str(&format!("{}\n", sym_line(s)));
        for key in ["callers", "callees"] {
            o.push_str(&format!("{key}:\n"));
            for r in v[key].as_array().into_iter().flatten() {
                o.push_str(&format!("  {}\n", ref_line(r)));
            }
        }
        for key in ["tests", "routes", "imported_by"] {
            let a = v[key].as_array().map(|a| a.len()).unwrap_or(0);
            o.push_str(&format!("{key}: {a}\n"));
        }
        if let Some(c) = v.get("code").and_then(|c| c.as_str()) {
            o.push_str(c);
            o.push('\n');
        }
    } else if let Some(ch) = v.get("changed").and_then(|x| x.as_array()) {
        for c in ch {
            o.push_str(&format!(
                "{}  lines {}  risk {} callers {}\n",
                sym_line(&c["symbol"]),
                c["lines"],
                c["impact"]["risk"].as_str().unwrap_or(""),
                c["impact"]["callers"]
            ));
        }
        for u in v["unmapped_files"].as_array().into_iter().flatten() {
            o.push_str(&format!("unmapped {} ({})\n", u["path"].as_str().unwrap_or(""), u["reason"].as_str().unwrap_or("")));
        }
        for d in v["deleted_symbols"].as_array().into_iter().flatten() {
            o.push_str(&format!("deleted {} {}  {}\n", d["kind"].as_str().unwrap_or(""), d["qualname"].as_str().unwrap_or(""), d["file"].as_str().unwrap_or("")));
        }
    } else if let Some(rs) = v.get("routes").and_then(|x| x.as_array()) {
        for r in rs {
            o.push_str(&format!(
                "{:<6} {}  serve {}  call {}{}\n",
                r["method"].as_str().unwrap_or(""),
                r["path"].as_str().unwrap_or(""),
                r["serve"].as_array().map(|a| a.len()).unwrap_or(0),
                r["call"].as_array().map(|a| a.len()).unwrap_or(0),
                if r["truncated"] == true { "  (some mount paths are missing)" } else { "" }
            ));
        }
    } else {
        let mut rest = v.clone();
        if let Value::Object(m) = &mut rest {
            m.remove("index");
        }
        o.push_str(&serde_json::to_string_pretty(&rest).unwrap_or_default());
        o.push('\n');
    }
    o
}

/// Entry point used by `main`: returns the process exit code.
pub fn main_with(cli: Cli) -> i32 {
    let opts = opts_of(&cli);
    if let Cmd::Mcp = cli.cmd {
        return match crate::mcp::serve(&opts) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("aigraph mcp: {e:#}");
                1
            }
        };
    }
    let (v, code) = match run_guarded(&opts, &cli.cmd) {
        Ok(v) => (v, 0),
        Err(f) => (f.to_json(), f.exit),
    };
    let out = match cli.format {
        Format::Json => serde_json::to_string(&v).unwrap_or_default() + "\n",
        Format::Text => render_text(&v),
    };
    use std::io::Write;
    let mut so = std::io::stdout().lock();
    let _ = so.write_all(out.as_bytes());
    let _ = so.flush();
    code
}
