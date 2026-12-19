//! What the daemon's sessions share: the data directory, the configuration
//! and the connected clients.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;
use tokio_util::sync::CancellationToken;

use crate::config::{Config, Limits, Model, Provider};
use crate::control::TaskNotice;
use crate::home::Home;
use crate::mcp;
use crate::message::Outgoing;
use crate::prompt;
use crate::secrets;
use crate::store::{NewSession, Session};
use crate::thinking;
use crate::tools::sessions::{
    BoxFuture, CHILD_ROLE, MAX_DEPTH, MAX_RUNNING, SessionTree, SpawnRequest, SpawnedSession,
    fork_task,
};
use crate::tools::{self, Role, Toolset};

use super::cron::CronStore;
use super::host::{Host, lock};
use super::info::{self, Info};
use super::terminal;
use super::tree::{self, Infos, is_descendant, root_and_depth};

fn unknown_session(id: &str) -> String {
    format!(
        "there is no session with id `{id}`. Check the ID in this tree with list_sessions(scope=\"tree\")."
    )
}

struct Client {
    out: UnboundedSender<String>,
    subscriptions: HashMap<String, Subscription>,
}

#[derive(Default)]
struct Subscription {
    watching: bool,
    /// Monotonic per-session epoch bumped on every open/close so an async cold
    /// `session.open` cannot re-subscribe after a subsequent `session.close`.
    epoch: u64,
}

impl Client {
    fn subscription(&mut self, session: &str) -> &mut Subscription {
        self.subscriptions.entry(session.to_owned()).or_default()
    }

    fn watches(&self, session: &str) -> bool {
        self.subscriptions.get(session).is_some_and(|s| s.watching)
    }
}

struct InfosCache {
    dir_mtime: Option<SystemTime>,
    by_id: Infos,
}

fn sessions_dir_mtime(home: &Home) -> Option<SystemTime> {
    std::fs::metadata(home.sessions())
        .and_then(|meta| meta.modified())
        .ok()
}

/// How long changes to the list of sessions are gathered before clients are told.
const SESSIONS_SETTLE: std::time::Duration = std::time::Duration::from_millis(40);

// Keep fast switches warm, but never reset a session's automatic wake budget
// while it could still count towards the sliding window.
const WARM_HOSTS: usize = 8;
const IDLE_TTL: Duration = Duration::from_secs(300);
const SWEEP_INTERVAL: Duration = Duration::from_secs(30);

/// Everything an agent needs to talk to a model.
pub struct Target {
    pub name: String,
    pub provider: Provider,
    pub api_key: Option<String>,
    pub limits: Limits,
    pub hidden_env: Vec<String>,
}

/// The interface and the prompt share a catalog. A service that names one
/// model without listing it has that one.
fn models(provider: &Provider) -> Cow<'_, [Model]> {
    if provider.models.is_empty() && !provider.model.is_empty() {
        Cow::Owned(vec![Model {
            id: provider.model.clone(),
            images: true,
            ..Model::default()
        }])
    } else {
        Cow::Borrowed(&provider.models)
    }
}

fn model_list(provider: &Provider) -> Vec<Value> {
    models(provider)
        .iter()
        .map(|model| {
            json!({
                "id": model.id,
                "protocol": model.protocol,
                "name": model.name,
                "context_window": model.context_window.unwrap_or(provider.context_window),
                "max_output_tokens": model.max_output_tokens.unwrap_or(provider.max_output_tokens),
                "images": model.images,
                "thinking": model.thinking,
                "levels": crate::thinking::offered(Some(model)),
                "fast": model.fast,
                "ultrafast": model.ultrafast,
                "speeds": crate::thinking::speeds(model.protocol.unwrap_or(provider.protocol), model),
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
    clients: Mutex<HashMap<u64, Client>>,
    pub hosts: Mutex<HashMap<String, Arc<Host>>>,
    /// High-water mark across host lifetimes, not a per-session tombstone map.
    next_seq: AtomicU64,
    /// In-memory cache of local session `.info.json` files keyed by directory mtime.
    infos: Mutex<Option<InfosCache>>,
    /// Persistent Agent-created cron schedules.
    pub crons: Arc<CronStore>,
    /// Set when the list of sessions changed and the clients have not been told.
    sessions_dirty: tokio::sync::Notify,
    /// The update-resume marker consumed by this daemon at startup (for the UI toast).
    last_resume: Mutex<Option<super::update_resume::ResumeMarker>>,
    /// Set by `shutdown(preserve_tasks: true)` so detached background commands survive exit.
    pub preserve_tasks: std::sync::atomic::AtomicBool,
    /// Cancelled when the daemon should exit.
    pub shutdown: CancellationToken,
}

impl Hub {
    pub fn new(home: Home) -> Arc<Hub> {
        let crons = CronStore::load(&home);
        Arc::new(Hub {
            secrets: secrets::open(home.root()),
            terminals: terminal::Terminals::default(),
            home,
            clients: Mutex::default(),
            hosts: Mutex::default(),
            next_seq: AtomicU64::new(0),
            infos: Mutex::default(),
            crons,
            sessions_dirty: tokio::sync::Notify::new(),
            last_resume: Mutex::default(),
            preserve_tasks: std::sync::atomic::AtomicBool::new(false),
            shutdown: CancellationToken::new(),
        })
    }

    pub fn connect(&self, client: u64, out: UnboundedSender<String>) {
        lock(&self.clients).insert(
            client,
            Client {
                out,
                subscriptions: HashMap::new(),
            },
        );
    }

    pub fn disconnect(&self, client: u64) {
        let removed = lock(&self.clients).remove(&client);
        if let Some(client) = removed {
            for (id, sub) in client.subscriptions {
                if sub.watching
                    && let Some(host) = self.loaded(&id)
                {
                    host.touch();
                }
            }
        }
    }

    fn advance_watch(&self, client: u64, session: &str, watching: Option<bool>) -> u64 {
        let mut clients = lock(&self.clients);
        let Some(client) = clients.get_mut(&client) else {
            return 0;
        };
        let sub = client.subscription(session);
        sub.epoch += 1;
        if let Some(watching) = watching {
            sub.watching = watching;
        }
        sub.epoch
    }

    pub fn watch(&self, client: u64, session: &str) {
        self.advance_watch(client, session, Some(true));
    }

    /// Bumps and returns the per-session open epoch before spawning an async cold open.
    pub fn begin_open(&self, client: u64, session: &str) -> u64 {
        self.advance_watch(client, session, None)
    }

    /// Subscribes only if no newer open/close occurred for `(client, session)`.
    pub fn watch_if_epoch(&self, client: u64, session: &str, epoch: u64) -> bool {
        if let Some(sub) = lock(&self.clients)
            .get_mut(&client)
            .map(|client| client.subscription(session))
            && sub.epoch == epoch
        {
            sub.watching = true;
            return true;
        }
        false
    }

    pub fn unwatch(&self, client: u64, session: &str) {
        if let Some(host) = self.loaded(session) {
            host.touch();
        }
        self.advance_watch(client, session, Some(false));
    }

    pub fn has_watchers(&self, session: &str) -> bool {
        lock(&self.clients)
            .values()
            .any(|client| client.watches(session))
    }

    pub fn send_to(&self, client: u64, message: &Value) {
        self.send_raw_to(client, message.to_string());
    }

    pub fn send_raw_to(&self, client: u64, text: String) {
        if let Some(client) = lock(&self.clients).get(&client) {
            let _ = client.out.send(text);
        }
    }

    pub fn send_to_watchers(&self, session: &str, message: &Value) {
        self.send_watching(session, || message.to_string());
    }

    pub fn send_raw_to_watchers(&self, session: &str, text: String) {
        self.send_watching(session, || text);
    }

    fn send_watching(&self, session: &str, serialize: impl FnOnce() -> String) {
        let text = std::cell::LazyCell::new(serialize);
        for client in lock(&self.clients).values() {
            if client.watches(session) {
                let _ = client.out.send((*text).clone());
            }
        }
    }

    pub fn broadcast(&self, message: &Value) {
        let text = message.to_string();
        for client in lock(&self.clients).values() {
            let _ = client.out.send(text.clone());
        }
    }

    /// The host of a session, loading it on first use.
    pub fn host(self: &Arc<Self>, id: &str) -> Result<Arc<Host>, String> {
        let mut hosts = lock(&self.hosts);
        if let Some(host) = hosts.get(id) {
            host.touch();
            return Ok(host.clone());
        }
        let host = Host::load(self.clone(), id)?;
        hosts.insert(id.to_string(), host.clone());
        Ok(host)
    }

    pub fn loaded(&self, id: &str) -> Option<Arc<Host>> {
        lock(&self.hosts).get(id).cloned()
    }

    /// Release the registry lock before taking any individual host's locks.
    pub(super) fn loaded_hosts(&self) -> Vec<Arc<Host>> {
        lock(&self.hosts).values().cloned().collect()
    }

    // In-session events must stay contiguous; on reload start strictly above
    // all previous snapshots/events so a stale since_seq can never hit again.
    pub(super) fn next_snapshot_seq(&self) -> u64 {
        self.next_seq.fetch_add(1, Ordering::Relaxed)
    }

    pub(super) fn observe_seq(&self, seq: u64) {
        self.next_seq.fetch_max(seq + 1, Ordering::Relaxed);
    }

    pub(super) async fn sweep_idle(self: Arc<Self>) {
        loop {
            tokio::select! {
                _ = self.shutdown.cancelled() => return,
                _ = tokio::time::sleep(SWEEP_INTERVAL) => {}
            }
            let hub = self.clone();
            if let Err(error) =
                tokio::task::spawn_blocking(move || hub.reclaim_idle(Instant::now())).await
            {
                eprintln!("irisd: idle sweep failed: {error}");
            }
        }
    }

    /// Also covers unwatched children and sessions that finished after close.
    pub(super) fn reclaim_idle(&self, now: Instant) {
        let mut candidates: Vec<_> = self
            .loaded_hosts()
            .into_iter()
            .map(|host| (host.last_use(), host))
            .collect();
        candidates.sort_unstable_by_key(|(last, _)| std::cmp::Reverse(*last));
        let mut warm = 0;
        for (last, host) in candidates {
            if Arc::strong_count(&host) != 2 || self.has_watchers(&host.id) {
                continue;
            }
            warm += 1;
            let age = now.saturating_duration_since(last);
            if age < crate::control::WAKE_WINDOW
                || (warm <= WARM_HOSTS && age < IDLE_TTL)
                || !host.reclaimable()
            {
                continue;
            }

            // A lookup pins the host for the entire operation. Check identity,
            // recent uses and subscriptions again under their registry locks;
            // try_unwrap atomically excludes a racing weak watcher upgrade.
            let mut hosts = lock(&self.hosts);
            let clients = lock(&self.clients);
            if !hosts.get(&host.id).is_some_and(|h| Arc::ptr_eq(h, &host))
                || clients.values().any(|c| c.watches(&host.id))
                || host.last_use() != last
                || Arc::strong_count(&host) != 2
            {
                continue;
            }
            let (id, registered) = hosts.remove_entry(&host.id).unwrap();
            drop(host);
            match Arc::try_unwrap(registered) {
                Err(busy) => {
                    hosts.insert(id, busy);
                }
                Ok(retired) => {
                    drop(clients);
                    // Release the Agent's session file lock before a concurrent
                    // host() can reload. Never quit, cancel or forget news here.
                    drop(retired);
                }
            }
        }
    }

    pub fn cache_info(&self, info: Info) {
        if let Some(cache) = lock(&self.infos).as_mut() {
            cache.by_id.insert(info.id.clone(), info);
            cache.dir_mtime = sessions_dir_mtime(&self.home);
        }
    }

    pub fn uncache_info(&self, id: &str) {
        if let Some(cache) = lock(&self.infos).as_mut() {
            cache.by_id.remove(id);
            cache.dir_mtime = sessions_dir_mtime(&self.home);
        }
    }

    fn local_infos(&self) -> Infos {
        // Serialize a cache miss with cache_info/uncache_info. Otherwise a scan
        // started before an archive can publish the old flag with the new mtime.
        let mut slot = lock(&self.infos);
        let current_mtime = sessions_dir_mtime(&self.home);
        if let Some(cache) = slot.as_ref()
            && cache.dir_mtime == current_mtime
        {
            return cache.by_id.clone();
        }
        let fresh: Infos = info::scan(&self.home)
            .into_iter()
            .map(|item| (item.id.clone(), item))
            .collect();
        *slot = Some(InfosCache {
            dir_mtime: current_mtime,
            by_id: fresh.clone(),
        });
        fresh
    }

    /// Every session with what is happening in it.
    pub fn session_list(&self) -> Value {
        // Tree operations and cron checks need the map, not a sorted list.
        let mut infos: Vec<_> = self.local_infos().into_values().collect();
        info::sort_recent(&mut infos);
        let list: Vec<Value> = infos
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
            for model in models(provider).iter() {
                let name = model
                    .name
                    .as_ref()
                    .filter(|n| !n.is_empty() && *n != &model.id);
                out.push((provider_name.clone(), model.id.clone(), name.cloned()));
            }
        }
        out
    }

    /// The latest info map for all local sessions (preferring loaded hosts).
    pub(crate) fn all_infos(&self) -> Infos {
        let mut infos = self.local_infos();
        for host in self.loaded_hosts() {
            if let Some(info) = infos.get_mut(&host.id) {
                *info = host.info();
            }
        }
        infos
    }

    /// Returns `id` and all its descendants in post-order (leaves first, `id` last).
    pub fn subtree_postorder(&self, id: &str) -> Vec<String> {
        tree::postorder(&self.all_infos(), id)
    }

    /// Resolve child models against the same catalog shown in the prompt.
    fn child_model(
        config: &Config,
        parent: &Info,
        asked_provider: Option<&str>,
        asked_model: Option<&str>,
    ) -> Result<(String, String), String> {
        let all_models = std::cell::LazyCell::new(|| Self::models_from_config(config));
        let error = |reason: String| {
            let lines = prompt::models_list_lines(&all_models);
            let hint = if lines.is_empty() {
                "(none configured)"
            } else {
                lines.trim_end()
            };
            format!("{reason}. All configured models:\n{hint}")
        };
        let provider = match asked_provider {
            Some("inherit") => Some(parent.provider.as_str()),
            Some(p) if !config.providers.contains_key(p) => {
                let mut found = config
                    .providers
                    .keys()
                    .filter(|k| k.eq_ignore_ascii_case(p));
                match (found.next(), found.next()) {
                    (Some(name), None) => Some(name.as_str()),
                    _ => return Err(error(format!("unknown provider `{p}`"))),
                }
            }
            other => other,
        };
        if asked_model == Some("inherit") {
            // Inherit the id, not a display name that could select some other model.
            let p = provider.unwrap_or(&parent.provider);
            let id = if parent.model.is_empty() {
                &config.provider(Some(&parent.provider))?.1.model
            } else {
                &parent.model
            };
            if p != parent.provider && !all_models.iter().any(|(name, m, _)| name == p && m == id) {
                return Err(error(format!("provider `{p}` has no model `{id}`")));
            }
            return Ok((p.into(), id.clone()));
        }
        let Some(model) = asked_model else {
            let p = provider.unwrap_or(&parent.provider);
            let selected = config
                .providers
                .get(p)
                .ok_or_else(|| format!("provider `{p}` is not in config.toml"))?;
            // Resolve a legacy parent's blank model before inheriting model-specific settings.
            let model = if p == parent.provider && !parent.model.is_empty() {
                &parent.model
            } else {
                &selected.model
            };
            return Ok((p.into(), model.clone()));
        };
        // Exact IDs and display names take priority, even over a case-insensitive
        // match in the parent's provider.
        let candidates = |matches: fn(&str, &str) -> bool| {
            all_models
                .iter()
                .filter(|(p, id, name)| {
                    provider.is_none_or(|wanted| p == wanted)
                        && (matches(id, model)
                            || name.as_deref().is_some_and(|n| matches(n, model)))
                })
                .collect::<Vec<_>>()
        };
        let mut found = candidates(str::eq);
        let exact = !found.is_empty();
        if !exact {
            found = candidates(str::eq_ignore_ascii_case);
        }
        if let [(p, id, _)] = found.as_slice() {
            return Ok((p.clone(), id.clone()));
        }
        if let Some(p) = provider {
            return Err(error(if exact {
                format!("model `{model}` is ambiguous in provider `{p}`")
            } else {
                format!("provider `{p}` has no model `{model}`")
            }));
        }
        if found.is_empty() {
            return Err(error(format!("unknown model `{model}`")));
        }
        let mut local = found.iter().filter(|(p, _, _)| p == &parent.provider);
        if let (Some((p, id, _)), None) = (local.next(), local.next()) {
            return Ok((p.clone(), id.clone()));
        }
        let names = found.iter().map(|(p, _, _)| p.as_str()).collect::<Vec<_>>();
        Err(error(format!(
            "model `{model}` matches multiple providers ({}). Pass `provider` explicitly",
            names.join(", ")
        )))
    }

    /// Only fresh sessions discover MCP tools. Re-evaluate built-ins for each role.
    pub(super) async fn create_record(
        &self,
        config: &Config,
        target: &Target,
        cwd: Option<PathBuf>,
        child: bool,
    ) -> Result<(Session, Vec<String>), String> {
        let role = if child { Role::Child } else { Role::Root };
        let mut tools = tools::available(
            Toolset::for_provider(&target.provider),
            role,
            &target.provider,
            true,
        );
        let mut warnings = Vec::new();
        if !config.mcp_servers.is_empty() {
            let servers = mcp::Servers::new(
                config.mcp_servers.clone(),
                cwd.clone()
                    .unwrap_or_else(|| self.home.root().to_path_buf()),
                target.hidden_env.clone(),
            );
            let mut names: HashSet<_> = tools.iter().map(|t| t.name.clone()).collect();
            for offer in servers.offers().await {
                match offer.tools {
                    Ok(offered) => {
                        tools.extend(offered.into_iter().filter(|t| names.insert(t.name.clone())))
                    }
                    Err(error) => warnings.push(format!(
                        "MCP server {} is not available in this conversation: {error}",
                        offer.server
                    )),
                }
            }
        }
        let mut extra = prompt::models_section(&Self::models_from_config(config));
        let kind = if child {
            extra.push_str(CHILD_ROLE);
            "child session"
        } else {
            "a conversation"
        };
        let session =
            Session::create_with_extra(&self.home, NewSession { cwd, tools }, Some(&extra))
                .map_err(|error| format!("cannot start {kind}: {error}"))?;
        Ok((session, warnings))
    }

    pub(super) fn persist(&self, info: &Info) -> Result<(), String> {
        info::save(&self.home, info).map_err(|error| error.to_string())?;
        self.cache_info(info.clone());
        Ok(())
    }

    pub(super) fn register(&self, info: &Info) -> Result<(), String> {
        self.persist(info)?;
        self.sessions_changed();
        Ok(())
    }

    /// Creates a first-class persistent child session under `req.parent_id`,
    /// optionally forking context and/or switching provider/model, and starts it
    /// if `req.prompt` is non-empty.
    pub async fn spawn_session(
        self: &Arc<Self>,
        req: SpawnRequest,
    ) -> Result<SpawnedSession, String> {
        let parent_host = self.host(&req.parent_id)?;
        let parent_info = parent_host.info();
        if !parent_info.cwd.is_dir() {
            return Err(format!(
                "the folder of the parent session, {}, is not there any more",
                parent_info.cwd.display()
            ));
        }

        let infos = self.all_infos();
        let (root_id, parent_depth) = root_and_depth(&infos, &parent_info.id);
        if parent_depth >= MAX_DEPTH {
            return Err(format!(
                "maximum session nesting depth ({MAX_DEPTH}) reached"
            ));
        }

        let running_in_tree = self
            .loaded_hosts()
            .iter()
            .filter(|host| {
                host.is_running()
                    && host.info().parent_id.is_some()
                    && root_and_depth(&infos, &host.id).0 == root_id
            })
            .count();
        if running_in_tree >= MAX_RUNNING {
            return Err(format!(
                "{running_in_tree} child sessions are already running in this tree (limit {MAX_RUNNING}): wait for one to finish"
            ));
        }

        drop(infos);
        let config = self.config()?;
        let (provider, model) = Self::child_model(
            &config,
            &parent_info,
            req.provider.as_deref(),
            req.model.as_deref(),
        )?;
        let same = provider == parent_info.provider && model == parent_info.model;
        // Same-model inheritance copies saved preferences (including any
        // fallback). On a different model an inherited level must be supported.
        let choice = |asked: Option<&str>, parent: &str| match asked {
            Some("inherit") => (parent.to_owned(), !same && !parent.is_empty()),
            None if same => (parent.to_owned(), false),
            Some("default") | None => (String::new(), false),
            Some(value) => (value.to_owned(), true),
        };
        let (thinking, check_effort) = choice(req.effort.as_deref(), &parent_info.thinking);
        let (speed, check_speed) = choice(req.speed.as_deref(), &parent_info.speed);
        let target = self.target_from(&config, &provider, &model, &thinking, &speed)?;
        if check_effort {
            thinking::check_effort(&target.provider, &thinking)?;
        }
        if check_speed {
            thinking::check_speed(&target.provider, &speed)?;
        }
        let sent_effort = thinking::request_effort(&target.provider)
            .unwrap_or("default")
            .to_owned();
        let sent_speed = thinking::request_speed(&target.provider)
            .unwrap_or("default")
            .to_owned();
        // Availability is not authorization to buy a faster tier. Compare
        // actual requests: the parent's saved speed can be stale or overridden.
        let tier = |speed: &str| thinking::SPEEDS.iter().position(|s| *s == speed);
        if let Some(child_tier) = tier(&sent_speed) {
            let (_, mut parent) =
                config.provider_for(Some(&parent_info.provider), Some(&parent_info.model))?;
            thinking::apply_speed(&mut parent, &parent_info.speed);
            if Some(child_tier) > thinking::request_speed(&parent).and_then(tier) {
                return Err(format!(
                    "speed `{sent_speed}` would increase the parent's paid speed; use `default` or choose a slower tier"
                ));
            }
        }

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
            // Up to the reply that asked for it: what its request was sent.
            let id = Session::fork(&self.home, &parent_info.id, req.before)
                .map_err(|error| format!("cannot fork child session: {error}"))?;
            (id, crate::util::unix_millis())
        } else {
            let (session, _) = self
                .create_record(&config, &target, Some(parent_info.cwd.clone()), true)
                .await?;
            (session.id().to_string(), session.meta.created * 1000)
        };

        let now = crate::util::unix_millis();
        let cache_group = (parent_info.provider == target.name).then(|| parent_info.cache_group());
        let info = Info {
            id: child_id,
            parent_id: Some(parent_info.id.clone()),
            cache_group,
            title,
            renamed,
            created: created_ms,
            updated: now,
            cwd: parent_info.cwd,
            no_folder: parent_info.no_folder,
            provider: target.name,
            model: target.provider.model,
            thinking,
            speed,
            forked_from: req.fork.then_some(parent_info.id),
            ..Info::default()
        };
        self.register(&info)?;

        if !prompt_trimmed.is_empty() {
            let child_host = self.host(&info.id)?;
            let first = if req.fork {
                fork_task(prompt_trimmed)
            } else {
                prompt_trimmed.to_string()
            };
            child_host.send(Outgoing::delegated(first), false).await?;
        }

        Ok(SpawnedSession {
            id: info.id,
            title: info.title,
            provider: info.provider,
            model: info.model,
            effort: sent_effort,
            speed: sent_speed,
        })
    }

    /// Leaves `message` from the session `from` for the session `to` (an id,
    /// or `parent`). A recipient at rest starts a turn to read it.
    pub async fn send_message(
        self: &Arc<Self>,
        from: &str,
        to: &str,
        message: &str,
    ) -> Result<String, String> {
        let infos = self.all_infos();
        let sender = tree::require(&infos, from)?;
        let to = if to == "parent" {
            sender.parent_id.as_deref().ok_or(
                "this session has no parent. Use list_sessions(scope=\"tree\") to find a recipient in this tree.",
            )?
        } else {
            to
        };
        if to == from {
            return Err("a session cannot send a message to itself".into());
        }
        let recipient = infos.get(to).ok_or_else(|| unknown_session(to))?;
        if recipient.archived {
            return Err(format!("session `{to}` is archived and takes no messages"));
        }
        let host = self.host(to)?;
        let notice = TaskNotice {
            // Each message is news of its own: none replaces another.
            task: format!("message:{}", crate::util::new_id()),
            text: format!(
                "<session_message from=\"{}\" title=\"{}\">\n{}\n</session_message>",
                attr_clean(&sender.id),
                attr_clean(sender.display_title()),
                body_clean(message.trim()),
            ),
            wake: true,
        };
        // On disk until it is read, so quitting does not lose it.
        crate::inbox::keep(&self.home.sessions().join(to), &notice)
            .map_err(|error| format!("cannot leave the message: {error}"))?;
        host.control.message(notice);
        let state = if host.is_running() {
            "It is working and reads it before its next step."
        } else if host.control.is_held() {
            "The user stopped it: it reads your message when the user next has it work."
        } else {
            "It was at rest and starts a turn to read it."
        };
        Ok(format!(
            "Sent to {to} (\"{}\"). {state} It answers only if it decides to, with a message of its own.",
            recipient.display_title()
        ))
    }

    /// The conversation of any session on this computer, as text.
    pub async fn view_chat(
        self: &Arc<Self>,
        id: &str,
        limit: Option<usize>,
        before: Option<u64>,
    ) -> Result<String, String> {
        let info = self
            .all_infos()
            .remove(id)
            .ok_or_else(|| unknown_session(id))?;
        let state = self.state_of(id);
        let (home, wanted) = (self.home.clone(), id.to_string());
        // The record on disk is what was said, whether the session is loaded or not.
        let history =
            tokio::task::spawn_blocking(move || crate::store::read_history(&home, &wanted))
                .await
                .map_err(|error| error.to_string())?
                .map_err(|error| format!("cannot read session `{id}`: {error}"))?
                .1;
        Ok(super::view::render(&info, state, &history, limit, before))
    }

    fn state_of(&self, id: &str) -> &'static str {
        match self.loaded(id) {
            Some(host) if host.is_waiting() => "waiting",
            Some(host) if host.is_running() => "running",
            Some(host) if host.is_failed() => "failed",
            _ => "idle",
        }
    }

    /// Interrupts only the current turn; commands have their own lifetime.
    pub async fn stop_child(self: &Arc<Self>, parent_id: &str, id: &str) -> Result<String, String> {
        tree::require_descendant(&self.all_infos(), parent_id, id)?;
        let Some(child) = self.loaded(id) else {
            return Err(format!("child session `{id}` is not running"));
        };
        if !child.is_running() {
            return Err(format!(
                "child session `{id}` is not running. Commands still running: {}.",
                child.running_commands()
            ));
        }
        child.control.stop_by_session();
        Ok(format!(
            "Stopped child session {id}. Interrupted the current turn only. Commands still running: {}.",
            child.running_commands()
        ))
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
        tree::require(&infos, id)?;
        if id != caller_id && !is_descendant(&infos, caller_id, id) {
            return Err(format!(
                "session `{id}` is not this session or a descendant of it"
            ));
        }
        let host = self.host(id)?;
        host.rename(&title)?;
        Ok(format!(
            "Updated session `{id}`: title \"{}\"",
            host.info().title
        ))
    }

    /// Archives a session with every session under it, or brings them back.
    /// Those archived stop working first and take no memory after.
    pub async fn archive_tree(self: &Arc<Self>, id: &str, archived: bool) -> Result<(), String> {
        let mut failed = None;
        // Again for sessions started under it while the others were stopping.
        for pass in 0..3 {
            let infos = self.all_infos();
            if pass == 0 {
                tree::require(&infos, id)?;
            }
            let pending: Vec<String> = tree::postorder(&infos, id)
                .into_iter()
                .filter(|one| infos.get(one).is_some_and(|info| info.archived != archived))
                .collect();
            if pending.is_empty() {
                break;
            }
            if archived {
                let loaded: Vec<_> = pending.iter().filter_map(|one| self.loaded(one)).collect();
                // All of them first, so that none starts another meanwhile.
                for host in &loaded {
                    host.shut_down();
                    self.terminals.close_session(&host.id);
                }
                for host in &loaded {
                    let _ = host.unload_after_shutdown().await;
                }
            }
            for one in &pending {
                let marked = match self.loaded(one) {
                    Some(host) => host.set_archived(archived),
                    // Not in memory: only its info changes.
                    None => info::load(&self.home, one)
                        .map_err(|error| error.to_string())
                        .and_then(|mut info| {
                            info.archived = archived;
                            self.persist(&info)
                        }),
                };
                if let Err(error) = marked {
                    failed = Some(error);
                }
                if archived {
                    // It was told to quit: opened again, it starts afresh.
                    lock(&self.hosts).remove(one);
                }
            }
        }
        self.sessions_changed();
        failed.map_or(Ok(()), Err)
    }

    /// Stops and removes a single session's files without broadcasting.
    async fn delete_one(self: &Arc<Self>, id: &str) -> Result<Info, String> {
        let host = self.host(id)?;
        let info = host.info();
        host.shut_down();
        self.terminals.close_session(id);
        host.unload_after_shutdown().await?;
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
    /// records and cron schedules.
    pub async fn delete_tree(self: &Arc<Self>, id: &str) -> Result<(Option<Info>, usize), String> {
        let targets = self.subtree_postorder(id);
        let count = targets.len();
        self.crons.remove_for_sessions(&targets);
        let mut removed_root = None;
        for target_id in targets {
            let info = self.delete_one(&target_id).await?;
            if target_id == id {
                removed_root = Some(info);
            }
        }
        self.sessions_changed();
        Ok((removed_root, count))
    }

    /// Root-only tree reorganization: moves `id` under `new_parent_id` without
    /// stopping or interrupting `id`, verifying ownership, acyclicity, and the
    /// 5-level (`MAX_DEPTH == 4`) depth limit.
    pub async fn reparent_session(
        self: &Arc<Self>,
        caller_id: &str,
        id: &str,
        new_parent_id: &str,
    ) -> Result<String, String> {
        let infos = self.all_infos();
        let caller = tree::require(&infos, caller_id)?;
        if caller.parent_id.is_some() {
            return Err("only the root session may call reparent_session".into());
        }
        if id == caller_id {
            return Err("cannot reparent the root session itself".into());
        }
        let moved = tree::require(&infos, id)?;
        if !is_descendant(&infos, caller_id, id) {
            return Err(format!(
                "session `{id}` is not a descendant of this root session"
            ));
        }
        tree::require(&infos, new_parent_id)?;
        if new_parent_id != caller_id && !is_descendant(&infos, caller_id, new_parent_id) {
            return Err(format!(
                "target parent `{new_parent_id}` is not in this session tree"
            ));
        }
        if new_parent_id == id || is_descendant(&infos, id, new_parent_id) {
            return Err(format!(
                "cannot reparent `{id}` under itself or one of its own descendants (`{new_parent_id}`)"
            ));
        }
        let (_, new_parent_depth) = root_and_depth(&infos, new_parent_id);
        let moved_height = tree::walk(&infos, vec![id], false)
            .map(|(_, depth)| depth)
            .max()
            .unwrap_or(0);
        if new_parent_depth + 1 + moved_height > MAX_DEPTH {
            return Err(format!(
                "reparenting `{id}` under `{new_parent_id}` would reach depth {}, exceeding the maximum tree depth ({MAX_DEPTH}, 5 levels total: depth 0 root through depth 4)",
                new_parent_depth + 1 + moved_height
            ));
        }

        if moved.parent_id.as_deref() == Some(new_parent_id) {
            return Ok(format!(
                "Session `{id}` is already under `{new_parent_id}`."
            ));
        }

        let target_host = self.host(id)?;
        target_host.update_info(|info| {
            info.parent_id = Some(new_parent_id.to_string());
        })?;
        let moved_info = target_host.info();
        let moved_title = moved_info.display_title();

        Ok(format!(
            "Moved session `{id}` (\"{moved_title}\") under `{new_parent_id}` without interrupting it. Neither was told: send_message them if they need to know."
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
        tree::require_descendant(&self.all_infos(), caller_id, id)?;
        let (removed, count) = self.delete_tree(id).await?;
        let title = removed.as_ref().map_or("Untitled", Info::display_title);
        if count > 1 {
            Ok(format!(
                "Deleted session `{id}` (\"{title}\") and {} descendant(s).",
                count - 1
            ))
        } else {
            Ok(format!("Deleted session `{id}` (\"{title}\")."))
        }
    }

    /// Human-readable listing for `list_sessions`: the caller's tree, or
    /// with `all` every tree on this computer, the most recently used first.
    pub fn describe_tree(&self, session_id: &str, all: bool) -> String {
        let infos = self.all_infos();
        if !infos.contains_key(session_id) {
            return "No sessions found in this tree.".into();
        }
        let (root_id, _) = root_and_depth(&infos, session_id);
        let mut roots = vec![root_id];
        if all {
            let mut others: Vec<&Info> = infos
                .values()
                .filter(|info| {
                    info.id != root_id
                        && info
                            .parent_id
                            .as_ref()
                            .is_none_or(|parent| !infos.contains_key(parent))
                })
                .collect();
            others.sort_by_key(|info| std::cmp::Reverse(info.updated));
            roots.extend(others.into_iter().map(|info| info.id.as_str()));
        }

        let mut lines = Vec::new();
        for (id, depth) in tree::walk(&infos, roots, true) {
            let info = &infos[id];
            let state = self.state_of(id);
            let indent = "  ".repeat(depth);
            let marker = if id == session_id { " (you)" } else { "" };
            let title = info.display_title();
            lines.push(format!(
                "{indent}- {id}{marker} [{state}{}] \"{title}\" ({}/{})",
                if info.archived { ", archived" } else { "" },
                info.provider,
                info.model
            ));
        }
        lines.join("\n")
    }

    /// The list of sessions changed: clients are told, a moment later, so
    /// that many conversations starting and ending turns at once make one
    /// list and not one each.
    pub fn sessions_changed(&self) {
        self.sessions_dirty.notify_one();
    }

    /// Tells the clients the list of sessions whenever it has changed.
    pub async fn tell_sessions(self: Arc<Self>) {
        loop {
            self.sessions_dirty.notified().await;
            tokio::time::sleep(SESSIONS_SETTLE).await;
            // Listing takes the hosts lock, so it must not already be held.
            self.broadcast(&json!({"event": "sessions", "data": self.session_list()}));
        }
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
        Config::load(&self.home.config_file())
    }

    /// The providers an interface can offer. Keys never leave the daemon.
    pub fn settings(&self) -> Result<Value, String> {
        let config = self.config()?;
        let providers: Vec<Value> = config
            .providers
            .iter()
            .map(|(name, p)| {
                let has_key = self.key(name, p).ok().flatten().is_some();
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
                        else if has_key { "keychain" }
                        else { "none" },
                    "key_env": p.api_key_env,
                })
            })
            .collect();
        let default = config.provider(None).ok().map(|(name, _)| name);
        Ok(json!({
            "providers": providers,
            "default": default,
        }))
    }

    /// A key the config names wins over one saved from the app.
    pub fn key(&self, name: &str, provider: &Provider) -> Result<Option<String>, String> {
        if provider.api_key_env.is_none() && provider.api_key.is_none() {
            return Ok(self.secrets.get(name));
        }
        provider.key()
    }

    pub fn settings_changed(self: &Arc<Self>) {
        let _ = self.publish_settings();
    }

    pub(super) fn publish_settings(&self) -> Result<Value, String> {
        let settings = self.settings()?;
        self.broadcast(&json!({"event": "settings", "data": settings}));
        Ok(settings)
    }

    /// Resolves what a session should talk to. Empty names mean the default.
    pub fn target(
        &self,
        provider: &str,
        model: &str,
        thinking: &str,
        speed: &str,
    ) -> Result<Target, String> {
        self.target_from(&self.config()?, provider, model, thinking, speed)
    }

    pub(super) fn target_from(
        &self,
        config: &Config,
        provider: &str,
        model: &str,
        thinking: &str,
        speed: &str,
    ) -> Result<Target, String> {
        let wanted = (!provider.is_empty()).then_some(provider);
        let (name, mut found) = config.provider_for(wanted, Some(model))?;
        crate::thinking::apply(&mut found, thinking);
        crate::thinking::apply_speed(&mut found, speed);
        let api_key = self.key(&name, &found)?;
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
        Box::pin(self.0.spawn_session(req))
    }

    fn send_message(
        &self,
        caller: &str,
        to: &str,
        message: &str,
    ) -> BoxFuture<'_, Result<String, String>> {
        let (caller, to, message) = (caller.to_string(), to.to_string(), message.to_string());
        Box::pin(async move { self.0.send_message(&caller, &to, &message).await })
    }

    fn view(
        &self,
        id: &str,
        limit: Option<usize>,
        before: Option<u64>,
    ) -> BoxFuture<'_, Result<String, String>> {
        let id = id.to_string();
        Box::pin(async move { self.0.view_chat(&id, limit, before).await })
    }

    fn stop(&self, parent_id: &str, id: &str) -> BoxFuture<'_, Result<String, String>> {
        let parent_id = parent_id.to_string();
        let id = id.to_string();
        Box::pin(async move { self.0.stop_child(&parent_id, &id).await })
    }

    fn list(&self, session_id: &str, all: bool) -> String {
        self.0.describe_tree(session_id, all)
    }

    fn update_meta(
        &self,
        caller_id: &str,
        id: &str,
        title: String,
    ) -> BoxFuture<'_, Result<String, String>> {
        let caller_id = caller_id.to_string();
        let id = id.to_string();
        Box::pin(async move { self.0.update_session_meta(&caller_id, &id, title).await })
    }

    fn delete(&self, caller_id: &str, id: &str) -> BoxFuture<'_, Result<String, String>> {
        let caller_id = caller_id.to_string();
        let id = id.to_string();
        Box::pin(async move { self.0.delete_descendant(&caller_id, &id).await })
    }

    fn reparent(
        &self,
        caller_id: &str,
        id: &str,
        new_parent_id: &str,
    ) -> BoxFuture<'_, Result<String, String>> {
        let caller_id = caller_id.to_string();
        let id = id.to_string();
        let new_parent_id = new_parent_id.to_string();
        Box::pin(async move {
            self.0
                .reparent_session(&caller_id, &id, &new_parent_id)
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

/// Text from a session cannot close the block that carries it.
fn body_clean(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut from = 0;
    while let Some(at) = lower[from..].find("</session_message") {
        out.push_str(&text[from..from + at]);
        out.push_str("< /session_message");
        from += at + "</session_message".len();
    }
    out.push_str(&text[from..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn idle_sweep_bounds_unwatched_cache_and_pins_clients_and_requests() {
        let dir = tempfile::tempdir().unwrap();
        let hub = Hub::new(Home::new(dir.path()));
        let mut ids = Vec::new();
        for _ in 0..WARM_HOSTS + 3 {
            let record = Session::create(
                &hub.home,
                NewSession {
                    cwd: Some(dir.path().into()),
                    tools: vec![],
                },
            )
            .unwrap();
            let id = record.id().to_owned();
            drop(record);
            hub.host(&id).unwrap();
            ids.push(id);
        }
        for client in [1, 2] {
            hub.connect(client, tokio::sync::mpsc::unbounded_channel().0);
            hub.watch(client, &ids[0]);
        }
        hub.unwatch(1, &ids[0]);
        let pinned = hub.host(&ids[1]).unwrap();
        hub.reclaim_idle(Instant::now());
        assert_eq!(hub.loaded_hosts().len(), ids.len());
        hub.reclaim_idle(Instant::now() + crate::control::WAKE_WINDOW);
        assert_eq!(hub.loaded_hosts().len(), WARM_HOSTS + 2);
        assert!(hub.loaded(&ids[2]).is_none());
        hub.reclaim_idle(Instant::now() + IDLE_TTL);
        assert_eq!(hub.loaded_hosts().len(), 2);
        assert!(hub.loaded(&ids[0]).is_some());
        assert!(Arc::ptr_eq(&pinned, &hub.loaded(&ids[1]).unwrap()));
        drop(pinned);
        hub.disconnect(2);
        hub.reclaim_idle(Instant::now() + IDLE_TTL);
        assert!(hub.loaded_hosts().is_empty());
    }

    #[test]
    fn stale_open_cannot_replace_a_close_or_newer_open() {
        let dir = tempfile::tempdir().unwrap();
        let hub = Hub::new(Home::new(dir.path()));
        let (out, _rx) = tokio::sync::mpsc::unbounded_channel();
        hub.connect(1, out);
        let cold = hub.begin_open(1, "a");
        hub.unwatch(1, "a");
        assert!(!hub.watch_if_epoch(1, "a", cold));
        assert!(!hub.has_watchers("a"));
        let retry = hub.begin_open(1, "a");
        hub.watch(1, "a");
        assert!(!hub.watch_if_epoch(1, "a", retry));
        assert!(hub.has_watchers("a"));
        let next = hub.begin_open(1, "b");
        hub.unwatch(1, "a");
        assert!(hub.watch_if_epoch(1, "b", next));
    }

    #[test]
    fn child_model_prefers_exact_then_parent_and_rejects_ambiguity() {
        let config = Config::parse(
            r#"
            [providers.A]
            protocol = "anthropic"
            base_url = "http://localhost"
            models = [{ id = "lite", name = "Shared" }, { id = "pro", name = "Alias" }]
            [providers.B]
            protocol = "anthropic"
            base_url = "http://localhost"
            models = [{ id = "other", name = "Shared" }, { id = "Alias" }]
            [providers.C]
            protocol = "anthropic"
            base_url = "http://localhost"
            model = "solo"
        "#,
        )
        .unwrap();
        let parent = Info {
            provider: "A".into(),
            model: "pro".into(),
            ..Info::default()
        };
        let resolve = |p, m| Hub::child_model(&config, &parent, p, m);
        assert_eq!(
            resolve(Some("inherit"), Some("inherit")).unwrap(),
            ("A".into(), "pro".into())
        );
        assert!(resolve(Some("inherit"), Some("solo")).is_err());
        assert!(resolve(Some("C"), Some("inherit")).is_err());
        assert_eq!(
            resolve(None, Some("solo")).unwrap(),
            ("C".into(), "solo".into())
        );
        assert_eq!(
            resolve(None, Some("shared")).unwrap(),
            ("A".into(), "lite".into())
        );
        assert_eq!(
            resolve(Some("b"), Some("Shared")).unwrap(),
            ("B".into(), "other".into())
        );
        assert_eq!(
            resolve(Some("C"), None).unwrap(),
            ("C".into(), "solo".into())
        );
        assert_eq!(
            resolve(Some("A"), None).unwrap(),
            ("A".into(), "pro".into())
        );
        let other = Info {
            provider: "C".into(),
            ..Info::default()
        };
        assert_eq!(
            Hub::child_model(&config, &other, None, None).unwrap(),
            ("C".into(), "solo".into())
        );
        assert_eq!(
            Hub::child_model(&config, &other, None, Some("inherit")).unwrap(),
            ("C".into(), "solo".into())
        );
        let err = Hub::child_model(&config, &other, None, Some("Shared")).unwrap_err();
        assert!(err.contains("multiple providers (A, B)") && err.contains("solo"));
    }

    #[test]
    fn exact_matches_beat_case_insensitive_matches_and_duplicate_aliases_fail() {
        let config = Config::parse(
            r#"
            [providers.A]
            protocol = "anthropic"
            base_url = "http://localhost"
            models = [{ id = "fast", name = "Lite" }, { id = "small", name = "Lite" }]
            [providers.B]
            protocol = "anthropic"
            base_url = "http://localhost"
            model = "FAST"
        "#,
        )
        .unwrap();
        let parent = Info {
            provider: "A".into(),
            ..Info::default()
        };
        let selected = Hub::child_model(&config, &parent, None, Some("FAST")).unwrap();
        assert_eq!(selected, ("B".into(), "FAST".into()));
        let err = Hub::child_model(&config, &parent, Some("A"), Some("Lite")).unwrap_err();
        assert!(err.contains("ambiguous in provider `A`"));
    }
}
