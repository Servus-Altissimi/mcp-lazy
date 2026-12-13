# Setup: mcp-lazy

Set this up for me. This is a small Rust proxy that keeps my MCP servers switched
off until a tool is called. Do the following from the directory this file is in.

## 1. Prerequisites

- Linux or another Unix.
- Rust 1.88 or newer (`cargo`). If missing, install from https://rustup.rs
  (`curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh`).

## 2. Build and install the binary

```sh
cargo install --path .
```

This puts `mcp-lazy` in `~/.cargo/bin`. Run without arguments it should print its
usage line.

## 3. Pick the servers

Find the MCP servers in the config of the client I use. Only servers started with a
command (stdio) can be wrapped. Skip the ones with a URL, and any whose command is
already `mcp-lazy`. Show me the list and ask which ones to convert.

Use `--idle 0` for a server that keeps state between calls, such as a browser.

## 4. Convert them

Back up the config first. For each server, make `mcp-lazy` the command and move the
old command and its arguments behind `--`:

```json
"NAME": {
  "command": "mcp-lazy",
  "args": ["--name", "NAME", "--", "COMMAND", "ARG"]
}
```

Leave everything else in the entry as it is, `env` included. It can hold API keys, so
do not print it. Use the full path to `mcp-lazy` if the client cannot find the bare
name.

## 5. Verify

Restart the client and check that every converted server connects. That first
connection starts each one once, to fill the cache in `~/.cache/mcp-lazy`. From the
next session on they stay off until I use them.

To undo it, put the old command and arguments back.
