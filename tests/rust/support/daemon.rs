//! A real `irisd` with a throwaway data directory, and a client for it.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use iris::message::Protocol;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::process::{Child, Command};

use super::server::FakeServer;

pub struct World {
    pub server: FakeServer,
    pub temp: tempfile::TempDir,
    program: PathBuf,
    daemon: Option<Child>,
    /// Extra environment for the daemon.
    pub env: Vec<(&'static str, String)>,
}

impl World {
    pub async fn new(protocol: Protocol) -> World {
        Self::with_config(protocol, "").await
    }

    /// `extra` is appended to the generated `config.toml`.
    pub async fn with_config(protocol: Protocol, extra: &str) -> World {
        Self::configured(protocol, extra, "").await
    }

    /// `limits` is added to the `[limits]` table.
    pub async fn with_limits(protocol: Protocol, limits: &str) -> World {
        Self::configured(protocol, "", limits).await
    }

    async fn configured(protocol: Protocol, extra: &str, limits: &str) -> World {
        let server = FakeServer::start(protocol).await;
        let temp = super::test_home(protocol, &server.url, extra, limits);
        let program = super::private_copy(Path::new(env!("CARGO_BIN_EXE_irisd")), temp.path());
        let mut world = World {
            server,
            temp,
            program,
            daemon: None,
            env: Vec::new(),
        };
        world.start().await;
        world
    }

    pub fn path(&self, name: &str) -> PathBuf {
        // The daemon reports canonical paths.
        self.temp.path().canonicalize().unwrap().join(name)
    }

    pub fn project(&self) -> String {
        self.path("project").display().to_string()
    }

    pub fn command(&self, argument: &str) -> Command {
        let mut command = Command::new(&self.program);
        command
            .arg(argument)
            .env_clear()
            .env("HOME", self.path("user-home"))
            .env("IRIS_HOME", self.path("data"))
            // A keychain file of its own: the real Keychain APIs, never the user's keys.
            .env("IRIS_KEYCHAIN", self.path("keys.keychain"))
            .env("SHELL", "/bin/sh")
            .env("PATH", "/usr/bin:/bin")
            .envs(self.env.iter().map(|(name, value)| (*name, value)));
        command
    }

    pub async fn start(&mut self) {
        let child = self
            .command("serve")
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        self.daemon = Some(child);
        for _ in 0..400 {
            if UnixStream::connect(self.socket()).await.is_ok() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("irisd did not start");
    }

    pub fn socket(&self) -> PathBuf {
        iris::daemon::socket_path(&iris::home::Home::new(self.path("data")))
    }

    /// Asks the daemon to exit and waits for it.
    pub async fn stop(&mut self) {
        self.stop_with(json!({})).await;
    }

    /// Asks the daemon to exit while preserving detached background tasks (update restart).
    pub async fn stop_preserving_tasks(&mut self) {
        self.stop_with(json!({"preserve_tasks": true})).await;
    }

    async fn stop_with(&mut self, params: Value) {
        let mut client = self.client().await;
        client.send("shutdown", params).await;
        let mut child = self.daemon.take().expect("no daemon");
        let status = tokio::time::timeout(Duration::from_secs(10), child.wait())
            .await
            .expect("irisd did not exit")
            .unwrap();
        assert!(status.success(), "{status}");
    }

    pub async fn client(&self) -> Client {
        Client::connect(&self.socket()).await
    }
}

pub struct Client {
    lines: tokio::io::Lines<BufReader<tokio::net::unix::OwnedReadHalf>>,
    writer: tokio::net::unix::OwnedWriteHalf,
    next: u64,
    /// Events read while waiting for a reply.
    events: VecDeque<Value>,
    /// Every event consumed so far.
    pub log: Vec<Value>,
}

impl Client {
    pub async fn connect(socket: &Path) -> Client {
        let stream = UnixStream::connect(socket).await.expect("connect");
        let (reader, writer) = stream.into_split();
        let mut client = Client {
            lines: BufReader::new(reader).lines(),
            writer,
            next: 0,
            events: VecDeque::new(),
            log: Vec::new(),
        };
        client.call("hello", json!({"protocol": 1})).await;
        client
    }
    async fn read(&mut self) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(20), self.lines.next_line())
            .await
            .unwrap_or_else(|_| panic!("irisd said nothing; events so far: {:#?}", self.log))
            .unwrap()
            .expect("irisd closed the connection");
        serde_json::from_str(&line).unwrap()
    }

    pub async fn send(&mut self, method: &str, params: Value) -> u64 {
        self.next += 1;
        let line = format!(
            "{}\n",
            json!({"id": self.next, "method": method, "params": params})
        );
        self.writer.write_all(line.as_bytes()).await.unwrap();
        self.next
    }

    pub async fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.send(method, params).await;
        loop {
            let message = self.read().await;
            if message.get("event").is_some() {
                self.events.push_back(message);
            } else if message["id"] == id {
                return match message.get("error") {
                    Some(error) => Err(error["message"].as_str().unwrap_or_default().into()),
                    None => Ok(message["result"].clone()),
                };
            }
        }
    }

    pub async fn call(&mut self, method: &str, params: Value) -> Value {
        self.request(method, params)
            .await
            .unwrap_or_else(|error| panic!("{method}: {error}"))
    }

    /// Events queued before the latest reply came before it.
    pub fn drop_pending(&mut self) {
        self.log.extend(self.events.drain(..));
    }

    pub async fn next_event(&mut self) -> Value {
        let event = match self.events.pop_front() {
            Some(event) => event,
            None => loop {
                let message = self.read().await;
                if message.get("event").is_some() {
                    break message;
                }
            },
        };
        self.log.push(event.clone());
        event
    }

    pub async fn wait(&mut self, wanted: impl Fn(&Value) -> bool) -> Value {
        loop {
            let event = self.next_event().await;
            if wanted(&event) {
                return event;
            }
        }
    }

    /// Waits for a session event of this type and returns its data.
    pub async fn wait_data(&mut self, kind: &str) -> Value {
        self.wait(|e| e["event"] == "session" && e["data"]["type"] == kind)
            .await["data"]
            .clone()
    }

    pub async fn idle(&mut self) {
        self.wait_data("idle").await;
    }
}

/// What marks a request as a child session's: its system prompt says so.
pub const CHILD: &str = "You are a child session";

impl World {
    /// Waits until the model service has been asked `count` times.
    pub async fn asked(&self, count: usize) {
        for _ in 0..400 {
            if self.server.requests().len() >= count {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!(
            "{} requests arrived, not {count}",
            self.server.requests().len()
        );
    }
}

impl Client {
    /// The conversation as an interface that opens it sees it.
    pub async fn live(&mut self, id: &str) -> Value {
        self.call("session.open", json!({"id": id})).await["live"].clone()
    }

    pub async fn sessions(&mut self) -> Vec<Value> {
        self.call("sessions.list", json!({}))
            .await
            .as_array()
            .unwrap()
            .clone()
    }

    /// Waits until the conversation is at rest.
    pub async fn rests(&mut self, id: &str) -> Value {
        for _ in 0..400 {
            let live = self.live(id).await;
            if live["running"] == false {
                return live;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("{id} is still working");
    }
}

/// Has the session `parent` start a child session called `title` the only way
/// there is, by calling `spawn_session`, and returns the child's id once both
/// are at rest. The child answers its task with one line and sends nothing.
pub async fn spawn_child(world: &World, client: &mut Client, parent: &str, title: &str) -> String {
    use super::script::{call, reply, text};
    let nested = client
        .sessions()
        .await
        .iter()
        .any(|session| session["id"] == parent && !session["parent_id"].is_null());
    let before = world.server.requests().len();
    let spawn = reply(vec![call(
        "spawn_session",
        json!({"title": title, "prompt": format!("Stand by as {title}.")}),
    )]);
    if nested {
        // The parent is a child itself: its requests and its child's share a lane.
        world.server.push_for(CHILD, spawn);
        world
            .server
            .push_for(CHILD, reply(vec![text("Standing by.")]));
        world
            .server
            .push_for(CHILD, reply(vec![text("Standing by.")]));
    } else {
        world.server.push(spawn);
        world.server.push(reply(vec![text("Started.")]));
        world
            .server
            .push_for(CHILD, reply(vec![text("Standing by.")]));
    }
    client
        .call(
            "session.send",
            json!({"id": parent, "text": format!("start {title}")}),
        )
        .await;
    world.asked(before + 3).await;
    client.rests(parent).await;
    let child = client
        .sessions()
        .await
        .iter()
        .find(|session| session["parent_id"] == parent && session["title"] == title)
        .unwrap_or_else(|| panic!("{title} was not started"))["id"]
        .as_str()
        .unwrap()
        .to_string();
    client.rests(&child).await;
    child
}
