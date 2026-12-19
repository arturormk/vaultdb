# Contributing

VaultDB is at a release candidate (1.1.0-rc1). Issues and pull requests are
welcome; for anything larger than a fix, open an issue to discuss it first.

Security problems go through [SECURITY.md](SECURITY.md), never a public
issue.

## Before you start

- The vault is the database. Indexes are disposable, writes are targeted,
  lossless and checked against the note's revision. The hard constraints are
  in [docs/BLUEPRINT_REQUIREMENTS.md](docs/BLUEPRINT_REQUIREMENTS.md) §1;
  check a proposal against them.
- [docs/BLUEPRINT.md](docs/BLUEPRINT.md) is the design. It is long: find the
  section with [BLUEPRINT_INDEX.md](docs/BLUEPRINT_INDEX.md) or
  [BLUEPRINT_TOPICS.md](docs/BLUEPRINT_TOPICS.md). When it changes, update
  both indexes in the same change.
- Decisions made while building are logged in
  [docs/BLUEPRINT_REQUIREMENTS.md](docs/BLUEPRINT_REQUIREMENTS.md) §6. A
  change that makes or reverses a decision adds a row there.
- Within 1.x the JSON API, MCP tools and query relations change only by
  additions (decision D30, and *Compatibility* in
  [docs/JSON-API.md](docs/JSON-API.md#compatibility)).

## Development

Rust 1.91 or later, on Linux:

```sh
cargo fmt
cargo clippy --all-targets
cargo test
```

A pull request should pass all three and add tests for new behaviour.

- Tests use the committed fixture vaults in `tests/fixtures/`, always on a
  temporary copy. Add hard cases there; never commit notes from a real vault.
- `__test_vault/` is git-ignored: put a copy of a real vault there for local
  experiments, including destructive ones. Nothing in it is committed, and
  final tests must not depend on it. Likewise
  `tools/fts-lab/queries/test-vault.tsv`, judged queries for such a vault, is
  kept locally only.
- The Python helpers in `tools/` run with
  `uv run --no-project --with <deps> python -I <script>`.
- DuckDB in `tools/query-lab` is behind `--features duckdb` (a long C++
  build); the default build and `cargo test` use SQLite only.

## Licence

VaultDB is dual-licensed under [MIT](LICENSE-MIT) or
[Apache-2.0](LICENSE-APACHE), at your option. Unless you explicitly state
otherwise, any contribution intentionally submitted for inclusion by you, as
defined in the Apache-2.0 license, shall be dual licensed as above, without
any additional terms or conditions.
