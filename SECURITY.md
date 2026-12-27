# Security

## Reporting a problem

Please do not open a public issue. Use
[a private report](https://github.com/ozkanerbatuhan/firecrawl-shared/security/advisories/new) on
GitHub. This is a small project run in spare time; expect a first answer within a few days.

Only the latest release gets fixes. A problem in the scraping engine itself belongs to
[firecrawl/firecrawl](https://github.com/firecrawl/firecrawl).

## What the server protects against

It runs on your machine, holds your Firecrawl key and can open web pages for you, so the question is who
may ask it to.

| Who | What stops them |
|---|---|
| Another machine on the network | It listens on `127.0.0.1` only. |
| A web page in your browser | Any request with an `Origin` or `Sec-Fetch-Site` header is refused, and so is a `Host` other than `127.0.0.1` or `localhost` on the right port. That covers DNS rebinding. |
| Another user on the machine | Every MCP request needs a bearer token. On Windows the token and the Firecrawl key are stored encrypted for your user (DPAPI). |
| Someone reading the log | It holds tool names and timings. No addresses, arguments, results or keys. |

`tests/parity/behaviour.py` checks each of these except the encryption, which has its own unit test.

## What it does not protect against

- **Programs running as you.** They can read `~/.claude.json`, where Claude Code keeps the local token in
  plain text, and they can ask Windows to decrypt your files. The token only works on this machine.
- **Pages that try to steer your agent.** A page can hold instructions meant for the model. The server
  lets the agent open addresses on your own network, as `firecrawl-local mcp` does by default. Link-local and
  cloud metadata addresses are always refused by the engine.
- **`GET /health` without a token.** Local programs can read the version, uptime and number of calls.
