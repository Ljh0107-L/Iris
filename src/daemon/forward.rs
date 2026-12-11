//! Model requests from a host that cannot reach the service go through this
//! computer: an SSH reverse tunnel leads to this small HTTP forwarder, which
//! sends them on. The key stays here: the host only has a placeholder.

use std::sync::{Arc, Weak};
use std::time::Duration;

use futures_util::StreamExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::config::Provider;
use crate::util;

use super::hub::Hub;

/// What the host sends where the key would be.
pub const PLACEHOLDER: &str = "iris-forwarded";
const MAX_HEAD: usize = 64 * 1024;
const MAX_BODY: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct Forwarder {
    pub port: u16,
    /// Anything else on either computer that finds the port does not know it.
    token: Arc<str>,
}

fn hex(text: &str) -> String {
    text.bytes().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &str) -> Option<String> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let bytes = (0..text.len() / 2)
        .map(|i| u8::from_str_radix(text.get(2 * i..2 * i + 2)?, 16).ok())
        .collect::<Option<Vec<u8>>>()?;
    String::from_utf8(bytes).ok()
}

/// The `/v1`-like ending of a base address, if it has one.
fn version(base: &str) -> Option<&str> {
    let last = base.trim_end_matches('/').rsplit('/').next()?;
    last.strip_prefix('v')
        .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
        .then_some(last)
}

/// A random string nobody can guess.
fn secret() -> std::io::Result<String> {
    use std::io::Read;
    let mut bytes = [0u8; 24];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

impl Forwarder {
    pub async fn start(hub: Weak<Hub>) -> std::io::Result<Forwarder> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let forwarder = Forwarder {
            port: listener.local_addr()?.port(),
            token: secret()?.into(),
        };
        let token = forwarder.token.clone();
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let Some(hub) = hub.upgrade() else { break };
                tokio::spawn(serve(socket, hub, token.clone()));
            }
        });
        Ok(forwarder)
    }

    /// The address a host uses for `provider`, given the port the tunnel has
    /// there. It ends like the real one, so the same paths are added to it.
    pub fn address(&self, remote_port: u16, name: &str, provider: &Provider) -> String {
        let mut address = format!(
            "http://127.0.0.1:{remote_port}/{}/{}",
            self.token,
            hex(name)
        );
        if let Some(version) = version(&provider.base_url) {
            address.push('/');
            address.push_str(version);
        }
        address
    }
}

async fn refuse(socket: &mut TcpStream, status: u16, message: &str) {
    let response = format!(
        "HTTP/1.1 {status} Iris\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{message}",
        message.len()
    );
    let _ = socket.write_all(response.as_bytes()).await;
}

struct Request {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

async fn read_request(socket: &mut TcpStream) -> Option<Request> {
    let mut data = Vec::new();
    let mut buffer = [0u8; 16 * 1024];
    let end = loop {
        if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break end;
        }
        if data.len() > MAX_HEAD {
            return None;
        }
        let length = socket.read(&mut buffer).await.ok()?;
        if length == 0 {
            return None;
        }
        data.extend_from_slice(&buffer[..length]);
    };
    let head = String::from_utf8(data[..end].to_vec()).ok()?;
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let method = first.next()?.to_string();
    let path = first.next()?.to_string();
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.to_ascii_lowercase(), value.trim().to_string()))
        .collect();
    let wanted: usize = headers
        .iter()
        .find(|(name, _)| name == "content-length")
        .and_then(|(_, value)| value.parse().ok())
        .unwrap_or(0);
    if wanted > MAX_BODY {
        return None;
    }
    let mut body = data[end + 4..].to_vec();
    while body.len() < wanted {
        let length = socket.read(&mut buffer).await.ok()?;
        if length == 0 {
            return None;
        }
        body.extend_from_slice(&buffer[..length]);
    }
    Some(Request {
        method,
        path,
        headers,
        body,
    })
}

// A host may still have an old route while configuration is being pushed.
// Re-check the current Mac policy before resolving the real credential.
fn allowed_on_host(provider: &Provider, path: &str, body: &[u8]) -> bool {
    if !provider.models.iter().any(|m| m.local_only) {
        return true;
    }
    if provider.models.iter().all(|m| m.local_only) {
        return false;
    }
    let allowed = |id: &str| {
        provider.models.iter().any(|m| !m.local_only && m.id == id)
            && !provider.models.iter().any(|m| m.local_only && m.id == id)
    };
    if provider.protocol == crate::message::Protocol::Gemini {
        let path = path.split('?').next().unwrap_or_default();
        let Some((_, tail)) = path.rsplit_once("models/") else {
            return false;
        };
        let Some((id, action)) = tail.split_once(':') else {
            return false;
        };
        return matches!(action, "generateContent" | "streamGenerateContent")
            && (allowed(id) || allowed(&format!("models/{id}")))
            && !provider
                .models
                .iter()
                .any(|m| m.local_only && m.id.trim_start_matches("models/") == id);
    }
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v.get("model")?.as_str().map(allowed))
        .unwrap_or(false)
}

async fn serve(mut socket: TcpStream, hub: Arc<Hub>, token: Arc<str>) {
    let Some(request) = tokio::time::timeout(Duration::from_secs(60), read_request(&mut socket))
        .await
        .ok()
        .flatten()
    else {
        return;
    };
    let mut parts = request.path.splitn(4, '/').skip(1);
    if parts.next() != Some(&*token) {
        return refuse(&mut socket, 403, "not allowed").await;
    }
    let name = parts.next().and_then(unhex);
    let rest = parts.next().unwrap_or_default();
    let found = name.and_then(|name| {
        let config = hub.config().ok()?;
        let provider = config.providers.get(&name)?.clone();
        Some((provider, name))
    });
    let Some((provider, name)) = found else {
        return refuse(&mut socket, 404, "that model service is not set up").await;
    };
    if !allowed_on_host(&provider, rest, &request.body) {
        return refuse(&mut socket, 403, "model not shared with this host").await;
    }
    let key = hub.key(&name, &provider).ok().flatten();
    let base = provider.base_url.trim_end_matches('/');
    let rest = version(base)
        .and_then(|version| rest.strip_prefix(version))
        .map_or_else(|| format!("/{rest}"), str::to_string);
    let url = format!("{base}{rest}");
    let Ok(client) = crate::transport::client(base) else {
        return refuse(&mut socket, 502, "cannot make a client").await;
    };
    let Ok(method) = request.method.parse::<reqwest::Method>() else {
        return refuse(&mut socket, 400, "bad method").await;
    };
    let mut upstream = client.request(method, url).body(request.body);
    for (header, value) in &request.headers {
        if matches!(
            header.as_str(),
            "host" | "content-length" | "connection" | "accept-encoding"
        ) || provider
            .headers
            .keys()
            .any(|own| own.eq_ignore_ascii_case(header))
        {
            continue;
        }
        let value = value.replace(PLACEHOLDER, key.as_deref().unwrap_or_default());
        upstream = upstream.header(header, value);
    }
    // Headers from the configuration may carry secrets: added here, not there.
    for (header, value) in &provider.headers {
        upstream = upstream.header(header, value);
    }
    let response = match upstream.send().await {
        Ok(response) => response,
        Err(error) => {
            let message = format!(
                "could not reach the model service from this computer: {}",
                util::describe_error(&error)
            );
            return refuse(&mut socket, 502, &message).await;
        }
    };
    let mut head = format!(
        "HTTP/1.1 {} Iris\r\nconnection: close\r\n",
        response.status().as_u16()
    );
    for name in [
        "content-type",
        "retry-after",
        "retry-after-ms",
        "x-should-retry",
    ] {
        if let Some(value) = response.headers().get(name).and_then(|v| v.to_str().ok()) {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
    }
    head.push_str("\r\n");
    if socket.write_all(head.as_bytes()).await.is_err() {
        return;
    }
    let mut stream = response.bytes_stream();
    let (mut reader, mut writer) = socket.split();
    let mut probe = [0u8; 1];
    loop {
        tokio::select! {
            // The host hung up: stop the request upstream too.
            _ = reader.read(&mut probe) => return,
            chunk = stream.next() => match chunk {
                Some(Ok(chunk)) => {
                    if writer.write_all(&chunk).await.is_err() {
                        return;
                    }
                }
                // Closing without an end tells the host the reply was cut.
                _ => break,
            },
        }
    }
    let _ = writer.shutdown().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recheck_models_before_forwarding() {
        let mut p = crate::config::Config::parse(
            r#"
[providers.p]
protocol="openai-responses"
base_url="https://example.test/v1"
[[providers.p.models]]
id="private"
local_only=true
[[providers.p.models]]
id="shared"
"#,
        )
        .unwrap()
        .providers
        .remove("p")
        .unwrap();
        assert!(allowed_on_host(
            &p,
            "v1/responses",
            br#"{"model":"shared"}"#
        ));
        assert!(!allowed_on_host(
            &p,
            "v1/responses",
            br#"{"model":"private"}"#
        ));
        assert!(!allowed_on_host(&p, "v1/responses", b"{}"));
        p.protocol = crate::message::Protocol::Gemini;
        assert!(allowed_on_host(
            &p,
            "v1/models/shared:streamGenerateContent?alt=sse",
            b"{}"
        ));
        assert!(!allowed_on_host(
            &p,
            "v1/models/private:generateContent",
            b"{}"
        ));
        p.models[1].local_only = true;
        assert!(!allowed_on_host(
            &p,
            "v1/models/shared:generateContent",
            b"{}"
        ));
    }

    #[test]
    fn names_survive_the_address() {
        assert_eq!(unhex(&hex("my service é")).unwrap(), "my service é");
        assert_eq!(unhex("zz"), None);
        assert_eq!(version("https://x.test/openai/v1/"), Some("v1"));
        assert_eq!(version("https://x.test/vault"), None);
    }
}
