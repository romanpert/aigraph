//! The only way aigraph reads a working-tree file. The indexed repo is untrusted: a path
//! may be a symlink (or sit under a linked directory) pointing outside the repo, so every
//! read proves the file really lives under the root. File links are never followed.

use std::io::Read;
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Blocked {
    Gone,
    /// A symlink whose target stays in the repo (the target is indexed by its own path).
    Symlink(String),
    /// A symlink, or a file under a linked directory, that leaves the repo root.
    Outside(String),
    NotAFile,
    Unreadable,
}

impl Blocked {
    pub fn reason(&self) -> &'static str {
        match self {
            Blocked::Gone => "missing",
            Blocked::Symlink(_) => "symlink",
            Blocked::Outside(_) => "symlink_outside_repo",
            Blocked::NotAFile => "not_a_file",
            Blocked::Unreadable => "unreadable",
        }
    }
    /// What git stores as the blob of a symlink: its target text.
    pub fn link_text(&self) -> Option<&str> {
        match self {
            Blocked::Symlink(t) | Blocked::Outside(t) if !t.is_empty() => Some(t),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Root {
    path: PathBuf,
    canon: PathBuf,
}

impl Root {
    pub fn new(path: &Path) -> Root {
        let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        Root { path: path.to_path_buf(), canon }
    }

    fn join(&self, rel: &str) -> Result<PathBuf, Blocked> {
        let p = Path::new(rel);
        if rel.is_empty() || !p.components().all(|c| matches!(c, Component::Normal(_))) {
            return Err(Blocked::Outside(String::new()));
        }
        Ok(self.path.join(p))
    }

    /// `lstat`: never follows a link in the last component, never opens the file.
    pub fn stat(&self, rel: &str) -> Result<std::fs::Metadata, Blocked> {
        std::fs::symlink_metadata(self.join(rel)?).map_err(|_| Blocked::Gone)
    }

    /// Are mtime and size still these? `false` also when it takes a normal stat to know.
    pub fn quick_same(&self, rel: &str, mtime: i64, size: i64) -> bool {
        self.join(rel).is_ok_and(|p| crate::quick_stat::quick_stat(&p) == Some((mtime, size)))
    }

    /// Open a regular file proven to live under the root.
    pub fn open(&self, rel: &str) -> Result<(std::fs::File, std::fs::Metadata), Blocked> {
        let full = self.join(rel)?;
        let meta = std::fs::symlink_metadata(&full).map_err(|_| Blocked::Gone)?;
        if meta.file_type().is_symlink() {
            let text = std::fs::read_link(&full).map(|t| t.to_string_lossy().replace('\\', "/")).unwrap_or_default();
            let inside = std::fs::canonicalize(&full).is_ok_and(|c| c.starts_with(&self.canon));
            return Err(if inside { Blocked::Symlink(text) } else { Blocked::Outside(text) });
        }
        if !meta.is_file() {
            return Err(Blocked::NotAFile);
        }
        let parent = full.parent().ok_or(Blocked::NotAFile)?;
        if !std::fs::canonicalize(parent).is_ok_and(|c| c.starts_with(&self.canon)) {
            return Err(Blocked::Outside(String::new()));
        }
        let file = std::fs::File::open(&full).map_err(|_| Blocked::Unreadable)?;
        // Linux: ask the kernel what was really opened, so swapping a link in between the
        // check and the open cannot win.
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            let real =
                std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())).map_err(|_| Blocked::Unreadable)?;
            if !real.starts_with(&self.canon) {
                return Err(Blocked::Outside(String::new()));
            }
        }
        Ok((file, meta))
    }

    pub fn read(&self, rel: &str) -> Result<Vec<u8>, Blocked> {
        let (mut f, meta) = self.open(rel)?;
        let mut buf = Vec::with_capacity(meta.len() as usize);
        f.read_to_end(&mut buf).map_err(|_| Blocked::Unreadable)?;
        Ok(buf)
    }

    /// The text of a config file; one too large to be one is not read.
    pub fn read_config(&self, rel: &str) -> Option<String> {
        let small = self.stat(rel).is_ok_and(|m| m.len() <= crate::index::MAX_FILE_BYTES);
        let bytes = small.then(|| self.read(rel).ok()).flatten()?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }
}
