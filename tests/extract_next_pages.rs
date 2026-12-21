//! Next.js Pages Router API routes (`pages/api/**`): the default export serves, method `ANY`.

#[path = "fixtures/support.rs"]
mod support;
use support::{assert_golden, out, plant, read};

const P: &str = "apps/web/src/pages/api/users/[id].ts";

fn serves(path: &str, src: &str) -> Vec<String> {
    out(path, src).lines().filter(|l| l.starts_with("route Serve")).map(String::from).collect()
}

#[test]
fn pages_api_good() {
    assert_golden(&out(P, &read("web/pages_api.ts")), "golden/pages_api.ts.txt");
}

#[test]
fn pages_api_every_shape_of_default_export() {
    let shapes = [
        ("export default function handler(req, res) { res.end(); }\n", "handler"),
        ("export default async function (req, res) { res.end(); }\n", "default"),
        ("const handler = (req, res) => res.end();\nexport default handler;\n", "handler"),
        ("function handler(req, res) { res.end(); }\nexport default withAuth(handler);\n", "handler"),
        ("function handler(req, res) { res.end(); }\nexport default withAuth(withLog(handler), { x: 1 });\n", "handler"),
        ("export default (req, res) => { res.end(); };\n", "default"),
        ("function h(req, res) { res.end(); }\nexport { h as default };\n", "h"),
        ("export default withAuth(async (req, res) => res.end());\n", "-"),
    ];
    for (src, from) in shapes {
        for ext in ["ts", "tsx", "js", "jsx"] {
            let got = serves(&format!("pages/api/x.{ext}"), src);
            assert_eq!(got.len(), 1, "{src} {ext}: {got:?}");
            assert!(got[0].starts_with("route Serve ANY /api/x router=- prefix=- "), "{got:?}");
            assert!(got[0].contains(&format!(" from={from} ")), "{src}: {got:?}");
        }
    }
}

#[test]
fn pages_api_paths() {
    let src = "export default function handler() {}\n";
    for (file, route) in [
        ("apps/web/pages/api/users/[id].ts", "/api/users/{id}"),
        ("src/pages/api/index.ts", "/api"),
        ("pages/api/users/index.js", "/api/users"),
        ("pages/api/[...slug].tsx", "/api/{...slug}"),
        ("pages/api/a/[[...slug]].jsx", "/api/a/{...slug?}"),
        ("pages/api/v1/health.ts", "/api/v1/health"),
    ] {
        let got = serves(file, src);
        assert_eq!(got.len(), 1, "{file}");
        assert!(got[0].starts_with(&format!("route Serve ANY {route} ")), "{file}: {got:?}");
    }
}

#[test]
fn pages_api_not_a_route() {
    let src = "export default function handler() {}\n";
    for file in [
        "pages/index.ts",
        "pages/about.tsx",
        "src/pages/users/[id].tsx",
        "pages/api/x.d.ts",
        "pages/api/x.test.ts",
        "pages/api/x.spec.js",
        "pages/api/__tests__/x.ts",
        "pages/api/_middleware.ts",
        "pages/apiary/x.ts",
        "mypages/api/x.ts",
        "pages/api.ts",
        "pages/api/x.py",
    ] {
        assert!(serves(file, src).is_empty(), "{file}");
    }
    // No default export, no handler: named exports are not the Pages Router's.
    assert!(serves("pages/api/x.ts", "export function GET() {}\nexport const config = {};\n").is_empty());
    // The App Router keeps its verbs and its `route.ts`.
    assert_eq!(serves("app/api/x/route.ts", "export function GET() {}\n").len(), 1);
    assert!(serves("app/api/x/route.ts", "export default function handler() {}\n").is_empty());
}

#[test]
fn pages_api_fault_constant_method_and_path() {
    let src = read("web/pages_api.ts");
    let good = serves(P, &src);
    assert_eq!(good.len(), 1);
    assert!(good[0].contains("ANY /api/users/{id} "));
    // A file renamed out of `api` stops serving.
    assert!(serves("apps/web/src/pages/apis/users/[id].ts", &src).is_empty());
    // The handler named in the wrapper is the one that serves.
    let bad = serves(P, &plant(&src, "withAuth(handler)", "withAuth(other)"));
    assert!(bad[0].contains(" from=- "), "{bad:?}");
}
