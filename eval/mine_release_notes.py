"""Mine (sentence, files) pairs from a git history whose commits carry a release-note trailer.

The query is the trailer, written for end users in plain language; the ground truth is the
non-test source the commit changed. Nobody picks cases by hand: eligibility is a fixed rule
and the sample is the lowest sha1(commit), so the set cannot be tuned to a winner.
usage: mine_release_notes.py REPO OUT [N]
"""
import hashlib, json, re, subprocess, sys

repo, out, n = sys.argv[1], sys.argv[2], int(sys.argv[3]) if len(sys.argv) > 3 else 120
git = lambda *a: subprocess.run(["git", "-C", repo, *a], capture_output=True, check=True).stdout.decode("utf-8", "replace")
SRC = re.compile(r"\.(py|ts|tsx|js|mjs)$")
TEST = re.compile(r"(^|/)(tests?|e2e|__tests__)/|(^|/)test_|[._](test|spec)\.")
head = git("rev-parse", "HEAD").strip()
tracked = set(git("ls-tree", "-r", "--name-only", "-z", head).split("\0"))
log = git("log", "--no-merges", "-n", "6000", "--name-only", "--format=%x1e%H%x1f%cs%x1f%(trailers:key=Novedad,valueonly,unfold)%x1f", head)
seen, pool, stats = set(), [], {"commits": 0, "no_note": 0, "note_no": 0, "short": 0, "files": 0, "dup": 0}
for rec in log.split("\x1e")[1:]:
    sha, day, note, files = rec.split("\x1f", 3)
    stats["commits"] += 1
    note = " ".join(note.split())
    if not note: stats["no_note"] += 1; continue
    if re.match(r"no\b[\s.:;,(—-]*", note, re.I) and len(note) < 40 or note.lower() == "no": stats["note_no"] += 1; continue
    if len(note) < 40: stats["short"] += 1; continue
    src = [f for f in files.strip().splitlines() if SRC.search(f) and not TEST.search(f)]
    if not 1 <= len(src) <= 3 or any(f not in tracked for f in src): stats["files"] += 1; continue
    if note.lower() in seen: stats["dup"] += 1; continue
    seen.add(note.lower())
    pool.append((hashlib.sha1(sha.encode()).hexdigest(), sha, day, note, src))
pool.sort()
qs = [{"id": f"rn-{i+1:03}", "set": "release_note", "query": q, "lang": "es", "source": f"{s[:9]} {d}",
       "relevant": [{"path": p, "symbol": None, "lines": None} for p in f]} for i, (_, s, d, q, f) in enumerate(pool[:n])]
json.dump({"_about": __doc__, "repo_commit": head, "stats": {**stats, "eligible": len(pool), "sampled": len(qs)}, "queries": qs},
          open(out, "w", encoding="utf-8"), ensure_ascii=False, indent=1)
print(json.dumps({**stats, "eligible": len(pool), "sampled": len(qs)}))
