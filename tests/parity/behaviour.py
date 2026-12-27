"""Checks what the shared server adds: who may call it, and how it behaves with several clients.

Usage: python behaviour.py <firecrawl-shared.exe>
"""
import http.client
import json
import os
import pathlib
import socket
import subprocess
import sys
import tempfile
import threading
import time

import psutil

from http_server import SharedServer
from mock_api import MockApi

PAGE = {"success": True, "data": {"markdown": "# Hi", "metadata": {"statusCode": 200}}}
SCRAPE = {"name": "firecrawl_scrape", "arguments": {"url": "https://a.com"}}
results = []


def check(name, good, detail=""):
    results.append(good)
    print("ok  " if good else "FAIL", name, detail if not good else "")


def raw(server, method="POST", path="/mcp", body=None, **headers):
    connection = http.client.HTTPConnection("127.0.0.1", server.port, timeout=30)
    base = {"Content-Type": "application/json", "Accept": "application/json", "Authorization": f"Bearer {server.token}"}
    base.update({k.replace("_", "-"): v for k, v in headers.items()})
    connection.putrequest(method, path, skip_host=True)
    base.setdefault("Host", f"127.0.0.1:{server.port}")
    data = json.dumps(body).encode() if body is not None else b""
    for name, value in base.items():
        if value is not None:
            connection.putheader(name, value)
    connection.putheader("Content-Length", str(len(data)))
    connection.endheaders(data)
    response = connection.getresponse()
    return response.status, response.read().decode(), response.headers


def access(server):
    ping = {"jsonrpc": "2.0", "id": 1, "method": "ping"}
    check("ping", raw(server, body=ping)[0] == 200)
    check("no token", raw(server, body=ping, Authorization=None)[0] == 401)
    check("wrong token", raw(server, body=ping, Authorization="Bearer " + "0" * 64)[0] == 401)
    check("empty token", raw(server, body=ping, Authorization="Bearer ")[0] == 401)
    check("web page origin", raw(server, body=ping, Origin="https://evil.example")[0] == 403)
    check("local web page origin", raw(server, body=ping, Origin="http://localhost:3000")[0] == 403)
    check("null origin", raw(server, body=ping, Origin="null")[0] == 403)
    check("other host name", raw(server, body=ping, Host=f"evil.example:{server.port}")[0] == 403)
    check("other port in host", raw(server, body=ping, Host="127.0.0.1:1")[0] == 403)
    check("web page cannot read health", raw(server, "GET", "/health", Origin="https://evil.example")[0] == 403)
    check("form post", raw(server, body=ping, Content_Type="text/plain")[0] == 415)
    addresses = {a[4][0] for a in socket.getaddrinfo(socket.gethostname(), None, socket.AF_INET)} - {"127.0.0.1"}
    for address in addresses:
        with socket.socket() as probe:
            probe.settimeout(1)
            check("closed on a network address", probe.connect_ex((address, server.port)) != 0)
    listening = {c.laddr.ip for c in psutil.Process(server.proc.pid).net_connections("tcp") if c.status == "LISTEN"}
    check("listens on loopback only", listening == {"127.0.0.1"}, listening)


def protocol(server):
    status, _, headers = raw(server, "GET")
    check("no server stream", status == 405 and "POST" in headers.get("allow", ""))
    status, body, _ = raw(server, body={"jsonrpc": "2.0", "id": 1, "method": "tools/list"}, MCP_Protocol_Version="2026-07-28")
    check("newer protocol is turned down", status == 400 and json.loads(body)["error"]["code"] == -32000)
    note = {"jsonrpc": "2.0", "method": "notifications/initialized"}
    status, body, _ = raw(server, body=note)
    check("notification", status == 202 and body == "")
    check("not JSON", raw(server, body=None)[0] == 400)
    check("list of messages", raw(server, body=[note])[0] == 400)
    status, body, _ = raw(server, body={"jsonrpc": "2.0", "id": "a", "method": "tools/call", "params": SCRAPE}, Mcp_Session_Id="from-before-a-restart")
    check("session from before a restart", status == 200 and json.loads(body)["id"] == "a")
    check("ending a session", raw(server, "DELETE", Mcp_Session_Id="x")[0] == 200)


def together(server, api):
    api.reset([("POST", ".", 200, PAGE, {"x-delay": "2"})])
    clients = [server.client(f"client-{n}") for n in range(8)]
    replies, began = [], time.time()
    threads = [threading.Thread(target=lambda c=c: replies.append(c.request("tools/call", SCRAPE))) for c in clients]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    took = time.time() - began
    check("8 clients at once", len(replies) == 8 and all(not r["result"].get("isError") for r in replies) and took < 5, f"{took:.1f} s")
    origins = {(r["body"] or {}).get("origin") for r in api.requests}
    check("each client keeps its name", origins == {f"mcp-client-{n}@3.47.0" for n in range(8)}, origins)


def long_call(server, api):
    api.reset([("POST", ".", 200, PAGE, {"x-delay": "13"})])
    connection = socket.create_connection(("127.0.0.1", server.port))
    body = json.dumps({"jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": SCRAPE})
    head = f"POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{server.port}\r\nAuthorization: Bearer {server.token}\r\nContent-Type: application/json\r\nAccept: text/event-stream\r\nContent-Length: {len(body)}\r\n\r\n"
    began = time.monotonic()
    connection.sendall((head + body).encode())
    first = connection.recv(4096)
    check("a long call answers at once", b"200 OK" in first and time.monotonic() - began < 1, f"{time.monotonic() - began:.1f} s")
    data = first
    while b'"id":9' not in data:
        data += connection.recv(4096)
    check("and is kept alive", b": ping" in data, f"{time.monotonic() - began:.1f} s, {data[-200:]!r}")
    connection.close()


def gone_client(server, api):
    api.reset([("POST", ".", 200, PAGE, {"x-delay": "4"})])
    client = server.client("leaver", timeout=1)
    try:
        client.request("tools/call", SCRAPE)
    except OSError:
        client.conn.close()
    time.sleep(0.5)
    running = json.loads(raw(server, "GET", "/health")[1])["running"]
    check("a call ends with its client", running == 0, running)


def second_copy(server):
    env_token = {"FIRECRAWL_SHARED_TOKEN": server.token, "FIRECRAWL_API_KEY": "fc-dummy", "FIRECRAWL_SHARED_HOME": server.home.name}
    code = subprocess.run([server.program, "serve", "--port", str(server.port)], env={**os.environ, **env_token}, timeout=10).returncode
    check("a second copy stops by itself", code != 0 and raw(server, "GET", "/health")[0] == 200)


def short_token(program):
    with tempfile.TemporaryDirectory() as home:
        env = {**os.environ, "FIRECRAWL_SHARED_TOKEN": "short", "FIRECRAWL_API_KEY": "fc-dummy", "FIRECRAWL_SHARED_HOME": home}
        done = subprocess.run([program, "serve", "--port", "0"], env=env, timeout=10, capture_output=True)
    check("a short token is turned down", done.returncode != 0)


def without_key(program, api):
    """It starts, lists the tools the package lists, and passes on what Firecrawl says about a key."""
    server = SharedServer(program, {"FIRECRAWL_SHARED_API_URL": api.url, "FIRECRAWL_API_KEY": None})
    try:
        client = server.client("no-key")
        tools = [tool["name"] for tool in client.request("tools/list", {})["result"]["tools"]]
        check("starts without a key", len(tools) == 28 and "firecrawl_scrape" in tools, len(tools))
        api.reset([("POST", ".", 200, PAGE)])
        check("and reads a page", "# Hi" in json.dumps(client.request("tools/call", SCRAPE)))
        refusal = "Sign up for a free API key.\n\nOr run `firecrawl-local login`, which signs you in."
        api.reset([("GET", ".", 401, {"error": refusal})])
        said = client.request("tools/call", {"name": "firecrawl_credit_usage", "arguments": {}})["result"]["content"][0]["text"]
        check("and says how to add one", said.startswith("Sign up") and "FIRECRAWL_API_KEY" in said and "login" not in said, said)
    finally:
        server.close()


def private_log(server):
    log = (pathlib.Path(server.home.name) / "server.log").read_text(encoding="utf-8")
    check("the log names the tools", "firecrawl_scrape ok" in log)
    check("and nothing private", not any(secret in log for secret in ("a.com", "fc-dummy", server.token, "# Hi")))


def stop(server):
    """Service managers on Linux and macOS end a program with SIGTERM."""
    server.proc.terminate()
    check("stops when asked to", server.proc.wait(10) == 0, server.proc.returncode)


def main():
    api = MockApi()
    server = SharedServer(sys.argv[1], {"FIRECRAWL_SHARED_API_URL": api.url})
    try:
        access(server)
        protocol(server)
        together(server, api)
        gone_client(server, api)
        second_copy(server)
        long_call(server, api)
        private_log(server)
        short_token(server.program)
        without_key(server.program, api)
        if os.name == "posix":
            stop(server)
    finally:
        server.close()
    print(f"{sum(results)} of {len(results)} pass")
    raise SystemExit(0 if all(results) else 1)


if __name__ == "__main__":
    main()
