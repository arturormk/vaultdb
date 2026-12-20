# Changelog

Each release's decisions are recorded in the decision log,
[`docs/BLUEPRINT_REQUIREMENTS.md`](docs/BLUEPRINT_REQUIREMENTS.md) §6 (D1, D2, …).
Within 1.x, changes to the JSON API, the MCP tools and the query relations are
additions only (D30).

## 1.1.0

The first release that is not a release candidate. From this release on, the
compatibility promise of D30 applies: within 1.x, nothing in the JSON API, the
MCP tools or the query relations is renamed or removed, and no meaning or type
changes. Breaking changes need 2.0. The promise does not cover error message
texts (`error.kind` and the status are the contract), row order without
`ORDER BY`, search scores and order, or the layout of `.vaultdb/`.

It is 1.1.0, not 1.0.0. Builds made before the first public release candidate
reported `1.0.0`, so a 1.0.0 could not be told apart from them. Clients that
require at least `1.1.0-rc1` (as Sideband does) accept 1.1.0.

**Install.** Linux packages for x86_64 and arm64 are attached to the release:

```sh
sudo apt install ./vaultdb_1.1.0-1_amd64.deb       # Debian 12+, Ubuntu 22.04+
sudo dnf install ./vaultdb-1.1.0-1.x86_64.rpm      # RHEL/AlmaLinux/Rocky 9+, Fedora
```

They install `/usr/bin/vaultdb` and its documentation, and need glibc 2.34 or
newer. Check a download against `SHA256SUMS`. To build from source, see the
README; `./quickstart.sh deb` and `./quickstart.sh rpm` build the same packages
locally (D43).

**What is in it,** since the work started (all of the minimum implementation
of the blueprint, §34):

- an index of the vault in `.vaultdb/`, derived and rebuildable, kept current
  by a file watcher (D2, D6, D9, D27, D35);
- queries in VaultDB SQL over `files`, `documents`, `properties`, `sections`,
  `links`, `tags`, `tasks` and more, with bound parameters (D2, D7, D10, D26);
- full-text search with stemming in English and Spanish, explanations and
  suggestions when nothing matches, and `grep` (D3, D12, D13, D14);
- verified, lossless writes: targeted property and body edits that keep YAML
  comments and formatting, optimistic concurrency with conflict copies that the
  call that made them reports, moves that update links, deletes, attachments,
  and multi-file transactions with crash recovery (D1, D4, D8, D16, D18–D21,
  D28, D33, D36);
- link resolution as Obsidian does it, including `./` and `../` wikilinks (D40);
- `vaultdb serve`: MCP over stdio and HTTP, a JSON API, files with ranges and
  scaled images, resumable tus uploads, signed links, and a change log with
  cursors (D5, D9, D11, D22–D25, D31, D32, D34, D37);
- deleted text does not stay readable in the index (D41).

**Known limitations:** Linux only (atomic-swap writes and link updates on moves
need `renameat2`); block and heading link targets are not checked; aliases are
not used to resolve links; search does not match typos; HTTP is loopback-only,
without TLS. See the README's Limitations section.
