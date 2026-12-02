//! Editing the model providers in `config.toml` from the app. The user's own
//! comments and settings are left as they are.

use std::collections::BTreeMap;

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
        .and_then(|name| {
            let config = hub.config().ok()?;
            let provider = config.providers.get(name)?.clone();
            Some((name.to_string(), provider))
        });
    let typed = params["api_key"].as_str().filter(|key| !key.is_empty());
    match known {
        Some((name, provider)) => {
            let key = typed
                .map(str::to_string)
                .or_else(|| hub.key(&name, &provider).ok().flatten());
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
    let models: Vec<Model> = serde_json::from_value(params["models"].clone())
        .map_err(|error| format!("invalid `models`: {error}"))?;
    if models.is_empty() {
        return Err("add at least one model".into());
    }
    for (index, model) in models.iter().enumerate() {
        if model.id.trim().is_empty() {
            return Err("every model needs its ID".into());
        }
        if models[..index].iter().any(|other| other.id == model.id) {
            return Err(format!("{} is listed twice: remove one of them", model.id));
        }
    }
    Ok(models)
}

fn model_table(model: &Model) -> Table {
    let mut table = Table::new();
    table["id"] = value(model.id.trim());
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
    for (key, sold) in [("fast", model.fast), ("ultrafast", model.ultrafast)] {
        if sold {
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
pub async fn save(hub: &Hub, params: &Value) -> Result<(), String> {
    let name = params["name"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_string();
    if !valid_name(&name) {
        return Err("give the model service a short name (letters, digits, - _ .)".into());
    }
    let previous = params["previous_name"].as_str().filter(|p| *p != name);
    let (protocol, typed) = address(params)?;
    let models = wanted_models(params)?;
    let (key, headers) = key_for(hub, params);
    let access = Access {
        protocol,
        key: key.as_deref(),
        headers: &headers,
    };
    let (base_url, exact) = discover::resolve(&access, &typed).await;

    let mut document = read(hub)?;
    let table = providers(&mut document)?;
    if previous.is_some() && table.contains_key(&name) {
        return Err(format!("`{name}` already exists"));
    }
    if previous.is_none() && params["previous_name"].is_null() && table.contains_key(&name) {
        return Err(format!("`{name}` already exists"));
    }
    let mut entry = match previous.and_then(|old| table.remove(old)) {
        Some(Item::Table(table)) => table,
        _ => table
            .get(&name)
            .and_then(Item::as_table)
            .cloned()
            .unwrap_or_default(),
    };
    let kept_exact = entry
        .get("exact_url")
        .and_then(Item::as_bool)
        .unwrap_or(false)
        && entry.get("base_url").and_then(Item::as_str) == Some(base_url.as_str());
    entry["protocol"] = value(protocol.name());
    entry["base_url"] = value(base_url);
    if exact || kept_exact {
        entry["exact_url"] = value(true);
    } else {
        entry.remove("exact_url");
    }
    // The model new conversations use stays if it is still listed.
    let current = entry
        .get("model")
        .and_then(Item::as_str)
        .map(str::to_string);
    let default = current
        .filter(|current| models.iter().any(|m| &m.id == current))
        .unwrap_or_else(|| models[0].id.clone());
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
        hub.secrets.set(&name, key)?;
        // The Keychain copy replaces any other way of finding the key.
        entry.remove("api_key");
        entry.remove("api_key_env");
    }
    table.insert(&name, Item::Table(entry));
    if let Some(old) = previous {
        if new_key.is_none()
            && let Some(key) = hub.secrets.get(old)
        {
            hub.secrets.set(&name, &key)?;
        }
        hub.secrets.delete(old)?;
        if document.get("default").and_then(Item::as_str) == Some(old) {
            document["default"] = value(name.as_str());
        }
    }
    if document.get("default").and_then(Item::as_str).is_none() {
        document["default"] = value(name.as_str());
    }
    write(hub, &document)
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
