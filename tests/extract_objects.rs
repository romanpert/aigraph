//! Methods of object literals, anonymous classes and `Enum.Member` reads, TS and Python:
//! exact facts for good inputs, and the cases that must stay quiet.

#[path = "fixtures/support.rs"]
mod support;
use support::{out, plant};

const TS: &str = "apps/web/src/x.ts";
const PY: &str = "app/x.py";

fn has(o: &str, line: &str) {
    assert!(o.lines().any(|l| l == line), "missing {line:?} in\n{o}");
}

fn lacks(o: &str, what: &str) {
    assert!(!o.lines().any(|l| l.contains(what)), "unexpected {what:?} in\n{o}");
}

fn syms(o: &str) -> Vec<&str> {
    o.lines().filter(|l| l.starts_with("sym ")).collect()
}

const API: &str = "export const api = {
  list() { return load(); },
  get: async (id) => fetchIt(id),
  nested: { del() { gone(); } },
  name: \"x\",
  retries: 3,
};
";

// ---- object literals ---------------------------------------------------------

#[test]
fn object_methods_are_symbols_under_their_variable() {
    let o = out(TS, API);
    has(&o, "sym Method api.list 2-2 parent=api exported sig=\"list() { return load(); }\"");
    has(&o, "sym Method api.get 3-3 parent=api exported sig=\"get: async (id) => fetchIt(id)\"");
    has(&o, "sym Variable api.nested 4-4 parent=api exported sig=\"nested: { del() { gone(); } }\"");
    has(&o, "sym Method api.nested.del 4-4 parent=api.nested exported sig=\"del() { gone(); }\"");
    has(&o, "ref Call load recv=- from=api.list line=2");
    has(&o, "ref Call fetchIt recv=- from=api.get line=3");
    has(&o, "ref Call gone recv=- from=api.nested.del line=4");
    lacks(&o, "api.name");
    lacks(&o, "api.retries");
}

#[test]
fn a_plain_data_object_makes_no_symbols() {
    let o = out(TS, "export const cfg = { a: 1, b: { c: [1, 2] }, d: \"s\" };\n");
    assert_eq!(syms(&o), vec!["sym Variable cfg 1-1 parent=- exported sig=\"export const cfg = { a: 1, b: { c: [1, 2] }, d: \\\"s\\\" };\""]);
}

#[test]
fn keys_strings_numbers_accessors_and_duplicates() {
    let src = "export const o = {
  'a-b'() {},
  1: () => {},
  [\"lit\"]() {},
  [dyn]() {},
  ''() {},
  get v() { return 1; },
  set v(x) {},
  ...base,
  dup() {},
  dup() {},
};
";
    let o = out(TS, src);
    for q in ["o.a-b", "o.1", "o.lit", "o.v", "o.v#2", "o.dup", "o.dup#2"] {
        assert!(syms(&o).iter().any(|l| l.starts_with(&format!("sym Method {q} "))), "{q} in\n{o}");
    }
    lacks(&o, "dyn");
    assert_eq!(syms(&o).len(), 8, "{o}"); // o, a-b, 1, lit, v, v#2, dup, dup#2; neither [dyn] nor ''""")
}

#[test]
fn export_default_object_is_the_default_symbol() {
    let o = out(TS, "export default {\n  setup() { init(); },\n};\n");
    has(&o, "sym Variable (default) 1-3 parent=- exported sig=\"export default {\"");
    has(&o, "sym Method (default).setup 2-2 parent=(default) exported sig=\"setup() { init(); }\"");
    has(&o, "ref Call init recv=- from=(default).setup line=2");
}

#[test]
fn objects_in_call_arguments_are_named_by_the_callee_or_the_variable() {
    let src = "export const useStore = create((set) => ({
  inc: () => set(bump),
}));
defineX({ setup() { go(); } });
export default defineY({ run() {} });
";
    let o = out(TS, src);
    has(&o, "sym Method useStore.inc 2-2 parent=useStore exported sig=\"inc: () => set(bump)\"");
    has(&o, "sym Variable defineX() 4-4 parent=- sig=\"defineX({ setup() { go(); } })\"");
    has(&o, "sym Method defineX().setup 4-4 parent=defineX() sig=\"setup() { go(); }\"");
    has(&o, "sym Variable (default) 5-5 parent=- exported sig=\"export default defineY({ run() {} });\"");
    has(&o, "sym Method (default).run 5-5 parent=(default) exported sig=\"run() {}\"");
}

#[test]
fn objects_in_calls_inside_functions_and_tests_stay_quiet() {
    let o = out(TS, "function f() { register({ a() {} }); }\n");
    lacks(&o, "Method");
    let o = out("apps/web/src/x.test.ts", "register({ a() {} });\n");
    lacks(&o, "Method");
    has(&out(TS, "register({ a() {} });\n"), "sym Method register().a 1-1 parent=register() sig=\"a() {}\"");
    let o = out(TS, "function f() { const h = { a() {} }; }\n");
    lacks(&o, "Method");
    // a local inside a callback at module level is not module code
    lacks(&out(TS, "it('x', () => { const r = rig({ a: () => 1 }); const o = { b() {} }; });\n"), "Method");
    lacks(&out(TS, "export const f = () => { const o = { b() {} }; };\n"), "Method");
    lacks(&out(TS, "describe('x', () => { register({ a() {} }); });\n"), "Method");
    lacks(&out(TS, "export const s = [create(() => ({ inc() {} }))];\n"), "Method");
}

#[test]
fn objects_nest_four_levels_as_symbols_and_no_more() {
    let at = |levels: usize| out(TS, &format!("export const d = {}{}{};\n", "{ a: ".repeat(levels), "{ f() {} }", " }".repeat(levels)));
    has(&at(3), "sym Method d.a.a.a.f 1-1 parent=d.a.a.a exported sig=\"f() {}\"");
    lacks(&at(4), "Method");
}

#[test]
fn a_deep_object_beside_a_function_is_data_past_the_limit() {
    let o = out(TS, "export const d = { a: { a: { a: { f() {}, b: { g() {} } } } } };\n");
    has(&o, "sym Method d.a.a.a.f 1-1 parent=d.a.a.a exported sig=\"f() {}\"");
    lacks(&o, "d.a.a.a.b");
}

#[test]
fn nesting_and_size_are_bounded() {
    let deep = format!("export const d = {}{}{};\n", "{ a: ".repeat(5000), "() => 1", " }".repeat(5000));
    let o = out(TS, &deep);
    assert!(syms(&o).len() < 10, "{}", syms(&o).len());
    let wide: String = (0..3000).map(|i| format!("  k{i}: () => {i},\n")).collect();
    let o = out(TS, &format!("export const big = {{\n{wide}}};\n"));
    assert_eq!(syms(&o).len(), 3001);
    let long = "x".repeat(5000);
    let o = out(TS, &format!("export const o = {{ {long}() {{}} }};\n"));
    assert!(syms(&o).iter().all(|l| l.len() < 700), "unbounded qualname");
}

// ---- anonymous classes --------------------------------------------------------

#[test]
fn anonymous_classes_get_symbols_and_methods() {
    let src = "foo(class { m() { a(); } });
export function mixin(Base) {
  return class extends Base { n() { b(); } };
}
";
    let o = out(TS, src);
    has(&o, "sym Class foo() 1-1 parent=- sig=\"class { m() { a(); } }\"");
    has(&o, "sym Method foo().m 1-1 parent=foo() sig=\"m() { a(); }\"");
    has(&o, "sym Class mixin.(anonymous) 3-3 parent=mixin bases=[\"Base\"] sig=\"class extends Base { n() { b(); } }\"");
    has(&o, "sym Method mixin.(anonymous).n 3-3 parent=mixin.(anonymous) sig=\"n() { b(); }\"");
    has(&o, "ref Call b recv=- from=mixin.(anonymous).n line=3");
}

#[test]
fn named_anonymous_classes_keep_working() {
    let o = out(TS, "export default class { m() {} }\nconst X = class { n() {} };\n");
    has(&o, "sym Class default 1-1 parent=- exported sig=\"export default class { m() {} }\"");
    has(&o, "sym Method default.m 1-1 parent=default exported sig=\"m() {}\"");
    has(&o, "sym Class X 2-2 parent=- sig=\"const X = class { n() {} };\"");
}

// ---- Enum.Member -----------------------------------------------------------------

const ENUM_TS: &str = "enum Color { Red, Green }
export function f(c: number) {
  if (c === Color.Red) { return Color[\"Green\"]; }
  return ns.Color.Red.toString();
}
const g = (x = Color.Green) => x;
";

#[test]
fn reading_a_ts_enum_member_is_a_member_ref_to_the_enum() {
    let o = out(TS, ENUM_TS);
    has(&o, "ref Member Color recv=- from=f line=3");
    has(&o, "ref Member Color recv=ns from=f line=4");
    has(&o, "ref Member Color recv=- from=g line=6");
    assert_eq!(o.lines().filter(|l| l.starts_with("ref Member Color recv=- from=f ")).count(), 1, "one per symbol and name:\n{o}");
}

#[test]
fn member_reads_that_are_not_enum_like_stay_quiet() {
    let o = out(TS, "export function f(a, B) {\n  a.b.c; this.X.y; Math.PI; B.z; obj.method(); Color.make();\n  return a.Foo;\n}\n");
    lacks(&o, "Member");
}

const ENUM_PY: &str = "from enum import Enum
class Color(Enum):
    RED = 1
def f(c=Color.RED):
    if c == Color.RED:
        return {Color.RED: Color['RED']}
    return mod.Color.RED.value
match x:
    case Color.RED:
        pass
";

#[test]
fn reading_a_python_enum_member_is_a_member_ref_to_the_enum() {
    let o = out(PY, ENUM_PY);
    has(&o, "ref Member Color recv=- from=f line=4");
    has(&o, "ref Member Color recv=mod from=f line=7");
    has(&o, "ref Member Color recv=- from=- line=9");
    assert_eq!(o.lines().filter(|l| l.starts_with("ref Member Color recv=- from=f ")).count(), 1, "one per symbol and name:\n{o}");
}

#[test]
fn python_attribute_reads_that_are_not_enum_like_stay_quiet() {
    let src = "def f(self, a):\n    self.Color.x; a.b.c; os.path.join; Color.make(); a.Foo\n    return cls.Kind.z\n";
    lacks(&out(PY, src), "Member");
    // a subscript that is not a string is not a lookup by name
    lacks(&out(PY, "def f(i):\n    return Color[i]\n"), "Member");
    lacks(&out(TS, "export function f(i) { return Color[i]; }\n"), "Member");
    has(&out(PY, "def f():\n    return Color['RED']\n"), "ref Member Color recv=- from=f line=2");
}

// ---- planted faults ------------------------------------------------------------------

#[test]
fn fault_constant_nested_depth_limit() {
    // the nested object is a symbol one level down, and stops being one when it holds no function
    let o = out(TS, &plant(API, "del() { gone(); }", "del: 1"));
    lacks(&o, "api.nested");
}

#[test]
fn fault_swapped_call_argument_owner() {
    // a call that is the variable's value names its members after the variable, not the callee
    let src = "export const s = create(() => ({ inc() {} }));\n";
    has(&out(TS, src), "sym Method s.inc 1-1 parent=s exported sig=\"inc() {}\"");
    let bad = plant(src, "= create(", "= wrap(create(").replace(");\n", "));\n");
    has(&out(TS, &bad), "sym Method s.create().inc 1-1 parent=s.create() sig=\"inc() {}\"");
}

#[test]
fn fault_boundary_enum_name_of_one_letter() {
    has(&out(TS, "function f() { return C.A; }\n"), "ref Member C recv=- from=f line=1");
    lacks(&out(TS, "function f() { return CC.A; }\n"), "Member");
}
