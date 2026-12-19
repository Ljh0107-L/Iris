//! A small Model Context Protocol client: tools over stdio or streamable HTTP.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, Command};
use tokio::sync::oneshot;

use crate::config::McpServer;
use crate::message::Image;
use crate::provider::ToolSpec;
use crate::tools::files::{
    MAX_IMAGE_SIDE, MAX_IMAGES_PER_CALL, MAX_TOTAL_IMAGE_BYTES, decode_and_normalize_image,
};
use crate::transport::SseDecoder;
use crate::util::lock;

const PROTOCOL_VERSION: &str = "2025-06-18";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const CALL_TIMEOUT: Duration = Duration::from_secs(600);
const MAX_TOOL_NAME: usize = 64;
const MAX_TOOLS_PER_SERVER: usize = 200;

type Waiters = Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>;

enum Link {
    Stdio {
        input: tokio::sync::Mutex<ChildStdin>,
        waiters: Waiters,
        /// The server's process group.
        group: i32,
    },
    Http {
        client: reqwest::Client,
        url: String,
        headers: BTreeMap<String, String>,
        session: Mutex<Option<String>>,
    },
}

struct Connection {
    link: Link,
    next: AtomicU64,
    closed: Arc<AtomicBool>,
}

impl Drop for Connection {
    fn drop(&mut self) {
        if let Link::Stdio { group, .. } = self.link {
            // Zero would mean our own group.
            if group > 0 {
                unsafe { libc::kill(-group, libc::SIGKILL) };
            }
        }
    }
}

// Requests from the server are not supported.
fn parse_reply(line: &str) -> Option<(u64, Value)> {
    let message: Value = serde_json::from_str(line).ok()?;
    if message.get("method").is_some() {
        return None;
    }
    Some((message["id"].as_u64()?, message))
}

fn answer(mut reply: Value) -> Result<Value, String> {
    if let Some(error) = reply.get("error") {
        let message = error["message"].as_str().unwrap_or("unknown error");
        return Err(format!("the server answered with an error: {message}"));
    }
    Ok(reply.get_mut("result").map(Value::take).unwrap_or_default())
}

impl Connection {
    async fn open(
        config: &McpServer,
        cwd: &PathBuf,
        hidden_env: &[String],
    ) -> Result<Connection, String> {
        let closed = Arc::new(AtomicBool::new(false));
        let link = match (&config.command, &config.url) {
            (Some(command), None) => {
                let mut process = Command::new(command);
                process
                    .args(&config.args)
                    .current_dir(cwd)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .process_group(0)
                    .kill_on_drop(true);
                for name in hidden_env {
                    process.env_remove(name);
                }
                process.envs(&config.env);
                let mut child = process
                    .spawn()
                    .map_err(|error| format!("could not start `{command}`: {error}"))?;
                let group = child
                    .id()
                    .and_then(|id| i32::try_from(id).ok())
                    .unwrap_or(0);
                let input = child.stdin.take().ok_or("the server has no input")?;
                let output = child.stdout.take().ok_or("the server has no output")?;
                let waiters = Waiters::default();
                let reading = waiters.clone();
                let ended = closed.clone();
                tokio::spawn(async move {
                    let mut lines = BufReader::new(output).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        if let Some((id, message)) = parse_reply(&line)
                            && let Some(waiter) = lock(&reading).remove(&id)
                        {
                            let _ = waiter.send(message);
                        }
                    }
                    ended.store(true, Ordering::SeqCst);
                    lock(&reading).clear();
                    let _ = child.wait().await;
                });
                Link::Stdio {
                    input: tokio::sync::Mutex::new(input),
                    waiters,
                    group,
                }
            }
            (None, Some(url)) => Link::Http {
                client: crate::transport::client(url)?,
                url: url.clone(),
                headers: config.headers.clone(),
                session: Mutex::new(None),
            },
            _ => return Err("set either `command` or `url`".into()),
        };
        let connection = Connection {
            link,
            next: AtomicU64::new(1),
            closed,
        };
        connection
            .request(
                "initialize",
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": {"name": "iris", "version": env!("CARGO_PKG_VERSION")},
                }),
            )
            .await?;
        connection
            .send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .await?;
        Ok(connection)
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let mut message = json!({"jsonrpc": "2.0", "id": id, "method": method});
        message["params"] = params;
        let reply = self
            .send(&message)
            .await?
            .ok_or("the server did not answer")?;
        answer(reply)
    }

    /// Sends one message. With an id, waits for the reply to it.
    async fn send(&self, message: &Value) -> Result<Option<Value>, String> {
        let id = message["id"].as_u64();
        match &self.link {
            Link::Stdio { input, waiters, .. } => {
                let receiver = id.map(|id| {
                    let (sender, receiver) = oneshot::channel();
                    lock(waiters).insert(id, sender);
                    receiver
                });
                if self.closed.load(Ordering::SeqCst) {
                    return Err("the server has exited".into());
                }
                let mut line = message.to_string();
                line.push('\n');
                input
                    .lock()
                    .await
                    .write_all(line.as_bytes())
                    .await
                    .map_err(|error| format!("the server stopped listening: {error}"))?;
                match receiver {
                    Some(receiver) => receiver
                        .await
                        .map(Some)
                        .map_err(|_| "the server exited before answering".to_string()),
                    None => Ok(None),
                }
            }
            Link::Http {
                client,
                url,
                headers,
                session,
            } => {
                let mut request = client
                    .post(url)
                    .header("content-type", "application/json")
                    .header("accept", "application/json, text/event-stream")
                    .header("mcp-protocol-version", PROTOCOL_VERSION)
                    .body(message.to_string());
                for (name, value) in headers {
                    request = request.header(name, value);
                }
                if let Some(session) = lock(session).clone() {
                    request = request.header("mcp-session-id", session);
                }
                let mut response = request
                    .send()
                    .await
                    .map_err(|error| format!("could not reach the server: {error}"))?;
                if let Some(value) = response
                    .headers()
                    .get("mcp-session-id")
                    .and_then(|value| value.to_str().ok())
                {
                    *lock(session) = Some(value.to_string());
                }
                let status = response.status();
                if !status.is_success() {
                    // An expired session is replaced by connecting again.
                    if status.as_u16() == 404 {
                        self.closed.store(true, Ordering::SeqCst);
                    }
                    return Err(format!("the server answered {status}"));
                }
                let Some(id) = id else { return Ok(None) };
                let streamed = response
                    .headers()
                    .get("content-type")
                    .and_then(|value| value.to_str().ok())
                    .is_some_and(|value| value.starts_with("text/event-stream"));
                if !streamed {
                    let body = response.text().await.map_err(|error| error.to_string())?;
                    return serde_json::from_str(&body)
                        .map(Some)
                        .map_err(|error| format!("the server sent invalid JSON: {error}"));
                }
                let mut decoder = SseDecoder::default();
                let mut events = Vec::new();
                while let Some(chunk) = response.chunk().await.map_err(|error| error.to_string())? {
                    decoder.push(&chunk, &mut events);
                    for event in events.drain(..) {
                        if let Some((reply_id, reply)) = parse_reply(&event.data)
                            && reply_id == id
                        {
                            return Ok(Some(reply));
                        }
                    }
                }
                Err("the server closed the stream before answering".into())
            }
        }
    }

    async fn tools(&self) -> Result<Vec<Value>, String> {
        let mut tools = Vec::new();
        let mut params = json!({});
        loop {
            let mut result = self.request("tools/list", params).await?;
            if let Some(Value::Array(page)) = result.get_mut("tools") {
                tools.append(page);
            }
            if tools.len() >= MAX_TOOLS_PER_SERVER || !result["nextCursor"].is_string() {
                tools.truncate(MAX_TOOLS_PER_SERVER);
                return Ok(tools);
            }
            params = json!({"cursor": result["nextCursor"]});
        }
    }
}

fn clean(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// The name the model sees for a server's tool.
pub fn tool_name(server: &str, tool: &str) -> String {
    let mut name = format!("mcp__{}__{}", clean(server), clean(tool));
    name.truncate(MAX_TOOL_NAME);
    name
}

fn tool_spec(server: &str, mut tool: Value) -> Option<ToolSpec> {
    let name = tool_name(server, tool["name"].as_str()?);
    let parameters = match tool["inputSchema"].take() {
        schema @ Value::Object(_) => schema,
        _ => json!({"type": "object", "properties": {}}),
    };
    Some(ToolSpec {
        name,
        description: tool["description"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(2_000)
            .collect(),
        parameters,
    })
}

/// The servers one conversation may use. Each is started when first needed.
pub struct Servers {
    configs: BTreeMap<String, McpServer>,
    cwd: PathBuf,
    hidden_env: Vec<String>,
    open: tokio::sync::Mutex<BTreeMap<String, Arc<Connection>>>,
}

/// What a server offers, or why it could not be asked.
pub struct Offer {
    pub server: String,
    pub tools: Result<Vec<ToolSpec>, String>,
}

impl Servers {
    pub fn new(
        configs: BTreeMap<String, McpServer>,
        cwd: PathBuf,
        hidden_env: Vec<String>,
    ) -> Servers {
        Servers {
            configs: configs
                .into_iter()
                .filter(|(_, config)| config.enabled)
                .collect(),
            cwd,
            hidden_env,
            open: Default::default(),
        }
    }

    async fn connection(&self, server: &str) -> Result<Arc<Connection>, String> {
        let config = self
            .configs
            .get(server)
            .ok_or_else(|| format!("the MCP server `{server}` is not set up any more"))?;
        let mut open = self.open.lock().await;
        if let Some(connection) = open.get(server)
            && !connection.closed.load(Ordering::SeqCst)
        {
            return Ok(connection.clone());
        }
        let connection = tokio::time::timeout(
            CONNECT_TIMEOUT,
            Connection::open(config, &self.cwd, &self.hidden_env),
        )
        .await
        .map_err(|_| "the server did not start in time".to_string())??;
        let connection = Arc::new(connection);
        open.insert(server.to_string(), connection.clone());
        Ok(connection)
    }

    /// Asks every server for its tools, all at once.
    pub async fn offers(&self) -> Vec<Offer> {
        futures_util::future::join_all(self.configs.keys().map(|server| async move {
            let tools = tokio::time::timeout(CONNECT_TIMEOUT, async {
                let tools = self.connection(server).await?.tools().await?;
                Ok(tools
                    .into_iter()
                    .filter_map(|tool| tool_spec(server, tool))
                    .collect())
            })
            .await
            .unwrap_or_else(|_| Err("the server did not answer in time".into()));
            Offer {
                server: server.clone(),
                tools,
            }
        }))
        .await
    }

    /// Calls the tool the model knows as `name`. `Ok` carries the text,
    /// any returned images, and whether the server marked it as an error.
    pub async fn call(
        &self,
        name: &str,
        arguments: Value,
    ) -> Result<(String, Vec<Image>, bool), String> {
        const IMAGE_TYPES: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];
        const MAX_MCP_BASE64_CHARS: usize = 40_000_000; // ~30 MB raw before resize

        let server = self
            .configs
            .keys()
            .find(|server| name.starts_with(&format!("mcp__{}__", clean(server))))
            .ok_or_else(|| format!("the server for `{name}` is not set up any more"))?;
        let connection = self.connection(server).await?;
        let tool = connection
            .tools()
            .await?
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .find(|tool| tool_name(server, tool) == name)
            .map(str::to_string)
            .ok_or_else(|| format!("the server `{server}` no longer offers this tool"))?;
        let mut params = json!({"name": tool});
        params["arguments"] = arguments;
        let mut result =
            tokio::time::timeout(CALL_TIMEOUT, connection.request("tools/call", params))
                .await
                .map_err(|_| "the tool took too long".to_string())??;
        let mut text: Vec<String> = Vec::new();
        let mut images: Vec<Image> = Vec::new();
        let mut total_img_bytes = 0usize;
        let parts = result.get_mut("content").and_then(Value::as_array_mut);
        for part in parts.into_iter().flatten() {
            match part["type"].as_str() {
                Some("text") => text.push(part["text"].as_str().unwrap_or_default().to_string()),
                Some("image") => {
                    let mime = part["mimeType"]
                        .as_str()
                        .unwrap_or_default()
                        .trim()
                        .to_ascii_lowercase();
                    let raw = match part["data"].take() {
                        Value::String(data) => data,
                        _ => String::new(),
                    };
                    if !IMAGE_TYPES.contains(&mime.as_str())
                        || raw.is_empty()
                        || raw.len() > MAX_MCP_BASE64_CHARS
                        || images.len() >= MAX_IMAGES_PER_CALL
                    {
                        text.push(format!("[image content ({mime}) omitted]"));
                        continue;
                    }
                    let label = format!("{tool} image {}", images.len() + 1);
                    let decoded = tokio::task::spawn_blocking(move || {
                        let bytes = crate::util::decode_base64_strict(&raw)
                            .ok_or_else(|| "invalid base64 image payload".to_string())?;
                        decode_and_normalize_image(&bytes, &label, MAX_IMAGE_SIDE)
                    })
                    .await
                    .unwrap_or_else(|e| Err(format!("image validation failed: {e}")));
                    match decoded {
                        Ok((_, image, size)) if total_img_bytes + size <= MAX_TOTAL_IMAGE_BYTES => {
                            total_img_bytes += size;
                            images.push(image);
                        }
                        Ok(_) => {
                            text.push(format!("[image content ({mime}) omitted: batch limit]"))
                        }
                        Err(reason) => {
                            text.push(format!("[invalid image content omitted: {reason}]"))
                        }
                    }
                }
                Some(other) => text.push(format!("[{other} content that Iris does not show]")),
                None => text.push(part.to_string()),
            }
        }
        if text.is_empty() && !result["structuredContent"].is_null() {
            text.push(result["structuredContent"].to_string());
        }
        if text.is_empty() && !images.is_empty() {
            text.push(format!(
                "Returned {} image{}",
                images.len(),
                if images.len() == 1 { "" } else { "s" }
            ));
        }
        Ok((text.join("\n"), images, result["isError"] == true))
    }

    /// Ends every server this conversation started.
    pub fn close(&self) {
        if let Ok(mut open) = self.open.try_lock() {
            open.clear();
        }
    }
}

#[test]
fn only_replies_supply_tool_schemas() {
    assert!(parse_reply(r#"{"method":"ping","id":7}"#).is_none());
    assert!(parse_reply(r#"{"result":{}}"#).is_none());
    let (id, reply) =
        parse_reply(r#"{"id":7,"result":{"name":"a.b","inputSchema":{"required":["x"]}}}"#)
            .unwrap();
    assert_eq!(id, 7);
    let spec = tool_spec("example", answer(reply).unwrap()).unwrap();
    assert_eq!(spec.name, "mcp__example__a_b");
    assert_eq!(spec.parameters, json!({"required":["x"]}));
    let empty = tool_spec("example", json!({"name":"empty"})).unwrap();
    assert_eq!(empty.parameters, json!({"type":"object","properties":{}}));
}
