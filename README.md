# firecrawl-shared

One Firecrawl MCP server for every Claude Code session on this machine.

`firecrawl-local mcp` starts a Rust engine and two Node processes for each session. This program
serves the same 41 tools, with the same names and inputs, from a single Rust process over HTTP on
`127.0.0.1`. The scraping engine is the `firecrawl-local` crate; the MCP layer follows `firecrawl-mcp` 3.47.0.

## Use

```
cargo build --release -j 4
python scripts/manage.py install target/release/firecrawl-shared.exe
python scripts/manage.py on        # back up ~/.claude.json, then switch its firecrawl entry
python scripts/manage.py off       # put the old entry back
python scripts/manage.py status
```

New sessions use the shared server. Open sessions keep what they started with.

## How it works

- `src/server.rs`: MCP over Streamable HTTP. It needs a bearer token, answers only requests addressed
  to `127.0.0.1` or `localhost`, and refuses every request a web page sends.
- `src/tools/`: one function per tool, on top of the `/v2` API.
- The engine runs inside the same process, on a second loopback port with a token made at each start.
- `src/secrets.rs`: the Firecrawl key and the local token are encrypted for the Windows user (DPAPI).
- The browser is closed after five minutes without calls, and Windows ends it if this process dies.
  If the browser dies, the server notices within seconds and the next page starts a new one.
- The start task checks every 15 seconds; a second copy finds the port taken and stops. A call in the gap fails and the
  next one works; a session *opened* in the gap has no Firecrawl tools until it is restarted.
- `%LOCALAPPDATA%\firecrawl-shared\server.log` holds tool names and timings only.

## Differences from the npm package

- `firecrawl_parse` needs an absolute `filePath`, since the server does not share the session's folder.
- The tool list is fixed at 3.47.0. To follow a newer release, run `tests/parity/capture_reference.py`
  into `assets/`, then `tests/parity/parity.py`, and close the gaps it shows.

## Tests

```
cargo test
python tests/parity/parity.py EXE NODE_INDEX_JS     # same calls to both servers, against a stand-in API
python tests/parity/behaviour.py EXE                # access rules, many clients, long calls
python tests/live/compare_pages.py EXE OLD_EXE      # ten real pages, old and new
python tests/live/used_tools.py EXE OLD_EXE         # the tools in real use, old and new; a few credits
python tests/live/claude_sessions.py EXE 2          # real Claude Code sessions at once
python tests/live/claude_sessions.py installed 2    # the same with your own config, after manage.py on
python tests/live/dead_browser.py EXE               # the browser dies under the server
python tests/live/installed.py kill                 # the start task brings the installed server back
python tests/live/session_kill.py                   # what an open session sees meanwhile
python tests/live/session_in_gap.py                 # what a session opened meanwhile gets
python tests/live/idle_memory.py                    # memory over one idle hour
```

License: AGPL-3.0, as the engine it contains.
