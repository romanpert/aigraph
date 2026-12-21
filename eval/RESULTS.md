# Results, phase 1 (2026-12-21)

Repo measured: a private monorepo (Python + TypeScript), 11,285 code files, 239,495 symbols,
673,875 edges. The 20 symbols were fixed before any result existed; the file that names them
is not in this repo.

## Accuracy: 20 symbols, checked one by one

Same commit for the three columns. "Files" = files with at least one link to the symbol.
Truth = every whole-word mention in the code, read by hand and discarded only when it is a
comment, a string, or another symbol with the same name. For the largest case (639 files),
truth = the files whose `import` statement brings it from its module.

| | aigraph | code-review-graph |
|---|---|---|
| Symbols with every file found | 20 of 20 | 5 of 20 (all with 0, 1 or 2 files) |
| Symbols with a wrong file | 0 | 2 |

- Not found by aigraph, on purpose documented: two names written as strings in tests
  (`monkeypatch.setattr(mod, "name", …)` and a table of names). No tool links them.
- GitNexus gave no answer for any of the 20: its index was damaged that day
  (`FTS_READER_UNREPAIRABLE`), so it is **not compared**, neither for nor against.
- The unit is the file, not each call site. Twenty symbols do not measure recall in general:
  known losses are in the README.
- The comparison found two real bugs in aigraph, fixed with tests: importers of a module
  brought through its package (`from pkg import mod`) were missing from `context`, and every
  HTTP and inheritance edge had line 0.

## Speed

| | Linux VM, 6 of 12 cores, load 4, index in RAM | Windows PC, CPU at 95–100 % from other work | Target |
|---|---|---|---|
| Full index | 8.2–8.7 s (n=3) | 26.6 s median (n=3) | < 30 s |
| One-file update | 589 ms median, 729 max (n=9) | 1.8–2.9 s | < 1 s |
| Update, nothing changed | 82 ms | 630 ms | – |
| `query` | 23–37 ms | 98 ms | < 150 ms |
| `context`, hub symbol | 32 ms | 208 ms | < 150 ms |
| `impact`, hub symbol | 112 ms | 236 ms | < 150 ms |
| `detect-changes` | 45 ms (tiny diff) | 2.5 s | – |

Not measured: an idle Windows PC, and the VM with the index on its disk.

### 0.1.1: updates in parts (2026-12-21)

An update now reads only the files an edit can reach. Same repo (11,341 files, 677,665
edges), same Windows PC, CPU at 100 % from other work:

| | 0.1.0 | 0.1.1 |
|---|---|---|
| Resolving a one-file edit | 1,000–1,156 ms | 44–49 ms (n=3) |
| Edit a file, then `query` (whole process, median) | 1,591 ms (n=7) | 477 ms (n=7) |
| `query`, nothing changed (whole process, median) | 539 ms (n=5) | 245 ms (n=5) |

90 real commits replayed one by one with `scripts/replay.py` (0.1.1 only): 1–3 files, 242 ms
median, 947 max (n=27); 4–10 files, 687 ms, 1,200 max (n=23); 11 or more, 1.6 s, 4.5 s max
(n=22, one of them with the whole graph). The CPU was shared, so the maxima are noisy.

Correct as well as fast: the graph was equal, row by row, to a full index at each of the
3 points compared in those 90 commits, and after every edit of 150 random stories of 12
edits (1,392 updates in parts, 185 of them with files that came or went). Of 18 faults
planted in the new code 16 were caught; the other 2 change nothing (what they remove is
also done elsewhere).

0.1.0 had two bugs that this comparison found: after an update (not after a full index) a
call kept its old target when a base class two files away changed its own base, and when the
changed name was in the middle of a receiver (`c.X.foo()`).

## Security

The hostile-repo suite passes on Windows and on Linux (real symlinks). The Linux
binary was also run against a hostile repo from inside an agent platform that uses it, with the
positive controls firing: nothing in the repo was executed.

### 0.2.0: Rust, WebSocket and object methods, tests in the risk (2026-12-21)

Same repo (11,481 files, 683,546 edges), same Windows PC, other work running. Commands
alternated with 0.1.1 one by one, 9 runs each; paired median difference:

| | 0.1.1 | 0.2.0 |
|---|---|---|
| `impact`, hub symbol | 185 ms | 111 ms |
| `detect-changes --staged` | 212 ms | 146 ms |
| `detect-changes` | 304 ms | 266 ms |
| `detect-changes --base HEAD~5` | 499 ms | 442 ms |
| `query`, `context`, `routes` | 56–68 ms | same (±2 ms, minimum equal) |
| One-file update (n=8) | 140 ms | 138 ms |
| Full index (n=3) | 21.6–25.8 s | 21.7–23.3 s |

What changed in the graph of that repo: 7,763 fewer `name` edges (guesses by a unique name
that the file could not mean, such as a library call linked to a function nested in another
file), none of the exact ones; 618 reads of enum members linked; 392 methods of object
literals; 5 WebSocket routes. aigraph's own repo, now in Rust: 91 files instead of 14.

Equal to a full index, row by row: 60 real commits (4 comparisons) and 16 of aigraph's own,
in Rust (6); random stories with every update compared, 150 + 150 with new seeds for each
language family. A cold review by two agents that had not written the code found 19 faults,
all reproduced and fixed with a test that failed first, and planted faults caught: in Rust
26 of 26 (5 after adding tests), elsewhere 19 of 20 (2 after adding tests; the other one
changes no answer). Rust
exact and alias edges read one by one in three crates: 59 of 60 right, and the wrong one fixed.

How the risk counts tests was measured on 73,791 symbols before it was chosen: 16 % change
level (11,002 up, 774 down).
