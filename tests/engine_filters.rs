//! Files git stores in another form than the one on disk (Git LFS, clean filters, `ident`,
//! `working-tree-encoding`): unchanged ones are not listed, ones aigraph cannot judge say
//! so, and nothing the repo configures ever runs.
mod engine_support;
use aigraph::cli::Cmd;
use engine_support::TestRepo;
use serde_json::Value;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, SystemTime};

/// `path:reason` of every unmapped file, sorted.
fn unmapped(v: &Value) -> Vec<String> {
    let one = |x: &Value| format!("{}:{}", x["path"].as_str().unwrap(), x["reason"].as_str().unwrap());
    let mut u: Vec<String> = v["unmapped_files"].as_array().unwrap().iter().map(one).collect();
    u.sort();
    u
}

fn changed(v: &Value) -> Vec<&str> {
    v["changed"].as_array().unwrap().iter().map(|c| c["symbol"]["qualname"].as_str().unwrap()).collect()
}

/// Longer than one tick of any file system clock.
fn tick() {
    std::thread::sleep(Duration::from_millis(30));
}

/// Long enough for what is on disk to be taken as seen (`index::is_settled`): the next call
/// does not list the repo again because it is young.
fn settle() {
    std::thread::sleep(Duration::from_millis(2100));
}

fn mtime(p: &Path) -> SystemTime {
    std::fs::metadata(p).unwrap().modified().unwrap()
}

fn set_mtime(p: &Path, t: SystemTime) {
    std::fs::File::options().write(true).open(p).unwrap().set_modified(t).unwrap();
}

/// Commit `files` under `attributes`, stored through a filter that turns `live` into `kept`.
fn filtered(attributes: &str, files: &[(&str, &str)]) -> TestRepo {
    let r = TestRepo::new();
    r.git(&["config", "filter.up.clean", "sed s/live/kept/"]);
    r.git(&["config", "filter.up.smudge", "sed s/kept/live/"]);
    r.write(".gitattributes", attributes);
    for (p, text) in files {
        r.write(p, text);
    }
    tick(); // the index must be younger than the files, or git itself would not trust it
    r.commit("init");
    r
}

const BODY: &str = "def function big 1 2\n# the real content\n";

fn pointer(body: &str) -> String {
    use sha2::{Digest, Sha256};
    let oid = aigraph::store::hex(&Sha256::digest(body.as_bytes()));
    format!("version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize {}\n", body.len())
}

/// Files committed as `text` (normally a pointer) and then marked as Git LFS files.
fn lfs(files: &[(&str, &str)]) -> TestRepo {
    let r = TestRepo::new();
    // Whatever Git LFS set up on this machine stays out of the test.
    for (k, v) in [("clean", "cat"), ("smudge", "cat"), ("process", ""), ("required", "false")] {
        r.git(&["config", &format!("filter.lfs.{k}"), v]);
    }
    r.write(".gitattributes", "*.bin filter=lfs diff=lfs merge=lfs -text\n*.py filter=lfs\n");
    for (p, text) in files {
        r.write(p, text);
    }
    r.commit("init");
    tick();
    r
}

#[test]
fn an_lfs_file_with_its_real_content_is_not_a_change() {
    let r = lfs(&[("a.bin", &pointer(BODY)), ("b.py", &pointer(BODY)), ("still.bin", &pointer(BODY))]);
    r.write("a.bin", BODY);
    r.write("b.py", BODY);
    let v = r.detect(false);
    assert!(unmapped(&v).is_empty(), "{v}");
    assert!(changed(&v).is_empty(), "{v}");
}

#[test]
fn an_lfs_file_with_other_content_is_a_change() {
    let r = lfs(&[("same_size.bin", &pointer(BODY)), ("longer.bin", &pointer(BODY)), ("b.py", &pointer(BODY))]);
    r.write("same_size.bin", &BODY.replace("real", "fake"));
    r.write("longer.bin", &format!("{BODY}#\n"));
    r.write("b.py", &BODY.replace("real", "fake"));
    let v = r.detect(false);
    // `b.py` is mapped, but its base is a pointer: what it had before is not known.
    assert_eq!(unmapped(&v), ["b.py:filtered", "longer.bin:unsupported_extension", "same_size.bin:unsupported_extension"]);
    assert_eq!(changed(&v), ["big"]);
}

#[test]
fn symbols_deleted_from_an_lfs_source_are_not_lost_in_silence() {
    let base_side = |v: &Value| v["unmapped_files"][0]["side"] == "base";
    let r = lfs(&[("b.py", &pointer(BODY))]);
    r.write("b.py", "def function other 1 1\n");
    let v = r.detect(false);
    assert!(unmapped(&v) == ["b.py:filtered"] && base_side(&v), "{v}");
    r.remove("b.py");
    let v = r.detect(false);
    assert!(unmapped(&v) == ["b.py:filtered"] && base_side(&v), "{v}");
    // Staged, both sides are pointers.
    r.write("b.py", &pointer("another"));
    r.git(&["add", "b.py"]);
    assert_eq!(unmapped(&r.detect(true)), ["b.py:filtered"]);
}

/// What is known about a file must not depend on what was asked before.
#[test]
fn what_was_proven_ends_with_the_attributes_it_was_proven_under() {
    for asked_before in [false, true] {
        for file in [".gitattributes", ".git/info/attributes"] {
            let r = lfs(&[("a.bin", &pointer(BODY)), ("b.py", &pointer(BODY))]);
            let rules = std::fs::read_to_string(r.root().join(".gitattributes")).unwrap();
            if file != ".gitattributes" {
                r.write(".gitattributes", "# none\n");
                r.commit("moved");
                r.write(file, &rules);
                tick();
            }
            r.write("a.bin", BODY);
            r.write("b.py", BODY);
            if asked_before {
                assert_eq!(unmapped(&r.detect(false)), Vec::<String>::new());
            }
            r.write(file, "# no filters now\n");
            let v = r.detect(false);
            assert!(unmapped(&v).contains(&"a.bin:unsupported_extension".into()), "{file} {asked_before} {v}");
            assert_eq!(changed(&v), ["big"], "{file} {asked_before}");
        }
    }
}

#[test]
fn another_file_with_the_same_size_and_mtime_is_not_the_clean_one() {
    let r = filtered("*.dat filter=up\n", &[("a.dat", "live\n")]);
    let (a, b) = (r.root().join("a.dat"), r.root().join("b.tmp"));
    std::fs::write(&b, "dead\n").unwrap();
    set_mtime(&b, mtime(&a));
    std::fs::rename(&b, &a).unwrap();
    assert!(r.git(&["status", "--porcelain"]).contains("a.dat"), "git sees it");
    assert_eq!(unmapped(&r.detect(false)), ["a.dat:filtered"]);
}

#[test]
fn a_hostile_pointer_is_harmless_and_never_hides_a_file() {
    let good = pointer(BODY);
    let bad = [
        good.replace("size 40", "size 18446744073709551616"),
        good.replace("size 40", "size +42"),
        good.replace("sha256:", "sha512:"),
        format!("{good}ext-0-x sha256:{}\n", "0".repeat(64)),
        format!("{good}{}", "\n".repeat(5000)),
        "version https://git-lfs.github.com/spec/v1\n".into(),
        good.replace("size 40", "size 9223372036854775807"),
    ];
    assert_eq!(BODY.len(), 40, "the fixture edits the size line");
    let names: Vec<String> = (0..bad.len()).map(|i| format!("{i}.bin")).collect();
    let files: Vec<(&str, &str)> = names.iter().zip(&bad).map(|(n, b)| (n.as_str(), b.as_str())).collect();
    let r = lfs(&files);
    for n in &names {
        r.write(n, BODY);
    }
    let mut want: Vec<String> = names.iter().map(|n| format!("{n}:filtered")).collect();
    want[6] = "6.bin:unsupported_extension".into(); // well formed, and not this file's size
    assert_eq!(unmapped(&r.detect(false)), want);
}

#[test]
fn an_untouched_file_under_a_clean_filter_is_not_a_change() {
    let r = filtered("*.dat filter=up\n*.py filter=up\n", &[("a.dat", "live\n"), ("b.py", "def function live 1 1\n")]);
    assert_eq!(r.git(&["show", "HEAD:a.dat"]), "kept\n", "the filter did run on commit");
    settle();
    let v = r.detect(false);
    assert!(unmapped(&v).is_empty(), "{v}");
    assert!(changed(&v).is_empty(), "{v}");
    // Rewritten with the same bytes: known by content now, whatever its stat says.
    tick();
    r.write("a.dat", "live\n");
    r.write("b.py", "def function live 1 1\n");
    let v = r.detect(false);
    assert!(unmapped(&v).is_empty() && changed(&v).is_empty(), "{v}");
    // A new file has the repo listed again: what was proven stays, the attributes are the same.
    r.write("new/n.md", "x\n");
    assert_eq!(unmapped(&r.detect(false)), ["new/n.md:unsupported_extension"]);
    // They change, and some time passes before the next call: it is not proven any more.
    r.write(".gitattributes", "# none\n");
    settle();
    let v = r.detect(false);
    assert!(unmapped(&v).contains(&"a.dat:unsupported_extension".to_string()), "{v}");
}

#[test]
fn a_filtered_file_whose_stat_moved_is_listed_as_filtered() {
    let r = filtered("*.dat filter=up\n*.py filter=up\n", &[("a.dat", "live\n"), ("b.py", "def function live 1 1\n")]);
    tick();
    r.write("a.dat", "evil\n"); // same size
    r.write("b.py", "def function evil 1 1\n");
    let v = r.detect(false);
    assert_eq!(unmapped(&v), ["a.dat:filtered", "b.py:filtered"]);
    assert_eq!(changed(&v), ["evil"], "still mapped as well as it can be: {v}");
}

#[test]
fn a_staged_filtered_file_is_a_certain_change() {
    let r = filtered("*.dat filter=up\n", &[("a.dat", "live\n")]);
    r.write("a.dat", "live and more\n");
    tick();
    r.git(&["add", "a.dat"]);
    assert_eq!(unmapped(&r.detect(false)), ["a.dat:unsupported_extension"]);
    assert_eq!(unmapped(&r.detect(true)), ["a.dat:unsupported_extension"]);
}

#[test]
fn a_racily_clean_entry_proves_nothing() {
    let edit = |index_after: Duration, evil: bool| {
        let r = filtered("*.dat filter=up\n", &[("a.dat", "live\n")]);
        let file = r.root().join("a.dat");
        let t = mtime(&file);
        if evil {
            r.write("a.dat", "evil\n");
            set_mtime(&file, t); // edited within the same clock tick, at the same size
        }
        set_mtime(&r.root().join(".git").join("index"), t + index_after);
        unmapped(&r.detect(false))
    };
    assert_eq!(edit(Duration::ZERO, true), ["a.dat:filtered"]);
    assert_eq!(edit(Duration::ZERO, false), ["a.dat:filtered"], "as young as the index: not trusted");
    // The fixture is right: one step later git trusts the entry, and so does aigraph. (Not
    // with the edit: on Unix setting the mtime moves the ctime, and then neither trusts it.)
    assert!(edit(Duration::from_micros(1), false).is_empty());
}

#[test]
fn an_entry_git_marked_to_read_again_proves_nothing() {
    let r = filtered("*.dat filter=up\n", &[("a.dat", "live\n")]);
    let file = r.root().join("a.dat");
    let t = mtime(&file);
    r.write("a.dat", "evil\n"); // edited within the same clock tick
    set_mtime(&file, t);
    set_mtime(&r.root().join(".git").join("index"), t);
    r.write("n.md", "x\n");
    r.git(&["add", "n.md"]); // git rewrites its index and sets the recorded size to 0
    assert!(r.git(&["ls-files", "--debug", "a.dat"]).contains("size: 0"), "the fixture is right");
    assert_eq!(unmapped(&r.detect(false)), ["a.dat:filtered", "n.md:unsupported_extension"]);
    r.write("a.dat", ""); // a file of the size git put there
    set_mtime(&file, t);
    assert_eq!(unmapped(&r.detect(false)), ["a.dat:filtered", "n.md:unsupported_extension"]);
}

#[test]
fn an_intent_to_add_entry_proves_nothing() {
    let r = filtered("*.dat filter=up\n", &[("a.dat", "")]);
    r.git(&["rm", "-q", "--cached", "a.dat"]);
    r.write("a.dat", "live\n");
    tick();
    r.git(&["add", "-N", "a.dat"]); // recorded as the empty blob, like HEAD, and with no stat
    assert_eq!(unmapped(&r.detect(false)), ["a.dat:filtered"]);
}

#[test]
fn ident_and_encoding_are_filters_and_line_endings_are_not() {
    let attrs = "*.id ident\n*.u16 working-tree-encoding=UTF-16LE\n*.crlf text eol=crlf\n*.off -filter -ident\n";
    let utf16 = |s: &str| s.encode_utf16().flat_map(|c| (c as u8 as char).to_string().into_bytes().into_iter().chain([(c >> 8) as u8])).collect::<Vec<u8>>();
    let r = filtered(attrs, &[("a.id", "$Id: 123 $\n"), ("b.u16", &String::from_utf8(utf16("hi\n")).unwrap()), ("c.crlf", "x\r\n"), ("d.off", "x\n")]);
    assert_eq!(r.git(&["show", "HEAD:a.id"]), "$Id$\n");
    assert_eq!(r.git(&["show", "HEAD:b.u16"]), "hi\n");
    assert_eq!(r.git(&["show", "HEAD:c.crlf"]), "x\n");
    assert!(unmapped(&r.detect(false)).is_empty());
    tick();
    r.write("a.id", "$Id: 456 $\n");
    r.write("b.u16", &String::from_utf8(utf16("ho\n")).unwrap());
    r.write("c.crlf", "x\r\n");
    r.write("d.off", "y\n");
    assert_eq!(unmapped(&r.detect(false)), ["a.id:filtered", "b.u16:filtered", "d.off:unsupported_extension"]);
}

#[test]
fn nothing_the_repo_configures_runs() {
    let out = tempfile::tempdir().unwrap();
    let marker = out.path().join("fired");
    let bite = format!("echo x >> '{}'; cat", marker.to_string_lossy().replace('\\', "/"));
    let r = filtered("*.dat filter=up diff=up\n*.id filter=proc\n", &[("a.dat", "live\n"), ("b.dat", "live\n"), ("c.id", "x\n"), ("d.txt", "x\n")]);
    for key in ["filter.up.clean", "filter.up.smudge", "filter.proc.process", "diff.up.textconv", "core.fsmonitor"] {
        r.git(&["config", key, &bite]);
    }
    let hooks = r.root().join(".git").join("hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    std::fs::write(hooks.join("post-index-change"), format!("#!/bin/sh\n{bite}\n")).unwrap();
    // Attributes from outside the repo do not count, wherever its config points.
    let outside = out.path().join("attributes");
    std::fs::write(&outside, "*.txt filter=up\n").unwrap();
    r.git(&["-c", "core.fsmonitor=false", "config", "core.attributesFile", &outside.to_string_lossy().replace('\\', "/")]);
    tick();
    r.write("b.dat", "evil\n");
    r.write("c.id", "y\n");
    r.write("d.txt", "y\n");
    let _ = std::fs::remove_file(&marker);
    for staged in [false, true, false] {
        let v = r.detect(staged);
        assert!(!marker.exists(), "staged={staged} ran something");
        // It got as far as judging the filtered files.
        let want: &[&str] = if staged { &[] } else { &["b.dat:filtered", "c.id:filtered", "d.txt:unsupported_extension"] };
        assert_eq!(unmapped(&v), want);
    }
    r.run(Cmd::Status).unwrap();
    assert!(!marker.exists());
    // The trap is live: plain git, in the same repo, springs it.
    for args in [&["status"][..], &["diff"], &["ls-files", "-m"]] {
        let _ = std::fs::remove_file(&marker);
        let _ = Command::new("git").arg("-C").arg(r.root()).args(["-c", "core.fsmonitor=false"]).args(args).output().unwrap();
        assert!(marker.exists(), "git {args:?} was expected to run the filter");
    }
}

/// The git subcommands one `detect-changes` spawns, in order, from git's own trace.
fn spawned(r: &TestRepo) -> Vec<String> {
    let trace = r.root().join(".git").join("trace.txt");
    let _ = std::fs::remove_file(&trace);
    let out = Command::new(env!("CARGO_BIN_EXE_aigraph"))
        .arg("-C")
        .arg(r.root())
        .arg("detect-changes")
        .env("GIT_TRACE", &trace)
        .env_remove("AIGRAPH_DB")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
    let text = std::fs::read_to_string(&trace).unwrap_or_default();
    text.lines().filter_map(|l| l.split("built-in: git ").nth(1)?.split(' ').next().map(String::from)).collect()
}

#[test]
fn only_a_repo_with_filters_pays_for_them() {
    let plain = filtered("*.sh text eol=lf\n", &[("a.py", "x = 1\n"), ("n.md", "x\n")]);
    settle();
    spawned(&plain); // builds the index
    assert_eq!(spawned(&plain), ["ls-tree"]);
    plain.write("n.md", "y\n");
    plain.write("a.py", "x = 2\n");
    assert_eq!(spawned(&plain), ["ls-tree", "cat-file"]);
    // Git's index was written again and tracks the same files: that takes one look at them,
    // once, and no listing of the work tree.
    plain.git(&["add", "n.md"]);
    settle();
    assert_eq!(spawned(&plain), ["ls-files", "ls-tree", "cat-file"]);
    assert_eq!(spawned(&plain), ["ls-tree", "cat-file"]);
    let with = filtered("*.dat filter=up\n", &[("a.dat", "live\n")]);
    settle();
    assert_eq!(spawned(&with), ["ls-files", "ls-tree", "check-attr", "ls-files"]); // the first lists the repo
    assert_eq!(spawned(&with), ["ls-tree"], "a file proven unchanged stays proven");
}
