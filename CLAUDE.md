# VaultDB

Filesystem-native, Markdown-backed database service over an Obsidian-compatible vault.
Core principle: **the vault is the database; everything else is derived infrastructure.**

Project status: version 1.1.0 released (D43; additions only within 1.x, D30); MVP slice built: index, query, search, verified writes, watcher, `vaultdb serve` (MCP + JSON API). The proposed stack is a Rust core
(`docs/CHOOSING-TECH-STACK.md`); see open decisions in `docs/BLUEPRINT_REQUIREMENTS.md` §5.

## Design documents

`docs/BLUEPRINT.md` is the authoritative design document (~1,450 lines). Do not read
it whole by default. Use the indexes to find the relevant section, then read only
that line range:

- `docs/BLUEPRINT_INDEX.md`: section map with line ranges, gists and example locations.
- `docs/BLUEPRINT_TOPICS.md`: concept/keyword → section lookup.
- `docs/BLUEPRINT_REQUIREMENTS.md`: hard constraints (C1–C28), MVP list,
  acceptance tests, non-goals, open decisions, and the **decision log**.

Tech-stack analysis and proposal: `docs/CHOOSING-TECH-STACK.md` (requirements R1–R22,
per-ecosystem comparison, proposed Rust-core stack, first spikes).

Spike reports (experiments that de-risk decisions): `docs/spikes/NN-*.md`.

Cite the blueprint by section number (e.g. "§18.3"). Line numbers are hints that drift.

## Keeping the indexes in sync

When `docs/BLUEPRINT.md` changes, update the three index files in the same change:
regenerate line ranges with `grep -n '^#' docs/BLUEPRINT.md`, adjust gists/topics,
and bump the "Indexed against" note in `BLUEPRINT_INDEX.md`.

When an open implementation decision is made, add a row to the decision log in
`docs/BLUEPRINT_REQUIREMENTS.md` §6.

## Non-negotiables when designing or coding

Check proposals against `BLUEPRINT_REQUIREMENTS.md` §1. Most often relevant:

- Vault files are authoritative. Indexes/DBs are disposable and rebuildable (C1).
- Document identity = vault-relative path. Content hash = revision only (C3).
- No mandatory schema. Properties discovered dynamically, typed at query time (C27, C4).
- Writes are targeted and lossless: preserve YAML comments, ordering and formatting (C9).
- Optimistic concurrency: verify revision before writing. Never silently overwrite.
  Never report a failed write as success (C12, C14).
- Stay domain-agnostic. Wherzdat is a driver, not the target (C2).
- MCP uses the same engine as every other interface (C19).
- Development is empirical and incremental (§1, P32). Prefer integrating existing
  libraries over reinventing them (§32).

## Code layout and commands

Cargo workspace (Rust 2024 edition, MSRV 1.91):

- `crates/vaultdb-frontmatter/`: lossless frontmatter parsing and self-verifying
  surgical edits (spike 1).
- `crates/vaultdb-core/`: vault scan, blake3 revisions, note parsing
  (properties, sections, links, tags, tasks with line numbers), link resolution,
  self-checking body edits (`src/body.rs`), link rewriting for moves
  (`src/relink.rs`).
- `crates/vaultdb-index/`: the disposable SQLite index in `<vault>/.vaultdb/`
  (D6): incremental sync (writes and the watcher sync just the paths they
  touched, `sync_paths`, D35), VaultDB SQL (ported from query-lab) with
  placeholder values (`src/sql/params.rs`, D26), full-text search (ported
  from fts-lab), the change log with cursors (`src/changes.rs`, D31). A
  rebuild is built beside the live index and copied in (D27). Relations are listed in `src/sql/rewrite.rs` `RELATIONS`
  and must match the views in `src/schema.rs`; bump `schema::VERSION` when
  either changes.
- `crates/vaultdb-write/`: verified single-file writes (D4 verify-exchange),
  no-replace creation, conflict copies (each noted for the call that made it,
  `src/copies.rs`, D36), the vault write lock, multi-file
  transactions with crash recovery (`src/txn.rs`, spike 4).
- `crates/vaultdb-engine/`: the one API over index and writes that every
  interface uses (C19, D8); path checks for writes live here; moves and
  deletes in `src/relocate.rs`; attachments (exact paths, type checks,
  embed, replace) in `src/attach.rs`; several changes as one transaction
  in `src/batch.rs` (D28); files as bytes and scaled images
  (cached in `.vaultdb/thumbs/`, D22) in `src/media.rs`.
- `crates/vaultdb-server/`: `vaultdb serve`: MCP (stdio or HTTP `/mcp`) and the
  JSON API (`POST /api/<operation>`), both over `src/ops.rs`, and
  `GET`/`PUT /files/<path>` (streamed bytes, ranges, scaled images, uploads
  staged in `.vaultdb/uploads/`; `src/files.rs`, D23), resumable tus uploads
  at `/uploads` (`src/tus.rs`, D24), signed links to files for browsers
  (`src/links.rs`, key in `.vaultdb/link.key`, D25); the file watcher
  (`src/watch.rs`) keeps the index current (D9). HTTP requires the bearer
  token in `<vault>/.vaultdb/server.token` (`src/auth.rs`, D11).
- `crates/vaultdb-cli/`: the `vaultdb` binary: `index`, `query`, `changes`, `search`, `info`,
  `grep`, `read`, `create`, `set`, `unset`, `append`, `remove-item`, `rename-prop`,
  `edit`, `task`, `mv`, `rm`, `batch`, `attach`, `write`, `serve` (`-C <vault>`, `--format json`; exit code 3 = conflict).
- `tools/`: experiment tools that are kept. Each tool has a README.
  - `tools/fm-lab`: randomized frontmatter-edit torture, plus `oracle.py`
    cross-check with ruamel.yaml (spike 1).
  - `tools/query-lab`: VaultDB SQL rewriter, SQLite vs DuckDB comparison and
    benchmarks (spike 2). DuckDB is behind `--features duckdb` because its C++
    build takes ~8.5 minutes; default builds and `cargo test` use SQLite only.
  - `tools/fts-lab`: full-text search, SQLite FTS5 (incl. a custom Rust
    tokenizer) vs Tantivy: judged-query evaluation and benchmarks (spike 3).
  - `tools/write-lab`: how editors save, `flock` semantics, verified-write
    strategies raced against external writers, multi-file transaction crash
    recovery, hashing cost (spike 4). Linux only. Run editor experiments outside
    `/tmp` (vim skips its backup-rename save there).
  - `tools/mcp-lab`: VaultDB over MCP with `rmcp` (stdio and streamable HTTP)
    plus a plain JSON API, all on one engine core; `client_check.py` drives it
    with the official Python SDK (spike 5). Superseded by `vaultdb-server`.
  - `tools/tus-check`: VaultDB's tus uploads driven by the official tus
    clients (tuspy, tus-js-client): interrupt, resume, commit (D24).
  - `query-lab` and `write-lab` also build as libraries, so later spikes reuse
    the engine and the verified writes instead of copying them.
- `tests/fixtures/`: committed fixture vaults with hard cases. Tests copy them
  to a temp folder before indexing, so no `.vaultdb/` is written into them.

Commands: `cargo test`, `cargo clippy --all-targets`, `cargo fmt`.
Packages: `./quickstart.sh deb|rpm` (cargo-deb / cargo-generate-rpm, metadata in
`crates/vaultdb-cli/Cargo.toml`, `dist` profile). Releasing: bump `crates/*` and
`Cargo.lock` together, add the version's section to `CHANGELOG.md`, then push a
`vX.Y.Z` tag; `.github/workflows/release.yml` builds, install-tests and publishes
the `.deb`/`.rpm` (D43).
Python helpers run with `uv run --no-project --with <deps> python -I <script>`.

`__test_vault/` is a local copy of a real Obsidian vault (git-ignored, never committed).
Use it freely for experiments, including destructive ones, but final tests must use
committed fixtures only.
