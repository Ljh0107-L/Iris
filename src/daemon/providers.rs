//! Editing the model providers in `config.toml` from the app. The user's own
//! comments and settings are left as they are.

use std::collections::{BTreeMap, HashSet};

use serde_json::{Value, json};
use toml_edit::{ArrayOfTables, DocumentMut, InlineTable, Item, Table, value};

use crate::config::{Config, Model};
use crate::message::Protocol;

use super::discover::{self, Access};
use super::hub::Hub;

pub(super) fn read(hub: &Hub) -> Result<DocumentMut, String> {
    let path = hub.home.config_file();
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    text.parse()
        .map_err(|error| format!("{}: {error}", path.display()))
}

/// Writes the file only if the result is still a valid configuration.
pub(super) fn write(hub: &Hub, document: &DocumentMut) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    let text = document.to_string();
    Config::parse(&text)?;
    hub.home.ensure().map_err(|e| e.to_string())?;
    let target = hub.home.config_file();
    let draft = target.with_extension("toml.tmp");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&draft)
        .map_err(|e| e.to_string())?;
    file.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
    std::fs::rename(draft, target).map_err(|e| e.to_string())
}

fn providers(document: &mut DocumentMut) -> Result<&mut Table, String> {
    let item = document
        .entry("providers")
        .or_insert_with(|| Item::Table(Table::new()));
    let table = item
        .as_table_mut()
        .ok_or("`providers` in config.toml is not a table")?;
    table.set_implicit(true);
    Ok(table)
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 40
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | ' ' | '.'))
}

/// The key to ask a service with: the one typed, else the one it already has.
fn key_for(hub: &Hub, params: &Value) -> (Option<String>, BTreeMap<String, String>) {
    let known = params["previous_name"]
        .as_str()
        .or_else(|| params["name"].as_str())
        .and_then(|name| Some((name, hub.config().ok()?.providers.remove(name)?)));
    let typed = params["api_key"].as_str().filter(|key| !key.is_empty());
    match known {
        Some((name, provider)) => {
            let key = typed
                .map(str::to_string)
                .or_else(|| hub.key(name, &provider).ok().flatten());
            (key, provider.headers)
        }
        None => (typed.map(str::to_string), BTreeMap::new()),
    }
}

fn address(params: &Value) -> Result<(Protocol, String), String> {
    let protocol = params["protocol"].as_str().unwrap_or_default();
    let protocol = *Protocol::ALL
        .iter()
        .find(|p| p.name() == protocol)
        .ok_or_else(|| format!("unknown protocol `{protocol}`"))?;
    let base_url = params["base_url"].as_str().unwrap_or_default().trim();
    if !base_url.starts_with("https://") && !base_url.starts_with("http://") {
        return Err("the base URL must start with https:// or http://".into());
    }
    Ok((protocol, base_url.to_string()))
}

/// The models a service offers for a form that may not be saved yet. Asking
/// spends nothing.
pub async fn discover(hub: &Hub, params: &Value) -> Result<Value, String> {
    let (protocol, base_url) = address(params)?;
    let (key, headers) = key_for(hub, params);
    let access = Access {
        protocol,
        key: key.as_deref(),
        headers: &headers,
    };
    Ok(json!({"models": discover::models(&access, &base_url).await?}))
}

fn wanted_models(params: &Value) -> Result<Vec<Model>, String> {
    let mut models: Vec<Model> = serde_json::from_value(params["models"].clone())
        .map_err(|error| format!("invalid `models`: {error}"))?;
    if models.is_empty() {
        return Err("add at least one model".into());
    }
    let mut ids = HashSet::new();
    for model in &mut models {
        model.id = model.id.trim().into();
        if model.id.is_empty() {
            return Err("every model needs its ID".into());
        }
        if !ids.insert(&model.id) {
            return Err(format!("{} is listed twice: remove one of them", model.id));
        }
    }
    Ok(models)
}

fn model_table(model: &Model) -> Table {
    let mut table = Table::new();
    table["id"] = value(&model.id);
    if let Some(protocol) = model.protocol {
        table["protocol"] = value(protocol.name());
    }
    if let Some(name) = model.name.as_deref().filter(|n| !n.trim().is_empty()) {
        table["name"] = value(name.trim());
    }
    for (key, number) in [
        ("context_window", model.context_window),
        ("max_output_tokens", model.max_output_tokens),
    ] {
        if let Some(number) = number.filter(|number| *number > 0) {
            table[key] = value(number as i64);
        }
    }
    if !model.images {
        table["images"] = value(false);
    }
    for (key, on) in [("fast", model.fast), ("ultrafast", model.ultrafast)] {
        if on {
            table[key] = value(true);
        }
    }
    if !model.thinking.is_empty() {
        let mut levels = InlineTable::new();
        for (level, sent) in &model.thinking {
            levels.insert(level, sent.as_str().into());
        }
        table["thinking"] = value(levels);
    }
    table
}

/// Adds or changes a provider. `api_key`, when given, goes to the Keychain.
pub fn save(hub: &Hub, params: &Value) -> Result<(), String> {
    let name = params["name"].as_str().unwrap_or_default().trim();
    if !valid_name(name) {
        return Err("give the model service a short name (letters, digits, - _ .)".into());
    }
    let previous = params["previous_name"].as_str().filter(|p| *p != name);
    let (protocol, typed) = address(params)?;
    let models = wanted_models(params)?;
    let base_url = discover::base_of(protocol, &typed);

    let mut document = read(hub)?;
    let table = providers(&mut document)?;
    if params["previous_name"].as_str() != Some(name) && table.contains_key(name) {
        return Err(format!("`{name}` already exists"));
    }
    let mut entry = match previous.and_then(|old| table.remove(old)) {
        Some(Item::Table(table)) => table,
        _ => table
            .get(name)
            .and_then(Item::as_table)
            .cloned()
            .unwrap_or_default(),
    };
    entry["protocol"] = value(protocol.name());
    entry["base_url"] = value(base_url);
    // The model new conversations use stays if it is still listed.
    let default = entry
        .get("model")
        .and_then(Item::as_str)
        .filter(|current| models.iter().any(|m| m.id == *current))
        .unwrap_or(&models[0].id);
    entry["model"] = value(default);
    // Each model now carries its own limits.
    entry.remove("context_window");
    entry.remove("max_output_tokens");
    let mut list = ArrayOfTables::new();
    for model in &models {
        list.push(model_table(model));
    }
    entry.insert("models", Item::ArrayOfTables(list));
    let new_key = params["api_key"].as_str().filter(|key| !key.is_empty());
    if let Some(key) = new_key {
        hub.secrets.set(name, key)?;
        // The Keychain copy replaces any other way of finding the key.
        entry.remove("api_key");
        entry.remove("api_key_env");
    }
    table.insert(name, Item::Table(entry));
    if let Some(old) = previous {
        if new_key.is_none()
            && let Some(key) = hub.secrets.get(old)
        {
            hub.secrets.set(name, &key)?;
        }
        hub.secrets.delete(old)?;
        if document.get("default").and_then(Item::as_str) == Some(old) {
            document["default"] = value(name);
        }
    }
    if document.get("default").and_then(Item::as_str).is_none() {
        document["default"] = value(name);
    }
    write(hub, &document)?;
    let config = hub.config()?;
    for host in hub.loaded_hosts() {
        host.refresh_provider(name, &config)?;
    }
    Ok(())
}

/// Takes the services Iris 1.5.2 and 1.5.3 wrote for signing in with ChatGPT
/// (they alone carry `auth`) out of `document`. True if there was one.
fn without_chatgpt_plan(document: &mut DocumentMut) -> bool {
    let Some(table) = document.get_mut("providers").and_then(Item::as_table_mut) else {
        return false;
    };
    let gone: Vec<String> = table
        .iter()
        .filter(|(_, service)| service.get("auth").is_some())
        .map(|(name, _)| name.to_string())
        .collect();
    for name in &gone {
        table.remove(name);
    }
    let next = table.iter().next().map(|(name, _)| name.to_string());
    let default = document.get("default").and_then(Item::as_str);
    if default.is_some_and(|default| gone.iter().any(|name| name == default)) {
        match next {
            Some(next) => document["default"] = value(next),
            None => {
                document.remove("default");
            }
        }
    }
    !gone.is_empty()
}

/// Takes the Local only switch of 1.5.0 to 1.5.6 out of every model in
/// `document`. True if any model carried it.
fn without_local_only(document: &mut DocumentMut) -> bool {
    let Some(table) = document.get_mut("providers").and_then(Item::as_table_mut) else {
        return false;
    };
    let mut found = false;
    for (_, service) in table.iter_mut() {
        match service.get_mut("models") {
            Some(Item::ArrayOfTables(models)) => {
                for model in models.iter_mut() {
                    found |= model.remove("local_only").is_some();
                }
            }
            Some(Item::Value(toml_edit::Value::Array(models))) => {
                for model in models.iter_mut() {
                    if let Some(model) = model.as_inline_table_mut() {
                        found |= model.remove("local_only").is_some();
                    }
                }
            }
            _ => {}
        }
    }
    found
}

/// What earlier versions left behind that this one cannot read or has no use
/// for. Signing in with ChatGPT was removed in 1.5.4; SSH hosts, Web Share
/// and the Team chat in 2.0.0, and with them the Local only switch of a
/// model. Their files are deleted and their settings taken out of
/// `config.toml` in one write: either alone would keep it from being read.
pub fn forget_removed_features(hub: &Hub) {
    for file in [
        "chatgpt.json",
        "chatgpt.json.tmp",
        "chatgpt.lock",
        "hosts.json",
        "share.json",
        "team-chat.json",
    ] {
        let _ = std::fs::remove_file(hub.home.root().join(file));
    }
    for file in ["share-cert.pem", "share-key.pem", "share-openssl.cnf"] {
        let _ = std::fs::remove_file(hub.home.run().join(file));
    }
    let Ok(mut document) = read(hub) else {
        return;
    };
    let plan = without_chatgpt_plan(&mut document);
    let local_only = without_local_only(&mut document);
    if (plan || local_only)
        && let Err(error) = write(hub, &document)
    {
        eprintln!("irisd: cannot take what earlier versions left out of config.toml: {error}");
    }
}

pub fn delete(hub: &Hub, name: &str) -> Result<(), String> {
    let mut document = read(hub)?;
    let table = providers(&mut document)?;
    if table.remove(name).is_none() {
        return Err(format!("`{name}` is not in config.toml"));
    }
    let next = table.iter().next().map(|(key, _)| key.to_string());
    if document.get("default").and_then(Item::as_str) == Some(name) {
        match next {
            Some(next) => document["default"] = value(next),
            None => {
                document.remove("default");
            }
        }
    }
    write(hub, &document)?;
    hub.secrets.delete(name)
}

/// What a new conversation starts with: a service and, if given, which of its
/// models.
pub fn set_default(hub: &Hub, name: &str, model: Option<&str>) -> Result<(), String> {
    let mut document = read(hub)?;
    let table = providers(&mut document)?;
    let Some(entry) = table.get_mut(name).and_then(Item::as_table_mut) else {
        return Err(format!("`{name}` is not in config.toml"));
    };
    if let Some(model) = model {
        entry["model"] = value(model);
    }
    document["default"] = value(name);
    write(hub, &document)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_ids_match_their_persisted_form_before_duplicate_checks() {
        let models = wanted_models(&json!({"models": [{"id":" m "}]})).unwrap();
        assert_eq!(models[0].id, "m");
        assert!(wanted_models(&json!({"models": [{"id":"m"}, {"id":" m "}]})).is_err());
    }

    #[test]
    fn what_signing_in_with_chatgpt_left_behind_is_taken_out() {
        let text = r#"default = "ChatGPT"

# mine
[providers.relay]
protocol = "openai-chat"
base_url = "https://example.com/v1"
model = "one"

[providers.ChatGPT]
protocol = "openai-responses"
base_url = "https://api.openai.com/v1"
auth = "chatgpt"
model = "gpt-plan"

[[providers.ChatGPT.models]]
id = "gpt-plan"
"#;
        // As it stands, this version cannot read it.
        assert!(Config::parse(text).is_err());
        let mut document: DocumentMut = text.parse().unwrap();
        assert!(without_chatgpt_plan(&mut document));
        let cleaned = document.to_string();
        let config = Config::parse(&cleaned).unwrap();
        assert_eq!(config.providers.keys().collect::<Vec<_>>(), ["relay"]);
        assert_eq!(config.default.as_deref(), Some("relay"));
        assert!(
            cleaned.contains("# mine") && !cleaned.contains("chatgpt"),
            "{cleaned}"
        );
        // Nothing to do the second time, nor for a configuration without it.
        assert!(!without_chatgpt_plan(&mut document));
        assert_eq!(document.to_string(), cleaned);
    }

    #[test]
    fn the_local_only_switch_is_taken_out_of_every_model() {
        let text = r#"default = "relay"

[providers.relay]
protocol = "openai-chat"
base_url = "https://example.com/v1"
model = "one"

# kept at home
[[providers.relay.models]]
id = "one"
local_only = true
fast = true

[[providers.relay.models]]
id = "two"

[providers.inline]
protocol = "anthropic"
base_url = "https://example.com/v1"
model = "a"
models = [{ id = "a", local_only = true }, { id = "b" }]
"#;
        // As it stands, this version cannot read it.
        assert!(Config::parse(text).is_err());
        let mut document: DocumentMut = text.parse().unwrap();
        assert!(without_local_only(&mut document));
        let cleaned = document.to_string();
        let config = Config::parse(&cleaned).unwrap();
        assert!(config.providers["relay"].models[0].fast);
        assert_eq!(config.providers["inline"].models.len(), 2);
        assert!(
            cleaned.contains("# kept at home") && !cleaned.contains("local_only"),
            "{cleaned}"
        );
        assert!(!without_local_only(&mut document));
        assert_eq!(document.to_string(), cleaned);
    }
}
