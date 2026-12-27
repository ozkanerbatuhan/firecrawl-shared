# Contributing

Thanks for taking a look. Most of the work here needs neither a Firecrawl key nor Windows: the
tests run against a stand-in API on your own machine.

Participation in this project is governed by the [Code of Conduct](CODE_OF_CONDUCT.md).

## Getting set up

You need Rust (stable), a C compiler, Python 3.10+ and Node.js 22+. Node.js is only used by the
tests, which compare this server with the `firecrawl-mcp` npm package.

```bash
git clone https://github.com/ozkanerbatuhan/firecrawl-shared
cd firecrawl-shared
cargo build
python -m pip install psutil
npm install --prefix target/reference --ignore-scripts firecrawl-mcp@3.47.0
```

The first build takes several minutes because it compiles the scraping engine. Later ones are short.

## Before opening a pull request

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
python -m unittest discover -s tests/unit
python tests/parity/behaviour.py target/debug/firecrawl-shared
python tests/parity/parity.py target/debug/firecrawl-shared target/reference/node_modules/firecrawl-mcp/dist/index.js
python tests/parity/parity.py target/debug/firecrawl-shared target/reference/node_modules/firecrawl-mcp/dist/index.js --no-key
```

On Windows the program is `target\debug\firecrawl-shared.exe`. CI runs the same commands on Windows,
Linux and macOS.

## The parity test

`parity.py` sends about 4,600 tool calls to this server and to the npm package, and compares both the
requests they make and the answers they give. Differences we know about are listed in
`tests/parity/known_differences.json`. A new difference fails the run.

To work on one of the known ones:

```bash
python tests/parity/parity.py <program> <index.js> --only firecrawl_map --all-differences
```

After fixing it, run the whole comparison once with `--record` and commit the shorter list. The list
may only get shorter: if your change adds an entry, say why in the pull request.

## House rules

- **The npm package is the reference.** Where the two disagree, this server is the one to change,
  unless the pull request explains why not.
- **`assets/` is generated.** `tools.json`, `initialize.json` and `without_key.json` come from
  `tests/parity/capture_reference.py`. Do not edit them by hand.
- **Loopback only.** The server never listens on another address, always needs its token, and refuses
  requests sent by web pages. A change that loosens this needs an issue first.
- **Nothing private in the log.** Tool names and timings only: no arguments, results or keys.
- **Measure claims about memory and speed.** The numbers in the README came from a real machine. If
  you change one, say how you measured it.
- Comments explain why, not what. English in code, comments, commits and pull requests.

## Using an AI tool

That is fine. Say in one line which parts it wrote, run the checks yourself, and be ready to explain
every line. [AGENTS.md](AGENTS.md) has the short version of these rules for coding agents.

## Picking something

Issues labelled
[good first issue](https://github.com/ozkanerbatuhan/firecrawl-shared/issues?q=is%3Aissue+is%3Aopen+label%3A%22good+first+issue%22)
name the file to change and the command that shows the problem. Comment on the issue before you start,
so two people do not do the same work. For anything larger, describe your plan there first.

## Reporting a bug

Include your operating system, the MCP client and its version, the output of
`curl http://127.0.0.1:8770/health`, and the last lines of `server.log`. The log has no keys or page
content in it. Security problems go through [SECURITY.md](SECURITY.md) instead.
