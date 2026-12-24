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
server = StdioServer(["node", sys.argv[1]], {"FIRECRAWL_API_URL": api.url, "FIRECRAWL_API_KEY": "fc-dummy"})
tools, cursor = [], None
while True:
    page = server.request("tools/list", {"cursor": cursor} if cursor else {})["result"]
    tools += page["tools"]
    cursor = page.get("nextCursor")
    if not cursor:
        break
server.close()
for name, value in (("initialize.json", server.init["result"]), ("tools.json", tools)):
    (out / name).write_text(json.dumps(value, ensure_ascii=False, indent=1), encoding="utf-8")
print(server.init["result"]["serverInfo"], len(tools), "tools,", len(api.requests), "requests made")
