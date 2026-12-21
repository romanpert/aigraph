//! HTTP paths: one normal form for both sides, and which serve paths a call reaches.
//!
//! Normal form: `{}` is one segment whatever its name; `{...}` is one or more (Next.js
//! `[...x]`, FastAPI `{x:path}`); `{...?}` is zero or more (Next.js `[[...x]]`).

use crate::resolve::{Conf, FxMap};
use std::cmp::Reverse;

pub const MANY: &str = "{...}";
pub const ANY: &str = "{...?}";

/// Most serve paths one call is joined to, and most candidates looked at for it.
pub const MAX_HITS: usize = 256;
const MAX_SCAN: usize = 10_000;

fn placeholder(seg: &str) -> Option<&'static str> {
    let inner = |a: char, b: char| seg.strip_prefix(a).and_then(|s| s.strip_suffix(b));
    if let Some(s) = inner('{', '}') {
        return Some(match s.strip_prefix("...") {
            Some(name) if name.ends_with('?') => ANY,
            Some(_) => MANY,
            None if s.ends_with(":path") => MANY,
            None => "{}",
        });
    }
    if let Some(s) = inner('[', ']') {
        return Some(match (s.starts_with("[..."), s.starts_with("...")) {
            (true, _) => ANY,
            (_, true) => MANY,
            _ => "{}",
        });
    }
    seg.starts_with(':').then_some("{}")
}

/// `{x}`, `${x}`, `:x` -> `{}`; host, query string, empty segments and trailing slash dropped.
pub fn normalize_path(p: &str) -> String {
    let mut s = p.trim();
    if let Some(i) = s.find("://") {
        let rest = &s[i + 3..];
        s = rest.find('/').map(|j| &rest[j..]).unwrap_or("/");
    }
    // The `?` of an optional catch-all is not a query string.
    if let Some(i) = s.char_indices().find(|&(i, c)| c == '#' || (c == '?' && !s[i..].starts_with("?}"))).map(|x| x.0) {
        s = &s[..i];
    }
    let mut out = String::with_capacity(s.len() + 1);
    for seg in s.split('/') {
        if seg.is_empty() {
            continue;
        }
        out.push('/');
        if let Some(ph) = placeholder(seg) {
            out.push_str(ph);
        } else if seg.contains("${") {
            let mut rest = seg;
            while let Some(i) = rest.find("${") {
                out.push_str(&rest[..i]);
                out.push_str("{}");
                rest = match rest[i..].find('}') {
                    Some(j) => &rest[i + j + 1..],
                    None => "",
                };
            }
            out.push_str(rest);
        } else {
            out.push_str(seg);
        }
    }
    if out.is_empty() {
        out.push('/');
    }
    out
}

fn segments(p: &str) -> Vec<&str> {
    p.split('/').filter(|s| !s.is_empty()).collect()
}

/// A serve path with a catch-all, cut around it.
struct Wild<'a> {
    before: Vec<&'a str>,
    after: Vec<&'a str>,
    /// Fewest segments the catch-all takes.
    min: usize,
}

impl<'a> Wild<'a> {
    fn parse(serve: &'a str) -> Option<Wild<'a>> {
        let mut before = segments(serve);
        let i = before.iter().position(|s| *s == MANY || *s == ANY)?;
        let after = before.split_off(i + 1);
        let min = usize::from(before.pop() == Some(MANY));
        Some(Wild { before, after, min })
    }

    fn rest_fits(&self, rest: &[&str]) -> bool {
        rest.len() >= self.min + self.after.len() && rest.ends_with(&self.after)
    }

    /// Confidence of the join and segments of evidence for it.
    fn reaches(&self, call: &[&str]) -> Option<(Conf, usize)> {
        if call.len() >= self.before.len() && call.starts_with(&self.before) && self.rest_fits(&call[self.before.len()..]) {
            // A catch-all at the root says nothing about whose path this is.
            let named = self.before.iter().chain(&self.after).any(|s| *s != "{}");
            return Some((if named { Conf::Exact } else { Conf::Name }, self.before.len()));
        }
        // Base-URL prefixed call: it starts somewhere inside `before`.
        let from = call.iter().position(|s| *s != "{}")?;
        let call = &call[from..];
        // Two segments of evidence, or one when the catch-all takes just one: then it is
        // the plain `/x/{}` of the suffix rule.
        (1..=self.before.len().min(call.len()))
            .rev()
            .filter(|&k| k >= 2 || call.len() == 2)
            .find(|&k| self.before.ends_with(&call[..k]) && self.rest_fits(&call[k..]))
            .map(|k| (Conf::Name, k))
    }
}

/// Serve paths, indexed so that a call looks only at those that may match it.
#[derive(Default)]
pub struct ServeIndex<'a> {
    exact: FxMap<&'a str, Vec<usize>>,
    /// By last two segments.
    by_tail: FxMap<(&'a str, &'a str), Vec<(usize, &'a str)>>,
    /// Catch-alls, by the last segment before them (`""` at the root).
    wild: FxMap<&'a str, Vec<(usize, Wild<'a>)>>,
}

impl<'a> ServeIndex<'a> {
    pub fn add(&mut self, id: usize, path: &'a str) {
        self.exact.entry(path).or_default().push(id);
        if let Some(w) = Wild::parse(path) {
            self.wild.entry(w.before.last().copied().unwrap_or("")).or_default().push((id, w));
        } else if let [.., a, b] = segments(path)[..] {
            self.by_tail.entry((a, b)).or_default().push((id, path));
        }
    }

    /// Serve entries a call-side path reaches among those `ok` accepts, and whether a limit
    /// cut the list. A specific route wins over a catch-all, and the catch-all with the
    /// longest prefix over the others. In order:
    /// 1. the same path;
    /// 2. a path ending with the call's segments, leading placeholders dropped, two at
    ///    least (`${API}/smm/x`, or a client with a base URL);
    /// 3. a catch-all.
    pub fn find(&self, call: &str, ok: &dyn Fn(usize) -> bool) -> (Vec<(usize, Conf)>, bool) {
        let mut cut = false;
        let mut take = |hits: &mut Vec<(usize, Conf)>, ids: &mut dyn Iterator<Item = usize>, conf: Conf| {
            for (n, id) in ids.enumerate() {
                if n == MAX_SCAN || hits.len() == MAX_HITS {
                    cut = true;
                    break;
                }
                if ok(id) {
                    hits.push((id, conf));
                }
            }
        };
        let mut hits = Vec::new();
        take(&mut hits, &mut self.exact.get(call).into_iter().flatten().copied(), Conf::Exact);
        let segs = segments(call);
        let from = segs.iter().position(|s| *s != "{}").unwrap_or(segs.len());
        if hits.is_empty() {
            if let [.., a, b] = segs[from..] {
                let suffix = format!("/{}", segs[from..].join("/"));
                let ends = |e: &&(usize, &str)| e.1.ends_with(&suffix);
                let mut ids = self.by_tail.get(&(a, b)).into_iter().flatten().filter(ends).map(|e| e.0);
                take(&mut hits, &mut ids, Conf::Name);
            }
        }
        if !hits.is_empty() || self.wild.is_empty() {
            return (hits, cut);
        }
        let mut keys = segs.clone();
        keys.push("");
        keys.sort_unstable();
        keys.dedup();
        let mut found: Vec<(bool, Reverse<usize>, usize, Conf)> = Vec::new();
        for (n, (id, w)) in keys.iter().filter_map(|k| self.wild.get(k)).flatten().enumerate() {
            if n == MAX_SCAN {
                cut = true;
                break;
            }
            if let Some((conf, len)) = w.reaches(&segs).filter(|_| ok(*id)) {
                found.push((conf != Conf::Exact, Reverse(len), *id, conf));
            }
        }
        found.sort_unstable_by_key(|f| (f.0, f.1, f.2));
        let best = found.first().map(|f| (f.0, f.1));
        found.retain(|f| Some((f.0, f.1)) == best);
        cut |= found.len() > MAX_HITS;
        (found.into_iter().take(MAX_HITS).map(|f| (f.2, f.3)).collect(), cut)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalises_paths() {
        for (raw, want) in [
            ("/a/{id}/", "/a/{}"),
            ("/a/${id}?x=1", "/a/{}"),
            ("a/:id#top", "/a/{}"),
            ("https://h/a/x-${id}", "/a/x-{}"),
            ("/a/[id]", "/a/{}"),
            ("/a/{n:int}", "/a/{}"),
            ("", "/"),
            ("/a/{...path}", "/a/{...}"),
            ("/a/[...path]", "/a/{...}"),
            ("/a/{path:path}", "/a/{...}"),
            ("/a/{...path?}", "/a/{...?}"),
            ("/a/[[...path]]", "/a/{...?}"),
            ("/a/{...path?}?q=1", "/a/{...?}"),
        ] {
            assert_eq!(normalize_path(raw), want, "{raw}");
        }
    }

    /// Serve paths reached, with their confidence.
    fn reach(serves: &[&str], call: &str) -> Vec<String> {
        let mut ix = ServeIndex::default();
        serves.iter().enumerate().for_each(|(i, s)| ix.add(i, s));
        let (hits, cut) = ix.find(&normalize_path(call), &|_| true);
        assert!(!cut);
        hits.iter().map(|(i, c)| format!("{} {}", serves[*i], c.as_str())).collect()
    }

    #[test]
    fn catch_all_takes_zero_one_or_three_segments() {
        const NONE: [&str; 0] = [];
        let (many, any) = (["/docs/{...}"], ["/docs/{...?}"]);
        assert_eq!(reach(&many, "/docs"), NONE);
        assert_eq!(reach(&many, "/docs/a"), ["/docs/{...} exact"]);
        assert_eq!(reach(&many, "/docs/a/${b}/c"), ["/docs/{...} exact"]);
        assert_eq!(reach(&any, "/docs"), ["/docs/{...?} exact"]);
        assert_eq!(reach(&any, "/docs/a"), ["/docs/{...?} exact"]);
        assert_eq!(reach(&any, "/docs/a/b/c"), ["/docs/{...?} exact"]);
        // The prefix is matched by whole segments, and a single `{}` is still one segment.
        assert_eq!(reach(&any, "/docsy/a"), NONE);
        assert_eq!(reach(&["/docs/{}"], "/docs/${a}/b"), NONE);
    }

    #[test]
    fn the_specific_route_wins() {
        let all = ["/{...}", "/docs/{...}", "/docs/api/{...?}", "/docs/{}", "/docs/api/x"];
        assert_eq!(reach(&all, "/docs/api/x"), ["/docs/api/x exact"]);
        assert_eq!(reach(&all, "/docs/${id}"), ["/docs/{} exact"]);
        assert_eq!(reach(&all, "/docs/api"), ["/docs/api/{...?} exact"]);
        assert_eq!(reach(&all, "/docs/api/x/y"), ["/docs/api/{...?} exact"]);
        assert_eq!(reach(&all, "/docs/other/y"), ["/docs/{...} exact"]);
        assert_eq!(reach(&all, "/elsewhere/y"), ["/{...} name"]);
    }

    #[test]
    fn catch_all_behind_a_base_url_and_in_the_middle() {
        const NONE: [&str; 0] = [];
        assert_eq!(reach(&["/api/v1/files/{...}"], "${API}/v1/files/a/b"), ["/api/v1/files/{...} name"]);
        assert_eq!(reach(&["/api/v1/files/{...}"], "${API}/files/a/b"), NONE, "one segment is too little evidence");
        assert_eq!(reach(&["/api/v1/files/{...}"], "${API}/files/${path}"), ["/api/v1/files/{...} name"]);
        assert_eq!(reach(&["/api/v1/files/{...}"], "${API}/files"), NONE);
        assert_eq!(reach(&["/files/{...}/meta"], "/files/a/b/meta"), ["/files/{...}/meta exact"]);
        assert_eq!(reach(&["/files/{...}/meta"], "/files/meta"), NONE);
    }

    #[test]
    fn joins_are_capped_per_call_and_say_so() {
        let mut ix = ServeIndex::default();
        (0..MAX_HITS).for_each(|i| ix.add(i, "/x"));
        assert_eq!((ix.find("/x", &|_| true).0.len(), ix.find("/x", &|_| true).1), (MAX_HITS, false));
        ix.add(MAX_HITS, "/x");
        assert_eq!((ix.find("/x", &|_| true).0.len(), ix.find("/x", &|_| true).1), (MAX_HITS, true));
    }
}
