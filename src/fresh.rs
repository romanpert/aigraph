//! The stamp and the gate. Every read goes through `ready()`: it compares the stamp with
//! HEAD and the working tree, updates incrementally (default) or refuses with exit 3.
//!
//! Cheap by design, no process spawned when nothing changed: HEAD is read from the git
//! dir; files are compared by mtime+size (then content sha1 only for those that moved);
//! new files are noticed through directory mtimes (an entry added or removed changes its
//! directory's mtime), which triggers a re-listing. So does an edit to what decides which
//! files are listed: `.gitignore`, `info/exclude`, the set of tracked files.

use crate::error::{Fail, Res};
use crate::git::{Files, Repo};
use crate::index::{self, Extractors, Listing, Report};
use crate::old_index;
use crate::safe_fs::Root;
use crate::store::{self, Stamp, Store};
use rayon::prelude::*;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::PathBuf;

#[derive(Debug, Clone, Default)]
pub struct Opts {
    pub dir: PathBuf,
    pub db: Option<PathBuf>,
    pub org: Option<String>,
    pub no_update: bool,
    pub extractors: Extractors,
}

pub struct Ready {
    pub repo: Repo,
    pub store: Store,
    pub stamp: Stamp,
    pub fresh: bool,
    pub updated: Option<Report>,
}

impl Ready {
    pub fn index_json(&self) -> Value {
        self.stamp.to_json(self.fresh)
    }
}

/// The index named by `--db` or `AIGRAPH_DB`.
pub fn custom_db(opts: &Opts) -> Option<PathBuf> {
    opts.db.clone().or_else(|| std::env::var("AIGRAPH_DB").ok().filter(|p| !p.is_empty()).map(PathBuf::from))
}

/// Where this work tree keeps its indexes by default.
pub fn default_dir(repo: &Repo) -> PathBuf {
    repo.git_dir.join("aigraph")
}

pub fn db_path(repo: &Repo, opts: &Opts) -> PathBuf {
    // The schema is in the name: a session still running an older aigraph keeps its own.
    custom_db(opts).unwrap_or_else(|| default_dir(repo).join(format!("index-{}.db", crate::store::SCHEMA_VERSION)))
}

pub fn open_repo(opts: &Opts) -> Res<Repo> {
    Repo::discover(&opts.dir).map_err(|e| Fail::usage(format!("{e:#}")))
}

/// What differs between the store and the working tree.
#[derive(Debug, Default)]
pub struct Drift {
    pub head: Option<String>,
    pub head_changed: bool,
    /// Indexed-language files whose content changed, appeared or disappeared.
    pub changed: Vec<String>,
    /// Files whose stat moved but content did not (stat cache refresh only).
    pub touched: Vec<String>,
    /// A fresh listing, when something said the file set may have changed.
    pub listing: Option<Files>,
    /// Git's index was written, but it tracks the same files: what to remember it by.
    pub git_index: Option<String>,
}

impl Drift {
    pub fn is_fresh(&self) -> bool {
        !self.head_changed && self.changed.is_empty()
    }

    /// What an update has to do: the file list, and the only files it has to look at.
    pub fn plan(self) -> (Listing, Vec<String>) {
        let look = self.changed.into_iter().chain(self.touched).collect();
        (self.listing.map(Listing::Given).unwrap_or(Listing::Stored), look)
    }
}

/// Time since the start of a phase, on stderr, when `AIGRAPH_TRACE` is set.
pub fn tracer(phase: &'static str) -> impl Fn(&str) {
    let on = std::env::var_os("AIGRAPH_TRACE").is_some();
    let t = std::time::Instant::now();
    move |what| {
        if on {
            eprintln!("{phase} {what}: {:.1} ms", t.elapsed().as_secs_f64() * 1000.0);
        }
    }
}

/// Compare the store with HEAD and the working tree. Read-only.
pub fn drift(repo: &Repo, store: &Store, stamp: &Stamp) -> Res<Drift> {
    let lap = tracer("gate");
    let mut d = Drift { head: repo.head()?, ..Default::default() };
    d.head_changed = d.head != stamp.head_commit;
    let conn = &store.conn;
    let mut tracked: Vec<(String, i64, i64, String)> = Vec::new();
    {
        let mut st = conn.prepare(
            "SELECT path, mtime_ns, size, blob_sha FROM files
             UNION ALL SELECT path, mtime_ns, size, blob_sha FROM unmapped WHERE lang IS NOT NULL",
        )?;
        let rows = st.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<i64>>(1)?.unwrap_or(0),
                r.get::<_, Option<i64>>(2)?.unwrap_or(0),
                r.get::<_, Option<String>>(3)?.unwrap_or_default(),
            ))
        })?;
        for row in rows {
            tracked.push(row?);
        }
    }
    lap("head + stored stats");
    let root = &repo.root;
    let safe = Root::new(root);
    let moved: Vec<(String, bool)> = tracked
        .par_iter()
        .filter_map(|(p, mtime, size, sha)| {
            if safe.quick_same(p, *mtime, *size) {
                return None;
            }
            match safe.stat(p) {
                Err(_) => Some((p.clone(), true)),
                Ok(m) => {
                    if index::mtime_ns(&m) == *mtime && m.len() as i64 == *size {
                        return None;
                    }
                    let same = index::content_sha(&safe, p, &m) == *sha;
                    Some((p.clone(), !same))
                }
            }
        })
        .collect();
    for (p, real) in moved {
        if real {
            d.changed.push(p);
        } else {
            d.touched.push(p);
        }
    }
    lap("file stats");
    let mut dirs: Vec<(String, i64)> = Vec::new();
    {
        let mut st = conn.prepare("SELECT path, mtime_ns FROM dirs")?;
        for row in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
            dirs.push(row?);
        }
    }
    let moved = dirs.is_empty() || dirs.par_iter().any(|(p, m)| index::mtime_of(&root.join(p)) != *m);
    lap("dir stats");
    if moved || other_files_tracked(repo, store, &mut d)? {
        let listing = index::discover(repo)?;
        let known: HashSet<String> = {
            let mut st = conn.prepare("SELECT path FROM files UNION ALL SELECT path FROM unmapped")?;
            let rows = st.query_map([], |r| r.get::<_, String>(0))?;
            rows.collect::<Result<_, _>>()?
        };
        let now: HashSet<&str> = listing.paths.iter().map(String::as_str).collect();
        let already: HashSet<String> = d.changed.iter().cloned().collect();
        for p in &listing.paths {
            if !known.contains(p) && crate::model::Lang::from_path(p).is_some() && !already.contains(p) {
                d.changed.push(p.clone());
            }
        }
        for p in &known {
            if !now.contains(p.as_str()) && crate::model::Lang::from_path(p).is_some() && !already.contains(p) {
                d.changed.push(p.clone());
            }
        }
        d.listing = Some(listing);
    }
    d.changed.extend(crate::configs::changed(&safe, conn, d.listing.as_ref().map(|l| &l.paths[..]))?);
    lap("done");
    d.changed.sort();
    d.changed.dedup();
    Ok(d)
}

/// `git add -f` and `git rm --cached` change what is listed, and no directory. Git writes its
/// index for many other reasons, so the tracked paths are compared before listing again.
fn other_files_tracked(repo: &Repo, store: &Store, d: &mut Drift) -> Res<bool> {
    let was = store.meta("git_index")?.unwrap_or_default();
    let (mtime, size) = repo.index_stat();
    let now = format!("{mtime} {size} ");
    if was.starts_with(&now) {
        return Ok(false);
    }
    let tracked = repo.tracked()?;
    if was.rsplit(' ').next() != Some(&tracked) {
        return Ok(true);
    }
    // Written a moment ago, it may be written again without looking different.
    let settled = index::is_settled(mtime, index::now_ns());
    d.git_index = settled.then(|| now + &tracked);
    Ok(false)
}

fn stale(stamp: Option<&Stamp>, repo: &Repo, d: Option<&Drift>, why: &str) -> Fail {
    let head = d.and_then(|d| d.head.clone()).or_else(|| repo.head().ok().flatten());
    let behind = match (stamp.and_then(|s| s.head_commit.clone()), head.clone()) {
        (Some(a), Some(b)) if a != b => repo.count_commits(&a, &b),
        _ => Some(0),
    };
    Fail::new("stale", 3, why.to_string())
        .with("index", stamp.map(|s| s.to_json(false)).unwrap_or(Value::Null))
        .with("head", json!(head))
        .with("behind", json!(behind))
        .with("changed_files", json!(d.map(|d| d.changed.len()).unwrap_or(0)))
        .with("fix", json!(if stamp.is_some() { "aigraph update" } else { "aigraph index" }))
}

pub fn check_versions(stamp: &Stamp) -> Res<()> {
    if !stamp.is_current() {
        return Err(Fail::new(
            "rebuild_required",
            3,
            format!(
                "index built by aigraph {} (schema {}), this is {} (schema {})",
                stamp.tool_version,
                stamp.schema_version,
                store::TOOL_VERSION,
                store::SCHEMA_VERSION
            ),
        )
        .with("index", stamp.to_json(false))
        .with("fix", json!("aigraph index --full")));
    }
    Ok(())
}

pub fn check_org(stamp: &Stamp, opts: &Opts) -> Res<()> {
    if let Some(org) = &opts.org {
        if stamp.org_id.as_deref() != Some(org.as_str()) {
            return Err(Fail::new(
                "org_mismatch",
                3,
                format!("index belongs to org {:?}, opened with --org {org:?}", stamp.org_id),
            )
            .with("index_org", json!(stamp.org_id))
            .with("org", json!(org)));
        }
    }
    Ok(())
}

/// The gate: an open, fresh store, or the contract's error.
pub fn ready(opts: &Opts) -> Res<Ready> {
    let repo = open_repo(opts)?;
    let path = db_path(&repo, opts);
    let none = |repo: &Repo| stale(None, repo, None, "no index yet");
    let mut store = match path.exists() {
        true => Store::open(&path)?,
        false if opts.no_update => return Err(none(&repo)),
        false => Store::create(&path)?,
    };
    if store.is_blank()? {
        if opts.no_update || store.read_only {
            return Err(none(&repo));
        }
        let b = index::Build { org: opts.org.as_deref(), again: false };
        if let Some(rep) = index::build(&repo, &mut store, &b, opts.extractors)? {
            old_index::sweep(&repo, opts);
            let stamp = store.stamp()?;
            return Ok(Ready { repo, store, stamp, fresh: true, updated: Some(rep) });
        }
    }
    let stamp = store.stamp()?;
    check_versions(&stamp)?;
    check_org(&stamp, opts)?;
    let d = drift(&repo, &store, &stamp)?;
    if let Some(line) = d.git_index.as_ref().filter(|_| !store.read_only) {
        store::set_meta(&store.conn, "git_index", line)?;
    }
    if d.is_fresh() {
        store.proven = !(store.read_only && d.listing.is_some());
        if !store.read_only && (!d.touched.is_empty() || d.listing.is_some()) {
            // Stat cache refresh only: content is identical, the stamp stays.
            let (listing, look) = d.plan();
            index::update(&repo, &mut store, listing, Some(&look), opts.extractors)?;
        }
        let stamp = store.stamp()?;
        return Ok(Ready { repo, store, stamp, fresh: true, updated: None });
    }
    if opts.no_update || store.read_only {
        let why = if store.read_only { "index is stale and read-only" } else { "index is stale (--no-update)" };
        return Err(stale(Some(&stamp), &repo, Some(&d), why));
    }
    let (listing, look) = d.plan();
    let rep = index::update(&repo, &mut store, listing, Some(&look), opts.extractors)?;
    old_index::sweep(&repo, opts);
    let stamp = store.stamp()?;
    Ok(Ready { repo, store, stamp, fresh: true, updated: Some(rep) })
}

/// For `status`: open and measure drift without updating.
pub fn inspect(opts: &Opts) -> Res<(Repo, Store, Stamp, Drift)> {
    let repo = open_repo(opts)?;
    let path = db_path(&repo, opts);
    if !path.exists() {
        return Err(stale(None, &repo, None, "no index yet"));
    }
    let store = Store::open(&path)?;
    if store.is_blank()? {
        return Err(stale(None, &repo, None, "no index yet"));
    }
    let stamp = store.stamp()?;
    check_versions(&stamp)?;
    check_org(&stamp, opts)?;
    let d = drift(&repo, &store, &stamp)?;
    Ok((repo, store, stamp, d))
}
