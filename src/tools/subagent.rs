//! Subagents: second agents with histories of their own, each doing one task
//! in the background and reporting back. They share the working directory,
//! the MCP servers and the record of file changes.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Instant;

use serde_json::Value;
use tokio::sync::mpsc::{self, UnboundedReceiver};

use crate::agent::{Agent, AgentOptions};
use crate::agent_types::{self, AgentType, FORK, GENERAL};
use crate::config::{Limits, Provider};
use crate::control::Control;
use crate::event::Event;
use crate::message::{Entry, Outgoing};
use crate::provider::ToolSpec;
use crate::store::{Session, SubagentSession};
use crate::tasks::{AgentRecord, CheckIn, Tasks};
use crate::thinking;

use super::{CallContext, NOT_FOR_SUBAGENTS, Toolbox};

/// How many may run at once, normally and with Ultra on.
const MAX_RUNNING: usize = 5;
const MAX_RUNNING_ULTRA: usize = 16;

/// Request fields a thinking level sets.
const THINKING_FIELDS: [&str; 5] = [
    "thinking",
    "output_config",
    "reasoning",
    "reasoning_effort",
    "generationConfig",
];

/// What a subagent inherits from the conversation that starts it.
#[derive(Clone)]
pub struct Parent {
    pub session_id: String,
    /// The conversation's own folder; subagent records go under it.
    pub dir: PathBuf,
    pub system: String,
    pub tools: Vec<ToolSpec>,
    pub no_folder: bool,
    pub instructions: String,
    pub limits: Limits,
    pub hidden_env: Vec<String>,
}

const ROLE: &str = "\n# You are a subagent\n\nAnother agent gave you the task in the first message. Do only that task. You cannot ask the user questions, and the user does not read your replies. Your final reply goes back to that agent as your report, so make it complete: what you found or changed, how you checked it, and what you could not do.\n\nEvery shell command starts in the working directory and a `cd` does not carry to the next call: use absolute paths. In your report, give absolute paths for files you touched and keep code snippets to the lines that matter.\n";

/// What a fork is told. Its system prompt and tools stay the original's, so
/// the service can reuse what it has cached.
fn fork_task(prompt: &str) -> String {
    format!(
        "[You are now a fork: a copy of the agent in this conversation, running in the background to do one task. The original carries on separately. Do only the task below. Do not start subagents, ask the user questions, or change the task list or the goal. Your final reply goes back to the original as your report; the user does not read it.]\n\n<task>\n{prompt}\n</task>"
    )
}

/// One subagent, kept while its conversation is open so that it can be sent
/// more to do.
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

fn limit(toolbox: &Toolbox, control: &Control) -> usize {
    if control.ultra() || toolbox.boosted() {
        MAX_RUNNING_ULTRA
    } else {
        MAX_RUNNING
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

/// The conversation's model, or another one of the same service.
fn model_for(
    mut provider: Provider,
    asked: Option<&str>,
    kind: &AgentType,
) -> Result<(Provider, Option<String>), String> {
    let mut note = None;
    // The speed goes with the conversation, if the other model has it too.
    let field = thinking::speed_field(provider.protocol);
    let speed = provider
        .extra_body
        .get(field)
        .and_then(Value::as_str)
        .filter(|speed| thinking::SPEEDS.contains(speed))
        .map(str::to_string);
    let before = provider.model.clone();
    match (asked, &kind.model) {
        (Some(model), _) if model != provider.model => {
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
        (None, Some(model)) if *model != provider.model => {
            if provider.listed(model).is_some() {
                provider.select(model);
            } else {
                note = Some(format!(
                    " Its type asks for the model `{model}`, which this service does not list, so it uses {}.",
                    provider.model
                ));
            }
        }
        _ => {}
    }
    if let Some(speed) = speed
        && provider.model != before
    {
        provider.extra_body.remove(field);
        thinking::apply_speed(&mut provider, &speed);
    }
    if let Some(level) = &kind.thinking {
        for field in THINKING_FIELDS {
            provider.extra_body.remove(field);
        }
        thinking::apply(&mut provider, level);
    }
    Ok((provider, note))
}

/// `spawn_agent`.
pub fn spawn(arguments: &Value, context: &CallContext) -> Result<String, String> {
    let description = needed(arguments, "description")?;
    let prompt = needed(arguments, "prompt")?;
    let toolbox = &context.toolbox;
    let parent = toolbox
        .parent
        .clone()
        .ok_or("a subagent cannot start another")?;
    let name = text(arguments, "type").unwrap_or(GENERAL);
    let kind = agent_types::builtin(name)
        .or_else(|| {
            toolbox
                .agent_types
                .iter()
                .find(|kind| kind.name == name)
                .cloned()
        })
        .ok_or_else(|| format!("there is no subagent type `{name}`"))?;
    let limit = limit(toolbox, &context.control);
    let running = toolbox.tasks.running(crate::tasks::Kind::Agent);
    if running >= limit {
        return Err(format!(
            "{running} subagents are already running, which is the most at once: wait for one to report"
        ));
    }
    let fork = kind.name == FORK;
    let asked = text(arguments, "model");
    let (provider, api_key) = toolbox.model();
    if fork && asked.is_some_and(|model| model != provider.model) {
        return Err("a fork uses the same model as the conversation".into());
    }
    let (provider, note) = model_for(provider, asked, &kind)?;

    let (system, tools, instructions, history) = if fork {
        let (history, instructions) = toolbox.sent();
        (
            parent.system.clone(),
            parent.tools.clone(),
            instructions,
            history,
        )
    } else {
        let mut system = format!("{}{ROLE}", parent.system);
        if !kind.role.is_empty() {
            system.push_str(&format!("\n{}\n", kind.role));
        }
        let tools = parent
            .tools
            .iter()
            .filter(|tool| !NOT_FOR_SUBAGENTS.contains(&tool.name.as_str()))
            .filter(|tool| kind.allows(&tool.name))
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
    .map_err(|error| format!("could not start the subagent: {error}"))?;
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
        description.to_string(),
    )?;
    agent.limit_replies(kind.max_replies);
    let first = if fork {
        // Reads of the same cached prefix go to the same place.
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
        description,
        &kind.name,
        AgentRecord {
            worker: worker.clone(),
            prompt: prompt.to_string(),
            steps: Default::default(),
            report: None,
        },
    );
    tokio::spawn(drive(worker, toolbox.tasks.clone(), id.clone()));
    Ok(format!(
        "Started subagent {id}. It works in the background. Its report will reach you as task news, in a new turn if you have ended yours. Do not wait for it with commands, and do not guess what it will find: carry on with work that does not depend on it, or end your turn.{}",
        note.unwrap_or_default()
    ))
}

/// `send_agent`: more for a subagent to do, whether or not it has reported.
pub fn send(arguments: &Value, context: &CallContext) -> Result<String, String> {
    let id = needed(arguments, "id")?;
    let message = needed(arguments, "message")?;
    let toolbox = &context.toolbox;
    let limit = limit(toolbox, &context.control);
    let (worker, resumed) = toolbox.tasks.message_agent(id, message, limit)?;
    if resumed {
        tokio::spawn(drive(worker, toolbox.tasks.clone(), id.to_string()));
        Ok(format!(
            "Subagent {id} is working again, with everything it did before. Its next report will reach you as task news."
        ))
    } else {
        Ok(format!(
            "Subagent {id} is still working. It gets your message before its next step."
        ))
    }
}

/// Hands an event of a subagent's conversation on before it is looked at.
fn passed_on(tasks: &Tasks, id: &str, event: Event) -> Event {
    tasks.agent_event(id, &event);
    event
}

// Boxed, because an agent runs tools and a tool starts an agent.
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
            // Commands a subagent left running end with it.
            worker.toolbox.processes.kill_all();
            if tasks.agent_ended(&id, failure.as_deref(), report.as_deref(), &note) {
                break;
            }
        }
    })
}
