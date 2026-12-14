# BLUEPRINT.md — Requirements digest

Condensed, checkable extract of [`BLUEPRINT.md`](BLUEPRINT.md): hard constraints,
MVP scope, acceptance tests, non-goals and open decisions. Paraphrased — consult
the cited section (and line hint) for exact wording. The blueprint itself is
descriptive, not a fixed spec (§1).

## 1. Hard constraints ("must" / "must not")

Things a design or implementation should never violate.

| # | Constraint | § | Line |
|---|---|---|---|
| C1 | Internal DBs/indexes must never become authoritative; must be rebuildable from the vault. | 16 | 575–577 |
| C2 | VaultDB must not become specific to inventory management (Wherzdat). | 4 | 122 |
| C3 | Content hashes must not be treated as globally unique document IDs. | 7 | 201 |
| C4 | Ambiguous/failed conversions must have well-defined behaviour and never silently mislead. | 9.2 | 303 |
| C5 | Query execution should not depend on asking an AI to interpret each value; conversions deterministic. | 9.2 | 305–307 |
| C6 | A missing required property must not make a valid Markdown doc inaccessible. | 9.3 | 317 |
| C7 | Embedding/semantic indexes must remain derived. | 11 | 382 |
| C8 | Annotations must not be auto-discarded when their source changes. | 13 | 460 |
| C9 | Must respect the document as a human-authored artefact (lossless targeted edits). | 17 | 600–615 |
| C10 | Must not require exclusive ownership of the vault. | 18 | 625 |
| C11 | Retries must be bounded. | 18.2, 22 | 659, 829 |
| C12 | Failed modification must be reported as failed; never masquerade as success. | 18.3 | 676–678 |
| C13 | Conflict copies must not appear as normal records in queries; conflicts discoverable. | 18.3 | 672–674 |
| C14 | Must not silently overwrite incompatible external modifications. | 36.6, P19 | 1375 |
| C15 | VaultDB clients should not observe partially committed transactions. | 20 | 730 |
| C16 | Interrupted transaction must not be treated as completed. | 36.7 | 1381 |
| C17 | Must not assume Obsidian/external editors honour cooperative locks. | 21 | 779 |
| C18 | A script's presence in the vault must not authorize its execution. | 24 | 892 |
| C19 | MCP must not be a separate data subsystem; uses same query/modify/consistency paths. | 25 | 930–932 |
| C20 | Do not blanket-exclude hidden directories from indexing. | 26 | 986 |
| C21 | Discovering agent instructions does not grant authority to execute them. | 26 | 994 |
| C22 | Confine access to the vault root; explicit symlink policy; no OS command execution via queries; protect operational files; localhost by default. | 27 | 1030–1037 |
| C23 | Exactly one vault root per instance. | 28 | 1045 |
| C24 | Operational files clearly identifiable and removable; user-authored files never treated as VaultDB-owned. | 29 | 1116–1126 |
| C25 | Revision history must stay distinguishable from disposable indexes; VaultDB must not require it. | 30 | 1156–1158 |
| C26 | Must not require Obsidian to be installed. | 2 | 37 |
| C27 | No mandatory global schema; new properties need no migration. | 9 | 250–262 |
| C28 | Consistency/recoverability over write throughput. | 20, P22 | 758 |

## 2. Minimum usable implementation (§34, L1296–1310)

1. Open a directory as a vault.
2. Recursively discover files and directories.
3. Parse YAML frontmatter.
4. Parse relevant Markdown structure.
5. Index filesystem metadata.
6. Discover document properties dynamically.
7. Structured queries.
8. Full-text search.
9. Retrieve documents and indexed info.
10. Create and modify Markdown documents.
11. Verify document revisions before modifying.
12. Detect external filesystem changes.
13. Refresh affected indexes.
14. Programmatic interface.
15. Initial MCP interface.

Limitations in transactions, graph queries, extensions or conflict resolution are
acceptable early, but must be stated explicitly where they affect consistency/recovery (L1312–1314).

## 3. Acceptance tests (§36)

| Test | Check |
|---|---|
| 36.1 Independence | Stop VaultDB → vault fully usable in Obsidian/editors. |
| 36.2 Reconstruction | Delete derived indexes after clean shutdown → rebuilt on restart. |
| 36.3 Portability | Copy vault to another machine → indexes without old DB. |
| 36.4 Schema evolution | Add new frontmatter property → discovered and queryable, no migration. |
| 36.5 External modification | External edit → eventually reflected in queries. |
| 36.6 Conflict safety | Incompatible external change → op fails or well-defined merge. |
| 36.7 Transaction recovery | Interrupted txn → recovery or explicit conflict, never silent success. |
| 36.8 Extensibility | Domain interpretation added without changing stored docs. |
| 36.9 Application independence | Wherzdat requirements don't specialize VaultDB. |
| 36.10 Agent independence | Agent can query a vault not built for it. |

## 4. Non-goals (§35, L1326–1335)

Not: an Obsidian replacement · a proprietary storage format · a sync service ·
a full VCS · a mandatory schema framework · an agent orchestration platform ·
a replacement for every DB engine · a high-throughput distributed transactional DB ·
a document-level security framework · a universal file-format extraction engine.

## 5. Open decisions (§32, L1217–1234, plus scattered "remain open")

Rows marked **→ Dn** are settled; see the decision log (§6).

| Decision | Also discussed |
|---|---|
| Programming language | — · Rust core proposed in `CHOOSING-TECH-STACK.md`; D1 and D2 are Rust implementations |
| Internal query engine (DuckDB? SQLite?) | §16, §33.1 · **→ D2: SQLite** |
| Query language / dialect | §15 · **→ D2: VaultDB SQL rewritten with sqlparser-rs** (details still evolving) |
| Relation layout & heterogeneous property representation | §15 (L551) · **→ D2** (first version) |
| Full-text search engine | §11, §33.8 · **→ D3: SQLite FTS5 + custom Rust tokenizer** |
| Markdown parsing library | §10, §33.4 · **→ D7: pulldown-cmark** |
| YAML round-trip editing | §17, §33.3 · **→ D1** |
| Write ops via SQL vs document API | §17 (L598) · **→ D8: document API** (no SQL writes) |
| Relationship-indexing representation | §14 · **→ D7** (first version) |
| Content-hash algorithm | §7, §18.1 · **→ D4: blake3** |
| Native locking abstraction | §19, §33.5 · **→ D4: `flock` on a vault lock file; documents never locked** |
| Transaction implementation | §20, §33.6 · **→ D4** (first version) |
| Filesystem-watching mechanism | §22, §33.7 · **→ D9: `notify`, per-directory watches, event-triggered incremental sync** |
| Script execution env / extension architecture | §24 |
| Representation of dirs/tags/collections in queries | §8 (L244) · partly D7 (`folder` column, `tags` relation) |
| Programmatic API, network protocol, auth | §27 (L1041), §32 · partly D9 (local JSON API mirroring the MCP tools; loopback only), D11 (bearer token) |
| Semantic (vector) search | §11, §16; C7 · Not built. From agent feedback: combine vector hits with the keyword ranking (hybrid) instead of replacing it, since vectors are weak on exact names; keep `matched` and the snippet on vector hits, which is what lets agents trust results without opening notes. Until then, summary/keyword properties narrow the gap (search weighs properties 3× the text). |
| Regex/substring `grep` operation | §25 · **→ D13** |
| SDK availability | §32 |
| MCP tool names/granularity/schemas | §25 (L928), §33.9 · **→ D5** (first version) |
| Operational dir inside vs outside vault | §29 · **→ D6: inside, overridable** |
| Agent-instruction discovery convention | §26 |
| Git integration model for history | §30 |
| Deployment, packaging, supported OS/filesystems | §32 |

## 6. Decision log

Record decisions here as they are made (date · decision · blueprint § · rationale/link).

| Date | Decision | § | Notes |
|---|---|---|---|
| 2026-12-13 | **D1.** Frontmatter is read and edited in Rust with `saphyr-parser` and the `vaultdb-frontmatter` span editor. Edits are single text splices inside the target property, verified by re-parsing; unsupported constructs (anchors, tags, duplicate keys, …) are refused rather than rewritten. | §9, §17, §33.3; C9, C12, C14 | [Spike 1](spikes/01-frontmatter-editor.md): ~250k randomized edits with zero verification failures; ruamel.yaml agrees on all results. No Python helper needed. |
| 2026-12-13 | **D2.** The derived index uses SQLite (bundled `rusqlite`): properties stored as JSONB (scalars as text, late typing), one `property_rows` row per property and list item, FTS5 for text. Queries use a VaultDB SQL dialect rewritten with `sqlparser-rs` (properties as virtual columns, implicit late typing in unambiguous contexts, Rust conversion functions). The engine stays behind an internal interface. | §9.2, §15, §16, §22, §23, §33.1; C4, C27 | [Spike 2](spikes/02-query-engine.md): SQLite ~80× faster on per-document updates, FTS5 in the same transaction, 2.4 MB vs 53 MB binary; matches DuckDB on document queries up to 100k notes. DuckDB only wins on large analytical aggregates. Open: reporting failed conversions in aggregates. (Result column naming: done in spike 5.) |
| 2026-12-13 | **D3.** Full-text search uses SQLite FTS5 in the same database as the structured index, with a custom Rust tokenizer: words folded (lowercase, no accents) and indexed with their stems in the configured languages (default English and Spanish, current Snowball via `frostem`) at the same position; literal matches ranked above stem-only matches. Whole documents (title, frontmatter text, body) are ranked; sections with line ranges locate hits and snippets. Document text is not stored (the vault is the content). Typo tolerance via the index vocabulary. The stemmer version is recorded in the index and a change triggers a rebuild. Search stays behind an internal interface. | §11, §23, §33.8; C1 | [Spike 3](spikes/03-full-text-search.md): custom tokenizer and Tantivy both pass 25/25 judged queries on the real vault; FTS5 updates 5 ms in the same transaction vs 80–250 ms per Tantivy commit in a second store; Tantivy adds 97 crates and 7 MB. Built-in Porter merges unrelated words. Open: language configuration, user-facing search syntax and its SQL integration, searchability of code/links/tags. |
| 2026-12-13 | **D4.** Documents are never locked or written in place. A single-file write is *verify-exchange*: fsync a temp file beside the target, check the expected revision, `renameat2(RENAME_EXCHANGE)`, then hash the displaced file; on mismatch swap back and keep the proposal as a `Name.conflict.<UTC>.md` copy; the displaced file is re-checked after a grace period before deletion. Multi-file transactions: vault lock (`flock` on `.vaultdb/locks/write.lock`), journal (plan, `prepared`, `committed`) in `.vaultdb/transactions/`, temps in each target's directory, recovery by comparing on-disk content with the planned revisions (no `committed` → roll back). Revisions are `blake3:<hex>`. Without `RENAME_EXCHANGE` (NFS, SMB, FUSE): checked rename, weaker guarantee documented. | §7, §18, §19, §20, §21, §29, §33.5, §33.6; C12, C14 | [Spike 4](spikes/04-locking-and-safe-writes.md): vim/nvim, sed, rsync and git replace the file, so a document lock ends up on an orphaned inode and stops nothing. In-place writes and plain renames lose racing external saves; verify-exchange lost none in every race run. A crash after any of 18 steps of a five-file transaction recovers to exactly all-old or all-new. blake3 is ~15× faster than SHA-256 (all 792 notes hashed in 5 ms). A durable write costs ~12 ms on btrfs. Obsidian (measured manually) saves in place. Open: Windows/macOS/network filesystems, VS Code manual check, power-loss testing. |
| 2026-12-14 | **D5.** MCP is served in-process with `rmcp` (pinned) over stdio and streamable HTTP, supporting protocol 2026-07-28 (stateless) and earlier versions; no adapter process. Tools are thin wrappers over the same core as every interface (C19). Conventions: snake_case names, read-only annotations, output schemas, signed schema integers; vault-relative confined paths; writes require the revision from a read and take typed JSON values written as YAML of the same type; failures are tool results with `isError` and an actionable message; success only after the file and index are updated; the query dialect is documented in the `query` tool description; HTTP on localhost with `Host` validation on every route. First tools: `vault_info`, `query`, `read_note`, `set_property`. | §25, §27, §28, §33.9; C19, C12, C14 | [Spike 5](spikes/05-mcp-rmcp.md): Claude Code 2.1.346 negotiated 2026-07-28 over both transports and completed two tasks (query, read, verified write) with no failed calls; the Python SDK 2.3.0 (2025-11-25, sessions) passed 20/20 checks. Round trip 0.44 ms stdio, 1.8 ms HTTP. Cost: 80 extra crates, 17 MB stripped binary. Open: Claude Desktop and other agents, full-text search tool, pagination, longer agent workflows. |
| 2026-12-14 | **D6.** Operational files live in `<vault>/.vaultdb/` by default (index `index.sqlite`; D4's locks and journals), overridable per index with `--index`/`VAULTDB_INDEX`. Hidden folders are opt-in: a folder whose name starts with `.` is skipped (at any depth) unless its name is on the include list, by default only `.agents` (§26; `--include-hidden`/`VAULTDB_INCLUDE_HIDDEN` replaces it). `.vaultdb/` is never included. Of non-hidden folders only `node_modules/` and `__pycache__/` are skipped by default. Hidden files are indexed. The index's own files are skipped wherever they are. The index is never migrated: if its schema version or analyzer (stemmer version) differs, it is deleted and rebuilt. Sync is incremental: unchanged size and mtime skip a file, otherwise the blake3 revision decides (`--full` hashes everything); a sync is one SQLite transaction. | §6, §18.1, §22, §26, §29; C1, C24 | `crates/vaultdb-index`. On a 2.3 GB vault (2,983 files, 792 notes before hidden folders became opt-in; 1,788 files and 774 notes after, the rest being `.venv/`, `.pytest_cache/` and `.claude/`): cold build 3.7 s (mostly hashing attachments), no-op sync 29 ms, one-edit sync 29 ms; index 45 MB, of which 16 MB is the section text kept for snippets. A test checks that an incrementally maintained index equals a fresh one. Because a vault (and so its index file) may come from elsewhere, the index is opened with SQLite's defensive mode and `trusted_schema=OFF`, query functions are `DIRECTONLY`, a symlinked `.vaultdb/` or index file is refused, and an index whose schema objects differ in any way from VaultDB's is rebuilt. |
| 2026-12-14 | **D7.** Markdown structure is parsed with `pulldown-cmark` (CommonMark, GFM task lists, wikilinks), with byte offsets mapped to file line numbers. The index exposes the relations `files`, `documents`, `properties`, `sections`, `links`, `tags`, `tasks` and `conflicts`. A link row keeps the target as written plus `resolved` (path or null) and `status` (`resolved`, `unresolved`, `ambiguous`, `external`); resolution is Obsidian-like and case-insensitive (wikilinks and property links by name or path suffix; Markdown links relative to the note). Links are re-resolved whenever the set of paths changes. Inline tags are parsed by VaultDB outside code (`#2024` is not a tag). Conflict copies are files, not documents. | §8, §10, §14, §15, §18.3 | `crates/vaultdb-core`. On the real vault: 1,744 resolved wikilinks, 82 unresolved (all checked: missing images, URLs written as wikilinks, template placeholders), 1 malformed Markdown link. Open: block references (`^id`) and heading targets are stored but not checked; aliases; Obsidian's "shortest path" preference among ambiguous names. |
| 2026-12-14 | **D8.** Writes go through a document API in `vaultdb-engine`, the single engine for every interface (C19); there are no SQL writes. Operations: read (content + revision), targeted property edits (D1 ops: set, remove, rename, append, remove item), whole-file replacement, and creation (never over an existing file). Every replacement is D4's verify-exchange; a property edit without an expected revision applies to the content just read and is still verified while writing, but whole-file replacement requires the caller's expected revision. VaultDB's writers serialize on the vault lock. A write returns after the index reflects it. Writes are refused outside the vault, through symbolic links, into any folder that is not part of the vault by D6's rule (so `.vaultdb/` and every hidden folder not on the include list), and for non-`.md` paths. CLI exit code 3 means conflict (nothing written). | §7, §17, §18, §19, §25, §27; C9, C12, C14, C19, C22 | `crates/vaultdb-write`, `crates/vaultdb-engine`. Tests inject an external save (in place and by rename) between the check and the swap: the external content stays and the proposal becomes a conflict copy; a late write to the replaced file is kept as a conflict copy and reported. On the real vault one property edit takes ~86 ms end to end (fsyncs, 20 ms grace, index refresh). Open: deletes and renames, multi-file transactions (spike 4's journal), Windows. (Body edits: D16.) |
| 2026-12-14 | **D9.** `vaultdb serve` (crate `vaultdb-server`) serves MCP over stdio or streamable HTTP (`/mcp`) and a JSON API (`POST /api/<operation>`, the same operations and arguments as the MCP tools, conflict → 409), all on one engine thread (C19). Tools: `vault_info`, `query`, `search`, `read_note`, `update_properties` (set/remove, replaces the spike's `set_property`), `create_note`, `replace_note`; D5's conventions hold. HTTP binds loopback only and checks `Host`/`Origin` on every route. A watcher (`notify`) keeps the index current: one non-recursive watch per directory that is part of the vault (excluded folders cost no watches, so the index's own writes trigger nothing), relevant events start an incremental sync after 100 ms of quiet (at most 1 s), watches are reconciled after each sync (and a new directory triggers another sync, catching files created before its watch), plus a sync every 60 s for what events miss. | §22, §25, §27, §34 (12–15); C1, C19, C22 | `crates/vaultdb-server`. Tests: in-place saves, rename saves, a new folder with a file written at once, deletes, folder moves and hidden folders, all reflected or ignored as they should be (10/10 repeated runs); idle vault and VaultDB's own writes cause no work. Claude Code 2.1.346 (Haiku, stdio, protocol 2026-07-28) completed list → update → backlinks in five tool calls, none failed. Open: authentication for non-local use, Windows/macOS watchers, MCP resources and prompts, pagination beyond `limit`. |
| 2026-12-14 | **D10.** `ORDER BY` on an untyped value (a property, a position or alias naming one, or `properties.value`) sorts by value, decided per value and never per property: missing first, then numbers numerically, then other text as text; `DESC` reverses all of it. The rewriter turns each such item into three keys (class, `as_number(x)`, `x`). Explicit conversions are used as written. Inferring a property's type from the vault's data was rejected: one note with `budget: TBD` would silently change every query's order. | §9.2, §15; C4, C27 | `crates/vaultdb-index/src/sql/rewrite.rs`. Found while writing the README: `ORDER BY budget DESC` put 950 above 1200. ISO dates already sort correctly as text. |
| 2026-12-14 | **D11.** HTTP serving requires a bearer token on every route, `/mcp` included. The token is 32 random bytes, hex, kept in `<vault>/.vaultdb/server.token` (mode 0600, written through a private temp file, symlinks refused) and reused across restarts; it is replaced on `--rotate-token` or when the file is not private or not a valid token. It is compared in constant time. The Host/Origin check stays (it answers DNS rebinding, the token answers other local users and programs). Stdio needs no token. A Unix socket or peer-UID check was rejected: MCP clients such as Claude Code speak HTTP over TCP. | §27; C22 | `crates/vaultdb-server/src/auth.rs`. Raised by a security review of the D9 commit. |
| 2026-12-14 | **D12.** A search never fails silently. When no note matches every AND-group (`OR` joins only neighbours, as in web search), the result gives each group's note count (within `where`), an explanation, and the closest notes, ranked by BM25 as `match: any` ranks them, marked `partial` with the groups each misses. `match: any` ORs all words. Every hit lists where it matched (`title`, `properties.<key>`, `text`); a title or property match takes its snippet from there. `docs_fts` is contentless, so property names and those snippets come from a Rust matcher that uses the tokenizer's analyzer (shared folded/stemmed forms). | §11, §25, §33.9; C14 | `crates/vaultdb-index/src/fts/mod.rs`. From agent feedback on a 243-note vault: an empty result for a broad OR query made the agent think the answer was missing. A first version ranked the closest notes by groups matched; with common words that put unrelated notes first, so they are now ranked by score. `read_note` gained `part: body` after the agent stripped frontmatter with `sed` and cut a note at a `---` divider. |
| 2026-12-14 | **D13.** A `grep` operation (MCP tool, JSON API, CLI) as a fallback to search: lines of the vault's notes containing an exact substring (default, case-insensitive) or matching a regular expression (Rust `regex`: linear time, so no pattern can hang the server; compiled size capped). Notes are read from disk, through the same path checks as `read`; the index only lists them and applies `where`. Hits have search's shape (path, section heading from parsing the file, line range, snippet with `[brackets]`) plus the matching line; results are capped and report total matches, notes and truncation. Scope is Markdown notes, as for search. The tool description steers agents to search first, since agents reach for grep by habit. | §11, §25; C19 | `crates/vaultdb-engine/src/grep.rs`. Hostbook (243 notes): 22–32 ms per grep. A check before building it showed search already finds identifiers, paths and IPs as phrases (`HDMI-A-1`, `drm.edid_firmware`), so grep is kept for regular expressions and exact punctuation. |
| 2026-12-14 | **D14.** A search group that matches no note gets suggestions (in the explanation and as `groups[].suggestions`), each counted within `where` and kept only if it matches notes, best first, at most 3: a word split into two known words, as a phrase (`FullHD` → `"Full HD"`); a phrase joined into one known word (`"e mail"` → `email`); then close spellings from the index vocabulary (edit distance 1, or 2 for 8+ letters, as in spike 3), nearest and most used first. The vocabulary holds stems, so each candidate is shown as a note writes it (the first highlighted word of a section containing it): `resolut` → `resolution`. `match: any` with no hits now explains itself the same way. Synonyms (`FullHD` → `1920x1080`) are out of reach for word search; see vector search in §5. | §11; C14 | `crates/vaultdb-index/src/fts/mod.rs`. Hostbook: `ccpuertoveneica` → `ccpuertovenecia`, `raspbery` → `Raspberry`; 20–45 ms added, only when a group matches nothing. |
| 2026-12-14 | **D15.** `read_notes` reads up to 20 notes in one call (MCP, JSON API; the CLI's `read` takes several paths), each returned exactly as `read_note` returns it, revision included. A path that cannot be read is reported under `errors` with its kind (`not_found`, `bad_request`) while the others are still returned; duplicates are read once. A separate tool rather than a `paths` option on `read_note`, so neither tool has mutually exclusive arguments. | §25; C19 | `crates/vaultdb-server/src/ops.rs`. From agent feedback: answering a question took one read per note found. |
| 2026-12-14 | **D16.** Body edits: `edit_body` (MCP, JSON API; CLI `edit` and `task`) applies a list of edits to a note's body as one verified write, with the revision required: `set_task` (line, done; only the bracket character changes), `append` (after the last non-blank line of a section's own text, before its first subheading, or of the note), `replace_section` (text under a heading; heading line, surrounding blank lines and, by default, subsections kept), `replace_text` (text that occurs exactly once in the body). Edits address the note as read (line numbers and headings of that revision, not shifted by earlier edits of the call); overlapping edits are refused; headings are matched by text (leading `#`s fix the level; case and spacing forgiven when unique) or `heading_line`, and ambiguity is an error listing the lines. New text takes the note's line ending. The frontmatter never changes. `vaultdb-core::body::apply` is pure and checks its result before anything is written: frontmatter bytes unchanged, and every heading, task, link and tag on lines the edits leave whole (no edit inside, still on line boundaries) unchanged and in place, so text that would restructure the rest of the note (an unclosed fence, a lazy continuation into a setext heading) is refused with the item it would change; text added to a section may not start a heading at its level or above. Results report the lines each edit wrote in the new revision. Custom task statuses (`[/]`) are not tasks for the parser, so `set_task` takes done/open only. | §10, §17, §25; C9, C12, C14, C19 | `crates/vaultdb-core/src/body.rs`; closes D8's open item on body edits. Real vault (808 notes, in memory): ~58,600 edits (every task, every section appended to and replaced with and without subsections, 22k exact-text replacements), 0 results differing from an independent byte-level check; the 85 refusals are all in 12 math-heavy notes where `=` lines make setext headings that the edit would really have changed. A first run found an `append` to a heading on the note's last line without a line break gluing the text onto the heading; the self-check refused it, and it is fixed. Slowest edit 5 ms (178 KB note). Agent trial (Claude Code 2.1.346, Haiku, stdio; 3 tasks × 3 runs, against the previous build with only `replace_note`): all 18 runs produced exactly the expected file. With `edit_body`: 2 calls (one run re-read), output tokens 2.6–5.4× fewer (~860 vs ~4,660 on a 12 KB note), half the time, ~44% lower cost; without it the agent re-checked its rewrite in 5 of 9 runs. The agent never used `set_task`: `read_note` shows no line numbers, so it ticked tasks with `replace_text`, which works. |
