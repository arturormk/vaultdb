# fm-lab

Experiment tool for `vaultdb-frontmatter`. See `docs/spikes/01-frontmatter-editor.md` for results.

    cargo build --release -p fm-lab
    B=./target/release/fm-lab

    $B survey <vault>       # constructs in use, parse failures
    $B dump <file.md>       # parsed model and value tree of one file
    $B torture <vault> [--seed N] [--ops N] [--oracle cases.jsonl] [--write]

`torture` applies random edits to every Markdown file (skipping `.obsidian`, `.trash`,
`.git`, `node_modules`, `.venv`, `target`). It uses many awkward values: YAML 1.1
booleans, numbers, dates, wikilinks, indicator characters, control characters,
CRLF, nested lists and maps. Each edit is checked twice:

- **by the library itself** (re-parse and compare with the expected value tree), and
- **by the lab** (bytes before and after the property's region are unchanged).

Without `--write` nothing is written. **`--write` modifies the vault: only use it on a copy.**

## Independent check with ruamel.yaml

    $B torture <vault> --oracle /tmp/cases.jsonl
    uv run --no-project --with ruamel.yaml python -I tools/fm-lab/oracle.py /tmp/cases.jsonl

`oracle.py` loads the original and edited frontmatter of each file with ruamel.yaml
(safe loader, YAML 1.2) and compares the result with the value tree our model expects.

## Corpora

- `tests/fixtures/frontmatter-vault/`: committed synthetic vault with hard cases.
  `cargo test` runs 50 torture seeds on it (`tests/fixture_vault.rs`).
- `__test_vault/`: a local copy of a real vault. Not committed, and free to destroy.
