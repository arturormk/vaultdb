# Spike 3: Full-text search, SQLite FTS5 vs Tantivy

Date: 2026-12-13. Status: **concluded**; decision logged as **D3** in `BLUEPRINT_REQUIREMENTS.md` §6.
Addresses: tech-stack spike #4 and §5.2 (`CHOOSING-TECH-STACK.md`), requirements R7, R8;
blueprint §11, §23, §33.8; constraint C1.

## Question

Should VaultDB's text search live inside the SQLite index (FTS5), or in a separate
Tantivy index? The tech-stack proposal expected FTS5 to win on coherence (one
transaction with the structured index) and Tantivy to win on multilingual
stemming, fuzzy matching and relevance. This spike measures both claims on a real
English/Spanish vault.

## What was built (`tools/fts-lab`)

- **Four engines behind one search interface**, with one query syntax (AND, phrases,
  `OR`, `-exclusion`, `prefix*`):
  - `plain`: FTS5 `unicode61 remove_diacritics 2` (no stemming);
  - `porter`: FTS5's built-in Porter stemmer (English only);
  - `vaultdb`: FTS5 with a **custom tokenizer written in Rust**, registered through
    the FTS5 C API (about 130 lines including the FFI glue). Each word is indexed as its folded form
    (lowercase, accents removed) plus its English and Spanish Snowball stems, all at
    the same position ("colocated" tokens), so one index serves a multilingual vault
    without knowing each note's language;
  - `tantivy`: Tantivy 0.27 with every text field indexed twice (English and Spanish
    stemmers), as Tantivy allows one analyzer per field.
- **Two-level index**, the same in both backends:
  - documents (title, the text of frontmatter string values, body) for ranking;
  - sections (heading to heading, with 1-based line ranges) to locate the best
    passage of each top document and build its snippet.
- **Property filters combined with text search.** In FTS5 this is one SQL query
  joining the documents table. With Tantivy, the filter runs in SQLite and becomes a
  set of allowed paths.
- **Typo tolerance**: Tantivy's fuzzy terms; for FTS5, terms missing from the index
  vocabulary (`fts5vocab`) are replaced by close vocabulary terms (edit distance 1,
  or 2 for long words).
- **Evaluation**: judged queries (expected notes in the top 10, and notes that must
  *not* appear), a stemming-precision probe, and a benchmark (build, size,
  single-document update, filtered and plain query latency). The real vault can be
  replicated N times to measure scale with real text.

Test material:

- **Real vault** (`__test_vault/Notes`, 769 notes, 13.6 MB of text, 12,271 sections).
  Mostly English essays, plus about 20 Spanish notes (a car-repair note, a tender
  proposal, API notes). A copied Python virtualenv folder was excluded.
- **Committed fixture vault** (`tests/fixtures/search-vault`, 8 notes in both
  languages) with 24 judged queries, run by `cargo test`.

## Findings that changed the design

These came up during the spike and apply whichever engine is chosen.

1. **Index whole documents, not only sections.** With sections alone, a query whose
   words fall in different sections of the same note (a client's name and the
   subject of the work) finds nothing in any engine. Ranking documents and then locating the best section
   inside each top document fixed this and also improved ranking: the target note
   rose to rank 1 in nearly every judged query.
2. **Index the title and frontmatter text.** Titles carry much of a note's meaning,
   and the blueprint's own example ("documents… whose descriptions mention Raspberry
   Pi", §11) is text inside a property. Both are indexed as weighted fields
   (title 10, properties 3, body 1).
3. **Stemmer choice matters more than engine choice.** The older Snowball English
   (`rust-stemmers`, and FTS5's original Porter) merges unrelated words:
   `university`/`universe` → `univers`, `organization`/`organs` → `organ`,
   `news` → `new`. Current Snowball (`frostem`, also used by Tantivy) keeps
   `universiti` and `organiz` apart. The custom tokenizer uses `frostem`.
4. **Rank literal matches above stem-only matches.** Even good stemmers merge some
   words (`relativity`/`relation` → `relat`). The custom tokenizer accepts a query
   marker (`=word`) that matches only the unstemmed form, and each term is searched
   as `("=word" OR "word")`, so notes containing the exact word score on both
   phrases. Tantivy gets a similar effect by accident: the Spanish stemmer leaves
   most English words unchanged, so literal matches score in two fields.
5. **The vault is the content.** Document-level text does not need to be stored in
   the index (FTS5 contentless tables with `contentless_delete=1`; unstored Tantivy
   fields). This cut the index by about 30%. Storing no text at all (snippets
   rebuilt in Rust from the file and the line range) cuts it further; see below.
6. **Stems are versioned data.** `frostem` tracks Snowball `main`, and its version
   encodes the algorithm date. The index must record the stemmer version and be
   rebuilt when it changes. This is cheap, since the index is disposable (C1).

## Relevance

Judged queries on the real vault (25 queries: exact, phrase, English and Spanish
stemming, accents, prefix, typo, property filter; pass = expected note in the top
10 distinct notes):

| | plain | porter | vaultdb | tantivy |
|---|---|---|---|---|
| Passed | 18/25 | 22/25 | **25/25** | **25/25** |
| Failures | 7 stemming | prefix (stemmed before matching), 2 typos (vocabulary only holds stems) | — | — |

Stemming precision: top-10 results that do not contain the searched word family at
all (lower is better):

| Query | plain | porter | vaultdb | tantivy |
|---|---|---|---|---|
| university | 0/10 | 8/10 | 0/10 | 0/10 |
| organs | 0/3 | 10/10 | 1/9 | 0/7 |
| news | 0/10 | 7/10 | 0/10 | 0/10 |
| relativity | 0/10 | 1/10 | 0/10 | 2/10 |
| general | 0/10 | 4/10 | 0/10 | 0/10 |
| policies | 0/10 | 0/10 | 0/10 | 0/10 |

On the committed fixture vault (24 queries), `vaultdb` and `tantivy` pass all of
them; `plain` 19 and `porter` 21. The custom FTS5 tokenizer and Tantivy are
equivalent on relevance: same pass rate, ranks within one or two places. The rest of
the decision rests on integration and cost.

## Performance

Linux, 12 cores, release build, on-disk indexes (SQLite in WAL mode). "×10" repeats
the real vault ten times under different folders (7,690 notes, 122,710 sections,
135.5 MB of text). Queries, in order: `software`, `"gauge symmetry"`,
`language model training`, `prometaphys*`, `humor OR satire -politics`; median of 21 runs.
Update = replace one note with 30 sections (properties, text and sections).

| ×10 | build | size | update p50 / p95 | filtered query | query p50 (ms) |
|---|---|---|---|---|---|
| FTS5 plain | 9.8 s | 324 MB | 2.7 / 30 ms | 14 ms | 8.9 · 4.6 · 12.1 · 4.6 · 1.1 |
| FTS5 porter | 10.0 s | 315 MB | 2.8 / 31 ms | 15 ms | 9.2 · 4.2 · 14.9 · *0.09 (finds nothing)* · 1.2 |
| **FTS5 vaultdb** | 21.1 s | 391 MB | **5.1 / 41 ms** | 25 ms | 20.8 · 10.5 · 29.2 · 7.4 · 2.6 |
| Tantivy (4 threads, 200 MB writer) | 11.9 s | 289 MB | 221 / 282 ms | 16 ms | 4.5 · 7.7 · 8.3 · 10.0 · 3.8 |
| Tantivy (1 thread, 15 MB writer) | 63.7 s | 278 MB | 137 / 185 ms | 14 ms | 2.9 · 10.6 · 7.3 · 9.3 · 3.2 |

At the real vault's size (×1, 769 notes) every engine answers every query in 1–7 ms;
`vaultdb` updates take 4.6 ms (p50) and Tantivy's 80–180 ms.

- **Updates.** A Tantivy change is only visible after a commit, which writes a new
  segment and syncs it to disk: 80–250 ms per note whatever the settings. In
  practice Tantivy commits are batched (every second, say), which makes new text
  searchable only later and moves the change out of the SQLite transaction. FTS5
  updates are a few milliseconds, inside the same transaction as the properties.
- **Queries.** Tantivy is 2–4× faster on frequent terms at ×10. Both are well under
  the 50 ms a person notices.
- **Typo correction.** About 20 ms in both (FTS5 scans the in-memory vocabulary).
- **Size.** The index is 2.1× (Tantivy) to 2.9× (FTS5 vaultdb) the vault's text,
  mostly because section text is stored for snippets. Storing no text at all
  (`FTS_CONTENTLESS_SECTIONS=1`) brings FTS5 vaultdb to **226 MB (1.7×)** with the
  same query speed; updates rise to 24 ms because contentless deletes cost more, and
  snippets must be rebuilt from the file.
- **Build.** The custom tokenizer builds about 2× slower than the built-in ones (two
  stemmers per word, with a per-word cache); 21 s for 135 MB of text, run once.

### Build and distribution

| | SQLite FTS5 | Tantivy |
|---|---|---|
| Extra crates | 0 (already in the stack) | 97 not already used by the SQLite stack |
| Minimal binary | 2.6 MB | 10.0 MB |
| Clean build | 52 s (spike 2, with `sqlparser`) | 73 s together with SQLite, so about +20 s |

## Coherence (R8)

- **FTS5:** text, properties and sections change in one SQLite transaction. A
  reader sees either the old note or the new one, never a mix, and one generation
  number describes the whole index. The update test checks that old words
  disappear and new words, line ranges, snippets and properties appear together.
- **Tantivy:** two stores. A crash between the SQLite commit and the Tantivy commit
  leaves them out of step. That is recoverable (store the SQLite generation in the
  Tantivy commit payload and reindex the difference on startup), but it is extra
  machinery, and the delay from batched commits means a query can see new
  properties with old text.

## Other observations

- **Custom FTS5 tokenizers are practical in Rust.** `rusqlite` exposes the FTS5
  structures. The tokenizer is about 130 lines, including the unsafe FFI glue. It
  must be registered on every connection.
- **FTS5's built-in tokenizers fall short.** `porter` is English-only, merges
  unrelated words, and stems prefix queries before matching (`prometaphys*` finds
  nothing). The FTS5 `trigram` tokenizer was not needed.
- **Accent folding** works in every engine (`nino` finds `Niño`, `gasoleo` finds
  `gasóleo`).
- **Line ranges** come from the section table in both backends and point at the
  heading and body of the matching section.
- **Fenced code blocks** are not split into sections, but their text is indexed.
  Whether code should be searchable, or searchable separately, is open.

## Conclusion

**Decision (logged as D3):** full-text search uses **SQLite FTS5 in the same
database as the structured index**, with:

- a **custom Rust tokenizer**: words folded (lowercase, no accents), indexed with
  their stems in the configured languages (default English and Spanish, current
  Snowball via `frostem`) at the same position; literal matches ranked above
  stem-only matches;
- **document-level rows** (title, frontmatter text, body) for ranking and
  **section rows** with line ranges for locating hits and snippets;
- document-level text **not stored** (contentless tables). Whether section text is
  stored or snippets are rebuilt from the file is a size/latency choice to make when
  building the index;
- typo tolerance through the index vocabulary;
- the stemmer and tokenizer version recorded in the index, with a rebuild when it
  changes;
- search kept behind an internal interface, so Tantivy can be added later without
  changing the API.

Tantivy matches the custom tokenizer on relevance and is faster on frequent terms in
large vaults, but it would add a second store that cannot share SQLite's
transactions. It also makes every update cost a commit (80–250 ms), and adds 97
crates and 7 MB of binary. These costs buy nothing the measured vaults need.
**Revisit** if vaults grow past roughly 50k notes, or if features FTS5 lacks become
requirements (faceting, many more languages, more advanced relevance tuning).

Open items:

- Language configuration: which stemmers a vault uses, and whether a note's
  `lang` property should select them.
- Search syntax exposed to users and agents (this spike's small syntax is a
  starting point); how it combines with VaultDB SQL (a `MATCH`-like predicate or a
  `search()` table function).
- Whether code blocks, link targets and tags are searchable as text.
- Semantic/embedding search (§11) stays out of scope.

## Reproduce

```sh
cargo test -p fts-lab
cargo build --release -p fts-lab
target/release/fts-lab eval tests/fixtures/search-vault tools/fts-lab/queries/fixtures.tsv
target/release/fts-lab bench <vault> --replicate 10 --dir <scratch-dir>
tools/fts-lab/precision.sh <vault>
```
