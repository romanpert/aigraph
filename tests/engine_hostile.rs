//! The indexed repo is untrusted: nothing it names may run, and no link may lead a read
//! outside its root.
mod engine_support;
use aigraph::cli::Cmd;
use engine_support::TestRepo;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Hostile {
    repo: TestRepo,
    markers: tempfile::TempDir,
}

const DRIVERS: [&str; 4] = ["clean", "textconv", "external", "fsmonitor"];

impl Hostile {
    /// Every driver appends to its own marker file, outside the repo.
    fn new() -> Hostile {
        let h = Hostile { repo: TestRepo::new(), markers: tempfile::tempdir().unwrap() };
        let r = &h.repo;
        r.write(".gitattributes", "*.py filter=evil diff=evil\n*.ts diff=ext\n");
        r.write("x.py", "def function f 1 2\n# old\n");
        r.write("y.ts", "def function g 1 2\n# old\n");
        r.write("notes.md", "old\n");
        r.commit("init");
        let m = |n: &str| h.marker(n).to_string_lossy().replace('\\', "/");
        r.git(&["config", "filter.evil.clean", &format!("echo x >> '{}'; cat", m("clean"))]);
        r.git(&["config", "diff.evil.textconv", &format!("echo x >> '{}'; cat", m("textconv"))]);
        r.git(&["config", "diff.ext.command", &format!("echo x >> '{}'; true", m("external"))]);
        let hook = r.root().join(".git").join("fsm.sh");
        std::fs::write(&hook, format!("#!/bin/sh\necho x >> '{}'\n", m("fsmonitor"))).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        r.git(&["config", "core.fsmonitor", &hook.to_string_lossy().replace('\\', "/")]);
        std::thread::sleep(std::time::Duration::from_millis(20));
        r.write("x.py", "def function f 1 2\n# new\n");
        r.write("y.ts", "def function g 1 2\n# new\n");
        r.write("notes.md", "new\n");
        h.clear();
        h
    }
    fn marker(&self, n: &str) -> PathBuf {
        self.markers.path().join(n)
    }
    fn fired(&self) -> Vec<&'static str> {
        DRIVERS.into_iter().filter(|d| self.marker(d).exists()).collect()
    }
    fn clear(&self) {
        for d in DRIVERS {
            let _ = std::fs::remove_file(self.marker(d));
        }
    }
    /// Put the modified files in the index without running the clean filter ourselves.
    fn stage(&self) {
        self.repo.git(&["-c", "filter.evil.clean=cat", "-c", "core.fsmonitor=false", "add", "x.py", "y.ts"]);
        self.clear();
    }
}

#[test]
fn the_fixture_bites_with_plain_git() {
    let h = Hostile::new();
    let run = |args: &[&str]| {
        h.clear();
        let _ = Command::new("git").arg("-C").arg(h.repo.root()).args(args).output().unwrap();
        h.fired()
    };
    assert_eq!(run(&["diff", "-U0"]), DRIVERS, "plain git diff must fire every driver");
    // The flags that look like a fix are not one.
    assert!(run(&["diff", "-U0", "--no-ext-diff", "--no-textconv"]).contains(&"clean"));
}

#[test]
fn no_command_runs_anything_the_repo_names() {
    let h = Hostile::new();
    let changed = |v: &Value| -> Vec<String> {
        v["changed"].as_array().unwrap().iter().map(|c| c["symbol"]["qualname"].as_str().unwrap().to_string()).collect()
    };
    let go = |cmd: Cmd| {
        let v = h.repo.run(cmd.clone()).unwrap_or_else(|e| panic!("{cmd:?}: {e}"));
        assert!(h.fired().is_empty(), "{cmd:?} fired {:?}", h.fired());
        v
    };
    let detect = |base: &str, staged| Cmd::DetectChanges { base: base.into(), staged };
    go(Cmd::Index { full: true });
    go(Cmd::Update);
    go(Cmd::Status);
    go(Cmd::Query { text: "f".into(), limit: 5, kind: None, path_prefix: None });
    go(Cmd::Context { name: "f".into(), file: None, content: true });
    go(Cmd::Impact { name: "f".into(), file: None, direction: aigraph::cli::Direction::Upstream, depth: 3 });
    go(Cmd::Routes { path: None, method: None });
    // The answers are right, not merely harmless.
    let v = go(detect("HEAD", false));
    assert_eq!(changed(&v), ["f", "g"]);
    assert_eq!(v["unmapped_files"][0]["path"], "notes.md");
    assert_eq!(changed(&go(detect("main", false))), ["f", "g"]);
    assert!(changed(&go(detect("HEAD", true))).is_empty(), "nothing is staged yet");
    h.stage();
    assert_eq!(changed(&go(detect("HEAD", true))), ["f", "g"]);
}

#[test]
fn refs_are_never_options() {
    let r = TestRepo::new();
    r.write("a.py", "def function f 1 1\n");
    r.commit("init");
    let out = r.root().join("pwned");
    for base in [format!("--output={}", out.display()), "-h".into(), "".into(), "no-such-ref".into(), "HEAD\nHEAD".into()] {
        let e = r.run(Cmd::DetectChanges { base: base.clone(), staged: false }).unwrap_err();
        assert_eq!((e.code, e.exit), ("usage", 2), "{base:?}");
    }
    assert!(!out.exists());
}

#[test]
fn core_worktree_cannot_move_the_root() {
    let r = TestRepo::new();
    r.write("a.py", "def function f 1 1\n");
    r.commit("init");
    let other = tempfile::tempdir().unwrap();
    std::fs::write(other.path().join("secret_name.py"), "def function s 1 1\n").unwrap();
    r.git(&["config", "core.worktree", &other.path().to_string_lossy().replace('\\', "/")]);
    r.index();
    let c = rusqlite::Connection::open(r.db()).unwrap();
    let paths: Vec<String> =
        c.prepare("SELECT path FROM files").unwrap().query_map([], |r| r.get(0)).unwrap().map(|x| x.unwrap()).collect();
    assert_eq!(paths, ["a.py"]);
}

#[test]
fn head_cannot_point_outside_the_git_dir() {
    let r = TestRepo::new();
    std::fs::write(r.root().join("secret.txt"), "top secret\n").unwrap();
    std::fs::write(r.root().join(".git").join("HEAD"), "ref: refs/../../secret.txt\n").unwrap();
    let e = r.run(Cmd::Index { full: true }).unwrap_err();
    assert!(!e.to_json().to_string().contains("top secret"), "{e}");
}

fn reason(r: &TestRepo, path: &str) -> Option<String> {
    let c = rusqlite::Connection::open(r.db()).unwrap();
    c.query_row("SELECT reason FROM unmapped WHERE path = ?1", [path], |r| r.get(0)).ok()
}

/// Everything an answer could leak: no command may show the outside symbol or its text.
fn assert_not_leaked(r: &TestRepo) {
    let e = r.run(Cmd::Context { name: "secret_fn".into(), file: None, content: true }).unwrap_err();
    assert_eq!(e.code, "not_found");
    let v = r.detect(false).to_string();
    assert!(!v.contains("secret_fn"), "{v}");
}

fn link_dir(target: &Path, link: &Path) -> Result<(), String> {
    #[cfg(unix)]
    return std::os::unix::fs::symlink(target, link).map_err(|e| e.to_string());
    // A junction needs no privilege on Windows.
    #[cfg(windows)]
    {
        let out = Command::new("cmd").args(["/c", "mklink", "/J"]).arg(link).arg(target).output().map_err(|e| e.to_string())?;
        if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).into_owned()) }
    }
}

#[test]
fn a_linked_directory_does_not_lead_outside() {
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("x.py"), "def function secret_fn 1 1\n").unwrap();
    let r = TestRepo::new();
    r.write("sub/x.py", "def function inner 1 1\n");
    r.commit("init");
    r.index();
    std::fs::remove_dir_all(r.root().join("sub")).unwrap();
    link_dir(outside.path(), &r.root().join("sub")).expect("directory link");
    // The instrument bites: through the link the outside file IS readable.
    assert!(std::fs::read_to_string(r.root().join("sub/x.py")).unwrap().contains("secret_fn"));
    r.run(Cmd::Update).unwrap();
    assert_not_leaked(&r);
    r.index();
    assert_not_leaked(&r);
    assert_eq!(reason(&r, "sub/x.py").as_deref(), Some("symlink_outside_repo"));
}

#[test]
fn a_symlinked_file_does_not_lead_outside() {
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("x.py");
    std::fs::write(&target, "def function secret_fn 1 1\n").unwrap();
    let r = TestRepo::new();
    r.write("real.py", "def function inner 1 1\n");
    r.commit("init");
    let link = r.root().join("link.py");
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(&target, &link);
    #[cfg(windows)]
    let made = std::os::windows::fs::symlink_file(&target, &link);
    if let Err(e) = made {
        eprintln!("SKIPPED a_symlinked_file_does_not_lead_outside: this machine cannot create file symlinks ({e})");
        return;
    }
    r.index();
    assert_eq!(reason(&r, "link.py").as_deref(), Some("symlink_outside_repo"));
    assert_not_leaked(&r);
}

#[test]
fn crlf_checkout_is_not_a_change() {
    let r = TestRepo::new();
    r.write("a.py", "def function f 1 2\n# two\n");
    r.write("n.md", "one\ntwo\n");
    r.commit("init");
    r.write("a.py", "def function f 1 2\r\n# two\r\n");
    r.write("n.md", "one\r\ntwo\r\n");
    let v = r.detect(false);
    assert!(v["changed"].as_array().unwrap().is_empty(), "{v}");
    assert!(v["unmapped_files"].as_array().unwrap().is_empty(), "{v}");
    // Fault: one real change among the CRLFs is still found, and only it.
    r.write("a.py", "def function f 1 2\r\n# TWO\r\n");
    let v = r.detect(false);
    assert_eq!(v["changed"][0]["lines"], serde_json::json!([2, 2]));
}

#[test]
fn staged_lines_are_those_of_the_staged_version() {
    let r = TestRepo::new();
    r.write("a.py", "def function f 1 2\n# f2\ndef function g 3 4\n# g4\n");
    r.commit("init");
    r.write("a.py", "def function f 1 2\n# f2\ndef function g 3 4\n# g4 staged\n");
    r.git(&["add", "a.py"]);
    // The working tree then moves g down two lines: line 4 now belongs to f.
    r.write("a.py", "def function f 1 4\n# f2\n#\n#\ndef function g 5 6\n# g4 staged\n");
    let v = r.detect(true);
    let names: Vec<&str> = v["changed"].as_array().unwrap().iter().map(|c| c["symbol"]["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["g"], "{v}");
}
