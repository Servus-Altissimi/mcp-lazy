//! A stdio MCP proxy that starts the real server only when a request needs it.
//!
//! [`Proxy`] is the protocol state machine: feed it lines from the client and the server, apply the
//! [`Action`]s it returns. It answers the handshake and list requests from a cache while the server
//! sleeps, and replays the handshake when a request wakes it. Processes and pipes live in `main.rs`.

#![forbid(unsafe_code)]

use std::collections::{HashMap, VecDeque};

use serde_json::{Map, Value, json};

const INIT_ID: &str = "mcp-lazy:init";
const TOOLS_ID: &str = "mcp-lazy:tools";
const LOG_ID: &str = "mcp-lazy:log";
const DISCOVER: &str = "server/discover";

/// List requests answered from the cache while the server sleeps.
const LISTS: [&str; 4] = ["tools/list", "prompts/list", "resources/list", "resources/templates/list"];

/// Whether the real server process is up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Child {
    Dormant,
    /// Spawned, waiting for its `initialize` reply.
    Starting,
    Running,
}

/// What the caller must do after feeding the proxy a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Write this line to the client.
    Client(String),
    /// Write this line to the server.
    Child(String),
    /// Start the server process.
    Spawn,
    /// Stop the server process, then call [`Proxy::child_exited`].
    Stop,
    /// Persist [`Proxy::cache`].
    Save,
}

enum Kind<'a> {
    Request(&'a Value, &'a str),
    Notification,
    Response(&'a Value),
    Other,
}

fn kind(msg: &Value) -> Kind<'_> {
    match (msg.get("id"), msg.get("method").and_then(Value::as_str)) {
        (Some(id), Some(method)) => Kind::Request(id, method),
        (None, Some(_)) => Kind::Notification,
        (Some(id), None) => Kind::Response(id),
        (None, None) => Kind::Other,
    }
}

/// A response's `result` or `error` member as a cache entry, `{"result": ...}` or `{"error": ...}`.
fn outcome(msg: &Value) -> Option<Value> {
    ["result", "error"].into_iter().find_map(|k| msg.get(k).map(|v| json!({ k: v })))
}

fn answer(id: &Value, outcome: &Value) -> String {
    let mut msg = outcome.as_object().cloned().unwrap_or_default();
    msg.insert("jsonrpc".into(), "2.0".into());
    msg.insert("id".into(), id.clone());
    Value::Object(msg).to_string()
}

fn request(id: &str, method: &str, params: &Value) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }).to_string()
}

fn notification(method: &str) -> String {
    json!({ "jsonrpc": "2.0", "method": method }).to_string()
}

/// Whether a list request or reply is one page of several, which the cache cannot hold.
fn paged(msg: &Value, cursor: &str) -> bool {
    msg.pointer(cursor).is_some_and(|c| !c.is_null())
}

fn is_result(outcome: &Value) -> bool {
    outcome.get("result").is_some()
}

/// The proxy state for one client session.
#[derive(Debug)]
pub struct Proxy {
    /// Method name to the outcome the server gave it, from this or an earlier session.
    cache: Map<String, Value>,
    child: Child,
    init_params: Option<Value>,
    log_params: Option<Value>,
    /// The client's last `_meta`, which a stateless server needs on every request.
    meta: Option<Value>,
    /// Client lines waiting for the server to finish starting.
    queue: VecDeque<String>,
    /// Client request ids (as JSON text) sent to the server, with the cache key to fill from the reply.
    pending: HashMap<String, (Value, Option<&'static str>)>,
}

impl Proxy {
    /// A sleeping proxy primed with a cache from an earlier session (empty on first use).
    pub fn new(cache: Map<String, Value>) -> Self {
        Self {
            cache,
            child: Child::Dormant,
            init_params: None,
            log_params: None,
            meta: None,
            queue: VecDeque::new(),
            pending: HashMap::new(),
        }
    }

    pub fn cache(&self) -> &Map<String, Value> {
        &self.cache
    }

    pub fn child(&self) -> Child {
        self.child
    }

    /// True while the server is starting or owes the client a reply; the server must not be stopped.
    pub fn busy(&self) -> bool {
        self.child == Child::Starting || !self.pending.is_empty()
    }

    /// A server that answered `server/discover` takes every request without a handshake.
    fn stateless(&self) -> bool {
        self.cache.get(DISCOVER).is_some_and(is_result)
    }

    /// Handles one line from the client.
    pub fn from_client(&mut self, raw: &str) -> Vec<Action> {
        let Ok(msg) = serde_json::from_str::<Value>(raw) else {
            return self.forward(raw, None);
        };
        match kind(&msg) {
            Kind::Response(_) if self.child == Child::Running => vec![Action::Child(raw.to_owned())],
            // an answer to a request from a server that has since stopped
            Kind::Response(_) => Vec::new(),
            // `initialized` is replayed on start; the rest refer to a session the server never saw
            Kind::Notification if self.child == Child::Dormant => Vec::new(),
            Kind::Notification => {
                // a cancelled request gets no reply, so waiting for one would keep the server busy
                if msg["method"] == "notifications/cancelled"
                    && let Some(id) = msg.pointer("/params/requestId")
                {
                    self.pending.remove(&id.to_string());
                }
                self.forward(raw, None)
            }
            Kind::Request(id, method) => {
                if let Some(meta) = msg.pointer("/params/_meta") {
                    self.meta = Some(meta.clone());
                }
                self.request(raw, id, method, &msg)
            }
            Kind::Other => self.forward(raw, None),
        }
    }

    fn request(&mut self, raw: &str, id: &Value, method: &str, msg: &Value) -> Vec<Action> {
        let awake = self.child == Child::Running;
        match method {
            DISCOVER => self.handshake(raw, id, DISCOVER),
            "initialize" => {
                self.init_params = msg.get("params").cloned();
                self.handshake(raw, id, "initialize")
            }
            "ping" if !awake => vec![Action::Client(answer(id, &json!({ "result": {} })))],
            "logging/setLevel" => {
                self.log_params = msg.get("params").cloned();
                if awake {
                    self.forward(raw, Some((id, None)))
                } else {
                    vec![Action::Client(answer(id, &json!({ "result": {} })))]
                }
            }
            m if LISTS.contains(&m) && !paged(msg, "/params/cursor") => {
                let key = LISTS.iter().find(|l| **l == m).copied();
                match self.cache.get(m) {
                    Some(cached) if !awake => vec![Action::Client(answer(id, cached))],
                    _ => self.forward(raw, Some((id, key))),
                }
            }
            _ => self.forward(raw, Some((id, None))),
        }
    }

    /// Sends a client line to the server, starting it first if it sleeps.
    fn forward(&mut self, raw: &str, track: Option<(&Value, Option<&'static str>)>) -> Vec<Action> {
        if let Some((id, key)) = track {
            self.pending.insert(id.to_string(), (id.clone(), key));
        }
        match self.child {
            Child::Running => vec![Action::Child(raw.to_owned())],
            Child::Starting => {
                self.queue.push_back(raw.to_owned());
                Vec::new()
            }
            Child::Dormant if self.stateless() => {
                self.child = Child::Running;
                let mut out = vec![Action::Spawn, Action::Child(raw.to_owned())];
                if self.cache.get(DISCOVER).and_then(|d| d.pointer("/result/capabilities/tools")).is_some() {
                    let params = self.meta.as_ref().map_or_else(|| json!({}), |m| json!({ "_meta": m }));
                    out.push(Action::Child(request(TOOLS_ID, "tools/list", &params)));
                }
                out
            }
            Child::Dormant => {
                self.child = Child::Starting;
                self.queue.push_back(raw.to_owned());
                let params = self.init_params.clone().unwrap_or_else(|| {
                    json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "mcp-lazy", "version": env!("CARGO_PKG_VERSION") } })
                });
                vec![Action::Spawn, Action::Child(request(INIT_ID, "initialize", &params))]
            }
        }
    }

    /// The client's own handshake; with nothing cached it starts the server unchanged.
    fn handshake(&mut self, raw: &str, id: &Value, key: &'static str) -> Vec<Action> {
        if self.child != Child::Running
            && let Some(cached) = self.cache.get(key)
        {
            return vec![Action::Client(answer(id, cached))];
        }
        if self.child != Child::Dormant {
            return self.forward(raw, Some((id, Some(key))));
        }
        self.pending.insert(id.to_string(), (id.clone(), Some(key)));
        self.child = Child::Starting;
        vec![Action::Spawn, Action::Child(raw.to_owned())]
    }

    /// Handles one line from the server.
    pub fn from_child(&mut self, raw: &str) -> Vec<Action> {
        let Ok(msg) = serde_json::from_str::<Value>(raw) else {
            return vec![Action::Client(raw.to_owned())];
        };
        let Kind::Response(id) = kind(&msg) else {
            return vec![Action::Client(raw.to_owned())];
        };
        match id.as_str() {
            Some(INIT_ID) => return self.started(&msg),
            Some(TOOLS_ID) => return self.refreshed(&msg),
            Some(LOG_ID) => return Vec::new(),
            _ => {}
        }
        let Some((_, key)) = self.pending.remove(&id.to_string()) else {
            return vec![Action::Client(raw.to_owned())];
        };
        let mut out = Vec::new();
        // a discover error is kept too: it is how a server says it needs the handshake
        if let Some(key) = key
            && let Some(got) = outcome(&msg)
            && (key == DISCOVER || is_result(&got))
            && !paged(&got, "/result/nextCursor")
            && self.cache.get(key) != Some(&got)
        {
            self.cache.insert(key.to_owned(), got);
            out.push(Action::Save);
        }
        out.push(Action::Client(raw.to_owned()));
        if matches!(key, Some(DISCOVER | "initialize")) && self.child == Child::Starting {
            self.child = Child::Running;
            out.extend(self.flush());
        }
        out
    }

    /// The reply to the replayed handshake: finish it, refresh the tool list, release queued lines.
    fn started(&mut self, msg: &Value) -> Vec<Action> {
        let Some(got) = outcome(msg).filter(is_result) else {
            return vec![Action::Stop];
        };
        let mut out = Vec::new();
        let tools = got.pointer("/result/capabilities/tools").is_some();
        if self.cache.get("initialize") != Some(&got) {
            self.cache.insert("initialize".to_owned(), got);
            out.push(Action::Save);
        }
        out.push(Action::Child(notification("notifications/initialized")));
        if let Some(params) = &self.log_params {
            out.push(Action::Child(request(LOG_ID, "logging/setLevel", params)));
        }
        if tools {
            out.push(Action::Child(request(TOOLS_ID, "tools/list", &json!({}))));
        }
        self.child = Child::Running;
        out.extend(self.flush());
        out
    }

    /// The tool list fetched on start; the client hears about it only if it changed since the cache.
    fn refreshed(&mut self, msg: &Value) -> Vec<Action> {
        let Some(got) = outcome(msg).filter(is_result) else { return Vec::new() };
        if paged(&got, "/result/nextCursor") {
            return Vec::new();
        }
        match self.cache.insert("tools/list".to_owned(), got.clone()) {
            Some(old) if old == got => Vec::new(),
            Some(_) => vec![Action::Save, Action::Client(notification("notifications/tools/list_changed"))],
            None => vec![Action::Save],
        }
    }

    fn flush(&mut self) -> Vec<Action> {
        self.queue.drain(..).map(Action::Child).collect()
    }

    /// The server process is gone: every request it owed fails, and the next one starts it again.
    pub fn child_exited(&mut self) -> Vec<Action> {
        self.child = Child::Dormant;
        self.queue.clear();
        self.pending
            .drain()
            .map(|(_, (id, _))| {
                Action::Client(answer(&id, &json!({ "error": { "code": -32603, "message": "MCP server exited" } })))
            })
            .collect()
    }
}

/// FNV-1a over the command line, so each distinct server gets its own cache file.
pub fn command_hash(parts: &[String]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for b in part.bytes().chain([0]) {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    h
}

#[cfg(test)]
mod tests;
