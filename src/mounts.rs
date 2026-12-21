//! Where each HTTP router ends up mounted: `include_router` prefixes joined transitively.
//! The include graph comes from an untrusted repo, so every bound is explicit and a router
//! whose list of mounts is incomplete says so: a shortened path is never returned.

use crate::paths::normalize_path;
use crate::resolve::{Fx, FxMap, FxSet};
use std::hash::BuildHasherDefault;

/// A router: (file, local name).
pub type Node = (usize, String);
/// Router -> the routers it is mounted on, each with its include prefix.
pub type Includes = FxMap<Node, Vec<(Node, Option<String>)>>;

/// Most mount paths kept for one router.
pub const MAX_PATHS: usize = 256;
/// Longest joined prefix, in bytes.
pub const MAX_LEN: usize = 2048;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Mounts {
    /// Complete prefixes, from a root down to (not including) this router's own prefix.
    pub paths: Vec<String>,
    /// Some mounts are missing: a cycle, or one of the caps, on the way up.
    pub truncated: bool,
}

/// Mounts of every router in the include graph, each computed once, parents first. Routers
/// in a cycle keep the complete paths they have through routers outside it. `steps` counts
/// links followed and prefixes joined.
pub fn compute(includes: &Includes, own_prefix: &dyn Fn(&Node) -> Option<String>, steps: &mut u64) -> FxMap<Node, Mounts> {
    // Dense ids, in a stable order.
    let mut nodes: Vec<&Node> = includes.iter().flat_map(|(c, ps)| std::iter::once(c).chain(ps.iter().map(|p| &p.0))).collect();
    nodes.sort_unstable();
    nodes.dedup();
    let id: FxMap<&Node, usize> = nodes.iter().enumerate().map(|(i, n)| (*n, i)).collect();
    let mut parents: Vec<Vec<(usize, &str)>> = vec![Vec::new(); nodes.len()];
    for (child, ps) in includes {
        let v = &mut parents[id[child]];
        v.extend(ps.iter().map(|(p, prefix)| (id[p], prefix.as_deref().unwrap_or(""))));
        v.sort_unstable();
        v.dedup();
    }
    let prefix: Vec<String> = nodes.iter().map(|n| own_prefix(n).unwrap_or_default()).collect();
    let mut res: Vec<Mounts> = vec![Mounts::default(); nodes.len()];
    let mut comp_of = vec![usize::MAX; nodes.len()];
    for (c, comp) in components(&parents).into_iter().enumerate() {
        for &n in &comp {
            comp_of[n] = c;
        }
        for &n in &comp {
            if parents[n].is_empty() {
                res[n].paths.push(String::new()); // a root: mounted at ""
                continue;
            }
            let mut out = Mounts::default();
            let mut seen: FxSet<String> = FxSet::with_hasher(BuildHasherDefault::<Fx>::default());
            'all: for &(p, include) in &parents[n] {
                *steps += 1;
                if comp_of[p] == c {
                    out.truncated = true; // the way up comes back here
                    continue;
                }
                out.truncated |= res[p].truncated;
                for m in &res[p].paths {
                    *steps += 1;
                    if m.len() + prefix[p].len() + include.len() + 2 > MAX_LEN {
                        out.truncated = true;
                        continue;
                    }
                    let joined = normalize_path(&format!("{m}/{}/{include}", prefix[p]));
                    if seen.contains(&joined) {
                        continue;
                    }
                    if out.paths.len() == MAX_PATHS {
                        out.truncated = true;
                        break 'all;
                    }
                    seen.insert(joined.clone());
                    out.paths.push(joined);
                }
            }
            res[n] = out;
        }
    }
    nodes.into_iter().cloned().zip(res).collect()
}

/// Strongly connected components of `n -> next[n]`, those reachable from a component before
/// the component itself (Tarjan, iterative: depth is under the repo's control).
fn components(next: &[Vec<(usize, &str)>]) -> Vec<Vec<usize>> {
    const NEW: usize = usize::MAX;
    let n = next.len();
    let (mut index, mut low, mut on_stack) = (vec![NEW; n], vec![0usize; n], vec![false; n]);
    let (mut stack, mut out, mut count) = (Vec::new(), Vec::new(), 0usize);
    for start in 0..n {
        if index[start] != NEW {
            continue;
        }
        let mut work = vec![(start, 0usize)];
        while let Some((v, i)) = work.pop() {
            if i == 0 {
                index[v] = count;
                low[v] = count;
                count += 1;
                stack.push(v);
                on_stack[v] = true;
            } else {
                let child = next[v][i - 1].0;
                low[v] = low[v].min(low[child]);
            }
            let mut descend = None;
            for (k, &(w, _)) in next[v].iter().enumerate().skip(i) {
                if index[w] == NEW {
                    descend = Some((k, w));
                    break;
                }
                if on_stack[w] {
                    low[v] = low[v].min(index[w]);
                }
            }
            if let Some((k, w)) = descend {
                work.push((v, k + 1));
                work.push((w, 0));
                continue;
            }
            if low[v] == index[v] {
                let mut comp = Vec::new();
                while let Some(w) = stack.pop() {
                    on_stack[w] = false;
                    comp.push(w);
                    if w == v {
                        break;
                    }
                }
                comp.sort_unstable();
                out.push(comp);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(s: &str) -> Node {
        (0, s.to_string())
    }
    fn graph(edges: &[(&str, &str, &str)]) -> Includes {
        let mut g = Includes::default();
        for (child, parent, prefix) in edges {
            g.entry(n(child)).or_default().push((n(parent), Some(prefix.to_string())));
        }
        g
    }
    fn run(edges: &[(&str, &str, &str)], node: &str) -> Mounts {
        compute(&graph(edges), &|_| None, &mut 0)[&n(node)].clone()
    }

    #[test]
    fn chain_and_diamond() {
        let m = run(&[("c", "b", "/b"), ("b", "a", "/a")], "c");
        assert_eq!(m, Mounts { paths: vec!["/a/b".into()], truncated: false });
        let m = run(&[("d", "b", "/x"), ("d", "c", "/y"), ("b", "a", "/b"), ("c", "a", "/c")], "d");
        assert_eq!(m, Mounts { paths: vec!["/b/x".into(), "/c/y".into()], truncated: false });
    }

    #[test]
    fn cycles_are_marked_and_keep_their_complete_paths() {
        let e = [("a", "b", "/1"), ("b", "a", "/2"), ("a", "app", "/m"), ("leaf", "b", "/l")];
        assert_eq!(run(&e, "a"), Mounts { paths: vec!["/m".into()], truncated: true });
        // b is reached only through the cycle; so is leaf. No path, and it says so.
        assert_eq!(run(&e, "b"), Mounts { paths: vec![], truncated: true });
        assert_eq!(run(&e, "leaf"), Mounts { paths: vec![], truncated: true });
        assert_eq!(run(&[("s", "s", "/s")], "s"), Mounts { paths: vec![], truncated: true });
    }

    #[test]
    fn long_prefixes_are_cut_whole() {
        let long = "/".to_string() + &"x".repeat(MAX_LEN);
        assert_eq!(run(&[("b", "a", &long)], "b"), Mounts { paths: vec![], truncated: true });
    }

    #[test]
    fn very_deep_chains_do_not_recurse() {
        let names: Vec<String> = (0..50_000).map(|i| format!("r{i}")).collect();
        let mut g = Includes::default();
        for w in names.windows(2) {
            g.entry(n(&w[1])).or_default().push((n(&w[0]), None));
        }
        let mut steps = 0;
        assert!(!compute(&g, &|_| None, &mut steps)[&n("r49999")].truncated);
        assert!(steps <= 100_000);
    }
}
