# BLUEPRINT.md — Topic index

Concept / keyword → where it is discussed in [`BLUEPRINT.md`](BLUEPRINT.md).
Primary section in **bold**; others are secondary mentions. `P#` = principle number in §37.
See [`BLUEPRINT_INDEX.md`](BLUEPRINT_INDEX.md) for line ranges of each section.

## Core concepts

| Topic | Sections |
|---|---|
| Vault is authoritative / "vault is the database" | **§2**, **§6**, §16, §36.1–36.3, P1, P2, P15, §38 |
| Obsidian (compatibility without dependency) | §2, §3, §8.2, §14, §19, §21, §22, §36.1, P3 |
| Document identity (path) | **§7**, §28, P4 |
| Revision / content hash | **§7**, §12, §13, **§18.1**, §19, §20, §22, P5 |
| Document continuity (moves) | §7, §22 |
| Application-level IDs (inventory no., QR) | §7 |
| Directories as information | **§8.1**, §7, §22, P6 |
| Tags | **§8.2**, §10, §25, P7 |
| Collections (`collections:` property) | **§8.3**, §25, §26, P7 |
| Frontmatter / YAML properties | **§9**, §9.1, §17, §33.1, §36.4, P8 |
| Absent vs empty vs null vs failed | **§9.1** |
| Late / contextual typing, conversions | **§9.2**, §15, §24, §33.2, §36.8, P9 |
| Schemas (optional, app-level) | **§9.3**, §35, §36.4 |
| Markdown structure (sections, tasks, tables…) | **§10**, §15, §17, §33.4, P10 |
| Source locations of elements | §10, §11 |
| Full-text search | **§11**, §16, §33.8, P11 |
| Semantic / embedding search | §2, §11, §16, §25, §29 |
| Attachments / non-Markdown files | **§12**, §6, §15, P12 |
| File-format metadata (EXIF, PDF, audio/video) | **§12** |
| Unwrapping / annotations (`source`, `source_hash`) | **§13**, P13 |
| Links, wikilinks, embeds, backlinks | **§14**, §10, §25, P14 |
| Resolved / unresolved / ambiguous links | **§14** |
| Referential integrity (not imposed) | §14 |
| Graph queries | §2, §14, §16, §34 |

## Query & engine

| Topic | Sections |
|---|---|
| Query language (SQL-like, undecided) | **§15**, §32 |
| Virtual relations (`files`, `documents`, `sections`, `tasks`, `links`, `attachments`, `conflicts`, `directories`) | **§15** |
| Internal engines: DuckDB, SQLite, FTS, vector, graph | **§16**, §32, §33.1, §33.8 |
| Index rebuildability | **§16**, §29, §36.2, §36.3, P15 |
| Index generations / freshness metadata | **§23** |
| Consistency policies (max age, refresh-before-query) | **§23** |
| Eventual vs read-your-writes consistency | **§23**, P23 |

## Writes & concurrency

| Topic | Sections |
|---|---|
| Document modification API (create/update/move/delete) | **§17**, §25, §34 |
| Lossless / round-trip editing | **§17**, §33.3 |
| External editors as participants | **§18**, §22, §36.5, P16 |
| Optimistic concurrency | **§18**, P17 |
| Textual vs structural changes; merging | **§18.2** |
| Bounded retries | §18.2, §22 |
| Conflict copies (`*.conflict.<ts>.md`) | **§18.3**, §15 (`conflicts` relation), §25, §36.6 |
| OS file locking (advisory vs mandatory) | **§19**, §33.5, P18 |
| Replace-on-save editors | §19, §33.5 |
| Deadlock avoidance (lock ordering) | §19 |
| Transactions & journal | **§20**, §29, §33.6, §36.7, P20–P22 |
| Write serialization | §20, P20 |
| Cooperative locking protocol (vault-wide lock) | **§21** |
| Sync tools (Git, Syncthing, Obsidian Sync) | **§22**, §19, §29, §33.7 |
| Change detection (notify, scans, mtime/size/hash) | **§22**, §33.7 |
| Population changes / stale query dependencies | **§22** |

## Extensibility, agents, interfaces

| Topic | Sections |
|---|---|
| Scripts / extensions (`Scripts_VaultDB/`) | **§24**, §27, §36.8, P24, P25 |
| Trust for executable extensions | **§24**, §27, P25 |
| MCP interface | **§25**, §2, §31, §33.9, §34, P26 |
| Agent instructions (`AGENTS/`, `.agents/`) | **§26**, P27 |
| Hidden directories (don't blanket-exclude) | §26 |
| Programmatic API / SDK / network protocol | §31, §32, §34 |

## Operations, security, deployment

| Topic | Sections |
|---|---|
| Security & trust boundaries | **§27**, P28 |
| Path escape / symlink policy | §27 |
| Network exposure (localhost default) | §27 |
| Authorization (belongs to apps) | **§27**, §35, P28 |
| One instance = one vault | **§28**, P29 |
| Cross-vault federation (out of scope) | §28 |
| Operational files (`.vaultdb/`) | **§29**, §27, P30 |
| Indexes inside vs outside the vault | §29 |
| Revision history (Git) | **§30**, §35, P31 |

## Planning

| Topic | Sections |
|---|---|
| Wherzdat (first client) | **§4**, §27, §34, §36.9 |
| Application domains | §5 |
| Open implementation decisions | **§32** |
| Experiments to run | **§33** |
| MVP scope | **§34** |
| Non-goals | **§35** |
| Acceptance tests | **§36** |
| Principles summary | **§37** |
