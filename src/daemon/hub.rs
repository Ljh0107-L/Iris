//! What the daemon's sessions share: the data directory, the configuration
//! and the connected clients.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;
use tokio_util::sync::CancellationToken;

use crate::chatgpt::{Account, Key};
use crate::config::{Auth, Config, Limits, Model, Provider};
use crate::control::TaskNotice;
use crate::home::Home;
use crate::mcp;
use crate::message::Outgoing;
use crate::prompt;
use crate::secrets;
use crate::store::{NewSession, Session};
use crate::tools::subagent::{
    BoxFuture, CHILD_ROLE, MAX_DEPTH, MAX_RUNNING, SessionTree, SpawnRequest, SpawnedSession,
    fork_task,
};
use crate::tools::{self, NOT_FOR_SUBAGENTS, Toolset};

use super::cron::CronStore;
use super::host::{Host, lock};
use super::info::{self, Info};
use super::remote::Remotes;
use super::share::{ShareManager, WebVisitor};
use super::side_chat::SideChatStore;
use super::terminal;

struct Client {
    out: UnboundedSender<String>,
    watching: HashSet<String>,
    /// Monotonic per-session epoch bumped on every open/close so an async cold
    /// `session.open` cannot re-subscribe after a subsequent `session.close`.
    open_epoch: HashMap<String, u64>,
    /// Present when this client came in over the built-in Web Share WebSocket.
    visitor: Option<WebVisitor>,
    /// Cancelling kicks a web visitor off immediately (Revoke / Stop).
    kick: Option<CancellationToken>,
}

#[derive(Default)]
struct InfosCache {
    initialized: bool,
    dir_mtime: Option<SystemTime>,
    by_id: HashMap<String, Info>,
}

fn sessions_dir_mtime(home: &Home) -> Option<SystemTime> {
    std::fs::metadata(home.sessions())
        .and_then(|meta| meta.modified())
        .ok()
}

/// Everything an agent needs to talk to a model.
pub struct Target {
    pub name: String,
    pub provider: Provider,
    pub api_key: Key,
    pub limits: Limits,
    pub hidden_env: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Pushed {
    pub providers: BTreeMap<String, Provider>,
    pub default: Option<String>,
    /// By service, the models that computer keeps to itself.
    #[serde(default)]
    pub local_only: BTreeMap<String, Vec<String>>,
}

/// A service's models as an interface shows and edits them. A service that
/// names one model without listing it has that one.
fn model_list(provider: &Provider) -> Vec<Value> {
    let single = [Model {
        id: provider.model.clone(),
        images: true,
        ..Model::default()
    }];
    let models: &[Model] = if provider.models.is_empty() {
        &single
    } else {
        &provider.models
    };
    models
        .iter()
        .map(|model| {
            json!({
                "id": model.id,
                "name": model.name,
                "context_window": model.context_window.unwrap_or(provider.context_window),
                "max_output_tokens": model.max_output_tokens.unwrap_or(provider.max_output_tokens),
                "images": model.images,
                "thinking": model.thinking,
                "levels": crate::thinking::offered(Some(model)),
                "fast": model.fast,
                "ultrafast": model.ultrafast,
                "local_only": model.local_only,
                "speeds": crate::thinking::speeds(provider.protocol, model),
            })
        })
        .collect()
}

pub struct Hub {
    pub home: Home,
    /// Shells of the terminal panel.
    pub terminals: terminal::Terminals,
    /// API keys saved from the app.
    pub secrets: Arc<dyn secrets::Store>,
    /// The ChatGPT sign-in, which stays on this computer.
    pub chatgpt: Arc<Account>,
    pub sign_in: Mutex<super::chatgpt::SignIn>,
    clients: Mutex<HashMap<u64, Client>>,
    pub hosts: Mutex<HashMap<String, Arc<Host>>>,
    /// In-memory cache of local session `.info.json` files keyed by directory mtime.
    infos: Mutex<InfosCache>,
    /// Hosts reached over SSH.
    pub remotes: Remotes,
    /// Model services given by an app connected from another computer. Kept
    /// in memory only: their keys never touch this disk.
    pub pushed: Mutex<Option<Pushed>>,
    /// Persistent Agent-created cron schedules.
    pub crons: Arc<CronStore>,
    /// Whole-host Web Share state, auth, rate-limiting and live presence.
    pub share: Arc<ShareManager>,
    /// Side Chat (Team chat persistence & read-only Ask aside).
    pub side_chat: Arc<SideChatStore>,
    /// The update-resume marker consumed by this daemon at startup (for the UI toast).
    last_resume: Mutex<Option<super::update_resume::ResumeMarker>>,
    /// Flips to true once `remote.configure` has delivered pushed settings.
    configured: tokio::sync::watch::Sender<bool>,
    /// The checksum of the program this daemon started from.
    pub build: String,
    /// Set by `shutdown(preserve_tasks: true)` so detached background commands survive exit.
    pub preserve_tasks: std::sync::atomic::AtomicBool,
    /// Cancelled when the daemon should exit.
    pub shutdown: CancellationToken,
}

impl Hub {
    pub fn new(home: Home) -> Arc<Hub> {
        let crons = CronStore::load(&home);
        let share = ShareManager::load(&home);
        let (configured, _) = tokio::sync::watch::channel(false);
        Arc::new(Hub {
            secrets: secrets::open(home.root()),
            chatgpt: Arc::new(Account::open(&home)),
            sign_in: Mutex::default(),
            terminals: terminal::Terminals::default(),
            home,
            clients: Mutex::default(),
            hosts: Mutex::default(),
            infos: Mutex::default(),
            remotes: Remotes::default(),
            pushed: Mutex::default(),
            crons,
            share,
            side_chat: Arc::new(SideChatStore::default()),
            last_resume: Mutex::default(),
            configured,
            build: std::env::current_exe()
                .and_then(std::fs::read)
                .map(|bytes| super::remote::checksum(&bytes))
                .unwrap_or_default(),
            preserve_tasks: std::sync::atomic::AtomicBool::new(false),
            shutdown: CancellationToken::new(),
        })
    }

    /// Marks that `remote.configure` has delivered provider settings from the
    /// connecting app.
    pub fn mark_configured(&self) {
        self.configured.send_replace(true);
    }

    /// Waits until `remote.configure` has run (immediately returns if it already did).
    pub async fn wait_configured(&self) {
        let mut rx = self.configured.subscribe();
        let _ = rx.wait_for(|done| *done).await;
    }

    pub fn connect(&self, client: u64, out: UnboundedSender<String>) {
        lock(&self.clients).insert(
            client,
            Client {
                out,
                watching: HashSet::new(),
                open_epoch: HashMap::new(),
                visitor: None,
                kick: None,
            },
        );
    }

    pub fn connect_visitor(
        &self,
        client: u64,
        out: UnboundedSender<String>,
        visitor: WebVisitor,
        kick: CancellationToken,
    ) {
        lock(&self.clients).insert(
            client,
            Client {
                out,
                watching: HashSet::new(),
                open_epoch: HashMap::new(),
                visitor: Some(visitor),
                kick: Some(kick),
            },
        );
    }

    pub fn is_web_client(client: u64) -> bool {
        client >= super::web::WEB_CLIENT_BASE
    }

    pub fn is_connected(&self, client: u64) -> bool {
        lock(&self.clients).contains_key(&client)
    }

    /// Returns `None` if `client` is disconnected (or a web client without visitor metadata),
    /// `Some(None)` for a connected host owner, and `Some(Some(visitor))` for a connected web visitor.
    pub fn client_role(&self, client: u64) -> Option<Option<WebVisitor>> {
        let visitor = lock(&self.clients).get(&client)?.visitor.clone();
        if Self::is_web_client(client) && visitor.is_none() {
            return None;
        }
        Some(visitor)
    }

    pub fn web_visitor(&self, client: u64) -> Option<WebVisitor> {
        lock(&self.clients)
            .get(&client)
            .and_then(|c| c.visitor.clone())
    }

    pub fn disconnect(&self, client: u64) {
        lock(&self.clients).remove(&client);
    }

    pub fn disconnect_visitor(&self, visitor_id: &str) {
        let kicks: Vec<CancellationToken> = lock(&self.clients)
            .values()
            .filter(|c| c.visitor.as_ref().is_some_and(|v| v.id == visitor_id))
            .filter_map(|c| c.kick.clone())
            .collect();
        for token in kicks {
            token.cancel();
        }
    }

    pub fn disconnect_all_visitors(&self) {
        let kicks: Vec<CancellationToken> = lock(&self.clients)
            .values()
            .filter(|c| c.visitor.is_some())
            .filter_map(|c| c.kick.clone())
            .collect();
        for token in kicks {
            token.cancel();
        }
    }

    pub fn watch(&self, client: u64, session: &str) {
        if let Some(client) = lock(&self.clients).get_mut(&client) {
            client.watching.insert(session.to_string());
        }
    }

    /// Bumps and returns the per-session open epoch before spawning an async cold open.
    pub fn begin_open(&self, client: u64, session: &str) -> u64 {
        if let Some(client) = lock(&self.clients).get_mut(&client) {
            let entry = client.open_epoch.entry(session.to_string()).or_insert(0);
            *entry += 1;
            *entry
        } else {
            0
        }
    }

    /// Subscribes only if no newer open/close occurred for `(client, session)`.
    pub fn watch_if_epoch(&self, client: u64, session: &str, epoch: u64) -> bool {
        if let Some(client) = lock(&self.clients).get_mut(&client) {
            let current = client.open_epoch.get(session).copied().unwrap_or(0);
            if current == epoch {
                client.watching.insert(session.to_string());
                return true;
            }
        }
        false
    }

    pub fn unwatch(&self, client: u64, session: &str) {
        if let Some(client) = lock(&self.clients).get_mut(&client) {
            client.watching.remove(session);
            let entry = client.open_epoch.entry(session.to_string()).or_insert(0);
            *entry += 1;
        }
    }

    pub fn has_watchers(&self, session: &str) -> bool {
        lock(&self.clients)
            .values()
            .any(|client| client.watching.contains(session))
    }

    pub fn send_to(&self, client: u64, message: &Value) {
        if let Some(client) = lock(&self.clients).get(&client) {
            let _ = client.out.send(message.to_string());
        }
    }

    pub fn send_raw_to(&self, client: u64, text: String) {
        if let Some(client) = lock(&self.clients).get(&client) {
            let _ = client.out.send(text);
        }
    }

    pub fn send_to_watchers(&self, session: &str, message: &Value) {
        let clients = lock(&self.clients);
        if !clients.values().any(|c| c.watching.contains(session)) {
            return;
        }
        let text = message.to_string();
        for client in clients.values() {
            if client.watching.contains(session) {
                let _ = client.out.send(text.clone());
            }
        }
    }

    pub fn send_raw_to_watchers(&self, session: &str, text: String) {
        for client in lock(&self.clients).values() {
            if client.watching.contains(session) {
                let _ = client.out.send(text.clone());
            }
        }
    }

    pub fn broadcast(&self, message: &Value) {
        let text = message.to_string();
        for client in lock(&self.clients).values() {
            let _ = client.out.send(text.clone());
        }
    }

    /// Broadcasts only to host-owner clients (Unix socket / SSH attach), never to web visitors.
    pub fn broadcast_owners(&self, message: &Value) {
        let text = message.to_string();
        for client in lock(&self.clients).values() {
            if client.visitor.is_none() {
                let _ = client.out.send(text.clone());
            }
        }
    }

    /// Broadcasts only to connected web visitors, never to desktop owner clients.
    pub fn broadcast_visitors(&self, message: &Value) {
        let text = message.to_string();
        for client in lock(&self.clients).values() {
            if client.visitor.is_some() {
                let _ = client.out.send(text.clone());
            }
        }
    }

    /// The host of a session, loading it on first use.
    pub fn host(self: &Arc<Self>, id: &str) -> Result<Arc<Host>, String> {
        let mut hosts = lock(&self.hosts);
        if let Some(host) = hosts.get(id) {
            return Ok(host.clone());
        }
        let host = Host::load(self.clone(), id)?;
        hosts.insert(id.to_string(), host.clone());
        Ok(host)
    }

    pub fn loaded(&self, id: &str) -> Option<Arc<Host>> {
        lock(&self.hosts).get(id).cloned()
    }

    pub fn cache_info(&self, info: Info) {
        let mut cache = lock(&self.infos);
        if cache.initialized {
            cache.by_id.insert(info.id.clone(), info);
            cache.dir_mtime = sessions_dir_mtime(&self.home);
        }
    }

    pub fn uncache_info(&self, id: &str) {
        let mut cache = lock(&self.infos);
        if cache.initialized {
            cache.by_id.remove(id);
            cache.dir_mtime = sessions_dir_mtime(&self.home);
        }
    }

    fn local_infos(&self) -> Vec<Info> {
        let current_mtime = sessions_dir_mtime(&self.home);
        {
            let cache = lock(&self.infos);
            if cache.initialized && cache.dir_mtime == current_mtime {
                let mut list: Vec<Info> = cache.by_id.values().cloned().collect();
                list.sort_by(|a, b| b.updated.cmp(&a.updated).then_with(|| b.id.cmp(&a.id)));
                return list;
            }
        }
        let fresh = info::list(&self.home);
        let refreshed_mtime = sessions_dir_mtime(&self.home);
        let mut cache = lock(&self.infos);
        cache.by_id = fresh
            .iter()
            .map(|item| (item.id.clone(), item.clone()))
            .collect();
        cache.dir_mtime = refreshed_mtime;
        cache.initialized = true;
        fresh
    }

    /// Every session with what is happening in it.
    pub fn session_list(&self) -> Value {
        let list: Vec<Value> = self
            .local_infos()
            .into_iter()
            .map(|info| {
                let host = self.loaded(&info.id);
                // A loaded session's info may be newer than its file.
                let info = host.as_ref().map_or(info, |host| host.info());
                let mut value = json!(info);
                value["waiting"] = json!(host.as_ref().is_some_and(|host| host.is_waiting()));
                value["running"] = json!(host.as_ref().is_some_and(|host| host.is_running()));
                value["failed"] = json!(host.as_ref().is_some_and(|host| host.is_failed()));
                value
            })
            .collect();
        let mut list = list;
        list.extend(self.remotes.sessions());
        list.sort_by_key(|info| std::cmp::Reverse(info["updated"].as_u64()));
        Value::Array(list)
    }

    /// All configured `(provider, model_id, display_name)` entries, for the
    /// system prompt's model list and live change detection.
    pub fn configured_models(&self) -> Vec<(String, String, Option<String>)> {
        let Ok(config) = self.config() else {
            return Vec::new();
        };
        Self::models_from_config(&config)
    }

    fn models_from_config(config: &Config) -> Vec<(String, String, Option<String>)> {
        let mut out = Vec::new();
        for (provider_name, provider) in &config.providers {
            if provider.models.is_empty() {
                if !provider.model.is_empty() {
                    out.push((provider_name.clone(), provider.model.clone(), None));
                }
            } else {
                for model in &provider.models {
                    out.push((
                        provider_name.clone(),
                        model.id.clone(),
                        model
                            .name
                            .clone()
                            .filter(|n| !n.is_empty() && n != &model.id),
                    ));
                }
            }
        }
        out
    }

    /// The latest info map for all local sessions (preferring loaded hosts).
    pub(crate) fn all_infos(&self) -> HashMap<String, Info> {
        self.local_infos()
            .into_iter()
            .map(|item| {
                let info = self.loaded(&item.id).map_or(item, |host| host.info());
                (info.id.clone(), info)
            })
            .collect()
    }

    /// Walks up `parent_id` to find `(root_id, depth)` of `session_id`.
    fn root_and_depth(infos: &HashMap<String, Info>, session_id: &str) -> (String, usize) {
        let mut current = session_id.to_string();
        let mut depth = 0usize;
        let mut seen = HashSet::new();
        seen.insert(current.clone());
        while let Some(parent) = infos.get(&current).and_then(|i| i.parent_id.as_ref()) {
            if !infos.contains_key(parent) || !seen.insert(parent.clone()) {
                break;
            }
            current = parent.clone();
            depth += 1;
        }
        (current, depth)
    }

    /// Whether `candidate` is a strict descendant of `ancestor`.
    fn is_descendant(infos: &HashMap<String, Info>, ancestor: &str, candidate: &str) -> bool {
        let mut current = candidate;
        let mut seen = HashSet::new();
        seen.insert(current.to_string());
        while let Some(parent) = infos.get(current).and_then(|i| i.parent_id.as_deref()) {
            if parent == ancestor {
                return true;
            }
            if !seen.insert(parent.to_string()) {
                break;
            }
            current = parent;
        }
        false
    }

    /// Returns `id` and all its descendants in post-order (leaves first, `id` last).
    pub fn subtree_postorder(&self, id: &str) -> Vec<String> {
        let infos = self.all_infos();
        let mut children_map: HashMap<String, Vec<String>> = HashMap::new();
        for info in infos.values() {
            if let Some(parent) = &info.parent_id {
                children_map
                    .entry(parent.clone())
                    .or_default()
                    .push(info.id.clone());
            }
        }
        fn visit(
            node: &str,
            children_map: &HashMap<String, Vec<String>>,
            seen: &mut HashSet<String>,
            out: &mut Vec<String>,
        ) {
            if !seen.insert(node.to_string()) {
                return;
            }
            if let Some(children) = children_map.get(node) {
                for child in children {
                    visit(child, children_map, seen, out);
                }
            }
            out.push(node.to_string());
        }
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        visit(id, &children_map, &mut seen, &mut out);
        out
    }

    /// Whether any direct child session of `parent_id` is currently running or
    /// waiting on a question.
    pub fn has_running_children(&self, parent_id: &str) -> bool {
        let hosts: Vec<Arc<Host>> = lock(&self.hosts).values().cloned().collect();
        hosts.into_iter().any(|host| {
            host.info().parent_id.as_deref() == Some(parent_id)
                && (host.is_running() || host.is_waiting())
        })
    }

    /// Delivers a structured `<session_event>` notice to a parent session.
    pub fn notify_parent(self: &Arc<Self>, parent_id: &str, notice: TaskNotice) {
        let wake = notice.wake;
        let Ok(parent) = self.host(parent_id) else {
            return;
        };
        parent.control.notify(notice);
        if wake && parent.control.wake_due() {
            parent.schedule_wake();
        }
    }

    /// Resolves `(provider, model, thinking, speed)` for spawning a child session,
    /// allowing cross-provider and cross-model delegation with case-insensitive
    /// matching and full configured model hints on mismatch.
    fn resolve_spawn_target(
        &self,
        parent: &Info,
        asked_provider: Option<&str>,
        asked_model: Option<&str>,
        asked_effort: Option<&str>,
    ) -> Result<(Target, String, String), String> {
        let config = self.config()?;
        let all_models = Self::models_from_config(&config);
        let all_models_hint = || {
            let lines = prompt::models_list_lines(&all_models);
            if lines.is_empty() {
                "(none configured)".to_string()
            } else {
                lines.trim_end().to_string()
            }
        };

        let (provider_name, resolved_model) = match (asked_provider, asked_model) {
            (Some(p), asked_model) => {
                let matched_provider = if config.providers.contains_key(p) {
                    p.to_string()
                } else {
                    let ci: Vec<&String> = config
                        .providers
                        .keys()
                        .filter(|k| k.eq_ignore_ascii_case(p))
                        .collect();
                    if ci.len() == 1 {
                        ci[0].clone()
                    } else {
                        return Err(format!(
                            "unknown provider `{p}`. All configured models:\n{}",
                            all_models_hint()
                        ));
                    }
                };
                let (_, found) = config.provider(Some(&matched_provider))?;
                let model = match asked_model {
                    Some(m) => {
                        let provider_models: Vec<(String, Option<String>)> = if found
                            .models
                            .is_empty()
                        {
                            if found.model.is_empty() {
                                Vec::new()
                            } else {
                                vec![(found.model.clone(), None)]
                            }
                        } else {
                            found
                                .models
                                .iter()
                                .map(|item| {
                                    (item.id.clone(), item.name.clone().filter(|n| !n.is_empty()))
                                })
                                .collect()
                        };
                        let exact: Vec<&str> = provider_models
                            .iter()
                            .filter(|(id, name)| id == m || name.as_deref() == Some(m))
                            .map(|(id, _)| id.as_str())
                            .collect();
                        if exact.len() == 1 {
                            exact[0].to_string()
                        } else if !exact.is_empty() {
                            return Err(format!(
                                "model `{m}` is ambiguous in provider `{matched_provider}`. All configured models:\n{}",
                                all_models_hint()
                            ));
                        } else {
                            let ci: Vec<&str> = provider_models
                                .iter()
                                .filter(|(id, name)| {
                                    id.eq_ignore_ascii_case(m)
                                        || name
                                            .as_deref()
                                            .is_some_and(|n| n.eq_ignore_ascii_case(m))
                                })
                                .map(|(id, _)| id.as_str())
                                .collect();
                            if ci.len() == 1 {
                                ci[0].to_string()
                            } else if provider_models.is_empty() {
                                m.to_string()
                            } else {
                                return Err(format!(
                                    "provider `{matched_provider}` has no model `{m}`. All configured models:\n{}",
                                    all_models_hint()
                                ));
                            }
                        }
                    }
                    None if matched_provider != parent.provider => found.model.clone(),
                    None => parent.model.clone(),
                };
                (matched_provider, model)
            }
            (None, Some(m)) => {
                // First look for exact matches across all configured providers, then
                // fall back to case-insensitive matching on model ID or display name.
                let exact: Vec<&(String, String, Option<String>)> = all_models
                    .iter()
                    .filter(|(_, id, name)| id == m || name.as_deref() == Some(m))
                    .collect();
                let candidates = if !exact.is_empty() {
                    exact
                } else {
                    all_models
                        .iter()
                        .filter(|(_, id, name)| {
                            id.eq_ignore_ascii_case(m)
                                || name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(m))
                        })
                        .collect()
                };
                if candidates.len() == 1 {
                    (candidates[0].0.clone(), candidates[0].1.clone())
                } else if candidates.len() > 1 {
                    let parent_matches: Vec<_> = candidates
                        .iter()
                        .filter(|(p, _, _)| p == &parent.provider)
                        .collect();
                    if parent_matches.len() == 1 {
                        (parent_matches[0].0.clone(), parent_matches[0].1.clone())
                    } else {
                        let matched_providers: Vec<&str> =
                            candidates.iter().map(|(p, _, _)| p.as_str()).collect();
                        return Err(format!(
                            "model `{m}` matches multiple providers ({}). Pass `provider` explicitly. All configured models:\n{}",
                            matched_providers.join(", "),
                            all_models_hint()
                        ));
                    }
                } else {
                    return Err(format!(
                        "unknown model `{m}`. All configured models:\n{}",
                        all_models_hint()
                    ));
                }
            }
            (None, None) => (parent.provider.clone(), parent.model.clone()),
        };

        let (_, mut found) = config.provider(Some(&provider_name))?;
        let switching_provider = provider_name != parent.provider;
        if !resolved_model.is_empty() {
            found.select(&resolved_model);
        }
        let same_model = !switching_provider && found.model == parent.model;
        let thinking = match asked_effort {
            Some(level) => level.to_string(),
            None if same_model => parent.thinking.clone(),
            None => String::new(),
        };
        let speed = if same_model {
            parent.speed.clone()
        } else {
            String::new()
        };
        let target = self.target(&provider_name, &found.model, &thinking, &speed)?;
        Ok((target, thinking, speed))
    }

    /// Creates a first-class persistent child session under `req.parent_id`,
    /// optionally forking context and/or switching provider/model, and starts it
    /// if `req.prompt` is non-empty.
    pub async fn spawn_session(self: &Arc<Self>, req: SpawnRequest) -> Result<Info, String> {
        let parent_host = self.host(&req.parent_id)?;
        let parent_info = parent_host.info();
        if !parent_info.cwd.is_dir() {
            return Err(format!(
                "the folder of the parent session, {}, is not there any more",
                parent_info.cwd.display()
            ));
        }

        let infos = self.all_infos();
        let (root_id, parent_depth) = Self::root_and_depth(&infos, &parent_info.id);
        if parent_depth >= MAX_DEPTH {
            return Err(format!(
                "maximum session nesting depth ({MAX_DEPTH}) reached"
            ));
        }

        let running_in_tree = {
            let hosts: Vec<Arc<Host>> = lock(&self.hosts).values().cloned().collect();
            hosts
                .into_iter()
                .filter(|host| {
                    host.is_running()
                        && host.info().parent_id.is_some()
                        && Self::root_and_depth(&infos, &host.id).0 == root_id
                })
                .count()
        };
        if running_in_tree >= MAX_RUNNING {
            return Err(format!(
                "{running_in_tree} child sessions are already running in this tree (limit {MAX_RUNNING}): wait for one to finish"
            ));
        }

        let (target, thinking, speed) = self.resolve_spawn_target(
            &parent_info,
            req.provider.as_deref(),
            req.model.as_deref(),
            req.effort.as_deref(),
        )?;

        let prompt_trimmed = req.prompt.trim();
        let title_trimmed = req.title.trim();
        let (title, renamed) = if !title_trimmed.is_empty() {
            (title_trimmed.chars().take(120).collect(), true)
        } else if req.fork && !parent_info.title.is_empty() {
            (format!("{} (fork)", parent_info.title), false)
        } else if !prompt_trimmed.is_empty() {
            (info::title_from(prompt_trimmed), false)
        } else {
            ("Child session".to_string(), false)
        };
        let (child_id, created_ms) = if req.fork {
            let snapshot = parent_host.sent_snapshot();
            let id = match snapshot {
                Some((history, instructions)) if !history.is_empty() => {
                    Session::fork_with_history(&self.home, &parent_info.id, history, instructions)
                }
                _ => Session::fork(&self.home, &parent_info.id, None),
            }
            .map_err(|error| format!("cannot fork child session: {error}"))?;
            (id, crate::util::unix_millis())
        } else {
            let mut tools: Vec<_> = tools::specs_for(Toolset::for_provider(&target.provider))
                .into_iter()
                .filter(|tool| !NOT_FOR_SUBAGENTS.contains(&tool.name.as_str()))
                .collect();
            let config = self.config()?;
            if !config.mcp_servers.is_empty() {
                let servers = mcp::Servers::new(
                    config.mcp_servers.clone(),
                    parent_info.cwd.clone(),
                    config.secret_env_names(),
                );
                for offer in servers.offers().await {
                    if let Ok(offered) = offer.tools {
                        for tool in offered {
                            if tools.iter().all(|known| known.name != tool.name) {
                                tools.push(tool);
                            }
                        }
                    }
                }
            }
            let models_text = prompt::models_section(&self.configured_models());
            let extra_system = format!("{models_text}{CHILD_ROLE}");
            let session = Session::create_with_extra(
                &self.home,
                NewSession {
                    cwd: Some(parent_info.cwd.clone()),
                    tools,
                },
                Some(&extra_system),
            )
            .map_err(|error| format!("cannot start child session: {error}"))?;
            let id = session.id().to_string();
            let created = session.meta.created * 1000;
            drop(session);
            (id, created)
        };

        let now = crate::util::unix_millis();
        let info = Info {
            id: child_id.clone(),
            parent_id: Some(parent_info.id.clone()),
            title: title.clone(),
            description: String::new(),
            renamed,
            created: created_ms,
            updated: now,
            cwd: parent_info.cwd.clone(),
            no_folder: parent_info.no_folder,
            provider: target.name.clone(),
            model: target.provider.model.clone(),
            thinking,
            speed,
            archived: false,
            forked_from: req.fork.then(|| parent_info.id.clone()),
            goal: None,
        };
        info::save(&self.home, &info).map_err(|error| error.to_string())?;
        self.cache_info(info.clone());
        self.sessions_changed();

        if req.by_user {
            let summary = if prompt_trimmed.is_empty() {
                format!(
                    "The user manually created a child session \"{}\" ({}, {}/{}) under you.",
                    info.title, info.id, info.provider, info.model
                )
            } else {
                format!(
                    "The user manually spawned a child session \"{}\" ({}, {}/{}) under you. It is running now; its report will arrive automatically when it finishes.",
                    info.title, info.id, info.provider, info.model
                )
            };
            let notice_text = format_session_event(
                &info,
                "spawned",
                "user",
                &summary,
                None,
                (!prompt_trimmed.is_empty()).then_some(prompt_trimmed),
            );
            self.notify_parent(
                &parent_info.id,
                TaskNotice {
                    task: format!("session:{}", info.id),
                    text: notice_text,
                    wake: false,
                },
            );
        }

        if !prompt_trimmed.is_empty() {
            let child_host = self.host(&child_id)?;
            let first = if req.fork && !req.by_user {
                fork_task(prompt_trimmed)
            } else {
                prompt_trimmed.to_string()
            };
            child_host
                .send_internal(Outgoing::from(first), false)
                .await?;
        }

        Ok(info)
    }

    /// Sends a follow-up message from a parent/ancestor session to a descendant session.
    pub async fn send_child(
        self: &Arc<Self>,
        parent_id: &str,
        id: &str,
        message: &str,
    ) -> Result<String, String> {
        let infos = self.all_infos();
        if !infos.contains_key(id) {
            return Err(format!("there is no session with id `{id}`"));
        }
        if !Self::is_descendant(&infos, parent_id, id) {
            return Err(format!(
                "session `{id}` is not a child or descendant of this session"
            ));
        }
        let child = self.host(id)?;
        let was_running = child.is_running();
        if let Some(parent) = self.loaded(parent_id) {
            parent.control.drop_notice(&format!("session:{id}"));
        }
        child
            .send_internal(Outgoing::from(message.to_string()), false)
            .await?;
        if was_running {
            Ok(format!(
                "Child session {id} is still working. It gets your message before its next step."
            ))
        } else {
            Ok(format!(
                "Child session {id} is working again, with everything it did before. Its next report will arrive automatically."
            ))
        }
    }

    /// Stops a running descendant session on behalf of its parent/ancestor agent.
    pub async fn stop_child(self: &Arc<Self>, parent_id: &str, id: &str) -> Result<String, String> {
        let infos = self.all_infos();
        if !infos.contains_key(id) {
            return Err(format!("there is no session with id `{id}`"));
        }
        if !Self::is_descendant(&infos, parent_id, id) {
            return Err(format!(
                "session `{id}` is not a child or descendant of this session"
            ));
        }
        let Some(child) = self.loaded(id) else {
            return Err(format!("child session `{id}` is not running"));
        };
        if !child.is_running() {
            return Err(format!("child session `{id}` is not running"));
        }
        child.suppress_next_idle();
        child.control.stop();
        if let Some(parent) = self.loaded(parent_id) {
            parent.control.drop_notice(&format!("session:{id}"));
        }
        Ok(format!("Stopped child session {id}."))
    }

    /// Updates a session's title from an Agent tool call. The caller may rename
    /// itself or any strict descendant; running sessions are not interrupted.
    pub async fn update_session_meta(
        self: &Arc<Self>,
        caller_id: &str,
        id: &str,
        title: String,
    ) -> Result<String, String> {
        let infos = self.all_infos();
        if !infos.contains_key(id) {
            return Err(format!("there is no session with id `{id}`"));
        }
        if id != caller_id && !Self::is_descendant(&infos, caller_id, id) {
            return Err(format!(
                "session `{id}` is not this session or a descendant of it"
            ));
        }
        let host = self.host(id)?;
        let updated = host
            .update_info(|info| {
                info.title = title.chars().take(120).collect();
                info.renamed = true;
            })
            .map(|_| host.info())?;
        Ok(format!(
            "Updated session `{id}`: title \"{}\"",
            updated.title
        ))
    }

    /// Stops and removes a single session's files without broadcasting.
    async fn delete_one(self: &Arc<Self>, id: &str) -> Result<Info, String> {
        let host = self.host(id)?;
        let info = host.info();
        host.suppress_next_idle();
        host.shut_down();
        self.terminals.close_session(id);
        for _ in 0..200 {
            if !host.control.is_running() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        host.unload().await?;
        lock(&self.hosts).remove(id);
        let sessions = self.home.sessions();
        for file in [format!("{id}.jsonl"), format!("{id}.info.json")] {
            match std::fs::remove_file(sessions.join(file)) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    return Err(error.to_string());
                }
                _ => {}
            }
        }
        self.uncache_info(id);
        match std::fs::remove_dir_all(sessions.join(id)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(error.to_string());
            }
            _ => {}
        }
        if info.no_folder
            && info.parent_id.is_none()
            && info.cwd.starts_with(
                std::fs::canonicalize(self.home.workspaces())
                    .unwrap_or_else(|_| self.home.workspaces()),
            )
        {
            // Fails, and rightly, if anything is in it.
            let _ = std::fs::remove_dir(&info.cwd);
        }
        Ok(info)
    }

    /// Stops a session and its entire descendant subtree and deletes their
    /// records and cron schedules. When `by_user` is true and the deleted root
    /// has a parent session, notifies that direct parent immediately.
    pub async fn delete_tree(
        self: &Arc<Self>,
        id: &str,
        by_user: bool,
    ) -> Result<(Option<Info>, usize), String> {
        let order = self.subtree_postorder(id);
        let targets = if order.is_empty() {
            vec![id.to_string()]
        } else {
            order
        };
        let count = targets.len();
        self.crons.remove_for_sessions(&targets);
        let mut removed_root = None;
        for target_id in targets {
            let info = self.delete_one(&target_id).await?;
            if target_id == id {
                removed_root = Some(info);
            }
        }
        if by_user
            && let Some(info) = &removed_root
            && let Some(parent_id) = info.parent_id.as_deref()
        {
            let title = if info.title.is_empty() {
                "Untitled"
            } else {
                &info.title
            };
            let summary = format!(
                "The user deleted child session \"{title}\" ({}) from the session tree.",
                info.id
            );
            let text = format_session_event(info, "removed", "user", &summary, None, None);
            self.notify_parent(
                parent_id,
                TaskNotice {
                    task: format!("session:{}", info.id),
                    text,
                    wake: true,
                },
            );
        }
        self.sessions_changed();
        Ok((removed_root, count))
    }

    /// Maximum relative height of the subtree rooted at `node` (0 for a leaf).
    fn subtree_height(infos: &HashMap<String, Info>, node: &str) -> usize {
        let mut children_map: HashMap<&str, Vec<&str>> = HashMap::new();
        for info in infos.values() {
            if let Some(parent) = info.parent_id.as_deref() {
                children_map
                    .entry(parent)
                    .or_default()
                    .push(info.id.as_str());
            }
        }
        fn depth_of<'a>(
            id: &'a str,
            children_map: &HashMap<&'a str, Vec<&'a str>>,
            seen: &mut HashSet<&'a str>,
        ) -> usize {
            if !seen.insert(id) {
                return 0;
            }
            let max_child = children_map
                .get(id)
                .map(|kids| {
                    kids.iter()
                        .map(|kid| 1 + depth_of(kid, children_map, seen))
                        .max()
                        .unwrap_or(0)
                })
                .unwrap_or(0);
            seen.remove(id);
            max_child
        }
        let mut seen = HashSet::new();
        depth_of(node, &children_map, &mut seen)
    }

    /// Root-only tree reorganization: moves `id` under `new_parent_id` without
    /// stopping or interrupting `id`, verifying ownership, acyclicity, and the
    /// 5-level (`MAX_DEPTH == 4`) depth limit.
    pub async fn reparent_session(
        self: &Arc<Self>,
        caller_id: &str,
        id: &str,
        new_parent_id: &str,
        note: Option<String>,
    ) -> Result<String, String> {
        let infos = self.all_infos();
        let caller = infos
            .get(caller_id)
            .ok_or_else(|| format!("there is no session with id `{caller_id}`"))?;
        if caller.parent_id.is_some() {
            return Err("only the root session may call reparent_session".into());
        }
        if id == caller_id {
            return Err("cannot reparent the root session itself".into());
        }
        if !infos.contains_key(id) {
            return Err(format!("there is no session with id `{id}`"));
        }
        if !Self::is_descendant(&infos, caller_id, id) {
            return Err(format!(
                "session `{id}` is not a descendant of this root session"
            ));
        }
        if !infos.contains_key(new_parent_id) {
            return Err(format!("there is no session with id `{new_parent_id}`"));
        }
        if new_parent_id != caller_id && !Self::is_descendant(&infos, caller_id, new_parent_id) {
            return Err(format!(
                "target parent `{new_parent_id}` is not in this session tree"
            ));
        }
        if new_parent_id == id || Self::is_descendant(&infos, id, new_parent_id) {
            return Err(format!(
                "cannot reparent `{id}` under itself or one of its own descendants (`{new_parent_id}`)"
            ));
        }
        let (_, new_parent_depth) = Self::root_and_depth(&infos, new_parent_id);
        let moved_height = Self::subtree_height(&infos, id);
        if new_parent_depth + 1 + moved_height > MAX_DEPTH {
            return Err(format!(
                "reparenting `{id}` under `{new_parent_id}` would reach depth {}, exceeding the maximum tree depth ({MAX_DEPTH}, 5 levels total: depth 0 root through depth 4)",
                new_parent_depth + 1 + moved_height
            ));
        }

        let old_parent_id = infos[id].parent_id.clone();
        if old_parent_id.as_deref() == Some(new_parent_id) {
            return Ok(format!(
                "Session `{id}` is already under `{new_parent_id}`."
            ));
        }

        let target_host = self.host(id)?;
        target_host.update_info(|info| {
            info.parent_id = Some(new_parent_id.to_string());
        })?;
        let moved_info = target_host.info();
        let moved_title = if moved_info.title.is_empty() {
            "Untitled"
        } else {
            moved_info.title.as_str()
        };

        // Notify the new parent (when not root) to take ownership of this child.
        if new_parent_id != caller_id {
            let summary = format!(
                "Root session reassigned child session \"{moved_title}\" ({id}) under you. Its future reports will arrive here automatically."
            );
            let text = format_session_event(
                &moved_info,
                "reparented",
                "agent",
                &summary,
                None,
                note.as_deref(),
            );
            self.notify_parent(
                new_parent_id,
                TaskNotice {
                    task: format!("reparent:{id}"),
                    text,
                    wake: false,
                },
            );
        }

        // Notify the previous parent (when not root) passively that the child moved out.
        if let Some(old_pid) = old_parent_id.as_deref()
            && old_pid != caller_id
        {
            let summary = format!(
                "Root session moved child session \"{moved_title}\" ({id}) out from under you to `{new_parent_id}`."
            );
            let text =
                format_session_event(&moved_info, "reparented", "agent", &summary, None, None);
            self.notify_parent(
                old_pid,
                TaskNotice {
                    task: format!("reparent:{id}"),
                    text,
                    wake: false,
                },
            );
        }

        Ok(format!(
            "Moved session `{id}` (\"{moved_title}\") under `{new_parent_id}` without interrupting it."
        ))
    }

    /// Deletes a strict descendant session on behalf of an Agent tool call.
    pub async fn delete_descendant(
        self: &Arc<Self>,
        caller_id: &str,
        id: &str,
    ) -> Result<String, String> {
        if id == caller_id {
            return Err("cannot delete the current session itself".into());
        }
        let infos = self.all_infos();
        if !infos.contains_key(id) {
            return Err(format!("there is no session with id `{id}`"));
        }
        if !Self::is_descendant(&infos, caller_id, id) {
            return Err(format!(
                "session `{id}` is not a child or descendant of this session"
            ));
        }
        if let Some(caller) = self.loaded(caller_id) {
            caller.control.drop_notice(&format!("session:{id}"));
        }
        let (removed, count) = self.delete_tree(id, false).await?;
        let title = removed
            .as_ref()
            .map(|info| info.title.as_str())
            .filter(|t| !t.is_empty())
            .unwrap_or("Untitled");
        if count > 1 {
            Ok(format!(
                "Deleted session `{id}` (\"{title}\") and {} descendant(s).",
                count - 1
            ))
        } else {
            Ok(format!("Deleted session `{id}` (\"{title}\")."))
        }
    }

    /// Human-readable tree listing for `list_sessions`.
    pub fn describe_tree(&self, session_id: &str) -> String {
        let infos = self.all_infos();
        if !infos.contains_key(session_id) {
            return "No sessions found in this tree.".into();
        }
        let (root_id, _) = Self::root_and_depth(&infos, session_id);
        let mut children_map: HashMap<String, Vec<String>> = HashMap::new();
        for info in infos.values() {
            if let Some(parent) = &info.parent_id {
                children_map
                    .entry(parent.clone())
                    .or_default()
                    .push(info.id.clone());
            }
        }
        for list in children_map.values_mut() {
            list.sort_by_key(|id| infos.get(id).map_or(0, |i| i.created));
        }

        let mut lines = Vec::new();
        let mut stack: Vec<(String, usize)> = vec![(root_id, 0)];
        let mut seen = HashSet::new();
        while let Some((id, depth)) = stack.pop() {
            if !seen.insert(id.clone()) {
                continue;
            }
            let Some(info) = infos.get(&id) else {
                continue;
            };
            let host = self.loaded(&id);
            let state = match host {
                Some(h) if h.is_waiting() => "waiting",
                Some(h) if h.is_running() => "running",
                Some(h) if h.is_failed() => "failed",
                _ => "idle",
            };
            let indent = "  ".repeat(depth);
            let marker = if id == session_id { " (you)" } else { "" };
            let title = if info.title.is_empty() {
                "Untitled"
            } else {
                &info.title
            };
            lines.push(format!(
                "{indent}- {id}{marker} [{state}] \"{title}\" ({}/{})",
                info.provider, info.model
            ));
            if let Some(children) = children_map.get(&id) {
                for child in children.iter().rev() {
                    stack.push((child.clone(), depth + 1));
                }
            }
        }
        if lines.is_empty() {
            "No sessions found in this tree.".into()
        } else {
            lines.join("\n")
        }
    }

    pub fn sessions_changed(&self) {
        // Listing takes the hosts lock, so it must not already be held.
        self.broadcast(&json!({"event": "sessions", "data": self.session_list()}));
    }

    /// Remembers the update-resume marker this daemon consumed at startup.
    pub fn set_last_resume(&self, marker: super::update_resume::ResumeMarker) {
        *lock(&self.last_resume) = Some(marker);
    }

    /// The resume summary for the interface's post-update toast.
    pub fn last_resume_json(&self) -> Value {
        match lock(&self.last_resume).clone() {
            Some(marker) => json!({
                "version": marker.to_version,
                "from_version": marker.from_version,
                "sessions": marker.sessions,
            }),
            None => json!({"version": null, "sessions": []}),
        }
    }

    pub fn config(&self) -> Result<Config, String> {
        let mut config = Config::load(&self.home.config_file())?;
        if let Some(pushed) = lock(&self.pushed).as_ref() {
            config.providers.extend(pushed.providers.clone());
            config.default = pushed.default.clone().or(config.default);
        }
        Ok(config)
    }

    /// The providers an interface can offer. Keys never leave the daemon.
    pub fn settings(&self) -> Result<Value, String> {
        let config = self.config()?;
        let signed_in = self.chatgpt.status().signed_in;
        let providers: Vec<Value> = config
            .providers
            .iter()
            .map(|(name, p)| {
                if p.auth == Auth::Chatgpt {
                    return json!({
                        "name": name,
                        "protocol": p.protocol,
                        "base_url": p.base_url,
                        "model": p.model,
                        "models": model_list(p),
                        "auth": "chatgpt",
                        "has_key": signed_in,
                        "key_source": "chatgpt",
                        "key_env": null,
                    });
                }
                let given = lock(&self.pushed)
                    .as_ref()
                    .is_some_and(|pushed| pushed.providers.contains_key(name));
                // Avoid redundant keychain lookups when config already provides
                // the key (or when checking both `has_key` and `key_source`).
                let keychain_key = if !given && p.api_key_env.is_none() && p.api_key.is_none() {
                    self.secrets.get(name)
                } else {
                    None
                };
                let has_key = if !given && p.api_key_env.is_none() && p.api_key.is_none() {
                    keychain_key.is_some()
                } else {
                    p.key().ok().flatten().is_some()
                };
                json!({
                    "name": name,
                    "protocol": p.protocol,
                    "base_url": p.base_url,
                    "model": p.model,
                    "models": model_list(p),
                    "has_key": has_key,
                    // How the key is found, never the key.
                    "key_source": if p.api_key_env.is_some() { "environment" }
                        else if p.api_key.is_some() { "config" }
                        else if keychain_key.is_some() { "keychain" }
                        else { "none" },
                    "key_env": p.api_key_env,
                })
            })
            .collect();
        let default = config.provider(None).ok().map(|(name, _)| name);
        Ok(json!({
            "providers": providers,
            "default": default,
            "chatgpt": super::chatgpt::state(self, &config),
        }))
    }

    /// A key the config names wins over one saved from the app.
    pub fn key(&self, name: &str, provider: &Provider) -> Result<Option<String>, String> {
        // A service another computer gave comes with its key, or has none.
        let given = lock(&self.pushed)
            .as_ref()
            .is_some_and(|pushed| pushed.providers.contains_key(name));
        if !given && provider.api_key_env.is_none() && provider.api_key.is_none() {
            return Ok(self.secrets.get(name));
        }
        provider.key()
    }

    pub fn settings_changed(self: &Arc<Self>) {
        self.announce_settings();
        self.remotes.settings_changed(self);
    }

    /// Shows a change that hosts have no part in, such as a sign-in under way.
    pub fn announce_settings(&self) {
        if let Ok(settings) = self.settings() {
            self.broadcast(&json!({"event": "settings", "data": settings}));
        }
    }

    /// Why `model` of the service `provider` may not be used here, if the app
    /// that set this host up keeps it for its own computer.
    pub fn kept_elsewhere(&self, provider: &str, model: &str) -> Option<String> {
        lock(&self.pushed)
            .as_ref()?
            .local_only
            .get(provider)?
            .iter()
            .any(|kept| kept == model)
            .then(|| {
                format!(
                    "`{model}` is set to be used only on your own computer. Pick another model."
                )
            })
    }

    /// Resolves what a session should talk to. Empty names mean the default.
    pub fn target(
        &self,
        provider: &str,
        model: &str,
        thinking: &str,
        speed: &str,
    ) -> Result<Target, String> {
        let config = self.config()?;
        let wanted = (!provider.is_empty()).then_some(provider);
        // Asked first: a service with nothing but such models is not here at all.
        if let Some(why) = self.kept_elsewhere(provider, model) {
            return Err(why);
        }
        let (name, mut found) = config.provider(wanted)?;
        if !model.is_empty() {
            found.select(model);
        }
        if let Some(why) = self.kept_elsewhere(&name, &found.model) {
            return Err(why);
        }
        crate::thinking::apply(&mut found, thinking);
        crate::thinking::apply_speed(&mut found, speed);
        let api_key = match found.auth {
            Auth::Key => Key::Fixed(self.key(&name, &found)?),
            Auth::Chatgpt => Key::Chatgpt(self.chatgpt.clone()),
        };
        Ok(Target {
            name,
            api_key,
            provider: found,
            limits: config.limits.clone(),
            hidden_env: config.secret_env_names(),
        })
    }
}

/// Exposes `Arc<Hub>` to agent tool calls as a `SessionTree`.
pub struct HubTree(pub Arc<Hub>);

impl SessionTree for HubTree {
    fn spawn(&self, req: SpawnRequest) -> BoxFuture<'_, Result<SpawnedSession, String>> {
        let hub = self.0.clone();
        Box::pin(async move {
            let info = hub.spawn_session(req).await?;
            Ok(SpawnedSession {
                id: info.id,
                title: info.title,
                provider: info.provider,
                model: info.model,
            })
        })
    }

    fn send(
        &self,
        parent_id: &str,
        id: &str,
        message: &str,
    ) -> BoxFuture<'_, Result<String, String>> {
        let hub = self.0.clone();
        let parent_id = parent_id.to_string();
        let id = id.to_string();
        let message = message.to_string();
        Box::pin(async move { hub.send_child(&parent_id, &id, &message).await })
    }

    fn stop(&self, parent_id: &str, id: &str) -> BoxFuture<'_, Result<String, String>> {
        let hub = self.0.clone();
        let parent_id = parent_id.to_string();
        let id = id.to_string();
        Box::pin(async move { hub.stop_child(&parent_id, &id).await })
    }

    fn list(&self, session_id: &str) -> String {
        self.0.describe_tree(session_id)
    }

    fn update_meta(
        &self,
        caller_id: &str,
        id: &str,
        title: String,
    ) -> BoxFuture<'_, Result<String, String>> {
        let hub = self.0.clone();
        let caller_id = caller_id.to_string();
        let id = id.to_string();
        Box::pin(async move { hub.update_session_meta(&caller_id, &id, title).await })
    }

    fn delete(&self, caller_id: &str, id: &str) -> BoxFuture<'_, Result<String, String>> {
        let hub = self.0.clone();
        let caller_id = caller_id.to_string();
        let id = id.to_string();
        Box::pin(async move { hub.delete_descendant(&caller_id, &id).await })
    }

    fn reparent(
        &self,
        caller_id: &str,
        id: &str,
        new_parent_id: &str,
        note: Option<String>,
    ) -> BoxFuture<'_, Result<String, String>> {
        let hub = self.0.clone();
        let caller_id = caller_id.to_string();
        let id = id.to_string();
        let new_parent_id = new_parent_id.to_string();
        Box::pin(async move {
            hub.reparent_session(&caller_id, &id, &new_parent_id, note)
                .await
        })
    }

    fn configured_models(&self) -> Vec<(String, String, Option<String>)> {
        self.0.configured_models()
    }
}

fn attr_clean(text: &str) -> String {
    text.replace(['"', '\n', '\r'], " ")
}

fn body_clean(text: &str) -> String {
    text.replace("</session_event>", "< /session_event>")
        .replace("</message>", "< /message>")
        .replace("</user_message>", "< /user_message>")
}

/// Formats a structured `<session_event>` block delivered to a parent session.
pub(crate) fn format_session_event(
    child: &Info,
    kind: &str,
    by: &str,
    summary: &str,
    user_message: Option<&str>,
    body: Option<&str>,
) -> String {
    let title = if child.title.is_empty() {
        "Untitled"
    } else {
        child.title.as_str()
    };
    let model = if child.provider.is_empty() {
        child.model.clone()
    } else if child.model.is_empty() {
        child.provider.clone()
    } else {
        format!("{}/{}", child.provider, child.model)
    };
    let mut out = format!(
        "<session_event id=\"{}\" title=\"{}\" kind=\"{kind}\" by=\"{by}\" model=\"{}\">\n{}\n",
        attr_clean(&child.id),
        attr_clean(title),
        attr_clean(&model),
        body_clean(summary),
    );
    if let Some(msg) = user_message.filter(|s| !s.trim().is_empty()) {
        out.push_str("<user_message>\n");
        out.push_str(&body_clean(msg.trim()));
        out.push_str("\n</user_message>\n");
    }
    if let Some(msg) = body.filter(|s| !s.trim().is_empty()) {
        out.push_str("<message>\n");
        out.push_str(&body_clean(msg.trim()));
        out.push_str("\n</message>\n");
    }
    out.push_str("</session_event>");
    out
}
