//! Impact: the risk rule at its boundaries, and the walk that feeds it.
mod engine_support;
use aigraph::cli::{Cmd, Direction};
use aigraph::query::impact::risk;
use engine_support::TestRepo;

#[test]
fn risk_boundaries() {
    // Good case and the exact bucket edges: 5, 20, 60 upstream; 10/11 files.
    assert_eq!(risk(0, false, 0), "LOW");
    assert_eq!(risk(4, false, 0), "LOW");
    assert_eq!(risk(5, false, 0), "MEDIUM");
    assert_eq!(risk(19, false, 0), "MEDIUM");
    assert_eq!(risk(20, false, 0), "HIGH");
    assert_eq!(risk(59, false, 0), "HIGH");
    assert_eq!(risk(60, false, 0), "CRITICAL");
    // Bump by route or by > 10 files (10 is not enough), never past CRITICAL.
    assert_eq!(risk(4, true, 0), "MEDIUM");
    assert_eq!(risk(4, false, 10), "LOW");
    assert_eq!(risk(4, false, 11), "MEDIUM");
    assert_eq!(risk(60, true, 50), "CRITICAL");
}

/// `n` callers of `core`, spread over `files` files; optionally one is a route handler.
fn fan_in(n: usize, files: usize, route: bool) -> TestRepo {
    let r = TestRepo::new();
    r.write("core.py", "def function core 1 2 exported\n#\n");
    for f in 0..files {
        let mut s = String::from("import core core imported=core line=1\n");
        let mine: Vec<usize> = (0..n).filter(|i| i % files == f).collect();
        for (k, i) in mine.iter().enumerate() {
            let a = 2 + k * 2;
            s.push_str(&format!("def function caller{i} {a} {}\n", a + 1));
            s.push_str(&format!("ref call core {} from=caller{i}\n", a + 1));
        }
        if route && f == 0 {
            s.push_str("route serve GET /x from=caller0 line=2\n");
        }
        r.write(&format!("m{f}.py"), &s);
    }
    r.commit("init");
    r
}

#[test]
fn impact_counts_distinct_callers_at_boundaries() {
    let i = |n, files, route| {
        let v = fan_in(n, files, route).impact("core").unwrap();
        (v["risk"].as_str().unwrap().to_string(), v["upstream_symbols"].as_u64().unwrap(), v["files"].as_u64().unwrap())
    };
    assert_eq!(i(4, 2, false), ("LOW".into(), 4, 2));
    assert_eq!(i(5, 2, false), ("MEDIUM".into(), 5, 2));
    // Swapped branch: the same 4 callers but one serves a route -> bumped.
    assert_eq!(i(4, 2, true), ("MEDIUM".into(), 4, 2));
    // Boundary on files: 11 files with 1 caller each -> bumped; 10 -> not.
    assert_eq!(i(10, 10, false), ("MEDIUM".into(), 10, 10));
    assert_eq!(i(11, 11, false), ("HIGH".into(), 11, 11));
}

#[test]
fn impact_walks_depth_and_directions() {
    let r = TestRepo::new();
    r.write("a.py", "def function a 1 2\nref call b 2 from=a\ndef function b 3 4\nref call c 4 from=b\ndef function c 5 6\nref call d 6 from=c\ndef function d 7 8\n#\n");
    r.commit("init");
    let up = |depth: u32| {
        let v = r.run(Cmd::Impact { name: "d".into(), file: None, direction: Direction::Upstream, depth }).unwrap();
        v["by_depth"].as_array().unwrap().iter().map(|l| l.as_array().unwrap().len()).collect::<Vec<_>>()
    };
    assert_eq!(up(3), [1, 1, 1]);
    assert_eq!(up(2), [1, 1]); // depth is a boundary, not a hint
    let down = r.run(Cmd::Impact { name: "a".into(), file: None, direction: Direction::Downstream, depth: 3 }).unwrap();
    let names: Vec<&str> = down["by_depth"].as_array().unwrap().iter().flat_map(|l| l.as_array().unwrap()).map(|x| x["symbol"]["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["b", "c", "d"]);
    // Swapped direction flips the answer: nothing calls `a`.
    let a_up = r.impact("a").unwrap();
    assert_eq!(a_up["risk"], "LOW");
    assert!(a_up["by_depth"].as_array().unwrap().is_empty());
}

#[test]
fn tests_are_listed_not_counted() {
    let r = TestRepo::new();
    r.write("core.py", "def function core 1 2 exported\n#\n");
    r.write("test_core.py", "test\nimport core core imported=core\ndef function test_core 3 4\nref call core 4 from=test_core\n");
    r.commit("init");
    let v = r.impact("core").unwrap();
    assert_eq!(v["upstream_symbols"], 0);
    assert_eq!(v["tests"].as_array().unwrap().len(), 1);
    assert_eq!(v["tests"][0]["name"], "test_core");
}
