# VaultDB

Filesystem-native, Markdown-backed database service over an Obsidian-compatible vault.
Core principle: **the vault is the database; everything else is derived infrastructure.**

Project status: early design. No implementation language or engine chosen yet
(see open decisions in `docs/BLUEPRINT_REQUIREMENTS.md` §5).

## Design documents

`docs/BLUEPRINT.md` is the authoritative design document (~1,450 lines). Do not read
it whole by default. Use the indexes to find the relevant section, then read only
that line range:

- `docs/BLUEPRINT_INDEX.md`: section map with line ranges, gists and example locations.
- `docs/BLUEPRINT_TOPICS.md`: concept/keyword → section lookup.
- `docs/BLUEPRINT_REQUIREMENTS.md`: hard constraints (C1–C28), MVP list,
  acceptance tests, non-goals, open decisions, and the **decision log**.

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
