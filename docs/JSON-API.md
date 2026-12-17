# VaultDB JSON API

The JSON API lets programs read and change an Obsidian-compatible vault over
local HTTP. It offers the same operations as the MCP tools, with the same
arguments and results, because both call the same code
(`crates/vaultdb-server/src/ops.rs`, C19). Use MCP for AI agents and this API
for programs: each call is one stateless `POST` with no session and no
JSON-RPC envelope.

Files travel as plain HTTP beside the operations: `GET /files/<path>` with
ranges and scaled images, `PUT /files/<path>` and resumable tus uploads for
writing, and signed links so browsers can load vault files.

This describes version 1.0 of the API. Within 1.x it changes only by
additions, and `GET /api` reports the server's version: see
[Compatibility](#compatibility).

- [Starting the server](#starting-the-server)
- [Authentication and access](#authentication-and-access)
- [Requests and responses](#requests-and-responses)
- [Errors](#errors)
- [Revisions and concurrency](#revisions-and-concurrency)
- [Files and images](#files-and-images): `GET /files/<path>`, range requests,
  scaled images, [signed links](#signed-links) for browsers, uploads with `PUT`,
  [resumable uploads (tus)](#resumable-uploads-tus)
- [Operations](#operations): [reading](#reading) · [following changes](#following-changes) · [writing notes](#writing-notes) ·
  [moving and deleting](#moving-and-deleting) · [several changes at once](#batch) ·
  [attachments](#attachments)
- [A client in Python](#a-client-in-python)
- [Limits](#limits)
- [Compatibility](#compatibility): what may change within 1.x, and what
  will not

## Starting the server

```sh
vaultdb -C /path/to/vault serve                # port 8765
vaultdb -C /path/to/vault serve --port 9000
```

| Option | Effect |
|---|---|
| `--port N` | HTTP port on 127.0.0.1 (default 8765). |
| `--no-watch` | Don't watch the vault: the index is synced at start only. |
| `--log <file>` | Append the log to a file instead of stderr. |
| `--rotate-token` | Replace the access token (see below) and the key of signed links, revoking every link. |
| `--gateway-socket <path>` | Also serve [LoginProxy](#behind-loginproxy) on this Unix socket. |
| `--public-url <url>` | With `--gateway-socket`: the URL LoginProxy serves the vault at, so signed links made through the socket are absolute. |

At startup the server syncs the index, then starts a file watcher, so changes
made in Obsidian or other editors show up in queries within about 100 ms.
Writes made through the API are in the index when the call returns.

Run **one server per vault**, and have every program and agent that uses the
vault connect to it. The JSON API is at `/api` and MCP at `/mcp` on the same
port. Both share one engine, one index and one serialized write path.

## Authentication and access

Every request, including `GET /api`, needs the vault's token. The one
exception is reading a file through a [signed link](#signed-links).

```
Authorization: Bearer <token>
```

- The token is in `<vault>/.vaultdb/server.token`. It is 64 hex characters,
  and the file is mode 0600, so only the vault's owner can read it.
- The server creates the token on its first start, and restarts reuse it.
  `--rotate-token` replaces it, and clients must then read the file again.
  It also replaces the key of signed links (`.vaultdb/link.key`), so every
  link made before stops working.
- Read the token from the file when your client starts. Don't copy it into
  configuration.

The server also limits who can connect:

- It listens on loopback only (127.0.0.1) and refuses to bind any other address.
- It refuses requests whose `Host`, or `Origin` if present, is not
  `localhost`, `127.0.0.1` or `::1` (any port). This blocks DNS rebinding
  from web pages.

The API is therefore for programs on the same machine running as the same
user. For anyone else, put VaultDB behind LoginProxy.

### Behind LoginProxy

LoginProxy can authenticate
people (with a browser session) and agents (with LoginProxy access tokens)
before their requests reach VaultDB. VaultDB then serves the same API,
`/mcp`, `/files` and `/uploads` on a second listener, a Unix socket:

```sh
vaultdb -C /srv/vault serve --gateway-socket /run/vaultdb/gateway.sock \
    --public-url https://vault.example.org
```

- On the socket, the identity LoginProxy forwards (`X-Auth-User-Id`,
  `X-Auth-Credential`) takes the token's place. VaultDB's own token is not
  accepted there, and the loopback listener ignores identity headers.
- Only LoginProxy may be able to connect, or anyone who can could claim to
  be any user. The socket is created with mode 0660, never wider, even for a
  moment. Give LoginProxy access through the socket's group (the group
  VaultDB runs as) or its directory, and nobody else.
- A request without an identity gets 401 and one with a malformed identity
  gets 400. Configure VaultDB's application in LoginProxy with
  `authentication: required`, and `access_tokens: true` for agents.
- The `Host` check does not apply on the socket: LoginProxy and NGINX decide
  which names reach the vault.
- LoginProxy refuses cross-origin writes made with a session cookie (its
  ADR 0014), so pages on other sites cannot use a signed-in browser to
  change the vault.
- [Signed links](#signed-links) still open files without an identity, if
  LoginProxy lets the request through (for example with `/files/` in its
  `public_paths`).
- Every authenticated user may read and write the whole vault. Control who
  gets in through LoginProxy: its realm, and the applications a token is
  limited to.
- The log names the user of each request: `user=<uuid> via=session` or
  `via=access_token`.
- LoginProxy's session cookies are host-only, so the login page must be on
  the same host as VaultDB, for example with NGINX sending `/login` to the
  application that renders it.

## Requests and responses

| Request | Purpose |
|---|---|
| `GET /api` | The server's version and its operations: `{"version": "1.0.0", "operations": [...], "call": "..."}` |
| `POST /api/<operation>` | Runs an operation. The body is a JSON object of arguments. |
| `GET /files/<path>` | A file's bytes (or a range of them), or a scaled image. See [Files and images](#files-and-images). |
| `PUT /files/<path>` | Upload a file's raw bytes, up to 4 GB. See [Uploading with PUT](#uploading-with-put). |
| `/uploads` | Resumable uploads with the tus protocol. See [Resumable uploads (tus)](#resumable-uploads-tus). |

For `POST /api/<operation>`:

- Send `Content-Type: application/json`. Without it the server answers 415.
- An empty body counts as `{}`. Only `vault_info` takes no arguments.
- Unknown argument names are ignored, except inside `edit_body` edits, where
  they are refused.
- Absent optional fields are left out of results unless this document shows
  them as `null`. Write results always include `warning`,
  `preserved_external_copy` and `previous_revision`, which may be `null`.
- Limits: a `limit` argument is silently clamped to 1–1000. A request body is
  at most 24 MB, enough for a 16 MB attachment in base64. File uploads
  (`PUT` and tus) are streamed and may be up to 4 GB.
- Paths are vault-relative with forward slashes, such as
  `Projects/Alpha.md`. Absolute paths, `..`, symlinks out of the vault and
  hidden folders not on the include list are refused.

## Errors

A failed operation returns an error object and an HTTP status:

```json
{"error": {"kind": "conflict", "message": "conflict: \"Projects/Alpha.md\" is not at the expected revision (...); nothing was written. Read the note again, check what changed, and retry with its current revision."}}
```

| Status | `kind` | Meaning | What to do |
|---|---|---|---|
| 400 | `bad_request` | Invalid arguments, bad SQL or search query, invalid path, the path already exists, an edit that can't be made, a move whose links can't be rewritten, an attachment whose bytes don't match its extension, … | Fix the request. The message says what's wrong. |
| 404 | `not_found` | No such file, or no such operation. | |
| 409 | `conflict` | The file is not at `expected_revision`, or another program changed a file during a multi-file change, which was then undone. | Read again, decide, retry with the new revision. |
| 503 | `busy` | The vault write lock was held for more than 10 s by another writer. | Retry later. |
| 500 | `internal` | An I/O or index failure. | Report it. |

A failed write that kept a version aside says so in `conflict_copies`, so
that no version is kept where nobody hears of it:

```json
{"error": {"kind": "conflict", "message": "...",
           "conflict_copies": [{"path": "Projects/Alpha.conflict.20261216T101500Z.md", "content": "yours"}]}}
```

`content` is `yours` for what the call tried to write (another program
saved first, at the last moment), or `other` for another program's version
that would otherwise have been lost. The field appears only when the call
made copies. Tell the person: the copy is theirs to merge or delete.

Errors raised before an operation runs return plain text, not this JSON
shape:

| Status | Cause |
|---|---|
| 400 | The body is not valid JSON, or (behind LoginProxy) LoginProxy's identity headers are malformed. |
| 401 | The token is missing or wrong. The response has a `WWW-Authenticate: Bearer` header. Behind LoginProxy: the request has no identity. |
| 403 | The `Host` or `Origin` is not a loopback name, or a [signed link](#signed-links) was changed, expired, or made with a key since rotated. |
| 415 | `Content-Type` is not `application/json`. |

`/files` and `/uploads` use HTTP's own statuses besides these. The ones that
are errors carry the same JSON error object:

| Status | Where | Meaning |
|---|---|---|
| 206 | `GET /files` | Partial content: the byte range asked for. |
| 304 | `GET /files` | Not modified: the ETag in `If-None-Match` is still current. |
| 409 | `GET /files?rev=`, tus `PATCH` | The file is not at that revision; or a tus piece was sent at the wrong offset. |
| 412 | `PUT /files`, tus | The precondition failed: the file exists, or is not at the revision given (`kind: "conflict"`). For tus, also a missing or unsupported `Tus-Resumable`. |
| 413 | `PUT /files`, tus | Over 4 GB, or more bytes than `Upload-Length`. |
| 416 | `GET /files` | No requested byte is inside the file. |
| 423 | tus | Another request is adding to the same upload. Retry shortly. |
| 428 | `PUT /files` | Neither `If-None-Match: *` nor `If-Match` was sent. |

**A 2xx response means the change is on disk.** The API never reports a
failed write as done (C14), and a write that returns an error changed
nothing. The one exception: a write may succeed and still carry a `warning`
saying the index was not refreshed. The file changed, and the index catches
up on the next sync.

## Revisions and concurrency

Every file has a **revision**, such as `blake3:5932c5…`, which is a hash of
its content. `read_note`, `query` (the `revision` column of `documents` and
`files`) and every write return it.

- **Every change to an existing note needs the revision you read**
  (`expected_revision`). If the file changed since then, whether through
  Obsidian, another program or another API call, nothing is written and you
  get a 409. Re-read, look at what changed, and retry. Never retry blindly
  with the new revision: that overwrites the other change.
- Each write returns the new `revision`, so you can make several changes in
  a row without reading again.
- If another program saves at the exact moment of a write, its version stays
  in place, and the write either fails with 409 or succeeds with
  `preserved_external_copy` naming the file that holds the other version
  (`Name.conflict.<UTC time>.md`). Show those to a person.
  `vault_info.conflict_copies` counts them. Every copy VaultDB makes is
  named by the call that made it: `preserved_external_copy` (or
  `preserved_external_copies` for `batch`, `move_note`, `delete_note`,
  `attach_file` and `replace_file`) when the write succeeded, the error's
  `conflict_copies` when it failed. The only exception is a copy made while
  recovering from a crash at startup, which the server's log names.
- To change several notes together, use [`batch`](#batch): every change, or
  none.
- `create_note`, `attach_file`, `PUT` with `If-None-Match: *` and tus
  uploads without `expected_revision` never replace an existing file.
- Over plain HTTP the revision is the ETag: `GET /files` returns it, and
  `PUT /files` takes it back in `If-Match` to replace a file.
- Writes are serialized: the server applies them one at a time, and across
  processes the vault write lock does the same.

The design is in `docs/BLUEPRINT_REQUIREMENTS.md` §6, decisions D4 and D8.

## Files and images

`GET /files/<path>` returns a file's raw bytes, or just a range of them, and
`?size=` returns an image scaled down. `PUT /files/<path>` uploads one. Use
them for attachments, which the JSON operations only describe: they send
bytes rather than base64, files of any size are streamed rather than held in
memory, and HTTP caches, video players and download tools work with them.

```sh
TOKEN=$(cat ~/Notes/.vaultdb/server.token)
curl -s -H "Authorization: Bearer $TOKEN" -o photo.jpg \
     "http://127.0.0.1:8765/files/Attachments/my%20photo.jpg?size=512"
```

- **The path** is vault-relative and percent-encoded (`my%20photo.jpg`). The
  same checks apply as for every read: it must be inside the vault, not a
  symbolic link, and in a folder that is part of the vault. VaultDB's own
  `.vaultdb/` is never served. Errors use the same JSON shape and statuses
  as the operations: 400 for an invalid or protected path or a folder, 404
  when there is no such file, 415 for `size` on a file that isn't an image.
- **Any file** can be fetched, notes included. `Content-Type` comes from the
  bytes when they identify a format, else from the extension
  (`text/markdown; charset=utf-8` for notes).
- **The token is required** here too, except with a
  [signed link](#signed-links). A browser's `<img src>` and `<video src>`
  can't send the token, so web pages use signed links (or fetch with the
  header and show the result through `URL.createObjectURL`).

| Query parameter | Effect |
|---|---|
| `size=N` | For PNG, JPEG, GIF and WebP: scale so the longer side is at most N pixels. N is rounded up to 128, 256, 512, 1024 or 2048, and larger values give 2048. An image that already fits, and an image VaultDB can't decode (SVG, HEIC, …), comes back unchanged. A file that isn't an image (PDF, video, note, …) gives 415 with `kind: "bad_request"`, so a thumbnail request never downloads a whole video. |
| `rev=<revision>` | Serve only this revision. Any other gives 409 with `kind: "conflict"`. |

### Response headers

| Header | Value |
|---|---|
| `ETag` | `"<revision>"`, or `"<revision>@<size>"` for a scaled image. The revision is the hash of the file's whole content as it is now, not taken from the index (see below). |
| `Accept-Ranges` | `bytes`, on files (not on scaled images). |
| `Content-Range` | On a 206: `bytes <first>-<last>/<size>`. On a 416: `bytes */<size>`. |
| `X-VaultDB-Revision` | The original file's revision, for use as `expected_revision` or `rev`. |
| `X-VaultDB-Scaled` | Only with `size`: `true` when the image was scaled, `false` when the original was returned. |
| `Cache-Control` | `private, no-cache` (revalidate with the ETag). With `rev`: `private, max-age=31536000, immutable`, since that response never changes. |
| `X-Content-Type-Options`, `Content-Security-Policy` | `nosniff`, and a sandboxing policy, so an SVG or HTML file from the vault can't run scripts on the server's origin. HTML files also get `Content-Disposition: attachment`. |

Send `If-None-Match` with an ETag you hold to get `304 Not Modified` when the
file hasn't changed.

The revision is computed by reading the whole file once per version. VaultDB
then remembers it by the file's inode, size, and modification and change
times, so later requests, and every seek of a video, start at once. A file
changed in the last 2 seconds isn't remembered yet, because file times are
too coarse to tell two quick writes apart; it is hashed again on each
request.

### Range requests

Send `Range: bytes=<first>-<last>` to get part of a file. Video and audio
players and download managers do this to seek and to resume.

| Request | Response |
|---|---|
| `Range: bytes=0-1023` | 206 with the first 1,024 bytes. |
| `Range: bytes=1000000-` | 206 from that byte to the end. |
| `Range: bytes=-500` | 206 with the last 500 bytes. |
| A range that starts past the end | 416, with `Content-Range: bytes */<size>`. |
| Several ranges, or a malformed one | 200 with the whole file (HTTP allows ignoring them). |
| `If-Range: "<revision>"` that isn't the current ETag | 200 with the whole file, so pieces of two versions never mix. |

- To download in pieces, send the ETag from the first response as
  `If-Range` with every later piece, or pin it with `?rev=`, which gives 409
  if the file has changed.
- Programs that replace files (VaultDB, Obsidian and most editors) leave a
  transfer that has started on the old version, which arrives whole. A
  program that writes into the file in place while it is sent makes the
  response stop one byte short. Clients treat that as a failed transfer, so
  a mix of two versions is never accepted as complete.
- Ranges and `size` don't combine: a scaled image always comes whole.

**Video in a web page.** `<video src>` can't send the token, just as
`<img src>` can't: give it a [signed link](#signed-links), and it plays and
seeks with ranges like any player. Players that can send a header, such as
mpv (`--http-header-fields`), VLC and ffmpeg (`-headers`), play vault videos
with the token directly.

### Scaled images

- **Output format:** an image with an alpha channel becomes PNG, anything
  else becomes JPEG at quality 85. EXIF orientation is applied, so phone
  photos come out the right way up. An animated GIF gives its first frame.
- **Caching:** scaled images are derived data, like the index. They're
  cached in `.vaultdb/thumbs/`, never in the vault, keyed by the original's
  revision and the size. A changed image gets new entries, and entries for
  revisions no longer in the vault are pruned on sync. Deleting the folder
  is always safe.
- **Cost** (a real vault of 985 images, mostly 2 MB screenshots, release
  build): about 45 ms per image the first time at 256 px and 80 ms at
  1024 px, then about 2 ms from the cache.
- **Limits:** VaultDB doesn't decode images over 16,384 pixels on a side or
  that would need more than 512 MB. It handles one file read per CPU at a
  time, and at most 4 image decodes at once. An image it can't decode gives
  a 400 ("cannot scale …"). Its bytes can still be fetched without `size`.

### Signed links

A signed link lets a browser load one vault file without the token: for
`<img>`, `<video>`, `<audio>`, an `<iframe>` with a PDF, or a link for a
person to click. Any file can be linked, notes included. Make one with the
`sign_url` operation (JSON API or MCP), which needs the token as always:

```sh
curl -s localhost:8765/api/sign_url -H "Authorization: Bearer $TOKEN" \
     -H 'Content-Type: application/json' -d '{"path": "Attachments/talk.webm"}'
```

```json
{"url": "http://127.0.0.1:8765/files/Attachments/talk.webm?exp=1797352425&sig=3dff58e0…",
 "relative_url": "/files/Attachments/talk.webm?exp=1797352425&sig=3dff58e0…",
 "path": "Attachments/talk.webm", "expires": "2026-12-15T22:33:45Z"}
```

| Argument | Type | |
|---|---|---|
| **`path`** | string | The file. It must exist and be one the API may read. |
| `size` | integer | For an image: the link serves it scaled, as `?size=` does (415 for a file that isn't an image). |
| `revision` | string | The link serves only this version: it gives 409 once the file changes, and browsers may cache it for good. Without it, the link follows the file. |
| `expires_in` | integer | Seconds the link works: default 3600 (an hour), at most 86400 (a day). |

- **What a link allows:** `GET` and `HEAD` of that one path, with the
  `size` and revision it was made with, until it expires. Ranges, ETags and
  `If-None-Match` work as with the token. It never allows writing (`PUT`,
  `/uploads`) or `/api`.
- **Tamper-proof:** the `sig` parameter is a keyed hash of exactly the path,
  `size`, `rev` and `exp`. Changing any of them, or adding a parameter,
  gives 403. So does an expired link, with a message saying so. A request
  that sends an `Authorization` header is judged by the header alone, so a
  wrong token is never rescued by a link.
- **Revoking:** the key is `.vaultdb/link.key`, separate from the token so a
  link never reveals the token. `vaultdb serve --rotate-token` replaces both
  and so revokes every link. Making links needs the HTTP server; over MCP on
  stdio `sign_url` says so.
- **A link is a credential** for one file until it expires: share it as you
  would the file. The server logs paths, never the query that holds the
  signature, and file responses send `Referrer-Policy: no-referrer`, so a
  file opened from a link doesn't pass the link on.
- **Content stays sandboxed.** A browser now opens vault files straight from
  the server, so the protections above matter: an SVG opened through a link
  can't run its scripts (checked in Chrome), and HTML is a download.
- **Pages on other sites.** Browsers restrict public websites from loading
  `127.0.0.1` (Private Network Access), so links work in pages served from
  this machine (`localhost`) and in local apps, not reliably in a page on
  the internet. Scripts in a page can display linked files but not read
  their bytes, since the server sends no CORS headers.
- **Checked in Chrome** (headless, a page on another `localhost` port): an
  image scaled to 256 px, a WebM seeked to 0:30 and played, an MP4 seeked to
  0:45, Ogg audio to 0:15, a PDF in an `<iframe>` shown by Chrome's viewer.
  Tampered and expired links didn't load.

### Uploading with PUT

`PUT /files/<path>` writes a file from the raw request body. It is meant for
images, PDFs, audio and video, and for anything over the 16 MB that
`attach_file` takes. The body is streamed to `.vaultdb/uploads/` and hashed
as it arrives, so nothing appears in the vault until the whole file is
there. It is then committed in one step, like `attach_file` and
`replace_file`.

The request must say what it expects to find, with a standard HTTP header:

| Header | Effect |
|---|---|
| `If-None-Match: *` | Create the file. Nothing may exist at the path yet. Folders are created. 201 on success. |
| `If-Match: "<revision>"` | Replace the file, which must be at this revision (the ETag from `GET`). The old version is kept in `.trash/`. 200 on success. |
| Neither | 428 Precondition Required: nothing is ever overwritten blindly. |

```sh
TOKEN=$(cat ~/Notes/.vaultdb/server.token)
curl -s -H "Authorization: Bearer $TOKEN" -H "If-None-Match: *" \
     -T talk.mp4 "http://127.0.0.1:8765/files/Attachments/talk.mp4"
```

- **Results** are the same JSON as `attach_file` (201) and `replace_file`
  (200). `ETag` and `X-VaultDB-Revision` carry the new revision.
- **When the precondition fails**, because the file exists or is at another
  revision, the answer is 412 Precondition Failed, with
  `{"error": {"kind": "conflict", …}}`. Nothing changes.
- **The same checks as attachments** apply: the content must match the
  extension, `.md` is refused (notes are made with `create_note`), and the
  file must not be empty. A weak `W/"…"` ETag, `If-Match: *` or several tags
  are refused with 400, because they don't name one version.
- **Size:** at most 4 GB (4 GiB, 4,294,967,296 bytes). This is a fixed
  limit, not a setting. A larger `Content-Length` gives 413 before
  anything is read.
- **Cost** (release build, 1 GB file): an upload took 2.0 s. Replacing it
  took 4.9 s, because the old version is copied to `.trash/` and both are
  hashed. The server's memory stayed at about 20 MB throughout.
- **Other writes wait little.** The upload is made durable and hashed
  before VaultDB takes the vault write lock, which it holds only to move
  the file into place. While a new 4 GB file was committed, other writes
  waited at most 0.14 s. Replacing a file still reads the old version
  under the lock (to check its revision and keep a copy), so other writes
  wait for a time that grows with the old file's size.
- An upload is all or nothing. A broken connection leaves nothing behind, and
  the next try starts from the beginning. For large files over unreliable
  connections, use [resumable uploads](#resumable-uploads-tus).

### Resumable uploads (tus)

`/uploads` speaks [tus 1.0](https://tus.io/protocols/resumable-upload), the
standard protocol for resumable uploads, so existing clients work unchanged:
tus-js-client (and Uppy), tuspy, and clients for Go, Java, iOS and Android.
A file is sent in pieces. A connection that breaks loses only the piece in
flight, and the client resumes where the server says the upload ends. As
with `PUT`, nothing appears in the vault until the last byte has arrived;
the file is then committed in one step.

Supported: the core protocol and the `creation`, `creation-with-upload`,
`termination` and `expiration` extensions. Not supported: `concatenation`
(parallel uploads), `checksum` per piece, and `Upload-Defer-Length`.

| Request | Effect |
|---|---|
| `OPTIONS /uploads` | 204 with `Tus-Version`, `Tus-Extension` and `Tus-Max-Size` (4 GB). |
| `POST /uploads` | Create an upload: `Upload-Length` and `Upload-Metadata` (below). 201 with `Location: /uploads/<id>`. A body with `Content-Type: application/offset+octet-stream` is the first piece. |
| `HEAD /uploads/<id>` | `Upload-Offset`: how many bytes have arrived. |
| `PATCH /uploads/<id>` | Append a piece at `Upload-Offset`, sent as `application/offset+octet-stream`. 204 with the new `Upload-Offset`. The piece that completes the upload commits it, and its response carries `ETag` and `X-VaultDB-Revision`. |
| `DELETE /uploads/<id>` | Abandon an upload. |
| `GET /uploads/<id>` | VaultDB's addition: the upload's state as JSON, and once it is committed, the commit's `result` (the JSON of `attach_file` or `replace_file`). |

Every request except `OPTIONS` needs `Tus-Resumable: 1.0.0`, and the bearer
token as everywhere.

**Metadata.** `Upload-Metadata` holds comma-separated pairs of a key and a
base64 value; tus clients take a plain map and encode it.

| Key | |
|---|---|
| **`path`** | The vault path of the file, such as `Attachments/talk.mp4`. |
| `expected_revision` | Replace the file at this revision; the old version goes to `.trash/`. Without it, the upload creates a file that must not exist yet. A file is never overwritten blindly. |
| `content_revision` | The `blake3:` revision of the whole file, computed by the client. The upload is checked against it before it is committed. |

```js
import * as tus from "tus-js-client";
new tus.Upload(file, {
  endpoint: "http://127.0.0.1:8765/uploads",
  headers: { Authorization: `Bearer ${token}` },
  metadata: { path: "Attachments/talk.mp4" },
  chunkSize: 8 << 20,
  onSuccess: () => console.log("in the vault"),
}).start();
```

- **Checked twice.** When the upload is created, the server checks that it
  could be committed: the path is allowed, nothing exists there (or it is at
  `expected_revision`), and the size is within 4 GB. A failure is a 412 or a
  400 straight away, before any bytes are sent. The same checks run again at
  the commit, and only that one counts: if the file changed in the meantime,
  the last `PATCH` gets 412 and nothing is written.
- **A failed commit removes the upload**, because its bytes can't be used.
  That covers a changed file, content that doesn't match its extension or
  `content_revision`, and so on. `HEAD` then gives 404, and a client starting
  over creates a new upload, which reports the problem at once.
- **Statuses:** 409 for a `PATCH` at the wrong offset (the response has the
  right `Upload-Offset`), 423 while another request is adding to the same
  upload, 404 for an unknown or expired upload, 412 for a missing or other
  `Tus-Resumable` version.
- **Expiry:** an upload nobody adds to for 24 hours is deleted. Responses
  carry `Upload-Expires`. A committed upload's record, for `GET`, lasts as
  long.
- **Where:** pieces are kept in `.vaultdb/uploads/`, never in the vault, so
  Obsidian and sync tools never see a partial file.
- **Checked with the official clients:** tuspy and tus-js-client 4.3.1.
  Each interrupted an upload, resumed it from its URL in a new client, and
  committed an identical file (`tools/tus-check/`). A 190 MB upload in 16 MB
  pieces took 0.56 s on a release build.

## Operations

| Operation | Kind | Purpose |
|---|---|---|
| [`vault_info`](#vault_info) | read | Overview: counts, folders, properties, tags. |
| [`query`](#query) | read | One VaultDB SQL `SELECT`. |
| [`search`](#search) | read | Ranked full-text search. |
| [`grep`](#grep) | read | Exact substring or regular-expression lines. |
| [`read_note`](#read_note) | read | One file with its revision. |
| [`read_notes`](#read_notes) | read | Up to 20 files in one call. |
| [`read_file`](#read_file) | read | An image, scaled, as base64. |
| [`sign_url`](#signed-links) | read | A link a browser can open without the token. |
| [`changes`](#changes) | read | What changed since a cursor: created, modified, deleted, moved. Can wait for a change. |
| [`update_properties`](#update_properties) | write | Set and remove frontmatter properties. |
| [`edit_body`](#edit_body) | write | Targeted edits to a note's body. |
| [`create_note`](#create_note) | write | A new note, never replacing anything. |
| [`replace_note`](#replace_note) | write | Rewrite a whole note. |
| [`move_note`](#move_note) | write | Move or rename a note, attachment or folder, updating links. |
| [`delete_note`](#delete_note) | write | Move to `.trash/`, or delete for good. |
| [`batch`](#batch) | write | Several changes as one transaction: all or none. |
| [`attach_file`](#attach_file) | write | Add a binary file at an exact path, optionally embedding it. |
| [`replace_file`](#replace_file) | write | New version of an attachment. |

In the argument tables, required arguments are in **bold**.

### Reading

#### `vault_info`

No arguments. Returns an overview of the vault. Call it first to learn which
properties and folders exist.

```json
{
  "notes": 9, "files": 11,
  "folders": [{"name": "", "notes": 3}, {"name": "Projects", "notes": 3}],
  "properties": [{"key": "type", "notes": 4, "kinds": ["text"], "examples": ["project", "hub", "person"]}],
  "more_properties": 0,
  "tags": [{"name": "home", "notes": 1}],
  "unresolved_links": 2,
  "conflict_copies": 1
}
```

- `folders`: the folders with the most notes (`""` is the vault root).
- `properties`: most used first, capped at 150. `more_properties` counts the
  rest. `kinds` lists the kinds seen: `text`, `list`, `map`, `null`.

#### `query`

| Argument | Type | |
|---|---|---|
| **`sql`** | string | One `SELECT` in VaultDB SQL. |
| `limit` | integer | Maximum rows. Default 100, at most 1000. |
| `params` | array \| object | Values for the placeholders in `sql`: an array for `?`, `?2`, or an object for `:name`. See [Placeholders](#placeholders). |

```json
{"sql": "SELECT path, status, budget FROM documents WHERE type = 'project' ORDER BY budget"}
```
```json
{"columns": ["path", "status", "budget"],
 "rows": [["Projects/Beta.md", "paused", "950"], ["Projects/Alpha.md", "active", "1200"]],
 "truncated": false}
```

- Frontmatter properties are columns of `documents`, by name. Values are text
  as written. They are typed where the query makes the type clear, and
  `ORDER BY` sorts numbers numerically.
- Other relations: `properties`, `sections`, `links`, `tags`, `tasks`,
  `files` and `conflicts`.
- Helper functions: `as_number`, `as_date`, `as_bool`, `contains`, `get`,
  `kind` and `link_text`.
- `truncated` is true when more rows matched than were returned.
- Anything other than one `SELECT` is a 400.

The full dialect is in [README.md, VaultDB SQL](../README.md#vaultdb-sql).

##### Placeholders

Put values that come from outside (names, user input, numbers) in `params`,
never into the SQL text:

```json
{"sql": "SELECT path FROM documents WHERE channel = :channel AND seq > :since ORDER BY seq",
 "params": {"channel": "vaultdb-dev", "since": 41}}
```

| Placeholder | Takes its value from |
|---|---|
| `?` | The array, in order. As in SQLite, a `?` after `?3` is the 4th value. |
| `?2`, `$2` | The array's 2nd value. |
| `:name`, `@name`, `$name` | The object's `name` key (the key may include the sigil). |

- **A value acts as the same literal written in the query**, typing
  included. `1000` is a number, so `budget > ?` compares numerically even
  though property values are stored as text; `"1000"` is the text `'1000'`.
  `true`, `false` and `null` are SQL's.
- **A list fills an `IN`:** `status IN (?)` with `[["active", "paused"]]`.
  An empty list matches nothing. A list anywhere else is refused.
- **A value never becomes SQL.** Text is placed in the parsed query as a
  literal of hex digits (`CAST(X'…' AS TEXT)`, as `--explain` in the CLI
  shows), so quotes, backslashes and comment markers in it stay text.
- **Mistakes are refused with 400**: a placeholder with no value, a value no
  placeholder uses, an array for `:name` or an object for `?`, an object
  value, text with a NUL character.
- `search` and `grep` take `params` for their `where` condition.

#### `search`

| Argument | Type | |
|---|---|---|
| **`query`** | string | Words, `"exact phrases"`, `a OR b`, `-excluded`, `prefix*`. |
| `where` | string | A VaultDB SQL condition on `documents`, such as `"folder = 'Projects' AND status = 'active'"`. |
| `limit` | integer | Maximum notes. Default 10, at most 1000. |
| `match` | `"all"` \| `"any"` | `all` (default): every group must match. `any`: notes matching more groups rank higher. |
| `params` | array \| object | Values for placeholders in `where`, as in [`query`](#placeholders). |

Every group must match, and `OR` joins only its neighbours: `a b OR c` means
a AND (b OR c). Word forms, accents and English/Spanish stemming are handled
([README.md, Search syntax](../README.md#search-syntax)).

```json
{"hits": [{"path": "Projects/Alpha.md", "heading": "Risks", "line_start": 11, "line_end": 13,
           "snippet": "\n- [ ] [budget] review #finance\n", "score": 3.07, "matched": ["text"]}],
 "partial": false}
```

- `heading`: the best-matching section, or `""` when only the title or
  properties matched.
- `snippet`: matched words are in `[brackets]`.
- `matched`: where the note matched: `"title"`, `"properties.<key>"` or
  `"text"`.
- Line numbers count from the top of the file, frontmatter included.

When no note matches every group, `partial` is true and `hits` holds the
closest notes, each with the groups it lacks in `missing`. The result also
explains why:

```json
{"partial": true,
 "groups": [{"group": "budget", "notes": 1}, {"group": "zzqx", "notes": 0}],
 "explanation": "No note matches all 2 groups of the query: ...",
 "hits": [{"path": "Projects/Alpha.md", "missing": ["zzqx"], "...": "..."}]}
```

A group that matches no note may carry `suggestions`
(`[{"text": "\"Full HD\"", "notes": 4}]`): a split word, a joined phrase or
a close spelling that does match.

#### `grep`

| Argument | Type | |
|---|---|---|
| **`pattern`** | string | A substring of a line, or a regular expression with `regex`. |
| `regex` | bool | Use Rust regex syntax, one line at a time. Default false. |
| `case_sensitive` | bool | Default false. |
| `where` | string | SQL condition on `documents`, as in `search`. |
| `context` | integer | Lines before and after each match. Default 1, at most 5. |
| `limit` | integer | Maximum matches. Default 50, at most 1000. |
| `params` | array \| object | Values for placeholders in `where`, as in [`query`](#placeholders). |

```json
{"hits": [{"path": "Projects/Beta.md", "heading": "", "line": 4, "line_start": 3, "line_end": 5,
           "snippet": "status: paused\n[budget]: \"950\"\n---"}],
 "matches": 3, "notes": 2, "notes_searched": 9, "truncated": false,
 "hint": "\"budget\" is plain words: search finds them too, ..."}
```

`grep` searches whole files, frontmatter included. `matches` counts every
matching line, even beyond `limit`. `hint` appears when the pattern is plain
words, which `search` handles better. Programs can ignore it.

#### `read_note`

| Argument | Type | |
|---|---|---|
| **`path`** | string | Vault-relative path. |
| `part` | `"all"` \| `"body"` | `all` (default): `content` is the whole file. `body`: `body` is the text after the frontmatter. |

```json
{"path": "Projects/Alpha.md",
 "revision": "blake3:5932c584…",
 "frontmatter": "ok",
 "properties": {"budget": "1200", "due": "2026-03-01", "status": "active", "type": "project"},
 "content": "---\ntype: project\n...\n---\n# Alpha\n...",
 "body_line": 7}
```

- `frontmatter`: `ok`, `none` (the note has none) or `error` (it can't be
  parsed).
- `properties`: values are text as written, lists are arrays and maps are
  objects.
- `body_line`: the file line where the body starts, so you can map line
  numbers from `search` and `grep` onto `body`.
- Read with `part: "all"` before `replace_note`, which takes the whole file.

For a binary file such as an image or a PDF, there is no `content`. Instead
you get `file`, with `body_line` 0:

```json
{"path": "assets/dot.png", "revision": "blake3:e037…", "frontmatter": "none", "properties": {},
 "body_line": 0,
 "file": {"size": 68, "type": "image/png", "width": 2, "height": 3, "linked_from": ["Home.md"]}}
```

Text formats such as SVG, CSV and plain text come back as `content`, like
notes.

#### `read_notes`

| Argument | Type | |
|---|---|---|
| **`paths`** | string[] | 1–20 vault-relative paths. Duplicates are read once. |
| `part` | `"all"` \| `"body"` | As in `read_note`, for every path. |

```json
{"notes": [{"path": "Home.md", "revision": "...", "body": "...", "...": "..."}],
 "errors": [{"path": "Nope.md", "kind": "not_found", "message": "no such file: \"Nope.md\""}]}
```

Notes come back in the order requested, each shaped as `read_note` returns
it. A path that can't be read goes in `errors` and doesn't fail the call.

#### `read_file`

An image (PNG, JPEG, GIF or WebP), scaled as with
[`GET /files/<path>?size=`](#scaled-images). Over MCP it is returned as an
image, so agents can see it. Programs should normally use `GET /files`,
which sends bytes instead of base64.

| Argument | Type | |
|---|---|---|
| **`path`** | string | An image. |
| `size` | integer | Longest side in pixels, rounded up to 128, 256, 512, 1024 or 2048. Default 1024. |
| `expected_revision` | string | Only if the file is still at this revision (409 otherwise). |

```json
{"path": "assets/my photo.jpg", "revision": "blake3:…", "type": "image/jpeg",
 "width": 256, "height": 192, "scaled": true, "content_base64": "/9j/4AAQ…"}
```

`scaled` is false when the image already fit and the original came back.
Any other file is a 400 that points to `read_note`.

### Following changes

#### `changes`

The vault's files as they change: notes and attachments created, modified,
deleted or moved, by VaultDB or by any other program (Obsidian, an editor,
a sync tool, `git`). Each change has a number; a **cursor** marks a
position, and a call returns the changes after it.

| Argument | Type | |
|---|---|---|
| `since` | string | The `cursor` a previous call returned. Leave it out to get the current cursor, without changes: the point to follow from. |
| `folder` | string | Only changes in this folder and its subfolders. A move counts if its old or its new path is in it. |
| `limit` | integer | Maximum changes. Default 500, at most 1000. |
| `wait` | number | When there is no change yet, wait up to this many seconds for one, then answer (empty if none came). Default 0, at most 60. |

```json
{"since": "3e79151c7f75bc91:41", "wait": 30}
```
```json
{"changes": [
  {"seq": 42, "kind": "moved", "path": "Archive/Beta.md", "old_path": "Projects/Beta.md",
   "revision": "blake3:1121…", "previous_revision": "blake3:1121…", "origin": "vaultdb",
   "at": "2026-12-15T19:46:56Z"},
  {"seq": 43, "kind": "modified", "path": "Home.md", "old_path": null,
   "revision": "blake3:2dbd…", "previous_revision": "blake3:7fc4…", "origin": "external",
   "at": "2026-12-15T19:47:10Z"}],
 "cursor": "3e79151c7f75bc91:43", "more": false, "reset": false}
```

| Field | |
|---|---|
| `kind` | `created`, `modified` (the content changed), `deleted`, or `moved` (`old_path` is where it was). |
| `revision`, `previous_revision` | The content after and before. `null` after a deletion and before a creation. A move can change the content too: VaultDB rewrites a moved note's relative links. |
| `origin` | `vaultdb` for a change made through VaultDB (any interface, any VaultDB process), `external` for everything else. |
| `at` | When VaultDB saw the change (UTC). Changes seen in one sync share it. |
| `cursor` | Pass it as `since` next time. It moves past changes `folder` filtered out. |
| `more` | More changes are waiting than `limit` allowed: call again at once. |
| `reset` | `since` cannot be continued: see below. |

A client follows the vault like this:

1. Call `changes` with no arguments and keep the `cursor`.
2. Read what it needs (`query`, `read_note`).
3. Call `changes` with `since` and a `wait`, apply what comes back, keep the
   new `cursor`, and repeat. A change already seen in step 2 may come back
   once; applying it again does no harm.
4. On `reset`, go back to step 2 with the returned cursor.

Where changes come from:

- **The log is in the index**, filled by the same sync that keeps the
  index current: after every write, and when the file watcher sees the
  vault change (about 0.1–1 s later). Changes made while no server ran are
  recorded at the next start.
- **A save that leaves the content unchanged is not a change.** Neither is
  anything outside the vault: hidden folders, `.trash/`, `node_modules`,
  `__pycache__`.
- **Moves outside VaultDB** (a file manager, `mv`, Obsidian, `git mv`)
  appear as one path gone and one new. They are reported as `moved` when
  their content is the same and nothing else makes the pairing ambiguous.
  Otherwise, as when several files with identical content move at once to
  new names, they come as `deleted` and `created`. Moves through VaultDB are
  always `moved`.
- **Every change is one that happened**, and changes come in the order
  VaultDB saw them. Short-lived files are included if a sync saw them,
  such as an editor's swap or backup file during a save (vim's `.Note.md.swp`
  and `Note.md~`), which then come back as `deleted`.

`reset` comes when the index was rebuilt (the log is part of the index and
is rebuilt empty, C1), when the changes after `since` are no longer kept
(changes are kept for 7 days, and at most the last 100,000), or for a
cursor of another vault. The changes in between are unknown, so read the
state again (step 2). A `since` that is not a cursor at all is a 400.

With `wait`, the server answers as soon as a change arrives, or when the
wait runs out, with no change and the same cursor. Waiting takes no
engine time, so many clients can wait at once. With `vaultdb serve
--no-watch`, only changes made through VaultDB arrive while waiting.

### Writing notes

The four note writes return the same **write result**:

```json
{"path": "Projects/Alpha.md",
 "revision": "blake3:6f14…",
 "previous_revision": "blake3:5932…",
 "changed": true,
 "preserved_external_copy": null,
 "warning": null}
```

| Field | Meaning |
|---|---|
| `revision` | The revision now on disk. Use it for the next change. |
| `previous_revision` | The revision replaced (`null` for a new note). |
| `changed` | False when the change was already there, so nothing was written. |
| `preserved_external_copy` | Another program saved during the write. Its version is in this file, so show it to a person. |
| `warning` | The write happened, but the index was not refreshed, or a weaker non-atomic rename was used on this filesystem. |

#### `update_properties`

| Argument | Type | |
|---|---|---|
| **`path`** | string | |
| **`expected_revision`** | string | From `read_note`. |
| `set` | object | Properties to set, created if missing (new ones are added in the order given). |
| `remove` | string[] | Properties to remove. |

At least one of `set` and `remove` is needed. JSON values are written as
YAML of the same type: `9` → `9`, `"9"` → `"9"`, `true` → `true`,
`["a", "b"]` → a list, `null` → empty.

The rest of the frontmatter, including comments, key order, quoting style
and formatting, stays byte for byte (C9).

```json
{"path": "Projects/Alpha.md", "expected_revision": "blake3:5932…",
 "set": {"status": "done", "owners": ["Ana"]}, "remove": ["due"]}
```

#### `edit_body`

Changes a note's body without sending the whole note back. The frontmatter
never changes.

| Argument | Type | |
|---|---|---|
| **`path`** | string | |
| **`expected_revision`** | string | From `read_note`. |
| **`edits`** | object[] | One or more edits, each with an `op`. |

| `op` | Fields | Effect |
|---|---|---|
| `set_task` | `text` and/or `line`; `done` (default true) | Ticks (`- [x]`) or unticks (`- [ ]`) a task, found by its text (or a part only that task has) or by line. Only the box changes. |
| `append` | `text`; optional `heading` or `heading_line` | Adds lines after the last non-blank line of a section's own text, before its first subheading, so a list item joins the list. With no heading it adds them at the end of the note. Start `text` with an empty line to begin a new paragraph. |
| `replace_section` | `text`; **`heading`** or **`heading_line`**; `with_subsections` (default false) | Replaces the text under a heading. The heading line and the blank lines around the text stay, and so do subsections unless `with_subsections` is true. |
| `replace_text` | `old`, `new` | Replaces text that occurs exactly once in the body. Use it as a last resort. |

- `heading` matches by text (`"Tasks"`), or by text and level
  (`"## Tasks"`). When several headings match, pass `heading_line`.
- Every line number and heading refers to the note as read at
  `expected_revision`, even after earlier edits in the same call.
- All edits are applied together as one verified write. If any edit can't be
  made, or the result would break the note's structure (an unclosed code
  block, a split section, …), nothing is written and you get a 400 that says
  why.

```json
{"path": "Projects/Alpha.md", "expected_revision": "blake3:6f14…",
 "edits": [{"op": "set_task", "text": "budget review"},
           {"op": "append", "heading": "Risks", "text": "- [ ] call Ana"}]}
```

The result is a write result plus `edits`: the lines each edit wrote in the
new revision, in order. `line_end` is `line_start - 1` when the edit only
removed text. When a more specific edit would have been safer (say, a
`replace_text` that only ticked a box), the result also carries `hints`. The
edit still succeeded.

```json
{"...write result...": "", "edits": [{"line_start": 14, "line_end": 14}, {"line_start": 15, "line_end": 15}]}
```

#### `create_note`

| Argument | Type | |
|---|---|---|
| **`path`** | string | Ends in `.md`. Missing folders are created. |
| `properties` | object | Frontmatter, typed as in `update_properties`, written in the order given. |
| `body` | string | Markdown body. |

Returns a write result with `previous_revision: null`. If anything already
exists at `path`, nothing is written and you get a 400 ("already exists").

#### `replace_note`

| Argument | Type | |
|---|---|---|
| **`path`** | string | |
| **`content`** | string | The complete new file, frontmatter included. |
| **`expected_revision`** | string | From `read_note`. |

Prefer `update_properties` and `edit_body`. They change only what they
target, and the file can't be damaged by a stale or truncated copy.

### Moving and deleting

#### `move_note`

| Argument | Type | |
|---|---|---|
| **`path`** | string | A note, attachment or folder. |
| **`new_path`** | string | The new path. A note keeps its extension. For a file, an existing folder or a path ending in `/` means "into that folder, keeping the name". For a folder, it is the folder's own new path. Missing parent folders are created. |
| `expected_revision` | string | Moves only if the file is still at this revision. Not for folders. |
| `allow_unfixed_links` | bool | Moves even if some links can't be rewritten exactly. They will then point nowhere. |

Every link to what moved, whether a wikilink, an embed, a Markdown link or a
link in a property, is rewritten in the same journaled transaction. Either
everything changes or nothing does.

```json
{"path": "Projects/Alpha.md", "new_path": "Archive/Alpha Old.md",
 "revision": "blake3:03e0…", "files_moved": 1,
 "updated_notes": [{"path": "People/Ana.md", "revision": "blake3:f891…",
                    "links": [{"line": 5, "old": "[[Alpha]]", "new": "[[Alpha Old]]"}]}],
 "other_mentions": [{"path": "Home.md", "line": 8, "text": "..."}],
 "warning": null}
```

- `revision` is `null` for a folder.
- `updated_notes` gives each note's new revision. Revisions you held for
  those notes are now stale.
- `other_mentions` lists lines that still name the old note in plain text,
  HTML or plugin syntax. They were not changed.
- `unfixed_links` appears only with `allow_unfixed_links`.
- `preserved_external_copies` appears when another program saved one of
  the rewritten notes at the moment of the move: its version is kept in
  these files.

Without `allow_unfixed_links`, a link that can't be rewritten exactly (an
escaped link in a quoted property, or a reference-style Markdown link) stops
the move with a 400 that lists each such link.

#### `delete_note`

| Argument | Type | |
|---|---|---|
| **`path`** | string | A note, attachment or folder. |
| `expected_revision` | string | Deletes only if the file is still at this revision. |
| `permanent` | bool | Delete for good instead of moving to `.trash/`. Files only. |

```json
{"path": "Projects/Gamma.md", "trash_path": ".trash/Projects/Gamma.md", "linked_from": [], "warning": null}
```

`trash_path` is `null` for a permanent delete. Links to a deleted file are
not changed. `linked_from` lists the notes whose links now point nowhere.
`preserved_external_copies` appears, as for `move_note`, when another
program saved at the moment of the delete.

### Several changes at once

#### `batch`

Applies several changes as one journaled transaction: every one, or none.
Use it when changes belong together: an entry and the entries that refer to
it, a reorganization, the same property fixed in many notes. A failure then
never leaves half of them done.

| Argument | Type | |
|---|---|---|
| **`steps`** | object[] | 1–1000 changes, in order. Each is the arguments of `update_properties`, `edit_body`, `create_note`, `replace_note` or `delete_note`, with `op` naming the operation. |

```json
{"steps": [
  {"op": "update_properties", "path": "Items/Drill.md", "expected_revision": "blake3:e037…",
   "set": {"location": "[[Case 2]]"}},
  {"op": "edit_body", "path": "Places/Case 2.md", "expected_revision": "blake3:5932…",
   "edits": [{"op": "append", "heading": "Contents", "text": "- [[Drill]]"}]},
  {"op": "create_note", "path": "Items/Drill bits.md", "properties": {"location": "[[Case 2]]"}},
  {"op": "delete_note", "path": "Items/Old drill.md"}]}
```

```json
{"changed": true,
 "steps": [{"op": "update_properties", "path": "Items/Drill.md", "changed": true},
           {"op": "edit_body", "path": "Places/Case 2.md", "changed": true,
            "edits": [{"line_start": 6, "line_end": 6}]},
           {"op": "create_note", "path": "Items/Drill bits.md", "changed": true},
           {"op": "delete_note", "path": "Items/Old drill.md", "changed": true}],
 "files": [{"path": "Items/Drill.md", "revision": "blake3:e4d6…", "previous_revision": "blake3:e037…"},
           {"path": "Places/Case 2.md", "revision": "blake3:578e…", "previous_revision": "blake3:5932…"},
           {"path": "Items/Drill bits.md", "revision": "blake3:26bb…", "previous_revision": null},
           {"path": "Items/Old drill.md", "revision": null, "previous_revision": "blake3:9a1c…",
            "trash_path": ".trash/Items/Old drill.md"}],
 "preserved_external_copies": [],
 "warning": null}
```

- **In order.** A step sees a note as the earlier steps left it, so several
  steps may change the same note. Body edits' line numbers and headings, and
  the lines they report, refer to the note as the earlier steps left it.
- **Revisions.** The first step that changes an existing note needs its
  `expected_revision` (deletes, as in `delete_note`, may leave it out).
  Later steps on the same note may leave it out; if they give one, it must be
  the same: the revision you read, not one in between.
- **All or nothing.** Every step is worked out under the vault lock before
  anything is written. Then every file is written in one transaction that
  checks each file's revision again. If a step cannot be made, or another
  program changed one of the files, nothing changes. The error has the
  failed step's status and kind (409 for a conflict) and names it: `step 3
  ("Places/Case 2.md") failed, so nothing was changed: …`.
- **Result.** `steps` has one entry per step; `changed` is false for a step
  that left its note as it was. `files` has each file the batch touched,
  once, in the order first touched, with its revision now (`null`: deleted)
  and before (`null`: created). Hold on to the new revisions for later
  changes. When no step changed anything, nothing is written and the
  top-level `changed` is false.
- **Not in a batch:** moves (`move_note` already changes every linking note
  in one transaction), folders, and attachments' bytes. A batch can't create
  a note at a path it deletes; replace that note instead.
- **Cost** (release build, a real vault): 700 property changes took about
  10 s. About 4.6 s was the transaction, mostly one fsync per file; the rest
  was updating the index for the changed notes. Read your writes as with any
  write: the index has them when the call returns.

### Attachments

File bytes travel as base64 in `content_base64`. The standard and URL-safe
alphabets are both accepted, padding is optional, and whitespace and a
`data:…;base64,` prefix are ignored. A file can be at most 16 MB. For larger
files, or to avoid base64, use [`PUT /files/<path>`](#uploading-with-put).

The content must match the extension: PNG bytes named `.pdf` are refused,
and the message says what the content really is. Formats that can't be told
apart by their bytes (CSV, SVG, text) are accepted as named. `.md` is
refused, because notes are made with `create_note`.

#### `attach_file`

| Argument | Type | |
|---|---|---|
| **`path`** | string | The exact path, with name and extension, such as `Attachments/2026/diagram.png`. Nothing may exist there yet. Folders are created. |
| **`content_base64`** | string | The file's bytes. |
| `embed_in` | string | A note to embed the file in (`![[…]]`), in the same transaction. |
| `note_revision` | string | That note's revision. Required with `embed_in`. |
| `heading` | string | Put the embed at the end of this section instead of the end of the note. Requires `embed_in`. |

```json
{"path": "assets/dot.png", "revision": "blake3:e037…", "size": 68, "type": "image/png",
 "embedded": {"note": "Home.md", "revision": "blake3:1f58…", "line": 19},
 "warning": null}
```

`embedded` appears only with `embed_in`. Its `revision` is the note's new
revision. `preserved_external_copies` appears when another program saved
that note at the moment of the embed.

#### `replace_file`

| Argument | Type | |
|---|---|---|
| **`path`** | string | An existing attachment. |
| **`content_base64`** | string | The new bytes. They must be the same type, and must differ from the current content. |
| **`expected_revision`** | string | From `read_note`, `attach_file` or `query` (`files.revision`). |

```json
{"path": "assets/dot.png", "revision": "...", "previous_revision": "...", "size": 70, "type": "image/png",
 "previous_version": ".trash/assets/dot.png", "linked_from": ["Home.md"], "warning": null}
```

The old version is kept in `.trash/` in the same transaction.
`preserved_external_copies` appears when another program wrote to the file
at the moment it was replaced. To rename or move an attachment, use
`move_note`. To delete one, use `delete_note`.

## A client in Python

This is a minimal client, standard library only. It has the read, change and
retry loop that every writer should follow, and streams files both ways:

```python
import json, os, pathlib, shutil, urllib.parse, urllib.request, urllib.error

class VaultDB:
    def __init__(self, vault, port=8765):
        self.root = f"http://127.0.0.1:{port}"
        self.token = (pathlib.Path(vault) / ".vaultdb/server.token").read_text().strip()

    def _send(self, url, data=None, method=None, headers=()):
        req = urllib.request.Request(
            self.root + url, data=data, method=method,
            headers={"Authorization": f"Bearer {self.token}", **dict(headers)})
        try:
            return urllib.request.urlopen(req)
        except urllib.error.HTTPError as e:
            body = e.read().decode()
            try:
                err = json.loads(body)["error"]
            except (ValueError, KeyError):
                err = {"kind": "http", "message": body}
            raise VaultError(e.code, err["kind"], err["message"]) from None

    def call(self, op, **args):
        with self._send(f"/api/{op}", json.dumps(args).encode(),
                        headers={"Content-Type": "application/json"}) as r:
            return json.load(r)

    def download(self, path, dest):
        """Save a vault file to `dest`, streamed. Returns its revision."""
        with self._send("/files/" + urllib.parse.quote(path)) as r, open(dest, "wb") as f:
            shutil.copyfileobj(r, f)
            return r.headers["X-VaultDB-Revision"]

    def upload(self, path, src, replace=None):
        """Create `path` from the local file `src` (never replacing anything),
        or with `replace=<revision>` replace the file at that revision."""
        cond = {"If-Match": f'"{replace}"'} if replace else {"If-None-Match": "*"}
        with open(src, "rb") as f:
            with self._send("/files/" + urllib.parse.quote(path), data=f, method="PUT",
                            headers={"Content-Length": str(os.path.getsize(src)), **cond}) as r:
                return json.load(r)

class VaultError(Exception):
    def __init__(self, status, kind, message):
        super().__init__(f"{status} {kind}: {message}")
        self.status, self.kind = status, kind

db = VaultDB("/path/to/vault")
active = db.call("query", sql="SELECT path FROM documents WHERE status = ?", params=["active"])

def close_project(path, attempts=3):
    for _ in range(attempts):
        note = db.call("read_note", path=path)
        if note["properties"].get("status") == "done":
            return note["revision"]            # someone else already did it
        try:
            return db.call("update_properties", path=path,
                           expected_revision=note["revision"],
                           set={"status": "done"})["revision"]
        except VaultError as e:
            if e.kind != "conflict":
                raise                          # re-read and decide again on conflict
    raise RuntimeError(f"{path} keeps changing; giving up")

talk = db.upload("Attachments/talk.webm", "talk.webm")      # 412 if it exists
link = db.call("sign_url", path="Attachments/talk.webm")["url"]  # for a <video src>
```

`upload` streams the file, so it suits files of any size up to 4 GB. For
large files over a connection that may break, use a tus client instead
([tuspy](https://github.com/tus/tus-py-client)).

## Limits

- **Local only.** The server serves loopback addresses only, and clients
  must run as a user who can read the token file.
- **Changes are polled, not pushed.** [`changes`](#changes) with `wait`
  answers as soon as something changes, but there is no stream to
  subscribe to (no server-sent events or WebSocket).
- **One writer at a time.** Writes are serialized, and a write can wait up to
  10 s for the vault lock before returning 503.
- **Large files are hashed.** The first request for a version of a file
  reads all of it to compute its revision (about 0.4 s per GB); later ones
  start at once. An upload is hashed as it arrives and again when it is
  committed.
- **Links are bearer credentials.** A signed link reads one file without the
  token until it expires (at most a day); only rotating the key revokes
  links early, and that revokes all of them.
- **Linux.** Atomic verified writes use `RENAME_EXCHANGE`, and moves that
  rewrite links need `renameat2`. See [README.md, Limitations](../README.md#limitations).
- **Versioned.** See [Compatibility](#compatibility).

## Compatibility

The API is at 1.0. `GET /api` reports the server's version; a client can
check it at startup and refuse a major version it does not know.

Within one major version, changes are additions only:

- new operations, new optional arguments, new fields in results, new
  values in fields documented as open (such as warning texts);
- new HTTP headers, and new routes.

So a client should ignore result fields it does not know. Removing or
renaming an operation, argument, field or relation, changing what a field
means or its type, or making an optional argument required needs a new
major version. The same rules cover the MCP tools (the same operations) and
the relations and columns queries can name (`documents`, `properties`, ...).

Not covered: error message texts (match on `error.kind` and the HTTP
status, never on `message`), the order of rows a query gives without
`ORDER BY`, the scores and order of search results, and everything in
`.vaultdb/`, which is derived data (C1) whose layout may change in any
release.
