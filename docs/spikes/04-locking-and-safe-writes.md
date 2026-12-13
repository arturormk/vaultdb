# Spike 4: Locking, safe writes and transaction recovery

Date: 2026-12-13. Status: **concluded on Linux**; decision logged as **D4** in
`BLUEPRINT_REQUIREMENTS.md` §6. Obsidian measured manually; VS Code still
pending (see "Not covered").
Addresses: tech-stack spike #3 (`CHOOSING-TECH-STACK.md` §7), requirement R11;
blueprint §7, §18, §19, §20, §21, §29, §33.5, §33.6, §36.6, §36.7; constraints C12, C14.

## Question

Can VaultDB lock documents against editors that save them while it writes?
If not, how does it write without silently overwriting an external change?
And how does it make a multi-file write atomic for its own clients and recoverable
after a crash? The tech-stack proposal assumed `std::fs::File::lock`, a vault lock
file and our own journal, and left the content hash open (blake3 or SHA-256).

## What was built (`tools/write-lab`)

- **`editors`**: saves a file with real programs (vim, nvim, sed, perl, Python,
  Node, `cp`, `rsync`, `git checkout`) while holding `flock` on it, and records
  how each one saves (same inode or replaced, inotify events), whether the lock stopped it,
  and whether permissions survived. **`observe`** does the same for an
  interactive editor (Obsidian, VS Code).
- **`locks`**: `flock` semantics that a cooperative protocol depends on.
- **`race`**: a VaultDB writer and an uncooperative external writer hammer the same
  file. The external writer appends a numbered line on each save, so any line
  missing at the end (and not in a conflict copy) was **silently lost** by a
  VaultDB write. Six write strategies × four external save styles.
- **`txn-crash`**: a five-file transaction (three edits, one create, one delete,
  across two directories) is killed (`abort()`) after **every** durable step, then
  recovered; the vault must be exactly all-old or all-new. Then an external edit is
  injected between preparation and the swaps.
- **`write-bench`**, **`hash-bench`**: cost of durable writes and of hashing a
  real vault (`__test_vault`, 3,023 files, 2.4 GB, 792 Markdown notes).

Linux 6.8, btrfs on NVMe, Rust 1.99, release builds.

## Findings

### 1. How programs save: half of them replace the file

| Program | How it saves | Lock held on the document afterwards |
|---|---|---|
| **Obsidian** (desktop, Linux; body text and Properties edits) | in place (`modify`, `close_write`; same inode) | still on the file |
| vim, nvim (defaults) | **replaced**: old file renamed to `note.md~`, new file written, backup deleted | on the old inode (orphaned) |
| vim `backupcopy=yes` | in place | still on the file |
| sed -i, perl -pi, rsync, Python `os.replace` | **replaced**: temp file renamed over | orphaned |
| git checkout | **replaced**: unlink + create | orphaned |
| Python `open('w')`, Node `fs.writeFile`, `cp`, shell `>>` | in place (truncate, write) | still on the file |

- **No program was stopped or slowed by the lock.** Linux locks are advisory, and
  mandatory locking was removed from the kernel (5.15).
- Replacing writers leave a lock on an inode that is no longer in the vault: a
  second process locking the path gets a lock on the new file at once.
- Replacing writers change the inode. Hard links and extended attributes are lost.
  The mode survives in most tools (it didn't with `git checkout` or a plain
  `os.replace`). VaultDB's own replacing writes copy the mode; hard links inside a
  vault are rare and are not preserved.
- **Gotcha found on the way:** vim does not use its backup-rename save for files
  under `/tmp` (`backupskip`). Editor experiments must run outside `/tmp`, or they
  measure the wrong behaviour.
- Obsidian was measured with `write-lab observe` while a person edited the note
  (body text and the `qty` property): 9 autosaves in 35 s, roughly 2–3 s apart
  while typing, each one an in-place write to the same inode, with no temp or
  backup file. So VaultDB may read an Obsidian note mid-save; the revision check
  then sees a mismatch and the write fails as a conflict, which is the intended
  behaviour.
- vim (not nvim, not Obsidian) creates `.note.md.swp` while a file is open. It is a
  "being edited" signal that VaultDB could surface, but not one to rely on.

**Conclusion: locking documents protects nothing against editors** and would
create a false sense of safety. On Windows it would be harmful: `LockFileEx` locks
are mandatory, so a locked note would fail to load or save in Obsidian (to verify
when Windows is supported).

### 2. `flock` on a lock file is a good cooperative lock

| Check | Result |
|---|---|
| Held by another process, `try_lock` | WouldBlock |
| Holder killed with SIGKILL | released immediately (~10 µs): no stale lock to detect |
| Same process, second `open` of the lock file | WouldBlock (`flock` is per open file, unlike `fcntl` locks) |
| `flock` held, other process takes an `fcntl` lock | succeeds: the two lock types are independent on Linux |

So the vault lock is `flock` (`std::fs::File::lock`) on `.vaultdb/locks/write.lock`,
and the cooperative protocol (§21) must say *flock*. Python's `fcntl.flock` and
the `flock(1)` command are compatible; `fcntl.lockf` is not. Release on process
death removes most of §21's "abandoned lock" problem; a PID/host note inside the
lock file is still useful for diagnostics. (NFS emulates `flock` with `fcntl`
locks, which changes these semantics: see "Not covered".)

### 3. Verified writes: verify, then swap with `RENAME_EXCHANGE`, then check what was displaced

Since editors cannot be locked out, the safety of a write comes from how
VaultDB replaces the file. Six strategies were compared (all verify the
expected blake3 revision first; see `tools/write-lab/README.md`). Race results, 5 s per
cell, external writer saving every 0–20 ms (far faster than a person):

| External writer | inplace | inplace-checked | rename | rename-checked | exchange | **verify-exchange** |
|---|---|---|---|---|---|---|
| in place (Obsidian, VS Code style) | 330 (2) | 59 (1) | 2 (2) | 0 | 2 (1) | **0** |
| in place, slow (chunked) | 271 (1) | 283 (1) | 0 | 0 | 0 | **0** |
| rename over (sed, rsync, atomic) | 300 (1) | 453 (1) | 235 (124) | 1 (1) | 2 (1) | **0** |
| backup rename (vim, nvim) | 0 | 479 (1) | 212 (117) | 0 | 0 | **0** |

Cells: external lines lost silently (loss events). One event can erase hundreds of
lines, because the external writer keeps building on the damaged file.

Longer runs of the three best candidates (20 s per cell, two paces of the external
writer; external saves per cell: ~1,900 at 0–20 ms, 6,000–17,000 at 0–2 ms):

| External writer | Pace | rename-checked | exchange | **verify-exchange** |
|---|---|---|---|---|
| in place | 0–20 ms | 0 | 3 (3) | **0** |
| in place, slow | 0–20 ms | 0 | 2 (2) | **0** |
| rename over | 0–20 ms | **28 (28)** | 1 (1) | **0** |
| backup rename | 0–20 ms | 0 | 1 (1) | **0** |
| in place | 0–2 ms | 0 | 252 (36) | **0** |
| in place, slow | 0–2 ms | 0 | 169 (19) | **0** |
| rename over | 0–2 ms | 0 | 485 (149) | **0** |
| backup rename | 0–2 ms | 0 | 343 (129) | **0** |

At 0–2 ms the external writer changes the file faster than a durable VaultDB write
completes (12 ms, below), so nearly every VaultDB write ends in a conflict. That
is the correct outcome: the external content stays, or is kept in a conflict copy.

What each result shows:

- **Never write in place.** It loses data even with a perfect revision check: a
  reader that loads the file between our truncate and our write sees it empty
  or half-written, and if it saves later it writes that back. Obsidian reloads notes
  when they change on disk, so this can really happen. In-place writes also go to an
  orphaned inode when an editor has just replaced the file (`orphaned` column of the
  raw results: hundreds per run), and the plain variant reports them as successes.
- **A plain `rename` over the target is not enough.** Anything saved between
  the check and the rename is deleted with no trace (hundreds of events).
- **`rename-checked`** (check the path's inode just before the rename, re-read the
  old inode after) catches in-place writes in the window and saves them as conflict
  copies. A *replacing* save landing in the microseconds between the inode check
  and the rename is still lost silently (28 times in one 20 s run).
- **`exchange` alone** swaps first and verifies afterwards. Nothing is ever deleted
  unverified, but a rolled-back write is visible at the path for a few microseconds.
  An external writer that reads it then and saves later builds on content that was
  never committed, and loses its own latest change. Rare, but measurable.
- **`verify-exchange`**: write and fsync the temp, check the current revision, then
  `renameat2(RENAME_EXCHANGE)` the temp with the target. The file we replaced is
  now at the temp path, not deleted: hash it. If it is what we verified, commit.
  If not, swap back, and keep our proposal as a `Name.conflict.<UTC>.md` copy (§18.3).
  The pre-check rejects nearly all conflicts before anything is visible. The
  post-check closes the remaining window **without losing anything**, because
  `RENAME_EXCHANGE` never unlinks the file it displaces. **Zero silent losses in
  every run.**
- **Late writers.** A program that opened the old file before the swap can still
  write to it afterwards. The displaced file is therefore kept open for a short
  grace period and hashed again before it is deleted. If it changed, it is kept as a
  conflict copy and the event reported. (Two such cases were caught with the plain
  `exchange` strategy; none with `verify-exchange`.)

`RENAME_EXCHANGE` is Linux ≥ 3.15 on local filesystems (ext4, btrfs, xfs, tmpfs,
f2fs). It is not available on NFS, SMB or most FUSE filesystems. VaultDB probes for
it at startup (`fsx::supports_exchange`) and falls back to `rename-checked`,
documenting the weaker guarantee there. macOS has the same operation
(`renamex_np(RENAME_SWAP)` on APFS). Windows has `ReplaceFileW` with a backup file,
which gives a similar "displaced file kept" result (to verify).

### 4. Multi-file transactions: swap, verify, roll back from the state on disk

Protocol (implemented in `tools/write-lab/src/txn.rs`):

1. Take the vault lock (`flock` on `.vaultdb/locks/write.lock`). Sort the files
   (deterministic order).
2. Verify every expected revision (cheap early conflict).
3. Write the plan to `.vaultdb/transactions/<id>.journal`: per file the kind
   (write, create, delete), path, temp path, expected and new revision. fsync it
   and the directory.
4. Write each new content to a temp `.vaultdb-<id>-<i>.tmp` **in the target's own
   directory** (same filesystem, so renames work). fsync temps and directories.
   Journal `prepared`.
5. Apply: edits by `RENAME_EXCHANGE` (displaced content checked), creates by
   `RENAME_NOREPLACE`, deletes by renaming the file to its temp (content checked).
   Any mismatch → keep the proposal as a conflict copy, roll everything back, report
   the conflict.
6. fsync the directories. *(Update and publish the derived index here.)*
7. Journal `committed`: **the commit point**.
8. Delete temps (the old contents) and the journal; release the lock.

**Recovery reads the files, not a step log.** For each unfinished journal, it
compares what is at each target and temp path with the planned revisions:
- the target holds our new content and the temp something else → swap back;
- the temp holds our proposal (possibly half-written) → delete it;
- a delete was applied → rename the file back;
- the target changed again after our swap → keep the old content as a conflict
  copy and report it (never guess).

Without `committed` it rolls back; with it, it only cleans up. Because the state is
recomputed, a crash *between* any two system calls is handled like a crash at a
step boundary, and the journal needs only three records (plan, prepared,
committed).

Results:

| Crash after | After recovery |
|---|---|
| journal, each temp (4), prepared, each swap (5), dirs synced | **all old**, nothing left behind |
| committed, each cleanup (4), done | **all new**, nothing left behind |
| (no crash) | all new |

An external edit to one file between `prepared` and the swaps: the transaction
fails with a conflict on that file. Every file already swapped is restored, the
external edit stays in place, and the proposal is saved as `b.conflict.<UTC>.md`.
This is acceptance test §36.7 (interrupted transaction → recovery, never silent
success) and §36.6 (conflict safety) for VaultDB's own writes.

What the transaction does **not** give: external programs can see a
half-applied transaction for the duration of the swaps (microseconds to
milliseconds). That is the "uncontrolled external readers" case in §20. VaultDB clients do
not see it: writes are serialized by the vault lock, and the index is published
only at the commit point.

`abort()` simulates a process crash, not a power loss. Durability after power
loss relies on the fsync order above (temps and directories before `prepared`,
directories before `committed`). It has been reasoned through, not tested.

### 5. Content hash: blake3

| `__test_vault` | Files | Size | stat | read | blake3 | SHA-256 (`sha2`) |
|---|---|---|---|---|---|---|
| Markdown | 792 | 14.2 MB | 1 ms | 6 ms | **4.8 ms** (2.9 GB/s) | 61 ms (0.23 GB/s) |
| All files | 3,023 | 2.4 GB | 5 ms | 375 ms | **620 ms** (3.8 GB/s) | 10.0 s (0.24 GB/s) |

Single-threaded. blake3 is about 15× faster than SHA-256 here, which makes a full
rehash of all Markdown notes (5 ms) cheaper than reading them. Revisions are
`blake3:<hex>`. SHA-256 is kept only where interoperability matters (e.g. a
`source_hash` that other tools should check, §13). mtime and size remain the cheap
pre-check (§18.1, §22).

### 6. Cost of durable writes

btrfs on NVMe: a single verified write (temp fsync + directory fsync) takes a
median of **12 ms**. The five-file transaction takes **70 ms**. fsync dominates. This fits the
blueprint's "correctness over write throughput" (§20); batching several documents
into one transaction is how throughput would improve.

## Guarantees VaultDB can state (Linux, local filesystem)

As required by §19 ("the capabilities and limitations of each supported environment
should be documented"):

| Who writes | Guarantee |
|---|---|
| VaultDB clients | Writes serialized by the vault lock; multi-file transactions all-or-nothing, including after a crash; never visible half-done through VaultDB. |
| Cooperating programs (take `flock` on `.vaultdb/locks/write.lock`) | Same serialization as VaultDB clients. |
| Uncooperative editors and tools | VaultDB never overwrites content it did not verify. A change that races with a VaultDB write is either kept at the path (the VaultDB write fails with a conflict) or kept as a conflict copy and reported. External readers may briefly see a half-applied multi-file transaction. |
| Network / FUSE filesystems (no `RENAME_EXCHANGE`) | Weaker: a replacing save in a microsecond window can be lost. To be documented per filesystem. |

## Decision

**D4.** VaultDB never locks or writes documents in place. It writes with
**verify-exchange**: fsync a temp file beside the target, check the expected
revision, `renameat2(RENAME_EXCHANGE)`, then hash the displaced file. A mismatch
swaps back and keeps the proposal as a `Name.conflict.<UTC>.md` copy. The displaced
file is re-checked after a short grace period before it is deleted. Multi-file transactions use the vault lock
(`flock` on `.vaultdb/locks/write.lock`), a journal of plan, `prepared` and
`committed` records under `.vaultdb/transactions/`, temps in each target's
directory, and recovery that compares files on disk with the planned revisions.
Revisions are `blake3:<hex>`. Where `RENAME_EXCHANGE` is missing, VaultDB falls
back to a checked rename and documents the weaker guarantee.

Consequences for open decisions:

- §19 native locking: settled. Lock files, not documents.
- §20 transactions: the protocol above is the first implementation.
- §7/§18.1 content hash: blake3.
- §21 cooperative protocol: start with "take `flock` on `.vaultdb/locks/write.lock`".
- §29 operational directory: the journal can live anywhere, but transaction temps
  must be on the vault's filesystem. Putting them next to each target satisfies
  this even if `.vaultdb/` moves outside the vault.

## Not covered (next steps)

- **VS Code saves** (manual): run `write-lab observe <note>` and save from VS Code.
  Like Obsidian (measured: in place) it is an Electron app, so in place is
  expected. It decides nothing: verify-exchange is safe against both styles.
- **Windows, macOS, NFS/SMB, Syncthing, Git operations on many files**: not
  measured. The protocol depends on an atomic swap (or a backup-producing replace)
  and on `flock`-like lock files. Each needs a check before it is supported.
- **Power-loss durability**: only reasoned (fsync ordering).
- **Index publication** inside the transaction (step 6) belongs to the index
  work.
- **Conflict copies** are created but not yet excluded from queries (§18.3); that
  is the indexer's job (by name pattern).
- **Temp names** use a fixed-length pattern (`.vaultdb-<id>-<i>.tmp`), so long
  note names cannot exceed `NAME_MAX`. They are hidden (dot) files, which Obsidian
  ignores, and `*.tmp` is in `.gitignore`.

## Reproduce

```sh
cargo test -p write-lab
cargo build --release -p write-lab
B=target/release/write-lab; S=target/write-lab-scratch
$B editors --dir $S
$B locks --dir $S
$B race --dir $S --secs 5
$B txn-crash --dir $S
$B write-bench --dir $S
$B hash-bench __test_vault
```
