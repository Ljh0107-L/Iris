//! A small HTTP server that plays a script and applies the rules.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use iris::message::Protocol;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use super::rules::{self, Ledger, Record};
use super::script::{self, Chunk, Fault, Step};

#[derive(Debug, Clone)]
pub struct Seen {
    pub path: String,
    pub headers: HashMap<String, String>,
    pub body: Value,
}

#[derive(Default)]
struct State {
    script: VecDeque<Step>,
    /// Scripts of their own for requests whose body contains some text, such
    /// as a subagent's, which arrive in no fixed order among the others.
    lanes: Vec<(String, VecDeque<Step>)>,
    /// Generic replies for timing-induced extra requests in tests that opt in.
    fallback: VecDeque<Step>,
    requests: Vec<Seen>,
    violations: Vec<String>,
    ledger: Ledger,
    replies: usize,
    /// Headers of requests for the model list.
    listed: Vec<HashMap<String, String>>,
    /// The last reply ended with `pause_turn`.
    paused_turn: bool,
}

struct Shared {
    protocol: Protocol,
    state: Mutex<State>,
    /// How many times a stream has paused.
    paused: watch::Sender<usize>,
    /// Raised to let paused streams go on.
    released: watch::Sender<usize>,
    /// How many paused streams the client hung up on.
    hung_up: watch::Sender<usize>,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }
}

#[derive(Clone)]
pub struct FakeServer {
    pub url: String,
    shared: Arc<Shared>,
}

async fn reached(sender: &watch::Sender<usize>, count: usize, what: &str) {
    let mut receiver = sender.subscribe();
    tokio::time::timeout(Duration::from_secs(10), receiver.wait_for(|n| *n >= count))
        .await
        .unwrap_or_else(|_| panic!("timed out waiting: {what}"))
        .map(|_| ())
        .unwrap_or_default();
}

impl FakeServer {
    pub async fn start(protocol: Protocol) -> FakeServer {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        let shared = Arc::new(Shared {
            protocol,
            state: Mutex::default(),
            paused: watch::Sender::new(0),
            released: watch::Sender::new(0),
            hung_up: watch::Sender::new(0),
        });
        let accepting = shared.clone();
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                tokio::spawn(serve(socket, accepting.clone()));
            }
        });
        FakeServer {
            url: format!("http://{address}"),
            shared,
        }
    }

    pub fn push(&self, step: impl Into<Step>) {
        self.shared.state().script.push_back(step.into());
    }

    /// A step for the requests whose body contains `needle`.
    pub fn push_for(&self, needle: &str, step: impl Into<Step>) {
        let mut state = self.shared.state();
        let step = step.into();
        match state.lanes.iter_mut().find(|(key, _)| key == needle) {
            Some((_, lane)) => lane.push_back(step),
            None => state.lanes.push((needle.into(), VecDeque::from([step]))),
        }
    }

    /// A step for requests that match no scripted lane or queue: used to absorb
    /// timing-induced extra turns in a specific test without recording a violation.
    pub fn push_fallback(&self, step: impl Into<Step>) {
        self.shared.state().fallback.push_back(step.into());
    }

    /// The bodies of the requests that contain `needle`.
    pub fn bodies_with(&self, needle: &str) -> Vec<Value> {
        self.bodies()
            .into_iter()
            .filter(|body| body.to_string().contains(needle))
            .collect()
    }

    pub fn requests(&self) -> Vec<Seen> {
        self.shared.state().requests.clone()
    }

    pub fn bodies(&self) -> Vec<Value> {
        self.requests().into_iter().map(|r| r.body).collect()
    }

    pub fn violations(&self) -> Vec<String> {
        self.shared.state().violations.clone()
    }

    pub fn model_list_headers(&self) -> Vec<HashMap<String, String>> {
        self.shared.state().listed.clone()
    }

    /// Steps that were never requested.
    pub fn unused(&self) -> usize {
        let state = self.shared.state();
        state.script.len()
            + state
                .lanes
                .iter()
                .map(|(_, lane)| lane.len())
                .sum::<usize>()
    }

    pub async fn wait_paused(&self, count: usize) {
        reached(&self.shared.paused, count, "the stream to pause").await;
    }

    pub async fn wait_hung_up(&self, count: usize) {
        reached(&self.shared.hung_up, count, "the client to hang up").await;
    }

    pub fn release(&self) {
        self.shared.released.send_modify(|n| *n += 1);
    }
}

async fn read_request(
    socket: &mut TcpStream,
) -> Option<(String, HashMap<String, String>, Vec<u8>)> {
    let mut data = Vec::new();
    let mut buffer = [0u8; 16 * 1024];
    let header_end = loop {
        if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break end;
        }
        let length = socket.read(&mut buffer).await.ok()?;
        if length == 0 {
            return None;
        }
        data.extend_from_slice(&buffer[..length]);
    };
    let head = String::from_utf8_lossy(&data[..header_end]).into_owned();
    let mut lines = head.split("\r\n");
    let path = lines.next()?.split(' ').nth(1)?.to_string();
    let headers: HashMap<String, String> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(a, b)| (a.to_ascii_lowercase(), b.trim().to_string()))
        .collect();
    let wanted: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut body = data[header_end + 4..].to_vec();
    while body.len() < wanted {
        let length = socket.read(&mut buffer).await.ok()?;
        if length == 0 {
            return None;
        }
        body.extend_from_slice(&buffer[..length]);
    }
    Some((path, headers, body))
}

async fn respond(socket: &mut TcpStream, code: u16, headers: &[(String, String)], body: &str) {
    let mut head = format!(
        "HTTP/1.1 {code} Fake\r\ncontent-length: {}\r\nconnection: close\r\n",
        body.len()
    );
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    let _ = socket
        .write_all(format!("{head}\r\n{body}").as_bytes())
        .await;
}

fn expected_path(protocol: Protocol) -> &'static str {
    match protocol {
        Protocol::Anthropic => "/v1/messages",
        Protocol::OpenaiResponses => "/v1/responses",
        Protocol::OpenaiChat => "/v1/chat/completions",
        Protocol::Gemini => "/v1beta/models/fake-model:streamGenerateContent?alt=sse",
    }
}

fn next_step(state: &mut State, body: &str) -> Option<Step> {
    let mut matched = false;
    for (key, lane) in &mut state.lanes {
        if body.contains(key.as_str()) {
            matched = true;
            if let Some(step) = lane.pop_front() {
                return Some(step);
            }
        }
    }
    if let Some(step) = state.script.pop_front() {
        return Some(step);
    }
    // A lane matched but was empty means this request belongs to a lane whose
    // script is exhausted; do not let it consume the global queue or fallback.
    if !matched && let Some(step) = state.fallback.pop_front() {
        return Some(step);
    }
    None
}

async fn serve(mut socket: TcpStream, shared: Arc<Shared>) {
    let Some((path, headers, raw)) = read_request(&mut socket).await else {
        return;
    };
    // The model list every service offers, outside the script.
    if path == "/v1/models" || path == "/v1beta/models" {
        shared.state().listed.push(headers);
        let body = r#"{"data":[{"id":"fake-model"},{"id":"fake-large"}]}"#;
        return respond(&mut socket, 200, &[], body).await;
    }
    // `discover::models` tries `{base}/models` before versioned fallbacks; a
    // versioned server answers 404 there without treating it as a chat request.
    if path == "/models" {
        return respond(&mut socket, 404, &[], "").await;
    }
    let body: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    let protocol = shared.protocol;
    // Decide everything under the lock, then stream without it.
    let decided = {
        let mut state = shared.state();
        state.requests.push(Seen {
            path: path.clone(),
            headers: headers.clone(),
            body: body.clone(),
        });
        let gemini_search = protocol == Protocol::Gemini
            && path == "/v1beta/models/fake-model:generateContent"
            && body["tools"][0]["google_search"].is_object();
        let checked = if path != expected_path(protocol) && !gemini_search {
            Err(format!("unexpected path {path}"))
        } else {
            rules::check_after(protocol, &headers, &body, &state.ledger, state.paused_turn)
        };
        match checked {
            Err(violation) => {
                state.violations.push(violation.clone());
                Err(violation)
            }
            Ok(()) => match next_step(&mut state, &body.to_string()) {
                None => {
                    state.violations.push("a request beyond the script".into());
                    Err("script exhausted".into())
                }
                Some(Step::Status {
                    code,
                    headers,
                    body,
                }) => Ok(Err((code, headers, body))),
                Some(Step::Reply(reply)) => {
                    state.replies += 1;
                    state.paused_turn = reply.finish == script::Finish::Pause;
                    let rendered = script::render(protocol, &reply, state.replies);
                    for issued in rendered.issued {
                        state.ledger.insert(
                            issued.key.clone(),
                            Record {
                                issued,
                                request: body.clone(),
                            },
                        );
                    }
                    Ok(Ok((reply, rendered.chunks)))
                }
            },
        }
    };
    let (reply, chunks) = match decided {
        Err(violation) => {
            let body = format!("invalid_request_error: {violation}");
            return respond(&mut socket, 400, &[], &body).await;
        }
        Ok(Err((code, headers, body))) => {
            return respond(&mut socket, code, &headers, &body).await;
        }
        Ok(Ok(streaming)) => streaming,
    };
    let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
    if socket.write_all(head.as_bytes()).await.is_err() {
        return;
    }
    for chunk in chunks {
        match chunk {
            Chunk::Send(text) => {
                if socket.write_all(text.as_bytes()).await.is_err() {
                    return;
                }
                let _ = socket.flush().await;
            }
            Chunk::Mark(point) => {
                let Some((_, fault)) = reply.fault.as_ref().filter(|(at, _)| *at == point) else {
                    continue;
                };
                match fault {
                    Fault::Close => return,
                    Fault::Error { code, message } => {
                        let event = script::error_event(protocol, code, message);
                        let _ = socket.write_all(event.as_bytes()).await;
                        return;
                    }
                    Fault::Pause => {
                        let mut released = shared.released.subscribe();
                        let before = *released.borrow_and_update();
                        shared.paused.send_modify(|n| *n += 1);
                        let mut byte = [0u8; 1];
                        tokio::select! {
                            _ = released.wait_for(|n| *n > before) => {}
                            _ = socket.read(&mut byte) => {
                                shared.hung_up.send_modify(|n| *n += 1);
                                return;
                            }
                        }
                    }
                }
            }
        }
    }
    let _ = socket.shutdown().await;
}
