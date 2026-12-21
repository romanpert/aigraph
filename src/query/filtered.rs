//! Files git stores in another form than the one on disk: Git LFS, clean filters, `ident`,
//! `working-tree-encoding`. Their blob is never the id of the file, so different ids do not
//! mean a change, and converting the file would run a program the repo names. Instead:
//! 1. the git index records the stat each file had when git last saw it clean. A file that
//!    still has it (mtime, ctime and size) is unchanged, whatever the conversion;
//! 2. a Git LFS pointer holds the size and the sha256 of the file;
//! 3. otherwise nobody can tell without the filter: `Unknown`, listed as `filtered`.

use crate::git::Repo;
use crate::index::{mtime_ns, MAX_FILE_BYTES};
use crate::safe_fs::Root;
use anyhow::Result;
use rayon::prelude::*;
use std::collections::HashMap;
use std::io::Read;
use std::path::Path;

pub const REASON: &str = "filtered";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Same,
    Changed,
    Unknown,
}

/// Judge files whose id differs from their base blob: `(path, base blob)`. Only the paths
/// git converts are in the answer. `attributes`: every attributes file of the repo; if none
/// names a conversion, no process is spawned.
pub fn judge(repo: &Repo, root: &Root, attributes: &[String], asked: &[(&str, &str)]) -> Result<HashMap<String, Verdict>> {
    if asked.is_empty() || !names_a_conversion(root, attributes) {
        return Ok(HashMap::new());
    }
    let filters = repo.conversions(asked.iter().map(|a| a.0))?;
    if filters.is_empty() {
        return Ok(HashMap::new());
    }
    let clean = repo.seen_clean()?;
    let mut out = HashMap::new();
    let mut lfs: Vec<(&str, &str)> = Vec::new();
    for &(path, base) in asked {
        let Some(filter) = filters.get(path) else { continue };
        let same_stat = clean.get(path).filter(|c| {
            root.stat(path).is_ok_and(|m| m.is_file() && mtime_ns(&m) == c.mtime && ctime_ns(&m) == c.ctime && m.len() as u32 == c.size)
        });
        let verdict = match same_stat {
            Some(c) if c.sha == base => Verdict::Same,
            Some(_) => Verdict::Changed,
            None => Verdict::Unknown,
        };
        if verdict == Verdict::Unknown && filter == "lfs" {
            lfs.push((path, base));
        }
        out.insert(path.to_string(), verdict);
    }
    let pointers = repo.blobs(&lfs.iter().map(|l| l.1.to_string()).collect::<Vec<_>>(), MAX_POINTER)?;
    let judged: Vec<(&str, Verdict)> =
        lfs.par_iter().zip(&pointers).map(|(&(path, _), p)| (path, against_pointer(root, path, p.as_deref()))).collect();
    out.extend(judged.into_iter().map(|(p, v)| (p.to_string(), v)));
    Ok(out)
}

/// Does any attributes file name a conversion? A wrong yes costs one process; an unreadable
/// or oversized file counts as a yes.
fn names_a_conversion(root: &Root, attributes: &[String]) -> bool {
    let names = |b: &[u8]| {
        ["filter", "ident", "working-tree-encoding"].iter().any(|w| b.windows(w.len()).any(|x| x == w.as_bytes()))
    };
    attributes.iter().any(|p| match Path::new(p).is_absolute() {
        // `info/attributes`, in the git dir.
        true => std::fs::metadata(p).is_ok_and(|m| m.len() > MAX_FILE_BYTES || std::fs::read(p).map_or(true, |b| names(&b))),
        false => match root.stat(p) {
            Ok(m) if m.len() <= MAX_FILE_BYTES => root.read(p).map_or(true, |b| names(&b)),
            _ => true,
        },
    })
}

/// What git keeps as ctime: on Windows, the creation time.
#[cfg(windows)]
fn ctime_ns(m: &std::fs::Metadata) -> i64 {
    let since = m.created().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
    since.map_or(0, |d| d.as_nanos() as i64)
}
#[cfg(unix)]
fn ctime_ns(m: &std::fs::Metadata) -> i64 {
    use std::os::unix::fs::MetadataExt;
    m.ctime() * 1_000_000_000 + m.ctime_nsec()
}

/// Is this blob a Git LFS pointer, not the content of the file?
pub fn is_pointer(blob: &[u8]) -> bool {
    blob.len() as u64 <= MAX_POINTER && parse_pointer(blob).is_some()
}

/// Git LFS never writes a pointer of 1024 bytes or more.
const MAX_POINTER: u64 = 1023;

fn against_pointer(root: &Root, path: &str, blob: Option<&[u8]>) -> Verdict {
    let Some((oid, size)) = blob.and_then(parse_pointer) else { return Verdict::Unknown };
    match root.open(path) {
        // The size first: only a file that has it is worth hashing.
        Ok((f, m)) if m.len() == size && sha256(&f, size).is_ok_and(|s| s == oid) => Verdict::Same,
        _ => Verdict::Changed,
    }
}

/// `(sha256, size)` of a pointer in the one form Git LFS writes. Anything else is not
/// understood: with extensions (`ext-…` lines) the oid is not that of the file.
fn parse_pointer(b: &[u8]) -> Option<(&str, u64)> {
    let rest = std::str::from_utf8(b).ok()?.strip_prefix("version https://git-lfs.github.com/spec/v1\noid sha256:")?;
    let (oid, size) = rest.strip_suffix('\n')?.split_once("\nsize ")?;
    let hex = oid.len() == 64 && oid.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'));
    let number = !size.is_empty() && size.bytes().all(|c| c.is_ascii_digit());
    (hex && number).then(|| Some((oid, size.parse().ok()?)))?
}

fn sha256(r: &std::fs::File, size: u64) -> std::io::Result<String> {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    let mut r = r.take(size); // a file that grows meanwhile does not keep us here
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            return Ok(crate::store::hex(&h.finalize()));
        }
        h.update(&buf[..n]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_canonical_pointer_is_understood() {
        let oid = "4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393";
        let good = format!("version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize 12345\n");
        assert_eq!(parse_pointer(good.as_bytes()), Some((oid, 12345)));
        let max = good.replace("12345", &u64::MAX.to_string());
        assert_eq!(parse_pointer(max.as_bytes()), Some((oid, u64::MAX)));
        for bad in [
            good.replace("12345", "18446744073709551616"),
            good.replace("12345", "-1"),
            good.replace("12345", "+1"),
            good.replace("12345", ""),
            good.replace("12345", "1\nsize 2"),
            good.replace("4d7a", "4D7A"),
            good.replace("4d7a", "4d7"),
            good.replace("v1\n", "v2\n"),
            good.replace("oid", "ext-0-x sha256:00\noid"),
            good.replace('\n', "\r\n"),
            good.trim_end().to_string(),
            format!("{good}\n"),
            String::new(),
        ] {
            assert_eq!(parse_pointer(bad.as_bytes()), None, "{bad:?}");
        }
        assert_eq!(parse_pointer(b"\xff\xfe"), None);
    }
}
