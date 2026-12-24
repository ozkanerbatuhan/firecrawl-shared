"""Kill the installed server and open a new Claude Code session at once, before the start task brings it back.

Uses the user's own config, so run it after manage.py on. Shows what a session opened in the gap gets.

Usage: python session_in_gap.py
"""
import json
import pathlib
import shutil
import subprocess
import sys
import tempfile
import threading
import time

ROOT = pathlib.Path(__file__).resolve().parents[2]
sys.path[:0] = [str(ROOT / "scripts"), str(ROOT / "tests" / "live"), str(ROOT / "tests" / "parity")]
import manage  # noqa: E402
from installed import server_process  # noqa: E402

PROMPT = (
    "Call the MCP tool mcp__firecrawl__firecrawl_scrape on https://example.com, and no other scraping tool. If it is missing "
    "or fails, run the shell command `sleep 20` in the foreground, look for it again with ToolSearch "
    "(query `select:mcp__firecrawl__firecrawl_scrape`) and try again, at most five times. "
    "Then answer with the page's title, or with NO TOOL."
)


def main():
    old = server_process()
    began = time.time()
    back = []

    def watch():
        while not back:
            if manage.health():
                back.append(time.time() - began)
            time.sleep(0.25)

    old.kill()
    old.wait(10)
    watcher = threading.Thread(target=watch)
    watcher.start()
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as folder:
        process = subprocess.Popen(
            [shutil.which("claude"), "-p", PROMPT, "--model", "haiku", "--allowedTools", "mcp__firecrawl", "Bash(sleep:*)",
             "--disallowedTools", "mcp__claude_ai_Firecrawl",
             "--output-format", "stream-json", "--verbose"],
            cwd=folder, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL)
        for raw in process.stdout:
            try:
                event = json.loads(raw)
            except ValueError:
                continue
            at = f"{time.time() - began:5.1f} s"
            if event.get("subtype") == "init":
                state = [s["status"] for s in event["mcp_servers"] if s["name"] == "firecrawl"]
                print(at, "session starts, firecrawl:", state, "tools:", sum(t.startswith("mcp__firecrawl__") for t in event["tools"]))
            content = (event.get("message") or {}).get("content")
            for part in content if isinstance(content, list) else []:
                if part.get("type") == "tool_use":
                    print(at, "call", part["name"], json.dumps(part["input"])[:100])
                if part.get("type") == "tool_result":
                    print(at, "  ->", "failed" if part.get("is_error") else "ok", json.dumps(part["content"])[:160])
            if event.get("type") == "result":
                print(at, "answer:", str(event.get("result"))[:200])
        process.wait(10)
    watcher.join(90)
    print(f"server back after {back[0]:.1f} s, pid {old.pid} -> {server_process().pid}")


if __name__ == "__main__":
    main()
