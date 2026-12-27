# Roadmap

## Where this is going

A tool server should run once per machine, however many AI sessions are open. Today most MCP clients
start a copy of each server for each session, and a scraping server is the expensive case because it brings a
browser along.

firecrawl-shared does this for Firecrawl. The aim is that you install it once on any desktop system, every MCP
client you use finds the same tools it would get from the official package, and you stop thinking about it.

## Now: the same on every system

- Start at login on Linux (systemd user service) and macOS (launchd agent).
- Key storage on Linux and macOS, so the key does not have to sit in a shell profile.
- Noticing a dead browser on Linux and macOS. Windows already does.
- One install command for all three systems.

## Next: the same answers as the npm package

- Close the known differences. `tests/parity/known_differences.json` is the list, and it only gets shorter.
- Hear about a new `firecrawl-mcp` release automatically, with the parity result attached.
- Run without an API key, with the tools the package offers in that mode.

## Then: more clients, easier install

- Tested setup notes for Cursor, Codex, VS Code and Windsurf.
- A command that prints the config entry for a given client.
- Packages: winget, Scoop, Homebrew.

## Not planned

- **Listening on the network.** The server holds your key and opens pages from your machine, so it stays on loopback.
- **Hosting other MCP servers.** General MCP proxies do that.
- **Tools the official package does not have.** Ideas for new tools belong in
  [firecrawl/firecrawl](https://github.com/firecrawl/firecrawl).

If the official package gains a shared mode with the same footprint, this project has done its job. It would then
point people there.
