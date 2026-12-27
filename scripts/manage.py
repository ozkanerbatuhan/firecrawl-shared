"""Install the shared Firecrawl server, and switch Claude Code to it or back.

    python manage.py install EXE     copy the program, store the keys encrypted, start it at every logon
    python manage.py on              back up the Claude config, then point its firecrawl entry at the shared server
    python manage.py off [BACKUP]    put the firecrawl entry back as it was in the backup (the newest by default)
    python manage.py uninstall       stop the server and remove its start task; files stay
    python manage.py status

Only mcpServers.firecrawl changes in the Claude config. --config PATH works on another file, to rehearse.
Backups and stored keys are encrypted for the signed-in Windows user (DPAPI).
"""
import argparse
import ctypes
import datetime
import http.client
import json
import os
import pathlib
import secrets
import shutil
import subprocess
import sys
import tempfile
import time
from contextlib import contextmanager
from ctypes import wintypes
from xml.sax.saxutils import escape

FOLDER = pathlib.Path(os.environ.get("LOCALAPPDATA") or tempfile.gettempdir()) / "firecrawl-shared"
EXE = FOLDER / "firecrawl-shared.exe"
SECRETS = FOLDER / "secrets.dat"
BACKUPS = FOLDER / "backups"
TASK = "FirecrawlShared"
PORT = 8770
NAME = "firecrawl"
URL = f"http://127.0.0.1:{PORT}/mcp"
NO_WINDOW = 0x08000000

TASK_XML = """<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>Shared Firecrawl MCP server on 127.0.0.1. Starts at logon; checked every 15 seconds.</Description></RegistrationInfo>
  <Triggers>
    {triggers}
  </Triggers>
  <Principals><Principal id="Author"><UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <IdleSettings><StopOnIdleEnd>false</StopOnIdleEnd><RestartOnIdle>false</RestartOnIdle></IdleSettings>
    <Enabled>true</Enabled>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>5</Priority>
  </Settings>
  <Actions Context="Author"><Exec><Command>{exe}</Command><Arguments>serve --port {port}</Arguments></Exec></Actions>
</Task>
"""
LOGON = "<LogonTrigger><Enabled>true</Enabled><UserId>{user}</UserId></LogonTrigger>"
# Windows repeats a trigger once a minute at most. A session opened while the server is down gets no
# Firecrawl tools at all, so four triggers, 15 seconds apart, keep that gap short.
REPEAT = """<TimeTrigger>
      <Repetition><Interval>PT1M</Interval><StopAtDurationEnd>false</StopAtDurationEnd></Repetition>
      <StartBoundary>{start}</StartBoundary><Enabled>true</Enabled>
    </TimeTrigger>"""


class Blob(ctypes.Structure):
    _fields_ = [("size", wintypes.DWORD), ("data", ctypes.c_void_p)]


def dpapi(data, seal):
    call = ctypes.windll.crypt32.CryptProtectData if seal else ctypes.windll.crypt32.CryptUnprotectData
    buffer = ctypes.create_string_buffer(data, len(data))
    source, out = Blob(len(data), ctypes.addressof(buffer)), Blob()
    no_ui = 1
    if not call(ctypes.byref(source), None, None, None, None, no_ui, ctypes.byref(out)):
        raise SystemExit("Windows could not " + ("encrypt" if seal else "decrypt") + " the data")
    try:
        return ctypes.string_at(out.data, out.size)
    finally:
        ctypes.windll.kernel32.LocalFree(ctypes.c_void_p(out.data))


def stored():
    """The keys that install put away."""
    return json.loads(dpapi(SECRETS.read_bytes(), False)) if SECRETS.exists() else {}


@contextmanager
def locked(path):
    """The lock Claude Code takes on its config: a folder next to the file."""
    lock = path.with_name(path.name + ".lock")
    for _ in range(100):
        try:
            lock.mkdir()
            break
        except FileExistsError:
            time.sleep(0.1)
    else:
        raise SystemExit(f"{lock} is held by another program; try again")
    try:
        yield
    finally:
        lock.rmdir()


def dump(config):
    return json.dumps(config, indent=2, ensure_ascii=False)


def read(path):
    if not path.exists():
        raise SystemExit(f"{path} does not exist; start Claude Code once, so that it writes its config")
    text = path.read_bytes().decode("utf-8")
    config = json.loads(text)
    if dump(config) != text.rstrip("\n"):
        raise SystemExit(f"{path} is not in the layout Claude Code writes, so a rewrite would touch more than one entry")
    return text, config


def replace_entry(path, entry):
    """Swap the firecrawl entry and nothing else. No entry takes it out."""
    with locked(path):
        text, config = read(path)
        if entry is None:
            config.get("mcpServers", {}).pop(NAME, None)
        else:
            config.setdefault("mcpServers", {})[NAME] = entry
        fresh = path.with_name(f"{path.name}.{secrets.token_hex(4)}.tmp")
        fresh.write_bytes((dump(config) + text[len(text.rstrip("\n")):]).encode("utf-8"))
        os.replace(fresh, path)


def entry_of(path):
    return read(path)[1].get("mcpServers", {}).get(NAME)


def health():
    try:
        connection = http.client.HTTPConnection("127.0.0.1", PORT, timeout=2)
        connection.request("GET", "/health")
        return json.loads(connection.getresponse().read())
    except (OSError, ValueError):
        return None


def wait_until_up(seconds=20):
    for _ in range(seconds * 5):
        if state := health():
            return state
        time.sleep(0.2)
    raise SystemExit(f"the server does not answer on port {PORT}; see {FOLDER / 'server.log'}")


def run(*command, **options):
    return subprocess.run(command, capture_output=True, text=True, creationflags=NO_WINDOW, **options)


def stop_server():
    run("schtasks", "/end", "/tn", TASK)
    path = str(EXE).replace("'", "''")
    run("powershell", "-NoProfile", "-Command",
        f"Get-Process firecrawl-shared -ErrorAction SilentlyContinue | Where-Object Path -eq '{path}' | Stop-Process -Force")
    time.sleep(0.5)


def register_task():
    user = os.environ["USERDOMAIN"] + "\\" + os.environ["USERNAME"]
    now = datetime.datetime.now().replace(microsecond=0)
    checks = [REPEAT.format(start=(now + datetime.timedelta(seconds=wait)).isoformat()) for wait in (0, 15, 30, 45)]
    problem = ""
    for logon in ([LOGON.format(user=escape(user))], []):
        text = TASK_XML.format(triggers="\n    ".join(logon + checks), user=escape(user), exe=escape(str(EXE)), port=PORT)
        with tempfile.TemporaryDirectory() as folder:
            xml = pathlib.Path(folder) / "task.xml"
            xml.write_text(text, encoding="utf-16")
            done = run("schtasks", "/create", "/tn", TASK, "/xml", str(xml), "/f")
        if done.returncode == 0:
            return "at logon and every 15 seconds" if logon else "every 15 seconds (Windows refused the logon trigger)"
        problem = done.stderr.strip()
    raise SystemExit(f"could not register the start task: {problem}")


def install(options):
    entry = entry_of(options.config) or {}
    key = os.environ.get("FIRECRAWL_API_KEY") or entry.get("env", {}).get("FIRECRAWL_API_KEY")
    kept = stored()
    key, token = key or kept.get("apiKey"), kept.get("token") or secrets.token_hex(32)
    if not options.exe.is_file():
        raise SystemExit(f"{options.exe} does not exist")
    FOLDER.mkdir(exist_ok=True)
    stop_server()
    shutil.copy2(options.exe, EXE)
    done = run(str(EXE), "store", env={**os.environ, "FIRECRAWL_API_KEY": key or "", "FIRECRAWL_SHARED_TOKEN": token})
    if done.returncode:
        raise SystemExit(done.stderr.strip())
    schedule = register_task()
    run("schtasks", "/run", "/tn", TASK)
    print("server up:", wait_until_up())
    print("start task", TASK, "runs", schedule)
    if not key:
        print("no Firecrawl key: pages are read on this machine and web search has a daily limit.")
        print("To add a key later, set FIRECRAWL_API_KEY and run install again.")


def switch_on(options):
    wait_until_up(3)
    token = stored()["token"]
    BACKUPS.mkdir(exist_ok=True)
    backup = BACKUPS / f"{datetime.datetime.now():%Y%m%d-%H%M%S}-{options.config.name}.dpapi"
    old = entry_of(options.config)
    if old and old.get("url") == URL:
        raise SystemExit("the firecrawl entry already points at the shared server")
    content = options.config.read_bytes()
    backup.write_bytes(dpapi(content, True))
    if dpapi(backup.read_bytes(), False) != content:
        raise SystemExit("the backup does not read back; nothing was changed")
    replace_entry(options.config, {
        "type": "http",
        "url": URL,
        "headers": {"Authorization": f"Bearer {token}"},
    })
    print("backup:", backup)
    print("switched on. Back again: python", pathlib.Path(__file__).resolve(), "--config", options.config, "off", backup)


def switch_off(options):
    backup = options.backup or max(BACKUPS.glob(f"*-{options.config.name}.dpapi"), default=None)
    if not backup:
        raise SystemExit("no backup found")
    entry = json.loads(dpapi(backup.read_bytes(), False)).get("mcpServers", {}).get(NAME)
    replace_entry(options.config, entry)
    print("firecrawl entry", "restored from" if entry else "removed; there was none in", backup)


def uninstall(_):
    run("schtasks", "/delete", "/tn", TASK, "/f")
    stop_server()
    print("start task removed, server", "still up" if health() else "stopped")


def status(options):
    entry = entry_of(options.config) or {}
    print("server:", health() or "down")
    print("start task:", "registered" if run("schtasks", "/query", "/tn", TASK).returncode == 0 else "none")
    print("claude uses:", entry.get("url") or entry.get("command") or "no firecrawl entry")
    for backup in sorted(BACKUPS.glob("*.dpapi")):
        print("backup:", backup)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--config", type=pathlib.Path, default=pathlib.Path.home() / ".claude.json")
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("install").add_argument("exe", type=pathlib.Path)
    commands.add_parser("off").add_argument("backup", type=pathlib.Path, nargs="?")
    for name in ("on", "uninstall", "status"):
        commands.add_parser(name)
    options = parser.parse_args()
    if sys.platform != "win32":
        raise SystemExit("this script is for Windows; see 'Linux and macOS' in README.md")
    actions = {"install": install, "on": switch_on, "off": switch_off, "uninstall": uninstall, "status": status}
    actions[options.command](options)


if __name__ == "__main__":
    sys.exit(main())
