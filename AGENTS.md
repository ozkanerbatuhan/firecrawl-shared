# AGENTS.md

Instructions for coding agents (Claude Code, Codex, Copilot, Cursor and others) working on this
repository. Humans: see [CONTRIBUTING.md](CONTRIBUTING.md); the rules are the same.

To install or use the server rather than change it, read [README.md](README.md).

## What this is

One MCP server that serves the Firecrawl tools to every client on a machine, over Streamable HTTP on
`127.0.0.1`. It replaces the Rust process and two Node.js processes that `firecrawl-local mcp` starts
for each session. Rust, a single binary, with the `firecrawl-local` crate as the scraping engine.

## Layout

- `src/main.rs`: start-up, the engine, closing an idle browser.
- `src/server.rs`: the MCP endpoint, access checks, sessions.
- `src/tools/`: one function per tool. `mod.rs` holds the dispatch, `catalog.rs` the Alexandria library.
- `src/schema.rs`: argument checks, worded as the npm package words them.
- `src/api.rs`, `src/error.rs`: the `/v2` client, and how failures are shown.
- `src/secrets.rs`, `src/children.rs`: the parts that differ per operating system.
- `assets/`: generated from the npm package. Never edit by hand.
- `scripts/manage.py`: install, switch Claude Code over, switch back. Windows only.
- `tests/parity/`: offline, no key. `tests/unit/`: offline. `tests/live/`: real network, needs a key,
  Windows, may spend credits. Do not run `tests/live/` without asking.

## Checks

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
python -m unittest discover -s tests/unit
python tests/parity/behaviour.py target/debug/firecrawl-shared
python tests/parity/parity.py target/debug/firecrawl-shared target/reference/node_modules/firecrawl-mcp/dist/index.js
python tests/parity/parity.py target/debug/firecrawl-shared target/reference/node_modules/firecrawl-mcp/dist/index.js --no-key
```

The reference package: `npm install --prefix target/reference --ignore-scripts firecrawl-mcp@3.47.0`.

## Rules

- The npm package is the reference for behaviour. `tests/parity/known_differences.json` may only shrink.
- Keep the server on loopback, behind its token, closed to web pages.
- The log holds tool names and timings. Never add arguments, results or keys.
- Do not run `scripts/manage.py` against the real `~/.claude.json` while testing. `--config PATH` works
  on a copy.
- Do not leave a `firecrawl-shared serve` running after a test.
- Numbers about memory and speed come from measurement, not from reasoning.
- Comments explain why, not what. English in code, comments, commits and pull requests.

## Pull requests

- One issue per pull request; write `Closes #N`.
- Say in one line which parts an AI tool wrote. The author must be able to explain every line.
- Say which of the checks above you ran, and on which operating system.
