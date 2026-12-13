# BLUEPRINT.md — Section map

Navigation aid for [`BLUEPRINT.md`](BLUEPRINT.md) (~1,456 lines). Each row gives the
section number, line range, and a one-line gist. **Section numbers are the stable
reference; line numbers are hints** and drift when the blueprint is edited.

Regenerate heading line numbers with:

    grep -n '^#' docs/BLUEPRINT.md

Read a section with e.g. `sed -n '581,618p' docs/BLUEPRINT.md` (or Read with offset/limit).

Companion indexes:
- [`BLUEPRINT_TOPICS.md`](BLUEPRINT_TOPICS.md) — concept / keyword → section lookup.
- [`BLUEPRINT_REQUIREMENTS.md`](BLUEPRINT_REQUIREMENTS.md) — hard constraints, MVP list, acceptance tests, open decisions.

_Indexed against BLUEPRINT.md as of 2026-12-13 (1,456 lines, 55,515 bytes)._

## Part I — Purpose and context

| § | Lines | Title | Gist |
|---|---|---|---|
| 1 | 4–13 | About this document | Descriptive, not prescriptive; develop empirically and incrementally. |
| 2 | 14–42 | Project vision | Filesystem-native, Markdown-backed DB over an Obsidian-compatible vault. **"The vault is the database."** No Obsidian install required. |
| 3 | 43–71 | Motivation | Decouple longevity of information from longevity of software; why Markdown. |
| 4 | 72–123 | Initial use case: Wherzdat | Inventory app is the first client/driver; example `inventory-item` doc (L82–107). VaultDB must stay domain-agnostic. |
| 5 | 124–146 | Potential application domains | List of domains; no universal application data model. |

## Part II — Data model

| § | Lines | Title | Gist |
|---|---|---|---|
| 6 | 147–174 | Vault as authoritative store | Index whole tree (configurable exclusions); non-MD files are first-class; no import step. |
| 7 | 175–206 | Document identity | Identity = vault-relative path. Revision = content hash. Continuity = inferred. No mandatory immutable IDs. |
| 8 | 207–245 | Directories, tags, collections | Three classification mechanisms. |
| 8.1 | 211–218 | Directories | Membership/ancestry queryable; moves change interpretation. |
| 8.2 | 219–224 | Tags | Frontmatter + inline Markdown tags. |
| 8.3 | 225–245 | Collections | `collections:` frontmatter list; no central catalogue. |
| 9 | 246–320 | YAML frontmatter | Dynamic property discovery, no global schema/migrations. |
| 9.1 | 264–276 | Property structure | Preserve scalars/lists/maps/null; distinguish absent vs empty vs null vs failed-interpretation. |
| 9.2 | 277–308 | Late / contextual typing | Scalars are text; type decided at query time (e.g. `1k`, `1 kΩ` → 1000 Ω). Deterministic, no per-value AI. |
| 9.3 | 309–320 | Optional application schemas | App-level validation only; never makes a doc inaccessible. |
| 10 | 321–356 | Markdown document structure | Parse headings, sections, tasks, code, tables, links, embeds… with source locations. |
| 11 | 357–383 | Full-text search | Integrate an existing FTS engine; semantic search optional & derived. |
| 12 | 384–411 | Files, attachments, metadata | FS metadata (path, size, timestamps, hash) + format metadata (EXIF, duration, PDF pages). |
| 13 | 412–461 | Unwrapping & annotating files | Markdown annotation docs describe non-MD files; `source` + `source_hash` (example L428–440); never auto-discard stale annotations. |
| 14 | 462–498 | Relationships & links | Obsidian link conventions; keep raw text vs resolved target; resolved/unresolved/ambiguous; no referential integrity. |

## Part III — Query and storage engine

| § | Lines | Title | Gist |
|---|---|---|---|
| 15 | 499–554 | Query model | SQL-like (not fixed). Example queries L518–534. Virtual relations table L540–549: `files`, `directories`, `documents`, `sections`, `tasks`, `links`, `attachments`, `conflicts`. |
| 16 | 555–580 | Internal DB & indexing engines | Candidates: DuckDB, SQLite, FTS engines, graph, vector. Indexes never authoritative; rebuildable from vault. |

## Part IV — Writes, concurrency, consistency

| § | Lines | Title | Gist |
|---|---|---|---|
| 17 | 581–618 | Document modification | Writable service; targeted, lossless edits (preserve YAML comments, ordering, formatting, line endings). |
| 18 | 619–679 | External editors & optimistic concurrency | External edits are normal; optimistic CC. |
| 18.1 | 631–642 | Revision verification | Check expected content hash before writing; mtime as cheap pre-check; updates as diffs. |
| 18.2 | 643–660 | Changes to documents | Textual vs structural changes; merge compatible changes; bounded retries. |
| 18.3 | 661–679 | Conflict preservation | `Name.conflict.<UTC-ts>.md` copies; excluded from normal queries; op reported as failed. |
| 19 | 680–721 | OS file locking | 6-step lock/verify/apply/index/release sequence (L688–693); deterministic lock order; advisory vs mandatory; replace-on-save editors. |
| 20 | 722–759 | Transactions | Vault-level serialized writes; journaled multi-file txns (steps L734–742); no partial visibility to VaultDB clients. |
| 21 | 760–782 | Cooperative locking protocol | Documented protocol for external agents; start with vault-wide write lock. |
| 22 | 783–830 | Synchronization & external changes | FS notifications + periodic scans + mtime/size/hash; track population changes, not just returned docs. |
| 23 | 831–856 | Query freshness & consistency | Seconds–minute staleness OK; consistency policies; index generations; eventual consistency external, read-your-writes internal. |

## Part V — Extensibility, interfaces, operations

| § | Lines | Title | Gist |
|---|---|---|---|
| 24 | 857–899 | App-specific functions & extensibility | `Scripts_VaultDB/` convention (illustrative); conversions, validation, computed props; explicit trust required. |
| 25 | 900–933 | MCP as first-class interface | Capability list L910–924; same engine as other interfaces, not a separate subsystem. |
| 26 | 934–999 | Agentic instructions & workflows | Instructions are Markdown docs (`AGENTS/`, `.agents/`, `type: agent-instructions`); discoverable, not executed; don't blanket-exclude hidden dirs. |
| 27 | 1000–1042 | Security & trust boundaries | Trusted infra; no doc-level authz; app layers do authz. Baseline protections L1030–1035; localhost default. |
| 28 | 1043–1077 | One instance, one vault | Exactly one root per instance; no native cross-vault queries. |
| 29 | 1078–1127 | Operational files | `.vaultdb/{index,cache,logs,locks,transactions}` or outside vault; clearly identifiable & removable; user-authored files are not VaultDB's. |
| 30 | 1128–1163 | Revision history | Independent infrastructure (Git candidate); optional; separate from disposable indexes. |

## Part VI — Architecture & planning

| § | Lines | Title | Gist |
|---|---|---|---|
| 31 | 1164–1212 | Architectural overview | ASCII diagram (L1168–1205): clients → APIs/MCP/SDK → VaultDB → derived indexes → vault ← Obsidian/editors. |
| 32 | 1213–1243 | Implementation considerations | List of deliberately open decisions (L1217–1234). Prefer integration over reinvention. |
| 33 | 1244–1289 | Empirical investigations | 9 experiment areas (33.1–33.9). |
| 33.1 | 1250–1253 | Structured querying | Heterogeneous YAML in candidate engines. |
| 33.2 | 1254–1257 | Contextual conversion | Deterministic text → number/date/quantity. |
| 33.3 | 1258–1261 | Lossless modification | Round-trip YAML/Markdown edits. |
| 33.4 | 1262–1265 | Markdown/Obsidian compat | Headings, tasks, tags, wikilinks, embeds. |
| 33.5 | 1266–1269 | Filesystem locking | Native locking incl. replace-on-save editors. |
| 33.6 | 1270–1273 | Transaction recovery | Interrupted multi-file updates, journals. |
| 33.7 | 1274–1277 | Synchronization | Reconciliation vs Git/Syncthing/Obsidian/editors. |
| 33.8 | 1278–1281 | Full-text search | Engine evaluation criteria. |
| 33.9 | 1282–1289 | Agentic access | MCP granularity via real agent workflows. |
| 34 | 1290–1321 | Minimum usable implementation | 15-item MVP list (L1296–1310) to support Wherzdat. |
| 35 | 1322–1340 | Non-goals | 10 things VaultDB is not (L1326–1335). |
| 36 | 1341–1396 | Architectural acceptance tests | 10 tests (36.1–36.10). |
| 36.1 | 1345–1350 | Independence | Vault usable with VaultDB stopped. |
| 36.2 | 1351–1356 | Reconstruction | Delete indexes → rebuilt on restart. |
| 36.3 | 1357–1362 | Portability | Copy vault elsewhere → reindex works. |
| 36.4 | 1363–1368 | Schema evolution | New property queryable without migration. |
| 36.5 | 1369–1372 | External modification | External edits eventually reflected. |
| 36.6 | 1373–1378 | Conflict safety | No silent overwrite. |
| 36.7 | 1379–1384 | Transaction recovery | Interrupted txn never treated as success. |
| 36.8 | 1385–1388 | Extensibility | Domain interpretation without changing docs. |
| 36.9 | 1389–1392 | Application independence | Wherzdat needs don't specialize VaultDB. |
| 36.10 | 1393–1396 | Agent independence | Vault need not be built for a specific agent. |
| 37 | 1397–1433 | Guiding principles | 32 numbered principles (L1401–1432) — the best one-page summary. |
| 38 | 1434–1456 | Closing perspective | "VaultDB supplies the machinery. The vault retains the information." |

## Embedded examples (quick jump)

| Lines | What |
|---|---|
| 82–107 | Wherzdat `inventory-item` document (frontmatter + body) |
| 183–187 | Same filename in two dirs = two identities |
| 231–234 | `collections:` list |
| 258, 285–291 | New property; resistance late-typing variants |
| 428–440 | Image annotation document with `source` / `source_hash` |
| 468 | Link as frontmatter property `location: "[[Drawer B03]]"` |
| 518–534 | Illustrative SQL queries incl. `AS_RESISTANCE()` |
| 540–549 | Virtual relations table |
| 667–668 | Conflict copy filename pattern |
| 865–869 | `Scripts_VaultDB/` layout |
| 942–972 | `AGENTS/` dir + agent-instructions document |
| 1012–1022 | Authz layering diagram |
| 1051–1061 | Multiple instances / ports |
| 1098–1110 | `.vaultdb/` operational directory layout |
| 1168–1205 | Architecture diagram |
