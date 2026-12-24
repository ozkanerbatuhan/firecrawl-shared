"""Scrape the same pages with the old setup and with the shared server, and compare text, time and memory.

Uses the network and the key in ~/.claude.json. Pages load on this machine, so scrapes are free
unless a page blocks it.

Usage: python compare_pages.py <firecrawl-shared.exe> <firecrawl-local.exe>
"""
import difflib
import json
import pathlib
import sys
import threading
import time

import psutil

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1] / "parity"))
from http_server import SharedServer  # noqa: E402
from stdio_client import StdioServer  # noqa: E402

PAGES = [
    "https://example.com",
    "https://en.wikipedia.org/wiki/Heart_rate",
    "https://docs.rs/axum/latest/axum/",
    "https://developer.mozilla.org/en-US/docs/Web/HTTP/Headers/Origin",
    "https://doc.rust-lang.org/book/ch01-00-getting-started.html",
    "https://github.com/tokio-rs/axum",
    "https://docs.python.org/3/library/json.html",
    "https://arxiv.org/abs/1706.03762",
    "https://react.dev/learn",
    "https://www.w3.org/WAI/ER/tests/xhtml/testfiles/resources/pdf/dummy.pdf",
]


def tree(pid):
    """Private memory in MB of a process and everything it started, by program."""
    root = psutil.Process(pid)
    sizes = {}
    for process in [root, *root.children(recursive=True)]:
        try:
            name = process.name().lower()
            count, size = sizes.get(name, (0, 0))
            sizes[name] = count + 1, size + process.memory_info().private / 2**20
        except psutil.Error:
            pass
    return sizes


def show(sizes):
    parts = ", ".join(f"{count}x {name} {size:.0f}" for name, (count, size) in sorted(sizes.items()))
    return f"{sum(size for _, size in sizes.values()):.0f} MB private ({parts})"


def scrape(server, url, out):
    began = time.time()
    try:
        reply = server.request("tools/call", {"name": "firecrawl_scrape", "arguments": {"url": url, "formats": ["markdown"], "maxAge": 0}})
        result = reply.get("result") or {"isError": True, "content": [{"text": json.dumps(reply.get("error"))}]}
        text = result["content"][0]["text"]
        try:
            text = json.loads(text).get("markdown", text)
        except ValueError:
            pass
        out[url] = ("error: " if result.get("isError") else "") + text, time.time() - began
    except Exception as error:
        out[url] = f"error: {type(error).__name__}: {error}", time.time() - began


def main():
    config = json.loads((pathlib.Path.home() / ".claude.json").read_text(encoding="utf-8"))
    key = config["mcpServers"]["firecrawl"]["env"]["FIRECRAWL_API_KEY"]
    old = StdioServer([sys.argv[2], "mcp"], {"FIRECRAWL_API_KEY": key})
    new = SharedServer(sys.argv[1], {"FIRECRAWL_API_KEY": key})
    try:
        client = new.client()
        print("idle at start  old:", show(tree(old.proc.pid)), "\n               new:", show(tree(new.proc.pid)))
        for url in PAGES:
            before, after = {}, {}
            pair = [threading.Thread(target=scrape, args=a) for a in ((old, url, before), (client, url, after))]
            for thread in pair:
                thread.start()
            for thread in pair:
                thread.join()
            (a, seconds_a), (b, seconds_b) = before[url], after[url]
            ratio = 1.0 if a == b else difflib.SequenceMatcher(None, a.split(), b.split(), autojunk=False).ratio() if len(a) < 200_000 else -1
            print(f"{ratio:6.3f} same  old {len(a):7} chars {seconds_a:5.1f} s  new {len(b):7} chars {seconds_b:5.1f} s  {url}")
            if a.startswith("error") or b.startswith("error"):
                print("        old:", a[:150].replace("\n", " "), "\n        new:", b[:150].replace("\n", " "))
        time.sleep(5)
        print("after 10 pages old:", show(tree(old.proc.pid)), "\n               new:", show(tree(new.proc.pid)))
    finally:
        old.close()
        new.close()


if __name__ == "__main__":
    main()
