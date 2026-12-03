//! Session delegation: child sessions with histories of their own, each running
//! in the background and reporting back to its parent session.
//!
//! In daemon mode, `SessionTree` is implemented by `Hub`, so every child is a
//! first-class persistent session visible in the Session Map. In standalone
//! mode (CLI and direct kernel tests), a lightweight local fallback runs child
//! sessions in-process with depth-limited nesting.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Instant;

use serde_json::Value;
use tokio::sync::mpsc::{self, UnboundedReceiver};

use crate::agent::{Agent, AgentOptions};
use crate::config::{Limits, Provider};
use crate::control::Control;
use crate::event::Event;
use crate::message::{Entry, Outgoing};
use crate::provider::ToolSpec;
use crate::store::{Session, SubagentSession};
use crate::tasks::{AgentRecord, CheckIn, Tasks};
use crate::thinking;

use super::{CallContext, NOT_FOR_SUBAGENTS, Toolbox};

/// Maximum running child sessions at once for one session tree.
pub const MAX_RUNNING: usize = 32;
/// Maximum nesting depth for child sessions (root is depth 0; 3 levels total:
/// root → level-1 lead → level-2 worker).
pub const MAX_DEPTH: usize = 2;
/// Default reply budget for standalone fallback child sessions.
const CHILD_REPLIES: u32 = 100;

/// Request fields a thinking level sets.
const THINKING_FIELDS: [&str; 5] = [
    "thinking",
    "output_config",
    "reasoning",
    "reasoning_effort",
    "generationConfig",
];

/// Parameters for creating a child session.
#[derive(Debug, Clone)]
pub struct SpawnRequest {
    pub parent_id: String,
    pub title: String,
    pub prompt: String,
    pub fork: bool,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// True when the human triggered it from the UI Map.
    pub by_user: bool,
    /// Display name of the user whose turn spawned this child session.
    pub requester: Option<String>,
}

/// Summary returned to the caller immediately after spawning a child session.
#[derive(Debug, Clone)]
pub struct SpawnedSession {
    pub id: String,
    pub title: String,
    pub provider: String,
    pub model: String,
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Daemon-backed first-class session tree operations exposed to agent tools.
pub trait SessionTree: Send + Sync {
    fn spawn(&self, req: SpawnRequest) -> BoxFuture<'_, Result<SpawnedSession, String>>;
    fn send(
        &self,
        parent_id: &str,
        id: &str,
        message: &str,
    ) -> BoxFuture<'_, Result<String, String>>;
    fn stop(&self, parent_id: &str, id: &str) -> BoxFuture<'_, Result<String, String>>;
    fn list(&self, session_id: &str) -> String;
    /// Renames a session. `caller_id` is the session making the call; `id` may
    /// be the caller itself or a descendant.
    fn update_meta(
        &self,
        caller_id: &str,
        id: &str,
        title: String,
    ) -> BoxFuture<'_, Result<String, String>>;
    /// Stops and deletes a descendant session and its subtree.
    fn delete(&self, caller_id: &str, id: &str) -> BoxFuture<'_, Result<String, String>>;
    /// Moves a descendant session under another parent within the root's tree.
    fn reparent(
        &self,
        caller_id: &str,
        id: &str,
        new_parent_id: &str,
        note: Option<String>,
    ) -> BoxFuture<'_, Result<String, String>>;
    /// Returns the live configured `(provider, model_id, display_name)` catalog.
    fn configured_models(&self) -> Vec<(String, String, Option<String>)> {
        Vec::new()
    }
}

/// What a standalone child session inherits from its parent.
#[derive(Clone)]
pub struct Parent {
    pub session_id: String,
    /// The conversation's own folder; standalone records go under it.
    pub dir: PathBuf,
    pub system: String,
    pub tools: Vec<ToolSpec>,
    pub no_folder: bool,
    pub instructions: String,
    pub limits: Limits,
    pub hidden_env: Vec<String>,
    pub depth: usize,
}

pub const CHILD_ROLE: &str = "\n# You are a child session\n\nAnother session delegated the task in the first message to you. Do that task thoroughly. Your final reply is automatically sent back to your parent session as a report, and the user may also open this session to read or message you directly.\n\nEvery shell command starts in the working directory and a `cd` does not carry to the next call: use absolute paths. In your report, give absolute paths for files you touched and keep code snippets to the lines that matter.\n";

/// What a fork is told. Its system prompt and tools stay the original's, so
/// the service can reuse what it has cached.
pub fn fork_task(prompt: &str) -> String {
    format!(
        "[You are now a forked child session: a copy of the parent session, running in the background to do the task below. The parent carries on separately. Your final reply goes back to your parent session as your report, and the user may also open this session directly.]\n\n<task>\n{prompt}\n</task>"
    )
}

/// One standalone child worker, kept while its conversation is open so that it
/// can be sent more to do.
pub struct Worker {
    pub control: Control,
    toolbox: Arc<Toolbox>,
    agent: tokio::sync::Mutex<(Agent, UnboundedReceiver<Event>)>,
}

impl Worker {
    /// Ends what it is doing.
    pub fn stop(&self) {
        self.control.quit();
    }

    /// Ends it and its commands at once.
    pub fn shut_down(&self) {
        self.control.quit();
        self.toolbox.tasks.shut_down();
        self.toolbox.processes.kill_all();
    }
}

fn text<'a>(arguments: &'a Value, key: &str) -> Option<&'a str> {
    arguments[key]
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

fn needed<'a>(arguments: &'a Value, key: &str) -> Result<&'a str, String> {
    text(arguments, key).ok_or_else(|| format!("missing required string argument `{key}`"))
}

/// The conversation's model, or another one of the same service (standalone fallback).
fn model_for(
    mut provider: Provider,
    asked: Option<&str>,
    effort: Option<&str>,
) -> Result<Provider, String> {
    let field = thinking::speed_field(provider.protocol);
    let speed = provider
        .extra_body
        .get(field)
        .and_then(Value::as_str)
        .filter(|speed| thinking::SPEEDS.contains(speed))
        .map(str::to_string);
    let before = provider.model.clone();
    if let Some(model) = asked
        && model != provider.model
    {
        if provider.listed(model).is_none() {
            let listed: Vec<&str> = provider
                .models
                .iter()
                .map(|model| model.id.as_str())
                .collect();
            return Err(format!(
                "this service has no model `{model}`. Leave `model` out to use the conversation's; the others listed are: {}",
                listed.join(", ")
            ));
        }
        provider.select(model);
    }
    if let Some(speed) = speed
        && provider.model != before
    {
        provider.extra_body.remove(field);
        thinking::apply_speed(&mut provider, &speed);
    }
    if let Some(level) = effort {
        for field in THINKING_FIELDS {
            provider.extra_body.remove(field);
        }
        thinking::apply(&mut provider, level);
    }
    Ok(provider)
}

/// `spawn_session`: creates and starts a child session.
pub async fn spawn(arguments: &Value, context: &CallContext) -> Result<String, String> {
    let title = text(arguments, "title").ok_or("missing required string argument `title`")?;
    let prompt = needed(arguments, "prompt")?;
    let fork = arguments["fork"].as_bool().unwrap_or(false);
    let asked_provider = text(arguments, "provider").map(str::to_string);
    let asked_model = text(arguments, "model").map(str::to_string);
    let effort = text(arguments, "effort").map(str::to_string);

    let toolbox = &context.toolbox;
    let parent = toolbox
        .parent
        .clone()
        .ok_or("this session cannot spawn child sessions")?;

    // Daemon mode: create a real first-class persistent Session in Hub.
    if let Some(tree) = toolbox.session_tree() {
        let spawned = tree
            .spawn(SpawnRequest {
                parent_id: parent.session_id.clone(),
                title: title.to_string(),
                prompt: prompt.to_string(),
                fork,
                provider: asked_provider,
                model: asked_model,
                effort,
                by_user: false,
                requester: context.requester.clone(),
            })
            .await?;
        return Ok(format!(
            "Started child session {} ({}, {}/{}). It runs in the background; its report will arrive automatically (starting a new turn if you have ended yours). Do not poll or wait with sleep: continue with independent work, or end your turn.",
            spawned.id, spawned.title, spawned.provider, spawned.model
        ));
    }

    // Standalone fallback (CLI / direct kernel tests without daemon Hub).
    if parent.depth >= MAX_DEPTH {
        return Err(format!(
            "maximum session nesting depth ({MAX_DEPTH}) reached"
        ));
    }
    let running = toolbox.tasks.running(crate::tasks::Kind::Agent);
    if running >= MAX_RUNNING {
        return Err(format!(
            "{running} child sessions are already running, which is the most at once: wait for one to report"
        ));
    }
    let (provider, api_key) = toolbox.model();
    let provider = model_for(provider, asked_model.as_deref(), effort.as_deref())?;

    let (system, tools, instructions, history) = if fork {
        let (history, instructions) = toolbox.sent();
        (
            parent.system.clone(),
            parent.tools.clone(),
            instructions,
            history,
        )
    } else {
        let system = format!("{}{CHILD_ROLE}", parent.system);
        let tools = parent
            .tools
            .iter()
            .filter(|tool| !NOT_FOR_SUBAGENTS.contains(&tool.name.as_str()))
            .cloned()
            .collect();
        (system, tools, parent.instructions.clone(), Vec::new())
    };
    let session = Session::subagent(SubagentSession {
        parent: &parent.dir,
        cwd: toolbox.cwd.clone(),
        no_folder: parent.no_folder,
        system,
        tools,
        instructions,
        history,
    })
    .map_err(|error| format!("could not start the child session: {error}"))?;
    let (events, incoming) = mpsc::unbounded_channel();
    let control = context.control.child();
    let id = toolbox.tasks.next_agent_id();
    let mut agent = Agent::child(
        session,
        AgentOptions {
            provider,
            api_key,
            limits: parent.limits.clone(),
            hidden_env: parent.hidden_env.clone(),
        },
        control.clone(),
        events,
        toolbox,
        title.to_string(),
        parent.depth + 1,
    )?;
    agent.limit_replies(CHILD_REPLIES);
    let first = if fork {
        agent.share_cache(parent.session_id.clone());
        fork_task(prompt)
    } else {
        prompt.to_string()
    };
    control.queue(Outgoing::from(first));
    let worker = Arc::new(Worker {
        control,
        toolbox: agent.toolbox(),
        agent: tokio::sync::Mutex::new((agent, incoming)),
    });
    toolbox.tasks.add_agent(
        &id,
        title,
        "session",
        AgentRecord {
            worker: worker.clone(),
            prompt: prompt.to_string(),
            steps: Default::default(),
            report: None,
        },
    );
    tokio::spawn(drive(worker, toolbox.tasks.clone(), id.clone()));
    Ok(format!(
        "Started child session {id} ({title}). It runs in the background; its report will arrive automatically (starting a new turn if you have ended yours). Do not poll or wait with sleep: continue with independent work, or end your turn."
    ))
}

/// `send_session`: send a follow-up message to a child session.
pub async fn send(arguments: &Value, context: &CallContext) -> Result<String, String> {
    let id = needed(arguments, "id")?;
    let message = needed(arguments, "message")?;
    let toolbox = &context.toolbox;
    if let Some(tree) = toolbox.session_tree() {
        let parent_id = toolbox
            .parent
            .as_ref()
            .map(|p| p.session_id.as_str())
            .unwrap_or_default();
        return tree.send(parent_id, id, message).await;
    }
    let (worker, resumed) = toolbox.tasks.message_agent(id, message, MAX_RUNNING)?;
    if resumed {
        tokio::spawn(drive(worker, toolbox.tasks.clone(), id.to_string()));
        Ok(format!(
            "Child session {id} is working again, with everything it did before. Its next report will arrive automatically."
        ))
    } else {
        Ok(format!(
            "Child session {id} is still working. It gets your message before its next step."
        ))
    }
}

/// `stop_session`: stop a running child session.
pub async fn stop(arguments: &Value, context: &CallContext) -> Result<String, String> {
    let id = needed(arguments, "id")?;
    let toolbox = &context.toolbox;
    if let Some(tree) = toolbox.session_tree() {
        let parent_id = toolbox
            .parent
            .as_ref()
            .map(|p| p.session_id.as_str())
            .unwrap_or_default();
        return tree.stop(parent_id, id).await;
    }
    toolbox
        .tasks
        .stop_agent(id)
        .map(|()| format!("Stopped child session {id}."))
}

/// `list_sessions`: describe the current session tree.
pub fn list(context: &CallContext) -> String {
    let toolbox = &context.toolbox;
    if let Some(tree) = toolbox.session_tree() {
        let session_id = toolbox
            .parent
            .as_ref()
            .map(|p| p.session_id.as_str())
            .unwrap_or_default();
        return tree.list(session_id);
    }
    toolbox.tasks.describe()
}

/// `update_session_meta`: rename the current session or a descendant.
pub async fn update_meta(arguments: &Value, context: &CallContext) -> Result<String, String> {
    let toolbox = &context.toolbox;
    let caller_id = toolbox
        .parent
        .as_ref()
        .map(|p| p.session_id.clone())
        .ok_or("this session cannot update session metadata")?;
    let target_id = arguments["id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| caller_id.clone());
    let title: String = arguments["title"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(120).collect())
        .ok_or("provide a non-empty `title` to update")?;
    let Some(tree) = toolbox.session_tree() else {
        return Err("session metadata is managed by the Iris daemon".into());
    };
    tree.update_meta(&caller_id, &target_id, title).await
}

/// `delete_session`: stop and delete a descendant session and its subtree.
pub async fn delete(arguments: &Value, context: &CallContext) -> Result<String, String> {
    let id = needed(arguments, "id")?;
    let toolbox = &context.toolbox;
    let caller_id = toolbox
        .parent
        .as_ref()
        .map(|p| p.session_id.clone())
        .ok_or("this session cannot delete child sessions")?;
    let Some(tree) = toolbox.session_tree() else {
        return Err("sessions are managed by the Iris daemon".into());
    };
    tree.delete(&caller_id, id).await
}

/// `reparent_session`: root-only tree reorganization without interrupting running sessions.
pub async fn reparent(arguments: &Value, context: &CallContext) -> Result<String, String> {
    let id = needed(arguments, "id")?;
    let new_parent_id = needed(arguments, "new_parent_id")?;
    let note = text(arguments, "note").map(str::to_string);
    let toolbox = &context.toolbox;
    let caller_id = toolbox
        .parent
        .as_ref()
        .map(|p| p.session_id.clone())
        .ok_or("this session cannot reparent sessions")?;
    let Some(tree) = toolbox.session_tree() else {
        return Err("sessions are managed by the Iris daemon".into());
    };
    tree.reparent(&caller_id, id, new_parent_id, note).await
}

fn passed_on(tasks: &Tasks, id: &str, event: Event) -> Event {
    tasks.agent_event(id, &event);
    event
}

fn drive(
    worker: Arc<Worker>,
    tasks: Arc<Tasks>,
    id: String,
) -> Pin<Box<dyn Future<Output = ()> + Send>> {
    Box::pin(async move {
        let mut guard = worker.agent.lock().await;
        let (agent, incoming) = &mut *guard;
        loop {
            let first = agent.session().next_id();
            let mut failure = None;
            agent.renew_replies();
            {
                let started = Instant::now();
                let mut steps = 0u64;
                let mut check_in = CheckIn::new(tasks.check_in(), 0);
                let mut deadline = tokio::time::Instant::now() + check_in.interval;
                let work = agent.run_until_settled();
                tokio::pin!(work);
                loop {
                    tokio::select! {
                        biased;
                        Some(event) = incoming.recv() => match passed_on(&tasks, &id, event) {
                            Event::ToolStart { name, summary, .. } => {
                                steps += 1;
                                tasks.agent_step(&id, format!("{name} {summary}"));
                            }
                            Event::Retry { reason, .. } => {
                                tasks.agent_step(&id, format!("retrying: {reason}"));
                            }
                            Event::Error { text } => failure = Some(text),
                            _ => {}
                        },
                        _ = &mut work => break,
                        _ = tokio::time::sleep_until(deadline) => {
                            check_in.fired(steps);
                            tasks.agent_still_running(&id, started.elapsed());
                            deadline = tokio::time::Instant::now() + check_in.interval;
                        }
                    }
                }
            }
            while let Ok(event) = incoming.try_recv() {
                tasks.agent_event(&id, &event);
                if let Event::Error { text } = event {
                    failure = Some(text);
                }
            }
            let report = agent
                .session()
                .stamped()
                .iter()
                .rev()
                .take_while(|stamped| stamped.id >= first)
                .find_map(|stamped| match &stamped.entry {
                    Entry::Assistant(reply) => Some(reply.text()),
                    _ => None,
                })
                .filter(|text| !text.trim().is_empty());
            if failure.is_none() && report.is_none() && !tasks.is_stopping(&id) {
                failure = Some("it ended without a report".to_string());
            }
            let mut note = String::new();
            if agent.reached_limit() {
                note.push_str(
                    "It reached its limit of replies, so its work and report may be partial.\n",
                );
            }
            if !worker.toolbox.processes.running().is_empty() {
                note.push_str("The commands it left running were stopped when it finished.\n");
            }
            worker.toolbox.processes.kill_all();
            if tasks.agent_ended(&id, failure.as_deref(), report.as_deref(), &note) {
                break;
            }
        }
    })
}
