# mcp-lab

VaultDB over MCP with `rmcp` (spike 5, `docs/spikes/05-mcp-rmcp.md`): one engine
core, served over MCP stdio, MCP streamable HTTP and a plain JSON API.

## Commands

```sh
cargo build --release -p mcp-lab
B=target/release/mcp-lab

$B stdio <vault> [--log FILE]              # MCP over stdio (logs never go to stdout)
$B http  <vault> [--port N] [--log FILE]   # MCP at http://127.0.0.1:N/mcp (default 8765),
                                           # plus POST /api/query {"sql", "limit"} and GET /api/info
```

Every route accepts only loopback `Host` (and `Origin`, if sent) values; anything
else gets 403 (DNS-rebinding protection).

The log records every tool call with the client's name and negotiated protocol
version, and every HTTP request with its MCP headers.

Writes change the vault. Point it at a copy, e.g.
`cp -r tests/fixtures/frontmatter-vault target/mcp-lab-scratch/vault`.

## Tools

| Tool | Kind | What |
|---|---|---|
| `vault_info` | read-only | note count, folders, every property with note count, kinds and example values |
| `query` | read-only | one VaultDB SQL `SELECT` (dialect from spike 2, described in the tool description); named columns, `limit` (default 100, max 1000), `total_rows`, `truncated` |
| `read_note` | read-only | full text and `revision` (`blake3:…`) |
| `set_property` | write | one frontmatter property (D1 editor), value as typed JSON, `expected_revision` required, verify-exchange write (D4), index updated before success |

Errors (bad SQL, conflicts, refused edits, paths outside the vault) are tool
results with `isError: true` and a message that says what to do next.

## Clients

```sh
# Claude Code, non-interactively, with only this server and no built-in tools:
echo '{"mcpServers":{"vaultdb":{"command":"'$PWD/$B'","args":["stdio","<vault>"]}}}' > /tmp/vaultdb.json
claude -p "List the inventory items" --mcp-config /tmp/vaultdb.json --strict-mcp-config \
    --tools "" --allowedTools mcp__vaultdb < /dev/null
# HTTP: {"mcpServers":{"vaultdb":{"type":"http","url":"http://127.0.0.1:8765/mcp"}}}

# Official Python SDK (independent client), both transports:
uv run --no-project --with 'mcp>=2.3,<3' python -I tools/mcp-lab/client_check.py $B <vault-copy> http://127.0.0.1:8765/mcp
```

`cargo test -p mcp-lab` runs both transports with raw JSON-RPC (no client library).

## Layout

- `src/core.rs`: the engine thread (SQLite index from `query-lab`, writes through
  `write-lab`'s verify-exchange) and the async `Handle` every interface uses.
- `src/server.rs`: the MCP tools (`rmcp` macros).
- `src/main.rs`: stdio and HTTP (axum) front ends, request logging.
