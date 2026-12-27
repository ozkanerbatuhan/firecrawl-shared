"""Compare the shared server with the npm package, call by call.

Both get the same tool call and talk to a stand-in API; the requests they send
and the results they return must match. No key and no network are needed.

The ways in which they are known to differ are listed in known_differences.json. A new one fails the run.
After closing a gap, run again with --record to take it off the list.

Usage: python parity.py <firecrawl-shared program> <firecrawl-mcp/dist/index.js> [cases|fuzz|all]
                        [--no-key] [--shard I/N] [--only TOOL] [--show N] [--all-differences] [--record]
"""
import argparse
import json
import pathlib
import re
import tempfile
import time

from cases import BASE, CASES
from http_server import SharedServer
from mock_api import MockApi
from stdio_client import StdioServer

ROOT = pathlib.Path(__file__).resolve().parents[2]
KNOWN = pathlib.Path(__file__).with_name("known_differences.json")
UUIDS = re.compile(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
KNOWN_UUID = "0195c2a0-1111-7000-8000-000000000001"
ODD_VALUES = [None, True, 0, -1, 7, 2.5, 10**7, "", "zzz", "https://b.com", [], ["zzz"], [1], {}, {"zzz": 1}]


def generated():
    tools = json.loads((ROOT / "assets/tools.json").read_text(encoding="utf-8"))
    for tool in tools:
        name, base = tool["name"], BASE[tool["name"]]
        properties = tool["inputSchema"].get("properties", {})
        yield name, {}, []
        yield name, {**base, "made_up": 1}, []
        for key, schema in properties.items():
            if key in base:
                yield name, {k: v for k, v in base.items() if k != key}, []
            for value in ODD_VALUES + schema.get("enum", [])[:3]:
                yield name, {**base, key: value}, []


def normal(value, replace):
    text = json.dumps(value, ensure_ascii=False, sort_keys=True)
    for old, new in replace:
        text = text.replace(old, new)
    return json.loads(UUIDS.sub(lambda m: m[0] if m[0] == KNOWN_UUID else "<uuid>", text))


def differences(a, b, path=""):
    if type(a) is not type(b) and not (isinstance(a, (int, float)) and isinstance(b, (int, float))):
        return [f"{path}: npm {json.dumps(a)[:300]} | shared {json.dumps(b)[:300]}"]
    if isinstance(a, dict):
        out = []
        for key in sorted(set(a) | set(b)):
            if key not in a or key not in b:
                side, value = ("shared", b[key]) if key in b else ("npm", a[key])
                out.append(f"{path}.{key}: only in {side}: {json.dumps(value)[:300]}")
            else:
                out += differences(a[key], b[key], f"{path}.{key}")
        return out
    if isinstance(a, list) and len(a) == len(b):
        return [d for i, (x, y) in enumerate(zip(a, b)) for d in differences(x, y, f"{path}[{i}]")]
    if a == b:
        return []
    if isinstance(a, str) and isinstance(b, str):
        at = next((i for i, (x, y) in enumerate(zip(a, b)) if x != y), min(len(a), len(b)))
        start = max(0, at - 40)
        return [f"{path}: at {at}: npm {a[start:at + 160]!r} | shared {b[start:at + 160]!r}"]
    return [f"{path}: npm {json.dumps(a)[:300]} | shared {json.dumps(b)[:300]}"]


def kind_of(tool, found):
    """Calls that differ in the same way share a kind: the tool and its first difference, without numbers."""
    return tool, re.sub(r"\d+", "#", found[0])[:90]


def known_kinds():
    if not KNOWN.exists():
        return set()
    return {(entry["tool"], entry["difference"]) for entry in json.loads(KNOWN.read_text(encoding="utf-8"))}


def record(seen):
    entries = [{"tool": tool, "difference": difference, "example": args} for (tool, difference), args in sorted(seen.items(), key=lambda item: item[0])]
    KNOWN.write_text(json.dumps(entries, ensure_ascii=False, indent=1) + "\n", encoding="utf-8", newline="\n")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("exe")
    parser.add_argument("node")
    parser.add_argument("what", nargs="?", default="all", choices=["cases", "fuzz", "all"])
    parser.add_argument("--no-key", action="store_true", help="start both without a Firecrawl key")
    parser.add_argument("--shard", default="0/1")
    parser.add_argument("--only")
    parser.add_argument("--show", type=int, default=12)
    parser.add_argument("--all-differences", action="store_true", help="show the known differences too")
    parser.add_argument("--record", action="store_true", help="write known_differences.json again from a full run")
    options = parser.parse_args()
    full = options.what == "all" and options.shard == "0/1" and not options.only
    if options.record and (options.no_key or not full):
        parser.error("--record needs a full run: no cases, fuzz, --no-key, --shard or --only")
    shard, shards = map(int, options.shard.split("/"))

    work = (CASES if options.what != "fuzz" else []) + (list(generated()) if options.what != "cases" else [])
    work = [w for i, w in enumerate(work) if i % shards == shard and options.only in (None, w[0])]
    sample = pathlib.Path(tempfile.mkdtemp()) / "sample.html"
    sample.write_text("<h1>Hi</h1>", encoding="utf-8")

    def filled(value):
        return json.loads(json.dumps(value).replace("$FILE", str(sample).replace("\\", "/")))

    apis = MockApi(), MockApi()
    key = {"FIRECRAWL_API_KEY": None if options.no_key else "fc-dummy"}
    npm = StdioServer(["node", options.node], {"FIRECRAWL_API_URL": apis[0].url, **key})
    shared = SharedServer(options.exe, {"FIRECRAWL_SHARED_API_URL": apis[1].url, **key})
    client = shared.client()
    known = known_kinds()
    failed, seen, shown, protocol, began = 0, {}, 0, [], time.time()
    try:
        for method in ("tools/list", "resources/list", "prompts/list"):
            for line in differences(npm.request(method, {}).get("result"), client.request(method, {}).get("result")):
                protocol.append(f"{method} {line}")
        for line in differences(npm.init["result"], client.init["result"]):
            protocol.append(f"initialize {line}")
        for tool, args, answers in work:
            args, outcome = filled(args), []
            for api, server in zip(apis, (npm, client)):
                api.reset(answers)
                try:
                    reply = server.request("tools/call", {"name": tool, "arguments": args})
                except Exception as error:  # a dead server fails every later case; report the first
                    reply = {"crash": f"{type(error).__name__}: {error}"}
                reply = {k: v for k, v in reply.items() if k in ("result", "error", "crash")}
                requests = sorted(api.requests, key=lambda r: json.dumps(r["path"]))
                outcome.append(normal({"requests": requests, "reply": reply}, [(api.url, "<api>")]))
            found = differences(*outcome)
            if found:
                failed += 1
                kind = kind_of(tool, found)
                if kind in seen:
                    continue
                seen[kind] = json.loads(json.dumps(args).replace(str(sample).replace("\\", "/"), "$FILE"))
                if (options.all_differences or kind not in known) and shown < options.show:
                    shown += 1
                    print(f"\nDIFF {tool} {json.dumps(args, ensure_ascii=False)[:300]}")
                    for line in found[:4]:
                        print("   ", line[:700])
    finally:
        npm.close()
        shared.close()
    for line in protocol:
        print("PROTOCOL", line)
    new = [kind for kind in seen if kind not in known]
    print(f"\n{len(work)} calls, {len(work) - failed} the same, {failed} differ in {len(seen)} ways "
          f"({len(new)} not on the list), {time.time() - began:.0f} s")
    if options.record:
        record(seen)
        print(f"wrote {len(seen)} known differences to {KNOWN.name}")
        raise SystemExit(1 if protocol else 0)
    if full and not options.no_key:
        for tool, difference in sorted(known - set(seen)):
            print(f"no longer differs, take it off with --record: {tool} {difference}")
    raise SystemExit(1 if new or protocol else 0)


if __name__ == "__main__":
    main()
