"""Memory for one, three and six clients: a firecrawl-local process each, against one shared server.

Every client connects and lists the tools, as an agent session does when it opens. No page is loaded, so
this needs no key and costs no credits. Takes about a minute. The programs are measured one setup at a time.

Usage: python session_memory.py <firecrawl-shared program> <firecrawl-local program> [clients ...]
"""
import pathlib
import sys
import time

import psutil

ROOT = pathlib.Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tests" / "parity"))
from http_server import SharedServer  # noqa: E402
from stdio_client import StdioServer  # noqa: E402

SETTLE = 5


def measure(pids):
    """Processes and private memory in MB, for the given programs and everything they started."""
    count = size = 0
    for pid in pids:
        root = psutil.Process(pid)
        for process in [root, *root.children(recursive=True)]:
            try:
                memory = process.memory_full_info()
                size += getattr(memory, "private", None) or memory.uss
                count += 1
            except psutil.Error:
                continue
    return count, size / 2**20


def one_each(program, clients):
    servers = []
    try:
        for _ in range(clients):
            servers.append(StdioServer([program, "mcp"], {"FIRECRAWL_API_KEY": "fc-dummy"}))
            servers[-1].request("tools/list", {})
        time.sleep(SETTLE)
        return measure([server.proc.pid for server in servers])
    finally:
        for server in servers:
            server.close()


def shared(program, clients):
    server = SharedServer(program)
    try:
        for index in range(clients):
            server.client(f"client-{index}").request("tools/list", {})
        time.sleep(SETTLE)
        return measure([server.proc.pid])
    finally:
        server.close()


def main():
    print("clients | one server each         | shared")
    for clients in [int(count) for count in sys.argv[3:]] or [1, 3, 6]:
        (many, before), (few, after) = one_each(sys.argv[2], clients), shared(sys.argv[1], clients)
        print(f"{clients:7} | {many:3} processes {before:6.0f} MB | {few:2} process {after:4.0f} MB", flush=True)


if __name__ == "__main__":
    main()
