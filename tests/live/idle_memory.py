"""Load ten pages through five clients at once on the installed server, then follow its memory for an hour.

Usage: python idle_memory.py [minutes]
"""
import json
import pathlib
import sys
import threading
import time

ROOT = pathlib.Path(__file__).resolve().parents[2]
sys.path[:0] = [str(ROOT / "tests" / "live"), str(ROOT / "tests" / "parity"), str(ROOT / "scripts")]
import manage  # noqa: E402
from compare_pages import PAGES, show, tree  # noqa: E402
from http_server import HttpClient  # noqa: E402
from installed import server_process  # noqa: E402


def load(token, index, failed):
    client = HttpClient(manage.PORT, token, f"idle-{index}")
    for url in PAGES[index::5]:
        reply = client.request("tools/call", {"name": "firecrawl_scrape", "arguments": {"url": url, "maxAge": 0}})
        if reply.get("error") or reply["result"].get("isError"):
            failed.append(url)


def main():
    last = float(sys.argv[1]) if sys.argv[1:] else 61
    token = manage.stored()["token"]
    pid = server_process().pid
    print("pid", pid, "before:", show(tree(pid)), flush=True)
    failed, began = [], time.time()
    threads = [threading.Thread(target=load, args=(token, i, failed)) for i in range(5)]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    print(f"ten pages through five clients in {time.time() - began:.0f} s, failed: {failed}", flush=True)
    idle = time.time()
    calls = manage.health()["calls"]
    for minute in sorted({0, 1, 6, 15, 30, 45, last}):
        if minute > last:
            break
        time.sleep(max(0, idle + minute * 60 - time.time()))
        state = manage.health()
        print(f"{time.strftime('%H:%M:%S')} idle {minute:4.0f} min: {show(tree(pid))}, other calls since {state['calls'] - calls}", flush=True)


if __name__ == "__main__":
    main()
