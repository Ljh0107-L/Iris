//! One conversation inside the daemon: its live state, who is watching, and
//! the agent once something is asked of it.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::mpsc::{self, UnboundedSender};

use crate::agent::{Agent, AgentOptions, CompactError, Rewind};
use crate::ask::{Ask, AskKind};
use crate::control::Control;
use crate::event::Event;
use crate::goal;
use crate::journal::{FileRestore, Journal};
use crate::message::{Entry, Outgoing, UserKind};
use crate::store::{self, Session};
use crate::tasks::{Kind, TaskList};
use crate::tools::Toolbox;

use super::commands;
use super::hub::Hub;
use super::info::{self, Info};
use super::live::{Context, Live};

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct State {
    live: Live,
    /// Numbers every event, so a client knows where its snapshot ends.
    seq: u64,
}

/// How long after news arrives for an idle conversation its turn starts, so
/// that news arriving together is told together.
const WAKE_DELAY: Duration = Duration::from_millis(250);

pub struct Host {
    pub id: String,
    hub: Arc<Hub>,
    info: Mutex<Info>,
    state: Mutex<State>,
    pub control: Control,
    /// Held for as long as the agent is working.
    agent: tokio::sync::Mutex<Option<Agent>>,
    toolbox: Mutex<Option<Arc<Toolbox>>>,
    events: UnboundedSender<Event>,
}

impl Host {
    pub fn load(hub: Arc<Hub>, id: &str) -> Result<Arc<Host>, String> {
        let info = info::load(&hub.home, id).map_err(|e| format!("cannot open {id}: {e}"))?;
        let (_, history, context_tokens, spent) =
            store::read_history(&hub.home, id).map_err(|e| format!("cannot open {id}: {e}"))?;
        let (events, mut incoming) = mpsc::unbounded_channel::<Event>();
        let control = Control::default();
        // Nothing works on a goal across a restart until the user says so.
        let mut saved_goal = info.goal.clone();
        if let Some(goal) = saved_goal.as_mut()
            && goal.status == goal::Status::Active
        {
            goal.status = goal::Status::Paused;
            goal.note = "Iris was closed.".into();
        }
        control.restore_goal(saved_goal.clone());
        control.set_ultra(info.ultra);
        let mut live = Live::new(history);
        live.spent = spent;
        // A conversation opened again is as full as it was.
        if context_tokens > 0
            && let Ok(config) = hub.config()
            && let Ok((_, mut provider)) = config.provider(Some(&info.provider))
        {
            if !info.model.is_empty() {
                provider.select(&info.model);
            }
            live.context = Some(Context {
                input: context_tokens,
                output: 0,
                window: provider.context_window,
            });
        }
        live.goal = saved_goal;
        let host = Arc::new(Host {
            id: id.to_string(),
            hub,
            info: Mutex::new(info),
            state: Mutex::new(State { live, seq: 0 }),
            control: control.clone(),
            agent: tokio::sync::Mutex::new(None),
            toolbox: Mutex::new(None),
            events: events.clone(),
        });
        // Everything the agent says goes through one task, in order.
        let pump = Arc::downgrade(&host);
        tokio::spawn(async move {
            while let Some(event) = incoming.recv().await {
                let Some(host) = pump.upgrade() else { break };
                host.publish(event);
            }
        });
        let mut pending = control.watch_pending();
        let queue = (Arc::downgrade(&host), control.clone(), events.clone());
        tokio::spawn(async move {
            let (host, control, events) = queue;
            let mut goal = control.goal();
            while pending.changed().await.is_ok() {
                // News for a conversation at rest starts a turn.
                if control.wake_due()
                    && let Some(host) = host.upgrade()
                {
                    tokio::spawn(async move {
                        tokio::time::sleep(WAKE_DELAY).await;
                        host.run();
                    });
                }
                let (steers, followups) = control.pending();
                if events.send(Event::Queue { steers, followups }).is_err() {
                    break;
                }
                let current = control.goal();
                if current != goal {
                    goal = current;
                    if let Some(host) = host.upgrade()
                        && let Err(error) = host.update_info(|info| info.goal.clone_from(&goal))
                    {
                        eprintln!("irisd: cannot save session info: {error}");
                    }
                    let _ = events.send(Event::Goal { goal: goal.clone() });
                }
            }
        });
        let mut questions = control.gate().watch();
        let watching = Arc::downgrade(&host);
        tokio::spawn(async move {
            let mut known: Vec<String> = Vec::new();
            while questions.changed().await.is_ok() {
                let Some(host) = watching.upgrade() else {
                    break;
                };
                let asks = control.gate().pending();
                let ids: Vec<String> = asks.iter().map(|ask| ask.id.clone()).collect();
                if ids != known {
                    for ask in asks.iter().filter(|ask| !known.contains(&ask.id)) {
                        host.hub.broadcast(&json!({
                            "event": "attention",
                            "session": host.id,
                            "text": attention(ask),
                        }));
                    }
                    known = ids;
                    let _ = events.send(Event::Asks { asks });
                }
            }
        });
        Ok(host)
    }

    pub fn info(&self) -> Info {
        lock(&self.info).clone()
    }

    pub fn is_running(&self) -> bool {
        lock(&self.state).live.running
    }

    pub fn is_waiting(&self) -> bool {
        !self.control.gate().pending().is_empty()
    }

    fn is_waiting_for_tasks(&self) -> bool {
        lock(&self.toolbox)
            .as_ref()
            .is_some_and(|toolbox| toolbox.tasks.waiting())
    }

    /// How many commands are running, waited on or in the background.
    pub fn running_commands(&self) -> usize {
        lock(&self.toolbox)
            .as_ref()
            .map_or(0, |toolbox| toolbox.processes.running().len())
    }

    /// How many background tasks of a kind are running.
    pub fn running_tasks(&self, kind: Kind) -> usize {
        lock(&self.toolbox)
            .as_ref()
            .map_or(0, |toolbox| toolbox.tasks.running(kind))
    }

    /// One background task, with its output or its steps and report.
    pub fn task(&self, id: &str) -> Result<Value, String> {
        lock(&self.toolbox)
            .as_ref()
            .and_then(|toolbox| toolbox.tasks.detail(id))
            .map(|detail| json!(detail))
            .ok_or_else(|| "that task is no longer listed".into())
    }

    /// The stop button of one background task.
    pub async fn stop_task(&self, id: &str) -> Result<(), String> {
        let toolbox = lock(&self.toolbox).clone();
        toolbox
            .ok_or("that task is not running")?
            .tasks
            .stop_by_user(id)
            .await
    }

    /// Changes the stored info and tells every client the list changed.
    pub fn update_info(&self, change: impl FnOnce(&mut Info)) -> Result<(), String> {
        {
            let mut info = lock(&self.info);
            change(&mut info);
            info::save(&self.hub.home, &info).map_err(|e| e.to_string())?;
        }
        self.hub.sessions_changed();
        Ok(())
    }

    fn publish(&self, event: Event) {
        let mut list_changed = false;
        match &event {
            Event::Entry { entry } => {
                let result = {
                    let mut info = lock(&self.info);
                    info.updated = entry.at;
                    if info.title.is_empty()
                        && let Entry::User { text, kind, .. } = &entry.entry
                    {
                        let asked = match kind {
                            UserKind::Input => Some(text.as_str()),
                            // A conversation that starts with a goal is named after it.
                            UserKind::Goal => self.control.goal().is_some().then_some(
                                text.trim_start_matches("<goal>")
                                    .split("</goal>")
                                    .next()
                                    .unwrap_or_default(),
                            ),
                            _ => None,
                        };
                        if let Some(asked) = asked {
                            info.title = info::title_from(asked);
                            list_changed = true;
                        }
                    }
                    info::save(&self.hub.home, &info)
                };
                if let Err(error) = result {
                    eprintln!("irisd: cannot save session info: {error}");
                }
            }
            // The list marks conversations that are working or waiting.
            Event::TurnStart | Event::TurnEnd | Event::Asks { .. } => list_changed = true,
            _ => {}
        }
        {
            let mut state = lock(&self.state);
            state.live.apply(&event);
            state.seq += 1;
            let message = json!({
                "event": "session",
                "session": self.id,
                "seq": state.seq,
                "data": event,
            });
            // Sent under the lock, so a snapshot and the events after it can
            // neither miss nor repeat one another.
            self.hub.send_to_watchers(&self.id, &message);
        }
        // A conversation still waiting for background work is not finished.
        if matches!(event, Event::Idle)
            && !self.control.has_pending()
            && !self.control.wake_due()
            && !self.is_waiting_for_tasks()
        {
            self.hub
                .broadcast(&json!({"event": "finished", "session": self.id}));
        }
        if list_changed {
            self.hub.sessions_changed();
        }
    }

    /// Subscribes a client and replies with the state its events continue from.
    pub fn open(&self, client: u64, request: &Value) {
        let mut state = lock(&self.state);
        // These are passed on a moment after they change. Their events carry
        // the whole value, so reading them now cannot count anything twice.
        state.live.goal = self.control.goal();
        state.live.asks = self.control.gate().pending();
        self.hub.watch(client, &self.id);
        let result = json!({
            "info": self.info(),
            "seq": state.seq,
            "live": state.live,
        });
        self.hub
            .send_to(client, &json!({"id": request, "result": result}));
    }

    /// Creates the agent if there is none yet. Only possible while idle, which
    /// is the only time there is none.
    async fn ensure_agent(&self) -> Result<(), String> {
        if self.control.is_running() || lock(&self.toolbox).is_some() {
            return Ok(());
        }
        let mut slot = self.agent.lock().await;
        if slot.is_some() {
            return Ok(());
        }
        let info = self.info();
        if !info.cwd.is_dir() {
            return Err(format!(
                "the folder of this conversation, {}, is not there any more. Put it back, or start a new conversation in another folder.",
                info.cwd.display()
            ));
        }
        let target = self
            .hub
            .target(&info.provider, &info.model, &info.thinking, &info.speed)?;
        let session = Session::open(&self.hub.home, &self.id)
            .map_err(|e| format!("cannot resume this conversation: {e}"))?;
        let entries = session.stamped();
        let agent = Agent::new(
            session,
            AgentOptions {
                provider: target.provider,
                api_key: target.api_key,
                limits: target.limits,
                hidden_env: target.hidden_env,
            },
            self.control.clone(),
            self.events.clone(),
        )?;
        let config = self.hub.config()?;
        let agent = agent.with_mcp(config.mcp_servers.clone(), config.secret_env_names());
        // Opening the record may have closed calls a crash left pending.
        let known = lock(&self.state).live.entries.len();
        if entries.len() != known {
            let _ = self.events.send(Event::History { entries });
        }
        *lock(&self.toolbox) = Some(agent.toolbox());
        *slot = Some(agent);
        Ok(())
    }

    /// Applies a changed model or thinking level from the next request on.
    pub async fn retarget(&self) -> Result<(), String> {
        if lock(&self.toolbox).is_none() {
            return Ok(());
        }
        let info = self.info();
        let target = self
            .hub
            .target(&info.provider, &info.model, &info.thinking, &info.speed)?;
        self.control.set_target(target.provider, target.api_key);
        Ok(())
    }

    /// `queue` holds the message until the running turn ends; otherwise it
    /// steers, or starts a turn.
    pub async fn send(self: &Arc<Self>, message: Outgoing, queue: bool) -> Result<(), String> {
        if message.text.trim().is_empty() && message.images.is_empty() {
            return Err("the message is empty".into());
        }
        let cwd = self.info().cwd;
        if !cwd.is_dir() {
            return Err(format!(
                "the folder of this conversation, {}, is not there any more",
                cwd.display()
            ));
        }
        self.ensure_agent().await?;
        let mut message = message;
        if !message.shell {
            let cwd = self.info().cwd;
            if let Some(expanded) = commands::expand(&self.hub.home, &cwd, &message.text) {
                message.text = expanded;
            }
        }
        if queue {
            self.control.queue(message);
        } else {
            self.control.steer(message);
        }
        self.run();
        Ok(())
    }

    /// Replaces the message `entry`, and all that followed, with `text`.
    pub async fn edit(self: &Arc<Self>, entry: u64, text: String) -> Result<(), String> {
        if text.trim().is_empty() {
            return Err("the message is empty".into());
        }
        if self.control.is_running() {
            return Err("stop the current turn before editing a message".into());
        }
        self.ensure_agent().await?;
        {
            let mut slot = self.agent.lock().await;
            let agent = slot.as_mut().ok_or("this conversation is not ready")?;
            agent.rewind(
                entry,
                Rewind {
                    conversation: true,
                    files: false,
                },
            )?;
        }
        self.control.steer(text);
        self.run();
        Ok(())
    }

    /// Which files going back to before `entry` would restore.
    pub fn rewind_preview(&self, entry: u64) -> Result<Vec<FileRestore>, String> {
        Journal::new(self.hub.home.sessions().join(&self.id).join("changes")).preview(entry)
    }

    pub async fn rewind(&self, entry: u64, what: Rewind) -> Result<Vec<FileRestore>, String> {
        if self.control.is_running() {
            return Err("stop the current turn before going back".into());
        }
        self.ensure_agent().await?;
        let mut slot = self.agent.lock().await;
        let agent = slot.as_mut().ok_or("this conversation is not ready")?;
        agent.rewind(entry, what)
    }

    /// Sets, pauses, resumes or drops the goal.
    pub async fn goal(self: &Arc<Self>, action: &str, text: &str) -> Result<(), String> {
        match action {
            "set" => {
                if text.trim().is_empty() {
                    return Err("the goal is empty".into());
                }
                self.ensure_agent().await?;
                self.control.set_goal(text.trim());
                self.run();
            }
            "resume" => {
                self.ensure_agent().await?;
                if !self.control.resume_goal() {
                    return Err("there is no paused goal".into());
                }
                self.run();
            }
            "pause" => self.control.pause_goal("Paused by you."),
            "clear" => self.control.clear_goal(),
            other => return Err(format!("unknown goal action `{other}`")),
        }
        Ok(())
    }

    fn run(self: &Arc<Self>) {
        let host = self.clone();
        tokio::spawn(async move {
            let mut slot = host.agent.lock().await;
            if let Some(agent) = slot.as_mut()
                && (host.control.has_pending() || host.control.wake_due())
            {
                agent.run_pending().await;
            }
        });
    }

    pub async fn compact(self: &Arc<Self>) -> Result<(), String> {
        if self.control.is_running() {
            return Err("wait for the current turn to finish before compacting".into());
        }
        self.ensure_agent().await?;
        let host = self.clone();
        tokio::spawn(async move {
            let mut slot = host.agent.lock().await;
            if let Some(agent) = slot.as_mut() {
                if let Err(CompactError::Failed(reason)) = agent.compact_now().await {
                    let _ = host.events.send(Event::Error {
                        text: format!("Could not compact the conversation: {reason}"),
                    });
                }
                agent.run_pending().await;
            }
        });
        Ok(())
    }

    /// Ends the turn, drops queued messages and kills every command.
    pub fn shut_down(&self) {
        self.control.quit();
        if let Some(toolbox) = lock(&self.toolbox).as_ref() {
            toolbox.shut_down();
        }
    }

    /// Gives up the agent and the lock on the record. Only while idle.
    pub async fn unload(&self) -> Result<(), String> {
        if self.control.is_running() {
            return Err("this conversation is still working".into());
        }
        let mut slot = self.agent.lock().await;
        if let Some(toolbox) = lock(&self.toolbox).take() {
            toolbox.shut_down();
            self.control.forget_news();
            // Its background tasks went with it.
            let _ = self.events.send(Event::Tasks {
                list: TaskList::default(),
            });
        }
        *slot = None;
        Ok(())
    }
}

/// What a notification says while a question waits.
fn attention(ask: &Ask) -> String {
    match &ask.kind {
        AskKind::Question { questions } => questions
            .first()
            .map_or_else(String::new, |q| format!("Question: {}", q.question)),
    }
}
