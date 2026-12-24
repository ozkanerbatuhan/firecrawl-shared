"""Kill the headless browser under the shared server and see whether pages that need it still load.

Usage: python dead_browser.py <firecrawl-shared.exe>
"""
import pathlib
import sys
import time

import psutil

ROOT = pathlib.Path(__file__).resolve().parents[2]
sys.path[:0] = [str(ROOT / "tests" / "parity"), str(ROOT / "scripts")]
import manage  # noqa: E402
from http_server import SharedServer  # noqa: E402


def render(client):
    """Scrape a page through the browser; waitFor rules out the plain fetch."""
    began = time.time()
    reply = client.request("tools/call", {"name": "firecrawl_scrape", "arguments": {
        "url": "https://example.com", "waitFor": 300, "maxAge": 0}})
    page = reply["result"].get("structuredContent") or {}
    engine = page.get("metadata", {}).get("engine")
    return engine or str(reply["result"]["content"][0]["text"])[:200], page.get("warning"), round(time.time() - began, 1)


def lose_browser(server, client, seen_for):
    print("page before:", render(client))
    time.sleep(seen_for)
    started = psutil.Process(server.proc.pid).children()
    for process in started:
        process.kill()
    print(f"killed {[p.name() if p.is_running() else 'browser' for p in started]} {seen_for} s later")
    killed = time.time()
    while time.time() - killed < 25:
        engine, warning, seconds = render(client)
        print(f"  {time.time() - killed:4.1f} s after:", (engine, warning, seconds))
        if engine == "local-browser":
            return True
        time.sleep(2)
    print("STILL BROKEN")
    return False


def main():
    server = SharedServer(sys.argv[1], {"FIRECRAWL_API_KEY": manage.stored()["apiKey"]})
    try:
        client = server.client()
        # Killed at once, before the server had a look at it; then after the server has seen it.
        results = [lose_browser(server, client, seen_for) for seen_for in (0, 5)]
        return 0 if all(results) else 1
    finally:
        server.close()


if __name__ == "__main__":
    sys.exit(main())
