# Choosing the tech stack

Status: **proposal**, 2026-12-13. Nothing here is decided yet. Once a choice is accepted,
record it in the decision log (`BLUEPRINT_REQUIREMENTS.md` §6).

This document lists what VaultDB will need from its dependencies, according to
`BLUEPRINT.md`. It then compares how Rust, Python and Node.js/TypeScript can meet
those needs, and proposes a stack. It also lists the risks that early experiments
(blueprint §33) should settle before we commit.

> Library facts reflect the state of each ecosystem as known when this was written.
> Points marked **(verify)** should be confirmed in a spike before relying on them.

---

## 1. What kind of software VaultDB is

These traits of the blueprint shape the choice of language:

- **A long-running local service (daemon)**, one instance per vault (§28). It may
  run as several instances side by side. Memory use, stability and startup time matter.
- **Infrastructure, not an application.** Other programs (Wherzdat, AI agents,
  scripts) depend on it. The guarantees that matter most are correctness and
  never reporting a failed write as successful (C12, C14, C16).
- **Heavy filesystem work.** It scans, hashes, watches, locks, writes files
  atomically and keeps a journal. It must behave correctly on Linux, macOS and
  Windows, whose behaviour differs here (§19, §33.5).
- **Parsing-heavy.** It reads YAML and Markdown for every document, and rereads
  them whenever files change.
- **Lossless editing.** It changes files written by people, so it must edit text
  surgically and leave everything else untouched (§17).
- **An embedded query engine and full-text search**, built from existing engines
  rather than written from scratch (§16, §32).
- **Extensible by scripts kept in the vault** (§24), which run only when trusted.
- **Exposed over MCP, plus a programmatic API** (§25, §34).
- **Easy to install.** It should be simple to run next to Obsidian on a personal
  machine or a small server (§28, §36.3).

---

## 2. Requirements and dependency areas

Each row is something VaultDB has to do and will most likely rely on a library
for. Rows are ordered roughly by how much they affect the choice of stack.

| ID | Need | Blueprint | Why it is hard / what matters |
|---|---|---|---|
| R1 | **Lossless YAML frontmatter editing** | §17, §33.3, C9 | Must keep comments, key order, quoting style and formatting. Change one value without rewriting the rest. |
| R2 | **YAML reading with original scalar text** | §9.1, §9.2 | Late typing needs the *raw* scalar (`"1k"`, `yes`, `007`, `2024-01-01`) and its style (quoted or plain). Typed deserializers throw this away. Must tell apart a missing key, an empty value, null, and a value that failed to convert. |
| R3 | **Markdown parsing with source positions** | §10, §33.4 | Headings, sections, tasks, tables, code, links and embeds, each with byte or line ranges, so callers can fetch and edit parts of a document. |
| R4 | **Obsidian syntax** | §8.2, §14 | `[[wikilinks]]`, aliases `[[a\|b]]`, `[[a#heading]]`, `[[a#^block]]`, embeds `![[…]]`, nested `#tags/x`, block IDs `^id`, `%%comments%%`, callouts. Every stack will need some custom parsing here. |
| R5 | **Embedded SQL engine over varied properties** | §15, §16, §33.1 | Any document can have any properties. Needs JSON-like values, custom functions (`AS_RESISTANCE`), cheap small updates as files change, and filtering, grouping and aggregation. |
| R6 | **SQL parsing and rewriting** | §15 | To make `WHERE category = 'adapters'` work for a property that isn't a real column, user SQL must be parsed and rewritten. The same step allows blocking unsafe statements (§27). |
| R7 | **Full-text search** | §11, §33.8 | Ranking, phrases, Boolean queries, stemming in more than one language, fuzzy matching, excerpts. Updated incrementally. |
| R8 | **Coherent index generations** | §23 | The structured index and the text index must stay in step, so that one generation number describes a single consistent state. Read-your-writes for VaultDB's own changes. |
| R9 | **File watching and reconciliation** | §22, §33.7 | Change notifications on all three operating systems, with debouncing and detection of renames, plus a fast parallel scan that respects exclusion rules. |
| R10 | **Content hashing** | §7, §18.1 | Fast, stable hashes of file contents. |
| R11 | **OS file locking** | §19, §21, §33.5 | Advisory locks (`flock`/`fcntl`) on Unix, `LockFileEx` on Windows, and a vault-wide lock-file protocol. |
| R12 | **Atomic writes, durable journal, recovery** | §20, §33.6 | Temp file, `fsync`, rename, directory `fsync`, then replaying the journal after a crash. Needs exact control over system calls. |
| R13 | **Late typing and unit conversion** | §9.2, §24 | Deterministic parsing of numbers, dates, durations and physical quantities (`4k7`, `100 nF`, `1 kΩ`). |
| R14 | **Extension scripts with explicit trust** | §24, §27, C18 | Run user scripts such as `resistance.py` as SQL functions, called many times during a query. Needs isolation and a trust or allowlist mechanism. |
| R15 | **MCP server** | §25, C19 | Over stdio and HTTP, sharing one engine with the API. |
| R16 | **HTTP/JSON API** | §27, §34 | Bound to localhost by default. |
| R17 | **File metadata extraction** | §12 | Image size and EXIF, PDF page count and properties, audio and video duration and resolution. |
| R18 | **Semantic search** (later) | §11, §16 | Embedding model plus vector index, both derived from the vault. |
| R19 | **Git integration** (later) | §30 | Reading history, grouping commits. Running the `git` command is acceptable. |
| R20 | **Distribution** | §28, §36.3 | Ideally one binary per platform with no runtime to install. |
| R21 | **Client SDKs** | §31, §32 | Wherzdat's language isn't fixed yet. Python and TypeScript clients are likely. |
| R22 | **Robustness and performance** | §20, §36 | Indexing tens of thousands of documents and many attachments. Concurrency without data races. Predictable memory use. |

---

## 3. How each ecosystem meets the requirements

Ratings: **●●●** strong / mature · **●●○** workable, some gaps · **●○○** weak, needs significant custom work.

| ID | Need | Rust | Python | Node.js / TS |
|---|---|---|---|---|
| R1 | Lossless YAML editing | **●○○** No widely used comment-preserving editor. `serde_yaml` is archived. Needs a custom span-based editor (see §4.1). `yaml-edit` (lossless CST) exists but is young **(verify)**. | **●●●** `ruamel.yaml` round-trip mode is the reference implementation. | **●●●** `yaml` (eemeli) Document/CST API keeps comments and formatting. |
| R2 | Raw YAML scalars | **●●○** `saphyr-parser` emits events with scalar style and source positions. Fine for building our own model. | **●●●** `ruamel.yaml`, or PyYAML `BaseLoader` (everything as strings). | **●●●** `yaml` CST. |
| R3 | Markdown + positions | **●●●** `pulldown-cmark` (fast, byte offsets, GFM, YAML metadata blocks, wikilinks in recent versions **(verify)**). `comrak` (AST with source positions, wikilink extension). `markdown-rs` (mdast with positions). | **●●○** `markdown-it-py` (token line maps, plugins). Pure Python, so slower on large vaults. | **●●●** unified / remark / micromark: the richest Markdown AST ecosystem, with positions. `remark-gfm`, `remark-frontmatter` and wikilink plugins. |
| R4 | Obsidian syntax | **●●○** Custom inline pass over the parser's text events. | **●●○** Custom plugins. | **●●●** Most community parsers for Obsidian syntax are JS. Some custom work remains. |
| R5 | Embedded SQL engine | **●●●** `rusqlite` (bundled SQLite: JSON1/JSONB, FTS5, easy scalar functions). `duckdb` crate (bundled, slow C++ build; UDF support less mature **(verify)**). `DataFusion` (pure Rust, custom table providers and functions; storage is up to us). | **●●●** stdlib `sqlite3`, `duckdb` (excellent Python functions and Arrow support). | **●●○** `better-sqlite3`, `@duckdb/node-api`. Native addons complicate packaging. |
| R6 | SQL parse/rewrite | **●●●** `sqlparser-rs` (the parser DataFusion uses; SQLite, DuckDB and generic dialects). | **●●●** `sqlglot` (excellent parser, rewriter and transpiler). | **●●○** `node-sql-parser`. |
| R7 | Full-text search | **●●●** `tantivy` (Lucene-class: BM25, phrases, fuzzy matching, stemmers for many languages, snippets, incremental commits). Also SQLite FTS5. | **●●○** `tantivy-py` bindings, SQLite FTS5. Whoosh is unmaintained. | **●○○** In-memory libraries (`minisearch`, `flexsearch`, `lunr`), or FTS5 through `better-sqlite3`. |
| R8 | Index generations | **●●●** Full control. A Tantivy commit can carry a generation number. FTS5 shares SQLite transactions. | **●●○** Same building blocks through bindings. | **●●○** Same, through FTS5. |
| R9 | Watching + scanning | **●●●** `notify` + `notify-debouncer-full`. `ignore` (ripgrep's parallel walker with gitignore-style rules). | **●●○** `watchfiles` (built on Rust `notify`), `watchdog`. Scanning is slower. | **●●○** `@parcel/watcher`, `chokidar`. |
| R10 | Hashing | **●●●** `blake3`, `xxhash-rust`, SHA-256. | **●●●** `hashlib`, `blake3`. | **●●○** `crypto` (no BLAKE3 in core). |
| R11 | File locking | **●●●** `std::fs::File::lock/try_lock` (stable since Rust 1.89; flock on Unix, LockFileEx on Windows). `fs4` for older toolchains. | **●●○** `fcntl`/`msvcrt`, `portalocker`, `filelock`. | **●○○** No native locking in core. Lock-file libraries (`proper-lockfile`) or native addons. |
| R12 | Atomic writes, journal | **●●●** `tempfile` (persist = atomic rename), explicit `fsync`, platform-specific code where needed. | **●●○** `os.replace`, `os.fsync`. Workable. | **●●○** `fs.rename`, `fsync`. Workable. |
| R13 | Late typing / units | **●○○** No equivalent of `pint`. `jiff`/`chrono` cover dates. Quantity grammar written by us (it's domain code anyway). | **●●●** `pint`, `dateutil`, `dateparser`. | **●●○** `mathjs` units, `date-fns`. |
| R14 | Trusted extensions | **●●●** Several options: subprocess protocol (any language), `wasmtime` (real sandbox), embedded `mlua`/`rhai`, optional embedded Python through `pyo3`. | **●●○** Python scripts run natively, but **can't be sandboxed** in-process. Subprocess for isolation. | **●○○** `vm` isn't a security boundary. `isolated-vm` is a native addon. |
| R15 | MCP server | **●●○** `rmcp`, the official Rust SDK (stdio and streamable HTTP). Younger than the TS and Python SDKs **(verify)**. | **●●●** Official `mcp` SDK / FastMCP. | **●●●** Official TypeScript SDK (the reference implementation). |
| R16 | HTTP API | **●●●** `axum` + `tokio`. | **●●●** FastAPI / Starlette. | **●●●** Fastify, Hono. |
| R17 | File metadata | **●●○** `imagesize`/`image`, `kamadak-exif`/`nom-exif`, `lofty` (audio tags), `symphonia`, `lopdf`. Video through `ffprobe`. | **●●●** `Pillow`, `exifread`, `mutagen`, `pypdf`, `pymediainfo`. | **●●○** `exifr`, `sharp`, `music-metadata`, `pdf-lib`. |
| R18 | Semantic search | **●●○** `fastembed-rs` (ONNX), `candle`, `lancedb`, `usearch`, or `sqlite-vec`. | **●●●** The richest ecosystem: `sentence-transformers`, `lancedb`, `faiss`. | **●●○** `transformers.js`, `lancedb`. |
| R19 | Git | **●●●** `gix` (gitoxide), `git2`, or the `git` command. | **●●●** `pygit2`, `dulwich`, or the `git` command. | **●●○** `isomorphic-git`, or the `git` command. |
| R20 | Distribution | **●●●** One static binary per target. Easy cross-compilation for most crates. | **●○○** `uv tool`/`pipx` need a Python install. PyInstaller and Nuitka bundles are large and fragile. | **●●○** npm needs a Node install. Node SEA or `bun build --compile` produce single binaries, but native addons make them harder. |
| R21 | Client SDKs | **●●●** Core can be exposed to Python with **PyO3 + maturin** (as polars and pydantic-core do) and to Node with **napi-rs**. | **●●○** Python only, natively. | **●●○** JS only, natively. |
| R22 | Robustness, performance | **●●●** No GC pauses, real parallelism, data-race freedom, strong typing of states (e.g. a transaction that is prepared but not yet committed). | **●●○** Fast enough when the heavy lifting is in native libraries. Pure-Python parsing is typically an order of magnitude slower. Free-threaded Python is still maturing. | **●●○** Good I/O throughput. Single-threaded CPU work needs worker threads. |

### Summary per stack

**Rust: best fit for the core, with two clear gaps.**
Rust is strongest where VaultDB is *infrastructure*: filesystem work, locking,
journals, watching, hashing, full-text search, performance, single-binary
distribution, sandboxed extensions and bindings for other languages. Its weak
points are **lossless YAML editing (R1)** and **unit parsing (R13)**. Both are
small and well defined, and §4 proposes how to close them. Its secondary costs
are slower experimentation and longer compile times, particularly if DuckDB is
bundled.

**Python: best for prototyping and extensions, weaker as the shipped service.**
Python has the best libraries for the two Rust gaps (`ruamel.yaml`, `pint`) and
for metadata extraction and semantic search. Experimenting is quickest in Python.
The drawbacks: distribution (R20), parsing speed on large vaults, and no
in-process sandbox for extensions. Those are drawbacks for a long-running
infrastructure daemon, not for experiments, test harnesses or user scripts.

**Node.js/TypeScript: strongest Markdown and YAML tooling, weakest system layer.**
unified/remark and `yaml` are excellent, and the MCP reference SDK is in TS.
But Node has no native file locking (R11) and no server-grade full-text search
(R7), and it can't safely isolate extensions (R14). Those are core blueprint
requirements. TypeScript will still show up in the project: **an Obsidian
plugin must be written in TS**, for example one that joins the cooperative
locking protocol (§21) or shows conflicts. A TS client SDK is also likely.

---

## 4. Closing the Rust gaps

### 4.1 Lossless frontmatter editing (R1/R2): the biggest risk

Proposal: a small purpose-built **frontmatter editor**, not a general YAML round-tripper.

1. Parse with an event parser that records positions (`saphyr-parser`). Build our
   own read model: each key with its value, the raw scalar text, the scalar
   style, and byte ranges for both key and value.
2. Apply structural edits as **text splices** at those byte ranges: replace a
   scalar, append or remove a list item, add a key at the end of the mapping,
   delete a key's lines. Everything outside the edited ranges is copied byte for
   byte, so comments, ordering, line endings and encoding survive.
3. Re-parse the result and check that it matches the intended change, and that
   nothing else changed.
4. If an edit touches something the editor doesn't support (anchors and aliases,
   complex flow collections, multi-line block scalars being reshaped), **refuse
   with an explicit error**. Never fall back to rewriting the whole frontmatter.
   This follows from C12/C14: failing loudly is better than changing a
   human-authored file in a lossy way.

Obsidian's Properties editor writes simple block-style YAML, so the supported
subset covers the common case. Also evaluate `yaml-edit`. Python's `ruamel.yaml`
can serve as a **test oracle** while developing: run the same edits through
both and compare the results on a set of example files.

### 4.2 Late typing and units (R13)

- Built into the core: deterministic parsers for numbers (including locale
  pitfalls such as `1.000` and `1,5`), ISO dates and times (`jiff`), durations,
  and a compact grammar for SI quantities (number + SI prefix + unit, plus
  electronics notation `4k7`, `4R7`).
- Domain-specific conversions such as historical dates or odd units come from
  extensions (R14). Those can be written in Python and use `pint` freely.
- Because conversions are deterministic, their results can be **cached in the
  derived index**, keyed by function, function version or hash, and input. That
  keeps the cost of calling an out-of-process extension out of most queries.

### 4.3 Extensions (R14)

Proposed order:

1. **Subprocess workers speaking JSON-RPC over stdio**, the same pattern as LSP
   and MCP. Workers can be written in any language, with Python supported
   properly from the start (`Scripts_VaultDB/resistance.py`). Calls are
   **batched**: a query sends all distinct values in one request. Trust is an
   allowlist of script path and content hash, stored in configuration *outside*
   the files that sync with the vault, so a synced script can't trust itself.
2. **WASM via `wasmtime`** later, if real sandboxing becomes necessary.
3. Embedded Python through PyO3 only as an optional build feature, if
   per-call overhead becomes a measured problem.

---

## 5. Engine choices within the Rust stack

These are the decisions most likely to be visible to users, because **the query
engine determines the SQL dialect users write**. They should be settled by the
spikes for §33.1 and §33.8.

### 5.1 Structured store and query engine (R5, R6)

| Option | For | Against |
|---|---|---|
| **SQLite** (`rusqlite`, bundled) | Very mature. Cheap small writes as files change (the watcher's typical pattern). JSON1/JSONB for properties. Custom functions are easy. FTS5 is in the same database, so structured and text index updates can share **one transaction and one generation** (R8). Small and fast to build. | Weaker at heavy analytical queries (unlikely to matter at vault scale). Dialect is less expressive. |
| **DuckDB** (`duckdb`) | Excellent analytical SQL with first-class JSON, STRUCT, MAP and LIST types. Fits varied properties well. Strong Python story for analysis. | Columnar engine, less suited to a stream of small updates. Bundled C++ build is slow and large. Rust function support less mature **(verify)**. Its own `fts` extension isn't incremental. |
| **DataFusion** | Pure Rust. The virtual relations (`documents`, `sections`, `links`…) become custom table providers that can read directly from our own index structures. Rust-native custom functions. | We would build persistence and incremental maintenance ourselves. Frequent breaking releases. More work up front. |

**Lean: SQLite for the first usable version**, with:
- tables for files, documents, sections, tasks and links, plus
- properties stored two ways: a JSONB column on `documents` and a narrow
  key/value table (path, key, raw text, JSON value, kind), and
- a query layer that parses user SQL with `sqlparser-rs` and rewrites bare
  property names into property lookups, and rejects anything other than
  read-only `SELECT` statements on the query endpoint.

Keep the engine behind an internal interface. Run the DuckDB comparison as part
of the §33.1 spike before freezing the user-facing SQL dialect.

### 5.2 Full-text search (R7)

- **SQLite FTS5 first**: same transaction as the structured index (R8 for free),
  BM25 ranking, phrases, prefixes, snippets. Its limits: built-in stemming is
  English-only (Porter) and there is no real fuzzy matching.
- **Tantivy** when multilingual stemming (e.g. Spanish), fuzzy matching or
  better relevance is needed (§33.8). Make its commits carry the SQLite
  generation number, so both stores can be checked against each other on startup.

---

## 6. Proposed stack

| Layer | Choice | Fallback / later |
|---|---|---|
| Core language | **Rust** (stable, 2024 edition) | — |
| Workspace layout | Cargo workspace (sketch below) | — |
| Concurrency | Synchronous core library. `tokio` only in the server layer, using `spawn_blocking`/threads for filesystem and database work. | — |
| Vault scan | `ignore` (parallel walker, exclusion rules) | `walkdir` |
| Watching | `notify` + `notify-debouncer-full`, plus periodic reconciliation scans | — |
| Hashing | `blake3` (store as `blake3:<hex>`) | SHA-256 for interoperability (e.g. `source_hash`) |
| YAML | `saphyr-parser` + our own frontmatter model and span editor | `yaml-edit` (evaluate) |
| Markdown | `pulldown-cmark` (offset iterator) + our own Obsidian inline layer | `comrak` if an AST proves more convenient |
| Structured index | SQLite via `rusqlite` (bundled, JSONB) | DuckDB / DataFusion after the §33.1 spike |
| SQL front end | `sqlparser-rs` (rewrite and validation) | — |
| Full-text search | SQLite FTS5 | `tantivy` |
| Dates / quantities | `jiff` + our own quantity grammar | extensions |
| Locking | `std::fs::File::lock` (Rust ≥ 1.89) + vault lock file | `fs4` |
| Atomic writes / journal | `tempfile` + explicit `fsync` + our own journal | `atomic-write-file` |
| API | `axum` (HTTP/JSON, localhost by default) | — |
| MCP | `rmcp` (stdio + streamable HTTP), in-process with the API | — |
| CLI | `clap` | — |
| Errors / logging | `thiserror` (library), `anyhow` (binaries), `tracing` | — |
| Testing | `insta` (snapshot tests of parse and edit output), `proptest` (round-trip properties), example vaults under `tests/fixtures/` | — |
| Extensions | JSON-RPC subprocess workers, Python first | `wasmtime`, PyO3 feature |
| File metadata | `imagesize`, `nom-exif`, `lofty`, `lopdf`. `ffprobe` if installed | — |
| Later: semantic search | `fastembed-rs` + `sqlite-vec` or `lancedb` | — |
| Later: Git | the `git` command, then `gix` | — |
| Python | Experiment scripts (§33), black-box acceptance tests (§36) against the CLI/HTTP API, extension SDK, YAML test oracle. Later PyO3 bindings through `maturin`. | — |
| TypeScript | Later: Obsidian plugin (cooperative locking, conflict display), TS client SDK, possibly napi-rs bindings. | — |

Sketch of the workspace (indicative; it should grow only as needed):

    crates/
      vaultdb-core/     vault model, paths, scanning, hashing, YAML and Markdown parsing
      vaultdb-index/    SQLite schema, incremental indexing, generations, FTS
      vaultdb-query/    SQL parse/rewrite, conversion functions, extension calls
      vaultdb-write/    frontmatter and Markdown editing, locks, transactions, journal
      vaultdb-server/   HTTP API + MCP (rmcp)
      vaultdb-cli/      `vaultdb serve|index|query|check` binary
    python/             spike scripts, acceptance tests, extension SDK
    tests/fixtures/     example vaults

---

## 7. Risks and spikes to run first

Ordered by how much each could change the plan:

1. **Frontmatter editing in Rust (R1).** Build the span editor on a set of
   real-world frontmatter examples, including Obsidian Properties output,
   comments, quoting styles, lists, CRLF and a BOM. Use `ruamel.yaml` as the
   oracle. *Fallback if this proves much harder than expected:* use a narrow
   Python helper process for complex edits. That's unattractive, so the spike
   comes first.
2. **SQL dialect and property access (R5/R6, §33.1).** Prototype the SQL
   rewriting on SQLite and DuckDB with the blueprint's example queries (§15)
   plus varied-property cases (lists, nested maps, missing values, values that
   fail to convert). Decide the dialect.
3. **Locking against real editors (R11, §33.5).** Test Obsidian, VS Code and vim
   saves (which replace the file) against `flock` and Windows locks, and see
   what survives a rename-based save.
4. **FTS5 vs Tantivy (R7, §33.8).** Compare on a Spanish/English mixed vault for
   stemming, fuzzy matching and generation coherence.
5. **`rmcp` maturity (R15, §33.9).** Check that stdio and streamable HTTP both
   work with the target agent clients. If not, put a thin TS or Python MCP
   adapter in front of the HTTP API. That still uses the same engine (C19), at
   the cost of a second process.

## 8. Recommendation

Build **VaultDB's core and service in Rust**, as one binary with **SQLite**
(structured index + FTS5), **pulldown-cmark**, a **custom span-based frontmatter
editor**, **notify**, **axum** and **rmcp**.

Use **Python** for spikes, black-box acceptance tests and user extensions,
connected through a language-neutral subprocess protocol. Leave room for PyO3
bindings later. Use **TypeScript** where it can't be avoided: an Obsidian
plugin and a client SDK.

The main risk to this recommendation is lossless YAML editing in Rust. It is
contained and testable, so it should be the first spike. Rust's advantages in
correctness, locking, distribution and performance hit the core of the
blueprint. The ecosystems where Python and Node lead (YAML round-tripping, unit
conversion, Markdown ASTs, MCP SDK) can each be covered by a small custom
component, an extension, or a companion process.
