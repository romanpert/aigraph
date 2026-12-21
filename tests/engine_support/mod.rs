//! Test support: a temp git repo and a fake `Extractor` whose "source" IS the facts.
//! Every line of a fixture file is one fact (or padding), so line numbers are real:
//!
//! ```text
//! def <kind> <qualname> <start> <end> [bases=A,B] [exported]
//! ref <call|instantiate|render|reference|member> <name> <line> [from=<qualname>] [recv=<r>]
//! import <local> <module> [imported=<x>] [level=<n>] [line=<n>] [reexport]
//! route <serve|call> <METHOD> <path> [router=<r>] [prefix=<p>] [from=<q>] [line=<n>]
//! router <name> [into=<parent>] [prefix=<p>]
//! all [<name> ...]
//! skip <reason>
//! test
//! panic
//! ```
//! Anything else is padding; `''` is the empty name.
#![allow(dead_code)]

use aigraph::cli::{run_cmd, Cmd, Direction};
use aigraph::error::Fail;
use aigraph::fresh::Opts;
use aigraph::index::Extractors;
use aigraph::model::*;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

pub struct FakeEx(pub Lang);

fn opt<'a>(words: &'a [&'a str], key: &str) -> Option<String> {
    words.iter().find_map(|w| w.strip_prefix(key).and_then(|r| r.strip_prefix('='))).map(String::from)
}

impl Extractor for FakeEx {
    fn lang(&self) -> Lang {
        self.0
    }
    fn extract(&self, path: &str, source: &[u8]) -> FileFacts {
        let text = String::from_utf8_lossy(source);
        let mut f = FileFacts { is_test: aigraph::extract::common::is_test_path(path), ..Default::default() };
        let idx = |f: &FileFacts, q: &str| f.symbols.iter().position(|s| s.qualname == q);
        for line in text.lines() {
            let w: Vec<&str> = line.split_whitespace().collect();
            match w.as_slice() {
                ["panic"] => panic!("planted, quoting source: {text}"),
                ["def", kind, qual, a, b, rest @ ..] => {
                    let kind = aigraph::index::kind_from_str(kind).expect("kind");
                    let parent = qual.rsplit_once('.').and_then(|(p, _)| idx(&f, p));
                    f.symbols.push(SymbolFact {
                        kind,
                        name: qual.rsplit('.').next().unwrap().to_string(),
                        qualname: qual.to_string(),
                        start_line: a.parse().unwrap(),
                        end_line: b.parse().unwrap(),
                        parent,
                        signature: format!("def {qual}"),
                        doc: None,
                        exported: rest.contains(&"exported"),
                        bases: opt(rest, "bases").map(|b| b.split(',').map(String::from).collect()).unwrap_or_default(),
                        decorators: vec![],
                    });
                }
                ["ref", kind, name, line, rest @ ..] => {
                    let kind = match *kind {
                        "call" => RefKind::Call,
                        "instantiate" => RefKind::Instantiate,
                        "render" => RefKind::Render,
                        "member" => RefKind::Member,
                        _ => RefKind::Reference,
                    };
                    let from = opt(rest, "from").and_then(|q| idx(&f, &q));
                    f.refs.push(RefFact { from, kind, name: name.trim_matches('\'').to_string(), receiver: opt(rest, "recv"), line: line.parse().unwrap() });
                }
                ["import", local, module, rest @ ..] => f.imports.push(ImportFact {
                    local: local.trim_matches('\'').to_string(),
                    module: if *module == "-" { String::new() } else { module.to_string() },
                    imported: opt(rest, "imported"),
                    level: opt(rest, "level").map(|l| l.parse().unwrap()).unwrap_or(0),
                    line: opt(rest, "line").map(|l| l.parse().unwrap()).unwrap_or(1),
                    reexport: rest.contains(&"reexport"),
                }),
                ["route", side, method, path, rest @ ..] => f.routes.push(RouteFact {
                    side: if *side == "serve" { RouteSide::Serve } else { RouteSide::Call },
                    method: method.to_string(),
                    path: path.to_string(),
                    router: opt(rest, "router"),
                    prefix_hint: opt(rest, "prefix"),
                    from: opt(rest, "from").and_then(|q| idx(&f, &q)),
                    line: opt(rest, "line").map(|l| l.parse().unwrap()).unwrap_or(1),
                }),
                ["router", name, rest @ ..] => f.routers.push(RouterFact {
                    router: name.to_string(),
                    included_into: opt(rest, "into"),
                    prefix: opt(rest, "prefix"),
                    line: 1,
                }),
                ["all", names @ ..] => f.exports = Some(names.iter().map(|n| n.to_string()).collect()),
                ["skip", why] => return FileFacts { skipped: Some(why.to_string()), ..Default::default() },
                ["test"] => f.is_test = true,
                ["error", rest @ ..] => f.errors.push((1, rest.join(" "))),
                _ => {}
            }
        }
        f
    }
}

static PY: FakeEx = FakeEx(Lang::Python);
static TS: FakeEx = FakeEx(Lang::TypeScript);
static TSX: FakeEx = FakeEx(Lang::Tsx);
static JS: FakeEx = FakeEx(Lang::JavaScript);
static RS: FakeEx = FakeEx(Lang::Rust);

pub fn fake(lang: Lang) -> Option<&'static dyn Extractor> {
    Some(match lang {
        Lang::Python => &PY,
        Lang::TypeScript => &TS,
        Lang::Tsx => &TSX,
        Lang::JavaScript => &JS,
        Lang::Rust => &RS,
    })
}

pub struct TestRepo {
    pub dir: tempfile::TempDir,
}

impl TestRepo {
    pub fn new() -> TestRepo {
        let r = TestRepo { dir: tempfile::tempdir().unwrap() };
        r.git(&["init", "-q", "-b", "main"]);
        r.git(&["config", "user.email", "t@example.com"]);
        r.git(&["config", "user.name", "t"]);
        r.git(&["config", "commit.gpgsign", "false"]);
        r.git(&["config", "core.autocrlf", "false"]);
        r
    }
    pub fn root(&self) -> &Path {
        self.dir.path()
    }
    pub fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git").arg("-C").arg(self.root()).args(args).output().expect("git");
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).to_string()
    }
    pub fn write(&self, path: &str, content: &str) {
        let p = self.root().join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, content).unwrap();
    }
    pub fn remove(&self, path: &str) {
        std::fs::remove_file(self.root().join(path)).unwrap();
    }
    pub fn commit(&self, msg: &str) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", msg]);
    }
    pub fn opts(&self) -> Opts {
        Opts { dir: self.root().to_path_buf(), db: None, org: None, no_update: false, extractors: Extractors(fake) }
    }
    pub fn db(&self) -> PathBuf {
        self.root().join(".git").join("aigraph").join(format!("index-{}.db", aigraph::store::SCHEMA_VERSION))
    }
    pub fn run(&self, cmd: Cmd) -> Result<Value, Fail> {
        run_cmd(&self.opts(), &cmd)
    }
    pub fn index(&self) -> Value {
        self.run(Cmd::Index { full: true }).unwrap()
    }
    pub fn context(&self, name: &str) -> Result<Value, Fail> {
        self.run(Cmd::Context { name: name.into(), file: None, content: false })
    }
    pub fn impact(&self, name: &str) -> Result<Value, Fail> {
        self.run(Cmd::Impact { name: name.into(), file: None, direction: Direction::Upstream, depth: 3 })
    }
    pub fn detect(&self, staged: bool) -> Value {
        self.run(Cmd::DetectChanges { base: "HEAD".into(), staged }).unwrap()
    }
    pub fn routes(&self) -> Value {
        self.run(Cmd::Routes { path: None, method: None }).unwrap()
    }
}

/// Edges into `name` as `caller_qualname:kind:confidence`, sorted.
pub fn callers(v: &Value) -> Vec<String> {
    let mut out: Vec<String> = v["callers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            format!(
                "{}:{}:{}",
                r["symbol"]["qualname"].as_str().unwrap(),
                r["kind"].as_str().unwrap(),
                r["confidence"].as_str().unwrap()
            )
        })
        .collect();
    out.sort();
    out
}

/// The whole resolved graph as text, sorted: edges by path and qualname, import targets.
pub fn graph(r: &TestRepo) -> Vec<String> {
    let c = rusqlite::Connection::open(r.db()).unwrap();
    let mut out: Vec<String> = Vec::new();
    for sql in [
        "SELECT sf.path||':'||s.qualname||' '||e.kind||' '||df.path||':'||d.qualname||' '||e.confidence||' '||e.line
         FROM edges e JOIN symbols s ON s.id=e.src_id JOIN files sf ON sf.id=s.file_id
         JOIN symbols d ON d.id=e.dst_id JOIN files df ON df.id=d.file_id",
        "SELECT f.path||' imports '||i.local||' '||COALESCE(t.path,'-') FROM imports i JOIN files f ON f.id=i.file_id
         LEFT JOIN files t ON t.id=i.target_file_id",
    ] {
        let mut st = c.prepare(sql).unwrap();
        out.extend(st.query_map([], |x| x.get::<_, String>(0)).unwrap().map(|x| x.unwrap()));
    }
    out.sort();
    out
}

/// Everything resolution writes, by path and name.
pub fn dump(db: &Path) -> Vec<String> {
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
