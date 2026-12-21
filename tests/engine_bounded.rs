//! The indexed repo is untrusted: a few small files must not hang the resolver, and a bound
//! must never turn into a wrong answer.
//!
//! The proof is by WORK COUNTERS on small webs (fan-out 4, 5, 6): an unbounded search breaks
//! the bound there with a few hundred steps and trivial memory. The full-size cases refuse to
//! start unless the small ones hold, so a regression cannot eat the machine's memory.
mod engine_support;
use aigraph::cli::{run_cmd, Cmd};
use aigraph::fresh::Opts;
use aigraph::index::Extractors;
use engine_support::{callers, fake, TestRepo};
use serde_json::Value;
use std::fmt::Write;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// Full-size web.
const N: usize = 40;

fn context(r: &TestRepo, name: &str, file: &str) -> Vec<String> {
    callers(&r.run(Cmd::Context { name: name.into(), file: Some(file.into()), content: false }).unwrap())
}

// ----------------------------------------------------------------------------- the webs

/// `n` routers all including each other, beside a real chain of three prefixes. With
/// `mount`, r0 is also mounted on the real app.
fn router_web(n: usize, mount: bool) -> TestRepo {
    let r = TestRepo::new();
    for i in 0..n {
        let mut s = format!("router router prefix=/r{i}\ndef function h{i} 2 2\nroute serve GET /x router=router from=h{i} line=2\n");
        for j in (0..n).filter(|&j| j != i) {
            writeln!(s, "import r{j} r{j}\nrouter r{j}.router into=router").unwrap();
        }
        r.write(&format!("r{i}.py"), &s);
    }
    let extra = if mount { "import r0 r0\nrouter r0.router into=app prefix=/m\n" } else { "" };
    r.write("main.py", &format!("import api api\nrouter app\nrouter api.router into=app prefix=/api\n{extra}"));
    r.write("api.py", "import users users\nrouter router\nrouter users.router into=router prefix=/v1\n");
    r.write("users.py", "router router prefix=/users\ndef function get_user 2 2\nroute serve GET /{id} router=router from=get_user line=2\n");
    r.commit("init");
    r
}

/// `count` names, each defined in two unrelated files: never resolvable by name alone.
fn unrelated(r: &TestRepo, def: impl Fn(usize) -> String, count: usize) {
    let body: String = (0..count).map(def).collect();
    r.write("elsewhere/u1.py", &body);
    r.write("elsewhere/u2.py", &body);
}

/// `n` modules star-importing each other; `use.py` stars one of them and uses `names` names
/// none of them has, plus `real`, which the last one defines.
fn star_web(n: usize, names: usize) -> TestRepo {
    let r = TestRepo::new();
    for i in 0..n {
        let mut s = String::new();
        for j in (0..n).filter(|&j| j != i) {
            writeln!(s, "import * s{j} imported=* reexport").unwrap();
        }
        if i == n - 1 {
            s.push_str("def function real 1 1\n");
        }
        r.write(&format!("s{i}.py"), &s);
    }
    unrelated(&r, |k| format!("def function n{k} 1 1\n"), names);
    let mut s = String::from("import * s0 imported=*\ndef function use 1 9\nref call real 3 from=use\n");
    for k in 0..names {
        writeln!(s, "ref call n{k} 4 from=use").unwrap();
    }
    r.write("use.py", &s);
    r.commit("init");
    r
}

/// `n` classes inheriting each other; K0.go uses `names` methods none of them has, plus
/// `real`, which the last one defines.
fn class_web(n: usize, names: usize) -> TestRepo {
    let r = TestRepo::new();
    let mut s = String::new();
    for i in 0..n {
        let bases: Vec<String> = (0..n).filter(|&j| j != i).map(|j| format!("K{j}")).collect();
        writeln!(s, "def class K{i} 1 9 bases={}", bases.join(",")).unwrap();
    }
    writeln!(s, "def method K0.go 2 8\ndef method K{}.real 3 3\nref call real 4 from=K0.go recv=self", n - 1).unwrap();
    for k in 0..names {
        writeln!(s, "ref call n{k} 5 from=K0.go recv=self").unwrap();
    }
    r.write("k.py", &s);
    unrelated(&r, |k| format!("{}def method E.n{k} 1 1\n", if k == 0 { "def class E 1 9\n" } else { "" }), names);
    r.commit("init");
    r
}

/// `n` tsconfigs extending each other, beside a real app whose alias comes from its base.
fn tsconfig_web(n: usize) -> TestRepo {
    let r = TestRepo::new();
    for i in 0..n {
        let ext: Vec<String> = (0..n).filter(|&j| j != i).map(|j| format!("\"../t{j}/tsconfig.json\"")).collect();
        r.write(&format!("t{i}/tsconfig.json"), &format!("{{\"extends\": [{}]}}", ext.join(",")));
    }
    r.write("web/base.json", r#"{"compilerOptions": {"paths": {"@/*": ["./src/*"]}}}"#);
    r.write("web/tsconfig.json", r#"{"extends": "./base.json"}"#);
    r.write("web/src/a.ts", "def function real 1 1 exported\n");
    r.write("web/src/other.ts", "def function real 1 1 exported\n");
    r.write("web/src/b.ts", "import real @/a imported=real\ndef function use 1 3\nref call real 3 from=use\n");
    r.commit("init");
    r
}

// ------------------------------------------------------------- the bound, on small webs

/// Measures over the limit; every measure is printed (`--nocapture`).
fn small_cases() -> Vec<String> {
    let mut over = Vec::new();
    for n in [4usize, 5, 6] {
        let links = (n * n) as u64;
        let mut check = |what: &str, r: TestRepo, limit: u64| {
            let v = r.index();
            let got = v["resolve"][what].as_u64().unwrap_or_else(|| panic!("no counter {what}"));
            println!("fan-out {n}: {what} = {got} (limit {limit})");
            // Zero would mean the case never reached the search it is about.
            if got == 0 || got > limit {
                over.push(format!("fan-out {n}: {what} = {got}, limit {limit}"));
            }
        };
        check("mount_steps", router_web(n, true), links + 8);
        check("lookup_steps", star_web(n, 1), 4 * links);
        check("member_steps", class_web(n, 1), 4 * links);
        check("tsconfig_reads", tsconfig_web(n), n as u64 + 2);
    }
    over
}

#[test]
fn work_is_linear_in_the_links() {
    let over = small_cases();
    assert!(over.is_empty(), "{over:#?}");
}

/// Full index of `r` in a child process, killed by its own handle after 10 s. The resolver
/// itself must take under 2 s (debug build).
fn index_bounded(r: TestRepo) -> TestRepo {
    static SMALL_HOLDS: OnceLock<bool> = OnceLock::new();
    assert!(*SMALL_HOLDS.get_or_init(|| small_cases().is_empty()), "not run: the small cases already exceed the work bound");
    let log = r.root().join(".git").join("child.log");
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child_index", "--ignored", "--nocapture", "--test-threads=1"])
        .env("AIGRAPH_CHILD_REPO", r.root())
        .stdout(std::fs::File::create(&log).unwrap())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if start.elapsed() > Duration::from_secs(10) {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("the index did not finish in 10 s");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let out = std::fs::read_to_string(&log).unwrap();
    assert!(status.success(), "{out}");
    let ms: u64 = out.lines().find_map(|l| l.split("RESOLVE_MS=").nth(1)).expect("child report").trim().parse().unwrap();
    println!("full size: resolve {ms} ms");
    assert!(ms < 2000, "resolve took {ms} ms");
    r
}

/// Not a test: the body of the child process above.
#[test]
#[ignore = "child process of index_bounded"]
fn child_index() {
    let Some(dir) = std::env::var_os("AIGRAPH_CHILD_REPO") else { return };
    let opts = Opts { dir: dir.into(), extractors: Extractors(fake), ..Default::default() };
    let v = run_cmd(&opts, &Cmd::Index { full: true }).unwrap();
    println!("\nRESOLVE_MS={}", v["ms"]["resolve"]);
}

// ------------------------------------------------------------------- answers, full size

fn route<'a>(v: &'a Value, handler: &str) -> Vec<&'a Value> {
    let serves = |r: &Value| r["serve"].as_array().unwrap().iter().any(|s| s["name"] == handler);
    v["routes"].as_array().unwrap().iter().filter(|r| serves(r)).collect()
}

#[test]
fn routers_including_each_other() {
    let r = index_bounded(router_web(N, false));
    let v = r.routes();
    let real = route(&v, "get_user");
    assert_eq!(real.len(), 1);
    assert_eq!(real[0]["path"], "/api/v1/users/{}");
    assert!(real[0].get("truncated").is_none(), "{}", real[0]);
    // Mounted nowhere but on each other: no complete path exists, and that is said.
    for h in ["h0", "h39"] {
        let got = route(&v, h);
        assert!(!got.is_empty() && got.iter().all(|x| x["truncated"] == true), "{got:?}");
    }
    assert_eq!(r.run(Cmd::Status).unwrap()["routes_truncated"], N);
}

#[test]
fn a_cycle_keeps_the_complete_paths_it_has() {
    let r = index_bounded(router_web(N, true));
    let v = r.routes();
    let got = route(&v, "h0");
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0]["path"], "/m/r0/x");
    assert_eq!(got[0]["truncated"], true);
}

#[test]
fn mounts_past_the_cap_are_marked() {
    // Each level is included twice, under two prefixes: 2^levels mounts.
    let web = |levels: usize| {
        let r = TestRepo::new();
        let mut s = String::from("router l0\n");
        for l in 1..=levels {
            let up = l - 1;
            writeln!(s, "router l{l}\nrouter l{l} into=l{up} prefix=/a\nrouter l{l} into=l{up} prefix=/b").unwrap();
        }
        writeln!(s, "def function h 1 1\nroute serve GET /x router=l{levels} from=h").unwrap();
        r.write("m.py", &s);
        r.commit("init");
        let r = index_bounded(r);
        let v = r.routes();
        let got = route(&v, "h");
        (got.len(), got.iter().filter(|x| x["truncated"] == true).count())
    };
    assert_eq!(web(8), (256, 0), "exactly the cap is complete");
    assert_eq!(web(9), (256, 256), "one level more is cut, and marked");
    assert_eq!(web(30), (256, 256));
}

#[test]
fn modules_star_importing_each_other() {
    let r = index_bounded(star_web(N, 2000));
    assert_eq!(callers(&r.context("real").unwrap()), ["use:call:alias"]);
    let v = r.run(Cmd::Status).unwrap();
    assert_eq!(v["refs_unresolved"], 2000);
    assert_eq!(v["lookups_truncated"], 0);
}

#[test]
fn classes_inheriting_each_other() {
    let r = index_bounded(class_web(N, 2000));
    assert_eq!(callers(&r.context("K39.real").unwrap()), ["K0.go:call:exact"]);
}

#[test]
fn tsconfigs_extending_each_other() {
    let r = index_bounded(tsconfig_web(N));
    assert_eq!(context(&r, "real", "a.ts"), ["use:call:exact"]);
}

/// `n` star re-exports between the module `use.py` stars and the definition.
fn star_chain(n: usize) -> Vec<String> {
    let r = TestRepo::new();
    r.write("c0.py", "def function real 1 1\n");
    r.write("other.py", "def function real 1 1\n");
    for i in 1..=n {
        r.write(&format!("c{i}.py"), &format!("import * c{} imported=* reexport\n", i - 1));
    }
    r.write("use.py", &format!("import * c{n} imported=*\ndef function use 1 3\nref call real 3 from=use\n"));
    r.commit("init");
    r.index();
    context(&r, "real", "c0.py")
}

#[test]
fn star_chain_at_the_hop_limit_and_one_past_it() {
    assert_eq!(star_chain(5), ["use:call:alias"]);
    assert!(star_chain(6).is_empty());
}

#[test]
fn a_long_way_round_does_not_hide_the_short_one() {
    // hub -> l1 -> l2 -> l3 -> l4 -> mid (5 hops) is listed before hub -> s1 -> mid (2 hops);
    // the definition is one hop past mid, so only the short way is within the limit.
    let r = TestRepo::new();
    let star = |to: &[&str]| to.iter().map(|t| format!("import * {t} imported=* reexport\n")).collect::<String>();
    r.write("hub.py", &star(&["l1", "s1"]));
    for (f, to) in [("l1", "l2"), ("l2", "l3"), ("l3", "l4"), ("l4", "mid"), ("s1", "mid"), ("mid", "deep")] {
        r.write(&format!("{f}.py"), &star(&[to]));
    }
    r.write("deep.py", "def function real 1 1\n");
    r.write("other.py", "def function real 1 1\n");
    r.write("use.py", "import * hub imported=*\ndef function use 1 3\nref call real 3 from=use\n");
    // The same through a named import, resolved by the import pass.
    r.write("named.py", "import real hub imported=real\ndef function named 1 3\nref call real 3 from=named\n");
    r.commit("init");
    r.index();
    assert_eq!(context(&r, "real", "deep.py"), ["named:call:alias", "use:call:alias"]);
}

#[test]
fn a_dead_binding_does_not_spoil_the_star_beside_it() {
    // hub binds `real` to a 5-hop chain that ends in nothing and passes through `mid`; its
    // star reaches `mid` in one hop, and the definition is one past it.
    let r = TestRepo::new();
    r.write("hub.py", "import real b1 imported=real reexport\nimport * mid imported=* reexport\n");
    for (f, to) in [("b1", "b2"), ("b2", "b3"), ("b3", "b4"), ("b4", "mid")] {
        r.write(&format!("{f}.py"), &format!("import * {to} imported=* reexport\n"));
    }
    r.write("mid.py", "import * deep imported=* reexport\n");
    r.write("deep.py", "def function real 1 1\n");
    r.write("other.py", "def function real 1 1\n");
    r.write("use.py", "import * hub imported=*\ndef function use 1 3\nref call real 3 from=use\n");
    r.commit("init");
    r.index();
    assert_eq!(context(&r, "real", "deep.py"), ["use:call:alias"]);
}

#[test]
fn the_nearest_definition_wins_whatever_the_order() {
    // hub reaches one `real` in near (1 hop) and another in far (3 hops).
    for stars in [["near", "l1"], ["l1", "near"]] {
        let r = TestRepo::new();
        let star = |to: &str| format!("import * {to} imported=* reexport\n");
        r.write("hub.py", &stars.map(star).concat());
        r.write("l1.py", &star("l2"));
        r.write("l2.py", &star("far"));
        r.write("near.py", "def function real 1 1\n");
        r.write("far.py", "def function real 1 1\n");
        r.write("use.py", "import * hub imported=*\ndef function use 1 3\nref call real 3 from=use\n");
        r.commit("init");
        r.index();
        assert_eq!(context(&r, "real", "near.py"), ["use:call:alias"], "{stars:?}");
        assert!(context(&r, "real", "far.py").is_empty(), "{stars:?}");
    }
}
