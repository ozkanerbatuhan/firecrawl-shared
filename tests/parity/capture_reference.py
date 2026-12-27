"""Save the npm package's initialize and tools/list answers, which the shared server serves as its own.

Usage: python capture_reference.py <path to firecrawl-mcp/dist/index.js> <out dir>
"""
import json
import pathlib
import sys

from mock_api import MockApi
from stdio_client import StdioServer

out = pathlib.Path(sys.argv[2])
out.mkdir(parents=True, exist_ok=True)
api = MockApi()


def capture(key):
    server = StdioServer(["node", sys.argv[1]], {"FIRECRAWL_API_URL": api.url, "FIRECRAWL_API_KEY": key})
    tools, cursor = [], None
    while True:
        page = server.request("tools/list", {"cursor": cursor} if cursor else {})["result"]
        tools += page["tools"]
        cursor = page.get("nextCursor")
        if not cursor:
            break
    server.close()
    return server.init["result"], tools


initialize, tools = capture("fc-dummy")
bare, fewer = capture(None)
described = {tool["name"]: tool["description"] for tool in tools}
listed = {tool["name"] for tool in fewer}
without_key = {
    "instructions": bare["instructions"],
    "leftOut": [name for name in described if name not in listed],
    "descriptions": {t["name"]: t["description"] for t in fewer if t["description"] != described[t["name"]]},
}
for name, value in (("initialize.json", initialize), ("tools.json", tools), ("without_key.json", without_key)):
    (out / name).write_text(json.dumps(value, ensure_ascii=False, indent=1), encoding="utf-8")
print(initialize["serverInfo"], len(tools), "tools,", len(fewer), "without a key,", len(api.requests), "requests made")
