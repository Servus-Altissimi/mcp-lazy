//! A tiny stdio MCP server for the end-to-end tests: logs "start" and "exit" to `FAKE_LOG` and
//! serves the tool names in `FAKE_TOOLS` (comma separated).

use std::fs::OpenOptions;
use std::io::{self, BufRead, Write};

use serde_json::{Value, json};

fn log(what: &str) {
    if let Some(path) = std::env::var_os("FAKE_LOG") {
        let mut f = OpenOptions::new().create(true).append(true).open(path).unwrap();
        writeln!(f, "{what}").unwrap();
    }
}

fn main() {
    log("start");
    let names = std::env::var("FAKE_TOOLS").unwrap_or_else(|_| "echo".into());
    let tools: Vec<Value> =
        names.split(',').map(|n| json!({ "name": n, "inputSchema": { "type": "object" } })).collect();
    let mut out = io::stdout().lock();
    for line in io::stdin().lock().lines().map_while(Result::ok) {
        let msg: Value = serde_json::from_str(&line).unwrap();
        let (Some(id), Some(method)) = (msg.get("id"), msg["method"].as_str()) else { continue };
        let result = match method {
            "initialize" => {
                json!({ "protocolVersion": msg["params"]["protocolVersion"], "capabilities": { "tools": { "listChanged": true } }, "serverInfo": { "name": "fake", "version": "1" } })
            }
            "tools/list" => json!({ "tools": tools }),
            "tools/call" => json!({ "content": [{ "type": "text", "text": msg["params"]["arguments"]["text"] }] }),
            _ => json!({}),
        };
        writeln!(out, "{}", json!({ "jsonrpc": "2.0", "id": id, "result": result })).unwrap();
        out.flush().unwrap();
    }
    log("exit");
}
