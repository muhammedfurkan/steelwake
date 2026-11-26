"""Drives `steelwake mcp serve` with the official MCP Python SDK (an independent implementation).

usage: python mcp_sdk_check.py <steelwake-binary> <project-dir>
The project must already have .steelwake/manifest.json. Exits non-zero on any mismatch.
"""
import asyncio
import json
import sys

from mcp import ClientSession, StdioServerParameters
from mcp.client.stdio import stdio_client

EXPECTED_TOOLS = [
    "get_dependencies", "get_diagnostics", "get_documentation", "get_project_context",
    "get_schema", "inspect_module", "list_modules", "list_routes",
]


async def main(binary: str, project: str) -> None:
    params = StdioServerParameters(command=binary, args=["--project", project, "mcp", "serve"])
    async with stdio_client(params) as (read, write):
        async with ClientSession(read, write) as session:
            init = await session.initialize()
            print("negotiated protocol:", init.protocol_version, "| server:", init.server_info.name)
            assert init.server_info.name == "steelwake"
            names = [t.name for t in (await session.list_tools()).tools]
            assert names == EXPECTED_TOOLS, names

            context = await session.call_tool("get_project_context", {})
            assert not context.is_error
            assert context.structured_content["freshness"] == "fresh", context.structured_content
            routes = await session.call_tool("list_routes", {"limit": 1})
            assert routes.structured_content["returned"] == 1
            assert routes.structured_content["next_cursor"] is not None

            bad = await session.call_tool("list_routes", {"limit": 0})
            assert bad.is_error and "SWKM-010" in bad.content[0].text, bad
            denied = await session.call_tool("run_tests", {})
            assert denied.is_error and "SWKM-040" in denied.content[0].text, denied
            print("tools/list, tools/call, validation errors and permission denial OK")


asyncio.run(main(sys.argv[1], sys.argv[2]))
