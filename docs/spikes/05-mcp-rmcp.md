# Spike 5: MCP with `rmcp`

Date: 2026-12-14. Status: **concluded**; decision logged as **D5** in
`BLUEPRINT_REQUIREMENTS.md` §6.
Addresses: tech-stack spike #5 (`CHOOSING-TECH-STACK.md` §7), requirement R15;
blueprint §25, §27, §28, §33.9; constraints C19 (MCP uses the same engine), C12, C14.

## Question

Is `rmcp`, the official Rust MCP SDK, mature enough for VaultDB to serve MCP
in-process, over both stdio and streamable HTTP, to the agents people actually
use? Or does VaultDB need a thin TypeScript or Python MCP adapter in front of its
HTTP API (a second process, as the tech-stack proposal's fallback)? And, as a
side result, what should the first MCP tools look like?

## What was built (`tools/mcp-lab`)

- **One engine core** (`core.rs`): a dedicated thread owns the SQLite index (D2,
  from `query-lab`) and performs every write (verify-exchange, D4, from
  `write-lab`). Async code reaches it through a cloneable `Handle` that sends
  closures and awaits the reply. This is the tech-stack proposal's "synchronous core, tokio
  only in the server layer".
- **Three interfaces on that one core** (C19): MCP over stdio, MCP over streamable
  HTTP (`/mcp`, axum), and a plain JSON API (`/api/query`, `/api/info`) in the same
  process.
- **Four tools** (`server.rs`, `rmcp` macros): `vault_info`, `query`, `read_note`,
  `set_property`. Input and output schemas are generated from Rust types;
  annotations mark the read-only tools.
- **Request log**: every tool call records the client's name and the negotiated
  protocol version; every HTTP request records its MCP headers.
- To share code, `query-lab` and `write-lab` gained library targets (their CLIs
  are unchanged).

Clients tested: raw JSON-RPC (committed tests), the official Python SDK
(`mcp` 2.3.0, `client_check.py`, an independent implementation), and **Claude Code
2.1.346** in non-interactive mode with only this server and no built-in tools, so it
could reach the vault only through VaultDB. Linux, `rmcp` 3.13.0, release builds.

## Results

### Compatibility

| Client | Transport | Protocol negotiated | Result |
|---|---|---|---|
| Raw JSON-RPC (`cargo test`) | stdio, HTTP | 2025-11-25 | pass |
| Python SDK `mcp` 2.3.0 | stdio | 2025-11-25 | 10/10 checks |
| Python SDK `mcp` 2.3.0 | HTTP (session) | 2025-11-25 | 10/10 checks; one harmless warning (below) |
| **Claude Code 2.1.346** | **stdio** | **2026-07-28** | task completed: query → read → write → re-query |
| **Claude Code 2.1.346** | **HTTP (stateless)** | **2026-07-28** | task completed: query → find note → read → write → re-read |
| Claude Desktop | — | — | not tested (GUI app; a manual check) |

- **Claude Code negotiates the newest protocol, 2026-07-28** (stateless: no
  `initialize` handshake, no HTTP session), on both transports. `rmcp` served it
  with no configuration. The Python SDK still negotiates 2025-11-25, with an
  `initialize` handshake and an HTTP session; `rmcp` serves both from the same code.
- The only interoperability wart: the Python client logs "Session termination
  failed: 202" because `rmcp` answers the session-closing `DELETE` with 202 where
  the client expects 200 or 204. Harmless.

### What the agent did

Both Claude Code tasks were completed in four or five tool calls, with no failed
calls (model: Haiku, the smallest):

1. *"List the inventory items with names and quantities, then increase the
   adapter's quantity by 1."* The agent wrote a correct query on its first try,
   straight from the example in the `query` description (it skipped
   `vault_info`). It then called `read_note` for the revision, called
   `set_property` with `value: 3` (a number), and re-queried to confirm.
2. *"Which notes have tags, and what are they? Then add `reviewed: true` to the
   note about anchors."* `WHERE tags IS NOT NULL`, then a `LIKE` search on
   `basename` and `path` to find the note, `read_note`, `set_property` with `true`
   (a boolean), and `read_note` again to check. It reported that the YAML anchor,
   alias and `!!str` tag in that note were left untouched. Only the new line was
   added.

Two short tasks with one model are a smoke test, not an evaluation of tool
design (§33.9 asks for real workflows). They do show that the descriptions are
enough to get started.

### Costs

| | |
|---|---|
| Query round trip (Python client, fixture vault, 300 calls) | stdio median **0.44 ms** (p95 0.60); HTTP median **1.8 ms** (p95 1.85) |
| Crates added by `rmcp` + axum + tokio | **80** (128 in total for mcp-lab) |
| Binary, stripped (includes bundled SQLite) | **17 MB** (spike 2's SQLite-only binary: 2.4 MB) |

Latency is negligible next to model time. The dependency count and binary size
are the price of an async HTTP stack. They are acceptable for a server, but worth
trimming later (features, LTO, `opt-level = "s"`).

### `rmcp` itself

- **Active and current.** Releases roughly weekly (3.12.0 on 2026-11-26, 3.12.1 on
  12-02, 3.13.0 on 12-09). It supports protocol versions 2024-11-05 through
  2026-07-28, and its changelog shows conformance and robustness fixes (stdio
  framing, cancellation, SSE resumption). It has its own large test suite.
- **Ergonomic.** `#[tool]` methods take typed parameters and return
  `Json<T>`. Input and output JSON Schemas and annotations are generated. Extra
  parameters give access to the request context (client name, protocol version).
- **Secure defaults.** Streamable HTTP refuses foreign `Host` headers (DNS
  rebinding protection, §27) unless configured. Measured: `Host: evil.example` →
  403.
- **Risk: API churn.** It is at major version 3, and the ecosystem moves fast:
  the Python SDK's 2.x renamed every result field (`isError` → `is_error`), which
  broke the check script. VaultDB should pin `rmcp` and keep MCP code in one module
  (`vaultdb-server`), as the tech-stack proposal already planned.

## Findings that changed the design

1. **Write tools take typed JSON values.** The first `set_property` took text, so
   `quantity: 2` became `quantity: "9"`: correctly quoted by the D1 editor, but
   now a text property in Obsidian, and a silent type change in the user's YAML.
   With a JSON value (`9`, `true`, `"9"`, lists, maps), the YAML keeps the
   intended type, and agents send numbers and booleans naturally (both tasks
   did). Query results stay text (late typing). Only writes are typed.
2. **Result columns are named after what was written.** Spike 2's open item: an
   unaliased property came back as `props ->> '$."type"'`, useless to an agent.
   The rewriter now aliases each unaliased top-level SELECT item whose expression
   it rewrote: `type`, `SUM(quantity)`. System columns are unchanged and user
   aliases are kept (`rewrite.rs`, tested).
3. **Avoid unsigned integers in schemas.** `usize` makes schemars emit
   `"format": "uint"`, which Claude Code reports as an unknown format. Schema-facing
   integers are `i64` (`int64`).
4. **The tool description is the dialect's documentation.** Relations, late
   typing, conversion functions and one example fit in the `query` description, and
   the agent's first query was correct. Server `instructions` describe the
   workflow (discover → query → read → write with revision).
5. **Errors are tool results, written for the agent.** Bad SQL, conflicts, refused
   edits (anchored or tagged values, D1) and paths outside the vault come back with
   `isError: true` and a message that says what to do next ("read it again… retry
   with the current revision"). This applies C14 to agents: a failed write is
   never reported as a success. Protocol errors are reserved for protocol
   problems.
6. **Writes require the revision.** `set_property` has no "write without
   checking" mode. Both agents read the note before writing without being told,
   because the parameter description says where the revision comes from.
7. **Paths are vault-relative and confined.** `..`, absolute paths and empty paths
   are refused before touching the filesystem, and resolved paths must stay inside
   the vault (§27 baseline).
8. **One instance per vault, with file watching.** A second server process on the
   same vault answered from an index built before the first process's write. The
   file reads were current, but the query was stale. Until the watcher exists
   (§22), two instances on one vault disagree. This supports §28 (one instance,
   one vault). The instance could hold a `flock` on an instance lock in
   `.vaultdb/locks/` to enforce it (same mechanism as D4).
9. **Every HTTP route needs the protections `/mcp` gets.** `rmcp`'s `Host` check
   covers only the MCP route, so the first version left `/api/query` and
   `/api/info` readable through DNS rebinding: a malicious web page could have
   read vault content through them (flagged by an automated security review). Fixed in the
   spike with one axum layer on the whole router (`local_only`): the `Host` must be
   loopback, and so must an `Origin` if present; otherwise 403. Tested on every
   route.
10. **The core-thread design works.** The engine never crosses threads (the
    `Engine` trait does not need `Send`). All interfaces serialize through one
    queue, which also serializes writes (§20). Reads are serialized too. That is
    fine at 0.4 ms per query; a pool of read-only SQLite connections can come
    later if needed.

## Decision

**D5.** VaultDB serves MCP **in-process with `rmcp`** (pinned), over **stdio and
streamable HTTP**, both supporting protocol 2026-07-28 (stateless) and earlier
versions. No adapter process. MCP tools are thin wrappers over the same core as
every other interface (C19). Tool conventions, from this spike:

- snake_case names; read-only tools annotated `read_only_hint`; output schemas
  for every tool; schema integers signed;
- vault-relative paths, confined to the vault;
- every write requires the `revision` from a read; values are typed JSON and are
  written as YAML of the same type;
- failures are tool results with `isError` and an actionable message; a write is
  reported successful only after the file and the index are updated;
- the query dialect is documented in the `query` tool description;
- HTTP binds to localhost, with `Host` and `Origin` validation on every route
  (not only the MCP route).

First tool set: `vault_info`, `query`, `read_note`, `set_property`. More will
follow the blueprint's list (§25) as the engine grows.

## Not covered (next steps)

- **Claude Desktop and other agents** (Codex, Cursor, …): not tested. Claude Code
  and the Python SDK cover the stateless 2026-07-28 and the 2025-11-25 session
  flows, which other clients use.
- **Real agent workflows** (§33.9): longer tasks, larger vaults, and how agents
  handle conflicts. Conflict handling was tested at the protocol level only.
- **Full-text search over MCP**: D3's search is not exposed yet (fts-lab is a
  binary). It should be a `search` tool, or a predicate inside `query`.
- **Large results**: `limit` truncates, but there is no pagination yet. Notes
  are returned whole; long notes will need section or line-range reads (§10
  locations).
- **MCP resources and prompts**: agent-instruction documents (§26) could be
  exposed as resources.
- **Authentication** for non-localhost HTTP (§27): out of scope until remote
  access is a requirement.
- **Cancellation and progress** for long queries: `rmcp` supports both; not used.

## Reproduce

```sh
cargo test -p mcp-lab
cargo build --release -p mcp-lab
mkdir -p target/mcp-lab-scratch && cp -r tests/fixtures/frontmatter-vault target/mcp-lab-scratch/vault
target/release/mcp-lab http target/mcp-lab-scratch/vault --port 8765 &
uv run --no-project --with mcp python -I tools/mcp-lab/client_check.py \
    target/release/mcp-lab target/mcp-lab-scratch/vault http://127.0.0.1:8765/mcp
# Claude Code: see tools/mcp-lab/README.md
```
