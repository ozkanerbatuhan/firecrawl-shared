"""Stand-in Firecrawl API, so comparing the two servers costs nothing.

It records every request and answers from a table the test sets for each case.
"""
import json
import re
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

# Differ between HTTP clients without meaning anything.
VOLATILE = {
    "host", "connection", "accept-encoding", "content-length", "user-agent", "accept",
    "sec-fetch-mode", "accept-language", "transfer-encoding",
}
DEFAULT = (200, {"success": True, "data": {}})


class QuietServer(ThreadingHTTPServer):
    daemon_threads = True

    def handle_error(self, request, client_address):
        """A client that hangs up is part of the tests; anything else is worth a trace."""
        if not isinstance(sys.exc_info()[1], ConnectionError):
            super().handle_error(request, client_address)


class MockApi:
    def __init__(self):
        self.lock = threading.Lock()
        self.requests = []
        self.answers = []
        mock = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *args):
                pass

            def handle_any(self):
                mock.handle(self)

            do_GET = do_POST = do_DELETE = do_PATCH = do_PUT = handle_any

        self.server = QuietServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_port}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def reset(self, answers=()):
        """answers: (method, path regex, status, body[, headers]). Each entry is used once; the last match stays."""
        with self.lock:
            self.requests = []
            self.answers = [list(a) for a in answers]

    def _answer(self, method, path):
        matches = [a for a in self.answers if a[0] == method and re.search(a[1], path)]
        if not matches:
            return (*DEFAULT, {})
        if len(matches) > 1:
            self.answers.remove(matches[0])
        found = matches[0]
        return found[2], found[3], found[4] if len(found) > 4 else {}

    def handle(self, http):
        raw = self._read(http)
        kind = http.headers.get("content-type") or ""
        if kind.startswith("multipart/"):
            body = {"parts": self._parts(raw, kind)}
        else:
            try:
                body = json.loads(raw) if raw else None
            except ValueError:
                body = {"raw": raw.decode("utf-8", "replace")}
        headers = {k.lower(): v for k, v in http.headers.items() if k.lower() not in VOLATILE}
        if "content-type" in headers:
            headers["content-type"] = headers["content-type"].split(";")[0]
        with self.lock:
            if http.path != "/health":
                self.requests.append({"method": http.command, "path": http.path, "headers": headers, "body": body})
            status, payload, extra = self._answer(http.command, http.path)
        extra = dict(extra)
        time.sleep(float(extra.pop("x-delay", 0)))
        out = payload.encode("utf-8") if isinstance(payload, str) else json.dumps(payload, ensure_ascii=False).encode("utf-8")
        http.send_response(status)
        http.send_header("content-type", "text/plain" if isinstance(payload, str) else "application/json")
        http.send_header("content-length", str(len(out)))
        for name, value in extra.items():
            http.send_header(name, value)
        http.end_headers()
        http.wfile.write(out)

    @staticmethod
    def _read(http):
        if (http.headers.get("transfer-encoding") or "").lower() != "chunked":
            return http.rfile.read(int(http.headers.get("content-length") or 0))
        raw = b""
        while size := int(http.rfile.readline().strip() or b"0", 16):
            raw += http.rfile.read(size)
            http.rfile.readline()
        http.rfile.readline()
        return raw

    @staticmethod
    def _parts(raw, kind):
        boundary = kind.split("boundary=")[1].strip('"').encode()
        parts = []
        for piece in raw.split(b"--" + boundary)[1:-1]:
            head, _, data = piece.strip(b"\r\n").partition(b"\r\n\r\n")
            lines = sorted(line.strip().lower() for line in head.decode("utf-8", "replace").split("\r\n"))
            text = data.decode("utf-8", "replace")
            try:
                parts.append({"head": lines, "json": json.loads(text)})
            except ValueError:
                parts.append({"head": lines, "text": text})
        return sorted(parts, key=lambda part: part["head"])
