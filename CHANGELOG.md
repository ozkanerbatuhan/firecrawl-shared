# Changelog

## 0.1.0

First public release.

- One MCP server over Streamable HTTP on `127.0.0.1`, with the 41 tools of `firecrawl-mcp` 3.47.0.
- The `firecrawl-local` 0.1.1 engine runs inside the same process.
- Bearer token, loopback only, closed to web pages.
- The browser closes after five idle minutes and starts again when a page needs it.
- Windows: encrypted key storage, a scheduled task that keeps the server running, and a script that switches
  Claude Code over and back.
- Linux and macOS: runs in the foreground, with the key and token in the environment.
