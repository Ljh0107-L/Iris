//! Built-in HTTP/1.1 (+ optional TLS) static file server, invite-token gate,
//! and RFC 6455 WebSocket bridge into `Hub` / `methods::handle`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_rustls::TlsAcceptor;
use tokio_util::sync::CancellationToken;

use super::hub::Hub;
use super::methods;
use super::share::{base64_std, host_label, sha1};

const COOKIE_NAME: &str = "iris_share";
const MAX_HEADER_BYTES: usize = 32 * 1024;
const MAX_BODY_BYTES: usize = 64 * 1024;
const MAX_WEB_UPLOAD_BYTES: usize = 50 * 1024 * 1024;
const MAX_WS_FRAME: usize = 16 * 1024 * 1024;
const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

/// Client id base for WebSocket visitors: disjoint from Unix-socket client ids (1, 2, …)
/// while staying well below JavaScript's `Number.MAX_SAFE_INTEGER` (2^53 - 1) so
/// frontend JSON parsing preserves distinct `client_id` keys.
pub(crate) const WEB_CLIENT_BASE: u64 = 1 << 32;
static NEXT_WEB_CLIENT: AtomicU64 = AtomicU64::new(WEB_CLIENT_BASE);

/// Spawns the accept loop until `stop` is cancelled.
pub fn spawn_server(
    hub: Arc<Hub>,
    listener: TcpListener,
    tls: Option<TlsAcceptor>,
    stop: CancellationToken,
) {
    tokio::spawn(async move {
        loop {
            let accepted = tokio::select! {
                _ = stop.cancelled() => break,
                res = listener.accept() => res,
            };
            let Ok((stream, addr)) = accepted else {
                continue;
            };
            let peer_ip = addr.ip().to_canonical().to_string();
            let hub = hub.clone();
            let tls = tls.clone();
            let stop = stop.clone();
            tokio::spawn(async move {
                match tls {
                    Some(acceptor) => {
                        let Ok(Ok(tls_stream)) =
                            tokio::time::timeout(Duration::from_secs(10), acceptor.accept(stream))
                                .await
                        else {
                            return;
                        };
                        handle_conn(tls_stream, peer_ip, true, hub, stop).await;
                    }
                    None => {
                        handle_conn(stream, peer_ip, false, hub, stop).await;
                    }
                }
            });
        }
    });
}

struct HttpHead {
    method: String,
    path: String,
    query: String,
    headers: HashMap<String, String>,
    leftover: Vec<u8>,
}

async fn read_http_head<S: AsyncRead + Unpin>(stream: &mut S) -> Option<HttpHead> {
    let mut data = Vec::with_capacity(2048);
    let mut buf = [0u8; 4096];
    let head_end = loop {
        if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        if data.len() > MAX_HEADER_BYTES {
            return None;
        }
        let n = stream.read(&mut buf).await.ok()?;
        if n == 0 {
            return None;
        }
        data.extend_from_slice(&buf[..n]);
    };
    let head = String::from_utf8(data[..head_end].to_vec()).ok()?;
    let mut lines = head.split("\r\n");
    let first = lines.next()?;
    let mut parts = first.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target, String::new()),
    };

    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().to_string();
            headers
                .entry(key)
                .and_modify(|existing: &mut String| {
                    existing.push_str("; ");
                    existing.push_str(&val);
                })
                .or_insert(val);
        }
    }

    let leftover = data[head_end + 4..].to_vec();
    Some(HttpHead {
        method,
        path,
        query,
        headers,
        leftover,
    })
}

async fn read_small_body<S: AsyncRead + Unpin>(
    stream: &mut S,
    headers: &HashMap<String, String>,
    mut body: Vec<u8>,
) -> Option<Vec<u8>> {
    let content_len: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if content_len > MAX_BODY_BYTES {
        return None;
    }
    let mut buf = [0u8; 4096];
    while body.len() < content_len {
        let n = stream.read(&mut buf).await.ok()?;
        if n == 0 {
            return None;
        }
        body.extend_from_slice(&buf[..n]);
    }
    body.truncate(content_len);
    Some(body)
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn query_param(query: &str, key: &str) -> Option<String> {
    for part in query.split('&') {
        if part.is_empty() {
            continue;
        }
        let (k, v) = part.split_once('=').unwrap_or((part, ""));
        if percent_decode(k) == key {
            return Some(percent_decode(v));
        }
    }
    None
}

fn percent_encode_filename(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for &b in name.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn sanitize_upload_name(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or(raw);
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c == '/' || c == '\\' || c == '\0' || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .take(120)
        .collect();
    let trimmed = cleaned.trim();
    match trimmed {
        "" | "." | ".." => "file".to_string(),
        _ => trimmed.to_string(),
    }
}

fn ascii_filename(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| {
            if c.is_ascii() && !c.is_control() && c != '"' && c != '\\' && c != ';' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if s.is_empty() { "file".into() } else { s }
}

async fn write_response<S: AsyncWrite + Unpin>(
    stream: &mut S,
    status: u16,
    reason: &str,
    content_type: &str,
    extra_headers: &[(&str, String)],
    body: &[u8],
) {
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nx-content-type-options: nosniff\r\nreferrer-policy: no-referrer\r\nconnection: close\r\n",
        body.len()
    );
    for (k, v) in extra_headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes()).await;
    if !body.is_empty() {
        let _ = stream.write_all(body).await;
    }
    let _ = stream.flush().await;
}

fn cookie_value(headers: &HashMap<String, String>, name: &str) -> Option<String> {
    let raw = headers.get("cookie")?;
    for part in raw.split(';') {
        if let Some((k, v)) = part.trim().split_once('=')
            && k.trim() == name
        {
            return Some(v.trim().to_string());
        }
    }
    None
}

fn is_trusted_proxy_ip(peer_ip: &str) -> bool {
    let Ok(addr) = peer_ip.parse::<std::net::IpAddr>() else {
        return false;
    };
    match addr {
        std::net::IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        std::net::IpAddr::V6(v6) => {
            v6.is_loopback()
                || (v6.segments()[0] & 0xfe00) == 0xfc00
                || (v6.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

fn client_ip(headers: &HashMap<String, String>, peer_ip: &str) -> String {
    if is_trusted_proxy_ip(peer_ip) {
        if let Some(fwd) = headers.get("x-forwarded-for")
            && let Some(first) = fwd.split(',').next().map(str::trim)
            && !first.is_empty()
        {
            return first.to_string();
        }
        if let Some(real) = headers.get("x-real-ip").map(|v| v.trim())
            && !real.is_empty()
        {
            return real.to_string();
        }
    }
    peer_ip.to_string()
}

fn is_https_request(headers: &HashMap<String, String>, tls: bool) -> bool {
    if tls {
        return true;
    }
    headers.get("x-forwarded-proto").is_some_and(|v| {
        v.split(',')
            .next()
            .unwrap_or("")
            .trim()
            .eq_ignore_ascii_case("https")
    })
}

/// Validates request `Origin` matches `Host` / `X-Forwarded-Host` or the active share `base_url`
/// (CSWSH defense, including behind reverse proxies that rewrite `Host`).
fn origin_allowed_with_base(headers: &HashMap<String, String>, base_url: Option<&str>) -> bool {
    let Some(origin) = headers.get("origin") else {
        return true;
    };
    let Ok(parsed) = reqwest::Url::parse(origin) else {
        return false;
    };
    let Some(origin_host) = parsed.host_str() else {
        return false;
    };
    let origin_authority = match parsed.port() {
        Some(port) => format!("{origin_host}:{port}"),
        None => origin_host.to_string(),
    };
    let origin_lower = origin_authority.to_ascii_lowercase();
    let origin_host_lower = origin_host.to_ascii_lowercase();
    let expected = headers
        .get("x-forwarded-host")
        .or_else(|| headers.get("host"))
        .map(|v| {
            v.split(',')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        })
        .unwrap_or_default();
    if !expected.is_empty() {
        let expected_host = expected
            .split(':')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        if origin_lower == expected || origin_host_lower == expected_host {
            return true;
        }
    }
    if let Some(base) = base_url
        && let Ok(parsed_base) = reqwest::Url::parse(base)
        && let Some(base_host) = parsed_base.host_str()
        && origin_host_lower == base_host.to_ascii_lowercase()
    {
        return true;
    }
    false
}

#[cfg(test)]
fn origin_allowed(headers: &HashMap<String, String>) -> bool {
    origin_allowed_with_base(headers, None)
}

async fn handle_conn<S: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
    mut stream: S,
    peer_ip: String,
    tls: bool,
    hub: Arc<Hub>,
    stop: CancellationToken,
) {
    let Ok(Some(req)) =
        tokio::time::timeout(Duration::from_secs(15), read_http_head(&mut stream)).await
    else {
        return;
    };

    let cookie = cookie_value(&req.headers, COOKIE_NAME);
    let authed = cookie
        .as_deref()
        .and_then(|c| hub.share.authenticate_cookie(c));

    // Auth API routes
    if req.path == "/api/auth/status" && req.method == "GET" {
        let payload = json!({
            "authenticated": authed.is_some(),
            "host_label": host_label(),
            "visitor": authed.as_ref().map(|v| json!({"id": v.id, "name": v.name})),
        });
        let body = serde_json::to_vec(&payload).unwrap_or_default();
        write_response(
            &mut stream,
            200,
            "OK",
            "application/json",
            &[("cache-control", "no-store".into())],
            &body,
        )
        .await;
        return;
    }

    if req.path == "/api/auth/redeem" && req.method == "POST" {
        let base_url = hub.share.active_base_url();
        if req.headers.get("x-iris-web").map(String::as_str) != Some("1")
            || !origin_allowed_with_base(&req.headers, base_url.as_deref())
        {
            write_response(
                &mut stream,
                403,
                "Forbidden",
                "application/json",
                &[],
                br#"{"error":"forbidden"}"#,
            )
            .await;
            return;
        }
        let Ok(Some(body)) = tokio::time::timeout(
            Duration::from_secs(15),
            read_small_body(&mut stream, &req.headers, req.leftover),
        )
        .await
        else {
            write_response(
                &mut stream,
                400,
                "Bad Request",
                "application/json",
                &[],
                br#"{"error":"invalid body"}"#,
            )
            .await;
            return;
        };
        let Ok(parsed) = serde_json::from_slice::<Value>(&body) else {
            write_response(
                &mut stream,
                400,
                "Bad Request",
                "application/json",
                &[],
                br#"{"error":"invalid JSON"}"#,
            )
            .await;
            return;
        };
        let token = parsed["token"].as_str().unwrap_or("");
        let name = parsed["name"].as_str().unwrap_or("");
        let ip = client_ip(&req.headers, &peer_ip);
        match hub.share.redeem_invite(&hub, &ip, token, name) {
            Ok((visitor, cookie_token, server_https)) => {
                let secure = server_https || is_https_request(&req.headers, tls);
                let mut set_cookie = format!(
                    "{COOKIE_NAME}={cookie_token}; Path=/; HttpOnly; SameSite=Lax; Max-Age=2592000"
                );
                if secure {
                    set_cookie.push_str("; Secure");
                }
                let body = serde_json::to_vec(&json!({
                    "ok": true,
                    "visitor": {"id": visitor.id, "name": visitor.name},
                }))
                .unwrap_or_default();
                write_response(
                    &mut stream,
                    200,
                    "OK",
                    "application/json",
                    &[
                        ("set-cookie", set_cookie),
                        ("cache-control", "no-store".into()),
                    ],
                    &body,
                )
                .await;
            }
            Err((code, msg)) => {
                let reason = match code {
                    401 => "Unauthorized",
                    403 => "Forbidden",
                    429 => "Too Many Requests",
                    _ => "Error",
                };
                let body = serde_json::to_vec(&json!({"error": msg})).unwrap_or_default();
                write_response(
                    &mut stream,
                    code,
                    reason,
                    "application/json",
                    &[("cache-control", "no-store".into())],
                    &body,
                )
                .await;
            }
        }
        return;
    }

    if req.path == "/api/auth/logout" && req.method == "POST" {
        let base_url = hub.share.active_base_url();
        if req.headers.get("x-iris-web").map(String::as_str) != Some("1")
            || !origin_allowed_with_base(&req.headers, base_url.as_deref())
        {
            write_response(
                &mut stream,
                403,
                "Forbidden",
                "application/json",
                &[],
                br#"{"error":"forbidden"}"#,
            )
            .await;
            return;
        }
        if let Some(c) = cookie {
            hub.share.logout_cookie(&hub, &c);
        }
        write_response(
            &mut stream,
            200,
            "OK",
            "application/json",
            &[
                (
                    "set-cookie",
                    format!("{COOKIE_NAME}=; Path=/; Max-Age=0; HttpOnly; SameSite=Lax"),
                ),
                ("cache-control", "no-store".into()),
            ],
            br#"{"ok":true}"#,
        )
        .await;
        return;
    }

    // WebSocket bridge (/ws)
    if req.path == "/ws" {
        let Some(visitor) = authed else {
            write_response(
                &mut stream,
                401,
                "Unauthorized",
                "application/json",
                &[],
                br#"{"error":"unauthorized"}"#,
            )
            .await;
            return;
        };
        let base_url = hub.share.active_base_url();
        if !origin_allowed_with_base(&req.headers, base_url.as_deref()) {
            write_response(
                &mut stream,
                403,
                "Forbidden",
                "application/json",
                &[],
                br#"{"error":"origin mismatch"}"#,
            )
            .await;
            return;
        }
        let Some(key) = req.headers.get("sec-websocket-key") else {
            write_response(
                &mut stream,
                400,
                "Bad Request",
                "text/plain",
                &[],
                b"missing Sec-WebSocket-Key",
            )
            .await;
            return;
        };
        let accept = base64_std(&sha1(format!("{key}{WS_GUID}").as_bytes()));
        let resp = format!(
            "HTTP/1.1 101 Switching Protocols\r\nupgrade: websocket\r\nconnection: Upgrade\r\nsec-websocket-accept: {accept}\r\n\r\n"
        );
        serve_ws(stream, &resp, hub, visitor, stop).await;
        return;
    }

    // Unauthenticated requests never see app assets — only the minimal Gate HTML on `/`.
    let Some(_visitor) = authed else {
        if req.method == "GET" && (req.path == "/" || req.path == "/index.html") {
            let html = gate_html(&host_label());
            write_response(
                &mut stream,
                200,
                "OK",
                "text/html; charset=utf-8",
                &[("cache-control", "no-store".into())],
                html.as_bytes(),
            )
            .await;
        } else {
            write_response(
                &mut stream,
                401,
                "Unauthorized",
                "text/plain",
                &[("cache-control", "no-store".into())],
                b"unauthorized",
            )
            .await;
        }
        return;
    };

    // Authenticated binary file upload (`POST /api/files/upload?session=<id>&name=<name>`)
    if req.path == "/api/files/upload" && req.method == "POST" {
        handle_file_upload(&mut stream, &hub, &req).await;
        return;
    }

    // Authenticated streaming file download / inline preview (`GET /api/files/download?session=<id>&path=<path>[&inline=1]`)
    if req.path == "/api/files/download" && (req.method == "GET" || req.method == "HEAD") {
        handle_file_download(&mut stream, &hub, &req, req.method == "HEAD").await;
        return;
    }

    if req.method != "GET" && req.method != "HEAD" {
        write_response(
            &mut stream,
            405,
            "Method Not Allowed",
            "text/plain",
            &[],
            b"method not allowed",
        )
        .await;
        return;
    }

    serve_static(&mut stream, &hub, &req.path, req.method == "HEAD").await;
}

async fn handle_file_upload<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    hub: &Arc<Hub>,
    req: &HttpHead,
) {
    let base_url = hub.share.active_base_url();
    if req.headers.get("x-iris-web").map(String::as_str) != Some("1")
        || !origin_allowed_with_base(&req.headers, base_url.as_deref())
    {
        write_response(
            stream,
            403,
            "Forbidden",
            "application/json",
            &[],
            br#"{"error":"forbidden"}"#,
        )
        .await;
        return;
    }
    let Some(session_id) = query_param(&req.query, "session").filter(|s| !s.is_empty()) else {
        write_response(
            stream,
            400,
            "Bad Request",
            "application/json",
            &[],
            br#"{"error":"missing session parameter"}"#,
        )
        .await;
        return;
    };
    if !session_id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        write_response(
            stream,
            400,
            "Bad Request",
            "application/json",
            &[],
            br#"{"error":"invalid session id"}"#,
        )
        .await;
        return;
    }
    let Ok(host) = hub.host(&session_id) else {
        write_response(
            stream,
            404,
            "Not Found",
            "application/json",
            &[],
            br#"{"error":"session not found"}"#,
        )
        .await;
        return;
    };
    let Some(content_len) = req
        .headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
    else {
        write_response(
            stream,
            411,
            "Length Required",
            "application/json",
            &[],
            br#"{"error":"missing content-length"}"#,
        )
        .await;
        return;
    };
    if content_len > MAX_WEB_UPLOAD_BYTES {
        write_response(
            stream,
            413,
            "Payload Too Large",
            "application/json",
            &[],
            br#"{"error":"file exceeds the 50 MB upload limit"}"#,
        )
        .await;
        return;
    }
    let name = sanitize_upload_name(query_param(&req.query, "name").as_deref().unwrap_or("file"));
    let folder = hub
        .home
        .sessions()
        .join(&host.id)
        .join("uploads")
        .join(crate::util::new_id());
    if let Err(error) = crate::home::create_private_dir(&folder) {
        let body = serde_json::to_vec(&json!({"error": error.to_string()})).unwrap_or_default();
        write_response(
            stream,
            500,
            "Internal Server Error",
            "application/json",
            &[],
            &body,
        )
        .await;
        return;
    }
    let target = folder.join(&name);
    let mut file = match tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&target)
        .await
    {
        Ok(f) => f,
        Err(error) => {
            let body = serde_json::to_vec(&json!({"error": error.to_string()})).unwrap_or_default();
            write_response(
                stream,
                500,
                "Internal Server Error",
                "application/json",
                &[],
                &body,
            )
            .await;
            return;
        }
    };

    let mut written = 0usize;
    let mut failed = false;
    if !req.leftover.is_empty() {
        let take = req.leftover.len().min(content_len);
        if file.write_all(&req.leftover[..take]).await.is_err() {
            failed = true;
        } else {
            written += take;
        }
    }
    let mut buf = vec![0u8; 64 * 1024];
    while !failed && written < content_len {
        let remaining = content_len - written;
        let max_read = buf.len().min(remaining);
        match tokio::time::timeout(Duration::from_secs(60), stream.read(&mut buf[..max_read])).await
        {
            Ok(Ok(0)) | Ok(Err(_)) | Err(_) => {
                failed = true;
                break;
            }
            Ok(Ok(n)) => {
                if file.write_all(&buf[..n]).await.is_err() {
                    failed = true;
                    break;
                }
                written += n;
            }
        }
    }
    if failed || file.flush().await.is_err() {
        drop(file);
        let _ = tokio::fs::remove_file(&target).await;
        let _ = tokio::fs::remove_dir(&folder).await;
        write_response(
            stream,
            400,
            "Bad Request",
            "application/json",
            &[],
            br#"{"error":"upload did not complete"}"#,
        )
        .await;
        return;
    }

    let payload = serde_json::to_vec(&json!({
        "path": target,
        "name": name,
        "size": written,
    }))
    .unwrap_or_default();
    write_response(
        stream,
        200,
        "OK",
        "application/json",
        &[("cache-control", "no-store".into())],
        &payload,
    )
    .await;
}

async fn handle_file_download<S: AsyncWrite + Unpin>(
    stream: &mut S,
    hub: &Arc<Hub>,
    req: &HttpHead,
    head_only: bool,
) {
    let Some(session_id) = query_param(&req.query, "session").filter(|s| !s.is_empty()) else {
        write_response(
            stream,
            400,
            "Bad Request",
            "text/plain",
            &[],
            b"missing session",
        )
        .await;
        return;
    };
    if !session_id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        write_response(
            stream,
            400,
            "Bad Request",
            "text/plain",
            &[],
            b"invalid session",
        )
        .await;
        return;
    }
    let Some(raw_path) =
        query_param(&req.query, "path").filter(|p| !p.is_empty() && !p.contains('\0'))
    else {
        write_response(
            stream,
            400,
            "Bad Request",
            "text/plain",
            &[],
            b"missing path",
        )
        .await;
        return;
    };
    let Ok(host) = hub.host(&session_id) else {
        write_response(
            stream,
            404,
            "Not Found",
            "text/plain",
            &[],
            b"session not found",
        )
        .await;
        return;
    };
    let cwd = host.info().cwd;
    let candidate = super::files::resolve(&cwd, &raw_path);
    let Ok(resolved) = std::fs::canonicalize(&candidate) else {
        write_response(
            stream,
            404,
            "Not Found",
            "text/plain",
            &[],
            b"file not found",
        )
        .await;
        return;
    };
    // Only allow files inside the session's workspace, uploads, or command outputs.
    let session_dir = hub.home.sessions().join(&host.id);
    let allowed_roots: Vec<PathBuf> = [
        cwd,
        session_dir.join("uploads"),
        session_dir.join("outputs"),
    ]
    .into_iter()
    .filter_map(|p| std::fs::canonicalize(p).ok())
    .collect();
    if !allowed_roots.iter().any(|root| resolved.starts_with(root)) {
        write_response(
            stream,
            403,
            "Forbidden",
            "text/plain",
            &[],
            b"path not allowed",
        )
        .await;
        return;
    }
    let Ok(meta) = tokio::fs::metadata(&resolved).await else {
        write_response(
            stream,
            404,
            "Not Found",
            "text/plain",
            &[],
            b"file not found",
        )
        .await;
        return;
    };
    if !meta.is_file() {
        write_response(stream, 400, "Bad Request", "text/plain", &[], b"not a file").await;
        return;
    }

    let inline = query_param(&req.query, "inline").as_deref() == Some("1");
    let mime = mime_for(&resolved);
    let file_name = resolved
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    let disp_kind = if inline { "inline" } else { "attachment" };
    let disposition = format!(
        "{disp_kind}; filename=\"{}\"; filename*=UTF-8''{}",
        ascii_filename(&file_name),
        percent_encode_filename(&file_name)
    );
    let mut head = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: {mime}\r\ncontent-length: {}\r\ncontent-disposition: {disposition}\r\ncache-control: private, no-store\r\nx-content-type-options: nosniff\r\nreferrer-policy: no-referrer\r\nconnection: close\r\n",
        meta.len()
    );
    if inline && (mime.starts_with("text/html") || mime == "image/svg+xml") {
        head.push_str("content-security-policy: sandbox\r\n");
    }
    head.push_str("\r\n");
    if stream.write_all(head.as_bytes()).await.is_err() {
        return;
    }
    if head_only {
        let _ = stream.flush().await;
        return;
    }
    let Ok(mut file) = tokio::fs::File::open(&resolved).await else {
        return;
    };
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match file.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if stream.write_all(&buf[..n]).await.is_err() {
                    break;
                }
            }
        }
    }
    let _ = stream.flush().await;
}

/// Resolves the static web bundle root (`~/.iris/web`, `IRIS_WEB_DIR`, or dev `dist/renderer`).
pub fn web_root(hub: &Hub) -> Option<PathBuf> {
    if let Ok(override_dir) = std::env::var("IRIS_WEB_DIR")
        && !override_dir.is_empty()
    {
        let p = PathBuf::from(override_dir);
        if p.join("index.html").is_file() {
            return Some(p);
        }
    }
    let home_web = hub.home.root().join("web");
    if home_web.join("index.html").is_file() {
        return Some(home_web);
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        for candidate in [
            parent.join("web"),
            parent.join("app/dist/renderer"),
            parent.join("../Resources/app/dist/renderer"),
            parent.join("../../dist/renderer"),
            parent.join("../../../dist/renderer"),
        ] {
            if candidate.join("index.html").is_file() {
                return Some(candidate);
            }
        }
    }
    let cwd_dist = PathBuf::from("dist/renderer");
    if cwd_dist.join("index.html").is_file() {
        return Some(cwd_dist);
    }
    None
}

async fn serve_static<S: AsyncWrite + Unpin>(
    stream: &mut S,
    hub: &Hub,
    req_path: &str,
    head_only: bool,
) {
    let Some(root) = web_root(hub).and_then(|p| std::fs::canonicalize(p).ok()) else {
        write_response(
            stream,
            503,
            "Service Unavailable",
            "text/plain; charset=utf-8",
            &[],
            b"Iris web assets are not installed on this host yet.",
        )
        .await;
        return;
    };
    let rel = req_path.trim_start_matches('/');
    let rel = if rel.is_empty() { "index.html" } else { rel };
    if rel.contains("..") || rel.contains('\\') || rel.contains('\0') {
        write_response(stream, 400, "Bad Request", "text/plain", &[], b"bad path").await;
        return;
    }
    let candidate = root.join(rel);
    let resolved = match std::fs::canonicalize(&candidate) {
        Ok(p) if p.starts_with(&root) && p.is_file() => p,
        _ => {
            // SPA fallback only for non-asset navigation routes.
            if !rel.starts_with("assets/") && !rel.contains('.') {
                root.join("index.html")
            } else {
                write_response(stream, 404, "Not Found", "text/plain", &[], b"not found").await;
                return;
            }
        }
    };
    let Ok(bytes) = std::fs::read(&resolved) else {
        write_response(stream, 404, "Not Found", "text/plain", &[], b"not found").await;
        return;
    };
    let mime = mime_for(&resolved);
    let cache = if resolved.file_name().and_then(|n| n.to_str()) == Some("index.html") {
        "no-store"
    } else {
        "private, max-age=86400"
    };
    write_response(
        stream,
        200,
        "OK",
        mime,
        &[("cache-control", cache.into())],
        if head_only { &[] } else { &bytes },
    )
    .await;
}

fn mime_for(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "txt" | "log" | "md" | "csv" | "tsv" | "rs" | "py" | "ts" | "tsx" | "jsx" | "toml"
        | "yaml" | "yml" => "text/plain; charset=utf-8",
        "pdf" => "application/pdf",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "avif" => "image/avif",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "ico" => "image/x-icon",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "zip" => "application/zip",
        "gz" => "application/gzip",
        _ => "application/octet-stream",
    }
}

// ------------------------------------------------------------------ RFC 6455 WebSocket

enum WsFrame {
    Text(String),
    Ping(Vec<u8>),
    Pong,
    Close,
}

async fn write_ws_frame<S: AsyncWrite + Unpin>(
    writer: &mut S,
    opcode: u8,
    payload: &[u8],
) -> std::io::Result<()> {
    let mut header = Vec::with_capacity(10);
    header.push(0x80 | (opcode & 0x0f));
    let len = payload.len();
    if len < 126 {
        header.push(len as u8);
    } else if len <= 65535 {
        header.push(126);
        header.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        header.push(127);
        header.extend_from_slice(&(len as u64).to_be_bytes());
    }
    writer.write_all(&header).await?;
    if !payload.is_empty() {
        writer.write_all(payload).await?;
    }
    writer.flush().await
}

async fn read_ws_frame<S: AsyncRead + Unpin>(reader: &mut S) -> std::io::Result<Option<WsFrame>> {
    let mut message = Vec::new();
    let mut message_opcode = None;
    loop {
        let mut head = [0u8; 2];
        if let Err(err) = reader.read_exact(&mut head).await {
            if err.kind() == std::io::ErrorKind::UnexpectedEof {
                return Ok(None);
            }
            return Err(err);
        }
        let fin = (head[0] & 0x80) != 0;
        let opcode = head[0] & 0x0f;
        let masked = (head[1] & 0x80) != 0;
        let len_code = head[1] & 0x7f;
        let payload_len: usize = match len_code {
            0..=125 => len_code as usize,
            126 => {
                let mut b = [0u8; 2];
                reader.read_exact(&mut b).await?;
                u16::from_be_bytes(b) as usize
            }
            _ => {
                let mut b = [0u8; 8];
                reader.read_exact(&mut b).await?;
                u64::from_be_bytes(b) as usize
            }
        };
        if payload_len > MAX_WS_FRAME || message.len().saturating_add(payload_len) > MAX_WS_FRAME {
            return Ok(Some(WsFrame::Close));
        }
        let mask = if masked {
            let mut m = [0u8; 4];
            reader.read_exact(&mut m).await?;
            Some(m)
        } else {
            None
        };
        let mut payload = vec![0u8; payload_len];
        if payload_len > 0 {
            reader.read_exact(&mut payload).await?;
        }
        if let Some(m) = mask {
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= m[i & 3];
            }
        }
        match opcode {
            0x8 => return Ok(Some(WsFrame::Close)),
            0x9 => return Ok(Some(WsFrame::Ping(payload))),
            0xA => return Ok(Some(WsFrame::Pong)),
            0x1 | 0x2 => {
                message_opcode = Some(opcode);
                message.extend_from_slice(&payload);
                if fin {
                    let text = String::from_utf8(message).map_err(|_| {
                        std::io::Error::new(std::io::ErrorKind::InvalidData, "utf8")
                    })?;
                    return Ok(Some(WsFrame::Text(text)));
                }
            }
            0x0 if message_opcode.is_some() => {
                message.extend_from_slice(&payload);
                if fin {
                    let text = String::from_utf8(message).map_err(|_| {
                        std::io::Error::new(std::io::ErrorKind::InvalidData, "utf8")
                    })?;
                    return Ok(Some(WsFrame::Text(text)));
                }
            }
            _ => return Ok(Some(WsFrame::Close)),
        }
    }
}

async fn serve_ws<S: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
    mut stream: S,
    handshake_resp: &str,
    hub: Arc<Hub>,
    visitor: super::share::WebVisitor,
    server_stop: CancellationToken,
) {
    let client_id = NEXT_WEB_CLIENT.fetch_add(1, Ordering::Relaxed);
    let kick = CancellationToken::new();
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    // Register before sending 101 so the visitor is visible to revoke/presence immediately on handshake.
    hub.connect_visitor(client_id, tx, visitor.clone(), kick.clone());
    hub.share
        .register_visitor_presence(&hub, client_id, &visitor);
    if stream.write_all(handshake_resp.as_bytes()).await.is_err() || stream.flush().await.is_err() {
        hub.disconnect(client_id);
        hub.share.remove_presence(&hub, client_id);
        return;
    }

    let (mut reader, mut writer) = tokio::io::split(stream);
    let (pong_tx, mut pong_rx) = mpsc::unbounded_channel::<Vec<u8>>();

    let writer_stop = server_stop.clone();
    let writer_kick = kick.clone();
    let write_task = tokio::spawn(async move {
        let mut ping = tokio::time::interval(Duration::from_secs(25));
        ping.tick().await;
        loop {
            tokio::select! {
                biased;
                _ = writer_kick.cancelled() => {
                    let _ = write_ws_frame(&mut writer, 0x8, &1008u16.to_be_bytes()).await;
                    let _ = writer.shutdown().await;
                    break;
                }
                _ = writer_stop.cancelled() => {
                    let _ = write_ws_frame(&mut writer, 0x8, &[]).await;
                    let _ = writer.shutdown().await;
                    break;
                }
                Some(data) = pong_rx.recv() => {
                    if write_ws_frame(&mut writer, 0xA, &data).await.is_err() {
                        break;
                    }
                }
                msg = rx.recv() => {
                    let Some(line) = msg else { break };
                    if write_ws_frame(&mut writer, 0x1, line.as_bytes()).await.is_err() {
                        break;
                    }
                }
                _ = ping.tick() => {
                    if write_ws_frame(&mut writer, 0x9, b"iris").await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    loop {
        let frame = tokio::select! {
            biased;
            _ = kick.cancelled() => break,
            _ = server_stop.cancelled() => break,
            res = read_ws_frame(&mut reader) => match res {
                Ok(Some(f)) => f,
                _ => break,
            }
        };
        match frame {
            WsFrame::Text(text) => {
                let request: Value = match serde_json::from_str(&text) {
                    Ok(v) => v,
                    Err(error) => {
                        hub.send_to(
                            client_id,
                            &json!({"id": null, "error": {"message": format!("invalid request: {error}")}}),
                        );
                        continue;
                    }
                };
                methods::serve_request(&hub, client_id, request).await;
            }
            WsFrame::Ping(data) => {
                let _ = pong_tx.send(data);
            }
            WsFrame::Pong => {}
            WsFrame::Close => break,
        }
    }

    if kick.is_cancelled() || server_stop.is_cancelled() {
        let _ = write_task.await;
        hub.disconnect(client_id);
        hub.share.remove_presence(&hub, client_id);
    } else {
        hub.disconnect(client_id);
        hub.share.remove_presence(&hub, client_id);
        drop(pong_tx);
        let _ = write_task.await;
    }
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Minimal standalone Gate page served to unauthenticated visitors on `/`.
/// Exchanges `#token=...` into an HttpOnly session cookie and clears the URL bar.
fn gate_html(host: &str) -> String {
    let host = escape_html(host);
    format!(
        r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1,viewport-fit=cover">
<title>Iris · {host}</title>
<style>
:root{{color-scheme:light dark;--bg:#fdfdfd;--card:#f2f2f5;--field:#fff;--border:rgba(17,17,20,.12);--border-s:rgba(17,17,20,.24);--text:#111114;--muted:#62626b;--faint:#787882;--accent:#111114;--accent-fg:#fff;--red:#b3362b;--red-bg:rgba(179,54,43,.11)}}
@media (prefers-color-scheme:dark){{:root{{--bg:#191919;--card:#202020;--field:#141414;--border:rgba(255,255,255,.10);--border-s:rgba(255,255,255,.20);--text:#eee;--muted:#9a9a9a;--faint:#686868;--accent:#eee;--accent-fg:#191919;--red:#ff6b63;--red-bg:rgba(255,107,99,.14)}}}}
*{{box-sizing:border-box}}html,body{{margin:0;height:100%;font:14px/1.5 -apple-system,BlinkMacSystemFont,"SF Pro Text",system-ui,sans-serif;background:var(--bg);color:var(--text)}}
.p{{min-height:100dvh;display:grid;place-items:center;padding:24px 20px}}
.c{{width:min(400px,100%);padding:32px 28px 28px;border-radius:18px;background:var(--card);border:1px solid var(--border);display:flex;flex-direction:column;gap:16px}}
.m{{width:48px;height:48px;border-radius:13px;background:var(--field);border:1px solid var(--border);display:grid;place-items:center}}
h1{{margin:0;font-size:20px;font-weight:600;letter-spacing:-.02em}}
input{{width:100%;height:44px;padding:0 14px;border-radius:10px;background:var(--field);border:1px solid var(--border);font:15px inherit;color:var(--text);outline:none}}
input:focus{{border-color:var(--border-s)}}input::placeholder{{color:var(--faint)}}
button{{width:100%;height:44px;border:0;border-radius:10px;background:var(--accent);color:var(--accent-fg);font:600 15px inherit;cursor:pointer}}
button:disabled{{opacity:.5;cursor:default}}
.err{{display:none;padding:9px 12px;border-radius:9px;background:var(--red-bg);color:var(--red);font-size:14px}}
@media (max-width:520px){{.c{{background:transparent;border:0;padding:24px 16px}}}}
</style>
</head>
<body>
<main class="p">
  <form class="c" id="f">
    <div class="m"><svg width="26" height="26" viewBox="0 0 48 48" fill="none" stroke-width="4.2" stroke-linecap="round" stroke-linejoin="round"><defs><linearGradient id="g" x1="12" y1="14" x2="36" y2="34" gradientUnits="userSpaceOnUse"><stop offset="0%" stop-color="#ff5e57"/><stop offset="22%" stop-color="#ff9500"/><stop offset="45%" stop-color="#ffcc00"/><stop offset="66%" stop-color="#34c759"/><stop offset="84%" stop-color="#0a84ff"/><stop offset="100%" stop-color="#af52de"/></linearGradient></defs><path d="M14.5 16.5 22 24l-7.5 7.5" stroke="url(#g)"/><path d="M25.5 31.5H34" stroke="url(#g)"/></svg></div>
    <h1 id="h">Join {host}</h1>
    <input id="tok" placeholder="Invite token" autocomplete="off" style="display:none;font-family:ui-monospace,SFMono-Regular,Menlo,monospace">
    <input id="name" placeholder="Your name" autocomplete="name">
    <div class="err" id="err"></div>
    <button type="submit" id="go">Continue</button>
  </form>
</main>
<script>
const hash = new URLSearchParams(location.hash.replace(/^#/, ''));
let token = hash.get('token') || '';
const tokIn = document.getElementById('tok');
const nameIn = document.getElementById('name');
const errEl = document.getElementById('err');
const h = document.getElementById('h');
const go = document.getElementById('go');
if (!token) {{ h.textContent = 'Access required'; tokIn.style.display = ''; tokIn.focus(); }} else {{ nameIn.focus(); }}
try {{ const saved = localStorage.getItem('iris.web.name'); if (saved) nameIn.value = saved; }} catch {{}}
document.getElementById('f').addEventListener('submit', async e => {{
  e.preventDefault();
  errEl.style.display = 'none';
  const t = token || tokIn.value.trim();
  const n = nameIn.value.trim();
  if (!t) {{ errEl.textContent = 'Enter an invite token.'; errEl.style.display = 'block'; return; }}
  go.disabled = true;
  try {{
    const r = await fetch('/api/auth/redeem', {{
      method: 'POST',
      headers: {{ 'content-type': 'application/json', 'x-iris-web': '1' }},
      body: JSON.stringify({{ token: t, name: n }}),
    }});
    const data = await r.json().catch(() => ({{}}));
    if (!r.ok) {{
      errEl.textContent = data.error || 'Access denied';
      errEl.style.display = 'block';
      if (r.status === 401) {{ token = ''; tokIn.style.display = ''; h.textContent = 'Access required'; }}
      go.disabled = false;
      return;
    }}
    try {{ if (n) localStorage.setItem('iris.web.name', n); }} catch {{}}
    history.replaceState(null, '', '/');
    location.reload();
  }} catch (err) {{
    errEl.textContent = err.message || 'Connection failed';
    errEl.style.display = 'block';
    go.disabled = false;
  }}
}});
</script>
</body>
</html>"##
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_check_allows_same_host_and_rejects_cross_origin() {
        let mut h = HashMap::new();
        h.insert("host".into(), "host.example.com:9009".into());
        h.insert("origin".into(), "https://host.example.com:9009".into());
        assert!(origin_allowed(&h));

        h.insert("origin".into(), "https://evil.example.com".into());
        assert!(!origin_allowed(&h));

        // Behind a reverse proxy, X-Forwarded-Host is authoritative.
        h.insert("x-forwarded-host".into(), "proxy.example.net".into());
        h.insert("origin".into(), "https://proxy.example.net".into());
        assert!(origin_allowed(&h));
    }
}
