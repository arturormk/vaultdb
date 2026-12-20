# Deploying VaultDB

This guide is for administrators running `vaultdb serve` on a Linux server, as the store of
another application. Commands run as root unless they say otherwise.

**VaultDB is standalone.** It needs no other program: one binary, one folder of Markdown
files, and the index it keeps beside them in `.vaultdb/`. On your own computer you run it
directly or let an agent start it (see the [README](../README.md#the-mcp-server-and-json-api)).
On a server it is a backend: some application calls it, and that application, not VaultDB,
faces users.

This guide uses one such application as its example:
[Sideband](https://github.com/arturormk/sideband), a collaboration server whose posts and files
live in a vault, deployed behind NGINX and
[LoginProxy](https://github.com/arturormk/loginproxy). Their own guides are the procedure for
that deployment:

- LoginProxy's `docs/DEPLOYMENT.md`: NGINX, LoginProxy, users, sockets and sign-in;
- Sideband's `docs/DEPLOYMENT.md`: Sideband and its VaultDB, one vault at a time, with the
  unit files in Sideband's `deploy/`.

This guide does not repeat their steps. It explains VaultDB's part, what holds for any
application that uses VaultDB the same way, and what to change when yours is not Sideband.

## What VaultDB is on a server

`vaultdb serve` is a local service for trusted programs. By design it has:

- **no web interface and no user accounts.** It knows one credential, the vault's token,
  and whoever holds it can read and write the whole vault;
- **no TLS, and no address but loopback.** It listens on `127.0.0.1` and refuses to bind
  any other address. It refuses requests whose `Host`, or `Origin` if present, is not
  `localhost`, `127.0.0.1` or `::1` (403), which also stops DNS rebinding;
- **one vault per process.** Several vaults are several processes, each on its own port.

So VaultDB is **never put behind NGINX or LoginProxy**, and never given a public route. An
application that serves people (signs them in, decides what each may do, renders pages)
sits in front of it and is VaultDB's only client. That is what Sideband does.

## The arrangement, with Sideband

```
client ──TLS──> NGINX ──unix──> LoginProxy ──unix──> sideband@myproject ──127.0.0.1:8765──> sideband-vaultdb@myproject
                                                         │                                      │
                                                         │ the only VaultDB client,             │ vaultdb serve:
                                                         │ with the vault's token               │ /srv/sideband/myproject
```

- **NGINX and LoginProxy** terminate TLS, sign people and agents in, and pass Sideband
  their identity. They know nothing of VaultDB.
- **Sideband** decides what each user may do, and calls VaultDB's JSON API as itself. It
  records who wrote what in the notes it writes.
- **`sideband-vaultdb@myproject`** runs `vaultdb serve` for one vault, as the same system
  user as Sideband, on a loopback port of its own.

Every hop that trusts the previous one must be unreachable by anyone else: that is the
security model of LoginProxy's and Sideband's guides. For VaultDB's hop it means one thing:
**only the application has the token.**

## Running `vaultdb serve` for an application

This is what Sideband's deployment does for VaultDB, in general terms. Names in brackets are
Sideband's.

### The system user

Run VaultDB as the user that owns the vault [`sideband`]. The vault folder is 0700 and owned
by it [`/srv/sideband/<project>`]. Anything else that writes into the vault (a sync tool,
an editor) must run as that user too, or leave the files readable and writable by it.

The application runs either as the same user, and reads the token from the vault, or as
another user with a way to fetch it (below).

### Build and install

VaultDB is a single Rust binary, with rustls and bundled SQLite: the server needs no OpenSSL
or SQLite libraries.

**From a package.** Each [release](https://github.com/arturormk/vaultdb/releases) has `.deb`
and `.rpm` packages for x86_64 and arm64, built against glibc 2.34 (Debian 12, Ubuntu 22.04,
RHEL 9 and its rebuilds, or newer). Check the download against the release's `SHA256SUMS`:

```sh
apt install ./vaultdb_1.1.0-1_amd64.deb        # or: dnf install ./vaultdb-1.1.0-1.x86_64.rpm
```

The package installs **`/usr/bin/vaultdb`**; a build from source is usually installed in
`/usr/local/bin/`. The unit below runs `vaultdb` by its bare name, which systemd looks up in
`/usr/local/bin` and then `/usr/bin`, so it works with either. The package installs no
service, user or vault; those stay the application's (here, Sideband's). Upgrades go through
the package manager.

**From source.** Build it with Rust ≥ 1.91 on the server, or on a Linux machine with the
same architecture and a glibc no newer than the server's:

```sh
git clone https://github.com/arturormk/vaultdb
cd vaultdb
cargo build --release -p vaultdb-cli
install -m 0755 target/release/vaultdb /usr/local/bin/
```

### The service

One systemd unit per vault, usually a template instantiated with the vault's name. Sideband's
is `deploy/systemd/sideband-vaultdb@.service`; its essentials:

```ini
[Service]
User=sideband
Group=sideband
EnvironmentFile=/etc/sideband/%i.env              # VAULTDB_PORT=8765
ExecStart=vaultdb -C /srv/sideband/%i serve --port ${VAULTDB_PORT}
Restart=on-failure
UMask=0077
ProtectSystem=strict
ReadWritePaths=/srv/sideband/%i                   # VaultDB writes only in its vault
RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6
```

plus the usual hardening (`NoNewPrivileges`, `PrivateTmp`, `ProtectHome`, an empty
`CapabilityBoundingSet`, …). For your own application, copy it and change the user, the
vault path and where the port comes from. Things to know:

- **Ports.** Each vault's VaultDB needs its own port; a second instance on a port in use
  fails to start ("address in use"). Keep the list in one place [the `.env` files:
  `grep VAULTDB_PORT /etc/sideband/*.env`], and give the application the same port
  [`[vaultdb] url` in `<project>.toml`].
- **Everything VaultDB writes is inside the vault**, in `.vaultdb/`: the index, the token,
  the key of signed links, the journals of unfinished transactions, staged uploads and
  scaled images. `ReadWritePaths` can be just the vault.
- **Logs go to stderr**, so to the journal. Crash recovery at startup is reported there
  ("finished N and undid M interrupted change(s)"), as are conflict copies made outside any
  call. `--log <file>` writes them to a file instead.
- **Hidden folders** are not part of the vault, except `.agents`. If the application keeps
  notes in another one, list them with `--include-hidden` (or `VAULTDB_INCLUDE_HIDDEN`).
- **The watcher** keeps the index current when files change on disk. Leave it on (no
  `--no-watch`) whenever anything but the application writes into the vault.

Start it and check it answers:

```sh
systemctl enable --now sideband-vaultdb@myproject
sudo -u sideband sh -c 'curl -s localhost:8765/api -H "Authorization: Bearer $(cat /srv/sideband/myproject/.vaultdb/server.token)"'
# {"version":"1.1.0","operations":[...], ...}
```

On its first start VaultDB creates `.vaultdb/` and indexes the vault. A large vault takes a
few seconds; the application should wait for `GET /api` to answer [Sideband waits up to a
minute].

### The token

- The token is `<vault>/.vaultdb/server.token`, 64 hex characters, mode 0600, owned by the
  vault's user. VaultDB creates it on its first start; restarts reuse it.
- **The loopback port is reachable by every local user; the token is what keeps them out.**
  Never put it in NGINX or LoginProxy configuration, and never give it to a person or an
  agent. Agents use the application, with credentials of their own [LoginProxy access
  tokens], and the application calls VaultDB for them.
- The application should read the file when it starts, and read it again after a 401,
  rather than copying it into its configuration [`token_file`]. An application that runs as
  another user gets it through a command instead [`token_command`], e.g. a `sudo` rule that
  allows exactly `cat` of that file.
- To replace it (it leaked, or someone left with a copy):

  ```sh
  systemctl stop sideband-vaultdb@myproject
  rm /srv/sideband/myproject/.vaultdb/server.token
  systemctl start sideband-vaultdb@myproject     # creates a new token
  ```

  To also replace the key of signed links (`.vaultdb/link.key`), revoking every link made
  before, start the server once with `serve --rotate-token` instead (it rotates both, then
  serves as usual).

### Signed links and files

`GET /files/<path>`, `PUT /files/<path>`, resumable uploads at `/uploads` and signed links
(`sign_url`) all work on loopback only, like the rest of the API. Browsers never reach them
directly: the application streams files to its users through its own routes, with its own
access checks and headers [Sideband serves attachments with a sandbox CSP, `nosniff` and
CORP]. Uploads of up to 4 GB and range requests pass through as long as nothing on the way
buffers or limits bodies (LoginProxy's NGINX snippet takes care of that hop).

## VaultDB on another computer

VaultDB may run where the vault is, and the application elsewhere [Sideband's PLAN.md §2.4].
VaultDB still listens only on that computer's loopback. Make the port reachable from the
application's server over a protected link, and keep the `Host` a loopback name:

```sh
# on the application's server, as its user: 127.0.0.1:8765 here reaches the vault's computer
ssh -N -L 127.0.0.1:8765:127.0.0.1:8765 vault-host
```

A WireGuard link works too, with a forwarder on the vault's computer that sends
`Host: 127.0.0.1`. The token is then fetched over the same link [`token_command`, e.g.
`ssh vault-host cat …/server.token`], and the vault's backups move to that computer. Don't
expose the port any other way: there is no TLS and the token travels in the clear.

## Several vaults on one server

One `vaultdb serve` per vault, each with its own folder, port, token and index; nothing is
shared but the binary. If they all run as one user [`sideband`], a flaw in one process could
read the others' vaults. When vaults must be kept apart on the server, give each its own
system user, as Sideband's guide shows under "Isolation between vaults".

## Edits outside the application

The vault stays an ordinary folder that Obsidian can open. Files changed by a sync tool, an
editor or the `vaultdb` command line are picked up by the watcher within about 100 ms, and
the application sees them through `changes` (each marked `external`). Every VaultDB write
checks the file's revision, so an outside edit is never silently overwritten: the
application gets a conflict, or a conflict copy, and decides what to do [Sideband logs posts
edited this way as `modified outside Sideband` and does not republish them].

The `vaultdb` command line works on a vault while the server runs, as the vault's user:

```sh
sudo -u sideband vaultdb -C /srv/sideband/myproject info
sudo -u sideband vaultdb -C /srv/sideband/myproject index --rebuild   # if the index is ever suspect
```

## State and backups

| Path | Contents | Lose it and |
|---|---|---|
| `<vault>/` | the notes and attachments | the knowledge is gone |
| `<vault>/.vaultdb/` | index, token, key of signed links, transaction journals, staged uploads, scaled images | VaultDB rebuilds the index and makes a new token and key; unfinished uploads are lost |

Back up the vault without `.vaultdb/`: it is derived data (C1), and leaving it out keeps the
token out of backups. A copy taken while VaultDB writes may catch a multi-file change half
done; restore it as files and let VaultDB index them. The application may keep state of its
own that must fit the vault [Sideband's `state.sqlite`, copied before the vault by
`sideband-backup@<project>`]: follow its guide for the order and the restore.

After a restore VaultDB makes a new token at its first start; an application that reads the
token file, or reads it again after a 401, needs nothing else.

## Running it

| Task | How |
|---|---|
| Logs | `journalctl -u sideband-vaultdb@$P` |
| Upgrade | Install the new binary (or package), then `systemctl restart 'sideband-vaultdb@*'`. The application should check the version in `GET /api` [Sideband accepts `1.*`]. The index is rebuilt by itself if its schema changed. |
| Rebuild the index | `sudo -u sideband vaultdb -C <vault> index --rebuild`, while serving: the new index is built beside the old one and copied in. |
| Stop a vault | `systemctl stop sideband-vaultdb@$P`. The vault stays a plain folder. |

## Troubleshooting

| Symptom | Likely cause |
|---|---|
| The unit fails with "address in use" | Another vault's VaultDB, or another program, has the port. |
| The application gets 401 | It has an old token: the file was replaced (`--rotate-token`, a restore) and the application did not read it again. Or it cannot read the file: check the user. |
| The application gets 403 | A forwarder or tunnel sends a `Host` (or `Origin`) that is not a loopback name. |
| The application gets 503 | VaultDB is busy (a long write or rebuild); retry. |
| Outside edits don't show up | The server runs with `--no-watch`, or the edits are in a hidden folder that is not part of the vault (`--include-hidden`). |
| Writes fail with permission errors | Files in the vault were written by another user (a sync tool running as someone else). |

## Before going live

- [ ] VaultDB listens on loopback only, and no NGINX location, LoginProxy route, tunnel or
      forwarder exposes its port to anyone but the application.
- [ ] The token is 0600, owned by the vault's user, read only by the application, and in no
      configuration file, NGINX or LoginProxy entry, agent setting or backup.
- [ ] Each vault has its own port, and the application is configured with the same one.
- [ ] Everything that writes into the vault runs as the vault's user.
- [ ] The vault (without `.vaultdb/`) is backed up off the machine, together with the
      application's own state, and a restore has been rehearsed.
- [ ] The application's and LoginProxy's own checklists pass.
