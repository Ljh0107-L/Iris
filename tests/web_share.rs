//! End-to-end tests for Whole-Host Web Share:
//! - Auth gate, unauthenticated 401 asset isolation, HttpOnly cookie redemption, rate limiting
//! - WebSocket JSON-RPC bridge, Origin check, dangerous RPC blocking & settings sanitization
//! - Live presence broadcast, visitor sender attribution, and kernel-level `from_web` tool isolation
//! - Lock / Unlock, Rotate link, single-visitor Revoke (WS 1008), Stop
//! - `publish_command` URL mode and self-signed HTTPS TLS

mod support;

use std::time::Duration;

use iris::message::Protocol;
use serde_json::{Value, json};
use support::daemon::World;
use support::script::{call, reply, text};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

struct WsClient {
    stream: TcpStream,
    next_id: u64,
}

impl WsClient {
    async fn connect(port: u16, cookie: &str, origin: &str) -> Result<Self, String> {
        let mut stream = TcpStream::connect(("127.0.0.1", port))
            .await
            .map_err(|e| e.to_string())?;
        let req = format!(
            "GET /ws HTTP/1.1\r\n\
             Host: 127.0.0.1:{port}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             Sec-WebSocket-Version: 13\r\n\
             Origin: {origin}\r\n\
             Cookie: {cookie}\r\n\r\n"
        );
        stream
            .write_all(req.as_bytes())
            .await
            .map_err(|e| e.to_string())?;

        let mut buf = Vec::new();
        let mut chunk = [0u8; 1024];
        loop {
            let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut chunk))
                .await
                .map_err(|_| "ws handshake timeout".to_string())?
                .map_err(|e| e.to_string())?;
            if n == 0 {
                return Err("eof during handshake".into());
            }
            buf.extend_from_slice(&chunk[..n]);
            if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        let head = String::from_utf8_lossy(&buf);
        let status = head.lines().next().unwrap_or("");
        if !status.contains("101") {
            return Err(status.to_string());
        }
        Ok(WsClient { stream, next_id: 1 })
    }

    async fn send_text(&mut self, msg: &str) {
        let payload = msg.as_bytes();
        let mask = [0x12u8, 0x34, 0x56, 0x78];
        let mut frame = Vec::with_capacity(payload.len() + 14);
        frame.push(0x81); // FIN + text
        if payload.len() < 126 {
            frame.push(0x80 | (payload.len() as u8));
        } else {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        }
        frame.extend_from_slice(&mask);
        for (i, &b) in payload.iter().enumerate() {
            frame.push(b ^ mask[i % 4]);
        }
        self.stream.write_all(&frame).await.unwrap();
    }

    /// Reads one WebSocket frame: returns `Ok((opcode, payload))` or `Err("eof")` on disconnect.
    async fn read_frame(&mut self) -> Result<(u8, Vec<u8>), String> {
        let mut header = [0u8; 2];
        tokio::time::timeout(Duration::from_secs(5), self.stream.read_exact(&mut header))
            .await
            .map_err(|_| "frame timeout".to_string())?
            .map_err(|e| e.to_string())?;
        let opcode = header[0] & 0x0F;
        let len_code = (header[1] & 0x7F) as u64;
        let len = match len_code {
            0..=125 => len_code as usize,
            126 => {
                let mut b = [0u8; 2];
                self.stream
                    .read_exact(&mut b)
                    .await
                    .map_err(|e| e.to_string())?;
                u16::from_be_bytes(b) as usize
            }
            127 => {
                let mut b = [0u8; 8];
                self.stream
                    .read_exact(&mut b)
                    .await
                    .map_err(|e| e.to_string())?;
                u64::from_be_bytes(b) as usize
            }
            _ => unreachable!(),
        };
        let mut payload = vec![0u8; len];
        if len > 0 {
            self.stream
                .read_exact(&mut payload)
                .await
                .map_err(|e| e.to_string())?;
        }
        Ok((opcode, payload))
    }

    /// Sends one JSON-RPC call and waits for its matching response (ignoring events).
    async fn rpc(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let req = json!({"id": id, "method": method, "params": params});
        self.send_text(&req.to_string()).await;
        loop {
            let (opcode, data) = self.read_frame().await.expect("ws frame for rpc");
            if opcode == 0x1 {
                let v: Value = serde_json::from_slice(&data).unwrap();
                if v["id"] == id {
                    return v;
                }
            }
        }
    }
}

fn extract_token(share_url: &str) -> String {
    share_url
        .split("#token=")
        .nth(1)
        .expect("share url contains #token=")
        .to_string()
}

fn extract_cookie(resp: &reqwest::Response) -> String {
    let header = resp
        .headers()
        .get("set-cookie")
        .expect("set-cookie header")
        .to_str()
        .unwrap();
    assert!(
        header.contains("HttpOnly"),
        "cookie must be HttpOnly: {header}"
    );
    assert!(
        header.contains("SameSite=Lax"),
        "cookie must be SameSite=Lax: {header}"
    );
    header.split(';').next().unwrap().to_string()
}

async fn post_redeem(
    http: &reqwest::Client,
    origin: &str,
    token: &str,
    name: &str,
) -> reqwest::Response {
    http.post(format!("{origin}/api/auth/redeem"))
        .header("content-type", "application/json")
        .header("x-iris-web", "1")
        .header("origin", origin)
        .body(json!({"token": token, "name": name}).to_string())
        .send()
        .await
        .unwrap()
}

async fn resp_json(resp: reqwest::Response) -> Value {
    let text = resp.text().await.unwrap();
    serde_json::from_str(&text).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn web_share_auth_isolation_presence_and_revocation() {
    let world = World::new(Protocol::Anthropic).await;
    // Plant a minimal web bundle inside the daemon's data/web folder.
    let web_dir = world.temp.path().join("data/web");
    std::fs::create_dir_all(web_dir.join("assets")).unwrap();
    std::fs::write(
        web_dir.join("index.html"),
        "<!doctype html><div id=app>OK</div>",
    )
    .unwrap();
    std::fs::write(web_dir.join("assets/app.js"), "console.log('iris');").unwrap();

    let mut owner = world.client().await;
    let session = owner
        .call("sessions.create", json!({"cwd": world.project()}))
        .await;
    let session_id = session["id"].as_str().unwrap().to_string();
    owner.call("session.open", json!({"id": session_id})).await;
    owner.drop_pending();

    // Start Web Share on an ephemeral port.
    let started = owner
        .call("share.start", json!({"mode": "addr", "port": "0"}))
        .await;
    assert_eq!(started["active"], true);
    let port = started["port"].as_u64().unwrap() as u16;
    let token = extract_token(started["url"].as_str().unwrap());
    let origin = format!("http://127.0.0.1:{port}");
    let http = reqwest::Client::new();

    // Unauthenticated `/` returns Gate HTML (not the SPA), and `/assets/*` & `/ws` return 401.
    let gate = http.get(format!("{origin}/")).send().await.unwrap();
    assert_eq!(gate.status(), 200);
    let gate_body = gate.text().await.unwrap();
    assert!(gate_body.contains("/api/auth/redeem"));
    assert!(!gate_body.contains("<div id=app>OK</div>"));

    let asset_unauth = http
        .get(format!("{origin}/assets/app.js"))
        .send()
        .await
        .unwrap();
    assert_eq!(asset_unauth.status(), 401);

    let ws_unauth = WsClient::connect(port, "", &origin).await;
    assert!(ws_unauth.is_err());

    // Redeem invite as Alice -> HttpOnly cookie; SPA & assets now unlock.
    let redeem = post_redeem(&http, &origin, &token, "Alice").await;
    assert_eq!(redeem.status(), 200);
    let alice_cookie = extract_cookie(&redeem);

    let app_resp = http
        .get(format!("{origin}/"))
        .header("cookie", &alice_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(app_resp.status(), 200);
    assert!(
        app_resp
            .text()
            .await
            .unwrap()
            .contains("<div id=app>OK</div>")
    );

    let asset_ok = http
        .get(format!("{origin}/assets/app.js"))
        .header("cookie", &alice_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(asset_ok.status(), 200);

    // Cross-origin WebSocket upgrade must be refused (403).
    let cross = WsClient::connect(port, &alice_cookie, "https://evil.example.com").await;
    assert!(cross.is_err());

    // Same-origin WebSocket succeeds.
    let mut alice_ws = WsClient::connect(port, &alice_cookie, &origin)
        .await
        .expect("alice ws connects");
    let hello = alice_ws.rpc("hello", json!({"protocol": 1})).await;
    assert!(hello["result"]["version"].is_string());

    // Settings are sanitized (no base_url / key_source), and sensitive RPCs are blocked.
    let settings = alice_ws.rpc("settings.get", json!({})).await;
    let providers = settings["result"]["providers"].as_array().unwrap();
    assert!(!providers.is_empty());
    assert!(providers[0].get("base_url").is_none());
    assert!(providers[0].get("key_source").is_none());

    for forbidden in ["providers.save", "hosts.list", "share.status", "shutdown"] {
        let res = alice_ws.rpc(forbidden, json!({})).await;
        assert!(
            res["error"]["message"].is_string(),
            "expected `{forbidden}` to be rejected for web visitors: {res}"
        );
    }

    // Presence update from Alice reaches owner client.
    alice_ws
        .rpc(
            "presence.update",
            json!({"session_id": session_id, "view": "session", "typing": true}),
        )
        .await;
    let presence = owner.call("presence.get", json!({})).await;
    let online = presence["online"].as_array().unwrap();
    assert!(online.iter().any(|e| {
        e["name"] == "Alice" && e["session_id"] == session_id && e["typing_session"] == session_id
    }));

    // Web visitor turn: Agent calling `share_status` must be blocked by kernel `from_web` guard,
    // and the user entry must carry `sender: "Alice"`.
    world
        .server
        .push(reply(vec![call("share_status", json!({}))]));
    world.server.push(reply(vec![text("Blocked as expected.")]));
    let sent = alice_ws
        .rpc(
            "session.send",
            json!({"id": session_id, "text": "check share status"}),
        )
        .await;
    assert!(sent["error"].is_null());

    // Wait for the turn to settle and verify tool error + sender tag in history.
    let mut snapshot = Value::Null;
    for _ in 0..200 {
        let live = owner.call("session.open", json!({"id": session_id})).await["live"].clone();
        if live["running"] == false
            && live["entries"]
                .as_array()
                .is_some_and(|e| e.iter().any(|r| r["entry"]["role"] == "tool_result"))
        {
            snapshot = live;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let entries = snapshot["entries"].as_array().unwrap();
    let user_entry = entries
        .iter()
        .find(|r| r["entry"]["role"] == "user")
        .expect("user entry recorded");
    assert_eq!(user_entry["entry"]["sender"], "Alice");
    let tool_res = entries
        .iter()
        .find(|r| r["entry"]["role"] == "tool_result")
        .expect("tool result recorded");
    assert_eq!(tool_res["entry"]["is_error"], true);

    // Owner turn: Agent calling `share_manage(lock)` succeeds and locks the share link!
    world
        .server
        .push(reply(vec![call("share_manage", json!({"action": "lock"}))]));
    world.server.push(reply(vec![text("Locked.")]));
    owner
        .call(
            "session.send",
            json!({"id": session_id, "text": "lock the share link"}),
        )
        .await;
    for _ in 0..200 {
        let st = owner.call("share.status", json!({})).await;
        if st["locked"] == true {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(owner.call("share.status", json!({})).await["locked"], true);

    // While locked, Bob cannot join, but Alice's WebSocket stays alive.
    let bob_blocked = post_redeem(&http, &origin, &token, "Bob").await;
    assert_eq!(bob_blocked.status(), 403);
    assert!(alice_ws.rpc("hello", json!({"protocol": 1})).await["result"].is_object());

    // Unlock -> Bob joins -> Rotate token invalidates old link but keeps both connected.
    owner.call("share.lock", json!({"locked": false})).await;
    let bob_redeem = post_redeem(&http, &origin, &token, "Bob").await;
    assert_eq!(bob_redeem.status(), 200);
    let bob_cookie = extract_cookie(&bob_redeem);
    let bob_id = resp_json(bob_redeem).await["visitor"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let mut bob_ws = WsClient::connect(port, &bob_cookie, &origin)
        .await
        .expect("bob ws connects");

    let rotated = owner.call("share.rotate", json!({})).await;
    let new_token = extract_token(rotated["url"].as_str().unwrap());
    assert_ne!(new_token, token);
    let stale = post_redeem(&http, &origin, &token, "Charlie").await;
    assert_eq!(stale.status(), 401);

    // Revoking Bob kicks Bob's WebSocket with 1008 while leaving Alice connected.
    owner
        .call("share.revoke", json!({"visitor_id": bob_id}))
        .await;
    let mut saw_1008 = false;
    for _ in 0..10 {
        match bob_ws.read_frame().await {
            Ok((0x8, data)) => {
                let code = if data.len() >= 2 {
                    u16::from_be_bytes([data[0], data[1]])
                } else {
                    0
                };
                saw_1008 = code == 1008;
                break;
            }
            Ok(_) => continue,
            Err(_) => break,
        }
    }
    assert!(saw_1008, "revoked visitor should receive WS close 1008");
    let bob_status = resp_json(
        http.get(format!("{origin}/api/auth/status"))
            .header("cookie", &bob_cookie)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(bob_status["authenticated"], false);
    assert!(alice_ws.rpc("hello", json!({"protocol": 1})).await["result"].is_object());

    // Stopping share closes the listener.
    let stopped = owner.call("share.stop", json!({})).await;
    assert_eq!(stopped["active"], false);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(http.get(format!("{origin}/")).send().await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn web_share_publish_command_and_rate_limit() {
    let world = World::new(Protocol::Anthropic).await;
    let mut owner = world.client().await;

    let started = owner
        .call(
            "share.start",
            json!({
                "mode": "url",
                "url_kind": "command",
                "port": "0",
                "publish_command": "echo 'Ready at https://demo.example.com/p/{port}'"
            }),
        )
        .await;
    assert_eq!(started["active"], true);
    let port = started["port"].as_u64().unwrap() as u16;
    assert_eq!(
        started["base_url"],
        format!("https://demo.example.com/p/{port}")
    );
    assert!(
        started["url"]
            .as_str()
            .unwrap()
            .starts_with(&format!("https://demo.example.com/p/{port}/#token="))
    );

    // Dual-stack listener serves both IPv4 (`127.0.0.1`) and IPv6 (`[::1]`), even in URL mode.
    let http = reqwest::Client::new();
    let v6 = http
        .get(format!("http://[::1]:{port}/api/auth/status"))
        .send()
        .await;
    if let Ok(resp) = v6 {
        assert_eq!(resp.status(), 200);
    }

    // 5 bad redemption attempts -> 401; 6th attempt triggers 429 IP lockout.
    let origin = format!("http://127.0.0.1:{port}");
    for _ in 0..5 {
        let r = post_redeem(&http, &origin, "wrong-token", "Mallory").await;
        assert_eq!(r.status(), 401);
    }
    let locked = post_redeem(&http, &origin, "wrong-token", "Mallory").await;
    assert_eq!(locked.status(), 429);

    owner.call("share.stop", json!({})).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn web_share_self_signed_https() {
    if std::process::Command::new("openssl")
        .arg("version")
        .output()
        .is_err()
    {
        return;
    }
    let world = World::new(Protocol::Anthropic).await;
    let mut owner = world.client().await;

    let started = owner
        .call(
            "share.start",
            json!({"mode": "addr", "port": "0", "https": true}),
        )
        .await;
    assert_eq!(started["active"], true);
    assert_eq!(started["https"], true);
    let port = started["port"].as_u64().unwrap() as u16;
    assert!(
        started["base_url"]
            .as_str()
            .unwrap()
            .starts_with("https://")
    );

    let http = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .build()
        .unwrap();
    let resp = http
        .get(format!("https://127.0.0.1:{port}/api/auth/status"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body = resp_json(resp).await;
    assert_eq!(body["authenticated"], false);

    owner.call("share.stop", json!({})).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn web_share_http_file_upload_and_streaming_download() {
    let world = World::new(Protocol::Anthropic).await;
    let mut owner = world.client().await;
    let session = owner
        .call("sessions.create", json!({"cwd": world.project()}))
        .await;
    let session_id = session["id"].as_str().unwrap().to_string();

    // Plant a project file to download inline & as attachment.
    let proj_file = world.path("project/report.html");
    std::fs::write(&proj_file, "<h1>Hello Web</h1>").unwrap();

    let started = owner
        .call("share.start", json!({"mode": "addr", "port": "0"}))
        .await;
    let port = started["port"].as_u64().unwrap() as u16;
    let token = extract_token(started["url"].as_str().unwrap());
    let origin = format!("http://127.0.0.1:{port}");
    let http = reqwest::Client::new();

    // 1. Unauthenticated upload/download are rejected with 401.
    let unauth_up = http
        .post(format!(
            "{origin}/api/files/upload?session={session_id}&name=a.bin"
        ))
        .header("x-iris-web", "1")
        .body(vec![1u8, 2, 3])
        .send()
        .await
        .unwrap();
    assert_eq!(unauth_up.status(), 401);

    let unauth_dl = http
        .get(format!(
            "{origin}/api/files/download?session={session_id}&path=report.html"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth_dl.status(), 401);

    // Redeem invite as Alice.
    let redeem = post_redeem(&http, &origin, &token, "Alice").await;
    assert_eq!(redeem.status(), 200);
    let cookie = extract_cookie(&redeem);

    // 2. Upload without X-Iris-Web: 1 or cross-origin is refused with 403.
    let missing_hdr = http
        .post(format!(
            "{origin}/api/files/upload?session={session_id}&name=a.bin"
        ))
        .header("cookie", &cookie)
        .header("origin", &origin)
        .body(vec![1u8, 2, 3])
        .send()
        .await
        .unwrap();
    assert_eq!(missing_hdr.status(), 403);

    let cross_origin = http
        .post(format!(
            "{origin}/api/files/upload?session={session_id}&name=a.bin"
        ))
        .header("cookie", &cookie)
        .header("x-iris-web", "1")
        .header("origin", "https://evil.example.com")
        .body(vec![1u8, 2, 3])
        .send()
        .await
        .unwrap();
    assert_eq!(cross_origin.status(), 403);

    // 3. Valid binary upload (including traversal characters in name -> sanitized).
    let payload: Vec<u8> = (0..128_000).map(|i| (i % 251) as u8).collect();
    let up = http
        .post(format!(
            "{origin}/api/files/upload?session={session_id}&name=..%2F..%2Fsample.bin"
        ))
        .header("cookie", &cookie)
        .header("x-iris-web", "1")
        .header("origin", &origin)
        .body(payload.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(up.status(), 200);
    let uploaded = resp_json(up).await;
    let uploaded_path = uploaded["path"].as_str().unwrap();
    assert_eq!(uploaded["name"], "sample.bin");
    assert_eq!(uploaded["size"], payload.len());
    assert!(uploaded_path.contains("/uploads/"));
    assert_eq!(std::fs::read(uploaded_path).unwrap(), payload);

    // 4. Streaming download of the uploaded file returns exact bytes + attachment disposition.
    let dl_up = http
        .get(format!(
            "{origin}/api/files/download?session={session_id}&path={}",
            uploaded_path.replace('/', "%2F")
        ))
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(dl_up.status(), 200);
    let disp = dl_up
        .headers()
        .get("content-disposition")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(disp.starts_with("attachment;"), "{disp}");
    assert_eq!(dl_up.bytes().await.unwrap().as_ref(), payload.as_slice());

    // 5. Inline preview of project HTML returns inline disposition + sandbox CSP + right MIME.
    let dl_inline = http
        .get(format!(
            "{origin}/api/files/download?session={session_id}&path=report.html&inline=1"
        ))
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(dl_inline.status(), 200);
    assert!(
        dl_inline
            .headers()
            .get("content-type")
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("text/html")
    );
    assert!(
        dl_inline
            .headers()
            .get("content-disposition")
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("inline;")
    );
    assert_eq!(
        dl_inline
            .headers()
            .get("content-security-policy")
            .unwrap()
            .to_str()
            .unwrap(),
        "sandbox"
    );
    assert_eq!(dl_inline.text().await.unwrap(), "<h1>Hello Web</h1>");

    // 6. Path traversal outside session workspace/uploads/outputs is rejected with 403.
    let share_json = world.path("data/share.json");
    let escape = http
        .get(format!(
            "{origin}/api/files/download?session={session_id}&path={}",
            share_json.display().to_string().replace('/', "%2F")
        ))
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(escape.status(), 403);

    owner.call("share.stop", json!({})).await;
}
