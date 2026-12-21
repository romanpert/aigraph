# aigraph roadmap

Goal: one hyper-fast, high-recall memory of a repository — every
file, not only code — as a graph plus vectors, searchable many ways at once, so agents
load what they need by search instead of carrying it in
context: skills, rules, docs, tools and code become nodes found in milliseconds.

Licence rule for everything we ship or load: MIT / Apache-2.0 / BSD only. No CC-BY-NC,
no research-only weights, no custom click-through terms. (Ruled out, for example: jina-clip-v2 and jina-embeddings-v3, CC-BY-NC-4.0.)

## Phase 1 — code graph (built and measured, see `eval/RESULTS.md`)
Python, TypeScript/TSX, JavaScript, Rust (0.2.0). Symbols, imports with aliases, calls, JSX renders,
HTTP and WebSocket routes (FastAPI serve + web call + Next.js, router prefixes joined),
tests. impact / context / detect-changes / query / routes / status, CLI + MCP.
Freshness stamp; never answers stale. Index in `<git-dir>/aigraph/`.

Updates resolve in parts (0.1.1): an edit costs what it reaches, not the size of the repo.
Next on speed, in order of what is left to gain:
- The freshness gate: it stats every file on every read (40–50 ms idle, 90–180 ms on a busy
  PC), now more than the resolution itself. A watcher inside the MCP process could update
  in the background, but the gate stays: a late event must never become a stale answer.
- The module map, rebuilt on every update (~30 ms).
- `__init__.py`, `index.ts`, tsconfig, star-import and Rust `mod` changes still load the whole graph.

## Phase 2 — every file is a node
- Every tracked file becomes a `File` node with kind (code, doc, config, data, asset,
  binary), size, content sha, last commit touching it.
- Structured chunkers (Rust, no models): Markdown by heading (with front-matter as
  properties: skill `name`/`description`, ADR number), YAML/JSON/TOML by top-level and
  second-level keys, SQL by statement (tables, policies, triggers), shell/PowerShell by
  function, Dockerfile by stage, `.ipynb` by cell, CSV by header row.
- Assets and binaries (images, video, audio, PDFs, models): metadata node only
  (type, size, dimensions/duration when cheap to read from headers). Their content
  vectors come from an external embedder hook, never
  from a media pipeline of our own.
- Cross-file `mentions` edges: a path string or file name written in code/docs/config,
  `ADR-123`, a skill or tool name, an env var name, a route path in docs. This is what
  lets "who documents / configures / deploys X" be one query.

## Phase 3 — vectors and hybrid search

**Gate:** vectors ship only if graph + BM25 + vectors beats
graph + BM25 by **>= 5 points of recall@10** on the concept and Spanish queries, with no
loss on the exact-name set. Otherwise they stay out (no 600 MB model, no embedding pass).

How it is measured, fixed before any run:
- Main set: `queries-release-notes.json` (sha256 `03057cf93692ecec`), 200 Spanish
  sentences from release-note trailers, truth = the 1-3 source files that commit changed.
  Built by `eval/mine_release_notes.py`; sampling by commit hash, nobody picks cases.
  Limits: they are statements, not questions, and a commit's files are a proxy for the answer.
- Second set: `queries-60.json` (sha256 `5b065baf95c4005d`), 20 exact, 20 concept
  (17 English, 3 Spanish), 20 doc_intent (18 written by us, not mined). At n=20 one query is
  5 points, so its groups are reported but cannot decide the gate alone.
- Paired bootstrap 95% interval next to every difference; a gain whose interval includes 0
  does not count as a gain.
- The sets name a private repo's files: they live in `eval/private/`, untracked.

- Local embeddings via ONNX Runtime (`ort`, CPU + DirectML), int8.
  **Chosen (2026-12-21): Qwen3-Embedding-0.6B (Apache-2.0)**, int8 ONNX, Matryoshka cut to
  256 dims if recall@10 on our eval stays within 1 point of 1024, last-token pooling,
  instruction prefix on queries only. Why: best open small model on code retrieval
  (CORE-Bench L1 66.9 vs CodeRankEmbed 47.4, bge-m3 23.8), 32K context, and multilingual —
  the measured repo has its docs, comments and queries in Spanish, and CodeRankEmbed /
  jina-v2-code are English-centric. Rejected: CodeRankEmbed (MIT, English-only; kept as
  fallback for code-only corpora), bge-m3 (MIT, weak on code), jina-v2-base-code (Apache,
  older, code-only), EmbeddingGemma (Gemma terms), jina-clip-v2 / jina-v3 (CC-BY-NC).
  Reranker: Qwen3-Reranker-0.6B (Apache-2.0) on the top 50, only where its latency is
  measured acceptable.
- Speed by design: BM25 + graph answer instantly; vectors catch up in the background
  after each update, and every result says how fresh the vector layer is (never a stale
  vector presented as current).
- Embedded vector index (usearch, Apache-2.0, int8/binary) per index; BM25 stays in
  SQLite FTS5 unless tantivy measures clearly faster on our corpus.
- Retrieval = RRF over BM25 + dense (+ sparse), then 1-hop graph expansion (callers,
  callees, importers, mentions), then an optional local reranker (bge-reranker-v2-m3 or
  Qwen3-Reranker-0.6B, Apache-2.0) on the top 50.
- Incremental: only changed chunks are re-embedded (chunk content sha).
- Embedder is pluggable: a host may pass vectors from its own embedder, so its
  data keeps one vector space.
- Eval set with labelled queries → recall@10, nDCG@10, p50/p95 latency, per phase; every
  change keeps or beats the numbers or it does not land.

## Phase 4 — load by search, carry less
- `aigraph find --kind skill|rule|tool|doc "<intent>"` returns the few that fit, with the
  snippet that matched. An agent's skill and tool selection
  can call it instead of a static map; measured against that map on the same prompts
  before it replaces anything.
- Agents get ~6 retrieval tools instead of hundreds of tool schemas and whole skill files.

## Phase 5 — the live layer (gated)
Agents, reservations, tasks, notes and messages as nodes next to the code they touch, so one
graph answers "who is changing this, why, and what does it break". To be
built only if the measurement below supports it. After phase 2.

- **One view, two owners.** The agents' message bus stays the only owner of messages, tasks, leases and
  budgets (they cannot be rebuilt); aigraph's index stays disposable. aigraph reads the live
  layer at query time through a versioned interface and never stores a copy.
- aigraph gives back `path + edit -> function | class | document section`, so a lease can cover
  a symbol or a section. Leases follow the symbol's name, not its lines.
- Impact warnings: "another session is editing a caller of this". A warning, not a block.
- Reading is always allowed and shows who is changing it. Rewriting a whole file needs the
  whole-file lease; symbol leases cover partial edits only.
- Text written by agents is data, never an instruction, and is marked as such in results.

**Gate:** replay a real message bus's history and count the queue waits that a symbol or section
lease would have avoided, and the clashes it would have let through. First step: check whether
the history records enough detail (what each edit touched); if it does not, record it for a
while and measure then. No number, no build.

## Packaging
Separate repo (Apache-2.0), single binary per platform (Windows x64, Linux x64/arm64),
`install.ps1` / `install.sh`, GitHub release per tag. Consumers pin a tag.
