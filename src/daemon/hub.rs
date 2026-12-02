//! What the daemon's sessions share: the data directory, the configuration
//! and the connected clients.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;
use tokio_util::sync::CancellationToken;

use crate::config::{Config, Limits, Model, Provider};
use crate::home::Home;
use crate::secrets;

use super::host::{Host, lock};
use super::info;
use super::remote::Remotes;
use super::terminal;

struct Client {
    out: UnboundedSender<String>,
    watching: HashSet<String>,
}

/// Everything an agent needs to talk to a model.
pub struct Target {
    pub name: String,
    pub provider: Provider,
    pub api_key: Option<String>,
    pub limits: Limits,
    pub hidden_env: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Pushed {
    pub providers: BTreeMap<String, Provider>,
    pub default: Option<String>,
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
    clients: Mutex<HashMap<u64, Client>>,
    pub hosts: Mutex<HashMap<String, Arc<Host>>>,
    /// Hosts reached over SSH.
    pub remotes: Remotes,
    /// Model services given by an app connected from another computer. Kept
    /// in memory only: their keys never touch this disk.
    pub pushed: Mutex<Option<Pushed>>,
    /// The checksum of the program this daemon started from.
    pub build: String,
    /// Cancelled when the daemon should exit.
    pub shutdown: CancellationToken,
}

impl Hub {
    pub fn new(home: Home) -> Arc<Hub> {
        Arc::new(Hub {
            secrets: secrets::open(home.root()),
            terminals: terminal::Terminals::default(),
            home,
            clients: Mutex::default(),
            hosts: Mutex::default(),
            remotes: Remotes::default(),
            pushed: Mutex::default(),
            build: std::env::current_exe()
                .and_then(std::fs::read)
                .map(|bytes| super::remote::checksum(&bytes))
                .unwrap_or_default(),
            shutdown: CancellationToken::new(),
        })
    }

    pub fn connect(&self, client: u64, out: UnboundedSender<String>) {
        lock(&self.clients).insert(
            client,
            Client {
                out,
                watching: HashSet::new(),
            },
        );
    }

    pub fn disconnect(&self, client: u64) {
        lock(&self.clients).remove(&client);
    }

    pub fn watch(&self, client: u64, session: &str) {
        if let Some(client) = lock(&self.clients).get_mut(&client) {
            client.watching.insert(session.to_string());
        }
    }

    pub fn unwatch(&self, client: u64, session: &str) {
        if let Some(client) = lock(&self.clients).get_mut(&client) {
            client.watching.remove(session);
        }
    }

    pub fn send_to(&self, client: u64, message: &Value) {
        if let Some(client) = lock(&self.clients).get(&client) {
            let _ = client.out.send(message.to_string());
        }
    }

    pub fn send_to_watchers(&self, session: &str, message: &Value) {
        let text = message.to_string();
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

    /// Every session with what is happening in it.
    pub fn session_list(&self) -> Value {
        let list: Vec<Value> = info::list(&self.home)
            .into_iter()
            .map(|info| {
                let host = self.loaded(&info.id);
                // A loaded session's info may be newer than its file.
                let info = host.as_ref().map_or(info, |host| host.info());
                let mut value = json!(info);
                value["waiting"] = json!(host.as_ref().is_some_and(|host| host.is_waiting()));
                value["running"] = json!(host.is_some_and(|host| host.is_running()));
                value
            })
            .collect();
        let mut list = list;
        list.extend(self.remotes.sessions());
        list.sort_by_key(|info| std::cmp::Reverse(info["updated"].as_u64()));
        Value::Array(list)
    }

    pub fn sessions_changed(&self) {
        // Listing takes the hosts lock, so it must not already be held.
        self.broadcast(&json!({"event": "sessions", "data": self.session_list()}));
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
        let providers: Vec<Value> = config
            .providers
            .iter()
            .map(|(name, p)| {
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
        if let Ok(settings) = self.settings() {
            self.broadcast(&json!({"event": "settings", "data": settings}));
        }
        self.remotes.settings_changed(self);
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
        let (name, mut found) = config.provider(wanted)?;
        if !model.is_empty() {
            found.select(model);
        }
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
