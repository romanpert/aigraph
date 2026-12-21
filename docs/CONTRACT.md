# aigraph — contract (v0.2)

The single source of truth for every module and every consumer (an agent, an editor, a
script). Change it here first, then the code.

## Promise

1. **One index, one place, one stamp.** The index says which commit and which
   working-tree state it describes. A read never answers from a stale index.
2. **Honest results.** Not found is `not_found`, ambiguous is `ambiguous` with
   candidates, an unsupported file is listed as `unmapped` with its reason. There is
   no `UNKNOWN` risk and no empty result that means "I could not look".
3. **Fast.** Rust, tree-sitter, rayon, SQLite (WAL). Targets on a large monorepo
   (~13k files, ~6.5k of them indexed languages): full index < 30 s, one-file
   update < 1 s, query/context/impact < 150 ms warm.
4. **Never writes the repo's tracked files.** No CLAUDE.md/AGENTS.md rewriting, ever.

## Where the index lives

- Default: `<git-dir>/aigraph/index-<schema version>.db` (`git rev-parse --git-dir`): per worktree,
  outside the working tree, not tracked, not mirrored as source.
- An index of an older schema, at the default place, is removed after an index build or an
  update when it has had no write for 7 days and nobody has it open. Never one that is newer, a
  link, or named by `--db`. `status.old_indexes` lists those still there
  (`file`, `bytes`, `idle_days`); `AIGRAPH_TRACE=1` says why one was kept.
- `--db <path>` / `AIGRAPH_DB` overrides (for a host that keeps indexes elsewhere).
- `--org <id>`: stored in `meta.org_id` at creation; opening with a different
  `--org` is an error (`org_mismatch`). A host that serves several organisations must always pass it.

## Freshness (the stamp)

`meta` holds `head_commit`, `dirty_fingerprint` (sha1 over sorted
`path\0blob_sha\n` of tracked+untracked indexed-language files that differ from
HEAD), `indexed_at`, `tool_version`, `schema_version`.

The files that say what an import means (`tsconfig*.json`, `jsconfig*.json`, whatever they
extend by a relative path, `package.json`, `Cargo.toml`) are watched the same way: an edit to one
of them alone also makes the index stale. So does a change of what is listed: `.gitignore`,
`.git/info/exclude`, `git add -f`, `git rm --cached`. (The user's global excludes file is not
watched: `aigraph index` lists again.)

A build from nothing is one transaction. Other processes wait for it and use it; one that is
cut short leaves no index, and the next call builds it. A `--db` that names a database of
another program is refused (`usage`) and never written.

Every read command, and every MCP tool call, first computes HEAD and the dirty fingerprint:
- equal to the stamp → answer, with `"fresh": true` and the stamp in `index`.
- different → by default run the incremental update, then answer (still `fresh: true`).
- `--no-update` or a read-only DB → exit code **3** and
  `{"error":"stale","index":{...},"head":"...","behind":N,"fix":"aigraph update"}`.
- schema/tool version mismatch → exit 3, `"error":"rebuild_required"`, `fix: aigraph index --full`.

## Commands (JSON on stdout by default; `--format text` for humans)

All outputs carry `"index": {"commit","indexed_at","fresh","files","symbols","edges"}`.
Errors: `{"error": code, "message", ...}` with exit 2 (usage/not_found/ambiguous),
3 (stale/rebuild_required/org_mismatch), 1 (internal).

| Command | Output (besides `index`) |
|---|---|
| `aigraph index [--full]` | `{"files_parsed","files_skipped","unmapped":{"reason":count},"parse_errors":N,"extract_panics":N,"ms":{...}}` |
| `aigraph update` | same as index, only changed files |
| `aigraph status` | stamp, counts by lang/kind, staleness (measured, never updated), parse errors top-10, `extract_panics`, `unmapped` by reason, `routes_truncated`, `http_truncated`, `lookups_truncated`, `old_indexes` |
| `aigraph query "<text>" [--limit 20] [--kind K] [--path-prefix P]` | `{"results":[{symbol, "score"}]}` FTS5 BM25 over name tokens (snake/camel split), qualname, path, signature, doc |
| `aigraph context <name> [--file P] [--content]` | `{"symbol", "callers":[ref], "callees":[ref], "imports":[...], "imported_by":[file], "routes":[route], "tests":[symbol], "code"?}` |
| `aigraph impact <name> [--file P] [--direction upstream\|downstream] [--depth 3]` | `{"target", "risk":"LOW\|MEDIUM\|HIGH\|CRITICAL", "upstream_symbols":N, "test_files":N, "by_depth":[[ref]], "files":N, "tests":[symbol], "routes":[route], "truncated":bool}` |
| `aigraph detect-changes [--base REF] [--staged]` | `{"changed":[{symbol, "lines":[a,b], "impact":{risk, callers:N}}], "unmapped_files":[{"path","reason"}], "deleted_symbols":[...]}` |
| `aigraph routes [--path P] [--method M]` | `{"routes":[{"method","path","serve":[symbol],"call":[symbol],"truncated"?:true}]}` |
| `aigraph mcp` | stdio MCP server: tools `query`, `context`, `impact`, `detect_changes`, `routes`, `status` with the same JSON |

`symbol` = `{"id","kind","name","qualname","file","start_line","end_line","signature"}`.
`ref` = `{symbol, "line", "kind": "call|instantiate|render|reference|http|inherits|imports", "confidence":"exact|alias|import|name"}`.

A file is `unmapped` with a stable reason: `unsupported_extension`, `binary`, `generated`,
`minified`, `too_large`, `symlink`, `symlink_outside_repo`, `not_a_file`, `unreadable`,
`extractor_unavailable`; in `detect-changes` also `filtered`: git stores the file through a
filter, its stat is not the one git last saw clean, and only the filter could tell whether it
changed. (A Git LFS file is compared with its pointer, by size and sha256.) An indexed file is
listed there and mapped as well, which may list too much. With `"side":"base"`, the base is a
Git LFS pointer: symbols deleted since are not known. What a sparse checkout leaves out is not a
change. A file whose extractor panics stays in `files` with a fixed parse
error and no symbols of its own; `detect-changes` lists it as `extractor_panicked`.

Ambiguity: a bare name matching several symbols → exit 2 `ambiguous` with up to 20
candidates, unless `--file` (or `file:qualname`, e.g. `apps/core/src/x.py:Foo.bar`) picks one.

Risk: by callers within depth (LOW < 5, MEDIUM < 20, HIGH < 60, CRITICAL ≥ 60). A caller is a
distinct production symbol (`upstream_symbols`) or a whole test file (`test_files`): what
breaks together counts once, and one more test in a file does not raise the risk. Bumped one
level when a route or more than 10 files with production callers are reached.

## Schema (SQLite, owner: `store.rs`)

`meta(key PK, value)` (also `configs`, `ts_config`, `rust_tree`: what imports meant) · `files(id PK, path UNIQUE, lang, blob_sha, size, is_test, parse_errors, first_error, panicked, exports NULL, mtime_ns, git_sha, git_sha_lf, git_proven)`, where `git_sha_lf` is the id with CRLF folded to LF (text only) and `git_proven` the one git was found to store through a filter ·
`symbols(id PK, file_id, kind, name, qualname, start_line, end_line, parent_id, signature, doc, exported)` ·
`imports(file_id, local, module, imported, level, line, reexport, target_file_id NULL, target_symbol_id NULL, confidence NULL)` ·
`refs(id PK, file_id, from_symbol_id NULL, kind, name, receiver, line)` — raw, per file ·
`edges(src_id, dst_id, kind, line, confidence, file_id)` — resolved, rebuilt by `resolve` ·
`routes(id PK, file_id, side, method, path_raw, path_norm, symbol_id, line, router, prefix_hint, truncated)` ·
`route_paths(route_id, path_norm)` · `routers(file_id, router, included_into, prefix, line)` ·
`unmapped(path PK, reason, lang NULL, …)` · `dirs(path PK, mtime_ns)` ·
`symbols_fts` (FTS5, contentless over name tokens, qualname, path, signature, doc).

Extraction is incremental per file (by git blob sha). Resolution after an edit reads only
the files the edit can reach (`resolve/partial.rs`): the names whose meaning may have
changed, closed over imports and inheritance, and the refs that use them. When files are
added, removed or renamed, a tsconfig changes, a star import changes, or the edit reaches
too much, it resolves with the whole graph in memory. Both use the same rules, both write
only the rows that changed, and both must leave the graph a full index gives
(`tests/engine_differential.rs`, `scripts/replay.py`). `resolve.partial_files` in the
report says which ran: 0 = the whole graph, and then `resolve.whole_because` says why.

## Resolution rules (owner: `resolve.rs`)

1. Module map: Python dotted path ↔ file (`a/b/c.py` → `a.b.c`, `__init__.py` → package),
   with the source roots found automatically (dirs that hold top-level packages:
   `apps/core`, `apps/workers`, `packages`); TS: relative paths, `index.ts(x)`, and
   `tsconfig.json` `compilerOptions.paths`/`baseUrl` (e.g. `@/*` → `src/*`) per app.
2. A ref resolves through the file's imports first (alias-aware, re-exports followed up
   to 5 hops, each module once at its fewest hops) → `exact`/`alias`; a Python star import
   gives what `__all__` lists, or the names without a leading `_` when there is no list; then same-file definitions → `exact`; then `self.x`/`cls.x`
   to the enclosing class's methods and bases → `exact`; then a unique global name of the
   right kind → `name` (low confidence, flagged), unless the name is imported from outside
   the repo (`json.loads` is never a symbol here), or the file could not mean that symbol:
   another language, a test seen from production code, or a function inside a function (in
   TS/JS it still may be part of the object that function returns: `makeApi().save()`).
   Otherwise unresolved (kept in `refs`).
   The methods of an object literal are `api.save`, nested ones `api.admin.save`;
   `export default { … }` is `(default)`. They are found through their object, not by name
   alone. Reading `Color.RED` is a `reference` to `Color` when that is an enum (stored in
   `refs` with kind `member`).
3. HTTP: serve paths are joined with their router prefixes (`APIRouter(prefix)`,
   `include_router(prefix)`, transitively); both sides normalised (`{x}`, `${x}`, `:x`
   → `{}`; catch-alls `[...x]`, `{x:path}` → `{...}`, one segment or more; `[[...x]]` →
   `{...?}`, zero or more; trailing slash dropped; query string dropped); a call-side route links to every
   serve-side route with the same normalised path and a compatible method → edge `http`.
   A specific route wins over a catch-all. A mount path that is cyclic or over the limits
   (256 per router, 2048 bytes) is left out and its routes are marked `truncated`.
   A WebSocket is the method `WS`, on both sides. It links only to `WS`; `ANY` is every method
   but that one. A URL with another server's host is not a call to this repo. In Next.js,
   `app/api/**/route.ts` serves by the name of its exports and `pages/api/**` as `ANY`.
4. Tests: a test file's refs to a symbol make that symbol's `tests` list. In Rust, so do those
   inside a `mod tests` (or `test`) of any file.
5. Rust: the module tree comes from `mod` items and from each `Cargo.toml` (lib, bins, tests,
   examples, benches, workspace members), read as data: nothing is built or run. Paths follow
   `use`, globs and `pub use`. `Type::f()` and `self.f()` are `exact`; a method on a value of
   unknown type is a guess by unique name, as in rule 2. Methods are `Type.method`; those of a
   trait implementation also `Trait.method`. `macro_rules!` has the kind `macro`.
