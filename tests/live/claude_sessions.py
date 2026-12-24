"""Run several real Claude Code sessions at once against one shared server.

Each session gets a temporary MCP config, so the user's own config is not read for servers and not
changed. With "installed" in place of the program, the sessions use the user's own config and the
installed server: the check to run after manage.py on. Needs the claude command and the key that
manage.py install stored.

Usage: python claude_sessions.py <firecrawl-shared.exe | installed> [sessions]
"""
import json
import pathlib
import shutil
import subprocess
import sys
import tempfile
import threading
import time

import psutil

ROOT = pathlib.Path(__file__).resolve().parents[2]
sys.path[:0] = [str(ROOT / "tests" / "parity"), str(ROOT / "scripts")]
import manage  # noqa: E402
from http_server import SharedServer  # noqa: E402

TASKS = [
    ("https://example.com", "ls /library/developer"),
    ("https://docs.rs/axum/latest/axum/", "ls /library/finance"),
    ("https://react.dev/learn", "ls /library/news"),
]
PROMPT = (
    "Use only the firecrawl MCP tools. First call firecrawl_scrape on {url} with formats [\"markdown\"]. "
    "Then call alexandria_library_search with the command `{command}`. "
    "Then answer with one line: the page's first heading or sentence, and how many entries the listing had."
)


def session(claude, config, folder, task, out):
    command = [claude, "-p", PROMPT.format(url=task[0], command=task[1]), "--model", "haiku",
               *(["--mcp-config", str(config), "--strict-mcp-config"] if config else []), "--allowedTools", "mcp__firecrawl",
               "--output-format", "stream-json", "--verbose"]
    began = time.time()
    process = subprocess.Popen(command, cwd=folder, stdout=subprocess.PIPE, stderr=subprocess.PIPE, stdin=subprocess.DEVNULL)
    out["pid"] = process.pid
    raw, errors = process.communicate(timeout=240)
    out.update(seconds=time.time() - began, code=process.returncode, errors=errors.decode("utf-8", "replace")[-400:], calls=[])
    for line in raw.decode("utf-8", "replace").splitlines():
        try:
            event = json.loads(line)
        except ValueError:
            continue
        if event.get("type") == "system" and event.get("subtype") == "init":
            out["servers"] = event.get("mcp_servers")
            out["tools"] = sum(name.startswith("mcp__firecrawl__") for name in event.get("tools", []))
        if event.get("type") in ("assistant", "user"):
            for part in event["message"]["content"]:
                if isinstance(part, dict) and part.get("type") == "tool_use":
                    out["calls"].append(part["name"])
                if isinstance(part, dict) and part.get("type") == "tool_result":
                    out["calls"].append("failed" if part.get("is_error") else "ok")
        if event.get("type") == "result":
            out["answer"] = event.get("result")


def children(pid):
    """Names of the programs below a process; those of the old Firecrawl setup are marked."""
    found = []
    try:
        for process in psutil.Process(pid).children(recursive=True):
            try:
                old = "firecrawl" in " ".join(process.cmdline()[:4]).lower() and process.name().lower() != "claude.exe"
                found.append(process.name().lower() + (" (firecrawl)" if old else ""))
            except psutil.Error:
                continue
    except psutil.Error:
        pass
    return found


def run_all(count, config, folder):
    claude = shutil.which("claude")
    results = [{} for _ in range(count)]
    threads = [threading.Thread(target=session, args=(claude, config, folder, TASKS[i % len(TASKS)], results[i])) for i in range(count)]
    for thread in threads:
        thread.start()
    started = set()
    while any(thread.is_alive() for thread in threads):
        for result in results:
            started.update(children(result["pid"]) if "pid" in result else [])
        time.sleep(0.5)
    for index, result in enumerate(results, 1):
        print(f"session {index}:", json.dumps({k: v for k, v in result.items() if v != ""}, ensure_ascii=False))
    print("programs the sessions started:", sorted(started))


def main():
    count = int(sys.argv[2]) if sys.argv[2:] else 2
    if sys.argv[1] == "installed":
        before = manage.health()
        with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as folder:
            run_all(count, None, folder)
        print("installed server before:", before)
        print("installed server after: ", manage.health())
        return
    server = SharedServer(sys.argv[1], {"FIRECRAWL_API_KEY": manage.stored()["apiKey"]})
    try:
        with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as folder:
            config = pathlib.Path(folder) / "mcp.json"
            config.write_text(json.dumps({"mcpServers": {"firecrawl": {
                "type": "http",
                "url": f"http://127.0.0.1:{server.port}/mcp",
                "headers": {"Authorization": f"Bearer {server.token}"},
            }}}), encoding="utf-8")
            run_all(count, config, folder)
        memory = psutil.Process(server.proc.pid).memory_info()
        print(f"shared server: {memory.private / 2**20:.0f} MB private, children {children(server.proc.pid)}")
    finally:
        server.close()


if __name__ == "__main__":
    main()
