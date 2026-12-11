//! The requests a client can make.

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};

use crate::agent::Rewind;
use crate::ask::Reply;
use crate::mcp;
use crate::message::{Image, Outgoing};
use crate::prompt;
use crate::store::{NewSession, Session};
use crate::tasks::Kind;
use crate::tools::subagent::SpawnRequest;
use crate::tools::{self, Toolset};

use super::hub::Hub;
use super::info::{self, Info};
use super::{PROTOCOL, VERSION};
use super::{chatgpt, commands, files, git, providers, workspace};

pub(crate) fn text<'a>(params: &'a Value, key: &str) -> Result<&'a str, String> {
    params[key]
        .as_str()
        .ok_or_else(|| format!("missing parameter `{key}`"))
}

const WEB_FORBIDDEN: [&str; 21] = [
    "chatgpt.signIn",
    "chatgpt.signOut",
    "chatgpt.cancel",
    "providers.save",
    "providers.delete",
    "providers.default",
    "providers.discover",
    "hosts.list",
    "hosts.add",
    "hosts.remove",
    "hosts.connect",
    "hosts.disconnect",
    "share.status",
    "share.start",
    "share.stop",
    "share.lock",
    "share.rotate",
    "share.revoke",
    "share.config",
    "remote.configure",
    "shutdown",
];

fn sanitize_settings_for_web(mut settings: Value) -> Value {
    if let Some(all) = settings.as_object_mut() {
        all.remove("chatgpt");
    }
    if let Some(list) = settings["providers"].as_array_mut() {
        for p in list {
            if let Some(obj) = p.as_object_mut() {
                obj.remove("base_url");
                obj.remove("key_source");
            }
        }
    }
    settings
}

/// Requests that do not mutate session/terminal ordering and may run concurrently
/// so slow disk, git, HTTP or remote queries never head-of-line block the client.
fn is_concurrent(method: &str) -> bool {
    matches!(
        method,
        "usage.get"
            | "sessions.list"
            | "settings.get"
            | "hosts.list"
            | "files.list"
            | "files.read"
            | "files.bytes"
            | "files.search"
            | "files.upload"
            | "fs.dirs"
            | "git.branch"
            | "commands.list"
            | "providers.discover"
            | "net.reachable"
            | "cron.list"
            | "share.status"
            | "presence.get"
            | "team.list"
            | "side.ask"
            | "session.task"
            | "session.rewindPreview"
            | "update.resumeStatus"
            | "daemon.status"
    )
}

/// Entry point for client loops: runs ordering-sensitive requests inline and
/// spawns read/query requests (and cold `session.open` disk loads) concurrently.
pub async fn serve_request(hub: &Arc<Hub>, client: u64, request: Value) {
    let method = request["method"].as_str().unwrap_or_default();
    if is_concurrent(method) {
        let hub = hub.clone();
        tokio::spawn(async move {
            handle(&hub, client, request).await;
        });
        return;
    }
    if method == "session.open"
        && let Some(sid) = request["params"]["id"].as_str()
        && !sid.contains(super::remote::SEPARATOR)
        && hub.loaded(sid).is_none()
    {
        // Bump open epoch inline so a subsequent `session.close` cancels watch.
        let epoch = hub.begin_open(client, sid);
        let id = request["id"].clone();
        let since_seq = request["params"]["since_seq"].as_u64();
        let sid = sid.to_string();
        let hub = hub.clone();
        tokio::spawn(async move {
            let hub_load = hub.clone();
            let sid_load = sid.clone();
            let loaded = tokio::task::spawn_blocking(move || hub_load.host(&sid_load))
                .await
                .map_err(|e| e.to_string())
                .and_then(|res| res);
            match loaded {
                Ok(host) => host.open(client, &id, since_seq, Some(epoch)),
                Err(message) => {
                    hub.send_to(client, &json!({"id": id, "error": {"message": message}}));
                }
            }
        });
        return;
    }
    handle(hub, client, request).await;
}

/// Replies to one request. `session.open` replies itself, so its snapshot and
/// the events after it stay in order.
pub async fn handle(hub: &Arc<Hub>, client: u64, request: Value) {
    if !hub.is_connected(client) {
        return;
    }
    let id = request["id"].clone();
    let method = request["method"].as_str().unwrap_or_default();
    let params = &request["params"];
    if (Hub::is_web_client(client) || hub.web_visitor(client).is_some())
        && (WEB_FORBIDDEN.contains(&method) || method == "update.prepareRestart")
    {
        return hub.send_to(
            client,
            &json!({"id": id, "error": {"message": "not allowed from a shared web session"}}),
        );
    }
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
            Ok(host) => return host.open(client, &id, params["since_seq"].as_u64(), None),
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
        "settings.get" => {
            let settings = hub.settings()?;
            if hub.web_visitor(client).is_some() {
                sanitize_settings_for_web(settings)
            } else {
                settings
            }
        }
        "providers.save" => {
            providers::save(hub, params)?;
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
        "chatgpt.signIn" => chatgpt::sign_in(hub).await?,
        "chatgpt.signOut" => chatgpt::sign_out(hub).await?,
        "chatgpt.cancel" => {
            chatgpt::cancel(hub);
            json!({})
        }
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
            host.update_info(|info| {
                if let Some(title) = new_title {
                    info.title = title;
                    info.renamed = true;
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
            let visitor = hub.web_visitor(client);
            let message = Outgoing {
                text: text(params, "text")?.to_string(),
                sender: visitor.as_ref().map(|v| v.name.clone()),
                from_web: visitor.is_some(),
                ..Outgoing::default()
            };
            host()?.edit(entry, message).await?;
            Value::Null
        }
        "session.fork" => fork(hub, params)?,
        "files.list" => {
            let root = host()?.info().cwd;
            let rel = params["path"].as_str().unwrap_or("").to_string();
            tokio::task::spawn_blocking(move || files::list(&root, &rel))
                .await
                .map_err(|e| e.to_string())??
        }
        "files.read" => {
            let root = host()?.info().cwd;
            let path = text(params, "path")?.to_string();
            tokio::task::spawn_blocking(move || files::read(&root, &path))
                .await
                .map_err(|e| e.to_string())??
        }
        "files.bytes" => {
            let root = host()?.info().cwd;
            let path = text(params, "path")?.to_string();
            tokio::task::spawn_blocking(move || files::bytes(&root, &path))
                .await
                .map_err(|e| e.to_string())??
        }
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
        "git.branch" => {
            let cwd = host()?.info().cwd;
            let branch = tokio::task::spawn_blocking(move || git::branch(&cwd))
                .await
                .map_err(|e| e.to_string())?;
            json!(branch)
        }
        "commands.list" => {
            let home = hub.home.clone();
            let cwd = match params["id"].as_str() {
                Some(_) => host()?.info().cwd,
                None => PathBuf::from(params["cwd"].as_str().unwrap_or("/")),
            };
            tokio::task::spawn_blocking(move || commands::list(&home, &cwd))
                .await
                .map_err(|e| e.to_string())?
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
            hub.delete_tree(text(params, "id")?, true).await?;
            Value::Null
        }
        "sessions.create" => create(hub, params).await?,
        "sessions.spawn" => spawn(hub, client, params).await?,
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
            let wait_for_configure = params["wait_for_configure"].as_bool().unwrap_or(false);
            // Only sessions with a turn actually running are interrupted and resumed.
            let sessions: Vec<String> = super::host::lock(&hub.hosts)
                .values()
                .filter(|host| host.is_running())
                .map(|host| host.id.clone())
                .collect();
            let marker = super::update_resume::write_marker(
                &hub.home,
                &version,
                sessions,
                wait_for_configure,
            )?;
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
            let visitor = hub.web_visitor(client);
            let message = Outgoing {
                text: text(params, "text")?.to_string(),
                images,
                shell: params["shell"].as_bool().unwrap_or(false),
                goal: false,
                sender: visitor.as_ref().map(|v| v.name.clone()),
                from_web: visitor.is_some(),
            };
            host()?.send(message, queue).await?;
            Value::Null
        }
        "team.list" => json!(hub.side_chat.team_list(&hub.home)),
        "team.send" => {
            let sender = hub
                .web_visitor(client)
                .map(|v| v.name)
                .unwrap_or_else(|| "Owner".into());
            let sid = params["session_id"]
                .as_str()
                .or_else(|| params["id"].as_str())
                .filter(|s| !s.is_empty());
            json!(
                hub.side_chat
                    .team_send(hub, sender, text(params, "text")?, sid,)?
            )
        }
        "side.ask" => {
            let session_id = text(params, "id")?;
            let question = text(params, "question")?.to_string();
            let ask_id = params["ask_id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("ask-{}", crate::util::new_id()));
            let quote = params["quote"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let side_history: Vec<super::side_chat::SideTurn> = params
                .get("history")
                .cloned()
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            super::side_chat::start_ask(
                hub,
                client,
                session_id,
                ask_id,
                question,
                quote,
                side_history,
            )
            .await?
        }
        "share.status" => hub.share.status(),
        "share.start" => {
            let has_patch = params.as_object().is_some_and(|o| !o.is_empty());
            hub.share.start(hub, has_patch.then_some(params)).await?
        }
        "share.stop" => hub.share.stop(hub).await?,
        "share.config" => hub.share.update_config(hub, params)?,
        "share.lock" => hub
            .share
            .set_locked(hub, params["locked"].as_bool().unwrap_or(true))?,
        "share.rotate" => hub.share.rotate_token(hub)?,
        "share.revoke" => hub.share.revoke_visitor(hub, text(params, "visitor_id")?)?,
        "presence.get" => hub.share.presence_json(),
        "presence.update" => {
            if let Some(visitor) = hub.client_role(client) {
                let session_id = params["session_id"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let view = params["view"].as_str().unwrap_or("").to_string();
                let typing = params["typing"].as_bool();
                hub.share
                    .update_presence(hub, client, visitor, session_id, view, typing);
            }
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
            if params["preserve_tasks"].as_bool().unwrap_or(false) {
                hub.preserve_tasks
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            }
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
    hub.cache_info(info.clone());
    hub.sessions_changed();
    Ok(json!(info))
}

/// Manually spawns (or forks) a child session under `parent_id` from the UI.
async fn spawn(hub: &Arc<Hub>, _client: u64, params: &Value) -> Result<Value, String> {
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
    hub.cache_info(info.clone());
    hub.sessions_changed();
    let mut result = json!(info);
    result["warnings"] = json!(warnings);
    Ok(result)
}
