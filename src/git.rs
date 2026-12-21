//! Git access. The indexed repo is UNTRUSTED: its config and attributes can name programs
//! (clean filters, textconv, external diff, fsmonitor, hooks). So aigraph only runs git
//! plumbing that never converts working-tree content (`ls-files`, `ls-tree`, `rev-parse`,
//! `rev-list`, `cat-file --batch`, `check-attr`) and NEVER `git diff`, `git status` or
//! `git ls-files -m`, which run the clean filter to compare. Diffs are computed here
//! (`diff_lines`). HEAD is read from the git dir, so the freshness gate spawns nothing.

use anyhow::{anyhow, bail, Context, Result};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, Clone)]
pub struct Repo {
    /// Working tree root.
    pub root: PathBuf,
    /// Per-worktree git dir (`.git`, or `.git/worktrees/<name>`).
    pub git_dir: PathBuf,
    /// Shared git dir (refs, objects).
    pub common_dir: PathBuf,
    /// Object ids are SHA-256, not SHA-1.
    pub sha256: bool,
}

/// The file list, and what it takes to know later that it is still the same.
#[derive(Debug, Clone)]
pub struct Files {
    /// Tracked + untracked-not-ignored, repo-relative, sorted, no repeats.
    pub paths: Vec<String>,
    /// Id of the tracked ones (see `Repo::tracked`).
    pub tracked: String,
    /// mtime and size of git's index, and the time, all taken before listing.
    pub index: (i64, i64),
    pub at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hunk {
    pub old_start: u32,
    pub old_len: u32,
    pub new_start: u32,
    pub new_len: u32,
}

/// One entry of a tree or of the index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub mode: String,
    pub sha: String,
}

impl Entry {
    pub fn is_submodule(&self) -> bool {
        self.mode == "160000"
    }
}

/// The stat git recorded for a working file that was the clean form of `sha`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Clean {
    pub sha: String,
    pub mtime: i64,
    /// Change time; on Windows, for git, the creation time.
    pub ctime: i64,
    /// Modulo 2^32, as git keeps it.
    pub size: u32,
}

#[cfg(windows)]
const NULL_DEVICE: &str = "NUL";
#[cfg(not(windows))]
const NULL_DEVICE: &str = "/dev/null";

fn is_oid(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn oid(s: &str, what: &str) -> Result<Option<String>> {
    if !is_oid(s) {
        bail!("{what} is not a commit id");
    }
    Ok(Some(s.to_string()))
}

impl Repo {
    /// Walk up from `start` to the first directory holding `.git` (dir or `gitdir:` file).
    pub fn discover(start: &Path) -> Result<Repo> {
        let start = std::path::absolute(start).with_context(|| format!("bad path {}", start.display()))?;
        let mut dir: Option<&Path> = Some(&start);
        while let Some(d) = dir {
            let dotgit = d.join(".git");
            if dotgit.is_dir() {
                return Ok(Repo::from_git_dir(d.to_path_buf(), dotgit));
            }
            if dotgit.is_file() {
                let txt = std::fs::read_to_string(&dotgit)?;
                let rel = txt
                    .lines()
                    .find_map(|l| l.strip_prefix("gitdir:"))
                    .ok_or_else(|| anyhow!("{} has no gitdir line", dotgit.display()))?
                    .trim();
                let gd = if Path::new(rel).is_absolute() { PathBuf::from(rel) } else { d.join(rel) };
                return Ok(Repo::from_git_dir(d.to_path_buf(), gd));
            }
            dir = d.parent();
        }
        bail!("not a git repository: {}", start.display())
    }

    fn from_git_dir(root: PathBuf, git_dir: PathBuf) -> Repo {
        let common_dir = std::fs::read_to_string(git_dir.join("commondir"))
            .ok()
            .map(|c| {
                let c = c.trim();
                if Path::new(c).is_absolute() { PathBuf::from(c) } else { git_dir.join(c) }
            })
            .unwrap_or_else(|| git_dir.clone());
        let sha256 = has_sha256_ids(&common_dir);
        Repo { root, git_dir, common_dir, sha256 }
    }

    /// HEAD commit id, read from files; `None` on an unborn branch. Falls back to
    /// `git rev-parse` for ref storage it does not understand (reftable).
    pub fn head(&self) -> Result<Option<String>> {
        if self.common_dir.join("reftable").is_dir() {
            return Ok(self.resolve_ref("HEAD").ok());
        }
        let head = std::fs::read_to_string(self.git_dir.join("HEAD")).context("read HEAD")?;
        let head = head.trim();
        let Some(refname) = head.strip_prefix("ref:").map(str::trim) else {
            return oid(head, "HEAD");
        };
        // The ref name comes from the repo: it must not walk out of the git dir.
        if !refname.starts_with("refs/") || refname.contains("..") || refname.contains('\\') {
            bail!("HEAD points at an invalid ref");
        }
        for base in [&self.git_dir, &self.common_dir] {
            if let Ok(s) = std::fs::read_to_string(base.join(refname)) {
                let s = s.trim();
                if s.starts_with("ref:") {
                    return Ok(self.resolve_ref("HEAD").ok());
                }
                return oid(s, refname);
            }
        }
        if let Ok(packed) = std::fs::read_to_string(self.common_dir.join("packed-refs")) {
            for line in packed.lines() {
                if let Some((sha, name)) = line.split_once(' ') {
                    if name.trim() == refname {
                        return oid(sha, refname);
                    }
                }
            }
        }
        Ok(None)
    }

    fn cmd(&self) -> Command {
        let mut c = Command::new("git");
        c.args(["--no-optional-locks", "--no-pager"])
            .args(["-c", "core.quotePath=false"])
            .args(["-c", "core.fsmonitor=false"])
            .args(["-c", &format!("core.hooksPath={NULL_DEVICE}")])
            .args(["-c", &format!("core.attributesFile={NULL_DEVICE}")])
            .args(["-c", "protocol.allow=never"])
            .arg("-C")
            .arg(&self.root)
            // Overrides a `core.worktree` in the repo config that points somewhere else.
            .arg("--work-tree")
            .arg(&self.root)
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_EXTERNAL_DIFF")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        c
    }

    fn git(&self, args: &[&str]) -> Result<Vec<u8>> {
        let out = self.cmd().args(args).output().context("spawn git")?;
        if !out.status.success() {
            bail!("git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(out.stdout)
    }

    /// Tracked and untracked-not-ignored files.
    pub fn ls_files(&self) -> Result<Files> {
        let (at, index) = (crate::index::now_ns(), self.index_stat());
        // `-t` puts a letter before each path: `?` = untracked.
        let out = self.git(&["ls-files", "-z", "-t", "-co", "--exclude-standard"])?;
        let of = |keep: &dyn Fn(&[u8]) -> bool| {
            let recs = out.split(|&b| b == 0).filter(|r| r.len() > 2 && keep(r));
            sorted(recs.map(|r| String::from_utf8_lossy(&r[2..]).into_owned()).collect())
        };
        Ok(Files { paths: of(&|_| true), tracked: list_id(&of(&|r| r[0] != b'?')), index, at })
    }

    /// Id of the set of tracked paths: `git add -f`, `git rm --cached` change what is listed
    /// and no directory of the work tree.
    pub fn tracked(&self) -> Result<String> {
        Ok(list_id(&split_z(&self.git(&["ls-files", "-z"])?)))
    }

    fn index_path(&self) -> PathBuf {
        match std::env::var_os("GIT_INDEX_FILE") {
            Some(f) => self.root.join(f),
            None => self.git_dir.join("index"),
        }
    }

    /// mtime and size of git's index; -1 without one.
    pub fn index_stat(&self) -> (i64, i64) {
        std::fs::metadata(self.index_path()).map_or((-1, -1), |m| (crate::index::mtime_ns(&m), m.len() as i64))
    }

    /// Files outside the work tree that also say what is ignored and what is converted.
    pub fn info_files(&self) -> [PathBuf; 2] {
        ["exclude", "attributes"].map(|f| self.common_dir.join("info").join(f))
    }

    /// Tracked paths a sparse checkout (or `--skip-worktree`) leaves out of the work tree.
    pub fn left_out(&self) -> Result<HashSet<String>> {
        let out = self.git(&["ls-files", "-z", "-t"])?;
        Ok(out.split(|&b| b == 0).filter_map(|r| r.strip_prefix(b"S ")).map(|p| String::from_utf8_lossy(p).into_owned()).collect())
    }

    /// A user-given ref -> commit id. Refs are data, never options.
    pub fn resolve_ref(&self, r: &str) -> Result<String> {
        if r.is_empty() || r.starts_with('-') || r.chars().any(char::is_control) {
            bail!("invalid ref {r:?}");
        }
        let spec = format!("{r}^{{commit}}");
        let out = self
            .git(&["rev-parse", "--verify", "--quiet", "--end-of-options", &spec])
            .map_err(|_| anyhow!("unknown ref {r:?}"))?;
        let sha = String::from_utf8_lossy(&out).trim().to_string();
        if !is_oid(&sha) {
            bail!("unknown ref {r:?}");
        }
        Ok(sha)
    }

    /// Every path of a commit's tree. `commit` must be an object id (see `resolve_ref`).
    pub fn ls_tree(&self, commit: &str) -> Result<HashMap<String, Entry>> {
        if !is_oid(commit) {
            bail!("not a commit id: {commit:?}");
        }
        let out = self.git(&["ls-tree", "-r", "-z", "--full-tree", commit])?;
        // `<mode> <type> <sha>\t<path>`
        Ok(parse_entries(&out, |f| (f.len() == 3).then(|| (f[0].to_string(), f[2].to_string()))))
    }

    /// Every path of the index (stage 0, or "ours" for a conflicted path).
    pub fn ls_stage(&self) -> Result<HashMap<String, Entry>> {
        let out = self.git(&["ls-files", "-s", "-z"])?;
        // `<mode> <sha> <stage>\t<path>`
        Ok(parse_entries(&out, |f| {
            (f.len() == 3 && matches!(f[2], "0" | "2")).then(|| (f[0].to_string(), f[1].to_string()))
        }))
    }

    /// Which of these paths git stores in another form than the working file, and through
    /// which filter (empty: `ident` or `working-tree-encoding`). `check-attr` only reads
    /// attributes files; one outside the repo that its config names is not read.
    pub fn conversions<'a>(&self, paths: impl Iterator<Item = &'a str>) -> Result<HashMap<String, String>> {
        let mut child = self
            .cmd()
            .args(["check-attr", "-z", "--stdin", "filter", "ident", "working-tree-encoding"])
            .stdin(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("spawn git check-attr")?;
        let mut stdin = child.stdin.take().context("git stdin")?;
        let input: String = paths.flat_map(|p| [p, "\0"]).collect();
        let writer = std::thread::spawn(move || {
            let _ = stdin.write_all(input.as_bytes());
        });
        let out = child.wait_with_output()?;
        let _ = writer.join();
        if !out.status.success() {
            bail!("git check-attr: {}", out.status);
        }
        let mut m = HashMap::new();
        // `<path>\0<attribute>\0<value>\0`
        let fields: Vec<Cow<str>> = out.stdout.split(|&b| b == 0).map(String::from_utf8_lossy).collect();
        for f in fields.chunks_exact(3).filter(|f| !matches!(f[2].as_ref(), "unspecified" | "unset")) {
            let filter: &mut String = m.entry(f[0].to_string()).or_default();
            if f[1] == "filter" {
                *filter = f[2].to_string();
            }
        }
        Ok(m)
    }

    /// The files git has seen clean, from the stat data in its index. Not among them: an
    /// entry as young as the index itself (the file may have changed again within the same
    /// clock tick; git reads those files), and one that git marks as not to be trusted.
    /// `ls-files -s` only prints the index: it neither stats nor reads a file.
    pub fn seen_clean(&self) -> Result<HashMap<String, Clean>> {
        // Its age is taken first: an index written after this only looks older.
        let written = self.index_stat().0;
        let mut m = parse_debug(&self.git(&["ls-files", "-s", "-z", "--debug"])?);
        m.retain(|_, c| c.mtime < written);
        Ok(m)
    }

    /// Commits in `from..to` (for the `behind` field of a stale error).
    pub fn count_commits(&self, from: &str, to: &str) -> Option<u64> {
        if !is_oid(from) || !is_oid(to) {
            return None;
        }
        let range = format!("{from}..{to}");
        let out = self.git(&["rev-list", "--count", &range]).ok()?;
        String::from_utf8_lossy(&out).trim().parse().ok()
    }

    /// Raw blobs by object id, with ONE `git cat-file --batch`. `None` = missing, or larger
    /// than `max` bytes (skipped while streaming, never held in memory).
    pub fn blobs(&self, shas: &[String], max: u64) -> Result<Vec<Option<Vec<u8>>>> {
        if shas.is_empty() {
            return Ok(Vec::new());
        }
        if let Some(bad) = shas.iter().find(|s| !is_oid(s)) {
            bail!("not an object id: {bad:?}");
        }
        let mut child = self
            .cmd()
            .args(["cat-file", "--batch"])
            .stdin(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("spawn git cat-file")?;
        let mut stdin = child.stdin.take().context("git stdin")?;
        let input = shas.join("\n") + "\n";
        let writer = std::thread::spawn(move || {
            let _ = stdin.write_all(input.as_bytes());
        });
        let mut out = BufReader::new(child.stdout.take().context("git stdout")?);
        let mut res = Vec::with_capacity(shas.len());
        for _ in shas {
            let mut header = String::new();
            if out.read_line(&mut header)? == 0 {
                bail!("git cat-file ended early");
            }
            let f: Vec<&str> = header.trim_end().split(' ').collect();
            if f.len() != 3 {
                res.push(None); // `<sha> missing`
                continue;
            }
            let size: u64 = f[2].parse().context("cat-file header")?;
            if f[1] == "blob" && size <= max {
                let mut buf = vec![0u8; size as usize];
                out.read_exact(&mut buf)?;
                res.push(Some(buf));
            } else {
                std::io::copy(&mut (&mut out).take(size), &mut std::io::sink())?;
                res.push(None);
            }
            let mut nl = [0u8; 1];
            out.read_exact(&mut nl)?;
        }
        let _ = writer.join();
        child.wait()?;
        Ok(res)
    }
}

fn parse_entries(out: &[u8], pick: impl Fn(&[&str]) -> Option<(String, String)>) -> HashMap<String, Entry> {
    let mut m = HashMap::new();
    for rec in out.split(|&b| b == 0) {
        let Some(tab) = rec.iter().position(|&b| b == b'\t') else { continue };
        let Ok(head) = std::str::from_utf8(&rec[..tab]) else { continue };
        let f: Vec<&str> = head.split(' ').collect();
        if let Some((mode, sha)) = pick(&f) {
            m.insert(String::from_utf8_lossy(&rec[tab + 1..]).into_owned(), Entry { mode, sha });
        }
    }
    m
}

/// `ls-files -s -z --debug`: `<mode> <sha> <stage>\t<path>\0` and five lines of stat data.
/// Git does not promise this format: an entry that does not look like it is left out.
fn parse_debug(out: &[u8]) -> HashMap<String, Clean> {
    let entry = |head: &[u8], debug: &[u8]| -> Option<(String, Clean)> {
        let tab = head.iter().position(|&b| b == b'\t')?;
        let mut id = std::str::from_utf8(&head[..tab]).ok()?.split(' ').skip(1);
        let (sha, stage) = (id.next()?, id.next()?);
        let debug = std::str::from_utf8(debug).ok()?;
        let line = |name: &str| debug.lines().find_map(|l| l.trim_start().strip_prefix(name));
        let time = |name: &str| {
            let (sec, nsec) = line(name)?.split_once(':')?;
            Some(i64::from(sec.parse::<u32>().ok()?) * 1_000_000_000 + i64::from(nsec.parse::<u32>().ok()?))
        };
        let (ctime, mtime) = (time("ctime: ")?, time("mtime: ")?);
        let size: u32 = line("size: ")?.split('\t').next()?.parse().ok()?;
        // Size 0 is also how git marks an entry it has to read again.
        (stage == "0" && is_oid(sha) && size > 0).then(|| {
            (String::from_utf8_lossy(&head[tab + 1..]).into_owned(), Clean { sha: sha.to_string(), mtime, ctime, size })
        })
    };
    let mut m = HashMap::new();
    let mut chunks = out.split(|&b| b == 0);
    let mut head = chunks.next().unwrap_or_default();
    for chunk in chunks {
        let end = chunk.iter().enumerate().filter(|c| *c.1 == b'\n').nth(4).map_or(chunk.len(), |c| c.0 + 1);
        m.extend(entry(head, &chunk[..end]));
        head = &chunk[end..];
    }
    m
}

pub fn split_z(out: &[u8]) -> Vec<String> {
    sorted(out.split(|&b| b == 0).filter(|s| !s.is_empty()).map(|s| String::from_utf8_lossy(s).into_owned()).collect())
}

fn sorted(mut v: Vec<String>) -> Vec<String> {
    v.sort_unstable();
    v.dedup();
    v
}

fn list_id(paths: &[String]) -> String {
    crate::store::sha1_hex(paths.join("\0").as_bytes())
}

/// `extensions.objectFormat = sha256` in the repo's config, which is only read.
fn has_sha256_ids(common_dir: &Path) -> bool {
    let path = common_dir.join("config");
    let small = std::fs::metadata(&path).is_ok_and(|m| m.len() <= crate::index::MAX_FILE_BYTES);
    let text = small.then(|| std::fs::read_to_string(&path).ok()).flatten().unwrap_or_default();
    text.lines().filter_map(|l| l.split_once('=')).any(|(k, v)| {
        k.trim().eq_ignore_ascii_case("objectformat") && v.trim().trim_matches('"').eq_ignore_ascii_case("sha256")
    })
}

/// The hash of a blob of `len` bytes, its header already in.
fn blob_hash(len: u64, sha256: bool) -> Box<dyn sha2::digest::DynDigest> {
    use sha2::Digest;
    let mut h: Box<dyn sha2::digest::DynDigest> =
        if sha256 { Box::new(sha2::Sha256::new()) } else { Box::new(sha1::Sha1::new()) };
    h.update(format!("blob {len}\0").as_bytes());
    h
}

/// Git blob id of `bytes` as they are, and with CRLF folded to LF when that differs
/// (what git stores for an `autocrlf` / `eol=crlf` checkout). Binary files are not folded.
pub fn blob_ids(bytes: &[u8], sha256: bool) -> (String, Option<String>) {
    let id = |b: &[u8]| {
        let mut h = blob_hash(b.len() as u64, sha256);
        h.update(b);
        crate::store::hex(&h.finalize())
    };
    let binary = bytes[..bytes.len().min(8000)].contains(&0); // as git tells them
    let lf = (!binary && bytes.windows(2).any(|w| w == b"\r\n")).then(|| {
        let mut v = Vec::with_capacity(bytes.len());
        for (i, &b) in bytes.iter().enumerate() {
            if b != b'\r' || bytes.get(i + 1) != Some(&b'\n') {
                v.push(b);
            }
        }
        id(&v)
    });
    (id(bytes), lf)
}

/// Git blob id of a stream of known length, without holding it in memory.
pub fn blob_id_stream(r: &mut dyn Read, len: u64, sha256: bool) -> std::io::Result<String> {
    let mut h = blob_hash(len, sha256);
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            return Ok(crate::store::hex(&h.finalize()));
        }
        h.update(&buf[..n]);
    }
}

fn lines(b: &[u8]) -> Vec<&[u8]> {
    let mut v: Vec<&[u8]> = b.split(|&c| c == b'\n').map(|l| l.strip_suffix(b"\r").unwrap_or(l)).collect();
    if v.last().is_some_and(|l| l.is_empty()) {
        v.pop();
    }
    v
}

/// Line hunks between two versions, numbered like `git diff -U0` (for a zero length, the
/// start is the line BEFORE the change). CRLF and LF compare equal.
pub fn diff_lines(old: &[u8], new: &[u8]) -> Vec<Hunk> {
    let (a, b) = (lines(old), lines(new));
    // A pathological pair degrades to coarser hunks instead of hanging.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    let ops = similar::capture_diff_slices_deadline(similar::Algorithm::Myers, &a, &b, Some(deadline));
    let mut raw: Vec<(usize, usize, usize, usize)> = Vec::new();
    for op in ops {
        if matches!(op, similar::DiffOp::Equal { .. }) {
            continue;
        }
        let (o, n) = (op.old_range(), op.new_range());
        match raw.last_mut() {
            // Touching changes are one hunk, as in git.
            Some(l) if o.start == l.1 && n.start == l.3 => {
                l.1 = o.end;
                l.3 = n.end;
            }
            _ => raw.push((o.start, o.end, n.start, n.end)),
        }
    }
    let side = |s: usize, e: usize| (if e > s { s as u32 + 1 } else { s as u32 }, (e - s) as u32);
    raw.into_iter()
        .map(|(os, oe, ns, ne)| {
            let ((old_start, old_len), (new_start, new_len)) = (side(os, oe), side(ns, ne));
            Hunk { old_start, old_len, new_start, new_len }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(os: u32, ol: u32, ns: u32, nl: u32) -> Hunk {
        Hunk { old_start: os, old_len: ol, new_start: ns, new_len: nl }
    }

    #[test]
    fn hunks_are_numbered_like_git_u0() {
        assert_eq!(diff_lines(b"a\nb\nc\n", b"a\nX\nc\n"), [h(2, 1, 2, 1)]);
        assert_eq!(diff_lines(b"a\nb\nc\n", b"a\nc\n"), [h(2, 1, 1, 0)]);
        assert_eq!(diff_lines(b"a\nc\n", b"a\nb\nc\n"), [h(1, 0, 2, 1)]);
        assert_eq!(diff_lines(b"", b"a\nb\n"), [h(0, 0, 1, 2)]);
        // Only the line endings differ: nothing changed.
        assert_eq!(diff_lines(b"a\nb\n", b"a\r\nb\r\n"), []);
    }

    #[test]
    fn blob_ids_match_git() {
        // `printf 'hello\n' | git hash-object --stdin`
        let lf = "ce013625030ba8dba906f756967f9e9ca394464a".to_string();
        assert_eq!(blob_ids(b"hello\n", false), (lf.clone(), None));
        assert_eq!(blob_ids(b"hello\r\n", false).1, Some(lf));
        assert_eq!(blob_ids(b"hello\0\r\n", false).1, None, "binary");
        // The same in a repo made with `--object-format=sha256`.
        let long = "2cf8d83d9ee29543b34a87727421fdecb7e3f3a183d337639025de576db9ebb4";
        assert_eq!(blob_ids(b"hello\n", true).0, long);
    }
}
