//! Signing in with ChatGPT from the app: the browser does the asking, and its
//! answer comes back to a port on this computer.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

use crate::chatgpt::{self, Answer, Attempt, CALLBACK_PATH, CALLBACK_PORT};
use crate::config::{Auth, Config};
use crate::message::Protocol;

use super::discover::{self, Access};
use super::host::lock;
use super::hub::Hub;
use super::providers;

/// How long the browser may take.
const PATIENCE: Duration = Duration::from_secs(600);

/// The sign-in under way, and how the last one ended.
#[derive(Default)]
pub struct SignIn {
    /// Stops waiting for the browser.
    waiting: Option<CancellationToken>,
    error: Option<String>,
}

/// The service that is paid for by the plan, if it is set up.
fn service(config: &Config) -> Option<&String> {
    config
        .providers
        .iter()
        .find(|(_, provider)| provider.auth == Auth::Chatgpt)
        .map(|(name, _)| name)
}

/// What an interface shows of the sign-in.
pub fn state(hub: &Hub, config: &Config) -> Value {
    let status = hub.chatgpt.status();
    let sign_in = lock(&hub.sign_in);
    json!({
        "signed_in": status.signed_in,
        "email": status.email,
        "signing_in": sign_in.waiting.is_some(),
        "error": sign_in.error,
        "service": service(config),
        "usage_page": chatgpt::USAGE_PAGE,
    })
}

fn stop_waiting(hub: &Hub) {
    if let Some(waiting) = lock(&hub.sign_in).waiting.take() {
        waiting.cancel();
    }
}

/// Starts a sign-in. The answer names the page to open in the browser; there
/// is none when only the service was missing.
pub async fn sign_in(hub: &Arc<Hub>) -> Result<Value, String> {
    stop_waiting(hub);
    lock(&hub.sign_in).error = None;
    if hub.chatgpt.status().signed_in {
        let done = set_up(hub).await;
        lock(&hub.sign_in).error = done.err();
        hub.settings_changed();
        return Ok(json!({"url": null}));
    }
    // The listener is up before the browser is sent anywhere.
    let listener = match TcpListener::bind(("127.0.0.1", CALLBACK_PORT)).await {
        Ok(listener) => listener,
        Err(_) => TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(|error| format!("cannot wait for the sign-in: {error}"))?,
    };
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let attempt = hub.chatgpt.begin(port)?;
    let url = attempt.url.clone();
    let waiting = CancellationToken::new();
    lock(&hub.sign_in).waiting = Some(waiting.clone());
    hub.announce_settings();
    let hub = hub.clone();
    tokio::spawn(async move {
        let outcome = tokio::select! {
            _ = waiting.cancelled() => return,
            _ = hub.shutdown.cancelled() => return,
            _ = tokio::time::sleep(PATIENCE) => {
                Err("The sign-in was not finished in the browser. Try again.".to_string())
            }
            outcome = answer(&hub, &listener, port, attempt) => outcome,
        };
        // Stopped or replaced meanwhile: that one has the last word.
        if waiting.is_cancelled() {
            return;
        }
        {
            let mut sign_in = lock(&hub.sign_in);
            sign_in.waiting = None;
            sign_in.error = outcome.err();
        }
        hub.settings_changed();
    });
    Ok(json!({"url": url}))
}

pub fn cancel(hub: &Hub) {
    stop_waiting(hub);
    lock(&hub.sign_in).error = None;
    hub.announce_settings();
}

/// Signs out and takes the plan's models away. `revoked` is false if OpenAI
/// could not be told.
pub async fn sign_out(hub: &Arc<Hub>) -> Result<Value, String> {
    stop_waiting(hub);
    lock(&hub.sign_in).error = None;
    let revoked = hub.chatgpt.sign_out().await?;
    let config = Config::load(&hub.home.config_file())?;
    let plan: Vec<String> = config
        .providers
        .iter()
        .filter(|(_, provider)| provider.auth == Auth::Chatgpt)
        .map(|(name, _)| name.clone())
        .collect();
    for name in plan {
        providers::delete(hub, &name)?;
    }
    hub.settings_changed();
    Ok(json!({"revoked": revoked}))
}

/// Waits for the browser to come back, finishes the sign-in and tells the
/// browser how it went.
async fn answer(
    hub: &Arc<Hub>,
    listener: &TcpListener,
    port: u16,
    mut attempt: Attempt,
) -> Result<(), String> {
    let mut asked_again = false;
    loop {
        let (mut socket, _) = listener
            .accept()
            .await
            .map_err(|error| format!("cannot wait for the sign-in: {error}"))?;
        let path = tokio::time::timeout(Duration::from_secs(10), asked_path(&mut socket))
            .await
            .ok()
            .flatten();
        let query = path.as_deref().and_then(|path| {
            let (path, query) = path.split_once('?').unwrap_or((path, ""));
            (path == CALLBACK_PATH).then_some(query)
        });
        // Browsers also ask for an icon; anything else is not the answer.
        let Some(query) = query else {
            reply(&mut socket, 404, "Not found", "Nothing is here.").await;
            continue;
        };
        let outcome = match hub.chatgpt.finish(&attempt, query).await {
            Ok(Answer::SignedIn) => set_up(hub).await,
            Ok(Answer::NotOurs) => {
                let said = "Go back to the browser tab Iris opened.";
                reply(
                    &mut socket,
                    400,
                    "This is not the sign-in Iris is waiting for",
                    said,
                )
                .await;
                continue;
            }
            // Once: the browser goes straight back to OpenAI, this time as the
            // client it has just issued, and returns here with a code that is taken.
            Ok(Answer::AskAgain) if !asked_again => {
                asked_again = true;
                attempt = hub.chatgpt.begin(port)?;
                send_on(&mut socket, &attempt.url).await;
                continue;
            }
            Ok(Answer::AskAgain) => Err("ChatGPT did not accept the sign-in. Try again.".into()),
            Err(error) => Err(error),
        };
        match &outcome {
            Ok(()) => {
                let said = "Iris now uses your ChatGPT plan. You can close this tab.";
                reply(&mut socket, 200, "You're signed in", said).await;
            }
            Err(error) => reply(&mut socket, 400, "The sign-in did not finish", error).await,
        }
        return outcome;
    }
}

/// Sends the browser on to `url`.
async fn send_on(socket: &mut TcpStream, url: &str) {
    let response = format!(
        "HTTP/1.1 302 Iris\r\nlocation: {url}\r\ncontent-length: 0\r\ncache-control: no-store\r\nconnection: close\r\n\r\n"
    );
    let _ = socket.write_all(response.as_bytes()).await;
    let _ = socket.shutdown().await;
}

/// The path and query of a request, read from its first line.
async fn asked_path(socket: &mut TcpStream) -> Option<String> {
    let mut data = Vec::new();
    let mut buffer = [0u8; 4096];
    while !data.windows(4).any(|window| window == b"\r\n\r\n") {
        if data.len() > 64 * 1024 {
            return None;
        }
        let length = socket.read(&mut buffer).await.ok()?;
        if length == 0 {
            return None;
        }
        data.extend_from_slice(&buffer[..length]);
    }
    let head = String::from_utf8_lossy(&data);
    let mut first = head.lines().next()?.split(' ');
    (first.next()? == "GET").then(|| first.next().map(str::to_string))?
}

fn escaped(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

async fn reply(socket: &mut TcpStream, status: u16, title: &str, said: &str) {
    let page = format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><title>Iris</title>
<meta name="viewport" content="width=device-width, initial-scale=1"><style>
:root {{ color-scheme: light dark; }}
body {{ margin: 0; min-height: 100vh; display: grid; place-items: center; background: #faf9f5; color: #1f1e1d;
  font: 16px/1.5 -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif; }}
main {{ max-width: 420px; padding: 32px; text-align: center; }}
h1 {{ margin: 0 0 8px; font-size: 22px; font-weight: 600; }}
p {{ margin: 0; }}
@media (prefers-color-scheme: dark) {{ body {{ background: #262624; color: #f5f4ee; }} }}
</style></head><body><main><h1>{}</h1><p>{}</p></main></body></html>"#,
        escaped(title),
        escaped(said)
    );
    let response = format!(
        "HTTP/1.1 {status} Iris\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\ncache-control: no-store\r\nconnection: close\r\n\r\n{page}",
        page.len()
    );
    let _ = socket.write_all(response.as_bytes()).await;
    let _ = socket.shutdown().await;
}

/// The models the signed-in account may use with its plan.
pub async fn models(hub: &Hub, base_url: &str) -> Result<Vec<Value>, String> {
    let token = hub
        .chatgpt
        .access_token()
        .await
        .map_err(|error| error.message)?;
    let access = Access {
        protocol: Protocol::OpenaiResponses,
        key: Some(&token),
        headers: &BTreeMap::new(),
    };
    discover::models(&access, base_url).await
}

/// Adds the service with the plan's models, unless it is there already.
async fn set_up(hub: &Arc<Hub>) -> Result<(), String> {
    let config = Config::load(&hub.home.config_file())?;
    if service(&config).is_some() {
        return Ok(());
    }
    let base_url = chatgpt::api();
    let models = models(hub, &base_url).await.map_err(|error| {
        format!("You are signed in, but the models could not be listed: {error}")
    })?;
    if models.is_empty() {
        return Err("You are signed in, but ChatGPT offers this account no models.".into());
    }
    providers::add_plan(hub, &base_url, &models)
}
