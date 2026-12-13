# Notes for agents

To install mcp-lazy for someone, follow `SETUP.md`. This file is for changing it.

- `src/lib.rs` is the protocol: a state machine that takes lines and returns
  actions. It does no I/O, so test protocol changes in `src/tests.rs`.
- `src/main.rs` owns the processes, pipes, timer and cache file. `tests/e2e.rs`
  covers it by running the binary against `examples/fake_server.rs`.
- stdout belongs to the client. Log to stderr only.
- Pass lines through as they came in. Never parse one and write it out again.
- The proxy's own request ids start with `mcp-lazy:`, and their replies must not
  reach the client.
- A request in `pending` keeps the server awake, so every way a request can end has
  to remove it.
- `serde_json` is the only dependency. Keep it that way.

Before you are done:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```
