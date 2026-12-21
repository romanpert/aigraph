//! WebSocket routes (both sides) and Next.js `pages/api`: good fixtures plus planted faults.

#[path = "fixtures/support.rs"]
mod support;
use support::{assert_golden, assert_moved, out, plant, read};

const TS: &str = "apps/web/src/x.ts";
const PY: &str = "app/ws.py";

fn routes(dump: &str) -> Vec<&str> {
    dump.lines().filter(|l| l.starts_with("route ")).collect()
}

#[test]
fn ws_calls_good() {
    assert_golden(&out(TS, &read("web/ws.ts")), "golden/ws.ts.txt");
}

#[test]
fn ws_calls_fault_constant_method() {
    let src = read("web/ws.ts");
    let good = out(TS, &src);
    assert!(routes(&good).iter().filter(|l| l.contains(" WS ")).count() == 6);
    // An EventSource is a plain GET, a WebSocket is not.
    let bad = out(TS, &plant(&src, "new EventSource(`/api", "new WebSocket(`/api"));
    assert!(bad.contains("route Call WS /api/events/${t} "), "{bad}");
    assert!(good.contains("route Call GET /api/events/${t} "));
}

#[test]
fn a_websocket_to_another_server_is_not_ours() {
    let src = read("web/ws.ts");
    // As with `fetch`: a host written out that is not this machine serves someone else's route.
    assert!(!out(TS, &src).contains("/ws/c"));
    let hosts = [("127.0.0.1:80", true), ("[::1]:80", true), ("${host}", true), ("localhost.evil.test", false), ("example.test:80", false)];
    for (host, ours) in hosts {
        let got = out(TS, &plant(&src, "\"ws://localhost:3000/ws/k\"", &format!("`ws://{host}/ws/k`")));
        assert_eq!(got.contains("route Call WS /ws/k "), ours, "{host}");
    }
}

#[test]
fn ws_calls_fault_boundary_url_without_a_path() {
    let src = read("web/ws.ts");
    let good = routes(&out(TS, &src)).len();
    // A bare host or a template of only params names no route.
    let bad = out(TS, &plant(&src, "new WebSocket(\"ws://localhost:3000\")", "new WebSocket(\"ws://localhost:3000/x\")"));
    assert_eq!(routes(&bad).len(), good + 1);
}

#[test]
fn ws_serve_good() {
    assert_golden(&out(PY, &read("python/ws.py")), "golden/ws.py.txt");
}

#[test]
fn ws_serve_fault_constant_method() {
    let src = read("python/ws.py");
    assert_moved(
        &out(PY, &src),
        &out(PY, &plant(&src, "@app.websocket(\"/live\")", "@app.get(\"/live\")")),
        "route Serve WS /live router=app prefix=- from=live line=13",
        "route Serve GET /live router=app prefix=- from=live line=13",
    );
}

#[test]
fn ws_serve_fault_swapped_arguments() {
    let src = read("python/ws.py");
    let bad = out(PY, &plant(&src, "app.add_websocket_route(\"/alias\", alias)", "app.add_websocket_route(alias, \"/alias\")"));
    assert!(out(PY, &src).contains("route Serve WS /alias router=app prefix=- from=alias "));
    assert!(!bad.contains("/alias"), "{bad}");
}

#[test]
fn ws_serve_fault_boundary_non_literal_path() {
    let src = read("python/ws.py");
    let serves = |s: &str| out(PY, s).lines().filter(|l| l.starts_with("route Serve")).count();
    let bad = plant(&src, "@router.websocket(\"/ws/{room}\")", "@router.websocket(path_var)");
    assert_eq!(serves(&bad), serves(&src) - 1);
}
