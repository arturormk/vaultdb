# fts-lab

Full-text search experiments for VaultDB (spike 3, `docs/spikes/03-full-text-search.md`).
Compares SQLite FTS5 (three tokenizers) with Tantivy on a vault, at the same
granularity and with the same query syntax.

## Engines

| Name | What |
|---|---|
| `plain` | FTS5 `unicode61 remove_diacritics 2`: words, lowercase, accents removed. No stemming. |
| `porter` | FTS5 built-in Porter stemmer (English only) over `unicode61`. |
| `vaultdb` | FTS5 with a custom Rust tokenizer (`src/fts5.rs`, `src/analyzer.rs`): each word is indexed as its folded form plus its English and Spanish Snowball stems (`frostem`) at the same position. A query term `=word` matches only the folded form; ranking uses `("=word" OR "word")` so literal matches score above stem-only matches. |
| `tantivy` | Tantivy 0.27, a separate index. Every text field is indexed twice (English and Spanish stemmer). Property filters run in SQLite and become a set of allowed paths. |

## Index layout

Both backends index two levels:

- **Documents** (title, frontmatter string values, body) for ranking. Their text is
  not stored: the vault file is the content.
- **Sections** (heading to heading, with 1-based line ranges) to locate the best
  passage of each top document and make a snippet.

Searching ranks documents, then finds the best matching section inside each of
the top documents. A multi-word query therefore matches a note even when the words
are in different sections, and every hit still carries a line range.

## Query syntax

```
software curator          both words (AND)
"gauge symmetry"          phrase
humor OR satire           either
-politics                 exclude
prometaphys*              prefix (unstemmed)
```

`--fuzzy` adds typo tolerance: Tantivy's fuzzy terms (distance 1); for FTS5, a term
missing from the index vocabulary is replaced by up to three vocabulary terms within
distance 1 (2 for words of 8+ letters).

## Commands

```sh
cargo build --release -p fts-lab
B=target/release/fts-lab

# Search with every engine (or one with --engine), optionally with a property filter
# (SQL over `d`, the documents table, which has a `props` JSON column).
$B search tests/fixtures/search-vault '"gauge symmetry"'
$B search <vault> chatgpt --engine vaultdb \
   --filter "contains(json_extract(d.props, '\$.topics'), 'Humor')"

# Judged queries: category, query, expected path substrings (| separated; a
# leading ! means "must not be in the top 10"), optional filter.
$B eval tests/fixtures/search-vault tools/fts-lab/queries/fixtures.tsv

# Benchmark: build, on-disk size, single-document update, property-filtered query,
# five query latencies. --replicate N repeats the vault N times (real text at scale).
$B bench <vault> --replicate 10 --dir /some/scratch/dir

# Stemming precision probe (top-10 results lacking the searched word family).
tools/fts-lab/precision.sh <vault>

# How a word is stemmed.
cargo run -q --release -p fts-lab --example stems -- university universe
```

Options: `--exclude PREFIX` skips a vault-relative folder (repeatable); `--limit N`.

Environment variables for experiments:

- `FTS_TANTIVY_WRITER=small`: single-threaded 15 MB Tantivy writer (default: 4 threads, 200 MB).
- `FTS_CONTENTLESS_SECTIONS=1`: FTS5 stores no text at all (no snippets), to measure size.

Judged queries for a private vault can be kept in `queries/test-vault.tsv`, which
is git-ignored (it would reveal what the vault contains); only `queries/fixtures.tsv`
runs in tests.

## Tests

`cargo test -p fts-lab`: unit tests (section splitting, analyzer, query parsing),
an update test (old text disappears, new text, line range, snippet and properties
are found) for every engine, and the judged fixture queries (`tests/eval.rs`):
`vaultdb` and `tantivy` must pass all of them.
