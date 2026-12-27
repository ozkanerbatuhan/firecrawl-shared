"""Starts the shared server on a free port and talks MCP to it over HTTP."""
import http.client
import json
import os
import pathlib
import secrets
import shutil
import socket
import subprocess
import tempfile
import time


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


class HttpClient:
    def __init__(self, port, token, name="parity", timeout=120):
        self.port, self.token, self.timeout = port, token, timeout
        self.session, self.next_id, self.conn = None, 0, None
        self.init = self.request("initialize", {
            "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": name, "version": "1"},
        })

    def post(self, message):
        headers = {
            "Content-Type": "application/json",
            "Accept": "application/json, text/event-stream",
            "Authorization": f"Bearer {self.token}",
        }
        if self.session:
            headers["Mcp-Session-Id"] = self.session
        if self.conn is None:
            self.conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=self.timeout)
        self.conn.request("POST", "/mcp", json.dumps(message, ensure_ascii=False).encode("utf-8"), headers)
        response = self.conn.getresponse()
        body = response.read().decode("utf-8")
        self.session = response.headers.get("mcp-session-id") or self.session
        if (response.headers.get("content-type") or "").startswith("text/event-stream"):
            body = "".join(line[5:].strip() for line in body.split("\n") if line.startswith("data:"))
        return response.status, json.loads(body) if body else None

    def request(self, method, params=None):
        self.next_id += 1
        message = {"jsonrpc": "2.0", "id": self.next_id, "method": method}
        if params is not None:
            message["params"] = params
        status, answer = self.post(message)
        if status != 200:
            raise RuntimeError(f"HTTP {status}: {answer}")
        return answer


class SharedServer:
    def __init__(self, exe, env=None):
        self.port, self.token = free_port(), secrets.token_hex(32)
        full = dict(os.environ)
        # Its own log, so that a test does not write to the one of an installed server.
        self.home = tempfile.TemporaryDirectory(ignore_cleanup_errors=True)
        full.update({
            "FIRECRAWL_SHARED_TOKEN": self.token, "FIRECRAWL_API_KEY": "fc-dummy", "FIRECRAWL_SHARED_HOME": self.home.name,
        })
        full.update(env or {})
        full = {name: value for name, value in full.items() if value is not None}
        # The full path, with .exe added on Windows.
        self.program = shutil.which(str(pathlib.Path(exe).resolve())) or exe
        self.proc = subprocess.Popen([self.program, "serve", "--port", str(self.port)], env=full, stdout=subprocess.DEVNULL)
        for _ in range(100):
            try:
                socket.create_connection(("127.0.0.1", self.port), 0.2).close()
                return
            except OSError:
                if self.proc.poll() is not None:
                    raise RuntimeError(f"the server stopped with code {self.proc.returncode}")
                time.sleep(0.05)
        raise RuntimeError("the server did not start listening")

    def client(self, name="parity", timeout=120):
        return HttpClient(self.port, self.token, name, timeout)

    def close(self):
        self.proc.kill()
        self.proc.wait(10)
        self.home.cleanup()
