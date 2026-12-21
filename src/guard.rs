//! Panic containment. The files come from an untrusted repo and an extractor may have a bug:
//! one file must cost that file, not the index, and one tool call must not end the server.
//! (A stack overflow is not a panic and cannot be caught: hence the explicit `STACK`.)

use crate::model::{Extractor, FileFacts};
use std::cell::Cell;
use std::panic::{catch_unwind, AssertUnwindSafe};

/// Stack of every thread that may run an extractor. Reserved, not committed, memory.
pub const STACK: usize = 8 * 1024 * 1024;
/// Why a file whose extractor panicked cannot be mapped.
pub const PANIC_REASON: &str = "extractor_panicked";
/// The parse error recorded for it. Fixed text: a panic message can quote the source.
pub const PANIC_ERROR: &str = "extractor panicked: nothing was extracted from this file";

thread_local! {
    /// An extractor panicked on this thread: its cached parsers are not trusted any more.
    static TAINTED: Cell<bool> = const { Cell::new(false) };
}

/// Run an extractor on one file; `None` if it panicked. Extractors cache parsers per
/// thread, so after a panic this thread never runs one again: later files get a fresh
/// thread each, whose cache dies with it.
pub fn extract(ex: &'static dyn Extractor, path: &str, bytes: &[u8]) -> Option<FileFacts> {
    let run = || catch_unwind(AssertUnwindSafe(|| ex.extract(path, bytes))).ok();
    if TAINTED.get() {
        return std::thread::scope(|s| {
            std::thread::Builder::new().stack_size(STACK).spawn_scoped(s, run).ok()?.join().ok().flatten()
        });
    }
    let facts = run();
    TAINTED.set(facts.is_none());
    facts
}

/// Process-wide setup, once, from `main`: worker stacks, and a panic hook that says where
/// but not what (the message can quote the source).
pub fn init() {
    let _ = rayon::ThreadPoolBuilder::new().stack_size(STACK).build_global();
    std::panic::set_hook(Box::new(|p| match p.location() {
        Some(l) => eprintln!("aigraph: panic at {}:{}", l.file(), l.line()),
        None => eprintln!("aigraph: panic"),
    }));
}

/// Test-only: make the resolver panic on this thread, after it has written edges.
#[cfg(test)]
pub(crate) mod fail {
    use std::cell::Cell;
    thread_local! {
        pub static IN_RESOLVE: Cell<bool> = const { Cell::new(false) };
    }
    pub fn resolve_point() {
        if IN_RESOLVE.get() {
            panic!("planted");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{run_guarded, Cmd};
    use crate::fresh::Opts;
    use crate::model::Lang;
    use serde_json::Value;
    use std::sync::Mutex;
    use std::thread::{current, ThreadId};

    struct Fussy(Mutex<Vec<ThreadId>>);
    impl Extractor for Fussy {
        fn lang(&self) -> Lang {
            Lang::Python
        }
        fn extract(&self, _: &str, source: &[u8]) -> FileFacts {
            self.0.lock().unwrap().push(current().id());
            if source == b"bad" {
                std::panic::resume_unwind(Box::new("planted")); // no hook output
            }
            FileFacts::default()
        }
    }

    #[test]
    fn a_thread_that_panicked_runs_no_more_extractors() {
        static EX: Fussy = Fussy(Mutex::new(Vec::new()));
        let me = current().id();
        assert!(extract(&EX, "a", b"ok").is_some());
        assert!(extract(&EX, "a", b"bad").is_none());
        assert!(extract(&EX, "a", b"ok").is_some());
        assert!(extract(&EX, "a", b"bad").is_none());
        let ran: Vec<bool> = EX.0.lock().unwrap().iter().map(|&t| t == me).collect();
        assert_eq!(ran, [true, true, false, false]);
    }

    fn git(dir: &std::path::Path, args: &[&str]) {
        let ok = std::process::Command::new("git").arg("-C").arg(dir).args(args).output().unwrap().status.success();
        assert!(ok, "git {args:?}");
    }

    /// Every row a reader could see, stamp included.
    fn rows(db: &std::path::Path) -> Vec<String> {
        let c = rusqlite::Connection::open(db).unwrap();
        let mut out = Vec::new();
        for t in ["meta", "files", "symbols", "edges", "imports", "refs", "dirs", "unmapped"] {
            let mut st = c.prepare(&format!("SELECT * FROM {t}")).unwrap();
            let n = st.column_count();
            let row = |r: &rusqlite::Row| -> rusqlite::Result<String> {
                Ok((0..n).map(|i| format!("{:?}", r.get_ref(i).unwrap())).collect::<Vec<_>>().join("|"))
            };
            out.extend(st.query_map([], row).unwrap().map(|r| format!("{t} {}", r.unwrap())));
        }
        out.extend(
            c.prepare("SELECT name FROM sqlite_master WHERE type='index' ORDER BY 1")
                .unwrap()
                .query_map([], |r| r.get::<_, String>(0))
                .unwrap()
                .map(|r| r.unwrap()),
        );
        out
    }

    #[test]
    fn a_panic_in_resolve_leaves_the_previous_index_and_stamp() {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "-q", "-b", "main"]);
        let write = |s: &str| std::fs::write(dir.path().join("a.py"), s).unwrap();
        write("def load():\n    pass\n\ndef use():\n    load()\n");
        let db = dir.path().join(format!(".git/aigraph/index-{}.db", crate::store::SCHEMA_VERSION));
        let opts = Opts { dir: dir.path().to_path_buf(), ..Default::default() };
        let status = || run_guarded(&opts, &Cmd::Status).unwrap();
        run_guarded(&opts, &Cmd::Index { full: true }).unwrap();
        assert_eq!(status()["staleness"]["fresh"], true);
        let before = rows(&db);
        assert!(before.len() > 10 && before.iter().any(|r| r.starts_with("edges")), "{before:?}");

        write("def load():\n    pass\n\ndef later():\n    load()\n");
        let context = |n: &str| Cmd::Context { name: n.into(), file: None, content: false };
        for cmd in [Cmd::Update, Cmd::Index { full: true }, context("later")] {
            fail::IN_RESOLVE.set(true);
            let e = run_guarded(&opts, &cmd).unwrap_err();
            fail::IN_RESOLVE.set(false);
            assert_eq!((e.code, e.exit), ("internal", 1), "{cmd:?}");
            assert!(!e.message.contains("planted"), "{}", e.message);
            assert_eq!(rows(&db), before, "{cmd:?}");
            assert_eq!(status()["staleness"]["fresh"], false, "{cmd:?}");
        }
        // And the next run goes through.
        let v: Value = run_guarded(&opts, &context("later")).unwrap();
        assert_eq!(v["index"]["fresh"], true);
    }

    #[test]
    fn a_panic_on_the_first_index_never_reads_as_fresh() {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "-q", "-b", "main"]);
        std::fs::write(dir.path().join("a.py"), "def load():\n    pass\n").unwrap();
        let opts = Opts { dir: dir.path().to_path_buf(), ..Default::default() };
        fail::IN_RESOLVE.set(true);
        assert!(run_guarded(&opts, &Cmd::Index { full: false }).is_err());
        fail::IN_RESOLVE.set(false);
        assert_eq!(run_guarded(&opts, &Cmd::Status).unwrap_err().code, "stale", "no index yet");
        assert_eq!(run_guarded(&opts, &Cmd::Index { full: false }).unwrap()["index"]["symbols"], 2);
    }
}
