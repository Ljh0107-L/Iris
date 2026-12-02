//! The requests a client can make.

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};

use crate::agent::Rewind;
use crate::ask::Reply;
use crate::control::TaskNotice;
use crate::mcp;
use crate::message::{Image, Outgoing};
use crate::prompt;
use crate::store::{NewSession, Session};
use crate::tasks::Kind;
use crate::tools::subagent::SpawnRequest;
use crate::tools::{self, Toolset};

use super::hub::{Hub, format_session_event};
use super::info::{self, Info};
use super::{PROTOCOL, VERSION};
use super::{commands, files, git, providers, workspace};

pub(crate) fn text<'a>(params: &'a Value, key: &str) -> Result<&'a str, String> {
    params[key]
        .as_str()
        .ok_or_else(|| format!("missing parameter `{key}`"))
}

/// Replies to one request. `session.open` replies itself, so its snapshot and
/// the events after it stay in order.
pub async fn handle(hub: &Arc<Hub>, client: u64, request: Value) {
    let id = request["id"].clone();
    let method = request["method"].as_str().unwrap_or_default();
    let params = &request["params"];
    // What names a host, or something on one, is passed on to it.
    match workspace::route(hub, client, &id, method, params).await {
        Ok(true) => return,
        Ok(false) => {}
        Err(message) => {
            return hub.send_to(client, &json!({"id": id, "error": {"message": message}}));
        }
    }
    let result = match method {
        "session.open" => match text(params, "id").and_then(|session| hub.host(session)) {
            Ok(host) => return host.open(client, &id),
            Err(error) => Err(error),
        },
        _ => dispatch(hub, client, method, params).await,
    };
    let reply = match result {
        Ok(result) => json!({"id": id, "result": result}),
        Err(message) => json!({"id": id, "error": {"message": message}}),
    };
    hub.send_to(client, &reply);
}

async fn dispatch(
    hub: &Arc<Hub>,
    client: u64,
    method: &str,
    params: &Value,
) -> Result<Value, String> {
    let host = || text(params, "id").and_then(|id| hub.host(id));
    Ok(match method {
        method if workspace::handles(method) => workspace::call(hub, method, params).await?,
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
                "build": hub.build,
                "home": hub.home.root(),
                "user_home": std::env::var("HOME").unwrap_or_default(),
                "platform": std::env::consts::OS,
            })
        }
        "sessions.list" => hub.session_list(),
        "settings.get" => hub.settings()?,
        "providers.save" => {
            providers::save(hub, params).await?;
            hub.settings_changed();
            hub.settings()?
        }
        "providers.delete" => {
            providers::delete(hub, text(params, "name")?)?;
            hub.settings_changed();
            hub.settings()?
        }
        "providers.default" => {
            providers::set_default(hub, text(params, "name")?, params["model"].as_str())?;
            hub.settings_changed();
            hub.settings()?
        }
        "providers.discover" => providers::discover(hub, params).await?,
        "session.rename" => {
            let title = text(params, "title")?.trim().to_string();
            if title.is_empty() {
                return Err("the title is empty".into());
            }
            host()?.update_info(|info| {
                info.title = title.chars().take(120).collect();
                info.renamed = true;
            })?;
            Value::Null
        }
        "session.updateMeta" => {
            let host = host()?;
            let new_title = match params.get("title") {
                Some(Value::String(s)) => {
                    let trimmed = s.trim();
                    if trimmed.is_empty() {
                        return Err("the title is empty".into());
                    }
                    Some(trimmed.chars().take(120).collect::<String>())
                }
                _ => None,
            };
            let new_desc = match params.get("description") {
                Some(Value::String(s)) => Some(s.trim().chars().take(240).collect::<String>()),
                _ => None,
            };
            host.update_info(|info| {
                if let Some(title) = new_title {
                    info.title = title;
                    info.renamed = true;
                }
                if let Some(description) = new_desc {
                    info.description = description;
                }
            })?;
            json!(host.info())
        }
        "session.archive" => {
            let archived = params["archived"].as_bool().unwrap_or(true);
            let host = host()?;
            if archived {
                host.unload().await?;
            }
            host.update_info(|info| info.archived = archived)?;
            Value::Null
        }
        "session.update" => {
            let host = host()?;
            let current = host.info();
            let provider = params["provider"].as_str().map(str::to_string);
            // Another service brings its own model.
            let model = match (&provider, params["model"].as_str()) {
                (_, Some(model)) => model.to_string(),
                (Some(name), None) if *name != current.provider => String::new(),
                _ => current.model.clone(),
            };
            let provider = provider.unwrap_or(current.provider);
            let thinking = params["thinking"]
                .as_str()
                .map(str::to_string)
                .unwrap_or(current.thinking);
            let speed = params["speed"]
                .as_str()
                .map(str::to_string)
                .unwrap_or(current.speed);
            let target = hub.target(&provider, &model, &thinking, &speed)?;
            host.update_info(|info| {
                info.provider = target.name.clone();
                info.model = target.provider.model.clone();
                info.thinking = thinking;
                info.speed = speed;
            })?;
            host.retarget().await?;
            json!(host.info())
        }
        "session.edit" => {
            let entry = params["entry"]
                .as_u64()
                .ok_or("missing parameter `entry`")?;
            host()?
                .edit(entry, text(params, "text")?.to_string())
                .await?;
            Value::Null
        }
        "session.fork" => fork(hub, params)?,
        "files.list" => files::list(&host()?.info().cwd, params["path"].as_str().unwrap_or(""))?,
        "files.read" => files::read(&host()?.info().cwd, text(params, "path")?)?,
        "files.bytes" => files::bytes(&host()?.info().cwd, text(params, "path")?)?,
        // By conversation, or by folder before there is one.
        "files.search" => {
            let root = match params["id"].as_str() {
                Some(_) => host()?.info().cwd,
                None => PathBuf::from(text(params, "cwd")?),
            };
            let query = params["query"].as_str().unwrap_or("").to_string();
            tokio::task::spawn_blocking(move || files::search(&root, &query))
                .await
                .map_err(|e| e.to_string())?
        }
        "git.branch" => json!(git::branch(&host()?.info().cwd)),
        "commands.list" => {
            let cwd = match params["id"].as_str() {
                Some(_) => host()?.info().cwd,
                None => PathBuf::from(params["cwd"].as_str().unwrap_or("/")),
            };
            commands::list(&hub.home, &cwd)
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
            delete(hub, text(params, "id")?).await?;
            Value::Null
        }
        "sessions.create" => create(hub, params).await?,
        "sessions.spawn" => spawn(hub, params).await?,
        "cron.list" => hub.crons.list_json(text(params, "id")?),
        "cron.toggle" => {
            let cron_id = text(params, "cron_id")?;
            let enabled = params["enabled"].as_bool().unwrap_or(true);
            let job = hub
                .crons
                .set_enabled(cron_id, enabled)
                .ok_or_else(|| format!("there is no schedule with id `{cron_id}`"))?;
            hub.broadcast_crons(&job.session_id);
            json!(job.view())
        }
        "cron.delete" => {
            let cron_id = text(params, "cron_id")?;
            let job = hub
                .crons
                .remove(cron_id)
                .ok_or_else(|| format!("there is no schedule with id `{cron_id}`"))?;
            hub.broadcast_crons(&job.session_id);
            Value::Null
        }
        "cron.run" => {
            let cron_id = text(params, "cron_id")?;
            let job = hub
                .crons
                .get(cron_id)
                .ok_or_else(|| format!("there is no schedule with id `{cron_id}`"))?;
            let hub = hub.clone();
            tokio::spawn(async move { super::cron::fire_job(&hub, job).await });
            Value::Null
        }
        "update.prepareRestart" => {
            let version = params["version"].as_str().unwrap_or("").to_string();
            // Only sessions with a turn actually running are interrupted and resumed.
            let sessions: Vec<String> = super::host::lock(&hub.hosts)
                .values()
                .filter(|host| host.is_running())
                .map(|host| host.id.clone())
                .collect();
            let marker = super::update_resume::write_marker(&hub.home, &version, sessions)?;
            json!({"version": marker.to_version, "sessions": marker.sessions})
        }
        "update.resumeStatus" => hub.last_resume_json(),
        // The user's answer to a question.
        "session.reply" => {
            let reply: Reply = serde_json::from_value(params["reply"].clone())
                .map_err(|e| format!("invalid reply: {e}"))?;
            if !host()?.control.gate().reply(text(params, "ask")?, reply) {
                return Err("that question is no longer waiting".into());
            }
            Value::Null
        }
        "session.goal" => {
            host()?
                .goal(
                    text(params, "action")?,
                    params["text"].as_str().unwrap_or(""),
                )
                .await?;
            Value::Null
        }
        "session.rewindPreview" => {
            let entry = params["entry"]
                .as_u64()
                .ok_or("missing parameter `entry`")?;
            json!({"files": host()?.rewind_preview(entry)?})
        }
        "session.rewind" => {
            let entry = params["entry"]
                .as_u64()
                .ok_or("missing parameter `entry`")?;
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
                Some(images) => serde_json::from_value(images.clone())
                    .map_err(|e| format!("invalid images: {e}"))?,
            };
            check_images(&images)?;
            let message = Outgoing {
                text: text(params, "text")?.to_string(),
                images,
                shell: params["shell"].as_bool().unwrap_or(false),
                goal: false,
            };
            host()?.send(message, queue).await?;
            Value::Null
        }
        "session.stop" => {
            host()?.stop_by_user();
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
            hub.shutdown.cancel();
            Value::Null
        }
        "daemon.status" => {
            let hosts: Vec<_> = super::host::lock(&hub.hosts).values().cloned().collect();
            let working: Vec<String> = hosts
                .iter()
                .filter(|host| host.is_running() || host.running_tasks(Kind::Agent) > 0)
                .map(|host| host.id.clone())
                .collect();
            let commands: usize = hosts.iter().map(|host| host.running_commands()).sum();
            json!({"working": working, "commands": commands})
        }
        other => return Err(format!("unknown method `{other}`")),
    })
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

/// Copies a conversation, up to the message `before` when given.
fn fork(hub: &Arc<Hub>, params: &Value) -> Result<Value, String> {
    let source = hub.host(text(params, "id")?)?;
    let before = params["before"].as_u64();
    let original = source.info();
    let id = Session::fork(&hub.home, &source.id, before)
        .map_err(|error| format!("cannot fork this conversation: {error}"))?;
    let info = Info {
        id,
        parent_id: None,
        title: if original.title.is_empty() {
            String::new()
        } else {
            format!("{} (fork)", original.title)
        },
        created: crate::util::unix_millis(),
        updated: crate::util::unix_millis(),
        archived: false,
        forked_from: Some(source.id.clone()),
        goal: None,
        ..original
    };
    info::save(&hub.home, &info).map_err(|error| error.to_string())?;
    hub.sessions_changed();
    Ok(json!(info))
}

/// Manually spawns (or forks) a child session under `parent_id` from the UI.
async fn spawn(hub: &Arc<Hub>, params: &Value) -> Result<Value, String> {
    let parent_id = text(params, "parent_id")?.to_string();
    let opt = |key: &str| {
        params[key]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let req = SpawnRequest {
        parent_id,
        title: params["title"].as_str().unwrap_or_default().to_string(),
        description: params["description"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
        prompt: params["prompt"].as_str().unwrap_or_default().to_string(),
        fork: params["fork"].as_bool().unwrap_or(false),
        provider: opt("provider"),
        model: opt("model"),
        effort: opt("effort").or_else(|| opt("thinking")),
        by_user: true,
    };
    let info = hub.spawn_session(req).await?;
    Ok(json!(info))
}

/// Stops and removes a single session's files without broadcasting.
async fn delete_one(hub: &Arc<Hub>, id: &str) -> Result<Info, String> {
    let host = hub.host(id)?;
    let info = host.info();
    host.suppress_next_idle();
    host.shut_down();
    hub.terminals.close_session(id);
    for _ in 0..200 {
        if !host.control.is_running() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    host.unload().await?;
    super::host::lock(&hub.hosts).remove(id);
    let sessions = hub.home.sessions();
    for file in [format!("{id}.jsonl"), format!("{id}.info.json")] {
        match std::fs::remove_file(sessions.join(file)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(error.to_string());
            }
            _ => {}
        }
    }
    match std::fs::remove_dir_all(sessions.join(id)) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            return Err(error.to_string());
        }
        _ => {}
    }
    if info.no_folder
        && info.parent_id.is_none()
        && info.cwd.starts_with(
            std::fs::canonicalize(hub.home.workspaces()).unwrap_or_else(|_| hub.home.workspaces()),
        )
    {
        // Fails, and rightly, if anything is in it.
        let _ = std::fs::remove_dir(&info.cwd);
    }
    Ok(info)
}

/// Stops a conversation and its entire descendant subtree and removes their
/// records. When the deleted root has a parent session, notifies that direct
/// parent immediately.
async fn delete(hub: &Arc<Hub>, id: &str) -> Result<(), String> {
    let order = hub.subtree_postorder(id);
    let targets = if order.is_empty() {
        vec![id.to_string()]
    } else {
        order
    };
    // Cron schedules owned by any removed session go with the tree.
    hub.crons.remove_for_sessions(&targets);
    let mut removed_root = None;
    for target_id in targets {
        let info = delete_one(hub, &target_id).await?;
        if target_id == id {
            removed_root = Some(info);
        }
    }
    if let Some(info) = removed_root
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
        let text = format_session_event(&info, "removed", "user", &summary, None, None);
        hub.notify_parent(
            parent_id,
            TaskNotice {
                task: format!("session:{}", info.id),
                text,
                wake: true,
            },
        );
    }
    hub.sessions_changed();
    Ok(())
}

/// Creates a session. `cwd: null` works in a new No Folder workspace.
async fn create(hub: &Arc<Hub>, params: &Value) -> Result<Value, String> {
    let provider = params["provider"].as_str().unwrap_or_default();
    let model = params["model"].as_str().unwrap_or_default();
    let thinking = params["thinking"].as_str().unwrap_or_default();
    // Fails now, not on the first message, if there is nothing to talk to.
    let speed = params["speed"].as_str().unwrap_or_default();
    let target = hub.target(provider, model, thinking, speed)?;
    let cwd = params["cwd"].as_str().map(PathBuf::from);
    if let Some(dir) = &cwd
        && !dir.is_dir()
    {
        return Err(format!("{} is not a folder", dir.display()));
    }
    // The tools are fixed now: the model's family decides the set, and each
    // MCP server is asked what it offers.
    let mut tools = tools::specs_for(Toolset::for_provider(&target.provider));
    let config = hub.config()?;
    let mut warnings = Vec::new();
    if !config.mcp_servers.is_empty() {
        let servers = mcp::Servers::new(
            config.mcp_servers.clone(),
            cwd.clone().unwrap_or_else(|| hub.home.root().to_path_buf()),
            config.secret_env_names(),
        );
        for offer in servers.offers().await {
            match offer.tools {
                Ok(offered) => {
                    for tool in offered {
                        if tools.iter().all(|known| known.name != tool.name) {
                            tools.push(tool);
                        }
                    }
                }
                Err(error) => warnings.push(format!(
                    "MCP server {} is not available in this conversation: {error}",
                    offer.server
                )),
            }
        }
    }
    let models_text = prompt::models_section(&hub.configured_models());
    let extra = (!models_text.is_empty()).then_some(models_text.as_str());
    let session = Session::create_with_extra(&hub.home, NewSession { cwd, tools }, extra)
        .map_err(|error| format!("cannot start a conversation: {error}"))?;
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
    info::save(&hub.home, &info).map_err(|error| error.to_string())?;
    hub.sessions_changed();
    let mut result = json!(info);
    result["warnings"] = json!(warnings);
    Ok(result)
}
