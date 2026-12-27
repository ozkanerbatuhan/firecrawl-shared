"""Minimal MCP stdio client used to drive the reference node server."""
import json
import os
import subprocess
import threading


class StdioServer:
    def __init__(self, argv, env=None, protocol="2025-11-25"):
        full = dict(os.environ)
        full.update(env or {})
        full = {name: value for name, value in full.items() if value is not None}
        self.proc = subprocess.Popen(
            argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=full
        )
        self.stderr = []
        threading.Thread(target=self._drain, daemon=True).start()
        self.next_id = 0
        self.init = self.request(
            "initialize",
            {"protocolVersion": protocol, "capabilities": {}, "clientInfo": {"name": "parity", "version": "1"}},
        )
        self.send({"jsonrpc": "2.0", "method": "notifications/initialized"})

    def _drain(self):
        for line in self.proc.stderr:
            self.stderr.append(line.decode("utf-8", "replace"))

    def send(self, message):
        self.proc.stdin.write(json.dumps(message, ensure_ascii=False).encode("utf-8") + b"\n")
        self.proc.stdin.flush()

    def request(self, method, params=None):
        self.next_id += 1
        wanted = self.next_id
        message = {"jsonrpc": "2.0", "id": wanted, "method": method}
        if params is not None:
            message["params"] = params
        self.send(message)
        while True:
            line = self.proc.stdout.readline()
            if not line:
                raise RuntimeError("server closed: " + "".join(self.stderr)[-2000:])
            try:
                got = json.loads(line)
            except ValueError:
                continue
            if got.get("id") == wanted:
                return got

    def close(self):
        self.proc.stdin.close()
        try:
            self.proc.wait(10)
        except subprocess.TimeoutExpired:
            self.proc.kill()
