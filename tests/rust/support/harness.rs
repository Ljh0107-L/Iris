//! Runs the real agent against the fake server in a temporary data directory.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use iris::agent::{Agent, AgentOptions};
use iris::config::{Limits, Provider};
use iris::control::Control;
use iris::event::Event;
use iris::home::Home;
use iris::message::{Entry, Protocol};
use iris::store::{NewSession, Session};
use iris::tools::{self, Toolbox};
use serde_json::Value;
use tokio::sync::mpsc::{self, UnboundedReceiver};
use tokio::task::JoinHandle;

use super::server::FakeServer;

pub fn provider(protocol: Protocol, base_url: &str) -> Provider {
    let version = if protocol == Protocol::Gemini {
        "v1beta"
    } else {
        "v1"
    };
    let versioned = format!("{}/{version}", base_url.trim_end_matches('/'));
    Provider {
        toolset: None,
        exact_url: false,
        models: Vec::new(),
        protocol,
        base_url: versioned,
        model: "fake-model".into(),
        api_key_env: None,
        api_key: Some("test-key".into()),
        max_output_tokens: 4000,
        context_window: 100_000,
        headers: Default::default(),
        extra_body: Default::default(),
    }
}

pub fn limits() -> Limits {
    Limits {
        max_retries: 3,
        retry_base_ms: 5,
        retry_max_ms: 20,
        idle_timeout_ms: 8_000,
        tool_output_chars: 4_000,
        check_in_ms: 600_000,
        ..Limits::default()
    }
}

pub struct Harness {
    protocol: Protocol,
    pub server: FakeServer,
    _temp: tempfile::TempDir, // Owns the home and project until the harness is dropped.
    pub home: Home,
    pub project: PathBuf,
    pub control: Control,
    pub toolbox: Arc<Toolbox>,
    pub session_id: String,
    /// Every event seen so far.
    pub seen: Vec<Event>,
    events: UnboundedReceiver<Event>,
    agent: Option<Agent>,
    running: Option<JoinHandle<Agent>>,
}

impl Harness {
    pub async fn new(protocol: Protocol) -> Harness {
        Self::with(protocol, |_, _| {}).await
    }

    pub async fn with(
        protocol: Protocol,
        adjust: impl FnOnce(&mut Provider, &mut Limits),
    ) -> Harness {
        let server = FakeServer::start(protocol).await;
        let temp = tempfile::tempdir().expect("tempdir");
        let home = Home::new(temp.path().join("data"));
        let project = temp.path().join("project");
        std::fs::create_dir_all(&project).expect("project");
        let session = Session::create(
            &home,
            NewSession {
                cwd: Some(project.clone()),
                tools: tools::specs(),
            },
        )
        .expect("session");
        let mut provider = provider(protocol, &server.url);
        let mut limits = limits();
        adjust(&mut provider, &mut limits);
        let session_id = session.id().to_string();
        let control = Control::default();
        let (sender, events) = mpsc::unbounded_channel();
        let agent = Agent::new(
            session,
            AgentOptions {
                provider,
                api_key: Some("test-key".into()),
                limits,
                hidden_env: vec!["IRIS_TEST_SECRET".into()],
            },
            control.clone(),
            sender,
        )
        .expect("agent");
        Harness {
            protocol,
            server,
            _temp: temp,
            home,
            project,
            control,
            toolbox: agent.toolbox(),
            session_id,
            seen: Vec::new(),
            events,
            agent: Some(agent),
            running: None,
        }
    }

    /// Ends the agent and resumes the same session from disk, as a restart of
    /// Iris would.
    pub fn reopen(&mut self) {
        let old = self.agent.take().expect("the agent is busy");
        let provider = provider(self.protocol, &self.server.url);
        old.toolbox().processes.kill_all();
        drop(old);
        let session = Session::open(&self.home, &self.session_id).expect("resume");
        let (sender, events) = mpsc::unbounded_channel();
        self.control = Control::default();
        let agent = Agent::new(
            session,
            AgentOptions {
                provider,
                api_key: Some("test-key".into()),
                limits: limits(),
                hidden_env: vec![],
            },
            self.control.clone(),
            sender,
        )
        .expect("agent");
        self.toolbox = agent.toolbox();
        self.events = events;
        self.agent = Some(agent);
    }

    pub fn agent(&self) -> &Agent {
        self.agent.as_ref().expect("the agent is busy")
    }

    pub fn history(&self) -> Vec<Entry> {
        self.agent().session().history().to_vec()
    }

    /// Sends a message and starts running in the background.
    pub fn start(&mut self, text: &str) {
        self.control.steer(text);
        self.resume_running();
    }

    pub fn resume_running(&mut self) {
        let mut agent = self.agent.take().expect("already running");
        self.running = Some(tokio::spawn(async move {
            agent.run_pending().await;
            agent
        }));
    }

    pub fn start_compaction(&mut self) {
        let mut agent = self.agent.take().expect("already running");
        self.running = Some(tokio::spawn(async move {
            let _ = agent.compact_now().await;
            agent.run_pending().await;
            agent
        }));
    }

    pub async fn wait_event(&mut self, what: &str, wanted: impl Fn(&Event) -> bool) -> Event {
        loop {
            let event = tokio::time::timeout(Duration::from_secs(10), self.events.recv())
                .await
                .unwrap_or_else(|_| panic!("timed out waiting for {what}: {:#?}", self.seen))
                .expect("events closed");
            self.seen.push(event.clone());
            if wanted(&event) {
                return event;
            }
        }
    }

    /// Waits until nothing is running or queued.
    pub async fn idle(&mut self) {
        self.wait_event("idle", |e| *e == Event::Idle).await;
        let running = self.running.take().expect("not running");
        self.agent = Some(running.await.expect("agent task"));
    }

    pub async fn run(&mut self, text: &str) {
        self.start(text);
        self.idle().await;
    }

    pub fn errors(&self) -> Vec<String> {
        self.seen
            .iter()
            .filter_map(|e| match e {
                Event::Error { text } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    pub fn count(&self, wanted: impl Fn(&Event) -> bool) -> usize {
        self.seen.iter().filter(|e| wanted(e)).count()
    }

    /// No rule was broken, nothing failed and the script was used up.
    pub fn assert_clean(&self) {
        assert_eq!(self.server.violations(), Vec::<String>::new());
        assert_eq!(self.errors(), Vec::<String>::new());
        assert_eq!(self.server.unused(), 0, "script steps left over");
    }

    pub fn last_body(&self) -> Value {
        self.server.bodies().pop().expect("no request")
    }

    pub fn tool_results(&self) -> Vec<(String, String, bool)> {
        self.history()
            .into_iter()
            .filter_map(|e| match e {
                Entry::ToolResult {
                    name,
                    output,
                    is_error,
                    ..
                } => Some((name, output, is_error)),
                _ => None,
            })
            .collect()
    }
}

/// The conversation part of a request, whatever the protocol calls it.
pub fn conversation(body: &Value) -> Vec<Value> {
    ["messages", "input", "contents"]
        .iter()
        .find_map(|key| body[*key].as_array().cloned())
        .unwrap_or_default()
}

/// Everything that must never change within a session.
pub fn frozen(protocol: Protocol, body: &Value) -> (Value, Value) {
    let system = match protocol {
        Protocol::Anthropic => body["system"].clone(),
        Protocol::OpenaiResponses => body["instructions"].clone(),
        Protocol::OpenaiChat => body["messages"][0].clone(),
        Protocol::Gemini => body["systemInstruction"].clone(),
    };
    (system, body["tools"].clone())
}
