"""What a real Claude Code session sees when the installed server is killed under it.

The session scrapes, the server is killed, the session scrapes again at once, waits, and scrapes a
third time. Takes about two minutes because the session waits between its calls.

Usage: python session_kill.py
"""
import json
import pathlib
import shutil
import subprocess
import sys
import tempfile
import time

ROOT = pathlib.Path(__file__).resolve().parents[2]
sys.path[:0] = [str(ROOT / "tests" / "live"), str(ROOT / "scripts")]
import manage  # noqa: E402
from installed import server_process  # noqa: E402

PROMPT = (
    "This is a connection test. Do these steps in order, one tool call at a time, even when a call fails. "
    "1) firecrawl_scrape https://example.com. 2) Bash: sleep 3. 3) firecrawl_scrape https://example.com again. "
    "4) Bash: sleep 75. 5) firecrawl_scrape https://example.com again. "
    "Then answer with the exact error text of any call that failed."
)


def main():
    token = manage.stored()["token"]
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as folder:
        config = pathlib.Path(folder) / "mcp.json"
        config.write_text(json.dumps({"mcpServers": {"firecrawl": {
            "type": "http", "url": f"http://127.0.0.1:{manage.PORT}/mcp", "headers": {"Authorization": f"Bearer {token}"},
        }}}), encoding="utf-8")
        command = [shutil.which("claude"), "-p", PROMPT, "--model", "haiku", "--mcp-config", str(config),
                   "--strict-mcp-config", "--allowedTools", "mcp__firecrawl", "Bash(sleep:*)",
                   "--output-format", "stream-json", "--verbose"]
        process = subprocess.Popen(command, cwd=folder, stdout=subprocess.PIPE, stdin=subprocess.DEVNULL)
        began, killed = time.time(), False
        for raw in process.stdout:
            event = json.loads(raw)
            if event.get("type") == "result":
                print("answer:", event.get("result"))
            if event.get("type") not in ("assistant", "user"):
                continue
            for part in event["message"]["content"]:
                if not isinstance(part, dict):
                    continue
                if part.get("type") == "tool_use":
                    print(f"{time.time() - began:6.1f} s  call {part['name']}")
                if part.get("type") == "tool_result":
                    text = json.dumps(part.get("content"))[:260]
                    print(f"{time.time() - began:6.1f} s  {'FAILED' if part.get('is_error') else 'ok'}  {text}")
                    if not killed and "documentation examples" in text:
                        server_process().kill()
                        killed = True
                        print(f"{time.time() - began:6.1f} s  server killed")
        process.wait(30)
    print("server now:", manage.health())


if __name__ == "__main__":
    main()
