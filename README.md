# firecrawl-shared

[![ci](https://github.com/ozkanerbatuhan/firecrawl-shared/actions/workflows/ci.yml/badge.svg)](https://github.com/ozkanerbatuhan/firecrawl-shared/actions/workflows/ci.yml)
[![License: AGPL-3.0](https://img.shields.io/badge/license-AGPL--3.0-blue.svg)](LICENSE)
[![good first issues](https://img.shields.io/github/issues/ozkanerbatuhan/firecrawl-shared/good%20first%20issue?label=good%20first%20issues)](https://github.com/ozkanerbatuhan/firecrawl-shared/issues?q=is%3Aissue+is%3Aopen+label%3A%22good+first+issue%22)

firecrawl-shared is a local [Firecrawl](https://github.com/firecrawl/firecrawl) MCP server that all your
AI coding sessions use together. It is one Rust program on `127.0.0.1`, with the same 41 tools as the
`firecrawl-mcp` npm package. Reading pages needs no Firecrawl account.

MCP clients such as Claude Code start their own copy of every stdio MCP server. With Firecrawl Local,
each open session gets a Rust process, two Node.js processes and, once it reads a page, a headless
Chrome. Six open sessions means six sets. This server replaces them with one.

| Memory, Windows 11 | `firecrawl-local mcp` in every session | firecrawl-shared |
|---|---|---|
| 1 client connected | 202 MB, 5 processes | 25 MB, 1 process |
| 3 clients | 535 MB, 15 processes | 44 MB, 1 process |
| 6 clients | 1,153 MB, 30 processes | 48 MB, 1 process |
| 6 real Claude Code sessions in use | 2,959 MB | 92 MB after an idle hour |

The first three rows come from [`tests/live/session_memory.py`](tests/live/session_memory.py), before any
page is read. While pages are loading, Chrome runs here too: 386 MB after ten pages, against 547 MB for a
single session of the old setup. It is closed after five idle minutes.

> This is a community project. It is not made or endorsed by Firecrawl.

## Is it for you?

Use it if you keep several Claude Code windows, subagents or other MCP clients open on one machine and
want Firecrawl in all of them.

Something else fits better if:

- You open one session at a time. The [official MCP server](https://github.com/firecrawl/firecrawl-mcp-server)
  is simpler to set up.
- You do not need pages fetched from your own machine. Firecrawl's hosted endpoint,
  `https://mcp.firecrawl.dev/v2/mcp`, runs nothing locally.
- You want to share many different MCP servers. Look for a general MCP proxy or gateway.

## Install on Windows

You need Windows 10 or 11, Python 3.10+ and Claude Code. A
[Firecrawl API key](https://www.firecrawl.dev/app/api-keys) is optional from version 0.2.0 on; [see what it adds](#do-i-need-a-firecrawl-api-key). Download `firecrawl-shared-windows-x64.zip` from
[Releases](https://github.com/ozkanerbatuhan/firecrawl-shared/releases), unpack it, and run this in the folder:

```powershell
$env:FIRECRAWL_API_KEY = "fc-..."      # optional; also taken from a firecrawl entry Claude Code already has
python manage.py install firecrawl-shared.exe
python manage.py on
```

`install` encrypts the key for your Windows user and adds a scheduled task that keeps the server running.
`on` makes an encrypted backup of `~/.claude.json` and changes its `firecrawl` entry, nothing else in it.
Sessions you open from then on use the shared server.

```powershell
python manage.py status       # is it up, and what does Claude Code use
python manage.py off          # put the old entry back
python manage.py uninstall    # stop the server and remove the task
```

## Linux and macOS

The server builds and runs, and CI tests it on both. Starting it at login and storing the key are still
[open issues](https://github.com/ozkanerbatuhan/firecrawl-shared/issues?q=is%3Aissue+is%3Aopen+label%3Aplatform), so for now you
start it yourself:

```bash
export FIRECRAWL_API_KEY=fc-...                         # optional
export FIRECRAWL_SHARED_TOKEN=$(openssl rand -hex 32)   # keep it; every client needs the same one
./firecrawl-shared serve
```

```bash
claude mcp add --scope user --transport http firecrawl http://127.0.0.1:8770/mcp \
  --header "Authorization: Bearer $FIRECRAWL_SHARED_TOKEN"
```

## Build from source

You need Rust and a C compiler. The first build takes several minutes, because it compiles the scraping engine.

```bash
git clone https://github.com/ozkanerbatuhan/firecrawl-shared
cd firecrawl-shared
cargo build --release
```

The program is `target/release/firecrawl-shared`. On Windows, go on with
`python scripts/manage.py install target/release/firecrawl-shared.exe`.

## Other MCP clients

Any client that speaks MCP over Streamable HTTP and can send a header should work with these values:

| Setting | Value |
|---|---|
| URL | `http://127.0.0.1:8770/mcp` |
| Header | `Authorization: Bearer <your token>` |

In the common JSON form:

```json
{
  "mcpServers": {
    "firecrawl": {
      "url": "http://127.0.0.1:8770/mcp",
      "headers": { "Authorization": "Bearer <your token>" }
    }
  }
}
```

After `manage.py on`, the token is in the `firecrawl` entry of `~/.claude.json`. Only Claude Code has been
tested so far. If you try Cursor, Codex, VS Code, Windsurf or another client, a
[client report](https://github.com/ozkanerbatuhan/firecrawl-shared/issues/new?template=client_report.yml) helps the next person.

## How it works

Before, every session has its own set:

```mermaid
flowchart LR
  A1[session] --> R1[Rust + 2 Node.js] --> C1[Chrome]
  A2[session] --> R2[Rust + 2 Node.js] --> C2[Chrome]
  A3[session] --> R3[Rust + 2 Node.js] --> C3[Chrome]
```

With firecrawl-shared, they use one:

```mermaid
flowchart LR
  B1[session] --> S[firecrawl-shared]
  B2[session] --> S
  B3[session] --> S
  S --> C[Chrome, when needed]
```

The scraping engine is Firecrawl's own [`firecrawl-local`](https://github.com/firecrawl/firecrawl/tree/main/apps/local)
crate, linked into the program. The MCP layer is rewritten in Rust from `firecrawl-mcp` 3.47.0.

- **Pages** are loaded on your machine, from your own connection.
- **Search, Alexandria and the research tools** go to Firecrawl's cloud. With an API key they use your
  credits, as they do with the official server.
- **Pages that refuse your machine** are tried once more through Firecrawl's cloud.
- **The browser** starts when a page needs it. If it dies, the next page starts a new one.

## Does it behave like the official server?

[`tests/parity/parity.py`](tests/parity/parity.py) sends 4,594 tool calls to both servers and compares
the requests they make and the answers they give. 4,518 are identical. The other 76 are listed in
[`known_differences.json`](tests/parity/known_differences.json); most differ only in how a refusal of bad
input is worded. CI fails on any new difference, with and without an API key. Ten real pages also gave identical text.

Differences you may notice:

- `firecrawl_parse` needs an absolute path, because the server does not know your session's folder.
- The tool list stays at 3.47.0 until this project moves to a newer release.
- Four deprecated tools that the package no longer lists are missing: `firecrawl_extract`,
  `firecrawl_research_search_github`, `firecrawl_find_tools` and `firecrawl_search_feedback`.

## Security

The server listens on `127.0.0.1` only, needs a bearer token, and refuses requests sent by web pages. Its log
holds tool names and timings, without addresses, results or keys. [SECURITY.md](SECURITY.md) has the
details, including what it does not protect against.

## Questions

### Why does Claude Code start so many node.exe and Chrome processes?

A stdio MCP server belongs to the session that started it, so every window starts its own copy.
Servers written for Node.js bring a Node.js process each, and scraping servers may add a browser. An
HTTP MCP server runs once and all sessions connect to it.

### Can several Claude Code sessions share one MCP server?

Yes, if the server speaks MCP over HTTP. That is what this project does for Firecrawl.

### Can the official firecrawl-mcp run over HTTP?

Yes. With `HTTP_STREAMABLE_SERVER=true` it serves `localhost:3000/mcp` from one Node.js process, and
`FIRECRAWL_API_URL` can point it at a `firecrawl-local serve` you run next to it. It asks for no token, so any
program that reaches the port can use your key. This project puts both parts in one process, requires a token
and, on Windows, keeps itself running.

### Do I need a Firecrawl API key?

No. Reading, crawling and mapping pages happens on your machine and works without an account.

| | Without a key | With a key |
|---|---|---|
| Read, crawl and map pages | Yes | Yes |
| Web search | If Firecrawl allows it: it sets a daily limit and refuses some connections, such as VPNs | Yes, uses credits |
| Research, developer and government search | Firecrawl decides | Yes, uses credits |
| Alexandria data, monitors, batches, credit usage | No | Yes |
| Tools listed | 28 | 41 |

The 28 are the ones `firecrawl-mcp` lists in the same situation. If you have signed in with the Firecrawl CLI
on this machine, that login is used. To add a key later, set `FIRECRAWL_API_KEY` and run `install` again, or
restart the server with it.

### What happens if the server stops while I work?

On Windows the scheduled task looks every 15 seconds; in three trials a killed server was back within
10 seconds. A call made in between fails and the next one works. A session opened in between has no Firecrawl
tools until you restart it.

### Can Claude Code read web pages for free?

With this server, yes: pages are loaded by your own machine, so there is no per-page charge and no account.
Pages that block your connection may still need Firecrawl's cloud.

### Does it work with self-hosted Firecrawl?

It has not been tested with one.

## Troubleshooting

| What you see | What to do |
|---|---|
| Claude Code lists no Firecrawl tools | Run `curl http://127.0.0.1:8770/health`. If it answers, restart the session. |
| `could not listen on 127.0.0.1:8770` | A copy is already running, or another program has the port. Try `serve --port 8771`. |
| 401 from the server | The client sends another token than the one the server was started with. |
| Anything else | Read `server.log` in `%LOCALAPPDATA%\firecrawl-shared` or `~/.local/state/firecrawl-shared`, then [open an issue](https://github.com/ozkanerbatuhan/firecrawl-shared/issues/new/choose). |

## Where help is wanted

The offline tests need no API key and run on Windows, Linux and macOS, so you can do most of this on the machine you have.

| Area | What it involves |
|---|---|
| [Good first issues](https://github.com/ozkanerbatuhan/firecrawl-shared/issues?q=is%3Aissue+is%3Aopen+label%3A%22good+first+issue%22) | Small changes. Each names the file and the command that shows the problem. |
| [Same behaviour as the npm package](https://github.com/ozkanerbatuhan/firecrawl-shared/issues?q=is%3Aissue+is%3Aopen+label%3Aparity) | Closing the 76 known differences. |
| [Linux and macOS](https://github.com/ozkanerbatuhan/firecrawl-shared/issues?q=is%3Aissue+is%3Aopen+label%3Aplatform) | Start at login, key storage, noticing a dead browser. |
| [Other MCP clients](https://github.com/ozkanerbatuhan/firecrawl-shared/issues?q=is%3Aissue+is%3Aopen+label%3Aclients) | Try one and report the config that worked. |

[CONTRIBUTING.md](CONTRIBUTING.md) has the setup, [docs/ROADMAP.md](docs/ROADMAP.md) says where the project is
going, and [AGENTS.md](AGENTS.md) is for coding agents.

[![Contributors](https://contrib.rocks/image?repo=ozkanerbatuhan/firecrawl-shared)](https://github.com/ozkanerbatuhan/firecrawl-shared/graphs/contributors)

## License

[AGPL-3.0](LICENSE), like the engine it contains. The tool descriptions come from `firecrawl-mcp`, which is MIT
licensed. [NOTICE](NOTICE) lists both.
