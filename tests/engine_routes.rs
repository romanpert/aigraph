//! HTTP rule 3: router prefixes joined transitively, normalisation, call -> serve edges.
mod engine_support;
use aigraph::cli::Cmd;
use engine_support::{callers, TestRepo};
use serde_json::Value;

/// main.py: app.include_router(api, prefix=API) ; api.py: api.include_router(smm.router)
/// smm.py: router = APIRouter(prefix="/smm"), GET /posts/{id} ; web/x.ts calls `call`.
fn app(api_prefix: &str, smm_prefix: &str, includes: &str, call: &str) -> TestRepo {
    let r = TestRepo::new();
    r.write("main.py", &format!("import api api imported=api line=1\nrouter app\nrouter api into=app prefix={api_prefix}\n"));
    r.write("api.py", &format!("import smm - level=1 imported=smm line=1\nrouter api\n{includes}\n"));
    r.write(
        "smm.py",
        &format!("router router prefix={smm_prefix}\ndef function get_post 2 3\nroute serve GET /posts/{{id}} router=router from=get_post line=2\n"),
    );
    r.write("web/x.ts", &format!("def function fetchPost 1 3\nroute call GET {call} from=fetchPost line=2\n#\n"));
    r.commit("init");
    r
}

const INCLUDE: &str = "router smm.router into=api prefix=";

fn http_callers(r: &TestRepo) -> Vec<String> {
    callers(&r.context("get_post").unwrap()).into_iter().filter(|c| c.contains(":http:")).collect()
}

fn route(v: &Value, path: &str) -> (usize, usize) {
    let e = v["routes"].as_array().unwrap().iter().find(|x| x["path"] == path).unwrap_or_else(|| panic!("no route {path} in {v}"));
    (e["serve"].as_array().unwrap().len(), e["call"].as_array().unwrap().len())
}

#[test]
fn good_case_joins_prefixes_transitively() {
    let r = app("/api/v1", "/smm", INCLUDE, "/api/v1/smm/posts/${id}/");
    assert_eq!(http_callers(&r), ["fetchPost:http:exact"]);
    assert_eq!(route(&r.routes(), "/api/v1/smm/posts/{}"), (1, 1));
    // The handler reaches its caller in impact, and a route raises the risk level.
    let v = r.impact("get_post").unwrap();
    assert_eq!(v["risk"], "MEDIUM");
    assert_eq!(v["routes"][0]["path"], "/api/v1/smm/posts/{}");
}

#[test]
fn base_url_calls_match_by_suffix_with_low_confidence() {
    let r = app("/api/v1", "/smm", INCLUDE, "${API}/smm/posts/${id}");
    assert_eq!(http_callers(&r), ["fetchPost:http:name"]);
    // Boundary: a single segment is too little evidence.
    let r = app("/api/v1", "/smm", INCLUDE, "${API}/posts");
    assert!(http_callers(&r).is_empty());
}

#[test]
fn fault_changed_prefix_breaks_the_join() {
    let r = app("/api/v1", "/sm", INCLUDE, "/api/v1/smm/posts/1");
    assert!(http_callers(&r).is_empty());
    // The literal `1` is not a placeholder: `/posts/1` does not match `/posts/{}`.
    let r = app("/api/v1", "/smm", INCLUDE, "/api/v1/smm/posts/1");
    assert!(http_callers(&r).is_empty());
}

#[test]
fn fault_swapped_include_direction_breaks_the_join() {
    // `api` included into `smm.router` instead of the other way round: the serve side is
    // mounted nowhere under /api/v1.
    let r = app("/api/v1", "/smm", "router api into=smm.router prefix=", "/api/v1/smm/posts/${id}");
    assert!(http_callers(&r).iter().all(|c| !c.ends_with(":exact")), "{:?}", http_callers(&r));
}

#[test]
fn method_mismatch_is_not_an_edge() {
    let r = app("/api/v1", "/smm", INCLUDE, "/api/v1/smm/posts/${id}");
    r.write("web/x.ts", "def function fetchPost 1 3\nroute call DELETE /api/v1/smm/posts/${id} from=fetchPost line=2\n#\n#\n");
    assert!(http_callers(&r).is_empty());
    // ANY on the call side is compatible.
    r.write("web/x.ts", "def function fetchPost 1 3\nroute call ANY /api/v1/smm/posts/${id} from=fetchPost line=2\n#\n#\n#\n");
    assert_eq!(http_callers(&r), ["fetchPost:http:exact"]);
}

#[test]
fn unmatched_calls_are_listed() {
    let r = app("/api/v1", "/smm", INCLUDE, "/nowhere/at/all");
    let v = r.run(Cmd::Routes { path: Some("/nowhere".into()), method: None }).unwrap();
    assert_eq!(route(&v, "/nowhere/at/all"), (0, 1));
}

/// Handlers `h0`, `h1`... serving `serves`; what one call to `call` reaches, by both ways
/// of asking: `context` (edges) and `routes`.
fn reached(serves: &[&str], call: &str) -> Vec<String> {
    let r = TestRepo::new();
    for (i, p) in serves.iter().enumerate() {
        r.write(&format!("app/h{i}.ts"), &format!("def function h{i} 1 2\nroute serve GET {p} from=h{i} line=1\n"));
    }
    r.write("web/x.ts", &format!("def function go 1 3\nroute call GET {call} from=go line=2\n#\n"));
    r.commit("init");
    let name = |s: &Value| s["name"].as_str().unwrap().to_string();
    let v = r.context("go").unwrap();
    let edges: Vec<String> =
        v["callees"].as_array().unwrap().iter().filter(|c| c["kind"] == "http").map(|c| name(&c["symbol"])).collect();
    let v = r.routes();
    let joined = |x: &&Value| ["call", "serve"].iter().all(|k| !x[*k].as_array().unwrap().is_empty());
    let listed: Vec<String> = v["routes"].as_array().unwrap().iter().filter(joined).map(|x| name(&x["serve"][0])).collect();
    assert_eq!(edges, listed, "`context` and `routes` disagree on {call}");
    edges
}

#[test]
fn catch_all_routes_at_the_boundary() {
    // Zero, one and three segments.
    for (call, many, optional) in [("/docs", false, true), ("/docs/a", true, true), ("/docs/a/${b}/c", true, true)] {
        assert_eq!(!reached(&["/docs/{...path}"], call).is_empty(), many, "{call}");
        assert_eq!(!reached(&["/docs/{...path?}"], call).is_empty(), optional, "{call}");
    }
    assert!(reached(&["/docs/{id}"], "/docs/a/b").is_empty(), "a plain placeholder is one segment");
    // The specific route wins, whatever the order.
    assert_eq!(reached(&["/docs/{...path?}", "/docs/{id}"], "/docs/${id}"), ["h1"]);
    assert_eq!(reached(&["/docs/{id}", "/docs/{...path?}"], "/docs/${id}/x"), ["h1"]);
}

#[test]
fn an_http_edge_has_the_line_of_its_first_call() {
    let r = app("/api/v1", "/smm", INCLUDE, "/api/v1/smm/posts/${id}");
    let call = "route call GET /api/v1/smm/posts/${id} from=fetchPost line=";
    r.write("web/x.ts", &format!("def function fetchPost 1 9\n{call}7\n{call}4\n#\n#\n#\n#\n#\n#\n"));
    let v = r.context("get_post").unwrap();
    let lines: Vec<i64> =
        v["callers"].as_array().unwrap().iter().filter(|c| c["kind"] == "http").map(|c| c["line"].as_i64().unwrap()).collect();
    assert_eq!(lines, [4]);
}

/// Handlers `h0`, `h1`... serving `(method, path)`; the handlers one `method` call reaches.
fn reached_by(serves: &[(&str, &str)], method: &str) -> Vec<String> {
    let r = TestRepo::new();
    for (i, (m, p)) in serves.iter().enumerate() {
        r.write(&format!("app/h{i}.ts"), &format!("def function h{i} 1 2\nroute serve {m} {p} from=h{i} line=1\n"));
    }
    r.write("web/x.ts", &format!("def function go 1 3\nroute call {method} /live/{{id}} from=go line=2\n#\n"));
    r.commit("init");
    let v = r.context("go").unwrap();
    v["callees"].as_array().unwrap().iter().filter(|c| c["kind"] == "http").map(|c| c["symbol"]["name"].as_str().unwrap().to_string()).collect()
}

#[test]
fn a_websocket_call_reaches_only_a_websocket_route() {
    let serves = [("GET", "/live/{id}"), ("WS", "/live/{id}"), ("ANY", "/live/{id}")];
    assert_eq!(reached_by(&serves, "WS"), ["h1"]);
    // Neither a plain GET nor an unknown method lands on the socket.
    assert_eq!(reached_by(&serves, "GET"), ["h0", "h2"]);
    assert_eq!(reached_by(&serves, "ANY"), ["h0", "h2"]);
    assert_eq!(reached_by(&[("WS", "/live/{id}")], "ANY"), Vec::<String>::new());
}

#[test]
fn routes_method_filter_keeps_sockets_apart() {
    let r = TestRepo::new();
    r.write("a.py", "def function ws 1 2\nroute serve WS /live from=ws line=1\ndef function any 3 4\nroute serve ANY /any from=any line=3\ndef function get 5 6\nroute serve GET /plain from=get line=5\n");
    r.commit("init");
    let paths = |m: &str| -> Vec<String> {
        let v = r.run(Cmd::Routes { path: None, method: Some(m.into()) }).unwrap();
        v["routes"].as_array().unwrap().iter().map(|x| x["path"].as_str().unwrap().to_string()).collect()
    };
    assert_eq!(paths("ws"), ["/live"]);
    assert_eq!(paths("GET"), ["/any", "/plain"]);
}
