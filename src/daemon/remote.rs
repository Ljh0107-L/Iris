//! Hosts reached over SSH. This daemon installs and updates `irisd` there,
//! passes the interface's requests to it and its events back, and connects
//! again when the line drops. The daemon on the host keeps working when this
//! one goes away.
//!
//! A conversation on a host is known here as `host~id`, a terminal as
//! `host~number`; everything else about a request is passed on as it is.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::config::Provider;

use super::PROTOCOL;
use super::forward::{Forwarder, PLACEHOLDER};
use super::host::lock;
use super::hub::Hub;
use super::ssh;

/// Separates a host's name from an id on it.
pub const SEPARATOR: char = '~';
/// Where `irisd` and its data live on a host unless said otherwise.
const DEFAULT_HOME: &str = "$HOME/.iris";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(90);
const LONGEST_WAIT: Duration = Duration::from_secs(30);

/// How a host reaches the model services.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Route {
    /// Directly where the host can, through this computer where it cannot.
    #[default]
    Auto,
    Direct,
    /// Always through this computer.
    Forward,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostConfig {
    /// What the host is called here, and in the ids of its conversations.
    pub name: String,
    /// What `ssh` is given, if not `name`: `user@host` for one added by hand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_file: Option<String>,
    #[serde(default)]
    pub route: Route,
    /// The data directory on the host, if not `~/.iris`.
    #[serde(default)]
    pub directory: Option<String>,
    /// Whether the host is switched on: connected now and when the app starts.
    #[serde(default)]
    pub connect: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Disconnected,
    Connecting,
    Connected,
    Reconnecting,
    Failed,
}

#[derive(Clone)]
struct State {
    status: Status,
    /// Why it failed or is reconnecting, or something worth knowing.
    message: String,
    /// Model services whose requests go through this computer.
    forwarded: Vec<String>,
    user_home: String,
    platform: String,
    /// Checksum of the local `irisd` build last deployed to this host.
    wanted_build: String,
    /// The conversations there, as last heard, already renamed.
    sessions: Vec<Value>,
    share_active: bool,
    share_online: usize,
}

/// Where a reply from the host goes.
enum Waiting {
    /// To a client of this daemon, under the id it used.
    Client {
        client: u64,
        id: Value,
        method: String,
    },
    Here(oneshot::Sender<Result<Value, String>>),
}

#[derive(Clone)]
struct Link {
    out: mpsc::UnboundedSender<String>,
    waiting: Arc<Mutex<HashMap<u64, Waiting>>>,
    next: Arc<AtomicU64>,
    /// The port on the host that leads back to the forwarder.
    tunnel: Option<u16>,
}

impl Link {
    fn send(&self, method: &str, params: Value, waiting: Waiting) {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        lock(&self.waiting).insert(id, waiting);
        let _ = self
            .out
            .send(json!({"id": id, "method": method, "params": params}).to_string());
    }

    async fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        let (sender, receiver) = oneshot::channel();
        self.send(method, params, Waiting::Here(sender));
        tokio::time::timeout(REQUEST_TIMEOUT, receiver)
            .await
            .map_err(|_| format!("the host did not answer `{method}` in time"))?
            .map_err(|_| "the connection to the host was lost".to_string())?
    }
}

struct Remote {
    config: Mutex<HostConfig>,
    state: Mutex<State>,
    link: Mutex<Option<Link>>,
    /// Ends the task that keeps the connection.
    stop: Mutex<Option<CancellationToken>>,
    /// Held while the host is given its settings, so they arrive in order.
    configuring: tokio::sync::Mutex<()>,
}

#[derive(Default)]
pub struct Remotes {
    hosts: Mutex<BTreeMap<String, Arc<Remote>>>,
    forwarder: tokio::sync::Mutex<Option<Forwarder>>,
}

fn file(hub: &Hub) -> PathBuf {
    hub.home.root().join("hosts.json")
}

fn prefixed(host: &str, id: &str) -> String {
    format!("{host}{SEPARATOR}{id}")
}

/// Splits `host~id` into its parts.
pub fn split(id: &str) -> Option<(&str, &str)> {
    id.split_once(SEPARATOR)
}

/// Renames the ids in a conversation's info.
fn rename_info(host: &str, info: &mut Value) {
    for key in ["id", "forked_from", "parent_id"] {
        if let Some(id) = info[key].as_str() {
            info[key] = json!(prefixed(host, id));
        }
    }
    if info.is_object() {
        info["host"] = json!(host);
    }
}

fn rename_term(host: &str, value: &mut Value) {
    if let Some(term) = value["term"].as_u64() {
        value["term"] = json!(prefixed(host, &term.to_string()));
    }
}

fn rename_cron(host: &str, value: &mut Value) {
    if let Some(session_id) = value["session_id"].as_str() {
        value["session_id"] = json!(prefixed(host, session_id));
    }
}

fn rename_team_msg(host: &str, value: &mut Value) {
    if let Some(sid) = value["session_id"].as_str() {
        value["session_id"] = json!(prefixed(host, sid));
    }
}

fn rename_share(host: &str, value: &mut Value) {
    if let Some(obj) = value.as_object_mut() {
        obj.insert("host".into(), json!(host));
        if let Some(visitors) = obj.get_mut("visitors").and_then(Value::as_array_mut) {
            for v in visitors {
                if let Some(sid) = v["session_id"].as_str() {
                    v["session_id"] = json!(prefixed(host, sid));
                }
            }
        }
    }
}

fn rename_presence(host: &str, value: &mut Value) {
    if let Some(obj) = value.as_object_mut() {
        obj.insert("host".into(), json!(host));
        if let Some(list) = obj.get_mut("online").and_then(Value::as_array_mut) {
            for item in list {
                for key in ["session_id", "typing_session"] {
                    if let Some(sid) = item[key].as_str() {
                        item[key] = json!(prefixed(host, sid));
                    }
                }
            }
        }
    }
}

/// Renames whatever in a result names a conversation or a terminal.
fn rename_result(host: &str, method: &str, result: &mut Value) {
    match method {
        "sessions.create" | "sessions.spawn" | "session.fork" | "session.update"
        | "session.updateMeta" => rename_info(host, result),
        "session.open" => rename_info(host, &mut result["info"]),
        "terminal.open" => rename_term(host, result),
        "terminal.list" => result
            .as_array_mut()
            .into_iter()
            .flatten()
            .for_each(|item| rename_term(host, item)),
        "cron.list" => result
            .as_array_mut()
            .into_iter()
            .flatten()
            .for_each(|item| rename_cron(host, item)),
        "cron.toggle" => rename_cron(host, result),
        "team.list" => result
            .as_array_mut()
            .into_iter()
            .flatten()
            .for_each(|item| rename_team_msg(host, item)),
        "team.send" => rename_team_msg(host, result),
        "share.status" | "share.start" | "share.stop" | "share.config" | "share.lock"
        | "share.rotate" | "share.revoke" => rename_share(host, result),
        "presence.get" => rename_presence(host, result),
        _ => {}
    }
}

impl HostConfig {
    fn destination(&self) -> ssh::Destination {
        ssh::Destination {
            address: self.address.clone().unwrap_or_else(|| self.name.clone()),
            port: self.port,
            identity_file: self.identity_file.clone(),
        }
    }
}

/// A name that can be part of an id and be given to `ssh`.
fn usable_name(name: &str) -> bool {
    ssh::valid_target(name)
}

impl Remote {
    fn snapshot(&self) -> Value {
        let config = lock(&self.config).clone();
        let state = lock(&self.state);
        json!({
            "name": config.name,
            "address": config.address,
            "port": config.port,
            "identity_file": config.identity_file,
            "enabled": config.connect,
            "route": config.route,
            "directory": config.directory,
            "status": state.status,
            "message": state.message,
            "forwarded": state.forwarded,
            "user_home": state.user_home,
            "platform": state.platform,
            "share_active": state.share_active,
            "share_online": state.share_online,
        })
    }

    fn name(&self) -> String {
        lock(&self.config).name.clone()
    }

    fn link(&self) -> Result<Link, String> {
        lock(&self.link)
            .clone()
            .ok_or_else(|| format!("{} is not connected", self.name()))
    }

    fn change(&self, hub: &Hub, change: impl FnOnce(&mut State)) {
        change(&mut lock(&self.state));
        hub.broadcast(&json!({"event": "hosts", "data": hub.remotes.list()}));
    }

    /// Stops keeping the connection and closes it.
    fn disconnect(&self) {
        if let Some(stop) = lock(&self.stop).take() {
            stop.cancel();
        }
        lock(&self.link).take();
    }
}

impl Remotes {
    pub fn list(&self) -> Value {
        json!(
            lock(&self.hosts)
                .values()
                .map(|remote| remote.snapshot())
                .collect::<Vec<_>>()
        )
    }

    fn get(&self, name: &str) -> Result<Arc<Remote>, String> {
        lock(&self.hosts)
            .get(name)
            .cloned()
            .ok_or_else(|| format!("there is no host named {name}"))
    }

    fn all(&self) -> Vec<Arc<Remote>> {
        lock(&self.hosts).values().cloned().collect()
    }

    fn save(&self, hub: &Hub) -> Result<(), String> {
        let configs: Vec<HostConfig> = self
            .all()
            .iter()
            .map(|remote| lock(&remote.config).clone())
            .collect();
        hub.home.ensure().map_err(|error| error.to_string())?;
        let target = file(hub);
        let draft = target.with_extension("tmp");
        std::fs::write(
            &draft,
            serde_json::to_vec_pretty(&configs).map_err(|e| e.to_string())?,
        )
        .and_then(|()| std::fs::rename(&draft, &target))
        .map_err(|error| error.to_string())
    }

    /// Reads the saved hosts and connects to those that were connected.
    pub fn restore(hub: &Arc<Hub>) {
        let configs: Vec<HostConfig> = std::fs::read(file(hub))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        for config in configs {
            if !ssh::valid_target(&config.name) {
                continue;
            }
            let connect = config.connect;
            let name = config.name.clone();
            lock(&hub.remotes.hosts).insert(name.clone(), new_remote(config));
            if connect {
                let _ = hub.remotes.connect(hub, &name);
            }
        }
    }

    /// Adds a host, or changes one that is there. What is not given stays.
    pub fn add(&self, hub: &Arc<Hub>, params: &Value) -> Result<(), String> {
        let name = params["name"].as_str().unwrap_or_default().trim();
        let given = |key: &str| {
            params[key]
                .as_str()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        };
        let address = given("address").filter(|address| address != name);
        if !usable_name(name) || address.as_deref().is_some_and(|a| !ssh::valid_target(a)) {
            return Err("enter a host from your SSH configuration, or user@host".into());
        }
        let route: Route = match params.get("route") {
            Some(Value::Null) | None => Route::default(),
            Some(value) => {
                serde_json::from_value(value.clone()).map_err(|_| "unknown route".to_string())?
            }
        };
        let directory = given("directory");
        if directory
            .as_deref()
            .is_some_and(|d| !d.starts_with('/') || d.contains('\n'))
        {
            return Err("the folder on the host must be an absolute path".into());
        }
        let port = match &params["port"] {
            Value::Null => None,
            Value::String(text) if text.trim().is_empty() => None,
            value => Some(
                value
                    .as_u64()
                    .or_else(|| value.as_str()?.trim().parse().ok())
                    .and_then(|port| u16::try_from(port).ok())
                    .filter(|port| *port > 0)
                    .ok_or("the port must be a number from 1 to 65535")?,
            ),
        };
        let identity_file = given("identity_file");
        if identity_file
            .as_deref()
            .is_some_and(|file| file.starts_with('-') || file.contains('\n'))
        {
            return Err("name the key file by its path".into());
        }
        let config = HostConfig {
            name: name.to_string(),
            address,
            port,
            identity_file,
            route,
            directory,
            connect: true,
        };
        {
            let mut hosts = lock(&self.hosts);
            if let Some(old) = hosts.remove(name) {
                old.disconnect();
            }
            hosts.insert(name.to_string(), new_remote(config));
        }
        self.save(hub)?;
        self.connect(hub, name)
    }

    /// Forgets a host. What runs there keeps running.
    pub fn remove(&self, hub: &Arc<Hub>, name: &str) -> Result<(), String> {
        self.get(name)?.disconnect();
        lock(&self.hosts).remove(name);
        self.save(hub)?;
        hub.broadcast(&json!({"event": "hosts", "data": self.list()}));
        hub.sessions_changed();
        Ok(())
    }

    pub fn connect(&self, hub: &Arc<Hub>, name: &str) -> Result<(), String> {
        let remote = self.get(name)?;
        lock(&remote.config).connect = true;
        self.save(hub)?;
        let mut stop = lock(&remote.stop);
        if stop.as_ref().is_some_and(|stop| !stop.is_cancelled()) {
            return Ok(());
        }
        let token = CancellationToken::new();
        *stop = Some(token.clone());
        drop(stop);
        tokio::spawn(keep(Arc::downgrade(hub), remote, token));
        Ok(())
    }

    /// Closes the connection on purpose. What runs there keeps running.
    pub fn disconnect(&self, hub: &Arc<Hub>, name: &str) -> Result<(), String> {
        let remote = self.get(name)?;
        lock(&remote.config).connect = false;
        self.save(hub)?;
        remote.disconnect();
        remote.change(hub, |state| {
            state.status = Status::Disconnected;
            state.message.clear();
        });
        hub.sessions_changed();
        Ok(())
    }

    /// Closes every connection, when this daemon ends.
    pub fn close_all(&self) {
        for remote in self.all() {
            remote.disconnect();
        }
    }

    /// The conversations on every host, as last heard.
    pub fn sessions(&self) -> Vec<Value> {
        self.all()
            .iter()
            .flat_map(|remote| {
                let state = lock(&remote.state);
                let offline = state.status != Status::Connected;
                state
                    .sessions
                    .iter()
                    .map(|session| {
                        let mut session = session.clone();
                        if offline {
                            session["offline"] = json!(true);
                            session["running"] = json!(false);
                            session["waiting"] = json!(false);
                        }
                        session
                    })
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    /// Passes a client's request to a host. The reply goes straight back to
    /// the client, in order with the host's events.
    pub fn pass(
        &self,
        host: &str,
        client: u64,
        id: Value,
        method: &str,
        params: Value,
    ) -> Result<(), String> {
        let link = self.get(host)?.link()?;
        link.send(
            method,
            params,
            Waiting::Client {
                client,
                id,
                method: method.to_string(),
            },
        );
        Ok(())
    }

    /// Asks a host something on this daemon's own behalf.
    pub async fn call(&self, host: &str, method: &str, params: Value) -> Result<Value, String> {
        self.get(host)?.link()?.call(method, params).await
    }

    pub fn connected(&self) -> Vec<String> {
        self.all()
            .iter()
            .filter(|remote| lock(&remote.link).is_some())
            .map(|remote| remote.name())
            .collect()
    }

    async fn forwarder(&self, hub: &Arc<Hub>) -> Result<Forwarder, String> {
        let mut slot = self.forwarder.lock().await;
        if let Some(forwarder) = slot.as_ref() {
            return Ok(forwarder.clone());
        }
        let forwarder = Forwarder::start(Arc::downgrade(hub))
            .await
            .map_err(|error| format!("cannot forward model requests: {error}"))?;
        *slot = Some(forwarder.clone());
        Ok(forwarder)
    }

    /// Gives every connected host the model services again, after a change.
    pub fn settings_changed(&self, hub: &Arc<Hub>) {
        for remote in self.all() {
            if let Ok(link) = remote.link() {
                let hub = hub.clone();
                tokio::spawn(async move {
                    if let Err(error) = configure(&hub, &remote, &link).await {
                        remote.change(&hub, |state| state.message = error);
                    }
                });
            }
        }
    }
}

fn new_remote(config: HostConfig) -> Arc<Remote> {
    Arc::new(Remote {
        config: Mutex::new(config),
        state: Mutex::new(State {
            status: Status::Disconnected,
            message: String::new(),
            forwarded: Vec::new(),
            user_home: String::new(),
            platform: String::new(),
            wanted_build: String::new(),
            sessions: Vec::new(),
            share_active: false,
            share_online: 0,
        }),
        link: Mutex::new(None),
        stop: Mutex::new(None),
        configuring: tokio::sync::Mutex::new(()),
    })
}

/// Keeps a connection to a host until told to stop. The first failure is
/// reported and left to the user; a connection that drops is made again.
async fn keep(hub: Weak<Hub>, remote: Arc<Remote>, stop: CancellationToken) {
    let mut worked = false;
    let mut wait = Duration::from_secs(1);
    loop {
        let attempt = {
            let Some(hub) = hub.upgrade() else { return };
            if !worked {
                remote.change(&hub, |state| {
                    state.status = Status::Connecting;
                    state.message.clear();
                });
            }
            tokio::select! {
                _ = stop.cancelled() => return,
                attempt = tokio::time::timeout(CONNECT_TIMEOUT, connect(&hub, &remote, &stop, worked)) => {
                    attempt.unwrap_or_else(|_| Err("connecting took too long".into()))
                }
            }
        };
        let problem = match attempt {
            Ok(lost) => {
                worked = true;
                wait = Duration::from_secs(1);
                tokio::select! {
                    _ = stop.cancelled() => return,
                    reason = lost => reason.unwrap_or_else(|_| "the connection was lost".into()),
                }
            }
            Err(error) => error,
        };
        {
            let Some(hub) = hub.upgrade() else { return };
            if stop.is_cancelled() {
                return;
            }
            lock(&remote.link).take();
            let status = if worked {
                Status::Reconnecting
            } else {
                stop.cancel();
                Status::Failed
            };
            remote.change(&hub, |state| {
                state.status = status;
                state.message = problem;
            });
            hub.sessions_changed();
        }
        tokio::select! {
            _ = stop.cancelled() => return,
            _ = tokio::time::sleep(wait) => {}
        }
        wait = (wait * 2).min(LONGEST_WAIT);
    }
}

/// POSIX `cksum`, which every host has: whether its `irisd` is this one.
pub fn checksum(bytes: &[u8]) -> String {
    let mut table = [0u32; 256];
    for (index, entry) in table.iter_mut().enumerate() {
        let mut value = (index as u32) << 24;
        for _ in 0..8 {
            value = if value & 0x8000_0000 != 0 {
                (value << 1) ^ 0x04C1_1DB7
            } else {
                value << 1
            };
        }
        *entry = value;
    }
    let step = |crc: u32, byte: u8| (crc << 8) ^ table[(((crc >> 24) as u8) ^ byte) as usize];
    let mut crc = bytes.iter().fold(0, |crc, byte| step(crc, *byte));
    let mut length = bytes.len() as u64;
    while length > 0 {
        crc = step(crc, length as u8);
        length >>= 8;
    }
    format!("{} {}", !crc, bytes.len())
}

/// What `uname -sm` prints on this computer.
fn local_platform() -> &'static str {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "Darwin arm64",
        ("macos", "x86_64") => "Darwin x86_64",
        ("linux", "x86_64") => "Linux x86_64",
        ("linux", "aarch64") => "Linux aarch64",
        _ => "unknown",
    }
}

/// The `irisd` to install on a host of `platform`.
fn build_for(platform: &str) -> Result<PathBuf, String> {
    let own = std::env::current_exe().map_err(|error| error.to_string())?;
    if platform == local_platform() {
        return Ok(own);
    }
    let name = format!("irisd-{}", platform.to_lowercase().replace(' ', "-"));
    let folder = std::env::var_os("IRIS_REMOTE_BUILDS").map_or_else(
        || own.parent().map(|p| p.join("remote")).unwrap_or_default(),
        PathBuf::from,
    );
    let build = folder.join(&name);
    if build.is_file() {
        Ok(build)
    } else {
        Err(format!(
            "this copy of Iris has no irisd for {platform} (it looked for {})",
            build.display()
        ))
    }
}

/// Cached `(size, mtime, cksum)` of local `irisd` builds so reconnects do not
/// re-read and CRC megabytes of binary on every check.
fn build_checksum(path: &Path) -> Result<String, String> {
    type Cache = HashMap<PathBuf, (u64, Option<SystemTime>, String)>;
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    let meta = std::fs::metadata(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let key = (meta.len(), meta.modified().ok());
    let map = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some((len, mtime, sum)) = lock(map).get(path)
        && (*len, *mtime) == key
    {
        return Ok(sum.clone());
    }
    let bytes = std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let sum = checksum(&bytes);
    lock(map).insert(path.to_path_buf(), (key.0, key.1, sum.clone()));
    Ok(sum)
}

/// Installs `irisd` on the host if it is missing or different. Returns the
/// host's platform, home folder and the checksum it should be running.
async fn deploy(
    host: &ssh::Destination,
    directory: &str,
    step: &(dyn Fn(&str) + Sync),
) -> Result<(String, String, String), String> {
    let probe = format!(
        "set -e; d={directory}; uname -sm; printf '%s\\n' \"$HOME\"; if [ -x \"$d/bin/irisd\" ]; then cksum < \"$d/bin/irisd\"; else echo none; fi"
    );
    let printed = ssh::run(host, &probe, None).await?;
    let lines: Vec<&str> = printed.lines().map(str::trim).collect();
    // A login script may print first: the answers are the last three lines.
    let [.., platform, home, installed] = lines.as_slice() else {
        return Err(format!("the host gave an unexpected answer:\n{printed}"));
    };
    let build = build_for(platform)?;
    let build_for_sum = build.clone();
    let wanted = tokio::task::spawn_blocking(move || build_checksum(&build_for_sum))
        .await
        .map_err(|e| e.to_string())??;
    let installed: Vec<&str> = installed.split_whitespace().collect();
    if installed.join(" ") != wanted {
        let build_for_read = build.clone();
        let bytes = tokio::task::spawn_blocking(move || {
            std::fs::read(&build_for_read)
                .map_err(|error| format!("{}: {error}", build_for_read.display()))
        })
        .await
        .map_err(|e| e.to_string())??;
        step(&format!(
            "Installing irisd ({} MB)…",
            bytes.len().div_ceil(1 << 20)
        ));
        // Written beside and renamed over, so a running copy is untouched.
        let install = format!(
            "set -e; umask 077; d={directory}; mkdir -p \"$d/bin\"; cat > \"$d/bin/irisd.new\"; chmod 700 \"$d/bin/irisd.new\"; mv -f \"$d/bin/irisd.new\" \"$d/bin/irisd\""
        );
        ssh::run(host, &install, Some(&bytes))
            .await
            .map_err(|error| format!("could not install irisd on the host: {error}"))?;
    }
    Ok((platform.to_string(), home.to_string(), wanted))
}

/// The port in `Allocated port 40000 for remote forward to ...`.
fn allocated_port(line: &str) -> Option<u16> {
    line.strip_prefix("Allocated port ")?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

/// Runs `irisd attach` over SSH. The receiver fires, with the reason, when
/// the connection ends.
async fn attach(
    hub: &Arc<Hub>,
    remote: &Arc<Remote>,
    host: &ssh::Destination,
    directory: &str,
    forward_to: Option<u16>,
    stop: &CancellationToken,
) -> Result<(Link, oneshot::Receiver<String>), String> {
    let script = format!("d={directory}; IRIS_HOME=\"$d\" exec \"$d/bin/irisd\" attach");
    // Through a login shell, so commands find the programs the user's find.
    let login = format!("exec sh -c {}", ssh::quote(&script));
    let outer = format!(
        "sh -c {} {}",
        ssh::quote("exec \"${SHELL:-/bin/sh}\" -lc \"$0\""),
        ssh::quote(&login)
    );
    let mut command = host.command();
    // Compress the JSON-lines stream on the long-lived tunnel.
    command.arg("-T").arg("-C");
    if let Some(port) = forward_to {
        command
            .arg("-o")
            .arg("ExitOnForwardFailure=yes")
            .arg("-R")
            .arg(format!("127.0.0.1:0:127.0.0.1:{port}"));
    }
    let mut child = command
        .arg(&host.address)
        .arg(outer)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("could not run ssh: {error}"))?;
    let mut input = child.stdin.take().ok_or("ssh has no input")?;
    let output = child.stdout.take().ok_or("ssh has no output")?;
    let errors = child.stderr.take().ok_or("ssh has no error output")?;

    let (port_sender, port_receiver) = oneshot::channel();
    let said = Arc::new(Mutex::new(String::new()));
    let hearing = said.clone();
    let listening = tokio::spawn(async move {
        let mut lines = BufReader::new(errors).lines();
        let mut port_sender = Some(port_sender);
        while let Ok(Some(line)) = lines.next_line().await {
            if let Some(port) = allocated_port(&line)
                && let Some(sender) = port_sender.take()
            {
                let _ = sender.send(port);
                continue;
            }
            let mut all = lock(&hearing);
            all.push_str(&line);
            all.push('\n');
            if all.len() > 8_000 {
                let mut cut = all.len() - 4_000;
                while !all.is_char_boundary(cut) {
                    cut += 1;
                }
                all.drain(..cut);
            }
        }
    });
    let tunnel = match forward_to {
        // ssh says which port it got before anything else happens.
        Some(_) => match tokio::time::timeout(Duration::from_secs(30), port_receiver).await {
            Ok(Ok(port)) => Some(port),
            _ => {
                let _ = child.kill().await;
                let _ = listening.await;
                return Err(ssh::explain(&lock(&said)));
            }
        },
        None => None,
    };

    let (out, mut outgoing) = mpsc::unbounded_channel::<String>();
    tokio::spawn(async move {
        while let Some(mut line) = outgoing.recv().await {
            line.push('\n');
            if input.write_all(line.as_bytes()).await.is_err() {
                break;
            }
        }
    });
    let link = Link {
        out,
        waiting: Arc::default(),
        next: Arc::new(AtomicU64::new(1)),
        tunnel,
    };
    let (lost_sender, lost) = oneshot::channel();
    let waiting = link.waiting.clone();
    let reading = Reading {
        hub: Arc::downgrade(hub),
        remote: remote.clone(),
        waiting: waiting.clone(),
    };
    let stop = stop.clone();
    tokio::spawn(async move {
        let mut lines = BufReader::new(output).lines();
        loop {
            let line = tokio::select! {
                _ = stop.cancelled() => break,
                line = lines.next_line() => line,
            };
            match line {
                // Anything that is not a message is a login script talking.
                Ok(Some(line)) => {
                    reading.take_line(&line);
                }
                _ => break,
            }
        }
        let _ = child.start_kill();
        let _ = child.wait().await;
        let _ = tokio::time::timeout(Duration::from_secs(1), listening).await;
        reading.give_up();
        let _ = lost_sender.send(ssh::explain(&lock(&said)));
    });
    Ok((link, lost))
}

/// The side that hears what a host says.
struct Reading {
    hub: Weak<Hub>,
    remote: Arc<Remote>,
    waiting: Arc<Mutex<HashMap<u64, Waiting>>>,
}

#[derive(Deserialize)]
struct RawEnvelope<'a> {
    id: Option<u64>,
    event: Option<&'a str>,
    session: Option<&'a str>,
    seq: Option<u64>,
    #[serde(borrow)]
    data: Option<&'a RawValue>,
    #[serde(borrow)]
    result: Option<&'a RawValue>,
    #[serde(borrow)]
    error: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct RawOpenResult<'a> {
    info: Value,
    seq: u64,
    #[serde(default)]
    unchanged: bool,
    #[serde(borrow)]
    live: Option<&'a RawValue>,
}

#[derive(Serialize)]
struct ForwardedSessionEvent<'a> {
    event: &'static str,
    session: &'a str,
    seq: u64,
    data: &'a RawValue,
}

#[derive(Serialize)]
struct ForwardedOpenReply<'a> {
    id: &'a Value,
    result: ForwardedOpenResult<'a>,
}

#[derive(Serialize)]
struct ForwardedOpenResult<'a> {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    unchanged: bool,
    info: &'a Value,
    seq: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    live: Option<&'a RawValue>,
}

impl Reading {
    /// Zero-copy fast path for high-frequency `session` events and large
    /// `session.open` snapshots: avoids parsing/re-allocating `data` or `live`.
    fn take_line(&self, line: &str) {
        let Ok(env) = serde_json::from_str::<RawEnvelope<'_>>(line) else {
            return;
        };
        let Some(hub) = self.hub.upgrade() else {
            return;
        };
        let host = self.remote.name();
        if env.event == Some("session")
            && let (Some(sid), Some(seq), Some(data)) = (env.session, env.seq, env.data)
        {
            let session = prefixed(&host, sid);
            if hub.has_watchers(&session) {
                let wire = ForwardedSessionEvent {
                    event: "session",
                    session: &session,
                    seq,
                    data,
                };
                if let Ok(text) = serde_json::to_string(&wire) {
                    hub.send_raw_to_watchers(&session, text);
                }
            }
            return;
        }
        if env.event.is_some() {
            if let Ok(message) = serde_json::from_str::<Value>(line) {
                self.event(&hub, &host, message);
            }
            return;
        }
        let Some(req_id) = env.id else {
            return;
        };
        let Some(waiting) = lock(&self.waiting).remove(&req_id) else {
            return;
        };
        if let Waiting::Client { client, id, method } = &waiting
            && method == "session.open"
            && env.error.is_none()
            && let Some(raw_result) = env.result
            && let Ok(mut open) = serde_json::from_str::<RawOpenResult<'_>>(raw_result.get())
        {
            rename_info(&host, &mut open.info);
            // Register watcher before the next line is read so no event is missed.
            if let Some(session) = open.info["id"].as_str() {
                hub.watch(*client, session);
            }
            let wire = ForwardedOpenReply {
                id,
                result: ForwardedOpenResult {
                    unchanged: open.unchanged,
                    info: &open.info,
                    seq: open.seq,
                    live: open.live,
                },
            };
            if let Ok(text) = serde_json::to_string(&wire) {
                hub.send_raw_to(*client, text);
            }
            return;
        }
        let Ok(mut message) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let error = message["error"]["message"].as_str().map(str::to_string);
        match waiting {
            Waiting::Here(sender) => {
                let _ = sender.send(match error {
                    Some(error) => Err(error),
                    None => Ok(message["result"].take()),
                });
            }
            Waiting::Client { client, id, method } => {
                message["id"] = id;
                if error.is_none() {
                    rename_result(&host, &method, &mut message["result"]);
                    if method == "session.open"
                        && let Some(session) = message["result"]["info"]["id"].as_str()
                    {
                        hub.watch(client, session);
                    }
                }
                hub.send_to(client, &message);
            }
        }
    }

    fn event(&self, hub: &Arc<Hub>, host: &str, mut message: Value) {
        let kind = message["event"].as_str().unwrap_or_default().to_string();
        let session = message["session"].as_str().map(|id| prefixed(host, id));
        if let Some(session) = &session {
            message["session"] = json!(session);
        }
        match kind.as_str() {
            "session" => {
                if let Some(session) = &session {
                    hub.send_to_watchers(session, &message);
                }
            }
            "terminal" | "terminal_exit" => {
                rename_term(host, &mut message);
                if let Some(session) = &session {
                    hub.send_to_watchers(session, &message);
                }
            }
            "finished" | "attention" => hub.broadcast(&message),
            "crons" => {
                if let Some(list) = message["data"].as_array_mut() {
                    for item in list {
                        rename_cron(host, item);
                    }
                }
                hub.broadcast(&message);
            }
            "update-resume" => {
                if let Some(data) = message["data"].as_object_mut() {
                    data.insert("host".into(), json!(host));
                    if let Some(list) = data.get_mut("sessions").and_then(Value::as_array_mut) {
                        for item in list {
                            if let Some(id) = item.as_str() {
                                *item = json!(prefixed(host, id));
                            }
                        }
                    }
                }
                hub.broadcast(&message);
            }
            "share" => {
                rename_share(host, &mut message["data"]);
                let active = message["data"]["active"].as_bool().unwrap_or(false);
                let online = message["data"]["online_visitors"].as_u64().unwrap_or(0) as usize;
                self.remote.change(hub, |state| {
                    state.share_active = active;
                    state.share_online = online;
                });
                hub.broadcast_owners(&message);
            }
            "presence" => {
                rename_presence(host, &mut message["data"]);
                hub.broadcast(&message);
            }
            "team_chat" => {
                rename_team_msg(host, &mut message["message"]);
                if let Some(obj) = message.as_object_mut() {
                    obj.insert("host".into(), json!(host));
                }
                hub.broadcast(&message);
            }
            "side_ask" | "side_ask_done" => {
                hub.broadcast_owners(&message);
            }
            "sessions" => {
                let mut list = message["data"].as_array().cloned().unwrap_or_default();
                list.iter_mut().for_each(|info| rename_info(host, info));
                lock(&self.remote.state).sessions = list;
                hub.sessions_changed();
            }
            // The host's own settings are not this app's.
            _ => {}
        }
    }

    /// Answers everything still waiting once the connection is gone.
    fn give_up(&self) {
        let waiting: Vec<Waiting> = lock(&self.waiting).drain().map(|(_, w)| w).collect();
        let Some(hub) = self.hub.upgrade() else {
            return;
        };
        let message = format!("the connection to {} was lost", self.remote.name());
        for entry in waiting {
            match entry {
                Waiting::Client { client, id, .. } => {
                    hub.send_to(client, &json!({"id": id, "error": {"message": message}}));
                }
                Waiting::Here(sender) => {
                    let _ = sender.send(Err(message.clone()));
                }
            }
        }
    }
}

/// Atomically writes `update-resume.json` into the remote host's Iris data
/// folder so any older remote daemon (even one without `update.prepareRestart`)
/// can be replaced cleanly and have its running sessions resumed by the new binary.
async fn write_remote_resume_marker(
    host: &ssh::Destination,
    directory: &str,
    marker: &super::update_resume::ResumeMarker,
) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(marker).map_err(|e| e.to_string())?;
    let script = format!(
        "set -e; umask 077; d={directory}; mkdir -p \"$d\"; cat > \"$d/update-resume.json.tmp\"; mv -f \"$d/update-resume.json.tmp\" \"$d/update-resume.json\""
    );
    ssh::run(host, &script, Some(&bytes)).await?;
    Ok(())
}

fn collect_web_files(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("._") || name.ends_with(".map") {
            continue;
        }
        if path.is_dir() {
            collect_web_files(root, &path, out);
        } else if path.is_file()
            && let Ok(rel) = path.strip_prefix(root)
        {
            out.push(rel.to_path_buf());
        }
    }
}

/// Deterministic SHA-256 of the local web SPA files (unlike `tar -czf`, which
/// embeds the current timestamp in its gzip header and changed on every run).
fn web_bundle_digest(root: &Path) -> Option<String> {
    struct CachedDigest {
        root: PathBuf,
        index_len: u64,
        index_mtime: Option<SystemTime>,
        digest: String,
    }
    static CACHE: OnceLock<Mutex<Option<CachedDigest>>> = OnceLock::new();
    let index_meta = std::fs::metadata(root.join("index.html")).ok()?;
    let index_len = index_meta.len();
    let index_mtime = index_meta.modified().ok();
    let slot = CACHE.get_or_init(|| Mutex::new(None));
    if let Some(cached) = lock(slot).as_ref()
        && cached.root == root
        && cached.index_len == index_len
        && cached.index_mtime == index_mtime
    {
        return Some(cached.digest.clone());
    }
    let mut files = Vec::new();
    collect_web_files(root, root, &mut files);
    if files.is_empty() {
        return None;
    }
    files.sort();
    let mut manifest = Vec::new();
    for rel in files {
        let Ok(bytes) = std::fs::read(root.join(&rel)) else {
            continue;
        };
        let rel_str = rel.to_string_lossy();
        manifest.extend_from_slice(rel_str.as_bytes());
        manifest.push(0);
        manifest.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
        manifest.extend_from_slice(super::share::sha256_hex(&bytes).as_bytes());
        manifest.push(b'\n');
    }
    let digest = super::share::sha256_hex(&manifest);
    *lock(slot) = Some(CachedDigest {
        root: root.to_path_buf(),
        index_len,
        index_mtime,
        digest: digest.clone(),
    });
    Some(digest)
}

/// Incrementally mirrors the local built web SPA (`dist/renderer`) onto the
/// remote host's `~/.iris/web` directory so Web Share works even after the Mac
/// app closes. Skips both local tar and remote transfer when the deterministic
/// content digest already matches.
async fn deploy_web(hub: &Hub, host: &ssh::Destination, directory: &str) {
    let Some(root) = super::web::web_root(hub) else {
        return;
    };
    let root_for_digest = root.clone();
    let Some(digest) = tokio::task::spawn_blocking(move || web_bundle_digest(&root_for_digest))
        .await
        .ok()
        .flatten()
    else {
        return;
    };
    let check = format!(
        "d={directory}; if [ -f \"$d/web/.checksum\" ]; then cat \"$d/web/.checksum\"; else echo none; fi"
    );
    if let Ok(existing) = ssh::run(host, &check, None).await
        && existing.lines().last().map(str::trim) == Some(digest.as_str())
    {
        return;
    }
    let Ok(out) = tokio::process::Command::new("tar")
        .env("COPYFILE_DISABLE", "1")
        .arg("-czf")
        .arg("-")
        .arg("--exclude")
        .arg("*.map")
        .arg("-C")
        .arg(&root)
        .arg(".")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await
    else {
        return;
    };
    if !out.status.success() || out.stdout.is_empty() {
        return;
    }
    let install = format!(
        "set -e; umask 077; d={directory}; rm -rf \"$d/web.new\"; mkdir -p \"$d/web.new\"; tar -xzf - -C \"$d/web.new\"; printf '%s\\n' {digest} > \"$d/web.new/.checksum\"; rm -rf \"$d/web\"; mv \"$d/web.new\" \"$d/web\""
    );
    if let Err(error) = ssh::run(host, &install, Some(&out.stdout)).await {
        eprintln!("irisd: could not sync web assets to host: {error}");
    }
}

/// Installs, attaches and sets up. The receiver fires when the line drops.
/// On reconnect (`is_reconnect == true`), skips redundant deploy/web probes
/// and attaches directly, falling back to full deploy only if the remote build
/// no longer matches.
async fn connect(
    hub: &Arc<Hub>,
    remote: &Arc<Remote>,
    stop: &CancellationToken,
    is_reconnect: bool,
) -> Result<oneshot::Receiver<String>, String> {
    let config = lock(&remote.config).clone();
    let directory = match &config.directory {
        Some(directory) => ssh::quote(directory),
        None => format!("\"{DEFAULT_HOME}\""),
    };
    let host = config.destination();
    // What is being done is said on the host's card: installing takes a while.
    let step = |text: &str| {
        remote.change(hub, |state| state.message = text.to_string());
    };
    let cached = {
        let s = lock(&remote.state);
        (!s.platform.is_empty() && !s.wanted_build.is_empty()).then(|| {
            (
                s.platform.clone(),
                s.user_home.clone(),
                s.wanted_build.clone(),
            )
        })
    };
    let (mut platform, mut user_home, mut wanted, mut deployed) =
        if is_reconnect && let Some((p, h, w)) = cached {
            (p, h, w, false)
        } else {
            step("Checking the host…");
            let (p, h, w) = deploy(&host, &directory, &step).await?;
            deploy_web(hub, &host, &directory).await;
            (p, h, w, true)
        };
    step("Starting irisd…");
    let mut forward_to = match config.route {
        Route::Direct => None,
        _ => Some(hub.remotes.forwarder(hub).await?.port),
    };
    let mut note = String::new();
    // A second attach follows replacing an older daemon.
    let mut replaced = false;
    loop {
        let attached = attach(hub, remote, &host, &directory, forward_to, stop).await;
        let (link, mut lost) = match attached {
            Ok(attached) => attached,
            // A host may refuse tunnels: it can still work without one.
            Err(error)
                if forward_to.is_some()
                    && config.route == Route::Auto
                    && error.contains("forwarding failed") =>
            {
                forward_to = None;
                note = "This host does not allow forwarding, so it must reach the model services itself.".into();
                continue;
            }
            Err(_error) if !deployed => {
                // Reconnect fast-path failed (e.g. remote binary removed): run full deploy once.
                step("Checking the host…");
                let (p, h, w) = deploy(&host, &directory, &step).await?;
                deploy_web(hub, &host, &directory).await;
                platform = p;
                user_home = h;
                wanted = w;
                deployed = true;
                continue;
            }
            Err(error) => return Err(error),
        };
        let hello = tokio::select! {
            hello = link.call("hello", json!({"protocol": PROTOCOL})) => hello,
            reason = &mut lost => {
                return Err(reason.unwrap_or_else(|_| "the connection was lost".into()));
            }
        };
        let hello = hello.map_err(|error| {
            format!("the irisd already running on the host cannot be used: {error}")
        })?;
        if hello["build"] != wanted.as_str() && !deployed {
            let (p, h, w) = deploy(&host, &directory, &step).await?;
            deploy_web(hub, &host, &directory).await;
            platform = p;
            user_home = h;
            wanted = w;
            deployed = true;
        }
        // The program was just installed, but a daemon started earlier may
        // still be the old one. Replace it immediately — even when sessions are
        // running — by writing a remote update-resume marker first so the new
        // daemon resumes every interrupted turn once `remote.configure` runs.
        if hello["build"] != wanted.as_str() && !replaced {
            let status = link.call("daemon.status", json!({})).await?;
            let working: Vec<String> = status["working"]
                .as_array()
                .map(|list| {
                    list.iter()
                        .filter_map(|id| id.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let can_replace = if working.is_empty() {
                true
            } else {
                step("Restarting irisd and resuming running sessions…");
                let from_version = hello["version"].as_str().unwrap_or("");
                let marker =
                    super::update_resume::build_marker(from_version, super::VERSION, working, true);
                match write_remote_resume_marker(&host, &directory, &marker).await {
                    Ok(()) => true,
                    Err(error) => {
                        note = format!(
                            "An older irisd on this host is still running because the resume marker could not be written: {error}"
                        );
                        false
                    }
                }
            };
            if can_replace {
                let _ = link.call("shutdown", json!({"preserve_tasks": true})).await;
                drop(link);
                let _ = tokio::time::timeout(Duration::from_secs(10), lost).await;
                tokio::time::sleep(Duration::from_millis(500)).await;
                replaced = true;
                continue;
            }
        }
        *lock(&remote.link) = Some(link.clone());
        configure(hub, remote, &link).await?;
        let mut sessions = link
            .call("sessions.list", json!({}))
            .await?
            .as_array()
            .cloned()
            .unwrap_or_default();
        let name = remote.name();
        sessions
            .iter_mut()
            .for_each(|info| rename_info(&name, info));
        let (share_active, share_online) = match link.call("share.status", json!({})).await {
            Ok(mut status) => {
                rename_share(&name, &mut status);
                let active = status["active"].as_bool().unwrap_or(false);
                let online = status["online_visitors"].as_u64().unwrap_or(0) as usize;
                hub.broadcast_owners(&json!({"event": "share", "data": status}));
                (active, online)
            }
            Err(_) => (false, 0),
        };
        if let Ok(mut presence) = link.call("presence.get", json!({})).await {
            rename_presence(&name, &mut presence);
            hub.broadcast(&json!({"event": "presence", "data": presence}));
        }
        remote.change(hub, |state| {
            state.status = Status::Connected;
            state.message = note.clone();
            state.platform = platform.clone();
            state.user_home = user_home.clone();
            state.wanted_build = wanted.clone();
            state.sessions = sessions;
            state.share_active = share_active;
            state.share_online = share_online;
        });
        hub.sessions_changed();
        return Ok(lost);
    }
}

/// An address that means this computer, which a host cannot mean by it.
fn is_loopback(address: &str) -> bool {
    reqwest::Url::parse(address)
        .ok()
        .and_then(|url| url.host_str().map(str::to_string))
        .is_some_and(|host| {
            matches!(host.as_str(), "localhost" | "[::1]") || host.starts_with("127.")
        })
}

/// `provider` as a host may have it, without the models kept for this computer
/// (`None` if that leaves none), and the names of those.
fn for_a_host(provider: &Provider) -> (Option<Provider>, Vec<String>) {
    let kept: Vec<String> = provider
        .models
        .iter()
        .filter(|model| model.local_only)
        .map(|model| model.id.clone())
        .collect();
    if kept.is_empty() {
        return (Some(provider.clone()), kept);
    }
    let mut shared = provider.clone();
    shared.models.retain(|model| !model.local_only);
    let Some(first) = shared.models.first().map(|model| model.id.clone()) else {
        return (None, kept);
    };
    if kept.contains(&shared.model) {
        shared.model = first;
    }
    (Some(shared), kept)
}

/// Gives the host the model services. Keys go into its memory only; for the
/// services reached through this computer they do not go at all.
async fn configure(hub: &Arc<Hub>, remote: &Arc<Remote>, link: &Link) -> Result<(), String> {
    // One at a time, and read only once it is this one's turn: an earlier save
    // that is slow to send must not overwrite a later one.
    let _turn = remote.configuring.lock().await;
    let route = lock(&remote.config).route;
    let config = hub.config()?;
    let unreachable: Vec<String> = if route == Route::Auto && link.tunnel.is_some() {
        let urls: Vec<&str> = config
            .providers
            .values()
            .filter(|provider| for_a_host(provider).0.is_some())
            .map(|provider| provider.base_url.as_str())
            .filter(|url| !is_loopback(url))
            .collect();
        link.call("net.reachable", json!({"urls": urls}))
            .await?
            .get("unreachable")
            .cloned()
            .and_then(|list| serde_json::from_value(list).ok())
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let forwarder = hub.remotes.forwarder(hub).await?;
    let mut providers = Map::new();
    let mut forwarded = Vec::new();
    let mut local_only = Map::new();
    for (name, provider) in &config.providers {
        let (shared, kept) = for_a_host(provider);
        if !kept.is_empty() {
            local_only.insert(name.clone(), json!(kept));
        }
        let Some(mut sent) = shared else { continue };
        let key = hub.key(name, provider).ok().flatten();
        let through = match route {
            Route::Forward => true,
            Route::Direct => false,
            Route::Auto => {
                is_loopback(&provider.base_url) || unreachable.contains(&provider.base_url)
            }
        };
        sent.api_key_env = None;
        sent.api_key = key;
        if through && let Some(port) = link.tunnel {
            sent.base_url = forwarder.address(port, name, provider);
            sent.api_key = sent.api_key.map(|_| PLACEHOLDER.to_string());
            sent.headers.clear();
            forwarded.push(name.clone());
        }
        providers.insert(
            name.clone(),
            serde_json::to_value(sent).map_err(|error| error.to_string())?,
        );
    }
    // A default that stays here gives way to the first service the host has.
    let default = config
        .default
        .filter(|name| providers.contains_key(name))
        .or_else(|| providers.keys().next().cloned());
    link.call(
        "remote.configure",
        json!({
            "providers": providers,
            "default": default,
            "local_only": local_only,
        }),
    )
    .await?;
    remote.change(hub, |state| state.forwarded = forwarded);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_checksum_is_the_one_cksum_prints() {
        let temp = tempfile::tempdir().unwrap();
        for bytes in [&b""[..], b"hello\n", &[0u8, 255, 7].repeat(100_000)] {
            let path = temp.path().join("f");
            std::fs::write(&path, bytes).unwrap();
            let printed = std::process::Command::new("cksum")
                .stdin(std::fs::File::open(&path).unwrap())
                .output()
                .unwrap();
            let printed = String::from_utf8(printed.stdout).unwrap();
            assert_eq!(
                printed
                    .split_whitespace()
                    .take(2)
                    .collect::<Vec<_>>()
                    .join(" "),
                checksum(bytes)
            );
        }
    }

    #[test]
    fn a_linux_host_gets_the_linux_build() {
        let temp = tempfile::tempdir().unwrap();
        // Only this test sets the variable.
        unsafe { std::env::set_var("IRIS_REMOTE_BUILDS", temp.path()) };
        let missing = build_for("Linux x86_64").unwrap_err();
        assert!(missing.contains("no irisd for Linux x86_64"), "{missing}");
        for (platform, file) in [
            ("Linux x86_64", "irisd-linux-x86_64"),
            ("Linux aarch64", "irisd-linux-aarch64"),
        ] {
            std::fs::write(temp.path().join(file), "elf").unwrap();
            assert_eq!(build_for(platform).unwrap(), temp.path().join(file));
        }
        assert_eq!(
            build_for(local_platform()).unwrap(),
            std::env::current_exe().unwrap()
        );
    }

    #[test]
    fn a_host_gets_no_model_kept_for_this_computer() {
        let config = crate::config::Config::parse(
            r#"
[providers.mixed]
protocol = "openai-chat"
base_url = "https://x.test/v1"
model = "home"
[[providers.mixed.models]]
id = "home"
local_only = true
[[providers.mixed.models]]
id = "away"
[providers.private]
protocol = "openai-chat"
base_url = "https://y.test/v1"
[[providers.private.models]]
id = "secret"
local_only = true
"#,
        )
        .unwrap();
        let (shared, kept) = for_a_host(&config.providers["mixed"]);
        let shared = shared.unwrap();
        assert_eq!(kept, ["home"]);
        assert_eq!(shared.model, "away");
        assert_eq!(shared.models.len(), 1);
        let (shared, kept) = for_a_host(&config.providers["private"]);
        assert!(shared.is_none());
        assert_eq!(kept, ["secret"]);
    }

    #[test]
    fn a_host_gets_nothing_of_the_chatgpt_plan() {
        let config = crate::config::Config::parse(
            r#"
[providers.ChatGPT]
protocol = "openai-responses"
base_url = "https://api.openai.com/v1"
auth = "chatgpt"
[[providers.ChatGPT.models]]
id = "one"
[[providers.ChatGPT.models]]
id = "two"
local_only = false
"#,
        )
        .unwrap();
        let (shared, kept) = for_a_host(&config.providers["ChatGPT"]);
        assert!(shared.is_none());
        assert_eq!(kept, ["one", "two"]);
    }

    #[test]
    fn ssh_says_which_port_it_got() {
        assert_eq!(
            allocated_port("Allocated port 62447 for remote forward to 127.0.0.1:9"),
            Some(62447)
        );
        assert_eq!(allocated_port("Warning: something"), None);
    }

    #[test]
    fn cron_results_and_events_get_host_prefixed_session_ids() {
        let mut list = json!([
            {"id": "cron-1", "session_id": "s1", "name": "patrol"},
            {"id": "cron-2", "session_id": "s1", "name": "report"}
        ]);
        rename_result("worker", "cron.list", &mut list);
        assert_eq!(list[0]["session_id"], "worker~s1");
        assert_eq!(list[1]["session_id"], "worker~s1");

        let mut toggled = json!({"id": "cron-1", "session_id": "s1", "enabled": false});
        rename_result("worker", "cron.toggle", &mut toggled);
        assert_eq!(toggled["session_id"], "worker~s1");

        // Verify Reading::event forwards `crons` and `update-resume` with host prefixes.
        let dir = tempfile::tempdir().unwrap();
        let hub = Hub::new(crate::home::Home::new(dir.path().to_path_buf()));
        let (tx, mut rx) = mpsc::unbounded_channel();
        hub.connect(1, tx);
        let remote = new_remote(HostConfig {
            name: "worker".into(),
            address: None,
            port: None,
            identity_file: None,
            route: Route::Auto,
            directory: None,
            connect: false,
        });
        let reading = Reading {
            hub: Arc::downgrade(&hub),
            remote,
            waiting: Arc::default(),
        };
        reading.take_line(
            &json!({
                "event": "crons",
                "session": "s1",
                "data": [{"id": "cron-1", "session_id": "s1", "name": "patrol"}],
            })
            .to_string(),
        );
        let msg: Value = serde_json::from_str(&rx.try_recv().unwrap()).unwrap();
        assert_eq!(msg["event"], "crons");
        assert_eq!(msg["session"], "worker~s1");
        assert_eq!(msg["data"][0]["session_id"], "worker~s1");

        reading.take_line(
            &json!({
                "event": "update-resume",
                "data": {"version": "1.2.2", "sessions": ["s1", "s2"]},
            })
            .to_string(),
        );
        let msg: Value = serde_json::from_str(&rx.try_recv().unwrap()).unwrap();
        assert_eq!(msg["event"], "update-resume");
        assert_eq!(msg["data"]["host"], "worker");
        assert_eq!(msg["data"]["sessions"], json!(["worker~s1", "worker~s2"]));
    }

    #[test]
    fn raw_passthrough_skips_unwatched_session_events_and_renames_open_reply() {
        let temp = tempfile::tempdir().unwrap();
        let hub = Hub::new(crate::home::Home::new(temp.path()));
        let (tx, mut rx) = mpsc::unbounded_channel();
        hub.connect(1, tx);
        let remote = new_remote(HostConfig {
            name: "box".into(),
            address: None,
            port: None,
            identity_file: None,
            route: Route::Auto,
            directory: None,
            connect: false,
        });
        let waiting = Arc::new(Mutex::new(HashMap::new()));
        lock(&waiting).insert(
            7,
            Waiting::Client {
                client: 1,
                id: json!(42),
                method: "session.open".into(),
            },
        );
        let reading = Reading {
            hub: Arc::downgrade(&hub),
            remote,
            waiting,
        };
        // Unwatched session events are dropped without forwarding.
        reading.take_line(
            &json!({"event": "session", "session": "s1", "seq": 1, "data": {"type": "text_delta", "text": "ignored"}}).to_string(),
        );
        assert!(rx.try_recv().is_err());

        // `session.open` reply renames info, registers watcher, and passes `live` raw.
        reading.take_line(
            &json!({
                "id": 7,
                "result": {
                    "info": {"id": "s1", "title": "Demo"},
                    "seq": 5,
                    "live": {"entries": [], "running": true}
                }
            })
            .to_string(),
        );
        let open_msg: Value = serde_json::from_str(&rx.try_recv().unwrap()).unwrap();
        assert_eq!(open_msg["id"], 42);
        assert_eq!(open_msg["result"]["info"]["id"], "box~s1");
        assert_eq!(open_msg["result"]["info"]["host"], "box");
        assert_eq!(open_msg["result"]["live"]["running"], true);

        // Now watched: session events forward with prefixed session id.
        reading.take_line(
            &json!({"event": "session", "session": "s1", "seq": 6, "data": {"type": "text_delta", "text": "hi"}}).to_string(),
        );
        let ev: Value = serde_json::from_str(&rx.try_recv().unwrap()).unwrap();
        assert_eq!(ev["session"], "box~s1");
        assert_eq!(ev["seq"], 6);
        assert_eq!(ev["data"]["text"], "hi");
    }

    #[test]
    fn web_bundle_digest_is_deterministic_and_ignores_maps_and_appledouble() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("index.html"), "<html>ok</html>").unwrap();
        std::fs::create_dir(temp.path().join("assets")).unwrap();
        std::fs::write(temp.path().join("assets/app.js"), "console.log(1)").unwrap();
        let d1 = web_bundle_digest(temp.path()).unwrap();
        std::fs::write(temp.path().join("assets/app.js.map"), "sourcemap").unwrap();
        std::fs::write(temp.path().join("assets/._app.js"), "appledouble").unwrap();
        let d2 = web_bundle_digest(temp.path()).unwrap();
        assert_eq!(d1, d2);
    }
}
