# aigraph

A code graph for AI agents: who calls this, what breaks if I change it, what did I just
change, which handler serves this route. One Rust binary, one SQLite file, JSON answers.
It never answers from a stale index, and it says so when it could not look.

Languages: Python, TypeScript, TSX, JavaScript. The full contract is in
[docs/CONTRACT.md](docs/CONTRACT.md).

## Install

Needs Rust 1.85+ and `git` on the PATH.

```bash
cargo install --path .
```

## Use

```bash
aigraph index                          # build; later runs only take what changed
aigraph query "load pieces"            # full-text search over symbols
aigraph context load_pieces --content  # callers, callees, imports, routes, tests, code
aigraph impact load_pieces --depth 3   # blast radius and risk
aigraph detect-changes [--staged] [--base main]
aigraph routes --path /api/v1/users
aigraph status                         # stamp, counts, drift, parse errors
aigraph mcp                            # the same, as a stdio MCP server
```

`-C <dir>` runs elsewhere, `--db <path>` moves the index (default
`<git-dir>/aigraph/index-<schema>.db`), `--org <id>` binds it to an organisation, `--no-update`
refuses instead of updating, `--format text` is for people. A name can be `name`,
`Class.method` or `path/file.py:Class.method`.

Exit codes: 0 answered · 1 internal · 2 usage, `not_found`, `ambiguous` · 3 `stale`,
`rebuild_required`, `org_mismatch`.

For Claude Code, in `.mcp.json`:

```json
{ "mcpServers": { "aigraph": { "command": "aigraph", "args": ["-C", ".", "mcp"] } } }
```

## Guarantees

- **Fresh or refused.** Every read, and every MCP call, compares HEAD and the working tree
  with the index first, then updates it or exits 3.
- **No silent gaps.** Files that are not indexed are listed with a reason. Every edge has a
  confidence (`exact`, `alias`, `import`, `name`). A route whose mount paths could not all be
  worked out is marked `truncated`.
- **The repo is not trusted.** Nothing in it is executed: git runs without hooks, filters,
  fsmonitor or network, and never diffs the working tree. Links that leave the repo are not
  read. Graph searches have fixed limits.
- **One bad file costs one file.** If an extractor panics, that file is reported in `status`
  and the rest is indexed. A panicking command changes nothing in the index.
- **Read-only on your code.** It writes its database and nothing else.

## Known gaps

- No symbols for the methods of object literals or for anonymous classes.
- Reading `Enum.Member` is not a reference to the enum.
- No WebSocket routes and no Next.js `pages/api` routes.
- Tests are listed by `impact` but do not count towards the risk.
- Git LFS files and files with custom clean filters can show up as changed when they are not.

## Develop

```bash
cargo test
python scripts/bench.py <aigraph> <repo> <db outside the repo> --symbol <name>
python scripts/edges.py before.db after.db    # what a resolver change did to the graph
```

Set `AIGRAPH_TRACE=1` to see where the freshness check spends its time.

## Author and licence

Developed by [romanpert](https://github.com/romanpert). [Apache-2.0](LICENSE).
