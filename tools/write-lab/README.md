# write-lab

Locking and safe-write experiments for VaultDB (spike 4,
`docs/spikes/04-locking-and-safe-writes.md`). Linux only: it uses `renameat2`
and inotify.

## Commands

```sh
cargo build --release -p write-lab
B=target/release/write-lab
S=target/write-lab-scratch      # NOT under /tmp: vim skips its backup-rename save there

# How programs save a file, while we hold flock on it (vim, nvim, sed, perl,
# python, node, cp, rsync, git…). Markdown table.
$B editors --dir $S

# Watch an interactive editor (VS Code, Obsidian) save a file, while holding a lock on it.
$B observe path/to/note.md --secs 60

# flock behaviour: contention, SIGKILL release, per-open-file semantics,
# flock vs fcntl, lock on a document that is then replaced by rename.
$B locks --dir $S

# Verified writes vs an uncooperative external writer, per strategy.
$B race --dir $S --secs 5 [--strategy verify-exchange] [--writer inplace] [--ext-pause-us 20000]

# Multi-file transaction: crash after every step, recover, check the vault is
# all-old or all-new; then an external edit during the transaction.
$B txn-crash --dir $S

# Durable write latency; hashing cost over a vault.
$B write-bench --dir $S
$B hash-bench __test_vault
```

`cargo test -p write-lab` runs the deterministic parts (`txn-crash`, `locks`).

The crate is also a library (`src/lib.rs`), used by `mcp-lab`.

## Write strategies (`src/cas.rs`)

All of them verify the expected revision (`blake3:<hex>`). They differ in what
can be lost when an external program writes between the check and the write.

| Strategy | Write | Window check |
|---|---|---|
| `inplace` | truncate + write on the verified fd | none |
| `inplace-checked` | same | after: is the fd's inode still at the path? |
| `rename` | temp + `rename` | none |
| `rename-checked` | temp + `rename` | before: path inode; after: re-read the old inode |
| `exchange` | temp + `RENAME_EXCHANGE` | after: hash the displaced file, swap back on mismatch |
| `verify-exchange` | temp, verify, `RENAME_EXCHANGE` | before: hash; after: hash the displaced file |

## External writers (`src/race.rs`)

`inplace` (Obsidian, VS Code, `cp`, `open('w')`), `inplace-slow` (chunked), `rename`
(temp + rename: sed, rsync, atomic writers), `backup-rename` (vim/nvim: original
renamed to `name~`, new file created).

## Transactions (`src/txn.rs`)

Journal in `.vaultdb/transactions/<id>.journal`, vault lock in
`.vaultdb/locks/write.lock`, temps as `.vaultdb-<id>-<i>.tmp` beside each target.
Recovery compares what is on disk with the planned hashes, so it does not depend on
per-step journal records. See the spike report for the protocol.
