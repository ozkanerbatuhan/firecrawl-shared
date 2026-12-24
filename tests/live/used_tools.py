"""Call the tools that are in real use against the real API, once with the old setup and once with the
shared server, and compare the shape of the answers. Costs a few credits.

Feedback is left out because it would send a rating to Firecrawl.

Usage: python used_tools.py <firecrawl-shared.exe> <firecrawl-local.exe> [tool name part ...]
"""
import json
import pathlib
import sys
import threading
import time

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1] / "parity"))
from http_server import SharedServer  # noqa: E402
from stdio_client import StdioServer  # noqa: E402

CRATE = {"provider": "firecrawl-docs-rs", "capability": "crates/get",
         "options": {"ids": ["itoa"], "include": ["fields"]}}

# (tool, arguments); a callable gets the answers so far and returns the arguments.
STEPS = [
    ("firecrawl_search", {"query": "axum server sent events keep alive", "limit": 3}),
    ("firecrawl_map", {"url": "https://docs.rs/axum", "limit": 5}),
    ("alexandria_library_search", {"command": "ls /library/developer"}),
    ("alexandria_library_read", {"calls": [CRATE]}),
    ("firecrawl_research_search_papers", {"query": "photoplethysmography motion artifact", "k": 3}),
    ("firecrawl_research_read_paper", {"paperId": "arxiv:1706.03762", "question": "What is multi-head attention?", "k": 2}),
    ("firecrawl_developer_search", {"query": "axum sse keep alive", "limit": 3}),
    ("shopping_search", {"query": "usb c cable", "country": "us"}),
    ("firecrawl_batch_create", {"ops": [{"op": "scrape", "url": "https://example.com"}]}),
    ("firecrawl_batch_status", lambda seen: {"jobId": job_id(seen), "wait": True, "timeoutMs": 45000}),
    ("firecrawl_batch_export", lambda seen: {"jobId": job_id(seen), "format": "json", "inline": True}),
    ("firecrawl_interact", {"url": "https://example.com", "code": "console.log(await page.title())", "language": "node"}),
    ("firecrawl_interact_stop", lambda seen: {"scrapeId": find(seen["firecrawl_interact"], "scrapeId") or "none"}),
    ("firecrawl_crawl", {"url": "https://example.com", "limit": 1}),
    ("firecrawl_check_crawl_status", lambda seen: {"id": find(seen["firecrawl_crawl"], "id") or "none"}),
]


def find(value, key):
    if isinstance(value, dict):
        if isinstance(value.get(key), str):
            return value[key]
        value = list(value.values())
    if isinstance(value, list):
        for item in value:
            found = find(item, key)
            if found:
                return found
    return None


def job_id(seen):
    return find(seen["firecrawl_batch_create"], "jobId") or find(seen["firecrawl_batch_create"], "id") or "job_none"


def body(reply):
    result = reply.get("result")
    if result is None:
        return {"refused": reply.get("error")}
    if result.get("structuredContent") is not None:
        return result["structuredContent"]
    text = result["content"][0].get("text", "") if result.get("content") else ""
    try:
        return json.loads(text)
    except ValueError:
        return {"text": text}


def shape(value, depth=3):
    if isinstance(value, dict) and depth:
        return {key: shape(item, depth - 1) for key, item in sorted(value.items())}
    if isinstance(value, list) and depth:
        return [shape(value[0], depth - 1)] if value else []
    return type(value).__name__


def differences(a, b, path=""):
    if isinstance(a, dict) and isinstance(b, dict):
        for key in sorted(a.keys() | b.keys()):
            if key not in a or key not in b:
                yield f"{path}.{key} only in {'old' if key in a else 'new'}"
            else:
                yield from differences(a[key], b[key], f"{path}.{key}")
    elif isinstance(a, list) and isinstance(b, list):
        if a and b:
            yield from differences(a[0], b[0], path + "[]")
        elif a != b:
            yield f"{path} empty in {'new' if a else 'old'}"
    elif a != b:
        yield f"{path} {a if isinstance(a, str) else 'nested'} / {b if isinstance(b, str) else 'nested'}"


def run(server, out, times, failed):
    for tool, arguments in STEPS:
        began = time.time()
        try:
            arguments = arguments(out) if callable(arguments) else arguments
            reply = server.request("tools/call", {"name": tool, "arguments": arguments})
        except Exception as error:
            reply = {"error": f"{type(error).__name__}: {error}"}
        out[tool], times[tool] = body(reply), time.time() - began
        if "error" in reply or reply["result"].get("isError"):
            failed[tool] = json.dumps(out[tool])[:300]


def credits(server):
    return find_number(body(server.request("tools/call", {"name": "firecrawl_credit_usage", "arguments": {}})), "remaining")


def find_number(value, part):
    if isinstance(value, dict):
        for key, item in value.items():
            if part in key.lower() and isinstance(item, (int, float)):
                return item
            found = find_number(item, part)
            if found is not None:
                return found
    return None


def main():
    if sys.argv[3:]:
        STEPS[:] = [step for step in STEPS if any(part in step[0] for part in sys.argv[3:])]
    config = json.loads((pathlib.Path.home() / ".claude.json").read_text(encoding="utf-8"))
    key = config["mcpServers"]["firecrawl"]["env"]["FIRECRAWL_API_KEY"]
    old = StdioServer([sys.argv[2], "mcp"], {"FIRECRAWL_API_KEY": key})
    new = SharedServer(sys.argv[1], {"FIRECRAWL_API_KEY": key})
    try:
        client = new.client()
        start = credits(client), credits(old)
        sides = [({}, {}, {}), ({}, {}, {})]
        pair = [threading.Thread(target=run, args=(server, *side)) for server, side in zip((old, client), sides)]
        for thread in pair:
            thread.start()
        for thread in pair:
            thread.join()
        (a, times_a, failed_a), (b, times_b, failed_b) = sides
        for tool, _ in STEPS:
            found = list(differences(shape(a[tool]), shape(b[tool])))
            state = "/".join("failed" if tool in failed else "ok" for failed in (failed_a, failed_b))
            print(f"{state:10} old {times_a[tool]:5.1f} s  new {times_b[tool]:5.1f} s  {tool}  {'same shape' if not found else '; '.join(found[:6])}")
            for name, failed in (("old", failed_a), ("new", failed_b)):
                if tool in failed:
                    print(f"           {name}: {failed[tool]}")
        print("credits left: before", *start, "after", credits(client))
    finally:
        old.close()
        new.close()


if __name__ == "__main__":
    main()
