use super::*;

fn msg(v: Value) -> String {
    v.to_string()
}

fn init() -> String {
    msg(
        json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize", "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "claude-code" } } }),
    )
}

fn init_result() -> Value {
    json!({ "protocolVersion": "2025-06-18", "capabilities": { "tools": {} }, "serverInfo": { "name": "fake", "version": "1" } })
}

fn tools() -> Value {
    json!({ "tools": [{ "name": "echo", "inputSchema": { "type": "object" } }] })
}

fn cached() -> Proxy {
    let mut cache = Map::new();
    cache.insert(DISCOVER.into(), json!({ "error": { "code": -32601, "message": "not found" } }));
    cache.insert("initialize".into(), json!({ "result": init_result() }));
    cache.insert("tools/list".into(), json!({ "result": tools() }));
    Proxy::new(cache)
}

fn meta() -> Value {
    json!({ "io.modelcontextprotocol/protocolVersion": "2026-07-28" })
}

fn discover() -> String {
    msg(json!({ "jsonrpc": "2.0", "id": "probe", "method": DISCOVER, "params": { "_meta": meta() } }))
}

fn discover_result() -> Value {
    json!({ "supportedVersions": ["2026-07-28"], "capabilities": { "tools": {} } })
}

fn stateless() -> Proxy {
    let mut cache = Map::new();
    cache.insert(DISCOVER.into(), json!({ "result": discover_result() }));
    cache.insert("tools/list".into(), json!({ "result": tools() }));
    Proxy::new(cache)
}

fn parse(a: &Action) -> Value {
    match a {
        Action::Client(s) | Action::Child(s) => serde_json::from_str(s).unwrap(),
        other => panic!("not a message: {other:?}"),
    }
}

/// Runs the replayed handshake to the point where the server is up.
fn wake(p: &mut Proxy) -> Vec<Action> {
    p.from_child(&msg(json!({ "jsonrpc": "2.0", "id": INIT_ID, "result": init_result() })))
}

#[test]
fn first_init_starts_server() {
    let mut p = Proxy::new(Map::new());
    let out = p.from_client(&init());
    assert_eq!(out, vec![Action::Spawn, Action::Child(init())]);
    assert_eq!(p.child(), Child::Starting);
    assert!(p.from_client(&msg(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))).is_empty());

    let out = p.from_child(&msg(json!({ "jsonrpc": "2.0", "id": 0, "result": init_result() })));
    assert_eq!(out[0], Action::Save);
    assert_eq!(parse(&out[1])["result"], init_result());
    assert_eq!(parse(&out[2])["method"], "notifications/initialized");
    assert_eq!(p.child(), Child::Running);
    assert_eq!(p.cache()["initialize"], json!({ "result": init_result() }));
}

#[test]
fn cached_init_stays_dormant() {
    let mut p = cached();
    let out = p.from_client(&init());
    assert_eq!(out.len(), 1);
    let r = parse(&out[0]);
    assert_eq!(r["id"], 0);
    assert_eq!(r["result"], init_result());
    assert!(p.from_client(&msg(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))).is_empty());
    assert_eq!(p.child(), Child::Dormant);
}

#[test]
fn cached_lists() {
    let mut p = cached();
    p.from_client(&init());
    let out = p.from_client(&msg(json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} })));
    assert_eq!(parse(&out[0])["result"], tools());
    assert_eq!(p.child(), Child::Dormant);
}

#[test]
fn uncached_list_wakes() {
    let mut p = cached();
    p.from_client(&init());
    let out = p.from_client(&msg(json!({ "jsonrpc": "2.0", "id": 2, "method": "prompts/list" })));
    assert_eq!(out[0], Action::Spawn);
    wake(&mut p);
    let out = p.from_child(&msg(json!({ "jsonrpc": "2.0", "id": 2, "result": { "prompts": [] } })));
    assert_eq!(out[0], Action::Save);
    assert_eq!(p.cache()["prompts/list"], json!({ "result": { "prompts": [] } }));
}

#[test]
fn cursor_bypasses_cache() {
    let mut p = cached();
    p.from_client(&init());
    let out =
        p.from_client(&msg(json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list", "params": { "cursor": "x" } })));
    assert_eq!(out[0], Action::Spawn);
}

#[test]
fn ping_and_level_while_dormant() {
    let mut p = cached();
    p.from_client(&init());
    let out = p.from_client(&msg(json!({ "jsonrpc": "2.0", "id": 4, "method": "ping" })));
    assert_eq!(parse(&out[0])["result"], json!({}));
    let out = p.from_client(&msg(
        json!({ "jsonrpc": "2.0", "id": 5, "method": "logging/setLevel", "params": { "level": "info" } }),
    ));
    assert_eq!(parse(&out[0])["id"], 5);
    assert_eq!(p.child(), Child::Dormant);
}

#[test]
fn call_replays_handshake() {
    let mut p = cached();
    p.from_client(&init());
    p.from_client(&msg(
        json!({ "jsonrpc": "2.0", "id": 5, "method": "logging/setLevel", "params": { "level": "info" } }),
    ));
    let call = msg(
        json!({ "jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": { "name": "echo", "arguments": {} } }),
    );
    let out = p.from_client(&call);
    assert_eq!(out[0], Action::Spawn);
    let replay = parse(&out[1]);
    assert_eq!(replay["id"], INIT_ID);
    assert_eq!(replay["params"]["clientInfo"]["name"], "claude-code");
    assert!(p.busy());

    let out = wake(&mut p);
    let sent: Vec<Value> = out.iter().filter(|a| matches!(a, Action::Child(_))).map(parse).collect();
    assert_eq!(sent[0]["method"], "notifications/initialized");
    assert_eq!(sent[1]["method"], "logging/setLevel");
    assert_eq!(sent[2]["id"], TOOLS_ID);
    assert_eq!(sent[3]["id"], 6);
    assert!(!out.contains(&Action::Save));

    let answer = msg(json!({ "jsonrpc": "2.0", "id": 6, "result": { "content": [] } }));
    assert_eq!(p.from_child(&answer), vec![Action::Client(answer)]);
    assert!(!p.busy());
}

#[test]
fn same_tools_stay_quiet() {
    let mut p = cached();
    p.from_client(&init());
    p.from_client(&msg(json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": { "name": "echo" } })));
    wake(&mut p);
    assert!(p.from_child(&msg(json!({ "jsonrpc": "2.0", "id": TOOLS_ID, "result": tools() }))).is_empty());
}

#[test]
fn changed_tools_notify() {
    let mut p = cached();
    p.from_client(&init());
    p.from_client(&msg(json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": { "name": "echo" } })));
    wake(&mut p);
    let fresh = json!({ "tools": [] });
    let out = p.from_child(&msg(json!({ "jsonrpc": "2.0", "id": TOOLS_ID, "result": fresh })));
    assert_eq!(out[0], Action::Save);
    assert_eq!(parse(&out[1])["method"], "notifications/tools/list_changed");
    assert_eq!(p.cache()["tools/list"], json!({ "result": fresh }));
}

#[test]
fn server_traffic_passes() {
    let mut p = cached();
    p.from_client(&init());
    p.from_client(&msg(json!({ "jsonrpc": "2.0", "id": 8, "method": "tools/call", "params": {} })));
    wake(&mut p);
    let note = msg(json!({ "jsonrpc": "2.0", "method": "notifications/progress", "params": {} }));
    assert_eq!(p.from_child(&note), vec![Action::Client(note.clone())]);
    let ask = msg(json!({ "jsonrpc": "2.0", "id": 99, "method": "roots/list" }));
    assert_eq!(p.from_child(&ask), vec![Action::Client(ask)]);
    let answer = msg(json!({ "jsonrpc": "2.0", "id": 99, "result": { "roots": [] } }));
    assert_eq!(p.from_client(&answer), vec![Action::Child(answer)]);
}

#[test]
fn exit_fails_pending() {
    let mut p = cached();
    p.from_client(&init());
    p.from_client(&msg(json!({ "jsonrpc": "2.0", "id": "a", "method": "tools/call", "params": {} })));
    let out = p.child_exited();
    assert_eq!(out.len(), 1);
    let err = parse(&out[0]);
    assert_eq!(err["id"], "a");
    assert_eq!(err["error"]["code"], -32603);
    assert_eq!(p.child(), Child::Dormant);
    assert!(!p.busy());

    let again = p.from_client(&msg(json!({ "jsonrpc": "2.0", "id": "b", "method": "tools/call", "params": {} })));
    assert_eq!(again[0], Action::Spawn);
}

#[test]
fn cancelled_call_frees_server() {
    let mut p = cached();
    p.from_client(&init());
    p.from_client(&msg(json!({ "jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": {} })));
    wake(&mut p);
    let cancel = msg(json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": { "requestId": 9 } }));
    assert_eq!(p.from_client(&cancel), vec![Action::Child(cancel)]);
    assert!(!p.busy());
}

#[test]
fn failed_start_stops() {
    let mut p = cached();
    p.from_client(&init());
    p.from_client(&msg(json!({ "jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": {} })));
    let out = p.from_child(&msg(json!({ "jsonrpc": "2.0", "id": INIT_ID, "error": { "code": -1, "message": "no" } })));
    assert_eq!(out, vec![Action::Stop]);
}

#[test]
fn ids_keep_type() {
    let mut p = cached();
    p.from_client(&init());
    p.from_client(&msg(json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {} })));
    wake(&mut p);
    let wrong = msg(json!({ "jsonrpc": "2.0", "id": "1", "result": {} }));
    p.from_child(&wrong);
    assert!(p.busy());
}

#[test]
fn cached_discover_error() {
    let mut p = cached();
    let out = p.from_client(&discover());
    assert_eq!(parse(&out[0])["error"]["code"], -32601);
    assert_eq!(parse(&out[0])["id"], "probe");
    assert_eq!(p.child(), Child::Dormant);
}

#[test]
fn first_discover_caches_error() {
    let mut p = Proxy::new(Map::new());
    assert_eq!(p.from_client(&discover()), vec![Action::Spawn, Action::Child(discover())]);
    let out =
        p.from_child(&msg(json!({ "jsonrpc": "2.0", "id": "probe", "error": { "code": -32601, "message": "no" } })));
    assert_eq!(out[0], Action::Save);
    assert_eq!(p.child(), Child::Running);
    assert_eq!(p.from_client(&init()), vec![Action::Child(init())]);
    p.from_child(&msg(json!({ "jsonrpc": "2.0", "id": 0, "result": init_result() })));
    assert!(p.cache().contains_key(DISCOVER));
    assert!(p.cache().contains_key("initialize"));
}

#[test]
fn stateless_dormant() {
    let mut p = stateless();
    assert_eq!(parse(&p.from_client(&discover())[0])["result"], discover_result());
    let list = msg(json!({ "jsonrpc": "2.0", "id": 0, "method": "tools/list", "params": { "_meta": meta() } }));
    assert_eq!(parse(&p.from_client(&list)[0])["result"], tools());
    assert_eq!(p.child(), Child::Dormant);
}

#[test]
fn stateless_call_skips_handshake() {
    let mut p = stateless();
    p.from_client(&discover());
    let call = msg(
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "echo", "_meta": meta() } }),
    );
    let out = p.from_client(&call);
    assert_eq!(out[0], Action::Spawn);
    assert_eq!(out[1], Action::Child(call));
    let refresh = parse(&out[2]);
    assert_eq!(refresh["id"], TOOLS_ID);
    assert_eq!(refresh["params"]["_meta"], meta());
    assert_eq!(p.child(), Child::Running);
    assert!(p.busy());
    assert!(p.from_child(&msg(json!({ "jsonrpc": "2.0", "id": TOOLS_ID, "result": tools() }))).is_empty());
}

#[test]
fn hash_separates_args() {
    let a = command_hash(&["ab".into(), "c".into()]);
    let b = command_hash(&["a".into(), "bc".into()]);
    assert_ne!(a, b);
}
