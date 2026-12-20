# VaultDB quick start

Build VaultDB, install it, and try it four ways: the command line, the JSON
API over HTTP, MCP over stdio, and MCP over HTTP. The examples take about ten
minutes. For the full reference, see the [README](README.md) and
[`docs/JSON-API.md`](docs/JSON-API.md).

VaultDB runs on Linux. Some examples use `curl` and `jq`.

## 1. Build and install

You need Rust 1.91 or newer ([rustup](https://rustup.rs)). SQLite is bundled,
so you don't need to install anything else.

```sh
cd vaultdb                  # the repository
./quickstart.sh release
```

The script:

1. checks your Rust version,
2. builds `target/release/vaultdb`,
3. asks before installing it into `~/.cargo/bin` (or `~/.local/bin` if that
   folder does not exist).

To install somewhere else, set `INSTALL_DIR`:

```sh
INSTALL_DIR=/opt/bin ./quickstart.sh release
```

If you only want a development build and no install, run
`./quickstart.sh debug`. It builds `target/debug/vaultdb`.

To install it as a system package instead, download the `.deb` or `.rpm` for
your machine from the [releases](https://github.com/arturormk/vaultdb/releases)
and install it with `sudo apt install ./vaultdb_*.deb` or
`sudo dnf install ./vaultdb-*.rpm`. Or build the package yourself with
`./quickstart.sh deb` or `./quickstart.sh rpm`: the script offers to install
`cargo-deb` or `cargo-generate-rpm` if it is missing, and prints the package's
path.

Check the install:

```sh
vaultdb --version           # vaultdb 1.1.0
```

If you see `command not found`, the install folder is not on your `PATH`.
The script prints a line you can add to your shell profile to fix this.

## 2. A vault to play with

Any folder of Markdown files works as a vault, including an Obsidian vault.
VaultDB writes only its index, in a `.vaultdb/` folder inside the vault. To
try the examples without touching your own notes, copy the small test vault
from the repository:

```sh
cp -r tests/fixtures/links-vault ~/demo-vault
cd ~/demo-vault
```

The vault contains `Projects/Alpha.md`:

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

## 3. The command line

Run commands inside the vault, or point at it from anywhere with
`-C ~/demo-vault`. Commands that read bring the index up to date first, so
you never need to re-index by hand.

**Look at the vault:**

```text
$ vaultdb index
11 files, 9 documents: 11 added, 0 updated, 0 removed (6 ms, new index)

$ vaultdb info
conflict_copies      1
documents            9
files                11
frontmatter_errors   1
links                14
unresolved_links     2
...
```

**Query with SQL.** Frontmatter properties become columns.

```text
$ vaultdb query "SELECT basename, status, budget FROM documents WHERE type = 'project'"
basename  status  budget
--------  ------  ------
Alpha     active  1200
Beta      paused  950
2 rows

$ vaultdb query "SELECT path, text, done FROM tasks"
path               text                    done
-----------------  ----------------------  ----
Home.md            call [[Ana]]            0
Home.md            write the plan          1
Projects/Alpha.md  budget review #finance  0
3 rows
```

**Search the text.** Each hit shows the lines and the section it was found in.

```text
$ vaultdb search "budget review"
Projects/Alpha.md:11-13 § Risks  (in text)
    - [ ] [budget] [review] #finance
```

**Read a note.** Add `--format json` to get the properties and the
*revision*, a hash of the file's current content:

```sh
vaultdb read Projects/Alpha.md
vaultdb --format json read Projects/Alpha.md
```

**Make changes.** Each write prints the note's new revision. Changing a
property leaves the rest of the file exactly as it was written.

```sh
vaultdb set Projects/Beta.md status=active            # set a property
vaultdb task Projects/Alpha.md "budget review"        # tick a task by its text
vaultdb create Inbox/Idea.md type=idea status=new --body "A new idea."
```

**Avoid overwriting someone else's edit.** Pass the revision you read with
`--expect`. If the file has changed since you read it, VaultDB writes nothing
and exits with code 3:

```text
$ REV=$(vaultdb --format json read Projects/Beta.md | jq -r .revision)
$ vaultdb set Projects/Beta.md budget=1000 --expect "$REV"
wrote Projects/Beta.md blake3:86a6...
$ vaultdb set Projects/Beta.md budget=2000 --expect "$REV"     # same, now stale, revision
vaultdb: conflict: "Projects/Beta.md" is not at the expected revision (...); nothing was written
$ echo $?
3
```

Run `vaultdb --help` or `vaultdb <command> --help` to see every command.

## 4. Start the server

The JSON API and MCP over HTTP both come from one server. Start it in a
second terminal:

```text
$ vaultdb -C ~/demo-vault serve
[start] 12 files, 10 notes indexed (8 ms)
[watch] watching 7 directories
[start] MCP at http://127.0.0.1:8765/mcp, JSON API at http://127.0.0.1:8765/api
[start] HTTP clients must send `Authorization: Bearer <token>`; the token is in /home/you/demo-vault/.vaultdb/server.token
...
```

The server:

- listens on `127.0.0.1` only,
- watches the vault, so edits you make in Obsidian or an editor show up in
  queries within about 100 ms,
- needs a token on every HTTP request. It creates the token on its first
  start, in `<vault>/.vaultdb/server.token`, readable only by you.

Use `--port N` to pick another port. Run **one server per vault**, and connect
every program and agent to it.

## 5. The JSON API over HTTP

Every operation is `POST /api/<operation>` with a JSON object of arguments.
The operations are the same as the MCP tools.

```sh
TOKEN=$(cat ~/demo-vault/.vaultdb/server.token)
api() {   # usage: api <operation> '<json arguments>'
    curl -s "http://127.0.0.1:8765/api/$1" \
        -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' -d "$2"
    echo
}
```

**List the operations:**

```text
$ curl -s http://127.0.0.1:8765/api -H "Authorization: Bearer $TOKEN"
{"call":"POST /api/<operation> with a JSON object of arguments","operations":["vault_info","query","search",...]}
```

**Query.** Pass values as placeholders instead of putting them into the SQL
string:

```text
$ api query '{"sql": "SELECT basename, status FROM documents WHERE type = :t ORDER BY 1", "params": {"t": "project"}}'
{"columns":["basename","status"],"rows":[["Alpha","active"],["Beta","active"]],"truncated":false}
```

**Search:**

```text
$ api search '{"query": "budget review"}'
{"hits":[{"heading":"Risks","line_start":11,"line_end":13,"path":"Projects/Alpha.md","snippet":"...",...}],"partial":false}
```

**Read, then update.** A change to an existing note needs the revision you
read:

```sh
REV=$(api read_note '{"path": "Projects/Beta.md"}' | jq -r .revision)
api update_properties '{"path": "Projects/Beta.md", "expected_revision": "'"$REV"'", "set": {"status": "done"}}'
# {"changed":true,"path":"Projects/Beta.md","revision":"blake3:c6e9...","previous_revision":"blake3:86a6...",...}
```

If you send the same request again, its revision is now out of date. The
server answers `409` and writes nothing:

```json
{"error":{"kind":"conflict","message":"conflict: \"Projects/Beta.md\" is not at the expected revision (...); nothing was written. Read the note again, check what changed, and retry with its current revision."}}
```

**Create a note:**

```sh
api create_note '{"path": "Inbox/From API.md", "properties": {"type": "idea"}, "body": "Hello from curl.\n"}'
```

**See the watcher work.** Edit a file outside VaultDB, then query again:

```sh
printf -- '---\ntype: project\nstatus: planned\n---\n# Gamma\n' > ~/demo-vault/Projects/Gamma.md
api query '{"sql": "SELECT basename, status FROM documents WHERE type = '"'project'"' ORDER BY 1"}'
# ... ["Gamma","planned"] is there
```

A request without the token gets `401`. For every operation, error and
header, and for files, images and uploads, see
[`docs/JSON-API.md`](docs/JSON-API.md).

## 6. MCP over stdio

With stdio, the MCP client starts `vaultdb serve --stdio` itself and talks to
it through stdin and stdout. The HTTP server is not needed, and neither is a
token: only the program that started VaultDB can talk to it.

**Claude Code:**

```sh
claude mcp add vaultdb -- vaultdb -C ~/demo-vault serve --stdio
```

**Codex:**

```sh
codex mcp add vaultdb -- vaultdb -C ~/demo-vault serve --stdio
```

**Claude Desktop and other MCP clients**, in their JSON configuration. Use
absolute paths, because these clients don't expand `~` or read your `PATH`:

```json
{
  "mcpServers": {
    "vaultdb": {
      "command": "/home/you/.cargo/bin/vaultdb",
      "args": ["-C", "/home/you/demo-vault", "serve", "--stdio"]
    }
  }
}
```

Then ask the agent something like *"Which projects are in the vault, and what
is their status?"* The agent calls `vault_info`, then `query`.

**Without an agent.** You can send MCP's JSON-RPC messages by hand to see what
happens:

```sh
{
  echo '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"sh","version":"0"}}}'
  echo '{"jsonrpc":"2.0","method":"notifications/initialized"}'
  echo '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"query","arguments":{"sql":"SELECT basename, status FROM documents ORDER BY 1"}}}'
  sleep 1
} | vaultdb -C ~/demo-vault serve --stdio 2>/dev/null | tail -1
```

The last line is the query's result, as `structuredContent`.

## 7. MCP over HTTP

When `vaultdb serve` is running (step 4), agents can connect to it at
`http://127.0.0.1:8765/mcp` instead of starting their own copy. They then
share its index, its watcher and its write path with every other client. When
the server starts, it prints these commands with the real address and token
path filled in.

**Claude Code:**

```sh
claude mcp add --transport http vaultdb http://127.0.0.1:8765/mcp \
    --header "Authorization: Bearer $(cat ~/demo-vault/.vaultdb/server.token)"
```

**Codex** reads the token from an environment variable when it starts:

```sh
codex mcp add vaultdb --url http://127.0.0.1:8765/mcp --bearer-token-env-var VAULTDB_TOKEN
VAULTDB_TOKEN="$(cat ~/demo-vault/.vaultdb/server.token)" codex
```

## 8. MCP from your own program

This script uses the official MCP Python SDK. It works over both transports:
over stdio it starts VaultDB itself, and over HTTP it connects to the
running server.

The SDK renames things between major versions, so the script states the
version it needs in its first lines. `uv run` reads them and installs a
matching SDK.

```python
# /// script
# requires-python = ">=3.10"
# dependencies = ["mcp>=2.3,<3"]
# ///
# mcp_demo.py: uv run mcp_demo.py ~/demo-vault [http]
import asyncio, json, pathlib, sys

import httpx2
from mcp import ClientSession, StdioServerParameters
from mcp.client.stdio import stdio_client
from mcp.client.streamable_http import streamable_http_client

VAULT = pathlib.Path(sys.argv[1]).expanduser()


async def demo(session):
    await session.initialize()
    tools = await session.list_tools()
    print("tools:", ", ".join(t.name for t in tools.tools))
    r = await session.call_tool("query", {"sql": "SELECT basename, status FROM documents WHERE type = 'project' ORDER BY 1"})
    print(json.dumps(r.structured_content))
    r = await session.call_tool("search", {"query": "budget review"})
    print(r.structured_content["hits"][0]["path"])


async def main():
    if sys.argv[2:] == ["http"]:
        token = (VAULT / ".vaultdb/server.token").read_text().strip()
        http = httpx2.AsyncClient(headers={"Authorization": f"Bearer {token}"})
        async with http, streamable_http_client("http://127.0.0.1:8765/mcp", http_client=http) as (r, w, *_):
            async with ClientSession(r, w) as s:
                await demo(s)
    else:
        server = StdioServerParameters(command="vaultdb", args=["-C", str(VAULT), "serve", "--stdio"])
        async with stdio_client(server) as (r, w):
            async with ClientSession(r, w) as s:
                await demo(s)


asyncio.run(main())
```

```sh
uv run mcp_demo.py ~/demo-vault        # stdio
uv run mcp_demo.py ~/demo-vault http   # HTTP, server running
```

Without uv, install the same version: `pip install 'mcp>=2.3,<3'`. If you see
`ImportError: cannot import name 'streamable_http_client'` or
`'CallToolResult' object has no attribute 'structured_content'`, your SDK is
older than 2.3. Those versions name them `streamablehttp_client` and
`structuredContent`.

## Next steps

- [README](README.md): every command, VaultDB SQL, search syntax, and how to
  edit note bodies, move notes and add attachments.
- [`docs/JSON-API.md`](docs/JSON-API.md): the HTTP reference, plus a Python
  client.
- Clean up: `rm -rf ~/demo-vault`. To remove VaultDB from a real vault,
  delete its `.vaultdb/` folder. Your notes are never stored anywhere else.
