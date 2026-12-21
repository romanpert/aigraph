//! detect-changes: diff hunks -> innermost symbols, deleted symbols, unmapped files.
mod engine_support;
use engine_support::TestRepo;
use serde_json::Value;

// f: 1..4, class K: 5..12 with method K.m: 7..10; padding lines are real lines.
const BASE: &str = "def function f 1 4\n# f2\n# f3\n# f4\ndef class K 5 12\n# k6\ndef method K.m 7 10\n# m8\n# m9\n# m10\n# k11\n# k12\n# after\n";

fn repo() -> TestRepo {
    let r = TestRepo::new();
    r.write("a.py", BASE);
    r.write("notes.md", "x\n");
    r.commit("init");
    r.index();
    r
}

fn changed(v: &Value) -> Vec<String> {
    let mut out: Vec<String> = v["changed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| format!("{} {}-{}", c["symbol"]["qualname"].as_str().unwrap(), c["lines"][0], c["lines"][1]))
        .collect();
    out.sort();
    out
}

fn edit(from: &str, to: &str) -> Vec<String> {
    let r = repo();
    let new = BASE.replacen(from, to, 1);
    assert_ne!(new, BASE, "fixture edit did nothing");
    r.write("a.py", &new);
    changed(&r.detect(false))
}

#[test]
fn good_case_innermost_symbol() {
    assert_eq!(edit("# m9\n", "# m9x\n"), ["K.m 9-9"]);
    assert_eq!(edit("# f3\n", "# f3x\n"), ["f 3-3"]);
}

#[test]
fn boundary_hunk_ending_on_the_last_line() {
    // Last line of f (4) and the first line outside it (5 = class header).
    assert_eq!(edit("# f4\n", "# f4x\n"), ["f 4-4"]);
    // Last line of the method vs. the class line right after it.
    assert_eq!(edit("# m10\n", "# m10x\n"), ["K.m 10-10"]);
    assert_eq!(edit("# k11\n", "# k11x\n"), ["K 11-11"]);
    // Last class line vs. the module line after it.
    assert_eq!(edit("# k12\n", "# k12x\n"), ["K 12-12"]);
    assert_eq!(edit("# after\n", "# afterx\n"), ["<module> 13-13"]);
}

#[test]
fn hunk_spanning_method_and_class() {
    assert_eq!(edit("# m10\n# k11\n", "# m10x\n# k11x\n"), ["K 11-11", "K.m 10-10"]);
}

#[test]
fn pure_deletion_at_the_edge_belongs_outside() {
    // f is 1..3; line 4 is the gap after it, line 5 the tail.
    const T: &str = "def function f 1 3\n# f2\n# f3\n# gap\n# tail\n";
    let with = |new: &str| {
        let r = TestRepo::new();
        r.write("a.py", T);
        r.commit("init");
        r.index();
        r.write("a.py", new);
        changed(&r.detect(false))
    };
    // Deleting the line right after f's last line does not touch f…
    assert_eq!(with(&T.replace("# gap\n", "")), ["<module> 3-3"]);
    // …deleting a line inside f does (between lines 1 and 2, both f's).
    assert_eq!(with(&T.replace("# f2\n", "")), ["f 1-1"]);
}

#[test]
fn deleted_symbols_and_swapped_sides() {
    let r = repo();
    // Rename K.m -> K.n: the old one is deleted, the new one is changed.
    r.write("a.py", &BASE.replace("def method K.m 7 10", "def method K.n 7 10"));
    let v = r.detect(false);
    let del: Vec<&str> = v["deleted_symbols"].as_array().unwrap().iter().map(|d| d["qualname"].as_str().unwrap()).collect();
    assert_eq!(del, ["K.m"]);
    assert_eq!(changed(&v), ["K.n 7-7"]);
    // Whole file deleted: every symbol of the base version is deleted.
    r.remove("a.py");
    let v = r.detect(false);
    let mut del: Vec<&str> = v["deleted_symbols"].as_array().unwrap().iter().map(|d| d["qualname"].as_str().unwrap()).collect();
    del.sort();
    assert_eq!(del, ["K", "K.m", "f"]);
    assert!(v["changed"].as_array().unwrap().is_empty());
}

#[test]
fn staged_and_working_tree_are_different_questions() {
    let r = repo();
    r.write("a.py", &BASE.replace("# f3\n", "# staged\n"));
    r.git(&["add", "a.py"]);
    r.write("a.py", &BASE.replace("# f3\n", "# staged\n").replace("# m9\n", "# unstaged\n"));
    assert_eq!(changed(&r.detect(false)), ["K.m 9-9", "f 3-3"]);
    // Staged hunks are mapped onto the working-tree index: line 3 is still f's.
    assert_eq!(changed(&r.detect(true)), ["f 3-3"]);
}

#[test]
fn untracked_file_is_all_changed() {
    let r = repo();
    r.write("new.py", "def function born 1 2\n#\n");
    assert_eq!(changed(&r.detect(false)), ["born 1-2"]);
}

#[test]
fn unmapped_files_carry_a_reason() {
    let r = repo();
    r.write("notes.md", "y\n");
    r.write("blob.py", "x\0y\n");
    r.write("big.min.js", "a\n");
    let v = r.detect(false);
    let mut u: Vec<String> = v["unmapped_files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| format!("{}:{}", x["path"].as_str().unwrap(), x["reason"].as_str().unwrap()))
        .collect();
    u.sort();
    assert_eq!(u, ["big.min.js:generated", "blob.py:binary", "notes.md:unsupported_extension"]);
}

#[test]
fn impact_of_a_changed_symbol_is_computed() {
    let r = repo();
    r.write("b.py", "import f a imported=f line=1\ndef function c1 2 3\nref call f 3 from=c1\n");
    r.commit("callers");
    r.write("a.py", &BASE.replace("# f2\n", "# f2x\n"));
    let v = r.detect(false);
    assert_eq!(v["changed"][0]["impact"]["callers"], 1);
    assert_eq!(v["changed"][0]["impact"]["risk"], "LOW");
}

fn paths(v: &Value) -> Vec<String> {
    let mut p: Vec<String> = v["unmapped_files"].as_array().unwrap().iter().map(|u| u["path"].as_str().unwrap().into()).collect();
    p.sort();
    p
}

#[test]
fn line_endings_do_not_matter_in_text_and_do_in_a_binary_file() {
    let r = TestRepo::new();
    r.write("t.md", "a\nb\n");
    r.write("q.bin", "a\0\nb\n");
    r.commit("init");
    r.write("t.md", "a\r\nb\r\n");
    r.write("q.bin", "a\0\r\nb\r\n");
    assert_eq!(paths(&r.detect(false)), ["q.bin"]);
}

#[test]
fn what_a_sparse_checkout_leaves_out_is_not_deleted() {
    let r = TestRepo::new();
    for p in ["in/a.py", "out/b.py"] {
        r.write(p, "def function f 1 1\n");
    }
    r.write("out/n.md", "x\n");
    r.commit("init");
    r.git(&["sparse-checkout", "set", "in"]);
    assert!(!r.root().join("out/b.py").exists());
    let v = r.detect(false);
    assert!(paths(&v).is_empty() && v["deleted_symbols"].as_array().unwrap().is_empty(), "{v}");
    r.remove("in/a.py");
    assert_eq!(r.detect(false)["deleted_symbols"].as_array().unwrap().len(), 1, "a real one still is");
}

#[test]
fn a_repo_with_sha256_ids() {
    let r = TestRepo { dir: tempfile::tempdir().unwrap() };
    r.git(&["init", "-q", "--object-format=sha256"]);
    r.git(&["config", "user.email", "t@example.com"]);
    r.git(&["config", "user.name", "t"]);
    r.git(&["config", "core.autocrlf", "false"]);
    r.write("a.py", "def function f 1 1\n");
    r.write("n.md", "x\n");
    let big = "x".repeat(aigraph::index::MAX_FILE_BYTES as usize + 1);
    r.write("big.md", &big);
    r.commit("init");
    let v = r.detect(false);
    assert!(paths(&v).is_empty() && changed(&v).is_empty(), "{v}");
    r.write("n.md", "y\n");
    r.write("big.md", &format!("{big}y"));
    assert_eq!(paths(&r.detect(false)), ["big.md", "n.md"]);
}
