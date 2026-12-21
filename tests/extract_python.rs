//! Python extractor: one good fixture per fact family with its exact facts, then three
//! planted faults (constant, swap, boundary) that must each change the output.

#[path = "fixtures/support.rs"]
mod support;
use support::{assert_golden, assert_moved, facts, out, plant, read};

const P: &str = "apps/core/src/x.py";

// ---- symbols ---------------------------------------------------------------

#[test]
fn symbols_good() {
    assert_golden(&out(P, &read("python/symbols.py")), "golden/symbols.py.txt");
}

#[test]
fn symbols_fault_constant_line_shift() {
    let src = read("python/symbols.py");
    let bad = plant(&src, "not_a_symbol = 3\n", "not_a_symbol = 3\n\n");
    assert_moved(
        &out(P, &src),
        &out(P, &bad),
        "sym Class PieceIn.Config 18-21 parent=PieceIn exported sig=\"class Config:\"",
        "sym Class PieceIn.Config 19-22 parent=PieceIn exported sig=\"class Config:\"",
    );
}

#[test]
fn symbols_fault_swapped_nesting() {
    let src = read("python/symbols.py");
    let bad = plant(&src, "    class Config:\n        class Deep:", "    class Deep:\n        class Config:");
    assert_moved(
        &out(P, &src),
        &out(P, &bad),
        "sym Method PieceIn.Config.Deep.third 20-21 parent=PieceIn.Config.Deep exported sig=\"def third(self):\"",
        "sym Method PieceIn.Deep.Config.third 20-21 parent=PieceIn.Deep.Config exported sig=\"def third(self):\"",
    );
}

#[test]
fn symbols_fault_boundary_class_becomes_function() {
    // Method vs Function is decided by the innermost scope, three levels down.
    let src = read("python/symbols.py");
    let bad = plant(&src, "        class Deep:", "        def Deep():");
    assert_moved(
        &out(P, &src),
        &out(P, &bad),
        "sym Method PieceIn.Config.Deep.third 20-21 parent=PieceIn.Config.Deep exported sig=\"def third(self):\"",
        "sym Function PieceIn.Config.Deep.third 20-21 parent=PieceIn.Config.Deep sig=\"def third(self):\"",
    );
}

// ---- imports ---------------------------------------------------------------

#[test]
fn imports_good() {
    assert_golden(&out(P, &read("python/imports.py")), "golden/imports.py.txt");
}

#[test]
fn package_init_reexports() {
    let src = read("python/pkg/__init__.py");
    assert_golden(&out("pkg/__init__.py", &src), "golden/init.py.txt");
    // The same file under another name re-exports nothing.
    assert!(!out("pkg/other.py", &src).contains("reexport"));
}

#[test]
fn imports_fault_constant_module() {
    let src = read("python/imports.py");
    assert_moved(
        &out(P, &src),
        &out(P, &plant(&src, "import a.b.c", "import a.b.d")),
        "import local=a.b.c module=a.b.c imported=- level=0 line=3",
        "import local=a.b.d module=a.b.d imported=- level=0 line=3",
    );
}

#[test]
fn imports_fault_swapped_alias() {
    let src = read("python/imports.py");
    assert_moved(
        &out(P, &src),
        &out(P, &plant(&src, "User as Person", "Person as User")),
        "import local=Person module=models imported=User level=1 line=7",
        "import local=User module=models imported=Person level=1 line=7",
    );
}

#[test]
fn imports_fault_boundary_level_and_empty_all() {
    let src = read("python/imports.py");
    assert_moved(
        &out(P, &src),
        &out(P, &plant(&src, "from . import helpers", "from ... import helpers")),
        "import local=helpers module= imported=helpers level=1 line=6",
        "import local=helpers module= imported=helpers level=3 line=6",
    );
    let init = read("python/pkg/__init__.py");
    let empty = plant(&init, "[\"Task\", \"run_task\"]", "[]");
    assert_eq!(facts("pkg/__init__.py", init.as_bytes()).exports.unwrap(), ["Task", "run_task"]);
    assert_eq!(facts("pkg/__init__.py", empty.as_bytes()).exports, Some(vec![]), "an explicit empty list");
}

#[test]
fn dunder_all_is_a_list_or_unknown() {
    let all = |src: &str| facts("m.py", src.as_bytes()).exports;
    let ab = Some(vec!["a".to_string(), "b".to_string()]);
    assert_eq!(all("x = 1\n"), None);
    assert_eq!(all("__all__ = (\n    'a',  # why\n    'b',\n)\n"), ab);
    assert_eq!(all("__all__ = ['a']\n__all__ += ['b']\n"), ab);
    // Computed: a partial list would hide names that are there.
    assert_eq!(all("__all__ = ['a'] + other.__all__\n"), None);
    assert_eq!(all("__all__ = ['a']\n__all__ += other.__all__\n"), None);
    assert_eq!(all("__all__ = ['a']\n__all__.extend(other.__all__)\n"), None);
    assert_eq!(all("__all__ = ['a', NAME]\n"), None);
}

// ---- refs ------------------------------------------------------------------

#[test]
fn refs_good() {
    assert_golden(&out(P, &read("python/refs.py")), "golden/refs.py.txt");
}

#[test]
fn refs_fault_constant_receiver() {
    let src = read("python/refs.py");
    assert_moved(
        &out(P, &src),
        &out(P, &plant(&src, "self.repo.save(", "self.store.save(")),
        "ref Call save recv=self.repo from=Repo.save line=11",
        "ref Call save recv=self.store from=Repo.save line=11",
    );
}

#[test]
fn refs_fault_swapped_name_and_receiver() {
    let src = read("python/refs.py");
    assert_moved(
        &out(P, &src),
        &out(P, &plant(&src, "svc.load_pieces(", "load_pieces.svc(")),
        "ref Call load_pieces recv=svc from=handler line=18",
        "ref Call svc recv=load_pieces from=handler line=18",
    );
}

#[test]
fn refs_fault_boundary_name_leaves_the_local_scope() {
    // `on_done` is a callback until the function binds it itself.
    let src = read("python/refs.py");
    let good = out(P, &src);
    let bad = out(P, &plant(&src, "limit: int = 10", "on_done: int = 10"));
    assert_eq!(good.matches("ref Reference on_done").count(), 2);
    assert_eq!(bad.matches("ref Reference on_done").count(), 0);
}

// ---- routes ----------------------------------------------------------------

#[test]
fn routes_good() {
    assert_golden(&out(P, &read("python/routes.py")), "golden/routes.py.txt");
}

#[test]
fn routes_fault_constant_prefix() {
    let src = read("python/routes.py");
    assert_moved(
        &out(P, &src),
        &out(P, &plant(&src, "\"/api/v1/smm\"", "\"/api/v1/smn\"")),
        "route Serve GET /overview router=router prefix=/api/v1/smm from=overview line=8",
        "route Serve GET /overview router=router prefix=/api/v1/smn from=overview line=8",
    );
}

#[test]
fn routes_fault_swapped_include_sides() {
    let src = read("python/routes.py");
    assert_moved(
        &out(P, &src),
        &out(P, &plant(&src, "app.include_router(router)", "router.include_router(app)")),
        "router router into=app prefix=- line=41",
        "router app into=router prefix=- line=41",
    );
}

#[test]
fn routes_fault_boundary_decorator_on_last_line() {
    let src = read("python/routes.py");
    let good = facts(P, src.as_bytes());
    let bad = facts(P, format!("{src}\n@router.get(\"/last\")").as_bytes());
    assert!(good.errors.is_empty());
    assert!(!bad.errors.is_empty(), "a dangling decorator is a parse error");
    assert!(bad.routes.iter().all(|r| r.path != "/last"), "no handler, no route");
    assert_eq!(bad.routes.len(), good.routes.len(), "the rest of the file survives");
}

#[test]
fn fstring_path_unescapes_braces_and_plain_string_does_not() {
    let route = |q: &str| facts(P, format!("@router.get({q})\ndef f(): ...\n").as_bytes()).routes[0].path.clone();
    assert_eq!(route("f\"/{z.ZOOM}/{{x}}.pbf\""), "/{z.ZOOM}/{x}.pbf");
    assert_eq!(route("\"/{{x}}.pbf\""), "/{{x}}.pbf");
}

#[test]
fn routes_fault_boundary_empty_methods() {
    let src = read("python/routes.py");
    assert_moved(
        &out(P, &src),
        &out(P, &plant(&src, "methods=[\"GET\", \"HEAD\"]", "methods=[]")),
        "route Serve HEAD /health router=admin prefix=- from=health line=21",
        "route Serve ANY /health router=admin prefix=- from=health line=21",
    );
}
