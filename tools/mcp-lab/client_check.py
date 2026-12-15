"""Conformance check of mcp-lab with the official Python MCP SDK (an independent
client implementation). Runs the same scenario over stdio and streamable HTTP.

    uv run --no-project --with 'mcp>=2.3,<3' python -I tools/mcp-lab/client_check.py \
        target/release/mcp-lab <vault-copy> [http-url]

The vault is modified (one property write): pass a copy.
"""

import asyncio
import sys

from mcp import ClientSession, StdioServerParameters
from mcp.client.stdio import stdio_client
from mcp.client.streamable_http import streamable_http_client


def attr(obj, snake, camel):
    """The SDK renamed fields to snake_case in 2.x; accept both."""
    return getattr(obj, snake) if hasattr(obj, snake) else getattr(obj, camel)


async def scenario(session: ClientSession, label: str) -> None:
    init = await session.initialize()
    info = attr(init, "server_info", "serverInfo")
    print(f"[{label}] protocol {attr(init, 'protocol_version', 'protocolVersion')}, server {info.name if info else '?'}")
    tools = await session.list_tools()
    print(f"[{label}] tools: {sorted(t.name for t in tools.tools)}")

    async def call(name, args):
        r = await session.call_tool(name, args)
        structured = attr(r, "structured_content", "structuredContent")
        data = structured if structured is not None else r.content[0].text
        return attr(r, "is_error", "isError"), data

    err, info = await call("vault_info", {})
    assert not err, info
    print(f"[{label}] vault_info: {info['notes']} notes, properties {[p['key'] for p in info['properties']][:6]}")

    err, q = await call("query", {"sql": "SELECT path, name, quantity FROM documents WHERE type = 'inventory-item'"})
    assert not err, q
    print(f"[{label}] query: columns {q['columns']} rows {q['rows']}")
    path = q["rows"][0][0]

    err, bad = await call("query", {"sql": "SELEC nonsense"})
    print(f"[{label}] bad SQL -> isError={err}: {str(bad)[:90]}")
    assert err

    err, note = await call("read_note", {"path": path})
    assert not err, note
    rev = note["revision"]
    print(f"[{label}] read_note {path}: {rev[:20]}…")

    new_qty = 7 if label == "stdio" else 9
    err, w = await call("set_property", {"path": path, "key": "quantity", "value": new_qty, "expected_revision": rev})
    assert not err, w
    print(f"[{label}] set_property quantity={new_qty} -> new revision {w['revision'][:20]}…")

    err, q2 = await call("query", {"sql": f"SELECT quantity FROM documents WHERE path = '{path}'"})
    assert not err and q2["rows"] == [[str(new_qty)]], q2  # values are text; typed at query time
    print(f"[{label}] read-your-writes: quantity is now {q2['rows'][0][0]}")

    err, stale = await call("set_property", {"path": path, "key": "quantity", "value": 1, "expected_revision": rev})
    print(f"[{label}] stale revision -> isError={err}: {str(stale)[:100]}")
    assert err and "conflict" in str(stale)

    err, esc = await call("read_note", {"path": "../../Cargo.toml"})
    print(f"[{label}] path escape -> isError={err}: {str(esc)[:80]}")
    assert err


async def main() -> None:
    binary, vault = sys.argv[1], sys.argv[2]
    params = StdioServerParameters(command=binary, args=["stdio", vault])
    async with stdio_client(params) as (r, w):
        async with ClientSession(r, w) as s:
            await scenario(s, "stdio")
    if len(sys.argv) > 3:
        async with streamable_http_client(sys.argv[3]) as t:
            async with ClientSession(t[0], t[1]) as s:
                await scenario(s, "http")
    print("OK")


asyncio.run(main())
