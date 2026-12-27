# Changelog

## 0.2.0

- A Firecrawl API key is optional. Without one, pages are read, crawled and mapped on your machine, and the
  server lists the 28 tools `firecrawl-mcp` lists in that situation. Firecrawl decides what its cloud answers.
- A refusal for want of a key says what Firecrawl said and how to add a key to this server.
- The parity test has a `--no-key` mode, and CI runs it.

## 0.1.0

First public release.

- One MCP server over Streamable HTTP on `127.0.0.1`, with the 41 tools of `firecrawl-mcp` 3.47.0.
- The `firecrawl-local` 0.1.1 engine runs inside the same process.
- Bearer token, loopback only, closed to web pages.
- The browser closes after five idle minutes and starts again when a page needs it.
- Windows: encrypted key storage, a scheduled task that keeps the server running, and a script that switches
  Claude Code over and back.
- Linux and macOS: runs in the foreground, with the key and token in the environment.
