//! Requests about places: which host a request is for, the hosts themselves,
//! folders to pick, and files carried to a host.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use crate::home::create_private_dir;

use super::files::{base64, decode_base64};
use super::host::lock;
use super::hub::{Hub, Pushed};
use super::remote::{self, SEPARATOR};
use super::ssh;

/// Methods without a conversation that can still be asked of a host.
const ASK_A_HOST: [&str; 18] = [
    "sessions.create",
    "sessions.spawn",
    "files.search",
    "commands.list",
    "fs.dirs",
    "git.branch",
    "daemon.status",
    "share.status",
    "share.start",
    "share.stop",
    "share.config",
    "share.lock",
    "share.rotate",
    "share.revoke",
    "presence.get",
    "presence.update",
    "team.list",
    "team.send",
];
const MAX_UPLOAD_BYTES: u64 = 20 * 1024 * 1024;
const MAX_FOLDERS: usize = 1000;

/// If the request is for a host, passes it there and returns true; the host
/// replies to the client.
pub async fn route(
    hub: &Arc<Hub>,
    client: u64,
    id: &Value,
    method: &str,
    params: &Value,
) -> Result<bool, String> {
    if method.starts_with("hosts.") {
        return Ok(false);
    }
    let mut params = params.clone();
    let mut host = None;
    for key in ["id", "term", "parent_id", "session_id"] {
        let Some((name, rest)) = params[key].as_str().and_then(remote::split) else {
            continue;
        };
        let (name, rest) = (name.to_string(), rest.to_string());
        params[key] = if key == "term" {
            json!(rest.parse::<u32>().map_err(|_| "unknown terminal")?)
        } else {
            json!(rest)
        };
        host = Some(name);
    }
    if host.is_none() && ASK_A_HOST.contains(&method) {
        host = params["host"]
            .as_str()
            .filter(|name| !name.is_empty())
            .map(str::to_string);
    }
    let Some(host) = host else {
        return Ok(false);
    };
    if Hub::is_web_client(client) || hub.web_visitor(client).is_some() {
        return Err("web visitors may only access this host".into());
    }
    if let Some(object) = params.as_object_mut() {
        object.remove("host");
    }
    match method {
        "session.close" => {
            let local = format!(
                "{host}{SEPARATOR}{}",
                params["id"].as_str().unwrap_or_default()
            );
            hub.unwatch(client, &local);
            // Keep the shared SSH subscription alive if another local client is
            // still watching this remote session.
            if hub.has_watchers(&local) {
                hub.send_to(client, &json!({"id": id, "result": Value::Null}));
                return Ok(true);
            }
        }
        // The file is on this computer: it is read here and sent over.
        "files.upload" => {
            let path = PathBuf::from(params["path"].as_str().ok_or("missing parameter `path`")?);
            let (name, data) = tokio::task::spawn_blocking(move || read_upload(&path))
                .await
                .map_err(|e| e.to_string())??;
            params = json!({"id": params["id"], "name": name, "data": data});
            hub.remotes
                .pass(&host, client, id.clone(), "files.receive", params)?;
            return Ok(true);
        }
        // Only this computer's app gives a host its settings.
        "remote.configure" | "shutdown" => {
            return Err("that cannot be asked of a host".into());
        }
        _ => {}
    }
    hub.remotes
        .pass(&host, client, id.clone(), method, params)?;
    Ok(true)
}

fn read_upload(path: &Path) -> Result<(String, String), String> {
    let metadata =
        std::fs::metadata(path).map_err(|error| format!("{}: {error}", path.display()))?;
    if !metadata.is_file() {
        return Err(format!("{} is not a file", path.display()));
    }
    if metadata.len() > MAX_UPLOAD_BYTES {
        return Err("a file to send to a host may be at most 20 MB".into());
    }
    let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    Ok((name, base64(&bytes)))
}

/// Keeps a file sent from the app's computer with the conversation.
fn receive(hub: &Arc<Hub>, params: &Value) -> Result<Value, String> {
    let id = params["id"].as_str().ok_or("missing parameter `id`")?;
    let host = hub.host(id)?;
    let name: String = params["name"]
        .as_str()
        .unwrap_or("file")
        .chars()
        .map(|c| if c == '/' || c.is_control() { '_' } else { c })
        .take(120)
        .collect();
    let name = match name.as_str() {
        "" | "." | ".." => "file".to_string(),
        _ => name,
    };
    let bytes = decode_base64(params["data"].as_str().ok_or("missing parameter `data`")?)
        .ok_or("the file did not arrive whole")?;
    let folder = hub
        .home
        .sessions()
        .join(&host.id)
        .join("uploads")
        .join(crate::util::new_id());
    create_private_dir(&folder).map_err(|error| error.to_string())?;
    let path = folder.join(name);
    std::fs::write(&path, bytes).map_err(|error| error.to_string())?;
    Ok(json!({"path": path}))
}

/// The folders in a folder, to choose one on a host.
fn folders(params: &Value) -> Result<Value, String> {
    let user = std::env::var("HOME").unwrap_or_else(|_| "/".into());
    let asked = params["path"].as_str().unwrap_or_default().trim();
    let wanted = match asked.strip_prefix('~') {
        Some(rest) => PathBuf::from(&user).join(rest.trim_start_matches('/')),
        None if asked.is_empty() => PathBuf::from(&user),
        None => PathBuf::from(asked),
    };
    let path =
        std::fs::canonicalize(&wanted).map_err(|error| format!("{}: {error}", wanted.display()))?;
    let mut found: Vec<String> = std::fs::read_dir(&path)
        .map_err(|error| format!("{}: {error}", path.display()))?
        .filter_map(Result::ok)
        .filter(|entry| entry.path().is_dir())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| !name.starts_with('.'))
        .collect();
    found.sort_by_key(|name| name.to_lowercase());
    found.truncate(MAX_FOLDERS);
    Ok(json!({"path": path, "parent": path.parent(), "dirs": found}))
}

/// Which model services cannot be reached from this computer.
async fn unreachable(params: &Value) -> Value {
    let urls: Vec<String> = serde_json::from_value(params["urls"].clone()).unwrap_or_default();
    let tried = urls.into_iter().map(|url| async move {
        let reached = match crate::transport::client(&url) {
            // Any answer at all means the service can be reached.
            Ok(client) => client
                .get(&url)
                .timeout(Duration::from_secs(8))
                .send()
                .await
                .is_ok(),
            Err(_) => false,
        };
        (!reached).then_some(url)
    });
    let failed: Vec<String> = futures_util::future::join_all(tried)
        .await
        .into_iter()
        .flatten()
        .collect();
    json!({"unreachable": failed})
}

pub fn handles(method: &str) -> bool {
    method.starts_with("hosts.")
        || matches!(
            method,
            "fs.dirs"
                | "files.upload"
                | "files.receive"
                | "net.reachable"
                | "remote.configure"
                | "usage.get"
        )
}

pub async fn call(hub: &Arc<Hub>, method: &str, params: &Value) -> Result<Value, String> {
    let name = || params["name"].as_str().ok_or("missing parameter `name`");
    Ok(match method {
        "hosts.list" => json!({
            "available": ssh::configured_hosts()
                .iter()
                .map(|alias| json!({"name": alias.name, "detail": alias.detail()}))
                .collect::<Vec<_>>(),
            "hosts": hub.remotes.list(),
        }),
        "hosts.add" => {
            hub.remotes.add(hub, params)?;
            hub.remotes.list()
        }
        "hosts.remove" => {
            hub.remotes.remove(hub, name()?)?;
            hub.remotes.list()
        }
        "hosts.connect" => {
            hub.remotes.connect(hub, name()?)?;
            hub.remotes.list()
        }
        "hosts.disconnect" => {
            hub.remotes.disconnect(hub, name()?)?;
            hub.remotes.list()
        }
        "fs.dirs" => {
            let params = params.clone();
            tokio::task::spawn_blocking(move || folders(&params))
                .await
                .map_err(|e| e.to_string())??
        }
        "usage.get" => usage(hub).await?,
        // On this computer a file is already where the agent can read it.
        "files.upload" => json!({"path": params["path"]}),
        "files.receive" => receive(hub, params)?,
        "net.reachable" => unreachable(params).await,
        "remote.configure" => {
            let pushed: Pushed = serde_json::from_value(params.clone())
                .map_err(|error| format!("invalid settings: {error}"))?;
            *lock(&hub.pushed) = Some(pushed);
            hub.mark_configured();
            hub.settings_changed();
            // Conversations at work take the new address from the next request.
            let loaded: Vec<_> = lock(&hub.hosts).values().cloned().collect();
            for host in loaded {
                if let Err(error) = host.retarget().await {
                    eprintln!("irisd: cannot apply new settings to {}: {error}", host.id);
                }
            }
            Value::Null
        }
        other => return Err(format!("unknown method `{other}`")),
    })
}

/// Token use here and on every connected host.
async fn usage(hub: &Arc<Hub>) -> Result<Value, String> {
    let home = hub.home.clone();
    let local_task = tokio::task::spawn_blocking(move || crate::usage::hours(&home));
    let asked = hub.remotes.connected().into_iter().map(|host| async move {
        let answer = hub.remotes.call(&host, "usage.get", json!({})).await.ok()?;
        let mut found = answer["hours"].as_array()?.clone();
        for hour in &mut found {
            hour["host"] = json!(host);
        }
        Some(found)
    });
    let (local_res, answers) = tokio::join!(local_task, futures_util::future::join_all(asked));
    let local = local_res.map_err(|e| e.to_string())??;
    let mut hours = match json!(local) {
        Value::Array(hours) => hours,
        _ => Vec::new(),
    };
    let missing = answers.iter().filter(|answer| answer.is_none()).count();
    hours.extend(answers.into_iter().flatten().flatten());
    Ok(json!({"hours": hours, "missing_hosts": missing}))
}
