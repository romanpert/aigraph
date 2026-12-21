"""Walk real commits with `update`, and check the graph against a full index along the way.

    python scripts/replay.py <aigraph> <clone, it is checked out> <scratch dir> [--commits 24] [--every 6]

Prints one line per commit; exits 1 at the first difference. Use a clone: it moves HEAD.
"""
import argparse, collections, json, pathlib, sqlite3, subprocess, sys

QUERIES = {
    "edges": """SELECT e.src_id, e.dst_id, e.kind, e.line, e.confidence, f.path, e.ref_id IS NOT NULL
                FROM edges e LEFT JOIN files f ON f.id = e.file_id""",
    "imports": """SELECT f.path, i.line, i.local, i.module, i.imported, t.path, i.target_symbol_id, i.confidence
                  FROM imports i JOIN files f ON f.id = i.file_id LEFT JOIN files t ON t.id = i.target_file_id""",
    "symbols": "SELECT id, kind, qualname, start_line, end_line, parent_id, signature, doc, exported, bases FROM symbols",
    "routes": """SELECT f.path, r.line, r.side, r.method, r.path_raw, r.symbol_id, r.truncated, p.path_norm
                 FROM routes r JOIN files f ON f.id = r.file_id LEFT JOIN route_paths p ON p.route_id = r.id""",
    "refs": "SELECT f.path, r.line, r.kind, r.name, r.receiver, r.from_symbol_id FROM refs r JOIN files f ON f.id = r.file_id",
    "counts": "SELECT key, value FROM meta WHERE key LIKE 'count_%' OR key = 'dirty_fingerprint'",
}


def dump(db, sql):
    con = sqlite3.connect(f"file:{pathlib.Path(db).as_posix()}?mode=ro", uri=True)
    try:
        return collections.Counter(con.execute(sql))
    finally:
        con.close()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("aigraph"), ap.add_argument("repo"), ap.add_argument("scratch")
    ap.add_argument("--commits", type=int, default=24)
    ap.add_argument("--every", type=int, default=6)
    a = ap.parse_args()
    git = lambda *x: subprocess.run(["git", "-C", a.repo, *x], check=True, capture_output=True, text=True).stdout
    live, full = (str(pathlib.Path(a.scratch) / n) for n in ("replay-live.db", "replay-full.db"))

    def aig(db, *x):
        done = subprocess.run([a.aigraph, "-C", a.repo, "--db", db, *x], capture_output=True, text=True, encoding="utf-8")
        if done.returncode:
            sys.exit(f"aigraph {x} exited {done.returncode}: {done.stdout[:400]}{done.stderr[:400]}")
        return json.loads(done.stdout)

    commits = git("rev-list", "--first-parent", f"-n{a.commits + 1}", "HEAD").split()[::-1]
    git("checkout", "-q", "--detach", commits[0])
    aig(live, "index", "--full")
    checked = 0
    for n, sha in enumerate(commits[1:], 1):
        git("checkout", "-q", "--detach", sha)
        r = aig(live, "update")
        res = r["resolve"]
        how = f"in parts ({res['partial_files']} files)" if res["partial_files"] else f"whole: {res.get('whole_because')}" if res["imports_total"] else "nothing to resolve"
        print(f"{n:3} {sha[:9]} parsed {r['files_parsed']:4} removed {r['files_removed']:3} {r['ms']['total']:6} ms  {how}", flush=True)
        if n % a.every == 0 or n == len(commits) - 1:
            aig(full, "index", "--full")
            for name, sql in QUERIES.items():
                x, y = dump(live, sql), dump(full, sql)
                if x != y:
                    print(f"    DIFFERENT {name}: update only {list((x - y).items())[:4]}\n    full only {list((y - x).items())[:4]}")
                    sys.exit(1)
            checked += 1
            print(f"    same graph as a full index ({sum(dump(full, QUERIES['edges']).values())} edges)", flush=True)
    print(f"{len(commits) - 1} commits, {checked} full comparisons, no difference")


if __name__ == "__main__":
    main()
