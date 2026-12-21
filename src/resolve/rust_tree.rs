//! The Rust module tree: which file is which module of which crate. Read from the `mod x;`
//! rows and the `Cargo.toml` files (as data: cargo is never run), and small enough to be
//! built whole on every update. `print` tells whether it changed since the last one.

use super::*;
use std::collections::{BTreeMap, BTreeSet};
use toml::Value;

/// Far above any real one (a few KB); a bigger one is not read.
const MAX_MANIFEST: u64 = 1024 * 1024;

#[derive(Default)]
pub(super) struct Tree {
    /// `(file, inline modules and name)` -> the module's file: by the name declared, and by
    /// the declaration as written (`#[path]` differs).
    children: FxMap<(usize, String), usize>,
    declared: FxMap<(usize, String), usize>,
    /// The module that declares a file: its file, and the inline modules around the `mod`.
    parents: FxMap<usize, (usize, String)>,
    roots: FxMap<usize, usize>,
    libs: FxSet<usize>,
    /// Library crates by name, and the other names a package gives to them.
    crates: FxMap<String, Vec<usize>>,
    renamed: FxMap<(String, String), String>,
    /// Directories of packages.
    packages: FxSet<String>,
    pub(super) print: String,
}

/// What one `Cargo.toml` says.
#[derive(Debug, Default)]
struct Manifest {
    dir: String,
    package: bool,
    lib_name: String,
    lib: String,
    /// Paths given to other targets.
    targets: Vec<String>,
    /// Dependencies under another name: `(name here, package)`.
    renamed: Vec<(String, String)>,
}

fn crate_name(package: &str) -> String {
    package.replace('-', "_")
}

impl Manifest {
    fn read(root: &Root, path: &str) -> Option<Manifest> {
        if root.stat(path).ok()?.len() > MAX_MANIFEST {
            return None;
        }
        let v: toml::Table = toml::from_str(&root.read_to_string(path)?).ok()?;
        let dir = parent_dir(path).to_string();
        let text = |v: Option<&Value>, key: &str| v.and_then(|v| v.get(key)).and_then(Value::as_str).map(String::from);
        let name = text(v.get("package"), "name");
        let lib = text(v.get("lib"), "path").unwrap_or_else(|| "src/lib.rs".into());
        let mut m = Manifest {
            package: v.contains_key("package"),
            lib_name: text(v.get("lib"), "name").or(name).map(|n| crate_name(&n)).unwrap_or_default(),
            lib: join_norm(&dir, &lib),
            ..Default::default()
        };
        for kind in ["bin", "test", "example", "bench"] {
            let all = v.get(kind).and_then(Value::as_array).into_iter().flatten();
            m.targets.extend(all.filter_map(|t| text(Some(t), "path")).map(|p| join_norm(&dir, &p)));
        }
        m.targets.extend(text(v.get("package"), "build").map(|p| join_norm(&dir, &p)));
        let none = toml::Table::new();
        let table = |v: Option<&Value>| v.and_then(Value::as_table).cloned().unwrap_or_else(|| none.clone());
        let mut holders = vec![v.clone(), table(v.get("workspace"))];
        holders.extend(table(v.get("target")).values().filter_map(Value::as_table).cloned());
        for h in &holders {
            for kind in ["dependencies", "dev-dependencies", "build-dependencies"] {
                for (name, dep) in table(h.get(kind)) {
                    m.renamed.extend(text(Some(&dep), "package").map(|p| (crate_name(&name), crate_name(&p))));
                }
            }
        }
        m.dir = dir;
        Some(m)
    }
}

/// The directory where the modules a file declares live.
fn home(path: &str, is_root: bool) -> String {
    let stem = path.strip_suffix(".rs").unwrap_or(path);
    if is_root || stem == "mod" || stem.ends_with("/mod") {
        return parent_dir(path).to_string();
    }
    stem.to_string()
}

impl Tree {
    pub(super) fn read(c: &Ctx, conn: &Connection, root: &Root) -> Result<Tree> {
        let mut t = Tree::default();
        let mut manifests: Vec<&String> = c.all_paths.iter().filter(|p| *p == "Cargo.toml" || p.ends_with("/Cargo.toml")).collect();
        manifests.sort_unstable();
        let manifests: Vec<Manifest> = manifests.into_iter().filter_map(|p| Manifest::read(root, p)).collect();

        let mut files: Vec<usize> = (0..c.files.len()).filter(|&f| c.files[f].lang == Lang::Rust).collect();
        files.sort_unstable_by(|a, b| c.files[*a].path.cmp(&c.files[*b].path));
        let mut mods: BTreeMap<usize, Vec<(String, String)>> = BTreeMap::new();
        let mut st = conn.prepare(
            "SELECT file_id, local, module FROM imports WHERE module >= 'self::' AND module < 'self:;' AND imported IS NULL ORDER BY id",
        )?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let Some(&f) = c.file_by_id.get(&r.get(0)?) else { continue };
            let module: String = r.get(2)?;
            mods.entry(f).or_default().push((r.get(1)?, module["self::".len()..].to_string()));
        }
        let shown: Vec<String> = files.iter().map(|f| format!("{}\0{:?}", c.files[*f].path, mods.get(f))).collect();
        t.print = crate::store::sha1_hex(format!("{manifests:?}\n{}", shown.join("\n")).as_bytes());

        let (libs, mains) = t.targets(c, &manifests, &files);
        t.libs = libs.iter().copied().collect();
        let roots: FxSet<usize> = libs.iter().chain(&mains).copied().collect();
        for &f in &files {
            for (local, module) in mods.get(&f).into_iter().flatten() {
                t.declare(c, f, roots.contains(&f), local, module);
            }
        }
        // A file declared twice (by the library and the binary) belongs to the first to come.
        let mut kids: BTreeMap<usize, BTreeSet<(String, usize)>> = BTreeMap::new();
        for ((f, name), &child) in &t.children {
            kids.entry(*f).or_default().insert((name.clone(), child));
        }
        for &r in libs.iter().chain(&mains) {
            t.adopt(r, r, &kids);
        }
        // Files no one declares (made by a macro, or left behind): their place in the
        // directories tells whose they are.
        for &f in &files {
            if t.roots.contains_key(&f) {
                continue;
            }
            let up = c.files[f].path.strip_suffix("/mod.rs").or_else(|| c.files[f].path.strip_suffix(".rs")).unwrap_or("");
            let (dir, name) = (parent_dir(up), last_part(up));
            let by_place = |p: String| c.file_by_path.get(&p).copied().filter(|&p| p != f);
            let above = by_place(format!("{dir}.rs")).or_else(|| by_place(join_norm(dir, "mod.rs"))).or_else(|| {
                let near = libs.iter().chain(&mains).copied();
                near.filter(|&r| r != f && parent_dir(&c.files[r].path) == dir).min_by_key(|r| (!libs.contains(r), *r))
            });
            let lib = t.package_of(&c.files[f].path).and_then(|d| libs.iter().copied().find(|&l| t.package_of(&c.files[l].path) == Some(d)));
            if let Some(p) = above {
                t.parents.insert(f, (p, String::new()));
                t.children.entry((p, name.to_string())).or_insert(f);
            }
            t.adopt(f, above.and_then(|p| t.roots.get(&p).copied()).or(lib).unwrap_or(f), &kids);
        }
        Ok(t)
    }

    /// The files that start a crate: libraries, and the rest.
    fn targets(&mut self, c: &Ctx, manifests: &[Manifest], files: &[usize]) -> (Vec<usize>, Vec<usize>) {
        let (mut libs, mut rest) = (Vec::new(), Vec::new());
        for m in manifests {
            for (name, package) in &m.renamed {
                self.renamed.insert((m.dir.clone(), name.clone()), package.clone());
            }
            if !m.package {
                continue;
            }
            self.packages.insert(m.dir.clone());
            if let Some(&f) = c.file_by_path.get(&m.lib) {
                libs.push(f);
                self.crates.entry(m.lib_name.clone()).or_default().push(f);
            }
            rest.extend(m.targets.iter().filter_map(|p| c.file_by_path.get(p)));
        }
        // What cargo finds by itself.
        for &f in files {
            let path = &c.files[f].path;
            let inside = match self.package_of(path) {
                Some("") => path.as_str(),
                Some(d) => &path[d.len() + 1..],
                // No (readable) manifest: by the names they always have.
                None => {
                    match last_part(path) {
                        "lib.rs" => libs.push(f),
                        "main.rs" => rest.push(f),
                        _ => {}
                    }
                    continue;
                }
            };
            let parts: Vec<&str> = inside.split('/').collect();
            let found = matches!(
                parts[..],
                ["build.rs"]
                    | ["src", "main.rs"]
                    | ["src", "bin", _]
                    | ["src", "bin", _, "main.rs"]
                    | ["tests" | "examples" | "benches", _]
                    | ["tests" | "examples" | "benches", _, "main.rs"]
            );
            if found && !libs.contains(&f) {
                rest.push(f);
            }
        }
        (libs, rest)
    }

    /// The directory of the package a path is in.
    fn package_of<'p>(&self, path: &'p str) -> Option<&'p str> {
        let mut dir = parent_dir(path);
        loop {
            if self.packages.contains(dir) {
                return Some(dir);
            }
            if dir.is_empty() {
                return None;
            }
            dir = parent_dir(dir);
        }
    }

    /// `mod local;` in file `f`; `module` is the same, or ends with the path of `#[path]`.
    fn declare(&mut self, c: &Ctx, f: usize, is_root: bool, local: &str, module: &str) {
        let path = &c.files[f].path;
        let (inner, last) = module.rsplit_once("::").unwrap_or(("", module));
        let base = home(path, is_root);
        let within = join_norm(&base, &inner.replace("::", "/"));
        let file = if last == local {
            let at = join_norm(&within, local);
            c.file_by_path.get(&format!("{at}.rs")).or_else(|| c.file_by_path.get(&format!("{at}/mod.rs")))
        } else {
            let from = if inner.is_empty() { parent_dir(path) } else { &within };
            c.file_by_path.get(&join_norm(from, last))
        };
        // Not itself: `#[path]` can say anything.
        if let Some(&file) = file.filter(|&&x| x != f) {
            let name = if inner.is_empty() { local.to_string() } else { format!("{inner}::{local}") };
            self.children.entry((f, name)).or_insert(file);
            self.declared.insert((f, module.to_string()), file);
        }
    }

    /// Give `file` and all below it to the crate `root`, unless another has them.
    fn adopt(&mut self, file: usize, root: usize, kids: &BTreeMap<usize, BTreeSet<(String, usize)>>) {
        let mut left = vec![file];
        while let Some(f) = left.pop() {
            if self.roots.contains_key(&f) {
                continue;
            }
            self.roots.insert(f, root);
            for (name, k) in kids.get(&f).into_iter().flatten() {
                // (A crate's own start has no parent, whoever names it.)
                if *k != root && !self.roots.contains_key(k) && !self.parents.contains_key(k) {
                    let inner = name.rsplit_once("::").map_or("", |(i, _)| i);
                    self.parents.insert(*k, (f, inner.to_string()));
                    left.push(*k);
                }
            }
        }
    }

    pub(super) fn child(&self, file: usize, inner: &str, name: &str) -> Option<usize> {
        let key = if inner.is_empty() { name.to_string() } else { format!("{inner}::{name}") };
        self.children.get(&(file, key)).copied()
    }

    pub(super) fn declared(&self, file: usize, module: &str) -> Option<usize> {
        self.declared.get(&(file, module.to_string())).copied()
    }

    pub(super) fn parent(&self, file: usize) -> Option<(usize, &str)> {
        self.parents.get(&file).map(|(f, inner)| (*f, inner.as_str()))
    }

    pub(super) fn root(&self, file: usize) -> usize {
        self.roots.get(&file).copied().unwrap_or(file)
    }

    pub(super) fn in_library(&self, file: usize) -> bool {
        self.libs.contains(&self.root(file))
    }

    /// The library that code in `path` calls `name`.
    pub(super) fn extern_crate(&self, c: &Ctx, file: usize, name: &str) -> Option<usize> {
        let mut renamed = None;
        if !self.renamed.is_empty() {
            // The package's own manifest, then the workspace above it.
            let mut dir = parent_dir(&c.files[file].path);
            while renamed.is_none() {
                renamed = self.renamed.get(&(dir.to_string(), name.to_string()));
                if dir.is_empty() {
                    break;
                }
                dir = parent_dir(dir);
            }
        }
        let all = self.crates.get(renamed.map_or(name, String::as_str))?;
        c.pick_nearest(all, file)
    }
}

fn last_part(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}
