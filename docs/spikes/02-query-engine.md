# Spike 2: SQLite vs DuckDB as the query engine

Date: 2026-12-13. Status: **concluded**; decision logged as **D2** in `BLUEPRINT_REQUIREMENTS.md` §6.
Addresses: tech-stack risk #2 (`CHOOSING-TECH-STACK.md` §5.1, §7), blueprint §9.2, §15, §16, §23, §33.1, constraints C4, C27.

## Question

Which embedded engine should hold VaultDB's derived index and answer queries:
SQLite or DuckDB? And can a dialect with dynamically discovered properties and
late typing sit cleanly on top of either?

## What was built (`tools/query-lab`)

- **A VaultDB SQL front end** (`rewrite.rs`, built on `sqlparser-rs`). Users write
  queries as if every property were a column (`WHERE category = 'adapters'`). The
  rewriter:
  - turns property identifiers into JSON lookups (`props ->> '$."category"'`);
  - leaves system columns (`path`, `folder`, `basename`, `size`, `mtime`,
    `fm_status`) and SELECT aliases alone;
  - applies **implicit late typing** where the context is unambiguous:
    - comparison with a number, arithmetic, `BETWEEN`/`IN` with numbers, or
      `SUM`/`AVG` → `as_number(...)`;
    - comparison with `TRUE`/`FALSE` → `as_bool(...)`;
  - passes properties to `contains`/`kind`/`get` as JSON fragments, so lists and
    strings stay distinct;
  - accepts only a single `SELECT`.
- **Conversion functions in Rust, registered in both engines**:
  - `as_number`, `as_bool`;
  - `as_date` (refuses ambiguous `01/02/2024`);
  - `as_resistance` (`4k7`, `4R7`, `1 kΩ`, `1000 ohms`, …);
  - `contains`, `get`, `kind` (`missing` / `null` / `text` / `list` / `map`);
  - `link_text` (wikilink → note name).
- **Storage, identical in both engines**:
  - `documents` (system columns plus `props` JSON, every scalar kept as a string);
  - `property_rows` (one row per property and per list item, keyed by integer document id);
  - a `properties` view that adds `path` back.
- **The rewritten SQL is the same text for both engines**: both support `->` and `->>`.
- **Corpora:**
  - your real vault copy (777 notes; it still carries spike 1's random edits);
  - the frontmatter fixture vault;
  - generated Wherzdat-like inventories of 1k, 10k and 100k notes, with deliberately
    messy values: `quantity: two`, `~3`, quoted numbers, three date formats, eight
    resistance notations, null vs missing vs text locations, scalar vs list tags,
    nested maps, case-variant `type` values.
- **A 19-query suite**: the blueprint §15 and §26 examples, plus late-typing,
  list, nested-map, join, discovery and date queries.

## Correctness

- **Cross-engine agreement.** The two engines run the same rewritten SQL and their
  results are compared. **All 19 queries agree** on the 1k and 10k inventories, the
  real vault and the fixtures.
- **Late typing works as intended.** `quantity >= 10` counts only numeric
  quantities. `two` and `~3` are excluded from numeric comparisons, and a query can
  list them (`quantity IS NOT NULL AND as_number(quantity) IS NULL`). `kind()` tells
  apart missing (76), null (41) and text (783). Dates in three formats normalize;
  100 unparseable ones are countable. The join through `[[wikilinks]]` reaches
  `room` on the location notes.
- **One engine difference found.** DuckDB types `props -> '$.x'` as `JSON`, so
  `coalesce(fragment, '')` failed (`''` is not valid JSON). SQLite has no JSON type.
  Fixed by casting to `VARCHAR`. Expect more of these if both engines were supported.

## Performance

Generated inventory; release build on a 12-core Linux machine. Same schema in both
engines (integer document ids, indexes created after bulk load in SQLite).
"SQLite+JSONB" stores `props` as binary JSONB instead of JSON text.

### Index maintenance

| | 1k docs | 10k docs | 100k docs |
|---|---|---|---|
| Read + parse Markdown (shared) | 26 ms | 219 ms | 2.2 s |
| **Bulk load** SQLite / DuckDB | 44 / 99 ms | 201 / 260 ms | 1.8 / 1.6 s |
| **DB size** SQLite / DuckDB | 0.9 / 1.3 MB | 8.8 / 2.9 MB | 91 (88 JSONB) / 21 MB |
| **Single-doc update, p50** SQLite / DuckDB | 0.12 / 10.4 ms | 0.12 / 10.7 ms | 0.13 / 10.8 ms |
| **Single-doc update, p99** SQLite / DuckDB | 12 / 17 ms | 21 / 21 ms | 27 / 34 ms |
| **Batched update (100 docs), per doc** SQLite / DuckDB | 0.04 / 6.5 ms | 0.26 / 6.6 ms | 0.45 / 6.8 ms |

Updates are the file watcher's daily work. SQLite is **~80× faster per document**,
and batching doesn't help DuckDB: the cost is its per-row point lookups and deletes
in columnar storage. For example, reindexing after a `git checkout` that touches
10,000 notes would take about 4.5 s on SQLite and about 68 s on DuckDB.

### Queries (median of 5, ms)

| Query | 1k SQLite / DuckDB | 10k SQLite / DuckDB | 100k SQLite / SQLite+JSONB / DuckDB |
|---|---|---|---|
| bp15a filter (blueprint §15) | 0.9 / 2.6 | 7.9 / 7.3 | 76 / 47 / 57 |
| bp15b sum by location | 1.9 / 3.3 | 17.8 / 11.7 | 190 / 129 / 78 |
| bp15c AS_RESISTANCE | 0.9 / 2.2 | 8.2 / 6.4 | 78 / 48 / 49 |
| bp26 location IS NULL | 0.9 / 2.0 | 7.9 / 5.9 | 81 / 50 / 45 |
| implicit numeric >= | 0.8 / 1.4 | 8.1 / 5.1 | 72 / 42 / 41 |
| list contains | 1.0 / 1.6 | 9.5 / 7.6 | 92 / 65 / 65 |
| dates, mixed formats | 1.4 / 3.2 | 16.5 / 12.0 | 154 / 123 / 106 |
| join via wikilink | 2.1 / 3.4 | 24.6 / 12.0 | 328 / 280 / 85 |
| property discovery (`properties` view) | 2.0 / 4.1 | 20.9 / 11.4 | 304 / 317 / 41 |
| list items via `properties` | 0.8 / 2.7 | 8.7 / 5.2 | 128 / 132 / 18 |

- **Up to ~10k notes** (any realistic personal or small-team vault) both engines
  answer every suite query in **under 25 ms**. SQLite is faster below ~5k notes.
- **At 100k notes**, SQLite with JSONB matches DuckDB on document filters. DuckDB is
  3–8× faster on aggregations and joins over the `property_rows` table (discovery,
  list-item counts, joins). This is the columnar-engine advantage, and it only
  shows at large scale.

### Build and distribution

| | SQLite (rusqlite, bundled) | DuckDB (duckdb-rs, bundled + json) |
|---|---|---|
| Clean release build | 52 s | 508 s |
| Stripped binary | 2.4 MB | 52.8 MB |
| Full-text search | FTS5 compiled in | `fts` extension must be downloaded at runtime (`INSTALL fts`) |
| Custom scalar functions | simple closure API | vectorized `VScalar` trait, `unsafe` vector access, a type per signature |
| NULL into a custom function | function sees NULL | DuckDB returns NULL without calling the function by default |
| Engine versions tested | SQLite 3.55.0 | DuckDB 2.0.1 |

## Findings about the dialect (engine-independent)

1. **The rewriter approach works.** Bare property names, system columns, aliases,
   joins between documents, implicit numeric and boolean typing, and JSON-aware
   functions all fit in under 400 lines (including tests) on `sqlparser-rs`. Unqualified properties are
   refused when two `documents` instances are in scope (an ambiguity error).
2. **Text ordering is a trap.** `ORDER BY quantity` sorts text (`"10" < "9"`). The
   context is not unambiguous, so it isn't converted implicitly; queries need
   `ORDER BY as_number(quantity)`. Worth documenting, or warning about in the MCP
   interface.
3. **Aggregates silently skip failed conversions.** `SUM(quantity)` ignores `two`
   and `~3` (standard SQL NULL semantics). Under C4 ("ambiguous or unsuccessful
   conversions … must not silently produce misleading results") VaultDB should
   report how many values failed to convert in each query, or offer a strict mode.
   **Open design question.**
4. **Result column names need aliases.** An unaliased property in the SELECT list
   currently comes back named `props ->> '$."name"'`. The rewriter should alias it
   to the property name. Small follow-up. *(Done in spike 5: unaliased items the
   rewriter changed are aliased to what was written, e.g. `type`, `SUM(quantity)`.)*
5. **Property names containing quotes or backslashes** are refused for now; they
   need JSON-path escaping.
6. **Discovery wants a summary table.** "Which properties exist, how often, with
   what kinds" is the first thing an agent asks (MCP, §25). A small derived
   `property_stats` table maintained at index time would make it instant on either
   engine.

## Conclusion

**SQLite.** Its strengths line up with VaultDB's workload:

- **Writes.** It is ~80× faster on per-document updates, which is the file
  watcher's main job (§22).
- **Transactional coherence.** The structured index and FTS5 can share one
  transaction and one generation (R8, §23).
- **Distribution.** Small, fast to build, and works offline (§28, R20).
- **Query speed at realistic scale.** With JSONB storage it matches DuckDB on
  document queries even at 100k notes.

DuckDB's advantage is analytical queries over large vaults (100k+ notes). That's not
VaultDB's core workload, and summary tables can cover the cases that matter
(discovery). If heavy analytics are ever needed, an optional DuckDB analytics
mode could read the SQLite index, but that isn't worth its cost now.

**Decision (logged as D2):**

- The derived index is SQLite (bundled `rusqlite`), with properties stored as
  JSONB, one row per property and list item, and FTS5 for text.
- Queries use a VaultDB SQL dialect rewritten with `sqlparser-rs`. The dialect
  supports implicit late typing in unambiguous contexts and conversion functions
  implemented in Rust.
- The engine stays behind an internal interface.

## Reproduce

    cargo build --release -p query-lab --features duckdb      # ~8.5 min (DuckDB C++)
    B=./target/release/query-lab
    $B generate /tmp/inv100000 --docs 100000 --seed 1
    $B suite /tmp/inv100000                                    # both engines, compare
    $B bench /tmp/inv100000 --updates 300 --db-dir /tmp/qlb
    QL_SQLITE_JSONB=1 $B bench /tmp/inv100000 --updates 300 --db-dir /tmp/qlb
