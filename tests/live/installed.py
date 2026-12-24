"""Check the installed server: no window, kill and restart by the start task, what a client sees.

Kills only the installed copy in %LOCALAPPDATA%\\firecrawl-shared. Runs for about a minute and a half.

Usage: python installed.py [kill]
"""
import ctypes
import http.client
import json
import pathlib
import sys
import time
from ctypes import wintypes

import psutil

ROOT = pathlib.Path(__file__).resolve().parents[2]
sys.path[:0] = [str(ROOT / "tests" / "parity"), str(ROOT / "scripts")]
import manage  # noqa: E402
from http_server import HttpClient  # noqa: E402


def server_process():
    for process in psutil.process_iter(["name", "exe"]):
        if process.info["name"] == "firecrawl-shared.exe" and pathlib.Path(process.info["exe"] or "") == manage.EXE:
            return process
    return None


def windows_of(pids):
    found = []

    @ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
    def visit(handle, _):
        pid = wintypes.DWORD()
        ctypes.windll.user32.GetWindowThreadProcessId(handle, ctypes.byref(pid))
        if pid.value in pids and ctypes.windll.user32.IsWindowVisible(handle):
            found.append(pid.value)
        return True

    ctypes.windll.user32.EnumWindows(visit, 0)
    return found


def scrape(client, url="https://example.com"):
    reply = client.request("tools/call", {"name": "firecrawl_scrape", "arguments": {"url": url, "maxAge": 0}})
    return not reply["result"].get("isError") and "documentation examples" in json.dumps(reply)


def main():
    token = manage.stored()["token"]
    process = server_process()
    print("pid", process.pid, "parent", process.parent().name() if process.parent() else None)
    print("listens on", sorted({c.laddr.ip for c in process.net_connections() if c.status == "LISTEN"}))
    client = HttpClient(manage.PORT, token, "installed-check")
    print("scrape ok:", scrape(client))
    print("visible windows:", windows_of({process.pid, *(c.pid for c in process.children(recursive=True))}))
    if "kill" not in sys.argv:
        return
    process.kill()
    killed = time.time()
    shown = set()
    first_error = None
    while not manage.health():
        if first_error is None:
            try:
                HttpClient(manage.PORT, token)
            except (OSError, http.client.HTTPException) as error:
                first_error = type(error).__name__
        fresh = server_process()
        shown.update(windows_of({fresh.pid}) if fresh else [])
        if time.time() - killed > 130:
            raise SystemExit("not back after 130 s")
        time.sleep(0.25)
    print(f"killed; a client meanwhile got {first_error}; back by itself after {time.time() - killed:.0f} s, windows shown {sorted(shown)}")
    client.conn = None
    print("old session keeps working after the restart:", scrape(client))


if __name__ == "__main__":
    main()
