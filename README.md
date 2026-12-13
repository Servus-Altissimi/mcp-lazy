# mcp-lazy

Stdio MCP proxy that starts the real server only when something uses it.

An agent starts every MCP server you have configured in every session, and most of them sit there unused until it ends. Put mcp-lazy in front and the agent still sees all the tools, but the server behind them stays off until the first call. When it has been quiet for ten minutes it is stopped again.

A sleeping server costs 2 to 3 MB, whatever the real one needs.

## Install

You need Rust, and Linux or another Unix.

```sh
cargo install --git https://github.com/Servus-Altissimi/mcp-lazy
```

To have an agent install it and convert the servers you already have, point it at [`SETUP.md`](SETUP.md).

## Usage

```sh
mcp-lazy [--name NAME] [--idle SECS] -- COMMAND [ARGS...]
```

Put it in front of the command that starts your server. For Claude Code:

```sh
claude mcp add --scope user trivy -- mcp-lazy --name trivy -- trivy mcp -t stdio
```

Or in a JSON config:

```json
"trivy": {
  "command": "mcp-lazy",
  "args": ["--name", "trivy", "--", "trivy", "mcp", "-t", "stdio"]
}
```

| Option | Description | Default |
|---|---|---|
| `--name` | Name in the log and the cache file | the command's file name |
| `--idle` | Seconds without traffic before the server is stopped, `0` for never | `600` |

Use `--idle 0` for a server that keeps something in memory between calls, such as a browser session. It still starts on the first call, but then stays up until the session ends.

## How it works

The first session starts the server once and saves its handshake and lists of tools, prompts and resources in `~/.cache/mcp-lazy`. After that, mcp-lazy answers those itself. Any other request starts the server, replays the handshake and is passed on, and from then on everything goes straight through.

Each start also fetches the tool list again. If it changed, the client is told to reload it. Prompts and resources are not checked, so after an update that changes those, delete the server's file in `~/.cache/mcp-lazy`.

The cache file depends on the name and the full command, not on environment variables. If you run the same command twice with a different environment, give each its own `--name`.

Only stdio servers work. One you reach over HTTP is not started by the agent to begin with.
