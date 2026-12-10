//! Whole-host Web Share: state, authentication, rate-limiting, presence, and
//! endpoint publishing (`Address + Port` or `URL` via static origin or a local
//! `publish_command` hook).

use std::collections::{HashMap, VecDeque};
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use regex::Regex;
use rustls::ServerConfig;
use rustls_pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tokio_util::sync::CancellationToken;

use crate::home::Home;
use crate::util;

use super::host::lock;
use super::hub::Hub;
use super::web;

const SHARE_FILE: &str = "share.json";
const MAX_FAILS: usize = 5;
const FAIL_WINDOW: Duration = Duration::from_secs(60);
const LOCKOUT: Duration = Duration::from_secs(60);
const PUBLISH_TIMEOUT: Duration = Duration::from_secs(25);
const TYPING_TTL_MS: u64 = 4_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShareMode {
    #[default]
    Addr,
    Url,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UrlKind {
    #[default]
    Command,
    Static,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ShareConfig {
    pub mode: ShareMode,
    /// Fixed port ("9009"), range ("9001-9010"), "$ENV_VAR", or "0"/"auto".
    pub port: String,
    /// When using `addr` mode, wrap HTTP in TLS (using `tls_cert`/`tls_key` or a
    /// generated self-signed certificate).
    pub https: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tls_cert: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tls_key: Option<String>,
    pub url_kind: UrlKind,
    /// Optional local shell command that exposes `{port}` and prints an `https://` URL.
    pub publish_command: String,
    /// Optional local shell command run when sharing stops (`{port}` substituted).
    pub unpublish_command: String,
    /// Static reverse-proxy origin, e.g. `https://dev.example.com`.
    pub static_url: String,
}

impl Default for ShareConfig {
    fn default() -> Self {
        ShareConfig {
            mode: ShareMode::Addr,
            port: "9009".into(),
            https: false,
            tls_cert: None,
            tls_key: None,
            url_kind: UrlKind::Command,
            publish_command: String::new(),
            unpublish_command: String::new(),
            static_url: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VisitorRecord {
    pub id: String,
    pub name: String,
    /// SHA-256 hex digest of the visitor's HttpOnly session cookie token.
    pub cookie_hash: String,
    pub created_at: u64,
    pub last_seen: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Persisted {
    config: ShareConfig,
    active: bool,
    locked: bool,
    invite_token: String,
    invite_hash: String,
    visitors: Vec<VisitorRecord>,
}

#[derive(Debug, Clone)]
pub struct WebVisitor {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone)]
pub struct PresenceEntry {
    pub client_id: u64,
    pub is_owner: bool,
    pub visitor_id: Option<String>,
    pub name: String,
    pub session_id: Option<String>,
    pub view: String,
    pub typing_session: Option<String>,
    pub typing_until_ms: u64,
}

struct RunningServer {
    port: u16,
    base_url: String,
    https: bool,
    stop: CancellationToken,
}

#[derive(Default)]
struct FailBucket {
    attempts: VecDeque<Instant>,
    locked_until: Option<Instant>,
}

struct Inner {
    persisted: Persisted,
    running: Option<RunningServer>,
    presence: HashMap<u64, PresenceEntry>,
    fails: HashMap<String, FailBucket>,
}

pub struct ShareManager {
    home: Home,
    inner: Mutex<Inner>,
    /// Serializes start/stop operations so two callers never race binding ports.
    lifecycle: tokio::sync::Mutex<()>,
}

impl ShareManager {
    pub fn load(home: &Home) -> Arc<ShareManager> {
        let path = home.root().join(SHARE_FILE);
        let persisted = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Persisted>(&bytes).ok())
            .unwrap_or_default();
        Arc::new(ShareManager {
            home: home.clone(),
            inner: Mutex::new(Inner {
                persisted,
                running: None,
                presence: HashMap::new(),
                fails: HashMap::new(),
            }),
            lifecycle: tokio::sync::Mutex::new(()),
        })
    }

    fn save_locked(&self, persisted: &Persisted) -> Result<(), String> {
        self.home.ensure().map_err(|e| e.to_string())?;
        let target = self.home.root().join(SHARE_FILE);
        let draft = target.with_extension("json.tmp");
        let bytes = serde_json::to_vec_pretty(persisted).map_err(|e| e.to_string())?;
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&draft)
            .map_err(|e| e.to_string())?;
        file.write_all(&bytes).map_err(|e| e.to_string())?;
        std::fs::rename(&draft, &target).map_err(|e| e.to_string())
    }

    /// Re-starts the web server on daemon boot if sharing was left active.
    /// Retries briefly on transient `Address in use` while an older `irisd`
    /// finishes releasing the port during an update restart.
    pub fn auto_restore(self: &Arc<Self>, hub: Arc<Hub>) {
        let should_start = lock(&self.inner).persisted.active;
        if !should_start {
            return;
        }
        let manager = self.clone();
        tokio::spawn(async move {
            let mut last_error = String::new();
            for attempt in 0..16 {
                match manager.start(&hub, None).await {
                    Ok(_) => return,
                    Err(error) => {
                        let transient = error.to_ascii_lowercase().contains("address in use")
                            || error.contains("os error 98")
                            || error.contains("os error 48");
                        last_error = error;
                        if !transient || attempt == 15 {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(250)).await;
                    }
                }
            }
            eprintln!("irisd: could not restore web share: {last_error}");
        });
    }

    /// Host-facing status snapshot (includes invite URL and visitors list).
    pub fn status(&self) -> Value {
        let inner = lock(&self.inner);
        let now = util::unix_millis();
        let active = inner.running.is_some();
        let port = inner.running.as_ref().map(|r| r.port);
        let base_url = inner
            .running
            .as_ref()
            .map(|r| r.base_url.clone())
            .unwrap_or_default();
        let share_url =
            if active && !base_url.is_empty() && !inner.persisted.invite_token.is_empty() {
                format!(
                    "{}/#token={}",
                    base_url.trim_end_matches('/'),
                    inner.persisted.invite_token
                )
            } else {
                String::new()
            };
        let https = inner.running.as_ref().is_some_and(|r| r.https);

        let visitors: Vec<Value> = inner
            .persisted
            .visitors
            .iter()
            .map(|v| {
                let live = inner
                    .presence
                    .values()
                    .find(|p| p.visitor_id.as_deref() == Some(v.id.as_str()));
                let typing = live.is_some_and(|p| p.typing_until_ms > now);
                json!({
                    "id": v.id,
                    "name": v.name,
                    "online": live.is_some(),
                    "session_id": live.and_then(|p| p.session_id.clone()),
                    "view": live.map(|p| p.view.clone()).unwrap_or_default(),
                    "typing": typing,
                    "created_at": v.created_at,
                    "last_seen": v.last_seen,
                })
            })
            .collect();
        let online_visitors = visitors.iter().filter(|v| v["online"] == true).count();

        json!({
            "active": active,
            "locked": inner.persisted.locked,
            "port": port,
            "https": https,
            "base_url": base_url,
            "url": share_url,
            "host_label": host_label(),
            "config": inner.persisted.config,
            "online_visitors": online_visitors,
            "visitors": visitors,
        })
    }

    /// Public presence snapshot broadcast to both desktop owner and web visitors.
    pub fn presence_json(&self) -> Value {
        let inner = lock(&self.inner);
        let now = util::unix_millis();
        let mut entries: Vec<&PresenceEntry> = inner.presence.values().collect();
        entries.sort_by(|a, b| {
            b.is_owner
                .cmp(&a.is_owner)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                .then_with(|| a.client_id.cmp(&b.client_id))
        });
        let list: Vec<Value> = entries
            .into_iter()
            .map(|e| {
                let typing_session = (e.typing_until_ms > now)
                    .then(|| e.typing_session.clone())
                    .flatten();
                json!({
                    "client_id": e.client_id,
                    "role": if e.is_owner { "owner" } else { "visitor" },
                    "visitor_id": e.visitor_id,
                    "name": e.name,
                    "session_id": e.session_id,
                    "view": e.view,
                    "typing_session": typing_session,
                })
            })
            .collect();
        json!({
            "active": inner.running.is_some(),
            "host_label": host_label(),
            "online": list,
        })
    }

    pub fn update_presence(
        &self,
        hub: &Hub,
        client_id: u64,
        visitor: Option<WebVisitor>,
        session_id: Option<String>,
        view: String,
        typing: Option<bool>,
    ) {
        let changed = {
            let mut inner = lock(&self.inner);
            let now = util::unix_millis();
            if let Some(v) = &visitor
                && let Some(rec) = inner.persisted.visitors.iter_mut().find(|r| r.id == v.id)
            {
                rec.last_seen = now;
            }
            let existed = inner.presence.contains_key(&client_id);
            let entry = inner
                .presence
                .entry(client_id)
                .or_insert_with(|| PresenceEntry {
                    client_id,
                    is_owner: visitor.is_none(),
                    visitor_id: visitor.as_ref().map(|v| v.id.clone()),
                    name: visitor
                        .as_ref()
                        .map(|v| v.name.clone())
                        .unwrap_or_else(|| "Owner".into()),
                    session_id: None,
                    view: "new".into(),
                    typing_session: None,
                    typing_until_ms: 0,
                });
            let prev_session = entry.session_id.clone();
            let prev_view = entry.view.clone();
            let prev_typing = (entry.typing_until_ms > now).then(|| entry.typing_session.clone());
            entry.session_id = session_id.clone();
            if !view.is_empty() {
                entry.view = view;
            }
            match typing {
                Some(true) => {
                    entry.typing_session = session_id;
                    entry.typing_until_ms = now + TYPING_TTL_MS;
                }
                Some(false) => {
                    entry.typing_session = None;
                    entry.typing_until_ms = 0;
                }
                None => {}
            }
            let next_typing = (entry.typing_until_ms > now).then(|| entry.typing_session.clone());
            !existed
                || prev_session != entry.session_id
                || prev_view != entry.view
                || prev_typing != next_typing
        };
        if changed {
            self.broadcast_presence(hub);
        }
    }

    pub fn register_visitor_presence(&self, hub: &Hub, client_id: u64, visitor: &WebVisitor) {
        self.update_presence(
            hub,
            client_id,
            Some(visitor.clone()),
            None,
            "new".into(),
            None,
        );
        self.broadcast_status(hub);
    }

    pub fn remove_presence(&self, hub: &Hub, client_id: u64) {
        let had = lock(&self.inner).presence.remove(&client_id).is_some();
        if had {
            self.broadcast_presence(hub);
            self.broadcast_status(hub);
        }
    }

    pub fn broadcast_presence(&self, hub: &Hub) {
        hub.broadcast(&json!({
            "event": "presence",
            "data": self.presence_json(),
        }));
    }

    pub fn broadcast_status(&self, hub: &Hub) {
        hub.broadcast_owners(&json!({
            "event": "share",
            "data": self.status(),
        }));
    }

    /// Returns the currently active public `base_url` if sharing is live.
    pub fn active_base_url(&self) -> Option<String> {
        lock(&self.inner)
            .running
            .as_ref()
            .map(|r| r.base_url.clone())
    }

    /// Validates a visitor session cookie token and returns the visitor record.
    pub fn authenticate_cookie(&self, cookie_token: &str) -> Option<WebVisitor> {
        if cookie_token.is_empty() {
            return None;
        }
        let digest = sha256_hex(cookie_token.as_bytes());
        let mut inner = lock(&self.inner);
        inner.running.as_ref()?;
        let now = util::unix_millis();
        for rec in &mut inner.persisted.visitors {
            if ct_eq(&rec.cookie_hash, &digest) {
                rec.last_seen = now;
                return Some(WebVisitor {
                    id: rec.id.clone(),
                    name: rec.name.clone(),
                });
            }
        }
        None
    }

    /// Checks whether an IP is currently rate-limited for auth redemption.
    fn check_rate_limit(inner: &mut Inner, ip: &str) -> Result<(), String> {
        let now = Instant::now();
        let bucket = inner.fails.entry(ip.to_string()).or_default();
        if let Some(until) = bucket.locked_until {
            if now < until {
                let secs = (until - now).as_secs().max(1);
                return Err(format!("too many failed attempts; try again in {secs}s"));
            }
            bucket.locked_until = None;
            bucket.attempts.clear();
        }
        while let Some(front) = bucket.attempts.front() {
            if now.saturating_duration_since(*front) > FAIL_WINDOW {
                bucket.attempts.pop_front();
            } else {
                break;
            }
        }
        Ok(())
    }

    fn record_failure(inner: &mut Inner, ip: &str) {
        let now = Instant::now();
        let bucket = inner.fails.entry(ip.to_string()).or_default();
        bucket.attempts.push_back(now);
        if bucket.attempts.len() >= MAX_FAILS {
            bucket.locked_until = Some(now + LOCKOUT);
        }
    }

    /// Redeems an invite token for a per-visitor session cookie.
    pub fn redeem_invite(
        &self,
        hub: &Hub,
        ip: &str,
        token: &str,
        raw_name: &str,
    ) -> Result<(WebVisitor, String, bool), (u16, String)> {
        let token = token.trim();
        let (visitor, cookie_token, https) = {
            let mut inner = lock(&self.inner);
            if let Err(msg) = Self::check_rate_limit(&mut inner, ip) {
                return Err((429, msg));
            }
            let Some(running) = &inner.running else {
                return Err((403, "sharing is not active".into()));
            };
            let https = running.https || running.base_url.starts_with("https://");
            if inner.persisted.locked {
                Self::record_failure(&mut inner, ip);
                return Err((403, "this share link is locked by the host".into()));
            }
            let given_hash = sha256_hex(token.as_bytes());
            if inner.persisted.invite_hash.is_empty()
                || !ct_eq(&inner.persisted.invite_hash, &given_hash)
            {
                Self::record_failure(&mut inner, ip);
                return Err((401, "invalid invite token".into()));
            }
            // Clear failures on success.
            inner.fails.remove(ip);

            let cleaned: String = raw_name
                .trim()
                .chars()
                .filter(|c| !c.is_control())
                .take(32)
                .collect();
            let name = if cleaned.is_empty() {
                format!("Guest {}", inner.persisted.visitors.len() + 1)
            } else {
                cleaned
            };

            let cookie_token = random_token(32);
            let cookie_hash = sha256_hex(cookie_token.as_bytes());
            let now = util::unix_millis();
            let id = format!("v-{}", util::new_id());
            let rec = VisitorRecord {
                id: id.clone(),
                name: name.clone(),
                cookie_hash,
                created_at: now,
                last_seen: now,
            };
            inner.persisted.visitors.push(rec);
            if let Err(error) = self.save_locked(&inner.persisted) {
                return Err((500, error));
            }
            (WebVisitor { id, name }, cookie_token, https)
        };
        self.broadcast_status(hub);
        Ok((visitor, cookie_token, https))
    }

    pub fn logout_cookie(&self, hub: &Hub, cookie_token: &str) {
        let digest = sha256_hex(cookie_token.as_bytes());
        let removed_id = {
            let mut inner = lock(&self.inner);
            let pos = inner
                .persisted
                .visitors
                .iter()
                .position(|v| ct_eq(&v.cookie_hash, &digest));
            let Some(pos) = pos else { return };
            let v = inner.persisted.visitors.remove(pos);
            let _ = self.save_locked(&inner.persisted);
            v.id
        };
        hub.disconnect_visitor(&removed_id);
        self.broadcast_status(hub);
        self.broadcast_presence(hub);
    }

    /// Starts (or restarts with updated config) the built-in web server.
    pub async fn start(&self, hub: &Arc<Hub>, patch: Option<&Value>) -> Result<Value, String> {
        let _guard = self.lifecycle.lock().await;
        let config = {
            let mut inner = lock(&self.inner);
            if let Some(params) = patch {
                apply_config_patch(&mut inner.persisted.config, params)?;
            }
            if inner.persisted.invite_token.is_empty() || inner.persisted.invite_hash.is_empty() {
                let token = random_token(24);
                inner.persisted.invite_hash = sha256_hex(token.as_bytes());
                inner.persisted.invite_token = token;
            }
            inner.persisted.config.clone()
        };

        // Stop any existing listener first so re-configuring ports works cleanly.
        let prev = lock(&self.inner).running.take();
        if let Some(old) = prev {
            old.stop.cancel();
            tokio::time::sleep(Duration::from_millis(80)).await;
        }

        // Bind dual-stack `[::]` (IPV6_V6ONLY = 0, falling back to `0.0.0.0`) so both IPv4 and
        // IPv6 clients — including external cluster/container reverse proxies — can connect.
        // All non-`/` routes require an authenticated HttpOnly session cookie regardless of bind address.
        let (listener, port) = bind_port(&config.port).await?;

        let tls = if config.mode == ShareMode::Addr && config.https {
            Some(build_tls_acceptor(&self.home, &config)?)
        } else {
            None
        };
        let https = tls.is_some();

        let base_url = match config.mode {
            ShareMode::Addr => {
                let ip = detect_local_ip().unwrap_or_else(|| "127.0.0.1".into());
                let scheme = if https { "https" } else { "http" };
                format!("{scheme}://{ip}:{port}")
            }
            ShareMode::Url => match config.url_kind {
                UrlKind::Static => {
                    let u = config.static_url.trim().trim_end_matches('/').to_string();
                    if !u.starts_with("http://") && !u.starts_with("https://") {
                        return Err("enter a static URL starting with https:// or http://".into());
                    }
                    u
                }
                UrlKind::Command => {
                    let cmd = config.publish_command.trim();
                    if cmd.is_empty() {
                        return Err(
                            "enter a publish command (with `{port}`) or switch to Static URL / Address + Port"
                                .into(),
                        );
                    }
                    run_publish_command(cmd, port).await?
                }
            },
        };

        let stop = CancellationToken::new();
        web::spawn_server(hub.clone(), listener, tls, stop.clone());

        {
            let mut inner = lock(&self.inner);
            inner.persisted.active = true;
            inner.running = Some(RunningServer {
                port,
                base_url,
                https,
                stop,
            });
            self.save_locked(&inner.persisted)?;
        }

        self.broadcast_status(hub);
        self.broadcast_presence(hub);
        Ok(self.status())
    }

    pub async fn stop(&self, hub: &Arc<Hub>) -> Result<Value, String> {
        let _guard = self.lifecycle.lock().await;
        let (prev, unpublish_cmd) = {
            let mut inner = lock(&self.inner);
            inner.persisted.active = false;
            let _ = self.save_locked(&inner.persisted);
            (
                inner.running.take(),
                inner.persisted.config.unpublish_command.clone(),
            )
        };
        if let Some(old) = prev {
            old.stop.cancel();
            if !unpublish_cmd.trim().is_empty() {
                let _ = run_shell_command(&unpublish_cmd.replace("{port}", &old.port.to_string()))
                    .await;
            }
        }
        hub.disconnect_all_visitors();
        {
            let mut inner = lock(&self.inner);
            inner.presence.retain(|_, e| e.is_owner);
        }
        self.broadcast_status(hub);
        self.broadcast_presence(hub);
        Ok(self.status())
    }

    pub fn set_locked(&self, hub: &Hub, locked: bool) -> Result<Value, String> {
        {
            let mut inner = lock(&self.inner);
            inner.persisted.locked = locked;
            self.save_locked(&inner.persisted)?;
        }
        self.broadcast_status(hub);
        Ok(self.status())
    }

    /// Generates a fresh invite token while keeping currently authorized visitors connected.
    pub fn rotate_token(&self, hub: &Hub) -> Result<Value, String> {
        {
            let mut inner = lock(&self.inner);
            let token = random_token(24);
            inner.persisted.invite_hash = sha256_hex(token.as_bytes());
            inner.persisted.invite_token = token;
            self.save_locked(&inner.persisted)?;
        }
        self.broadcast_status(hub);
        Ok(self.status())
    }

    /// Revokes one visitor immediately, disconnecting their WebSocket without affecting others.
    pub fn revoke_visitor(&self, hub: &Hub, visitor_id: &str) -> Result<Value, String> {
        {
            let mut inner = lock(&self.inner);
            let before = inner.persisted.visitors.len();
            inner.persisted.visitors.retain(|v| v.id != visitor_id);
            if inner.persisted.visitors.len() == before {
                return Err(format!("there is no visitor with id `{visitor_id}`"));
            }
            inner
                .presence
                .retain(|_, p| p.visitor_id.as_deref() != Some(visitor_id));
            self.save_locked(&inner.persisted)?;
        }
        hub.disconnect_visitor(visitor_id);
        self.broadcast_status(hub);
        self.broadcast_presence(hub);
        Ok(self.status())
    }

    /// Updates saved config without starting/stopping (e.g. when user edits fields while off).
    pub fn update_config(&self, hub: &Hub, params: &Value) -> Result<Value, String> {
        {
            let mut inner = lock(&self.inner);
            apply_config_patch(&mut inner.persisted.config, params)?;
            self.save_locked(&inner.persisted)?;
        }
        self.broadcast_status(hub);
        Ok(self.status())
    }

    pub fn shut_down(&self) {
        if let Some(running) = lock(&self.inner).running.take() {
            running.stop.cancel();
        }
    }
}

fn apply_config_patch(cfg: &mut ShareConfig, params: &Value) -> Result<(), String> {
    if let Some(mode) = params["mode"].as_str() {
        cfg.mode = match mode {
            "addr" | "address" => ShareMode::Addr,
            "url" => ShareMode::Url,
            other => {
                return Err(format!(
                    "unknown share mode `{other}` (use `addr` or `url`)"
                ));
            }
        };
    }
    if let Some(port) = params["port"].as_str() {
        cfg.port = port.trim().to_string();
    } else if let Some(port) = params["port"].as_u64() {
        cfg.port = port.to_string();
    }
    if let Some(https) = params["https"].as_bool() {
        cfg.https = https;
    }
    if let Some(url_kind) = params["url_kind"].as_str() {
        cfg.url_kind = match url_kind {
            "command" => UrlKind::Command,
            "static" => UrlKind::Static,
            other => {
                return Err(format!(
                    "unknown url_kind `{other}` (use `command` or `static`)"
                ));
            }
        };
    }
    if let Some(cmd) = params["publish_command"].as_str() {
        cfg.publish_command = cmd.trim().to_string();
    }
    if let Some(cmd) = params["unpublish_command"].as_str() {
        cfg.unpublish_command = cmd.trim().to_string();
    }
    if let Some(url) = params["static_url"].as_str() {
        cfg.static_url = url.trim().to_string();
    }
    if let Some(cert) = params.get("tls_cert") {
        cfg.tls_cert = cert
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
    }
    if let Some(key) = params.get("tls_key") {
        cfg.tls_key = key
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
    }
    Ok(())
}

/// Binds a dual-stack IPv6+IPv4 TCP listener (`[::]:port` with `IPV6_V6ONLY = 0`), falling back
/// to IPv4 `0.0.0.0:port` on hosts without IPv6 support.
async fn bind_dual_stack(port: u16) -> std::io::Result<TcpListener> {
    #[cfg(unix)]
    {
        if let Ok(listener) = bind_ipv6_dual_stack(port) {
            return Ok(listener);
        }
    }
    TcpListener::bind(("0.0.0.0", port)).await
}

#[cfg(unix)]
fn bind_ipv6_dual_stack(port: u16) -> std::io::Result<TcpListener> {
    use std::os::fd::FromRawFd;

    let fd = unsafe { libc::socket(libc::AF_INET6, libc::SOCK_STREAM, 0) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // Wrap immediately so any early return closes the socket cleanly.
    let std_listener = unsafe { std::net::TcpListener::from_raw_fd(fd) };
    // Never leak the listening socket into detached background commands.
    let _ = unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    let one: libc::c_int = 1;
    let zero: libc::c_int = 0;
    unsafe {
        let _ = libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_REUSEADDR,
            (&raw const one).cast::<libc::c_void>(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
        if libc::setsockopt(
            fd,
            libc::IPPROTO_IPV6,
            libc::IPV6_V6ONLY,
            (&raw const zero).cast::<libc::c_void>(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        ) != 0
        {
            return Err(std::io::Error::last_os_error());
        }
        let mut addr: libc::sockaddr_in6 = std::mem::zeroed();
        addr.sin6_family = libc::AF_INET6 as libc::sa_family_t;
        addr.sin6_port = port.to_be();
        if libc::bind(
            fd,
            (&raw const addr).cast::<libc::sockaddr>(),
            std::mem::size_of::<libc::sockaddr_in6>() as libc::socklen_t,
        ) != 0
        {
            return Err(std::io::Error::last_os_error());
        }
        if libc::listen(fd, 128) != 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    std_listener.set_nonblocking(true)?;
    TcpListener::from_std(std_listener)
}

/// Resolves a port specification (`9009`, `9001-9010`, `$PORT0`, `0`/`auto`) and binds it.
async fn bind_port(spec: &str) -> Result<(TcpListener, u16), String> {
    let spec = spec.trim();
    if spec.is_empty() || spec.eq_ignore_ascii_case("auto") || spec == "0" {
        let listener = bind_dual_stack(0)
            .await
            .map_err(|e| format!("cannot bind port 0: {e}"))?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        return Ok((listener, port));
    }
    let resolved = if let Some(var) = spec.strip_prefix('$') {
        std::env::var(var)
            .map_err(|_| format!("environment variable `{spec}` is not set"))?
            .trim()
            .to_string()
    } else {
        spec.to_string()
    };
    if let Some((start, end)) = resolved.split_once('-') {
        let lo: u16 = start
            .trim()
            .parse()
            .map_err(|_| format!("invalid port range `{resolved}`"))?;
        let hi: u16 = end
            .trim()
            .parse()
            .map_err(|_| format!("invalid port range `{resolved}`"))?;
        if lo == 0 || hi < lo || hi - lo > 200 {
            return Err(format!("invalid port range `{resolved}`"));
        }
        for port in lo..=hi {
            if let Ok(listener) = bind_dual_stack(port).await {
                return Ok((listener, port));
            }
        }
        return Err(format!("no free port available in range {lo}-{hi}"));
    }
    let port: u16 = resolved
        .parse()
        .map_err(|_| format!("invalid port `{resolved}`"))?;
    let listener = bind_dual_stack(port)
        .await
        .map_err(|e| format!("cannot bind port {port}: {e}"))?;
    let actual = listener.local_addr().map_err(|e| e.to_string())?.port();
    Ok((listener, actual))
}

async fn run_shell_command(command: &str) -> Result<String, String> {
    let mut cmd = tokio::process::Command::new("/bin/sh");
    cmd.arg("-lc")
        .arg(command)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let out = tokio::time::timeout(PUBLISH_TIMEOUT, cmd.output())
        .await
        .map_err(|_| {
            format!(
                "publish command timed out after {}s",
                PUBLISH_TIMEOUT.as_secs()
            )
        })?
        .map_err(|e| format!("cannot run publish command: {e}"))?;
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if !out.status.success() {
        let msg = combined.trim();
        return Err(if msg.is_empty() {
            format!("publish command exited with {}", out.status)
        } else {
            msg.chars().take(300).collect()
        });
    }
    Ok(combined)
}

async fn run_publish_command(template: &str, port: u16) -> Result<String, String> {
    let rendered = template.replace("{port}", &port.to_string());
    let output = run_shell_command(&rendered).await?;
    extract_url(&output).ok_or_else(|| {
        format!(
            "publish command did not print an http:// or https:// URL (output: {})",
            output.trim().chars().take(200).collect::<String>()
        )
    })
}

/// Extracts the first `https://` (preferred) or `http://` URL from command output.
pub fn extract_url(output: &str) -> Option<String> {
    let re = Regex::new(r#"https?://[^\s"'<>|`│\x1b]+"#).ok()?;
    let mut http_fallback = None;
    for m in re.find_iter(output) {
        let cleaned = m
            .as_str()
            .trim_end_matches(['.', ',', ';', ')', ']', '}'])
            .trim_end_matches('/')
            .to_string();
        if cleaned.starts_with("https://") {
            return Some(cleaned);
        }
        if http_fallback.is_none() {
            http_fallback = Some(cleaned);
        }
    }
    http_fallback
}

/// Best-effort non-loopback local IPv4 address using the routing table (sends no packet).
pub fn detect_local_ip() -> Option<String> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect(SocketAddr::from(([8, 8, 8, 8], 80))).ok()?;
    let addr = sock.local_addr().ok()?.ip();
    match addr {
        IpAddr::V4(v4) if !v4.is_loopback() => Some(v4.to_string()),
        _ => None,
    }
}

pub fn host_label() -> String {
    if let Ok(name) = std::env::var("HOSTNAME")
        && !name.trim().is_empty()
    {
        return name.trim().to_string();
    }
    let mut buf = [0u8; 256];
    let ok = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) } == 0;
    if ok {
        let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        let name = String::from_utf8_lossy(&buf[..len]).trim().to_string();
        if !name.is_empty() {
            return name;
        }
    }
    "Iris Host".into()
}

fn build_tls_acceptor(home: &Home, config: &ShareConfig) -> Result<TlsAcceptor, String> {
    let (cert_path, key_path) = match (&config.tls_cert, &config.tls_key) {
        (Some(c), Some(k)) => (PathBuf::from(c), PathBuf::from(k)),
        _ => ensure_self_signed_cert(home)?,
    };
    load_tls_acceptor(&cert_path, &key_path)
}

fn ensure_self_signed_cert(home: &Home) -> Result<(PathBuf, PathBuf), String> {
    home.ensure().map_err(|e| e.to_string())?;
    let cert = home.run().join("share-cert.pem");
    let key = home.run().join("share-key.pem");
    if cert.is_file() && key.is_file() {
        return Ok((cert, key));
    }
    let mut san = String::from("DNS:localhost,IP:127.0.0.1");
    if let Some(lan) = detect_local_ip()
        && lan != "127.0.0.1"
    {
        san.push_str(&format!(",IP:{lan}"));
    }
    let cnf = home.run().join("share-openssl.cnf");
    let config = format!(
        "[req]\n\
         distinguished_name = dn\n\
         x509_extensions = v3_ext\n\
         prompt = no\n\
         [dn]\n\
         CN = iris-share\n\
         [v3_ext]\n\
         basicConstraints = CA:FALSE\n\
         keyUsage = digitalSignature, keyEncipherment\n\
         extendedKeyUsage = serverAuth\n\
         subjectAltName = {san}\n"
    );
    std::fs::write(&cnf, config).map_err(|e| format!("cannot write openssl config: {e}"))?;
    let status = std::process::Command::new("openssl")
        .args([
            "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "365", "-config",
        ])
        .arg(&cnf)
        .args(["-extensions", "v3_ext", "-keyout"])
        .arg(&key)
        .arg("-out")
        .arg(&cert)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .output()
        .map_err(|e| format!("self-signed HTTPS requires `openssl`: {e}"))?;
    let _ = std::fs::remove_file(&cnf);
    if !status.status.success() {
        return Err(format!(
            "openssl failed generating self-signed certificate: {}",
            String::from_utf8_lossy(&status.stderr).trim()
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600));
    }
    Ok((cert, key))
}

fn load_tls_acceptor(cert_path: &Path, key_path: &Path) -> Result<TlsAcceptor, String> {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(cert_path)
        .map_err(|e| format!("cannot read TLS cert {}: {e}", cert_path.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("invalid TLS cert {}: {e}", cert_path.display()))?;
    if certs.is_empty() {
        return Err(format!("no certificates found in {}", cert_path.display()));
    }
    let key = PrivateKeyDer::from_pem_file(key_path)
        .map_err(|e| format!("cannot read TLS private key {}: {e}", key_path.display()))?;
    let cfg = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| format!("invalid TLS configuration: {e}"))?;
    Ok(TlsAcceptor::from(Arc::new(cfg)))
}

// ------------------------------------------------------------------ crypto primitives (zero extra crates)

/// Cryptographically secure URL-safe random token (`num_bytes` bytes of OS entropy).
pub fn random_token(num_bytes: usize) -> String {
    let mut bytes = vec![0u8; num_bytes];
    let mut filled = false;
    if let Ok(mut f) = std::fs::File::open("/dev/urandom")
        && f.read_exact(&mut bytes).is_ok()
    {
        filled = true;
    }
    if !filled {
        // Fallback entropy only if /dev/urandom is unavailable (should never happen on Unix).
        let seed = util::unix_millis().to_le_bytes();
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = seed[i % seed.len()] ^ ((i as u8).wrapping_mul(31));
        }
    }
    base64url(&bytes)
}

fn base64url(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let a = chunk[0] as u32;
        let b = *chunk.get(1).unwrap_or(&0) as u32;
        let c = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (a << 16) | (b << 8) | c;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 63) as usize] as char);
        }
    }
    out
}

pub fn base64_std(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let a = chunk[0] as u32;
        let b = *chunk.get(1).unwrap_or(&0) as u32;
        let c = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (a << 16) | (b << 8) | c;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// Constant-time string comparison.
pub fn ct_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// FIPS 180-4 SHA-256 hex digest.
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64) * 8;
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for block in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    let mut out = String::with_capacity(64);
    for word in h {
        out.push_str(&format!("{word:08x}"));
    }
    out
}

/// FIPS 180-4 SHA-1 digest, used exclusively for the RFC 6455 WebSocket handshake.
pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64) * 8;
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for block in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

/// Agent-facing `ShareService` backed by `Hub`.
pub struct HubShare(pub Arc<Hub>);

impl crate::tools::share::ShareService for HubShare {
    fn status(&self) -> Value {
        self.0.share.status()
    }

    fn start(
        &self,
        patch: Option<Value>,
    ) -> crate::tools::share::BoxFuture<'_, Result<Value, String>> {
        let hub = self.0.clone();
        Box::pin(async move { hub.share.start(&hub, patch.as_ref()).await })
    }

    fn stop(&self) -> crate::tools::share::BoxFuture<'_, Result<Value, String>> {
        let hub = self.0.clone();
        Box::pin(async move { hub.share.stop(&hub).await })
    }

    fn lock(&self, locked: bool) -> Result<Value, String> {
        self.0.share.set_locked(&self.0, locked)
    }

    fn rotate(&self) -> Result<Value, String> {
        self.0.share.rotate_token(&self.0)
    }

    fn revoke(&self, visitor_id: &str) -> Result<Value, String> {
        self.0.share.revoke_visitor(&self.0, visitor_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_and_sha1_match_standard_vectors() {
        // FIPS 180-4 "abc"
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // RFC 6455 Section 1.3 handshake accept vector
        let accept = base64_std(&sha1(
            b"dGhlIHNhbXBsZSBub25jZQ==258EAFA5-E914-47DA-95CA-C5AB0DC85B11",
        ));
        assert_eq!(accept, "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
        assert!(ct_eq("abc", "abc"));
        assert!(!ct_eq("abc", "abd"));
        assert!(!ct_eq("abc", "ab"));
    }

    #[test]
    fn extract_url_prefers_https_and_strips_decoration() {
        let noisy =
            "│ Local: http://127.0.0.1:9009 │\n│ Public: https://box-9009.dev.example.net/ │";
        assert_eq!(
            extract_url(noisy).as_deref(),
            Some("https://box-9009.dev.example.net")
        );
        assert_eq!(
            extract_url("ready at http://10.0.0.5:9009.").as_deref(),
            Some("http://10.0.0.5:9009")
        );
        assert_eq!(extract_url("no link here"), None);
    }

    #[test]
    fn redeem_rate_limits_and_revokes_individually() {
        let dir = tempfile::tempdir().unwrap();
        let hub = Hub::new(Home::new(dir.path().to_path_buf()));
        let token = {
            let mut inner = lock(&hub.share.inner);
            let t = "secret-invite-token-1234567890".to_string();
            inner.persisted.invite_token = t.clone();
            inner.persisted.invite_hash = sha256_hex(t.as_bytes());
            inner.running = Some(RunningServer {
                port: 9009,
                base_url: "https://host.example.test".into(),
                https: true,
                stop: CancellationToken::new(),
            });
            t
        };

        // 5 bad attempts trigger 429 lockout for that IP.
        for _ in 0..MAX_FAILS {
            let err = hub
                .share
                .redeem_invite(&hub, "1.2.3.4", "wrong", "Mallory")
                .unwrap_err();
            assert_eq!(err.0, 401);
        }
        let locked = hub
            .share
            .redeem_invite(&hub, "1.2.3.4", &token, "Mallory")
            .unwrap_err();
        assert_eq!(locked.0, 429);

        // Another IP with the valid token succeeds and gets a unique cookie.
        let (alice, alice_cookie, secure) = hub
            .share
            .redeem_invite(&hub, "10.0.0.2", &token, "Alice")
            .unwrap();
        assert!(secure);
        assert_eq!(alice.name, "Alice");
        assert_eq!(
            hub.share.authenticate_cookie(&alice_cookie).unwrap().id,
            alice.id
        );

        let (bob, bob_cookie, _) = hub
            .share
            .redeem_invite(&hub, "10.0.0.3", &token, "Bob")
            .unwrap();

        // Locking blocks new redemptions while keeping Alice & Bob authenticated.
        hub.share.set_locked(&hub, true).unwrap();
        let err = hub
            .share
            .redeem_invite(&hub, "10.0.0.4", &token, "Carol")
            .unwrap_err();
        assert_eq!(err.0, 403);
        assert!(hub.share.authenticate_cookie(&alice_cookie).is_some());

        // Revoking Bob invalidates only Bob; Alice stays valid.
        hub.share.revoke_visitor(&hub, &bob.id).unwrap();
        assert!(hub.share.authenticate_cookie(&bob_cookie).is_none());
        assert!(hub.share.authenticate_cookie(&alice_cookie).is_some());

        // Rotating token keeps Alice connected while invalidating the old token.
        hub.share.set_locked(&hub, false).unwrap();
        hub.share.rotate_token(&hub).unwrap();
        assert!(hub.share.authenticate_cookie(&alice_cookie).is_some());
        let old = hub
            .share
            .redeem_invite(&hub, "10.0.0.5", &token, "Dave")
            .unwrap_err();
        assert_eq!(old.0, 401);
    }

    #[tokio::test]
    async fn bind_dual_stack_sets_cloexec_and_auto_restore_retries_transient_in_use() {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            let holder = bind_dual_stack(0).await.unwrap();
            let flags = unsafe { libc::fcntl(holder.as_raw_fd(), libc::F_GETFD) };
            assert!(
                flags >= 0 && (flags & libc::FD_CLOEXEC) != 0,
                "listener socket must have FD_CLOEXEC set so child commands cannot inherit it"
            );
            let port = holder.local_addr().unwrap().port();

            let temp = tempfile::tempdir().unwrap();
            let home = Home::new(temp.path().to_path_buf());
            let hub = Hub::new(home);
            {
                let mut inner = lock(&hub.share.inner);
                inner.persisted.active = true;
                inner.persisted.config.mode = ShareMode::Addr;
                inner.persisted.config.port = port.to_string();
            }

            // Start auto_restore while `holder` still occupies the port, then drop `holder`
            // after 350ms (simulating an older `irisd` finishing its shutdown window).
            hub.share.auto_restore(hub.clone());
            tokio::time::sleep(Duration::from_millis(350)).await;
            drop(holder);

            for _ in 0..40 {
                if hub.share.status()["active"] == true {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            assert_eq!(hub.share.status()["active"], true);
            assert_eq!(hub.share.status()["port"], port);
            hub.share.shut_down();
        }
    }

    #[tokio::test]
    async fn disconnected_visitor_presence_update_never_creates_zombie_owner() {
        let temp = tempfile::tempdir().unwrap();
        let hub = Hub::new(Home::new(temp.path().to_path_buf()));

        // Web client ids must stay within JavaScript Number.MAX_SAFE_INTEGER (2^53 - 1).
        const JS_MAX_SAFE_INT: u64 = (1u64 << 53) - 1;
        const {
            assert!(super::super::web::WEB_CLIENT_BASE < JS_MAX_SAFE_INT);
            assert!(super::super::web::WEB_CLIENT_BASE + 1_000_000 < JS_MAX_SAFE_INT);
        }

        let web_client = super::super::web::WEB_CLIENT_BASE + 7;
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let visitor = WebVisitor {
            id: "v-test".into(),
            name: "Alice".into(),
        };
        hub.connect_visitor(web_client, tx, visitor.clone(), CancellationToken::new());
        hub.share
            .register_visitor_presence(&hub, web_client, &visitor);
        assert_eq!(
            hub.share.presence_json()["online"]
                .as_array()
                .unwrap()
                .len(),
            1
        );

        // Simulate disconnect + remove_presence followed by a late presence.update.
        hub.disconnect(web_client);
        hub.share.remove_presence(&hub, web_client);
        super::super::methods::serve_request(
            &hub,
            web_client,
            json!({"id": 99, "method": "presence.update", "params": {"session_id": "s1", "view": "session"}}),
        )
        .await;

        let online = hub.share.presence_json()["online"]
            .as_array()
            .unwrap()
            .clone();
        assert!(
            online.is_empty(),
            "disconnected visitor must not re-enter presence as a zombie Owner: {online:?}"
        );
    }
}
