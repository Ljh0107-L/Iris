//! One conversation inside the daemon: its live state, who is watching, and
//! the agent once something is asked of it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::mpsc::{self, UnboundedSender};

use crate::agent::{Agent, AgentOptions, CompactError, Rewind};
use crate::ask::{Ask, AskKind};
use crate::control::Control;
use crate::event::Event;
use crate::journal::{FileRestore, Journal};
use crate::message::{Entry, Outgoing, UserKind};
use crate::store::{self, Session};
use crate::tasks::TaskList;
use crate::tools::Toolbox;
pub(crate) use crate::util::lock;

use super::hub::{Hub, HubTree, Target};
use super::info::{self, Info};
use super::live::{self, Context, Live};

impl Target {
    fn scoped(mut self, info: &Info) -> Self {
        if let Some((provider, key)) = &info.cache_group
            && provider == &self.name
            && self.provider.protocol == crate::message::Protocol::OpenaiResponses
        {
            self.provider
                .extra_body
                .entry("prompt_cache_key".to_owned())
                .or_insert_with(|| json!(key));
        }
        self
    }
}

#[derive(Default)]
struct State {
    live: Live,
    /// Numbers every event, so a client knows where its snapshot ends.
    seq: u64,
    /// The last turn ended with an error: the lists mark it.
    failed: bool,
    /// Runtime resources survive history replacement (rewind/compaction).
    command_starts: u32,
    used_mcp: bool,
}

/// How long after news arrives for an idle conversation its turn starts, so
/// that news arriving together is told together.
const WAKE_DELAY: Duration = Duration::from_millis(250);
/// Minimum interval between routine `updated`-only `.info.json` writes.
const INFO_SAVE_INTERVAL: Duration = Duration::from_secs(30);

struct InfoSlot {
    info: Info,
    dirty: bool,
    last_saved: Option<Instant>,
}

#[derive(Serialize)]
struct SessionEventWire<'a> {
    event: &'static str,
    session: &'a str,
    seq: u64,
    data: &'a Event,
}

#[derive(Serialize)]
struct OpenReplyWire<'a> {
    id: &'a Value,
    result: OpenResultWire<'a>,
}

#[derive(Serialize)]
struct OpenResultWire<'a> {
    info: &'a Info,
    seq: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    live: Option<&'a Live>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unchanged: Option<bool>,
}

pub struct Host {
    pub id: String,
    hub: Arc<Hub>,
    info: Mutex<InfoSlot>,
    state: Mutex<State>,
    pub control: Control,
    /// Held for as long as the agent is working.
    agent: tokio::sync::Mutex<Option<Agent>>,
    toolbox: Mutex<Option<Arc<Toolbox>>>,
    events: UnboundedSender<Event>,
    incoming: Arc<Mutex<mpsc::UnboundedReceiver<Event>>>,
    last_use: Mutex<Instant>,
    /// A command that ended during restart may have unlisted, non-waking news.
    unlisted_news: AtomicBool,
}

impl Host {
    pub fn load(hub: Arc<Hub>, id: &str) -> Result<Arc<Host>, String> {
        let (meta, history, context_tokens, spent) =
            store::read_history(&hub.home, id).map_err(|e| format!("cannot open {id}: {e}"))?;
        let info =
            info::saved(&hub.home, id).unwrap_or_else(|| info::rebuild(&hub.home, meta, &history));
        let (events, incoming) = mpsc::unbounded_channel::<Event>();
        let incoming = Arc::new(Mutex::new(incoming));
        let control = Control::default();
        // Messages from other sessions left unread when Iris last quit are
        // read with the next turn: they start none by themselves now.
        for message in crate::inbox::waiting(&hub.home.sessions().join(id)) {
            control.notify(crate::control::TaskNotice {
                wake: false,
                ..message
            });
        }
        let mut live = Live::new(history);
        live.spent = spent;
        // A conversation opened again is as full as it was.
        if context_tokens > 0
            && let Ok(config) = hub.config()
            && let Ok((_, provider)) = config.provider_for(Some(&info.provider), Some(&info.model))
        {
            live.context = Some(Context {
                input: context_tokens,
                output: 0,
                window: provider.context_window,
            });
        }
        let host = Arc::new(Host {
            id: id.to_string(),
            info: Mutex::new(InfoSlot {
                info,
                dirty: false,
                last_saved: None,
            }),
            state: Mutex::new(State {
                live,
                seq: hub.next_snapshot_seq(),
                ..State::default()
            }),
            hub,
            control,
            agent: tokio::sync::Mutex::new(None),
            toolbox: Mutex::new(None),
            events,
            incoming: incoming.clone(),
            last_use: Mutex::new(Instant::now()),
            unlisted_news: AtomicBool::new(false),
        });
        // Claim the host before releasing the queue lock. An event is always
        // either visible to the idle sweep or owned by a strong host reference.
        let pump = Arc::downgrade(&host);
        tokio::spawn(async move {
            while let Some((host, event)) = std::future::poll_fn(|cx| {
                lock(&incoming)
                    .poll_recv(cx)
                    .map(|event| Some((pump.upgrade()?, event?)))
            })
            .await
            {
                host.publish(event);
            }
        });
        // Watchers must not own Control: it holds the senders they wait on.
        let mut pending = host.control.watch_pending();
        let queue = Arc::downgrade(&host);
        tokio::spawn(async move {
            while pending.changed().await.is_ok() {
                let Some(host) = queue.upgrade() else { break };
                let control = &host.control;
                // News for a conversation at rest starts a turn.
                if control.wake_due() {
                    host.schedule_wake();
                } else if control.take_exhausted_alert() {
                    let msg = format!(
                        "Iris paused automatic wake-ups after {} turns within {}s to prevent a runaway loop. Send a message to continue.",
                        crate::control::MAX_WAKES,
                        crate::control::WAKE_WINDOW.as_secs()
                    );
                    let _ = host.events.send(Event::Notice { text: msg.clone() });
                    host.hub.broadcast(&json!({
                        "event": "attention",
                        "session": host.id,
                        "text": msg,
                    }));
                }
                let (steers, followups) = control.pending();
                let _ = host.events.send(Event::Queue { steers, followups });
            }
        });
        let mut questions = host.control.gate().watch();
        let watching = Arc::downgrade(&host);
        tokio::spawn(async move {
            let mut known: Vec<String> = Vec::new();
            while questions.changed().await.is_ok() {
                let Some(host) = watching.upgrade() else {
                    break;
                };
                let asks = host.control.gate().pending();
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
                    let _ = host.events.send(Event::Asks { asks });
                }
            }
        });
        Ok(host)
    }

    pub(super) fn touch(&self) {
        *lock(&self.last_use) = Instant::now();
    }

    pub(super) fn last_use(&self) -> Instant {
        *lock(&self.last_use)
    }

    /// Only discard what loading the record can reconstruct. In particular,
    /// task details, notices, failures and a user's stop are not in history.
    /// Called without either the registry or client lock.
    pub(super) fn reclaimable(&self) -> bool {
        let Ok(agent) = self.agent.try_lock() else {
            return false;
        };
        if self.control.is_running()
            || self.control.has_pending()
            || self.control.is_held()
            || self.control.wake_due()
            || self.control.wakes_exhausted()
            || self.unlisted_news.load(Ordering::Relaxed)
            || self.is_waiting()
            || self.hub.terminals.has_session(&self.id)
            || !lock(&self.incoming).is_empty()
        {
            return false;
        }
        let state = lock(&self.state);
        let live = &state.live;
        if state.failed
            || state.used_mcp
            || live.running
            || live.compacting
            || live.retry.is_some()
            || live.reply.is_some()
            || !live.tools.is_empty()
            || !live.notes.is_empty()
            || !live.asks.is_empty()
            || !live.queue.steers.is_empty()
            || !live.queue.followups.is_empty()
            || live.tasks != TaskList::default()
        {
            return false;
        }
        let starts = state.command_starts;
        drop(state);
        if let Some(toolbox) = lock(&self.toolbox).as_ref() {
            if agent.is_none()
                || Arc::strong_count(toolbox) != 2 // Agent and Host only
                || Arc::strong_count(&toolbox.tasks) != 1
                || !toolbox.processes.running().is_empty()
                || toolbox.tasks.list() != TaskList::default()
                || !lock(&toolbox.spending).is_empty()
            {
                return false;
            }
            // Processes::drop kills whole groups, even for exited leaders.
            // Each shell/exec starts at most one process; skipped IDs (old
            // logs, failed spawns) mean we cannot account for every group.
            for id in 1..=starts {
                let Some(process) = toolbox.processes.get(id) else {
                    return false;
                };
                if process.group <= 0
                    || unsafe { libc::killpg(process.group, 0) } == 0
                    || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
                {
                    return false;
                }
            }
        }
        drop(agent);
        // Restored session messages deliberately have wake=false. Even a
        // failed inbox lookup must not be mistaken for an empty inbox.
        let dir = self.hub.home.sessions();
        if !matches!(
            dir.join(&self.id).join("inbox.jsonl").try_exists(),
            Ok(false)
        ) || !dir.join(format!("{}.jsonl", self.id)).is_file()
        {
            return false;
        }
        let slot = lock(&self.info);
        !slot.dirty && info::saved(&self.hub.home, &self.id).as_ref() == Some(&slot.info)
    }

    pub fn info(&self) -> Info {
        lock(&self.info).info.clone()
    }

    /// Writes the info as it is now. Under its lock, so that of two saves the
    /// later one is the one that stays, on disk and in the hub's list.
    fn save_info(&self, slot: &mut InfoSlot) -> Result<(), String> {
        slot.dirty = true;
        self.hub.persist(&slot.info)?;
        slot.dirty = false;
        slot.last_saved = Some(Instant::now());
        Ok(())
    }

    fn flush_info(&self) {
        let mut slot = lock(&self.info);
        if slot.dirty
            && let Err(error) = self.save_info(&mut slot)
        {
            eprintln!("irisd: cannot save session info: {error}");
        }
    }

    pub fn is_running(&self) -> bool {
        lock(&self.state).live.running
    }

    pub fn is_waiting(&self) -> bool {
        !self.control.gate().pending().is_empty()
    }

    pub fn is_failed(&self) -> bool {
        lock(&self.state).failed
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
            let mut slot = lock(&self.info);
            change(&mut slot.info);
            self.save_info(&mut slot)?;
        }
        self.hub.sessions_changed();
        Ok(())
    }

    /// Marks it archived or not. The caller tells the clients, once for a whole tree.
    pub fn set_archived(&self, archived: bool) -> Result<(), String> {
        let mut slot = lock(&self.info);
        slot.info.archived = archived;
        self.save_info(&mut slot)
    }

    pub(super) fn rename(&self, title: &str) -> Result<(), String> {
        self.update_info(|info| {
            info.title = title.chars().take(120).collect();
            info.renamed = true;
        })
    }

    fn publish(&self, event: Event) {
        let mut list_changed = false;
        match &event {
            Event::Entry { entry } => {
                let mut slot = lock(&self.info);
                slot.info.updated = entry.at;
                if slot.info.title.is_empty()
                    && let Entry::User {
                        text,
                        kind: UserKind::Input,
                        ..
                    } = &entry.entry
                {
                    slot.info.title = info::title_from(text);
                    list_changed = true;
                }
                let due = list_changed
                    || slot
                        .last_saved
                        .is_none_or(|at| at.elapsed() >= INFO_SAVE_INTERVAL);
                if !due {
                    slot.dirty = true;
                } else if let Err(error) = self.save_info(&mut slot) {
                    eprintln!("irisd: cannot save session info: {error}");
                }
            }
            // The list marks conversations that are working or waiting.
            Event::Error { .. } | Event::TurnEnd => {
                self.flush_info();
                list_changed = true;
            }
            Event::TurnStart | Event::Asks { .. } => list_changed = true,
            _ => {}
        }
        let idle = matches!(event, Event::Idle);
        let event = live::event_for_wire(event);
        {
            let mut state = lock(&self.state);
            match event {
                Event::TurnStart => state.failed = false,
                Event::Error { .. } => state.failed = true,
                Event::ToolStart { ref name, .. } if name == "shell" || name == "exec_command" => {
                    state.command_starts += 1;
                }
                Event::ToolStart { ref name, .. } if name.starts_with("mcp__") => {
                    state.used_mcp = true;
                }
                _ => {}
            }
            state.seq += 1;
            self.hub.observe_seq(state.seq);
            // Sent under the lock, so a snapshot and the events after it can
            // neither miss nor repeat one another. Skip serialization entirely
            // when no client is watching this session.
            let text = if self.hub.has_watchers(&self.id) {
                serde_json::to_string(&SessionEventWire {
                    event: "session",
                    session: &self.id,
                    seq: state.seq,
                    data: &event,
                })
                .ok()
            } else {
                None
            };
            state.live.apply_wire(event);
            if let Some(text) = text {
                self.hub.send_raw_to_watchers(&self.id, text);
            }
        }
        // A conversation still waiting for background work is not finished yet.
        if idle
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
        self.touch();
    }

    /// Subscribes a client and replies with the state its events continue from.
    /// When `since_seq` matches the current `seq`, sends a tiny `unchanged` ack
    /// instead of re-serializing the full transcript.
    pub fn open(&self, client: u64, request: &Value, since_seq: Option<u64>, epoch: Option<u64>) {
        let info = self.info();
        let mut state = lock(&self.state);
        state.live.asks = self.control.gate().pending();
        let subscribed = match epoch {
            Some(ep) => self.hub.watch_if_epoch(client, &self.id, ep),
            None => {
                self.hub.watch(client, &self.id);
                true
            }
        };
        let unchanged = !subscribed || since_seq.is_some_and(|s| s > 0 && s == state.seq);
        let wire = OpenReplyWire {
            id: request,
            result: OpenResultWire {
                info: &info,
                seq: state.seq,
                live: (!unchanged).then_some(&state.live),
                unchanged: unchanged.then_some(true),
            },
        };
        if let Ok(text) = serde_json::to_string(&wire) {
            self.hub.send_raw_to(client, text);
        }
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
        let config = self.hub.config()?;
        let target = self
            .hub
            .target_from(
                &config,
                &info.provider,
                &info.model,
                &info.thinking,
                &info.speed,
            )?
            .scoped(&info);
        let session = Session::open(&self.hub.home, &self.id)
            .map_err(|e| format!("cannot resume this conversation: {e}"))?;
        let role = if info.parent_id.is_some() {
            crate::tools::Role::Child
        } else {
            crate::tools::Role::Root
        };
        // Opening the record may have closed calls a crash left pending.
        let known = lock(&self.state).live.entries.len();
        let recovered = (session.history().len() != known).then(|| session.stamped());
        let agent = Agent::with_role(
            session,
            AgentOptions {
                provider: target.provider,
                api_key: target.api_key,
                limits: target.limits,
                hidden_env: target.hidden_env.clone(),
            },
            self.control.clone(),
            self.events.clone(),
            role,
        )?;
        let agent = agent.with_mcp(config.mcp_servers, target.hidden_env);
        let toolbox = agent.toolbox();
        toolbox.set_session_tree(Arc::new(HubTree(self.hub.clone())));
        toolbox.set_cron_service(Arc::new(super::cron::HubCron(self.hub.clone())));
        if let Some(entries) = recovered {
            let _ = self.events.send(Event::History { entries });
        }
        *lock(&self.toolbox) = Some(toolbox);
        *slot = Some(agent);
        Ok(())
    }

    /// Queue the saved settings at the next request boundary, never interrupt a stream.
    pub(super) fn refresh_provider(
        &self,
        name: &str,
        config: &crate::config::Config,
    ) -> Result<(), String> {
        let slot = lock(&self.info);
        let info = &slot.info;
        if info.provider != name {
            return Ok(());
        }
        // Cold sessions load the latest config themselves. A first send may already
        // be building its agent with the old config, before it publishes the toolbox.
        if lock(&self.toolbox).is_none() && self.agent.try_lock().is_ok() {
            return Ok(());
        }
        let target = self
            .hub
            .target_from(config, name, &info.model, &info.thinking, &info.speed)?
            .scoped(info);
        self.control.set_target(target.provider, target.api_key);
        Ok(())
    }

    /// Persist and activate the same resolved model without looking its key up twice.
    pub(super) fn update_target(
        &self,
        target: Target,
        thinking: &str,
        speed: &str,
    ) -> Result<(), String> {
        let mut slot = lock(&self.info);
        let target = target.scoped(&slot.info);
        slot.info.provider = target.name;
        slot.info.model.clone_from(&target.provider.model);
        slot.info.thinking = thinking.into();
        slot.info.speed = speed.into();
        self.save_info(&mut slot)?;
        if lock(&self.toolbox).is_some() {
            self.control.set_target(target.provider, target.api_key);
        }
        self.hub.sessions_changed();
        Ok(())
    }

    /// Gives the conversation a message to work on: the user's, or one Iris
    /// writes (a child's first task, a schedule firing, a restart after an update).
    pub async fn send(self: &Arc<Self>, message: Outgoing, queue: bool) -> Result<(), String> {
        if message.text.trim().is_empty() && message.images.is_empty() {
            return Err("the message is empty".into());
        }
        let info = self.info();
        if info.archived {
            return Err("this conversation is archived: unarchive it in Settings first".into());
        }
        let cwd = info.cwd;
        if !cwd.is_dir() {
            return Err(format!(
                "the folder of this conversation, {}, is not there any more",
                cwd.display()
            ));
        }
        self.ensure_agent().await?;
        if queue {
            self.control.queue(message);
        } else {
            self.control.steer(message);
        }
        self.run();
        Ok(())
    }

    /// Replaces the message `entry`, and all that followed, with `message`.
    pub async fn edit(self: &Arc<Self>, entry: u64, message: Outgoing) -> Result<(), String> {
        if message.text.trim().is_empty() {
            return Err("the message is empty".into());
        }
        if self.control.is_running() {
            return Err("stop the current turn before editing a message".into());
        }
        self.rewind_idle(
            entry,
            Rewind {
                conversation: true,
                files: false,
            },
        )
        .await?;
        self.control.steer(message);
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
        self.rewind_idle(entry, what).await
    }

    async fn rewind_idle(&self, entry: u64, what: Rewind) -> Result<Vec<FileRestore>, String> {
        self.ensure_agent().await?;
        let mut slot = self.agent.lock().await;
        let agent = slot.as_mut().ok_or("this conversation is not ready")?;
        agent.rewind(entry, what)
    }

    /// Wakes an idle session after a short batching delay, loading its agent if
    /// needed (e.g. a message from another session after the daemon restarted).
    pub fn schedule_wake(self: &Arc<Self>) {
        let host = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(WAKE_DELAY).await;
            if !host.control.wake_due() && !host.control.has_pending() {
                return;
            }
            if let Err(error) = host.ensure_agent().await {
                let _ = host.events.send(Event::Error { text: error });
                return;
            }
            host.run();
        });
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
        self.flush_info();
        self.control.quit();
        if let Some(toolbox) = lock(&self.toolbox).as_ref() {
            toolbox.shut_down();
        }
    }

    /// Snapshot of running detachable background commands on this session.
    pub fn preserved_tasks(&self) -> Vec<crate::tasks::PreservedTask> {
        lock(&self.toolbox)
            .as_ref()
            .map(|toolbox| toolbox.tasks.snapshot_preserved(&self.id))
            .unwrap_or_default()
    }

    /// Update restart shutdown: stops the running turn without killing
    /// detachable background commands.
    pub fn shut_down_preserving_tasks(&self) {
        self.flush_info();
        self.control.quit();
        if let Some(toolbox) = lock(&self.toolbox).as_ref() {
            toolbox.shut_down_preserving_tasks();
        }
    }

    /// Re-adopts background commands persisted across an irisd update restart,
    /// or reports those that finished during the restart window.
    pub async fn adopt_tasks(
        self: &Arc<Self>,
        tasks: Vec<crate::tasks::PreservedTask>,
    ) -> Result<(), String> {
        if tasks.is_empty() {
            return Ok(());
        }
        self.ensure_agent().await?;
        let Some(toolbox) = lock(&self.toolbox).clone() else {
            return Ok(());
        };
        for saved in tasks {
            if crate::tools::process::is_process_alive(saved.pid, saved.start_time) {
                let proc = toolbox
                    .processes
                    .adopt(crate::tools::process::AdoptedProcess {
                        id: saved.id,
                        pid: saved.pid,
                        pgid: saved.pgid,
                        start_time: saved.start_time,
                        command: saved.command.clone(),
                        cwd: saved.cwd.clone(),
                        log: saved.log_path.clone(),
                        started_at_ms: saved.started_at,
                        read_offset: saved.read_offset,
                    });
                toolbox.tasks.adopt_command(proc, &saved);
            } else {
                if saved.users {
                    self.unlisted_news.store(true, Ordering::Relaxed);
                }
                toolbox.tasks.record_ended_during_restart(&saved);
            }
        }
        Ok(())
    }

    /// Archiving and deletion give a stopped turn the same grace period.
    pub(super) async fn unload_after_shutdown(&self) -> Result<(), String> {
        for _ in 0..200 {
            if !self.control.is_running() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        self.unload().await
    }

    /// Gives up the agent and the lock on the record. Only while idle.
    pub async fn unload(&self) -> Result<(), String> {
        self.flush_info();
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::Home;
    use crate::store::NewSession;

    fn record(hub: &Hub) -> String {
        let mut session = Session::create(
            &hub.home,
            NewSession {
                cwd: Some(hub.home.root().into()),
                tools: Vec::new(),
            },
        )
        .unwrap();
        session
            .append(Entry::User {
                kind: UserKind::Delegated,
                text: "child task".into(),
                batch: 0,
                images: vec![],
            })
            .unwrap();
        session.id().to_string()
    }

    #[tokio::test]
    async fn idle_child_releases_agent_and_reloads_history_without_seq_aba() {
        let dir = tempfile::tempdir().unwrap();
        let hub = Hub::new(Home::new(dir.path()));
        let id = record(&hub);
        std::fs::write(
            hub.home.config_file(),
            r#"
            [providers.fake]
            protocol = "anthropic"
            base_url = "http://localhost"
            model = "test"
            api_key = "unused"
        "#,
        )
        .unwrap();
        let host = hub.host(&id).unwrap();
        host.update_info(|info| {
            info.provider = "fake".into();
            info.parent_id = Some("parent".into());
        })
        .unwrap();
        host.ensure_agent().await.unwrap();
        host.publish(Event::TurnStart);
        host.publish(Event::TurnEnd);
        host.publish(Event::Idle);
        let seq = lock(&host.state).seq;
        let pending = host.control.watch_pending();
        let old = Arc::downgrade(&host);
        drop(host);
        hub.reclaim_idle(Instant::now() + Duration::from_secs(600));
        assert!(old.upgrade().is_none());
        assert!(pending.has_changed().is_err());
        drop(Session::open(&hub.home, &id).unwrap());
        let (out, mut replies) = mpsc::unbounded_channel();
        hub.connect(1, out);
        let host = hub.host(&id).unwrap();
        host.open(1, &json!(1), Some(seq), None);
        let snapshot: Value = serde_json::from_str(&replies.try_recv().unwrap()).unwrap();
        let result = &snapshot["result"];
        assert_eq!(result["info"]["parent_id"], "parent");
        assert_eq!(result["live"]["entries"][0]["entry"]["text"], "child task");
        let fresh = result["seq"].as_u64().unwrap();
        assert!(fresh > seq);
        host.publish(Event::TurnStart);
        let event: Value = serde_json::from_str(&replies.try_recv().unwrap()).unwrap();
        assert_eq!(event["seq"], fresh + 1);
    }

    #[tokio::test]
    async fn idle_sweep_skips_pending_work_news_and_unsaved_state() {
        let dir = tempfile::tempdir().unwrap();
        let hub = Hub::new(Home::new(dir.path()));
        let make = || hub.host(&record(&hub)).unwrap();
        let queued = make();
        queued.control.queue(Outgoing::cron("queued".into()));
        let waiting = make();
        let _question = waiting
            .control
            .gate()
            .ask("q", AskKind::Question { questions: vec![] });
        let running = make();
        running.control.begin_turn();
        let waking = make();
        waking.control.message(crate::control::TaskNotice {
            wake: true,
            ..Default::default()
        });
        let id = record(&hub);
        crate::inbox::keep(
            &hub.home.sessions().join(&id),
            &crate::control::TaskNotice {
                task: "message:unread".into(),
                wake: true,
                ..Default::default()
            },
        )
        .unwrap();
        let restored = hub.host(&id).unwrap();
        assert!(!restored.control.wake_due());
        let dirty = make();
        lock(&dirty.info).dirty = true;
        let failed = make();
        failed.publish(Event::Error {
            text: "not persisted".into(),
        });
        let tasks = make();
        lock(&tasks.state).live.tasks.finished = 1;
        let inflight = make();
        inflight.events.send(Event::Idle).unwrap();
        let hosts = [
            queued, waiting, running, waking, restored, dirty, failed, tasks, inflight,
        ];
        let count = hosts.len();
        drop(hosts);
        hub.reclaim_idle(Instant::now() + Duration::from_secs(600));
        assert_eq!(hub.loaded_hosts().len(), count);
    }

    #[tokio::test]
    async fn archiving_releases_queue_and_question_watchers() {
        let dir = tempfile::tempdir().unwrap();
        let hub = Hub::new(Home::new(dir.path()));
        let session = Session::create(
            &hub.home,
            NewSession {
                cwd: Some(dir.path().to_owned()),
                tools: Vec::new(),
            },
        )
        .unwrap();
        let id = session.id().to_owned();
        drop(session);
        let host = hub.host(&id).unwrap();
        let pending = host.control.watch_pending();
        let questions = host.control.gate().watch();
        drop(host);
        hub.archive_tree(&id, true).await.unwrap();
        assert!(hub.loaded(&id).is_none());
        assert!(
            pending.has_changed().is_err(),
            "queue sender survived archive"
        );
        assert!(
            questions.has_changed().is_err(),
            "question sender survived archive"
        );
    }
}
