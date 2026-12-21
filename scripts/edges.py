"""Compare the resolved graph of two index DBs of the SAME tree.

    python scripts/edges.py before.db after.db [--show 15]

Edges are compared as a multiset of (src, dst, kind, line, confidence) by path and
qualname, not by id; import targets and route paths too. Prints how many rows it looked at.
"""
import argparse, collections, sqlite3

SQL = {
    "edges": """select sf.path||':'||s.qualname, df.path||':'||d.qualname, e.kind, e.line, e.confidence
                from edges e join symbols s on s.id=e.src_id join files sf on sf.id=s.file_id
                join symbols d on d.id=e.dst_id join files df on df.id=d.file_id""",
    "imports": """select f.path, i.line, i.local, i.module, coalesce(i.imported,''), coalesce(t.path,''), coalesce(s.qualname,'')
                  from imports i join files f on f.id=i.file_id left join files t on t.id=i.target_file_id
                  left join symbols s on s.id=i.target_symbol_id""",
    "routes": """select f.path, r.line, r.side, r.method, r.path_raw, coalesce(p.path_norm,'(none)')
                 from routes r join files f on f.id=r.file_id left join route_paths p on p.route_id=r.id""",
    "files": "select path, blob_sha from files",
}

a = argparse.ArgumentParser()
a.add_argument("before"), a.add_argument("after"), a.add_argument("--show", type=int, default=15)
a = a.parse_args()
x, y = (sqlite3.connect(p) for p in (a.before, a.after))
for name, q in SQL.items():
    p, n = (collections.Counter(c.execute(q)) for c in (x, y))
    lost, new = p - n, n - p
    print(f"{name}: before {sum(p.values())}  after {sum(n.values())}  only before {sum(lost.values())}  only after {sum(new.values())}")
    for tag, c in (("-", lost), ("+", new)):
        for row in sorted(c)[: a.show]:
            print("  ", tag, *row)
