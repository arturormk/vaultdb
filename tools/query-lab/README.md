# query-lab

Spike 2: SQLite vs DuckDB as VaultDB's query engine, and a first VaultDB SQL dialect.
Results and conclusion: `docs/spikes/02-query-engine.md`.

    cargo build --release -p query-lab                    # SQLite only (fast)
    cargo build --release -p query-lab --features duckdb  # + DuckDB (~8.5 min C++ build)
    B=./target/release/query-lab

    $B generate <dir> --docs N [--seed S]   # messy Wherzdat-like inventory vault
    $B sql <vault> "<query>"                # rewritten SQL + results from each engine
    $B suite <vault>                        # 19 queries on every engine; engines must agree
    $B bench <vault> [--updates N] [--db-dir DIR]
                                            # load, size, single/batched updates, query latency

`QL_SQLITE_JSONB=1` stores properties as SQLite JSONB instead of JSON text.

## The dialect in one example

    SELECT name, location, quantity FROM documents
    WHERE type = 'inventory-item' AND quantity > 1 AND contains(tags, 'usb-c')

becomes, for both engines,

    SELECT props ->> '$."name"', props ->> '$."location"', props ->> '$."quantity"' FROM documents
    WHERE props ->> '$."type"' = 'inventory-item' AND as_number(props ->> '$."quantity"') > 1
      AND contains(props -> '$."tags"', 'usb-c')

Relations:
- `documents`: `path`, `folder`, `basename`, `size`, `mtime`, `fm_status`, `props`, plus
  every property as a virtual column.
- `properties`: `path`, `key`, `idx` (NULL for the property itself, the position for
  list items), `value`, `kind`.

Functions: `as_number`, `as_bool`, `as_date`, `as_resistance(x, 'ohm'|'kohm'|'Mohm')`,
`contains(list, item)`, `get(map, key)`, `kind(x)` (`missing`/`null`/`text`/`list`/`map`),
`link_text(wikilink)`.

## Layout

The crate is also a library (`src/lib.rs`), used by `mcp-lab`.

- `rewrite.rs`: VaultDB SQL → engine SQL (`sqlparser-rs`).
- `funcs.rs`: the conversion functions (pure Rust, unit-tested).
- `engines.rs`: SQLite and DuckDB backends behind one `Engine` trait.
- `vault.rs`: reading a vault into rows, plus the inventory generator.
- `tests/suite.rs`: runs the suite on the fixture vault and a generated inventory.
