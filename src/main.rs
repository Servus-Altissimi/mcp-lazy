//! `mcp-lazy [--name NAME] [--idle SECS] -- COMMAND [ARGS...]`
//!
//! Stands in for a stdio MCP server and starts COMMAND only when a request needs it. With
//! `--idle SECS` (default 600, 0 = never) the server is stopped again after that long without work.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child as Process, ChildStdin, Command, ExitCode, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};
use std::{env, fs, io, thread};

use mcp_lazy::{Action, Child, Proxy, command_hash};
use serde_json::{Map, Value};

const USAGE: &str = "usage: mcp-lazy [--name NAME] [--idle SECS] -- COMMAND [ARGS...]";

struct Args {
    name: String,
    idle: Option<Duration>,
    command: Vec<String>,
}

fn parse_args(mut it: impl Iterator<Item = String>) -> Result<Args, String> {
    let (mut name, mut idle) = (None, Some(Duration::from_secs(600)));
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--name" => name = Some(it.next().ok_or("--name needs a value")?),
            "--idle" => {
                let secs: u64 = it.next().and_then(|v| v.parse().ok()).ok_or("--idle needs whole seconds")?;
                idle = (secs > 0).then(|| Duration::from_secs(secs));
            }
            "--" => break,
            other => return Err(format!("unknown argument {other}")),
        }
    }
    let command: Vec<String> = it.collect();
    let first = command.first().ok_or("no command given")?;
    let name = name.unwrap_or_else(|| first.rsplit('/').next().unwrap_or(first).to_owned());
    Ok(Args { name, idle, command })
}

enum Event {
    Client(String),
    ClientClosed,
    Server(u64, String),
    ServerClosed(u64),
}

struct Server {
    generation: u64,
    process: Process,
    stdin: Option<ChildStdin>,
}

struct Runner {
    args: Args,
    cache_path: Option<PathBuf>,
    proxy: Proxy,
    server: Option<Server>,
    generation: u64,
    events: Sender<Event>,
    out: io::Stdout,
}

impl Runner {
    fn log(&self, what: &str) {
        eprintln!("mcp-lazy[{}]: {what}", self.args.name);
    }

    fn apply(&mut self, actions: Vec<Action>) {
        for action in actions {
            match action {
                Action::Client(line) => {
                    let mut out = self.out.lock();
                    // a vanished client shows up as stdin EOF, which ends the loop
                    let _ = writeln!(out, "{line}").and_then(|()| out.flush());
                }
                Action::Child(line) => {
                    if let Some(stdin) = self.server.as_mut().and_then(|s| s.stdin.as_mut()) {
                        // a dead server shows up as stdout EOF, which fails its requests
                        let _ = writeln!(stdin, "{line}").and_then(|()| stdin.flush());
                    }
                }
                Action::Spawn => self.spawn(),
                Action::Stop => self.end(),
                Action::Save => self.save(),
            }
        }
    }

    fn spawn(&mut self) {
        let mut cmd = Command::new(&self.args.command[0]);
        cmd.args(&self.args.command[1..]).stdin(Stdio::piped()).stdout(Stdio::piped());
        // its own group, so a forced stop also takes out wrappers like `npx` and their children
        cmd.process_group(0);
        let mut process = match cmd.spawn() {
            Ok(p) => p,
            Err(e) => {
                self.log(&format!("cannot start {}: {e}", self.args.command[0]));
                return self.end();
            }
        };
        self.generation += 1;
        let generation = self.generation;
        let stdout = process.stdout.take().map(BufReader::new);
        let events = self.events.clone();
        thread::spawn(move || {
            if let Some(stdout) = stdout {
                for line in stdout.lines().map_while(Result::ok) {
                    if events.send(Event::Server(generation, line)).is_err() {
                        return;
                    }
                }
            }
            let _ = events.send(Event::ServerClosed(generation));
        });
        let stdin = process.stdin.take();
        self.server = Some(Server { generation, process, stdin });
        self.log("started");
    }

    /// Stops the server and fails the requests it still owed.
    fn end(&mut self) {
        self.stop();
        let failed = self.proxy.child_exited();
        self.apply(failed);
    }

    fn is_current(&self, generation: u64) -> bool {
        self.server.as_ref().is_some_and(|s| s.generation == generation)
    }

    /// Closes the server's stdin (the MCP way to ask it to exit), then kills its group after 3 s.
    fn stop(&mut self) {
        let Some(mut server) = self.server.take() else { return };
        drop(server.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = server.process.try_wait() {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        let group = format!("-{}", server.process.id());
        let _ = Command::new("kill").args(["-KILL", "--", &group]).status();
        let _ = server.process.wait();
    }

    fn save(&self) {
        let Some(path) = &self.cache_path else { return };
        let tmp = path.with_extension("tmp");
        let body = Value::Object(self.proxy.cache().clone()).to_string();
        let saved = path.parent().map_or(Ok(()), fs::create_dir_all).and_then(|()| fs::write(&tmp, body));
        if let Err(e) = saved.and_then(|()| fs::rename(&tmp, path)) {
            self.log(&format!("cannot save cache {}: {e}", path.display()));
        }
    }
}

fn cache_path(args: &Args) -> Option<PathBuf> {
    let base = env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))?;
    let file = format!("{}-{:016x}.json", args.name.replace(['/', '\\'], "_"), command_hash(&args.command));
    Some(base.join("mcp-lazy").join(file))
}

fn load(path: Option<&PathBuf>) -> Map<String, Value> {
    path.and_then(|p| fs::read(p).ok())
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| match v {
            Value::Object(m) => Some(m),
            _ => None,
        })
        .unwrap_or_default()
}

fn main() -> ExitCode {
    let args = match parse_args(env::args().skip(1)) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("mcp-lazy: {e}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let cache_path = cache_path(&args);
    let proxy = Proxy::new(load(cache_path.as_ref()));
    let (events, inbox) = mpsc::channel();

    let to_main = events.clone();
    thread::spawn(move || {
        for line in io::stdin().lock().lines().map_while(Result::ok) {
            if to_main.send(Event::Client(line)).is_err() {
                return;
            }
        }
        let _ = to_main.send(Event::ClientClosed);
    });

    let mut run = Runner { args, cache_path, proxy, server: None, generation: 0, events, out: io::stdout() };
    let mut last = Instant::now();
    loop {
        match inbox.recv_timeout(Duration::from_secs(1)) {
            Ok(Event::Client(line)) => {
                last = Instant::now();
                let actions = run.proxy.from_client(&line);
                run.apply(actions);
            }
            Ok(Event::ClientClosed) | Err(RecvTimeoutError::Disconnected) => break,
            Ok(Event::Server(generation, line)) if run.is_current(generation) => {
                last = Instant::now();
                let actions = run.proxy.from_child(&line);
                run.apply(actions);
            }
            Ok(Event::ServerClosed(generation)) if run.is_current(generation) => {
                run.log("server exited");
                run.end();
            }
            // left over from a server that was already stopped
            Ok(Event::Server(..) | Event::ServerClosed(_)) => {}
            Err(RecvTimeoutError::Timeout) => {
                let idle = run.args.idle.is_some_and(|limit| last.elapsed() >= limit);
                if idle && run.proxy.child() == Child::Running && !run.proxy.busy() {
                    run.log("idle, stopping");
                    run.end();
                }
            }
        }
    }
    run.stop();
    ExitCode::SUCCESS
}
