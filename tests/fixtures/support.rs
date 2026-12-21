//! Shared by `tests/extract_*.rs` (`#[path = "fixtures/support.rs"] mod support;`).
//! Facts are compared as `extract::dump` text: one fact per line, every field shown.
#![allow(dead_code)]

use aigraph::extract::{dump, for_lang};
use aigraph::model::{FileFacts, Lang};

/// A fixture with LF endings (git may check it out as CRLF; CRLF has its own test).
pub fn read(rel: &str) -> String {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(rel);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display())).replace("\r\n", "\n")
}

pub fn facts(path: &str, src: &[u8]) -> FileFacts {
    let lang = Lang::from_path(path).expect("indexed language");
    for_lang(lang).expect("extractor").extract(path, src)
}

pub fn out(path: &str, src: &str) -> String {
    dump(&facts(path, src.as_bytes()))
}

/// Replace exactly one occurrence: a planted fault that matched nothing would prove nothing.
pub fn plant(src: &str, from: &str, to: &str) -> String {
    assert_eq!(src.matches(from).count(), 1, "fault anchor must occur once: {from:?}");
    src.replacen(from, to, 1)
}

/// Exact comparison against the reviewed facts, reporting the first differing line.
pub fn assert_golden(got: &str, golden: &str) {
    let want = read(golden);
    for (i, (g, w)) in got.lines().zip(want.lines()).enumerate() {
        assert_eq!(g, w, "{golden} line {}", i + 1);
    }
    assert_eq!(got.lines().count(), want.lines().count(), "{golden}: number of facts");
}

/// The fault must remove `gone` and add `new` (whole lines), so the output really moved.
pub fn assert_moved(good: &str, bad: &str, gone: &str, new: &str) {
    assert!(good.lines().any(|l| l == gone), "good output lacks {gone:?}\n{good}");
    assert!(!bad.lines().any(|l| l == gone), "fault not noticed, still {gone:?}");
    assert!(bad.lines().any(|l| l == new), "expected {new:?} in\n{bad}");
}
