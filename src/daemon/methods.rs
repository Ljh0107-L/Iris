//! The requests a client can make.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::agent::Rewind;
use crate::ask::Reply;
use crate::message::{Image, Outgoing};
use crate::store::Session;

use super::host::Host;
use super::hub::Hub;
use super::info::Info;
use super::{PROTOCOL, VERSION};
use super::{files, git, providers};

pub(crate) fn text<'a>(params: &'a Value, key: &str) -> Result<&'a str, String> {
    params[key]
        .as_str()
        .ok_or_else(|| format!("missing parameter `{key}`"))
}

/// Requests that do not mutate session/terminal ordering and may run concurrently
/// so slow disk, git or HTTP queries never head-of-line block the client.
fn is_concurrent(method: &str) -> bool {
    matches!(
        method,
        "usage.get"
            | "sessions.list"
            | "settings.get"
            | "files.list"
            | "files.read"
            | "files.bytes"
            | "files.search"
            | "git.branch"
            | "providers.discover"
            | "cron.list"
            | "session.task"
            | "session.rewindPreview"
            | "session.changeOriginals"
            | "update.resumeStatus"
            | "daemon.status"
    )
}

/// Entry point for client loops: runs ordering-sensitive requests inline and
/// spawns read/query requests (and cold `session.open` disk loads) concurrently.
pub async fn serve_request(hub: &Arc<Hub>, client: u64, request: Value) {
    let method = request["method"].as_str().unwrap_or_default();
    // Pin a warm host through subscription. A probe followed by a second
    // lookup could otherwise turn into a blocking cold load during a sweep.
    let cold = if method == "session.open"
        && let Some(sid) = request["params"]["id"].as_str()
    {
        if let Some(host) = hub.loaded(sid) {
            return host.open(
                client,
                &request["id"],
                request["params"]["since_seq"].as_u64(),
                None,
            );
        }
        // Bump open epoch inline so a subsequent `session.close` cancels watch.
        Some(hub.begin_open(client, sid))
    } else {
        None
    };
    if cold.is_some() || is_concurrent(method) {
        tokio::spawn(handle(hub.clone(), client, request, cold));
    } else {
        handle(hub.clone(), client, request, None).await;
    }
}

/// Replies to one request. `session.open` replies itself, so its snapshot and
/// the events after it stay in order.
async fn handle(hub: Arc<Hub>, client: u64, request: Value, epoch: Option<u64>) {
    let id = &request["id"];
    let method = request["method"].as_str().unwrap_or_default();
    let params = &request["params"];
    let result = if method == "session.open" {
        let reader = hub.clone();
        let loaded = match text(params, "id") {
            Ok(sid) => {
                let sid = sid.to_owned();
                blocking(move || reader.host(&sid))
                    .await
                    .and_then(|host| host)
            }
            Err(error) => Err(error),
        };
        match loaded {
            Ok(host) => return host.open(client, id, params["since_seq"].as_u64(), epoch),
            Err(error) => Err(error),
        }
    } else {
        dispatch(&hub, client, method, params).await
    };
    let mut reply = json!({"id": id});
    match result {
        Ok(result) => reply["result"] = result,
        Err(message) => reply["error"] = json!({"message": message}),
    }
    hub.send_to(client, &reply);
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| e.to_string())
}

async fn dispatch(
    hub: &Arc<Hub>,
    client: u64,
    method: &str,
    params: &Value,
) -> Result<Value, String> {
    let host = || text(params, "id").and_then(|id| hub.host(id));
    let entry = || params["entry"].as_u64().ok_or("missing parameter `entry`");
    Ok(match method {
        "usage.get" => {
            let home = hub.home.clone();
            let hours = blocking(move || crate::usage::hours(&home)).await??;
            json!({"hours": hours})
        }
        "hello" => {
            let wanted = params["protocol"].as_u64();
            if wanted != Some(u64::from(PROTOCOL)) {
                return Err(format!(
                    "this irisd speaks protocol {PROTOCOL}, the client {wanted:?}"
                ));
            }
            json!({
                "protocol": PROTOCOL,
                "version": VERSION,
                "home": hub.home.root(),
                "user_home": std::env::var("HOME").unwrap_or_default(),
                "platform": std::env::consts::OS,
            })
        }
        "sessions.list" => hub.session_list(),
        "settings.get" => hub.settings()?,
        "providers.save" | "providers.delete" | "providers.default" => {
            match method {
                "providers.save" => providers::save(hub, params)?,
                "providers.delete" => providers::delete(hub, text(params, "name")?)?,
                _ => providers::set_default(hub, text(params, "name")?, params["model"].as_str())?,
            }
            hub.publish_settings()?
        }
        "providers.discover" => providers::discover(hub, params).await?,
        "session.rename" => {
            let title = text(params, "title")?.trim();
            if title.is_empty() {
                return Err("the title is empty".into());
            }
            host()?.rename(title)?;
            Value::Null
        }
        "session.archive" => {
            let archived = params["archived"].as_bool().unwrap_or(true);
            hub.archive_tree(text(params, "id")?, archived).await?;
            Value::Null
        }
        "session.update" => {
            let host = host()?;
            let current = host.info();
            let provider = params["provider"].as_str().unwrap_or(&current.provider);
            // Another service brings its own model.
            let fallback = if provider == current.provider {
                &current.model
            } else {
                ""
            };
            let model = params["model"].as_str().unwrap_or(fallback);
            let thinking = params["thinking"].as_str().unwrap_or(&current.thinking);
            let speed = params["speed"].as_str().unwrap_or(&current.speed);
            let target = hub.target(provider, model, thinking, speed)?;
            host.update_target(target, thinking, speed)?;
            json!(host.info())
        }
        "session.edit" => {
            let entry = entry()?;
            let message = Outgoing::from(text(params, "text")?);
            host()?.edit(entry, message).await?;
            Value::Null
        }
        "session.fork" => fork(hub, params)?,
        "files.list" | "files.read" | "files.bytes" => {
            let root = host()?.info().cwd;
            let read: fn(&Path, &str) -> Result<Value, String> = match method {
                "files.list" => files::list,
                "files.read" => files::read,
                _ => files::bytes,
            };
            let path = if method == "files.list" {
                params["path"].as_str().unwrap_or("")
            } else {
                text(params, "path")?
            }
            .to_string();
            blocking(move || read(&root, &path)).await??
        }
        // By conversation, or by folder before there is one.
        "files.search" => {
            let root = match params["id"].as_str() {
                Some(_) => host()?.info().cwd,
                None => PathBuf::from(text(params, "cwd")?),
            };
            let query = params["query"].as_str().unwrap_or("").to_string();
            blocking(move || files::search(&root, &query)).await?
        }
        "git.branch" => {
            let cwd = host()?.info().cwd;
            let branch = blocking(move || git::branch(&cwd)).await?;
            json!(branch)
        }
        "terminal.list" => hub.terminals.list(&host()?.id),
        "terminal.open" => {
            let host = host()?;
            let size = |key: &str, default: u16| {
                params[key]
                    .as_u64()
                    .and_then(|n| u16::try_from(n).ok())
                    .unwrap_or(default)
            };
            let hidden = hub.config()?.secret_env_names();
            let term = hub.terminals.open(
                Arc::downgrade(hub),
                &host.id,
                &host.info().cwd,
                size("cols", 80),
                size("rows", 24),
                &hidden,
            )?;
            json!({"term": term})
        }
        "terminal.write" => {
            hub.terminals
                .get(term_id(params)?)?
                .write(text(params, "data")?.as_bytes())?;
            Value::Null
        }
        "terminal.resize" => {
            let cols = params["cols"].as_u64().unwrap_or(80) as u16;
            let rows = params["rows"].as_u64().unwrap_or(24) as u16;
            hub.terminals.get(term_id(params)?)?.resize(cols, rows);
            Value::Null
        }
        "terminal.close" => {
            hub.terminals.close(term_id(params)?);
            Value::Null
        }
        "session.delete" => {
            hub.delete_tree(text(params, "id")?).await?;
            Value::Null
        }
        "sessions.create" => create(hub, params).await?,
        "cron.list" => hub.crons.list_json(text(params, "id")?),
        "cron.toggle" | "cron.delete" | "cron.run" => {
            let cron_id = text(params, "cron_id")?;
            let job = match method {
                "cron.toggle" => hub
                    .crons
                    .set_enabled(cron_id, params["enabled"].as_bool().unwrap_or(true)),
                "cron.delete" => hub.crons.remove(cron_id),
                _ => hub.crons.get(cron_id),
            }
            .ok_or_else(|| format!("there is no schedule with id `{cron_id}`"))?;
            if method == "cron.run" {
                let hub = hub.clone();
                tokio::spawn(async move { super::cron::fire_job(&hub, job).await });
            } else {
                hub.broadcast_crons(&job.session_id);
                if method == "cron.toggle" {
                    return Ok(json!(job.view()));
                }
            }
            Value::Null
        }
        "update.prepareRestart" => {
            let version = params["version"].as_str().unwrap_or("");
            // Only sessions with a turn actually running are interrupted and resumed.
            let sessions = running_ids(&hub.loaded_hosts());
            let marker = super::update_resume::write_marker(&hub.home, version, sessions)?;
            json!({"version": marker.to_version, "sessions": marker.sessions})
        }
        "update.resumeStatus" => hub.last_resume_json(),
        // The user's answer to a question.
        "session.reply" => {
            let reply =
                Reply::deserialize(&params["reply"]).map_err(|e| format!("invalid reply: {e}"))?;
            if !host()?.control.gate().reply(text(params, "ask")?, reply) {
                return Err("that question is no longer waiting".into());
            }
            Value::Null
        }
        "session.changeOriginals" => {
            let keys = Vec::<String>::deserialize(&params["calls"])
                .map_err(|_| "expected a list of call keys")?;
            if keys.is_empty() || keys.len() > 16 {
                return Err("expected 1 to 16 call keys".into());
            }
            let dir = hub.home.sessions().join(&host()?.id).join("changes");
            blocking(move || json!(crate::journal::Journal::new(dir).originals(&keys))).await?
        }
        "session.rewindPreview" => {
            let entry = entry()?;
            json!({"files": host()?.rewind_preview(entry)?})
        }
        "session.rewind" => {
            let entry = entry()?;
            let what = Rewind {
                conversation: params["conversation"].as_bool().unwrap_or(false),
                files: params["files"].as_bool().unwrap_or(false),
            };
            if !what.conversation && !what.files {
                return Err("choose what to go back".into());
            }
            json!({"files": host()?.rewind(entry, what).await?})
        }
        "session.close" => {
            hub.unwatch(client, text(params, "id")?);
            Value::Null
        }
        "session.send" => {
            let queue = match params["mode"].as_str().unwrap_or("send") {
                "send" => false,
                "queue" => true,
                other => return Err(format!("unknown mode `{other}`")),
            };
            let images: Vec<Image> = match params.get("images") {
                Some(Value::Null) | None => Vec::new(),
                Some(images) => {
                    Vec::deserialize(images).map_err(|e| format!("invalid images: {e}"))?
                }
            };
            check_images(&images)?;
            let message = Outgoing {
                text: text(params, "text")?.to_string(),
                images,
                shell: params["shell"].as_bool().unwrap_or(false),
                ..Outgoing::default()
            };
            host()?.send(message, queue).await?;
            Value::Null
        }
        "session.stop" => {
            host()?.control.stop();
            Value::Null
        }
        "session.takeBack" => match host()?.control.take_back() {
            Some(message) => json!({"text": message.shown(), "images": message.images}),
            None => json!({"text": null}),
        },
        "session.compact" => {
            host()?.compact().await?;
            Value::Null
        }
        "session.task" => host()?.task(text(params, "task")?)?,
        "session.stopTask" => {
            host()?.stop_task(text(params, "task")?).await?;
            Value::Null
        }
        "shutdown" => {
            if params["preserve_tasks"].as_bool().unwrap_or(false) {
                hub.preserve_tasks
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            }
            hub.shutdown.cancel();
            Value::Null
        }
        "daemon.status" => {
            let hosts = hub.loaded_hosts();
            let working = running_ids(&hosts);
            let commands: usize = hosts.iter().map(|host| host.running_commands()).sum();
            json!({"working": working, "commands": commands})
        }
        other => return Err(format!("unknown method `{other}`")),
    })
}

fn running_ids(hosts: &[Arc<Host>]) -> Vec<String> {
    hosts
        .iter()
        .filter(|host| host.is_running())
        .map(|host| host.id.clone())
        .collect()
}

fn term_id(params: &Value) -> Result<u32, String> {
    params["term"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| "missing parameter `term`".into())
}

const IMAGE_TYPES: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];
/// Base64 characters in one image, about 5 MB of picture.
const MAX_IMAGE_CHARS: usize = 7_000_000;
const MAX_IMAGES: usize = 20;

fn check_images(images: &[Image]) -> Result<(), String> {
    if images.len() > MAX_IMAGES {
        return Err(format!("attach at most {MAX_IMAGES} images"));
    }
    for image in images {
        if !IMAGE_TYPES.contains(&image.media_type.as_str()) {
            return Err(format!("{} images are not supported", image.media_type));
        }
        if image.data.len() > MAX_IMAGE_CHARS {
            return Err("an image is larger than 5 MB".into());
        }
    }
    Ok(())
}

/// Copies a conversation, up to the message `before` when given. The copy
/// stands beside the original: it has the same parent, or none.
fn fork(hub: &Arc<Hub>, params: &Value) -> Result<Value, String> {
    let source = hub.host(text(params, "id")?)?;
    let before = params["before"].as_u64();
    let original = source.info();
    let id = Session::fork(&hub.home, &source.id, before)
        .map_err(|error| format!("cannot fork this conversation: {error}"))?;
    let info = Info {
        id,
        cache_group: Some(original.cache_group()),
        title: if original.title.is_empty() {
            String::new()
        } else {
            format!("{} (fork)", original.title)
        },
        created: crate::util::unix_millis(),
        updated: crate::util::unix_millis(),
        archived: false,
        forked_from: Some(source.id.clone()),
        ..original
    };
    hub.register(&info)?;
    Ok(json!(info))
}

/// Creates a session. `cwd: null` works in a new No Folder workspace.
async fn create(hub: &Arc<Hub>, params: &Value) -> Result<Value, String> {
    let provider = params["provider"].as_str().unwrap_or_default();
    let model = params["model"].as_str().unwrap_or_default();
    let thinking = params["thinking"].as_str().unwrap_or_default();
    // Fails now, not on the first message, if there is nothing to talk to.
    let speed = params["speed"].as_str().unwrap_or_default();
    let config = hub.config()?;
    let target = hub.target_from(&config, provider, model, thinking, speed)?;
    let cwd = params["cwd"].as_str().map(PathBuf::from);
    if let Some(dir) = &cwd
        && !dir.is_dir()
    {
        return Err(format!("{} is not a folder", dir.display()));
    }
    let (session, warnings) = hub.create_record(&config, &target, cwd, false).await?;
    let info = Info {
        id: session.id().to_string(),
        created: session.meta.created * 1000,
        updated: crate::util::unix_millis(),
        cwd: session.meta.cwd.clone(),
        no_folder: session.meta.no_folder,
        provider: target.name,
        model: target.provider.model,
        thinking: thinking.to_string(),
        speed: speed.to_string(),
        ..Info::default()
    };
    // The host opens the record again when it needs it.
    drop(session);
    hub.register(&info)?;
    let mut result = json!(info);
    result["warnings"] = json!(warnings);
    Ok(result)
}
