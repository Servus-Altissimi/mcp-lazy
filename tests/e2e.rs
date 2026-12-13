use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

fn fake() -> PathBuf {
    let deps = std::env::current_exe().unwrap();
    deps.parent().unwrap().parent().unwrap().join("examples").join("fake_server")
}

fn dir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

struct Session {
    proc: Child,
    stdin: ChildStdin,
    lines: Receiver<Value>,
}

impl Session {
    fn open(dir: &Path, idle: &str, tools: &str) -> Self {
        let mut proc = Command::new(env!("CARGO_BIN_EXE_mcp-lazy"))
            .args(["--name", "fake", "--idle", idle, "--"])
            .arg(fake())
            .env("XDG_CACHE_HOME", dir)
            .env("FAKE_LOG", dir.join("log"))
            .env("FAKE_TOOLS", tools)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = proc.stdin.take().unwrap();
        let stdout = BufReader::new(proc.stdout.take().unwrap());
        let (tx, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in stdout.lines().map_while(Result::ok) {
                let _ = tx.send(serde_json::from_str(&line).unwrap());
            }
        });
        Self { proc, stdin, lines }
    }

    fn send(&mut self, v: Value) {
        writeln!(self.stdin, "{v}").unwrap();
    }

    fn recv(&self) -> Value {
        self.lines.recv_timeout(Duration::from_secs(10)).expect("no reply")
    }

    fn handshake(&mut self) -> Value {
        self.send(json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize", "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "test" } } }));
        let r = self.recv();
        self.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        r
    }

    fn call(&mut self, id: u64, text: &str) -> Value {
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": { "name": "echo", "arguments": { "text": text } } }));
        self.recv()
    }

    fn close(mut self) {
        drop(self.stdin);
        assert!(self.proc.wait().unwrap().success());
    }
}

fn log(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("log")).unwrap_or_default()
}

#[test]
fn second_session_stays_dormant() {
    let d = dir("dormant");
    let mut s = Session::open(&d, "0", "echo");
    assert_eq!(s.handshake()["result"]["serverInfo"]["name"], "fake");
    s.send(json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }));
    assert_eq!(s.recv()["result"]["tools"][0]["name"], "echo");
    s.close();
    assert_eq!(log(&d), "start\nexit\n");

    let mut s = Session::open(&d, "0", "echo");
    assert_eq!(s.handshake()["result"]["serverInfo"]["name"], "fake");
    s.send(json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }));
    assert_eq!(s.recv()["result"]["tools"][0]["name"], "echo");
    s.send(json!({ "jsonrpc": "2.0", "id": 2, "method": "ping" }));
    assert_eq!(s.recv()["id"], 2);
    thread::sleep(Duration::from_millis(300));
    assert_eq!(log(&d), "start\nexit\n");

    let r = s.call(3, "hi");
    assert_eq!(r["id"], 3);
    assert_eq!(r["result"]["content"][0]["text"], "hi");
    assert_eq!(s.call(4, "again")["result"]["content"][0]["text"], "again");
    s.close();
    assert_eq!(log(&d), "start\nexit\nstart\nexit\n");
}

#[test]
fn idle_stops_and_restarts() {
    let d = dir("idle");
    let mut s = Session::open(&d, "1", "echo");
    s.handshake();
    assert_eq!(s.call(1, "a")["result"]["content"][0]["text"], "a");
    thread::sleep(Duration::from_millis(3500));
    assert_eq!(log(&d), "start\nexit\n");
    assert_eq!(s.call(2, "b")["result"]["content"][0]["text"], "b");
    assert_eq!(log(&d), "start\nexit\nstart\n");
    s.close();
}

#[test]
fn changed_tools_notify() {
    let d = dir("changed");
    let mut s = Session::open(&d, "0", "echo");
    s.handshake();
    s.send(json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }));
    s.recv();
    s.close();

    let mut s = Session::open(&d, "0", "echo,shout");
    s.handshake();
    s.send(json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }));
    assert_eq!(s.recv()["result"]["tools"].as_array().unwrap().len(), 1);
    let got = [s.call(2, "x"), s.recv()];
    assert!(got.iter().any(|m| m["method"] == "notifications/tools/list_changed"));
    assert!(got.iter().any(|m| m["id"] == 2));
    s.send(json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list" }));
    assert_eq!(s.recv()["result"]["tools"].as_array().unwrap().len(), 2);
    s.close();
}

#[test]
fn missing_command_fails_call() {
    let d = dir("missing");
    let mut proc = Command::new(env!("CARGO_BIN_EXE_mcp-lazy"))
        .args(["--", "/nonexistent/server"])
        .env("XDG_CACHE_HOME", &d)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = proc.stdin.take().unwrap();
    writeln!(stdin, "{}", json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {} })).unwrap();
    drop(stdin);
    let out = proc.wait_with_output().unwrap();
    let reply: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(reply["error"]["code"], -32603);
}

#[test]
fn rejects_bad_args() {
    let out = Command::new(env!("CARGO_BIN_EXE_mcp-lazy")).arg("--idle").output().unwrap();
    assert_eq!(out.status.code(), Some(2));
}
