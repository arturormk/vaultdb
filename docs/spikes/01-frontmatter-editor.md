# Spike 1: lossless frontmatter editing in Rust

Date: 2026-12-13. Status: **succeeded**; decision logged as **D1** in `BLUEPRINT_REQUIREMENTS.md` §6.
Addresses: tech-stack risk #1 (`CHOOSING-TECH-STACK.md` §4.1, §7), blueprint §17, §33.3, constraints C9, C12, C14.

## Question

Can Rust do surgical, lossless edits of YAML frontmatter without a mature
comment-preserving YAML library? Or does VaultDB need a Python helper (`ruamel.yaml`)?

## What was built

- `crates/vaultdb-frontmatter`: the library.
  - Parses with `saphyr-parser` events into a model that keeps, for every node, its
    byte range, raw text, scalar style and tag.
  - Each edit is one text splice inside the target property's region. Every other
    byte of the document is preserved: comments, key order, quoting, indentation,
    CRLF, BOM, the body.
  - **Self-verifying.** After each edit, the result is re-parsed and its value tree
    compared with the expected tree. The text outside the frontmatter must be
    unchanged. If any check fails, the edit returns `Error::Verification` and the
    caller never gets a wrong document.
  - **Refuses instead of guessing.** It won't edit values that have anchors or tags,
    duplicate keys, complex keys, a top-level flow mapping, a frontmatter that isn't
    a mapping, unterminated fences or invalid YAML.
  - Operations on top-level properties: `Set` (creating the property or the
    frontmatter if needed), `Remove`, `Rename`, `Append` (to a list), `RemoveItem`.
- `tools/fm-lab`: experiment CLI (`survey`, `torture`, `dump`) plus `oracle.py`,
  an independent check with `ruamel.yaml` (see its README).
- `tests/fixtures/frontmatter-vault`: synthetic vault with the constructs the real
  vault lacks: comments, CRLF, BOM, block scalars, flow collections, nested maps,
  anchors and tags, duplicate keys, null list items, broken and unterminated
  frontmatter.

## Results

| Check | Corpus | Result |
|---|---|---|
| Parse | Real vault copy: 777 `.md` files, 731 with frontmatter, 3,590 properties | 100% parsed |
| Random edits, self-verified + locality check | Real vault, 8 seeds × 20–40 edits per file (~250k edits) | 0 failures after fixes |
| Random edits | Fixture vault, 300 seeds × 25 edits | 0 failures |
| ruamel.yaml agrees with our model, original files | Both vaults | All agree, except the duplicate-key file, which ruamel refuses by design |
| ruamel.yaml agrees with our model, edited files | Both vaults | All agree (same exception) |
| Destructive pass written to disk | Real vault copy, 10 edits per file | Every file still parses; ruamel agrees |

Refusals in the random runs were all intended: type mismatches (appending to a
scalar), out-of-range indexes, appending to lists of maps, anchored or tagged values,
duplicate keys.

### Bugs found by the lab, and fixed

1. **Appending after an empty list item** (`  -`) produced `  -value`, which is a
   different structure. The parser places an empty item right after the dash, so the
   line prefix was copied without its space. Self-verification caught it every time;
   no bad text was returned.
2. **Resolver disagreed with real loaders on `1_000`** (js-yaml, ruamel and PyYAML read
   it as an int). It now accepts `_` digit separators.
3. **`!!str 123`** was typed as an int. Core tags are now honoured.
4. (Lab bug) The first locality check gave false positives when removed text
   resembled its neighbours. It's now exact: identical bytes before and after the
   property's region.

### Parser quirks worth remembering (saphyr-parser 0.4.1)

- Spans are **character** indices: convert them to byte offsets.
- **A quoted scalar's span can swallow a trailing comment** (`- "y"   # c`). The end
  of quoted scalars is recomputed by scanning for the closing quote.
- A null value (`key:`) has an empty span *on* the colon. An empty list item (`-`)
  has one right after the dash.
- Block-sequence start markers are inconsistent: an unindented `- x` starts at the
  item, not the dash. Dash positions are found from the text.
- Block scalars (`|`, `>`) end at the start of the next line, including trailing
  blank lines.
- Duplicate keys are accepted silently; we detect them ourselves.

## Writing rules

- A replaced scalar keeps its quote style. New strings are plain only when every
  common loader (YAML 1.1 *and* 1.2) reads them back as the same string. Anything
  that could look like a bool, null, number, date or time is quoted, as is
  `yes`/`no`/`on`/`off`/`y`/`n`, a leading digit, indicator characters, `: `, ` #`,
  leading or trailing spaces, and control characters. Otherwise a value is
  double-quoted with escapes.
- New lists use block style with the document's existing dash indentation
  (`- x` or `  - x`; the default is 2 spaces, as Obsidian writes). Collections
  nested inside them use flow style.
- Null is written as `key:` (as Obsidian writes it). An emptied list becomes `key: []`.
- New properties go at the end of the frontmatter. Line endings match the document.

## Limitations (deliberate, for now)

- Only top-level properties are edited. Nested paths would follow the same
  splice-and-verify approach.
- No appending to lists whose items are maps or lists.
- `Rename` keeps the value text; no key reordering.
- Values are rendered from a `Value` type. There's no "raw YAML" setter yet.
- Comment lines between a key and its block value are dropped when the value is replaced.

## Not yet checked

- **How Obsidian itself reads the edited files.** The vault copy now holds 10 random
  edits per file. Opening it in Obsidian and looking at the Properties panel would
  confirm compatibility with js-yaml / Obsidian's parser (e.g. its handling of `﻿`
  and ` ` escapes, and of `[]`). **Suggested manual check.**
- Performance hasn't been measured. Each edit parses twice (plan + verify), which is
  negligible for single edits.

## Conclusion

The main risk named in `CHOOSING-TECH-STACK.md` is resolved in favour of Rust. A
purpose-built span editor on `saphyr-parser` is small (about 1,500 lines of library code including unit tests)
and keeps everything outside the edited property byte for byte. It is checked by
self-verification, randomized edits over a real vault, and an independent YAML
implementation. No Python helper is needed for frontmatter editing.

**Decision (logged as D1):** frontmatter reading and editing in Rust with
`saphyr-parser` plus the `vaultdb-frontmatter` span editor, verifying every edit and
refusing unsupported constructs.
