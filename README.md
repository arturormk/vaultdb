# VaultDB

[![CI](https://github.com/arturormk/vaultdb/actions/workflows/ci.yml/badge.svg)](https://github.com/arturormk/vaultdb/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

VaultDB turns a folder of Markdown notes into a database you can query,
search and safely edit, from the command line, from programs and from AI
agents. The folder stays an ordinary
[Obsidian](https://obsidian.md)-compatible vault.

**The vault is the database.** Your `.md` files are the only source of truth.
VaultDB derives an index from them (SQLite, in `.vaultdb/` inside the vault).
You can delete that index at any time and VaultDB rebuilds it. Nothing is
stored anywhere else, there is no schema to declare, and you can keep editing
the notes in Obsidian, vim or anything else while VaultDB runs.

What it does:

- **Structured queries** in SQL over notes, frontmatter properties, sections,
  links, tags and tasks. Properties are discovered as they are used and typed
  when queried.
- **Full-text search** in English and Spanish. Word forms and accents match
  (`bombillas` finds *bombilla*), and each result points to the best-matching
  section.
- **Safe edits.**
  - Changing a property touches only that property: comments, order and
    formatting stay as written.
  - Every write checks the note's *revision*, so a save made by another program
    is never silently overwritten.
- **Live index.** A file watcher picks up outside edits within about 100 ms.
- **MCP server and JSON API**, so agents like Claude and other programs use the
  same engine as the command line.

> **Status:** early. The first usable version of the core is built and tested
> on Linux. It covers indexing, queries, search, verified writes, watching and
> the MCP server. See [Limitations](#limitations). The design is in
> [`docs/BLUEPRINT.md`](docs/BLUEPRINT.md); decisions are logged in
> [`docs/BLUEPRINT_REQUIREMENTS.md`](docs/BLUEPRINT_REQUIREMENTS.md) §6.
>
> The current version is **1.1.0**, the first release. Within 1.x, the JSON
> API, MCP tools and query relations change by additions only (D30); see
> [CHANGELOG.md](CHANGELOG.md).

## Contents

- [Install](#install)
- [Quick start](#quick-start)
- [The `vaultdb` command](#the-vaultdb-command)
- [VaultDB SQL](#vaultdb-sql)
- [Search syntax](#search-syntax)
- [Editing notes safely](#editing-notes-safely)
- [The MCP server and JSON API](#the-mcp-server-and-json-api)
- [The experiment tools (`tools/`)](#the-experiment-tools-tools)
- [Repository layout and development](#repository-layout-and-development)
- [Limitations](#limitations)
- [Contributing](#contributing)
- [License](#license)

## Install

**Packages.** Each [release](https://github.com/arturormk/vaultdb/releases)
has `.deb` and `.rpm` packages for x86_64 and arm64. They install
`/usr/bin/vaultdb` and need glibc 2.34 or newer (Debian 12, Ubuntu 22.04,
RHEL/AlmaLinux/Rocky 9, Fedora, or newer):

```sh
sudo apt install ./vaultdb_1.1.0-1_amd64.deb      # Debian, Ubuntu
sudo dnf install ./vaultdb-1.1.0-1.x86_64.rpm     # RHEL and rebuilds, Fedora
```

**From source.** You need Rust 1.91 or newer ([rustup](https://rustup.rs)).
SQLite is bundled, so there is nothing else to install.

```sh
git clone https://github.com/arturormk/vaultdb.git && cd vaultdb
./quickstart.sh release     # builds, then offers to install `vaultdb`
./quickstart.sh debug       # a debug build in target/debug, nothing installed
./quickstart.sh deb         # a .deb package in target/debian (needs cargo-deb)
./quickstart.sh rpm         # an .rpm package in target/generate-rpm (needs cargo-generate-rpm)
```

`quickstart.sh` checks your Rust version first. It installs into
`~/.cargo/bin`, or `~/.local/bin` if that folder does not exist. Set
`INSTALL_DIR` to install somewhere else. For `deb` and `rpm` it offers to
install the packaging tool if it is missing; a package built this way needs
the glibc of the machine that built it, or newer. Or use cargo directly:

```sh
cargo install --path crates/vaultdb-cli     # installs `vaultdb` into ~/.cargo/bin
# or, without installing:
cargo build --release -p vaultdb-cli        # binary at target/release/vaultdb
```

## Quick start

```sh
cd ~/Notes                       # any folder of Markdown files
vaultdb index                    # build the index (in ~/Notes/.vaultdb/)
vaultdb info                     # what is in the vault
vaultdb query "SELECT basename, status, budget FROM documents WHERE type = 'project'"
vaultdb search "budget review"
vaultdb set Projects/Beta.md status=active
```

The examples in this README use the test vault in
[`tests/fixtures/links-vault`](tests/fixtures/links-vault). There, `Projects/Alpha.md` is:

```markdown
---
type: project
status: active
budget: 1200
due: 2026-03-01
---
# Alpha

Back to [Home](../Home.md). Details in [[Alpha#Risks]] and [[#Risks]].

## Risks

- [ ] budget review #finance
```

## The `vaultdb` command

```text
vaultdb [-C <vault>] [--format table|json] <command> ...
```

| Option | Meaning |
|---|---|
| `-C, --vault <dir>` | The vault. Default: the current directory (env `VAULTDB_VAULT`). |
| `--format json` | Machine-readable output, for scripts. Default: `table`. |
| `--index <file>` | Where the index lives. Default `<vault>/.vaultdb/index.sqlite` (env `VAULTDB_INDEX`). |
| `--include-hidden <names>` | Hidden folders that belong to the vault, comma-separated. Default `.agents` (env `VAULTDB_INCLUDE_HIDDEN`). |

Commands that read the index (`index`, `query`, `changes`, `search`, `info`) first bring
it up to date. That is cheap: unchanged files are skipped by size and
modification time, so it takes ~30 ms on a vault of 2,000 files.

### Reading

| Command | What it does |
|---|---|
| `vaultdb index [--full] [--rebuild]` | Update the index and report what changed. `--full` re-hashes every file; `--rebuild` starts from scratch (safe while a server runs: the new index is built beside the old one and copied in when complete). |
| `vaultdb info` | Vault and index status: files, notes, frontmatter errors, links, unresolved links, conflict copies. |
| `vaultdb query "<sql>" [--limit N] [--explain] [--params JSON]` | Run one read-only [VaultDB SQL](#vaultdb-sql) query. `--explain` prints the SQLite query it becomes. `--params` gives the values of `?` or `:name` placeholders (see [Values from outside](#values-from-outside-placeholders)). |
| `vaultdb changes [--since CURSOR] [--folder F] [--limit N] [--wait SECS]` | Files created, modified, deleted or moved since a cursor, each marked `vaultdb` or `external`, then the new cursor. Without `--since`, only the current cursor. `--wait` waits for a change when there is none yet. See [`changes`](docs/JSON-API.md#changes). |
| `vaultdb search "<words>" [-w "<condition>"] [--limit N] [--any] [--params JSON]` | [Full-text search](#search-syntax), optionally restricted by a SQL condition on documents. |
| `vaultdb grep "<text>" [-E] [-s] [-w "<condition>"] [--context N] [--limit N]` | Lines of notes that contain the text exactly, ignoring case: `-E` for a regular expression, `-s` to match case. A fallback for what search cannot express; see [Grep](#grep). |
| `vaultdb read <path>... [--body]` | Print files, or with `--body` only the text after their frontmatter. Several files are separated by `==> path <==` lines. With `--format json`: `path`, `revision`, `frontmatter`, `properties`, `body_line`, and `content` or `body`, named as in the API's `read_note` (for several paths, `{notes, errors}`). |

```text
$ vaultdb query "SELECT path, line FROM links WHERE resolved = 'Projects/Alpha.md' AND path <> resolved"
path              line
----------------  ----
Home.md           8
People/Ana.md     5
Projects/Beta.md  6
3 rows

$ vaultdb search "budget review"
Projects/Alpha.md:11-13 § Risks  (in text)
    - [ ] [budget] [review] #finance
```

### Writing

| Command | What it does |
|---|---|
| `vaultdb set <path> key=value ... [--expect REV] [--string]` | Set properties. |
| `vaultdb unset <path> key ... [--expect REV]` | Remove properties. |
| `vaultdb append <path> key=value [--expect REV]` | Append an item to a list property. |
| `vaultdb remove-item <path> key POSITION [--expect REV]` | Remove a list item (positions start at 0). |
| `vaultdb rename-prop <path> old new [--expect REV]` | Rename a property, keeping its value as written. |
| `vaultdb task <path> TASK [--open] [--expect REV]` | Mark a task done (or open). TASK is its text, or a part only that task has, or its line number. |
| `vaultdb edit <path> [EDITS] [--expect REV]` | Edit the body: a JSON list of edits, as the `edit_body` tool takes them, from EDITS or standard input. See [Editing note bodies](#editing-note-bodies). |
| `vaultdb create <path> [key=value ...] [--body TEXT \| --stdin]` | Create a note. It never replaces an existing file; folders are created as needed. |
| `vaultdb write <path> --expect REV < file` | Replace a whole file. The revision is required. |
| `vaultdb mv <path> <new path or folder/> [--expect REV] [--allow-unfixed-links]` | Move or rename a note, attachment or folder and update every link to what moved. See [Moving, renaming and deleting](#moving-renaming-and-deleting). |
| `vaultdb rm <path> [--permanent] [--expect REV]` | Delete a file or folder into the vault's `.trash/` folder (a file also for good). |
| `vaultdb batch [STEPS]` | Several changes as one transaction, all or none: a JSON list of steps, from STEPS or standard input. See [Several changes at once](#several-changes-at-once). |
| `vaultdb attach <file> <path> [--embed-in NOTE --note-revision REV [--heading H]]` | Store a local file (image, PDF, ...) at exactly `<path>`, never replacing anything, and optionally embed it in a note in the same change. See [Attachments](#attachments). |
| `vaultdb attach <file> <path> --replace REV` | Give the attachment at `<path>` a new version of the same type; the old one goes to `.trash/`. |
| `vaultdb serve [--stdio \| --port N]` | Run the [MCP server and JSON API](#the-mcp-server-and-json-api). |

Values are JSON when they parse as JSON (`5`, `true`, `null`, `["a","b"]`) and
text otherwise. Use `--string` to force text:

```sh
vaultdb set Projects/Alpha.md budget=1500 status=done 'owners=["Ana"]'
vaultdb set Projects/Alpha.md --string code=007
```

Exit codes:

| Code | Meaning |
|---|---|
| 0 | Success |
| 1 | `search` found no note that matches the whole query |
| 2 | Error (bad SQL, invalid path, refused edit, …) |
| 3 | Conflict: the file is not at the expected revision, and nothing was written |

### Which files are part of the vault

- Every file is listed in `files`; Markdown files (`.md`) are also `documents`.
- Hidden folders (names starting with `.`) are skipped, as Obsidian does,
  except those on the include list. By default the list holds only `.agents`, a
  place for instructions to agents.
- `node_modules/` and `__pycache__/` are skipped.
- VaultDB's own `.vaultdb/` is never part of the vault. Add `.vaultdb/` to the
  vault's `.gitignore` if it is a git repository.
- VaultDB writes only inside folders that are part of the vault.

## VaultDB SQL

VaultDB SQL is SQLite's SQL, with one addition: **frontmatter properties are
columns of `documents`**, by name. Nothing has to be declared.

```sql
SELECT path, status, due
FROM documents
WHERE type = 'project' AND as_date(due) < '2027-01-01' AND contains(tags, 'urgent')
ORDER BY due
```

Quote property names that are not plain identifiers: `"due date"`,
`"is-done"`. Queries are read-only: only one `SELECT` is accepted.

### Relations

| Relation | One row per | Columns |
|---|---|---|
| `documents` | note | `path`, `folder`, `basename`, `size`, `modified`, `revision`, `frontmatter` (`ok`/`none`/`error`), `frontmatter_error`, `lines`, `properties` (all properties as JSON), plus every property by name |
| `properties` | property, and each list item | `path`, `key`, `idx` (position; NULL for the property itself), `value`, `kind` (`text`/`list`/`map`/`null`) |
| `sections` | heading | `path`, `heading`, `level` (0 = text before the first heading), `line_start`, `line_end` |
| `links` | link | `path`, `line`, `kind` (`wikilink`/`markdown`/`property`), `embed`, `target`, `subpath`, `display`, `resolved` (a path or NULL), `status` (`resolved`/`unresolved`/`ambiguous`/`external`) |
| `tags` | tag | `path`, `tag` (without `#`), `source` (`frontmatter`/`inline`), `line` |
| `tasks` | checkbox item | `path`, `line`, `status` (`' '`, `'x'`, …), `done`, `text` |
| `files` | file (notes and attachments) | `path`, `folder`, `name`, `ext`, `size`, `modified`, `revision` |
| `conflicts` | conflict copy | `path`, `original`, `size`, `modified` |

How links are resolved:

- Links resolve as in Obsidian, all case-insensitive:
  - `[[Name]]`: a file `Name` at the vault root, else in the linking note's
    own folder, else anywhere in the vault;
  - `[[./Name]]`, `[[../Folder/Name]]`: relative to the note's folder;
  - `[[Folder/Name]]`: the vault path, else a path ending in it;
  - Markdown links: relative to the note.

  A name that matches several files, none at the root or beside the note, is
  `ambiguous`. So `[[Page]]` in `Wiki1/Other.md` reaches `Wiki1/Page.md` even
  when `Wiki2/Page.md` exists (but a root `Page.md` would win: write
  `[[./Page]]` to mean the one beside the note). Renaming the page rewrites
  the link to the shortest form that reaches it from there (`[[Start]]`); a
  link written relative stays relative (`[[./Start]]`).
- Backlinks are a plain query: `SELECT path FROM links WHERE resolved = 'X.md'`.

### Values and typing

- Property values are stored as text, exactly as written.
- They are converted where the query makes the meaning clear: compared with a
  number (`budget > 1000`), in `SUM`/`AVG` or in arithmetic.
- **`ORDER BY` sorts by value**, one value at a time, so no property ever
  needs a declared type:
  - missing values come first, then numbers in numeric order, then other text
    in text order: `80, 950, 1200, TBD`;
  - `DESC` reverses all of it;
  - this also applies to positions and aliases that name a property, and to
    `properties.value`;
  - ISO dates (`2026-03-01`) already sort correctly as text;
  - an explicit `as_number(...)` or `as_date(...)` is used as written.
- A missing property is `NULL`.

| Function | Result |
|---|---|
| `as_number(x)` | A number, or NULL. Accepts `12`, `-3.5`, `1e3`; rejects `1,000` and units. |
| `as_bool(x)` | `true`/`yes`/`on`/`1` → 1, `false`/`no`/`off`/`0` → 0, else NULL (case-insensitive). |
| `as_date(x)` | An ISO date `YYYY-MM-DD`, or NULL. |
| `contains(list, 'item')` | Whether a list property contains the item. |
| `get(map, 'key')` | A value from a map property. |
| `kind(x)` | `missing`, `null`, `text`, `list` or `map`. |
| `link_text(x)` | The target of a `[[wikilink]]` value, such as `location: "[[Shelf A]]"`. |

### Values from outside (placeholders)

A program that puts names, numbers or user input into a query should not
paste them into the SQL. Write `?` (or `:name`) instead, and give the values
in `params` (`--params` in the CLI): an array for `?`, `?2`, or an object for
`:name`. `search` and `grep` take them for their `where` condition too.

```sh
$ vaultdb query "SELECT path FROM documents WHERE type = :type AND budget > :min" \
      --params '{"type": "project", "min": 1000}'
path
-----------------
Projects/Alpha.md
1 row
```

- **A value acts as the same literal written in the query**, typing
  included: `1000` is a number, so `budget > ?` compares numerically;
  `"1000"` is the text `'1000'`.
- **A list fills an `IN`**: `status IN (?)` with `[["active", "paused"]]`.
- **A value never becomes SQL.** Text is placed in the parsed query as a
  literal made of hex digits only, so quotes, backslashes and comment
  markers in it stay text.
- Mistakes are refused: a placeholder without a value, a value no
  placeholder uses, `?` given an object, `:name` given an array.

## Search syntax

| You write | It finds notes with |
|---|---|
| `software curator` | both words |
| `"gauge symmetry"` | the phrase |
| `humor OR satire` | either word |
| `physics -astronomy` | physics, but not astronomy |
| `cosmolog*` | words starting with *cosmolog* |

`OR` joins only the words on each side of it, and every resulting group must
match: `4K resolución OR resolution xrandr` means *4K* AND (*resolución* OR
*resolution*) AND *xrandr*. Use `--any` (MCP: `"match": "any"`) to find notes
with any of the words, best matches first.

If no note matches every group, the search does not just come back empty.
For example, with notes on a 4K terminal font and on forcing a video mode:

```text
$ vaultdb search "4K resolution OR xrandr"
No note matches all 2 groups of the query: 4K (1 note) AND (resolution OR xrandr) (2 notes). …

Monitors/Terminal font on 4K.md:1-3  (in title; missing (resolution OR xrandr))
    Terminal font on [4K]
Monitors/Force video mode.md:6-8 § Steps  (in text; missing 4K)
    Run [xrandr] to set the [resolution].
```

- For a group that matches no note, it suggests other ways to write it that
  do, with their note counts: a word split in two, a phrase joined, or a
  close spelling, shown as a note writes it:
  `No note matches FullHD (0 notes; try "Full HD" (2 notes)).`
  `raspbery` gets `Raspberry`, `"e mail"` gets `email`. This also applies to
  `--any` when nothing matches at all.
- It says how many notes match each group, then lists the closest notes,
  ranked as `--any` ranks them, each with the groups it misses. The exit code
  is 1, as for no match at all.
- Every hit says where it matched: `title`, `properties.<key>` or `text`. A
  title or property match takes its snippet from there.

- Titles count most, then properties, then the text.
- Exact word forms rank above stem-only matches.
- Each hit gives the best-matching section with its line range and a snippet.
  Restrict a search with `-w`, using SQL on documents:
  `vaultdb search "deadline" -w "folder = 'Projects' AND status = 'active'"`.

### Grep

`grep` reads the notes themselves, line by line, like `grep -i`. Search
should come first: it handles word forms, accents, both languages and
identifiers such as `HDMI-A-1`, and it ranks by relevance. Grep is for what
search cannot express:

- regular expressions: `vaultdb grep -E '\b192\.168\.1\.\d+\b'`;
- exact punctuation: `vaultdb grep 'foo(bar)'`;
- a substring inside a longer word.

```text
$ vaultdb grep "[ ] budget"
Projects/Alpha.md:13 § Risks
      12
  >   13  - [[ ] budget] review #finance
```

Each hit gives the note, the section heading, the matching line (`>`) and the
lines around it (`--context`, default 1), with the match in `[brackets]`.
Patterns use Rust's `regex` syntax, which cannot hang on any pattern. Matches
are capped (`--limit`, default 50); the counts still cover every match. Exit
code 1 means no match.

### Helping search find your notes

Search weighs a note's title most, then its frontmatter properties (3× the
text), then the text. A short `summary` or a `keywords` list in a note's
frontmatter, in the words people will search with (in both languages, if
the vault mixes them), helps a lot. Search only matches words, so this is
the best way to connect a note to synonyms like *FullHD* that it never uses.
Identifiers, paths, IPs and flags can be searched as written:
`vaultdb search "HDMI-A-1"`, `vaultdb search -- --mode`.

## Editing notes safely

Every note has a **revision**: `blake3:` followed by the hash of its exact
bytes. `vaultdb read --format json` and the `read_note` tool return it.

- **Property edits** change only the targeted text. Comments, key order, quoting
  and the note body stay as written. Edits VaultDB cannot do exactly are refused
  and leave the file untouched, for example on frontmatter with YAML anchors.
- **With `--expect REV`**, nothing is written unless the note is still at that
  revision. Without it, a property edit applies to the note as it is right now.
  Replacing a whole file always requires the revision.
- **Concurrent saves are never lost.** Each write puts a temp file beside the
  note, checks the revision, and atomically swaps the temp in. It then verifies
  that the content it replaced is the content it checked. If another program
  saved in that instant:
  - its version stays in place;
  - yours is kept as `Name.conflict.<UTC time>.md`;
  - the command reports a conflict.
- **No silent failures.** A write is reported as done only when it is on disk
  and in the index.

### Editing note bodies

Changing one line of a long note should not mean sending the whole note back.
`edit_body` (MCP and JSON API) and `vaultdb edit` take a list of edits:

| Edit | Arguments | What it does |
|---|---|---|
| `set_task` | `text` and/or `line`, `done` (default true) | Ticks or unticks a task. `text` finds it as written, then ignoring case and spacing, then as a part only that task has; no line numbers needed. Only the character between the brackets changes. |
| `append` | `heading` or `heading_line` (optional), `text` | Adds lines at the end of a section's own text, before its first subheading, right after its last non-blank line, so a new `- [ ]` item joins the list. Without a heading: at the end of the note. |
| `replace_section` | `heading` or `heading_line`, `text`, `with_subsections` (default false) | Replaces the text under a heading. The heading line and the blank lines around the old text stay; so do subsections, unless `with_subsections` is true. |
| `replace_text` | `old`, `new` | The last resort: replaces text that occurs exactly once in the body. |

```sh
vaultdb task Projects/Alpha.md 12
vaultdb edit Projects/Alpha.md --expect "$REV" \
  '[{"op": "append", "heading": "Tasks", "text": "- [ ] call Ana"},
    {"op": "replace_text", "old": "draft budget", "new": "final budget"}]'
```

- **Edits refer to the note as read.** Line numbers and headings mean what they
  meant at the revision you read, even after other edits of the same call.
  Edits that overlap are refused. All edits are applied together, as one
  verified write: if one cannot be made, nothing is written.
- **Headings** match by text (`Tasks`; `## Tasks` also fixes the level), forgiving
  case and spacing when the match is unique. Headings inside code blocks are
  not headings. When several headings share the text, the error lists their
  lines; pass `heading_line` to choose.
- **The frontmatter never changes**: use property edits for it.
- **New text follows the note's line endings** (`\r\n` stays `\r\n`), and text
  added as lines ends with a line break.
- **Every result is checked before it is written.** The note is parsed again,
  and every heading, task, link and tag outside the edited text must be as
  before. This refuses, for example, text that opens a code block (```` ``` ````)
  without closing it, which would swallow the rest of the note, and text added
  to a section that starts a heading at the section's level, which would split
  it. The error says which.
- The result lists the lines each edit wrote in the new revision, so a second
  edit needs no second read.
- **Hints steer agents to the specific edit.** Agents reach for what they know
  (text replacement, like `sed`). A `replace_text` that only ticked a task box,
  or only added lines after existing text, still succeeds, but the result
  carries a `hints` entry naming `set_task` or `append` (the CLI prints it on
  stderr). Likewise a `grep` for plain words gets a `hint` to use `search`.

### Moving, renaming and deleting

`move_note` (MCP and JSON API) and `vaultdb mv` move or rename a note, an
attachment or a whole folder, and update every link to what moved in the same
change. The target is the new path of what moves. For a file, a target that
is an existing folder, or ends in `/`, means "into that folder, keeping the
name". For a folder, the target is always the folder's own new path (a
trailing `/` changes nothing): an existing empty folder there is taken over,
and a non-empty one is refused with the path to use instead.

- **Every link the parsers read** is updated: wikilinks, embeds, Markdown
  links and links in properties. Each keeps its form, heading or block,
  display text and encoding. A wikilink gets the shortest target that still
  points to the note alone (`[[New name]]`, or `[[Folder/New name]]` when the
  name exists twice); one written as a full vault path stays a full path.
  Markdown links get the path relative to their note (one written as a bare
  file name stays a bare name while it is unique). The moved note's own
  relative links are adjusted too.
- **Only what must change, changes.** A link that still reaches the note as
  written (moving a note whose name is unique keeps `[[Name]]` working) is
  left alone. A new name that would make another link ambiguous gets that
  link a folder.
- **Every rewrite is checked** by parsing the note again: the link must reach
  the moved note, and everything else in the note must parse as before. A link
  that cannot be rewritten exactly (one written with escapes in a quoted
  property, or a reference-style Markdown link) stops the move: nothing
  changes, and the error lists each such link with its file and line. Fix
  those links first, or pass `allow_unfixed_links` (`--allow-unfixed-links`)
  to move anyway.
- **Mentions that are not links are reported, not changed:** the result's
  `other_mentions` lists lines that still name the old note in plain text,
  HTML or plugin syntax (a Dataview `FROM "Projects/Old"`, say).
- **All or nothing.** The moved file and every rewritten note change in one
  journaled transaction (spike 4). Each file is swapped in only if it is still
  at the revision that was read; on any conflict every file is put back. If
  VaultDB stops in the middle, the next VaultDB process to open or write the
  vault finishes or undoes the change from what is on disk.

A folder moves as one rename, with everything in it (hidden and unindexed
files included). Links into it from elsewhere, and the relative links of the
notes inside, are rewritten as for a single note; links written as a path
suffix that still matches (`[[Projects/Alpha]]` after moving `Projects` into
`Work/`) are left alone. Folders have no revision, so `expected_revision` does
not apply to them.

### Several changes at once

`batch` (MCP and JSON API; `vaultdb batch`) applies several changes as one
journaled transaction: every one, or none. Use it when changes belong
together, such as a note and the notes that refer to it, a reorganization,
or the same property fixed in many notes, so a failure never leaves half of
them done.

```json
{"steps": [
  {"op": "update_properties", "path": "Items/Drill.md", "expected_revision": "blake3:…",
   "set": {"location": "[[Case 2]]"}},
  {"op": "edit_body", "path": "Places/Case 2.md", "expected_revision": "blake3:…",
   "edits": [{"op": "append", "heading": "Contents", "text": "- [[Drill]]"}]},
  {"op": "create_note", "path": "Items/Drill bits.md", "properties": {"location": "[[Case 2]]"}},
  {"op": "delete_note", "path": "Items/Old drill.md"}]}
```

- **Steps** are the arguments of `update_properties`, `edit_body`,
  `create_note`, `replace_note` or `delete_note`, with `op` naming one. At
  most 1000 steps.
- **In order:** a step sees a note as the earlier steps left it. The first
  step that changes an existing note needs its `expected_revision`; later
  steps on that note may leave it out.
- **All or nothing:** every step is worked out first, under the vault lock;
  then all files are written in one transaction that checks each file's
  revision again. If a step cannot be made, or another program changed one of
  the files, nothing changes, and the error names the step (`step 3 ("…")
  failed, so nothing was changed: …`).
- **The result** gives each step's `changed` (and, for body edits, the lines
  written), and each file's new `revision`.
- Moves are not batch steps: `move_note` already changes every linking note
  in one transaction. Deletes take files, not folders.
- **Cost** (release build, a real vault): 700 property changes in one batch
  took about 10 s. 4.6 s was the transaction, mostly one fsync per file; the
  rest was updating the index for 700 changed notes.

`delete_note` and `vaultdb rm` move the file or folder to the vault's `.trash/` folder
(Obsidian's own trash), keeping its folder path there (`.trash/Projects/Old.md`,
then `Old 1.md`, ...). `permanent` (`--permanent`) deletes a file for good;
folders only go to the trash (empty it in Obsidian). What the index held of a
file deleted for good does not stay readable in `.vaultdb/`: deleted content is
overwritten in the index file, the full-text index drops its terms, the index's
log is emptied, and its scaled images are removed. (Filesystem-level copies,
such as snapshots or blocks not yet reused, are beyond VaultDB.) Links to
a deleted note are not changed; the result lists the notes that still link to
it.

### Attachments

`attach_file` (MCP and JSON API) and `vaultdb attach` add a binary file, such
as an image or a PDF, to the vault.

- **The caller chooses the exact path**, folder and file name included
  (`Attachments/2026/diagram.png`), so a client can keep whatever layout it
  uses. VaultDB has no default attachment folder and never renames a file.
  Missing folders are created. If anything already exists at the path, the
  call is refused: it never replaces or renames.
- **Over MCP and the JSON API the bytes travel as base64** in
  `content_base64` (a `data:` URL prefix, line breaks and the URL-safe
  alphabet are accepted), at most 16 MB of file. Larger files go through
  `PUT /files/<path>` as raw bytes. The CLI reads a local file.
  The server never reads files from your disk on an agent's behalf.
- **The content must match the extension.** A PNG named `.pdf`, or bytes
  that are not a PDF named `.pdf`, are refused, with what the content really
  is. This catches mixed-up files and broken encodings. Formats whose bytes
  can't be told apart (CSV, SVG, plain text) are accepted as named. `.md` is
  refused: notes are made with `create_note`.
- **Embedding in the same change.** With `embed_in` (a note) and its
  `note_revision`, the note also gets `![[file]]` at its end, or at the end of
  the section under `heading`. The embed uses the shortest name that reaches
  the file alone (`![[diagram.png]]`, or `![[2026/diagram.png]]` when the name
  exists twice). The file and the note change in one transaction: either both
  happen or neither does.

`replace_file` and `vaultdb attach --replace REV` give an attachment a new
version: same path, same type (a `.png` stays a PNG), and only at the
revision given. The old version is kept in `.trash/`, under its path there,
in the same transaction. Links don't change; the result lists the notes that
embed or link to the file. To rename or move an attachment, use `move_note`
(every embed follows); to delete one, `delete_note`.

`read_note` and `vaultdb read` on a file that is not text return its details
instead of its content: size, type, width and height for images, the notes
that embed or link to it, and the revision that `replace_file` and
`delete_note` need.

## The MCP server and JSON API

`vaultdb serve` gives agents and programs the same engine as the command line.
While it runs, a file watcher keeps the index current: edits made in Obsidian or
an editor show up in queries within about 100 ms.

```sh
vaultdb -C ~/Notes serve --stdio            # MCP over stdin/stdout
vaultdb -C ~/Notes serve [--port 8765]      # MCP at http://127.0.0.1:8765/mcp, JSON API at /api
```

Options: `--no-watch` (sync at start only), `--log <file>` (logs go to stderr
by default, and never to stdout), `--rotate-token` (see below).

HTTP is protected in three ways:

- It listens on 127.0.0.1 only.
- It refuses any request whose `Host` or `Origin` is not a loopback name, so
  web pages cannot reach it through DNS rebinding.
- **Every request needs the vault's token**: `Authorization: Bearer <token>`.
  This keeps out other users and programs on the same machine.
  - The server creates the token on its first start, in
    `<vault>/.vaultdb/server.token`, readable only by you.
  - Restarts reuse it, so configured clients keep working.
  - `vaultdb serve --rotate-token` replaces it, and the key of signed links
    (`.vaultdb/link.key`), so every link made before stops working.

MCP over stdio needs no token: only the program that starts the server can
talk to it.

### Connecting an agent

**Claude Code:**

```sh
claude mcp add vaultdb -- vaultdb -C /path/to/vault serve --stdio
# or, with `vaultdb serve` already running:
claude mcp add --transport http vaultdb http://127.0.0.1:8765/mcp \
    --header "Authorization: Bearer $(cat /path/to/vault/.vaultdb/server.token)"
```

**Codex:**

```sh
codex mcp add vaultdb -- vaultdb -C /path/to/vault serve --stdio
# or, with `vaultdb serve` already running (Codex reads the token when it starts):
codex mcp add vaultdb --url http://127.0.0.1:8765/mcp --bearer-token-env-var VAULTDB_TOKEN
VAULTDB_TOKEN="$(cat /path/to/vault/.vaultdb/server.token)" codex
```

`vaultdb serve` prints both HTTP commands at startup as `[help]` lines, with
its real address and token path filled in.

**Claude Desktop and other MCP clients**, in their JSON configuration:

```json
{
  "mcpServers": {
    "vaultdb": {
      "command": "/absolute/path/to/vaultdb",
      "args": ["-C", "/absolute/path/to/vault", "serve", "--stdio"]
    }
  }
}
```

### Tools

| Tool | Kind | What it does |
|---|---|---|
| `vault_info` | read | Note count, folders, every frontmatter property with how often it is used, its kinds and common values, common tags, unresolved links, conflict copies. Agents should call this first. |
| `query` | read | One VaultDB SQL `SELECT`. The tool description documents the dialect. Arguments: `sql`, optional `limit` (default 100, max 1000) and `params` (values for `?` or `:name` placeholders). |
| `grep` | read | Fallback: lines containing an exact substring, or matching a regular expression (`regex: true`). Arguments: `pattern`, optional `regex`, `case_sensitive`, `where`, `context` and `limit`. Hits look like search hits; counts and `truncated` say how many matches exist. |
| `search` | read | Full-text search. Arguments: `query`, optional `where` (SQL condition), `limit` and `match` (`all` or `any`). Each hit says where it matched. If nothing matches in full, the result is `partial`, with each group's note count and an `explanation`. |
| `changes` | read | Files created, modified, deleted or moved since a cursor, each marked `vaultdb` or `external`, oldest first. Arguments: `since` (a cursor; leave it out to get the current one), optional `folder`, `limit` and `wait` (seconds, at most 60: wait for a change). `reset` means the cursor cannot be continued: read again, then follow from the new cursor. See [`changes`](docs/JSON-API.md#changes). |
| `read_notes` | read | Several notes in one call (at most 20 `paths`, optional `part`), each as `read_note` returns it. Paths that cannot be read are listed under `errors`; the rest are still returned. |
| `read_file` | read | Look at an image (PNG, JPEG, GIF, WebP): the image itself, scaled so its longer side is at most `size` (128–2048, default 1024). Over MCP it is image content, so agents see it. |
| `sign_url` | read | A link a browser can open without the token: one file (image, video, audio, PDF, …), optionally scaled or pinned to a revision, for an hour by default and a day at most. Needs the HTTP server. |
| `read_note` | read | A file's content, properties and revision. `"part": "body"` returns only the text after the frontmatter, so clients never strip it themselves. For an image, PDF or other binary file: its size, type, image dimensions, the notes linking to it, and its revision (`file`). |
| `update_properties` | write | Set and/or remove properties: `path`, `expected_revision`, `set` (JSON values, written as YAML of the same type), `remove`. |
| `edit_body` | write | Edit the body without rewriting the rest: `path`, `expected_revision`, `edits` (`set_task`, `append`, `replace_section`, `replace_text`; see [Editing note bodies](#editing-note-bodies)). Returns the new revision and the lines each edit wrote. |
| `create_note` | write | `path`, optional `properties` and `body`. Fails if the file exists. |
| `move_note` | write | Move or rename a note, attachment or folder and update every link to what moved: `path`, `new_path` (a note keeps its extension, and goes into an existing folder or one ending in `/`; for a folder, its own new path), optional `expected_revision` (files only) and `allow_unfixed_links`. Returns the notes whose links changed and `other_mentions` of the old name. See [Moving, renaming and deleting](#moving-renaming-and-deleting). |
| `delete_note` | write | Move a file or folder to the vault's `.trash/` (a file also `permanent: true`): `path`, optional `expected_revision`. Returns the notes that still link to it. |
| `batch` | write | Several changes as one transaction, all or none: `steps`, each the arguments of `update_properties`, `edit_body`, `create_note`, `replace_note` or `delete_note` plus `op`. See [Several changes at once](#several-changes-at-once). |
| `attach_file` | write | Add an image, PDF or other file at exactly `path` (never replacing anything): `content_base64` (at most 16 MB), optional `embed_in` + `note_revision` (+ `heading`) to embed it in a note in the same change. See [Attachments](#attachments). |
| `replace_file` | write | A new version of an attachment, same path and type: `path`, `content_base64`, `expected_revision`. The old version is kept in `.trash/`. |
| `replace_note` | write | Rewrite a whole note: `path`, `content`, `expected_revision`. |

- Every change to an existing note needs the revision from `read_note`.
- Failures come back as tool errors that say what to do next. For a conflict,
  that is to read the note again and retry.
- The server works with Claude Code's current MCP protocol (2026-07-28) and
  with the official Python SDK.

### JSON API

The same operations, with the same arguments and results:
`POST /api/<tool name>` with a JSON object. `GET /api` lists them. The full
reference, with every operation, error and header, is
[`docs/JSON-API.md`](docs/JSON-API.md).

`GET /files/<path>` returns any file's bytes, streamed, with range requests
so video players can seek. `sign_url` makes a link to one file that works
without the token for a limited time, so web pages can use vault images,
videos and PDFs in `<img>`, `<video>` and `<iframe>`. `?size=N` returns an image scaled down (cached
in `.vaultdb/thumbs/`, never in the vault). The ETag is the file's revision,
and `?rev=` pins one. `PUT /files/<path>` uploads a file of up to 4 GB as raw
bytes. It needs `If-None-Match: *` to create or `If-Match: "<revision>"` to
replace, so nothing is overwritten blindly. For large files over unreliable
connections, `/uploads` takes resumable uploads with the standard
[tus](https://tus.io) protocol, so existing tus clients work unchanged. See
[Files and images](docs/JSON-API.md#files-and-images).

```sh
TOKEN=$(cat ~/Notes/.vaultdb/server.token)
curl -s localhost:8765/api/query -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
     -d '{"sql": "SELECT basename, status FROM documents WHERE type = '\''project'\'' ORDER BY 1"}'
# {"columns":["basename","status"],"rows":[["Alpha","active"],["Beta","paused"]],"truncated":false}
```

Errors are `{"error": {"kind": ..., "message": ...}}` with an HTTP status:

| Status | Meaning |
|---|---|
| 400 | Bad request (bad SQL, invalid path, refused edit, …) |
| 401 | Missing or wrong token |
| 403 | Host or Origin is not a loopback name |
| 404 | Not found |
| 409 | Conflict |
| 503 | Busy |

## The experiment tools (`tools/`)

VaultDB is built empirically: each risky design question was settled by an
experiment on real vaults before the core was written. The `tools/` directory
keeps those experiments runnable, so their conclusions can be re-checked when
something changes: a library upgrade, a new editor, another filesystem.

The core crates contain what the experiments concluded. Each tool has a README
with its commands. Each experiment has a report in [`docs/spikes/`](docs/spikes)
with its question, method, measurements and decision, and each decision is
logged in [`docs/BLUEPRINT_REQUIREMENTS.md`](docs/BLUEPRINT_REQUIREMENTS.md) §6.

| Tool | Question it answered | Decision |
|---|---|---|
| [`fm-lab`](tools/fm-lab) | Can Rust edit YAML frontmatter without losing comments and formatting, without a Python helper? It runs randomized edits on every note of a vault, checks each result by re-parsing, and cross-checks with `ruamel.yaml` (`oracle.py`). | **D1:** yes, with `saphyr-parser` and a span editor; unsupported constructs are refused. [Report](docs/spikes/01-frontmatter-editor.md) |
| [`query-lab`](tools/query-lab) | SQLite or DuckDB for the index, and can a SQL dialect have schema-less, late-typed properties? It generates messy vaults, rewrites VaultDB SQL, runs a query suite on both engines and benchmarks them. | **D2:** SQLite, with properties as JSON and the dialect rewritten by `sqlparser-rs`. [Report](docs/spikes/02-query-engine.md) |
| [`fts-lab`](tools/fts-lab) | SQLite FTS5 or Tantivy for full-text search, in English and Spanish? It evaluates judged queries and runs benchmarks. | **D3:** FTS5 with a custom Rust tokenizer that indexes stems and accent-folded words. [Report](docs/spikes/03-full-text-search.md) |
| [`write-lab`](tools/write-lab) | Can VaultDB lock notes against editors, and if not, how does it write without losing their saves? It observes how editors save, races write strategies against simulated editors, crash-tests multi-file transactions and measures hashing cost. Linux only. | **D4:** no locks on notes (editors replace files). Verify-and-swap writes, conflict copies, journaled transactions, blake3 revisions. [Report](docs/spikes/04-locking-and-safe-writes.md) |
| [`mcp-lab`](tools/mcp-lab) | Is the Rust MCP SDK (`rmcp`) good enough to serve agents in-process over stdio and HTTP? It was tested with Claude Code and the Python SDK. | **D5:** yes, with no adapter process. Superseded by `vaultdb serve`. [Report](docs/spikes/05-mcp-rmcp.md) |

Build any of them with `cargo build --release -p <tool>`. `query-lab` and
`write-lab` also build as libraries.

## Repository layout and development

```text
crates/
  vaultdb-frontmatter/  lossless frontmatter parsing and verified edits (D1)
  vaultdb-core/         vault scanning, revisions, note parsing, link resolution, body edits
  vaultdb-index/        the SQLite index: sync, VaultDB SQL, full-text search (D2, D3, D6, D7)
  vaultdb-write/        verified writes, conflict copies, the vault lock (D4)
  vaultdb-engine/       the one API over index and writes (D8)
  vaultdb-server/       MCP, JSON API, file watcher (D5, D9)
  vaultdb-cli/          the `vaultdb` binary
tools/                  experiment tools (above)
tests/fixtures/         small committed vaults with hard cases
docs/                   blueprint, requirements and decision log, tech-stack analysis, spike reports
```

```sh
cargo test                     # all tests (on copies of the fixture vaults)
cargo clippy --all-targets
cargo fmt
```

The design follows a written blueprint:

- [`docs/BLUEPRINT.md`](docs/BLUEPRINT.md): the design itself. It is long; use
  [`BLUEPRINT_INDEX.md`](docs/BLUEPRINT_INDEX.md) and
  [`BLUEPRINT_TOPICS.md`](docs/BLUEPRINT_TOPICS.md) to find sections.
- [`docs/BLUEPRINT_REQUIREMENTS.md`](docs/BLUEPRINT_REQUIREMENTS.md): the hard
  constraints, the MVP list and the decision log.
- [`docs/CHOOSING-TECH-STACK.md`](docs/CHOOSING-TECH-STACK.md): why Rust and
  these libraries.

## Limitations

- **Platforms:** built and tested on Linux. Atomic-swap writes need Linux's
  `renameat2`. Elsewhere, and on network filesystems, VaultDB falls back to a
  checked rename, which has a small window it detects only after the fact.
- **Editing:**
  - Moves update the links the parsers read. Mentions in HTML, plugin syntax
    or plain text are reported, not changed. Notes renamed outside VaultDB (in
    a file manager, or by `git mv`) get no link updates; Obsidian, likewise,
    updates links only for renames made inside Obsidian.
  - A move that rewrites links in other notes needs `renameat2` (Linux, local
    filesystems); elsewhere it is refused and nothing changes.
  - Body edits cover tasks, sections and exact text. Obsidian's custom task
    statuses (`[/]`, `[-]`) are not recognized as tasks.
- **Search:** typos are not matched; when a word matches no note, search
  suggests close spellings from the vault instead.
- **Links:** block references (`^id`) and heading targets are stored but not
  checked. Note aliases are not used for resolution.
- **Server:** HTTP is for this machine only: there is no TLS, and it never
  listens beyond loopback. To run it on a server as the store of another
  application, see [`docs/DEPLOYMENT.md`](docs/DEPLOYMENT.md).

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Security problems go through
[SECURITY.md](SECURITY.md), never a public issue.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT License ([LICENSE-MIT](LICENSE-MIT))

at your option. Unless you explicitly state otherwise, any contribution
intentionally submitted for inclusion in VaultDB by you, as defined in the
Apache-2.0 license, shall be dual licensed as above, without any additional
terms or conditions.
