//! The loop: ask the model, run its tools, and ask again, while two signals
//! (steer and stop) can arrive at any moment.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::mpsc::UnboundedSender;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;

use crate::compact::{self, StillInEffect};
use crate::config::{Limits, McpServer, Provider};
use crate::control::Control;
use crate::event::Event;
use crate::journal::{FileRestore, Journal};
use crate::mcp;
use crate::message::{
    Assistant, Block, Entry, Image, Metrics, Outgoing, Protocol, StopReason, ToolCall, UserKind,
};
use crate::provider::{
    self, HttpRequest, Keep, Parser, RequestContext, Update, Usage, has_substance,
};
use crate::retry::{self, ErrorKind, ProviderError};
use crate::store::Session;
use crate::tasks::{self, Tasks};
use crate::tools::{self, CallContext, ToolOutput, Toolbox, subagent};
use crate::transport;

pub const INTERRUPTED_NOTE: &str = "[The user interrupted the previous turn on purpose. A command you were waiting for was NOT stopped: it carries on in the background. Other calls that were under way may have run only partly. Do not take the interrupted work up again unless the user asks.]";
const LAST_REPLY_NOTE: &str = "[This is the last reply you may make. Do not call tools: they will not run. Report what you have found or done and what is left.]";
const OUT_OF_REPLIES: &str = "Not run: the limit of replies has been reached.";
const CUT_OFF_NOTE: &str = "[Your reply was cut off by the output limit. Continue from where it stopped. If you were writing a tool call, split the work into smaller calls.]";

const MAX_CUT_OFF_CONTINUATIONS: u32 = 3;
const MAX_PAUSE_CONTINUATIONS: u32 = 10;
/// Consecutive failed automatic compactions before the breaker pauses them
/// for the session (a manual /compact still works and resets the counter).
const MAX_CONSECUTIVE_COMPACT_FAILURES: u32 = 3;

/// The output limit is not lowered past this to make a request fit.
const MIN_OUTPUT_TOKENS: u64 = 1024;
/// How long a Chat Completions stream may take to send usage after finishing.
const TRAILING_USAGE_WAIT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Signal {
    Steer,
    Stop,
}

enum SampleEnd {
    Complete,
    Cut(Signal),
    Failed(ProviderError),
}

struct Sample {
    end: SampleEnd,
    parser: Box<dyn Parser>,
    metrics: Option<Metrics>,
}

#[derive(Debug, PartialEq, Eq)]
enum TurnEnd {
    Completed,
    Stopped,
}

#[derive(Debug, PartialEq, Eq)]
pub enum CompactError {
    Stopped,
    Failed(String),
}

pub struct AgentOptions {
    pub provider: Provider,
    pub api_key: Option<String>,
    pub limits: Limits,
    /// Environment variables commands must not see.
    pub hidden_env: Vec<String>,
}

pub struct Agent {
    session: Session,
    provider: Provider,
    api_key: Option<String>,
    limits: Limits,
    client: reqwest::Client,
    control: Control,
    toolbox: Arc<Toolbox>,
    events: UnboundedSender<Event>,
    /// Set for a subagent: how it is named when it asks the user something.
    from: Option<String>,
    /// Sent in place of the session's id where a service groups cached
    /// requests by it.
    cache_key: Option<String>,
    /// How many replies a subagent may make per task, and how many are left.
    reply_limit: Option<u32>,
    replies_left: u32,
    reached_limit: bool,
    /// Tool calls made by the turn under way.
    turn_calls: usize,
    /// True when the active turn was initiated or steered by a shared web visitor.
    turn_from_web: bool,
    /// User display name attributed to the active turn ("Owner" or web visitor name).
    turn_requester: Option<String>,
    /// Requesters whose Requests were resolved during this turn (tagged on reply).
    turn_resolved_for: Vec<String>,
    /// Consecutive failed automatic compactions; the breaker pauses auto-compact.
    compact_failures: u32,
    /// True once the active model has emitted at least one streamed thinking block.
    observed_thinking_stream: bool,
    /// Of the request just made, until its reply is stored.
    metrics: Option<Metrics>,
}

/// What going back would do or did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rewind {
    /// Forget the message and everything after it.
    pub conversation: bool,
    /// Put files back as they were when it was sent.
    pub files: bool,
}

impl Agent {
    pub fn new(
        session: Session,
        options: AgentOptions,
        control: Control,
        events: UnboundedSender<Event>,
    ) -> Result<Agent, String> {
        let mut toolbox = Toolbox::new(
            session.meta.cwd.clone(),
            session.outputs_dir(),
            options.limits.tool_output_chars,
            options.hidden_env.clone(),
            options.provider.clone(),
        );
        toolbox.journal = Arc::new(Journal::new(session.dir().join("changes")));
        toolbox.skills = crate::skills::list(session.home(), &session.meta.cwd);
        toolbox.parent = Some(subagent::Parent {
            session_id: session.id().to_string(),
            dir: session.dir().to_path_buf(),
            system: session.meta.system.clone(),
            tools: session.meta.tools.clone(),
            no_folder: session.meta.no_folder,
            instructions: session.meta.instructions.clone(),
            limits: options.limits.clone(),
            hidden_env: options.hidden_env.clone(),
            depth: 0,
        });
        let agent = Self::build(session, options, control, events, toolbox, None)?;
        // Each standalone child session there has been left a record.
        let records = std::fs::read_dir(agent.session.dir().join("agents"));
        let before = records.map_or(0, |entries| {
            entries
                .filter_map(Result::ok)
                .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "jsonl"))
                .count()
        });
        agent.toolbox.tasks.had_agents(before as u32);
        Ok(agent)
    }

    /// A standalone child session: its changes and servers are the parent's.
    pub(crate) fn child(
        session: Session,
        options: AgentOptions,
        control: Control,
        events: UnboundedSender<Event>,
        parent: &Toolbox,
        name: String,
        depth: usize,
    ) -> Result<Agent, String> {
        let mut toolbox = Toolbox::new(
            session.meta.cwd.clone(),
            session.outputs_dir(),
            options.limits.tool_output_chars,
            options.hidden_env.clone(),
            options.provider.clone(),
        );
        toolbox.journal = parent.journal.clone();
        toolbox.mcp = parent.mcp.clone();
        toolbox.skills = parent.skills.clone();
        if depth < subagent::MAX_DEPTH {
            toolbox.parent = Some(subagent::Parent {
                session_id: session.id().to_string(),
                dir: session.dir().to_path_buf(),
                system: session.meta.system.clone(),
                tools: session.meta.tools.clone(),
                no_folder: session.meta.no_folder,
                instructions: session.meta.instructions.clone(),
                limits: options.limits.clone(),
                hidden_env: options.hidden_env.clone(),
                depth,
            });
        }
        Self::build(session, options, control, events, toolbox, Some(name))
    }

    fn build(
        session: Session,
        options: AgentOptions,
        control: Control,
        events: UnboundedSender<Event>,
        mut toolbox: Toolbox,
        from: Option<String>,
    ) -> Result<Agent, String> {
        let client = transport::client(&options.provider.base_url)?;
        toolbox.codex = session
            .meta
            .tools
            .iter()
            .any(|tool| tool.name == "write_stdin");
        toolbox.set_model(options.provider.clone(), options.api_key.clone());
        toolbox.tasks = Arc::new(Tasks::new(
            control.clone(),
            events.clone(),
            Duration::from_millis(options.limits.check_in_ms),
        ));
        let observed_thinking_stream =
            model_streams_thinking(session.history(), &options.provider.model);
        Ok(Agent {
            cache_key: None,
            reply_limit: None,
            replies_left: 0,
            reached_limit: false,
            session,
            provider: options.provider,
            api_key: options.api_key,
            limits: options.limits,
            client,
            control,
            toolbox: Arc::new(toolbox),
            events,
            from,
            turn_calls: 0,
            turn_from_web: false,
            turn_requester: None,
            turn_resolved_for: Vec::new(),
            compact_failures: 0,
            observed_thinking_stream,
            metrics: None,
        })
    }

    /// The MCP servers this conversation may call. Only before the first turn.
    pub fn with_mcp(
        mut self,
        servers: BTreeMap<String, McpServer>,
        hidden_env: Vec<String>,
    ) -> Agent {
        if let Some(toolbox) = Arc::get_mut(&mut self.toolbox) {
            toolbox.mcp = Arc::new(mcp::Servers::new(servers, toolbox.cwd.clone(), hidden_env));
        }
        self
    }

    pub(crate) fn share_cache(&mut self, key: String) {
        self.cache_key = Some(key);
    }

    /// Limits how many replies each task may take.
    pub(crate) fn limit_replies(&mut self, limit: u32) {
        self.reply_limit = Some(limit);
        self.renew_replies();
    }

    pub(crate) fn renew_replies(&mut self) {
        self.replies_left = self.reply_limit.unwrap_or(0);
        self.reached_limit = false;
    }

    pub(crate) fn reached_limit(&self) -> bool {
        self.reached_limit
    }

    pub fn session(&self) -> &Session {
        &self.session
    }

    /// Goes back to just before the entry `before`. Only while idle.
    pub fn rewind(&mut self, before: u64, what: Rewind) -> Result<Vec<FileRestore>, String> {
        if !self
            .session
            .stamped()
            .iter()
            .any(|entry| entry.id == before)
        {
            return Err("that message is no longer in the conversation".into());
        }
        // Files first: if one cannot be restored, the conversation stays.
        let restored = if what.files {
            self.toolbox.journal.restore(before)?
        } else {
            Vec::new()
        };
        if what.conversation {
            self.session.rewind(before).map_err(|e| e.to_string())?;
            self.emit(Event::History {
                entries: self.session.stamped(),
            });
        } else if !restored.is_empty() {
            let list = restored
                .iter()
                .map(|file| format!("- {}", file.path.display()))
                .collect::<Vec<_>>()
                .join("\n");
            self.append_user(
                format!("[The user put these files back to an earlier state. Read them again before relying on their contents.]\n{list}"),
                UserKind::Notice,
                Vec::new(),
            )?;
        }
        Ok(restored)
    }

    /// Takes effect from the next request.
    pub fn set_provider(
        &mut self,
        provider: Provider,
        api_key: Option<String>,
    ) -> Result<(), String> {
        self.client = transport::client(&provider.base_url)?;
        self.toolbox.set_model(provider.clone(), api_key.clone());
        self.observed_thinking_stream =
            model_streams_thinking(self.session.history(), &provider.model);
        self.provider = provider;
        self.api_key = api_key;
        Ok(())
    }

    pub fn toolbox(&self) -> Arc<Toolbox> {
        self.toolbox.clone()
    }

    fn emit(&self, event: Event) {
        let _ = self.events.send(event);
    }

    fn notice(&self, text: impl Into<String>) {
        self.emit(Event::Notice { text: text.into() });
    }

    /// Runs turns until nothing is queued and no news is due.
    pub async fn run_pending(&mut self) {
        loop {
            if let Some(message) = self.control.next_followup() {
                if message.shell {
                    self.run_shell(message.text).await;
                    continue;
                }
                // A round Iris started itself, not the one that set or
                // resumed the goal.
                let continuation =
                    message.goal && self.control.goal().is_some_and(|goal| goal.rounds > 0);
                let end = self.run_turn(Some(message)).await;
                self.after_turn(end, continuation);
            } else if self.control.begin_wake() {
                // Nothing from the user: news of background tasks.
                let end = self.run_turn(None).await;
                self.after_turn(end, false);
            } else {
                break;
            }
        }
        if self.control.take_exhausted_alert() {
            self.notice(format!(
                "Iris paused automatic wake-ups after {} turns within {}s to prevent a runaway loop. Send a message to continue.",
                crate::control::MAX_WAKES,
                crate::control::WAKE_WINDOW.as_secs()
            ));
        }
        self.emit(Event::Idle);
    }

    fn after_turn(&mut self, end: Option<TurnEnd>, continuation: bool) {
        match end {
            Some(TurnEnd::Completed) => self.control.continue_goal(
                continuation,
                self.turn_calls,
                self.toolbox.tasks.waiting(),
            ),
            Some(TurnEnd::Stopped) => self.control.pause_goal("You stopped the turn."),
            None => self.control.pause_goal("The turn ended with an error."),
        }
    }

    /// Runs until there is nothing left to do or to wait for: for a run that
    /// nobody will come back to, such as a subagent's.
    pub async fn run_until_settled(&mut self) {
        let mut changes = self.control.watch_pending();
        loop {
            self.run_pending().await;
            loop {
                if self.reached_limit {
                    return;
                }
                if self.control.has_pending() || self.control.wake_due() {
                    break;
                }
                if self.control.is_held()
                    || self.control.wakes_exhausted()
                    || !self.toolbox.tasks.waiting()
                {
                    return;
                }
                if changes.changed().await.is_err() {
                    return;
                }
            }
        }
    }

    /// How the turn ended; `None` if it failed.
    async fn run_turn(&mut self, message: Option<Outgoing>) -> Option<TurnEnd> {
        self.turn_calls = 0;
        let stop = self.control.begin_turn();
        // The interface hears about a stop at once, not when cleanup is done.
        let stopped = StopReport::new(stop.clone(), self.events.clone());
        let _watcher = {
            let stopped = stopped.clone();
            AbortOnDropHandle::new(tokio::spawn(async move {
                stopped.stop.cancelled().await;
                stopped.send();
            }))
        };
        self.emit(Event::TurnStart);
        let result = match self.start_turn(message) {
            Ok(()) => self.turn_loop(&stop).await,
            Err(error) => Err(error),
        };
        let end = match result {
            Ok(end) => {
                if end == TurnEnd::Stopped
                    && let Err(error) =
                        self.append_user(self.interrupted_note(), UserKind::Interrupted, Vec::new())
                {
                    self.emit(Event::Error { text: error });
                }
                Some(end)
            }
            Err(error) => {
                self.emit(Event::Error { text: error });
                None
            }
        };
        self.control.end_turn();
        // The watcher may not have run yet: report before the turn is over.
        stopped.send();
        self.emit(Event::TurnEnd);
        end
    }

    /// Runs a command the user typed and records it, so the model can see
    /// what happened. No request is made.
    async fn run_shell(&mut self, command: String) {
        let stop = self.control.begin_turn();
        let stopped = StopReport::new(stop.clone(), self.events.clone());
        self.emit(Event::TurnStart);
        let id = format!("shell-{}", crate::util::new_id());
        self.emit(Event::ToolStart {
            id: id.clone(),
            name: "shell".into(),
            summary: command.clone(),
        });
        let context = CallContext {
            toolbox: self.toolbox.clone(),
            // Messages sent meanwhile do not move this command aside.
            control: Control::default(),
            stop,
            events: self.events.clone(),
            from: None,
            from_web: false,
            requester: Some("Owner".into()),
        };
        let output = tools::run_user_command(&command, &id, &context).await;
        self.emit(Event::ToolEnd {
            id,
            name: "shell".into(),
            is_error: output.is_error,
            output: output.output.clone(),
        });
        let text = format!("I ran this command myself:\n$ {command}\n{}", output.output);
        if let Err(error) = self.append_user(text, UserKind::Shell, Vec::new()) {
            self.emit(Event::Error { text: error });
        }
        self.control.end_turn();
        stopped.send();
        self.emit(Event::TurnEnd);
    }

    /// What the model is told after a stop, with what is still running.
    fn interrupted_note(&self) -> String {
        let running = self.toolbox.tasks.running_lines();
        if running.is_empty() {
            return INTERRUPTED_NOTE.into();
        }
        format!(
            "{INTERRUPTED_NOTE}\n\nStill running in the background:\n- {}",
            running.join("\n- ")
        )
    }

    fn deliver_news(&mut self) -> Result<(), String> {
        let notices = self.control.take_notices();
        if notices.is_empty() {
            return Ok(());
        }
        let mut for_users: Vec<String> = Vec::new();
        for notice in &notices {
            for user in &notice.for_users {
                if !user.is_empty() && !for_users.contains(user) {
                    for_users.push(user.clone());
                }
            }
        }
        if self.turn_requester.is_none() && for_users.len() == 1 {
            self.turn_requester = Some(for_users[0].clone());
        }
        self.append_user_full(
            tasks::message(&notices),
            UserKind::Task,
            Vec::new(),
            None,
            for_users,
        )
    }

    fn start_turn(&mut self, message: Option<Outgoing>) -> Result<(), String> {
        self.turn_from_web = false;
        self.turn_requester = None;
        self.turn_resolved_for.clear();
        let _ = self.toolbox.take_resolved_for();
        self.check_instructions()?;
        self.check_models()?;
        let Some(message) = message else {
            self.push_open_requests_hint()?;
            return Ok(());
        };
        if message.from_web {
            self.turn_from_web = true;
        }
        let text = message.text.clone();
        let kind = if message.goal {
            UserKind::Goal
        } else {
            UserKind::Input
        };
        let req_user = message.sender.clone().unwrap_or_else(|| "Owner".into());
        if kind == UserKind::Input {
            self.turn_requester = Some(req_user.clone());
        }
        let for_users = if kind == UserKind::Input {
            vec![req_user]
        } else {
            Vec::new()
        };
        let internal = message.internal;
        self.append_user_full(
            message.text,
            kind,
            message.images,
            message.sender,
            for_users,
        )?;
        if kind == UserKind::Input {
            self.push_skill_hint(&text)?;
        }
        self.push_open_requests_hint()?;
        self.emit(Event::UserDelivered {
            text,
            kind,
            internal,
        });
        Ok(())
    }

    /// Appends a brief reminder of open tracked Requests at the start of a turn
    /// so long-running collaborative work is never forgotten after busy turns.
    fn push_open_requests_hint(&mut self) -> Result<(), String> {
        let Some(service) = self.toolbox.request_service() else {
            return Ok(());
        };
        let open = service.open_for_session(self.session.id());
        if open.is_empty() {
            return Ok(());
        }
        let mut lines = Vec::with_capacity(open.len().min(5));
        for item in open.iter().take(5) {
            let extra = if !item.pause_reason.is_empty() {
                format!(" — {}", item.pause_reason)
            } else {
                String::new()
            };
            lines.push(format!(
                "- {} ({}, for {}): {}{}",
                item.id, item.status, item.requester, item.title, extra
            ));
        }
        let note = format!(
            "[Open tracked requests — call resolve_request(id, summary) when done, or track_request to update:]\n{}",
            lines.join("\n")
        );
        self.append_user(note, UserKind::Notice, Vec::new())
    }

    /// Surface the few skills matching the new message, so a smaller model
    /// does not have to pick from the whole list in the system prompt.
    fn push_skill_hint(&mut self, text: &str) -> Result<(), String> {
        let relevant = crate::skills::relevant(&self.toolbox.skills, text, 3);
        if relevant.is_empty() {
            return Ok(());
        }
        let mut hint = String::from(
            "[Relevant skills from the list in your system prompt. If one matches this task, load it with the skill tool and follow its instructions.]",
        );
        for skill in relevant {
            hint.push_str(&format!("\n- {}: {}", skill.name, skill.description));
        }
        self.append_user(hint, UserKind::Notice, Vec::new())?;
        Ok(())
    }

    /// When configured models change, appends a one-time `<available_models_updated>`
    /// notice without touching the cached system prompt prefix.
    fn check_models(&mut self) -> Result<(), String> {
        let Some(tree) = self.toolbox.session_tree() else {
            return Ok(());
        };
        let current = tree.configured_models();
        let known = self.session.known_models();
        if current == known {
            return Ok(());
        }
        // Single-model setups omit the section at creation time; avoid emitting
        // noise until multiple models exist or a previously multi-model list changed.
        if known.is_empty() && current.len() <= 1 {
            return Ok(());
        }
        let note = crate::prompt::models_updated_notice(&current);
        self.append_user(note, UserKind::Notice, Vec::new())?;
        self.session.set_known_models(current).map_err(storage)?;
        Ok(())
    }

    /// Instruction files that changed are told to the model as a new message:
    /// the system prompt stays as it was.
    fn check_instructions(&mut self) -> Result<(), String> {
        if self.session.meta.no_folder {
            return Ok(());
        }
        let current = crate::prompt::load_instructions(&self.session.meta.cwd);
        if current == self.session.instructions() {
            return Ok(());
        }
        let note = if current.is_empty() {
            "[The project instruction files were removed. The earlier project instructions no longer apply.]".to_string()
        } else {
            format!(
                "[The project instruction files changed. These replace the earlier project instructions.]\n\n{current}"
            )
        };
        self.append_user(note, UserKind::Notice, Vec::new())?;
        self.session.set_instructions(current).map_err(storage)?;
        self.notice("Project instructions changed; the model has been told.");
        Ok(())
    }

    fn append(&mut self, entry: Entry) -> Result<(), String> {
        let stamped = self.session.append(entry).map_err(storage)?;
        self.emit(Event::Entry {
            entry: Box::new(stamped),
        });
        Ok(())
    }

    fn append_user(
        &mut self,
        text: String,
        kind: UserKind,
        images: Vec<Image>,
    ) -> Result<(), String> {
        self.append_user_full(text, kind, images, None, Vec::new())
    }

    fn append_user_full(
        &mut self,
        text: String,
        kind: UserKind,
        images: Vec<Image>,
        sender: Option<String>,
        for_users: Vec<String>,
    ) -> Result<(), String> {
        let batch = self.session.batch();
        self.append(Entry::User {
            text,
            kind,
            batch,
            images,
            sender,
            for_users,
        })
    }

    fn deliver_steers(&mut self) -> Result<(), String> {
        for message in self.control.take_steers() {
            if message.from_web {
                self.turn_from_web = true;
            }
            let text = message.text.clone();
            let req_user = message.sender.clone().unwrap_or_else(|| "Owner".into());
            self.turn_requester = Some(req_user.clone());
            let internal = message.internal;
            self.append_user_full(
                message.text,
                UserKind::Steer,
                message.images,
                message.sender,
                vec![req_user],
            )?;
            self.emit(Event::UserDelivered {
                text,
                kind: UserKind::Steer,
                internal,
            });
        }
        Ok(())
    }

    fn needs_compaction(&self) -> bool {
        let window = self.provider.context_window;
        let reserve = self.provider.max_output_tokens.min(window / 4);
        compact::next_request_tokens(self.session.history(), self.session.last_input_tokens())
            > window.saturating_sub(reserve)
    }

    async fn turn_loop(&mut self, stop: &CancellationToken) -> Result<TurnEnd, String> {
        let mut failures = 0u32;
        let mut cut_offs = 0u32;
        let mut pauses = 0u32;
        let mut max_output = self.provider.max_output_tokens;
        // At most one compaction between two successful replies.
        let mut compacted = false;
        loop {
            if stop.is_cancelled() {
                return Ok(TurnEnd::Stopped);
            }
            self.deliver_steers()?;
            self.deliver_news()?;
            if let Some((provider, api_key)) = self.control.take_target() {
                let limit = provider.max_output_tokens;
                self.set_provider(provider, api_key)?;
                max_output = limit;
            }
            if !compacted
                && self.compact_failures < MAX_CONSECUTIVE_COMPACT_FAILURES
                && self.needs_compaction()
            {
                compacted = true;
                match self.compact_history(stop, true).await {
                    Ok(()) => continue,
                    Err(CompactError::Stopped) => return Ok(TurnEnd::Stopped),
                    Err(CompactError::Failed(error)) => {
                        self.compact_failures += 1;
                        if self.compact_failures >= MAX_CONSECUTIVE_COMPACT_FAILURES {
                            self.notice(format!(
                                "Automatic compaction failed {MAX_CONSECUTIVE_COMPACT_FAILURES} times in a row ({error}); I will not try it again this session. Use /compact to retry by hand."
                            ));
                        } else {
                            self.notice(format!("Could not compact the conversation: {error}"));
                        }
                    }
                }
            }

            let mut last_reply = false;
            if self.reply_limit.is_some() {
                if self.replies_left == 0 {
                    return Ok(TurnEnd::Completed);
                }
                self.replies_left -= 1;
                if self.replies_left == 0 {
                    last_reply = true;
                    self.reached_limit = true;
                    self.append_user(LAST_REPLY_NOTE.into(), UserKind::Notice, Vec::new())?;
                }
            }
            if self.toolbox.parent.is_some() {
                // A fork starts from exactly what this request sends.
                self.toolbox.set_sent(
                    self.session.history().to_vec(),
                    self.session.instructions().to_string(),
                );
            }

            // File changes made from here on come after everything so far.
            if self.from.is_none() {
                self.toolbox.journal.set_anchor(self.session.next_id());
            }
            let mut runner = Runner::new(self.call_context(stop));
            runner.refuse = last_reply.then_some(OUT_OF_REPLIES);
            let sample = self.sample(stop, max_output, failures, &mut runner).await;
            if let Some(usage) = sample.parser.usage()
                && (usage.input > 0 || usage.output > 0)
            {
                self.record_usage(usage, true)?;
            }
            self.metrics = sample.metrics;
            let slots = sample.parser.slots();
            match sample.end {
                SampleEnd::Complete => {
                    let reason = sample.parser.stop();
                    let mut blocks = slots.collect(Keep::All);
                    if reason == StopReason::MaxTokens {
                        // A call whose arguments never finished must not stay.
                        blocks.retain(|block| {
                            block
                                .as_tool_call()
                                .is_none_or(|call| call.parsed().is_ok())
                        });
                        while blocks.last().is_some_and(Block::is_thinking) {
                            blocks.pop();
                        }
                    }
                    let expects_content =
                        matches!(reason, StopReason::EndTurn | StopReason::ToolUse);
                    if expects_content && !has_substance(&blocks) {
                        let error = ProviderError::transient("the server returned an empty reply");
                        match self
                            .recover(error, &mut failures, &mut max_output, &mut compacted, stop)
                            .await?
                        {
                            Some(end) => return Ok(end),
                            None => continue,
                        }
                    }
                    failures = 0;
                    compacted = false;
                    let calls = self.keep_reply(blocks, reason, false, runner).await?;
                    match reason {
                        StopReason::MaxTokens if calls == 0 => {
                            cut_offs += 1;
                            if cut_offs <= MAX_CUT_OFF_CONTINUATIONS {
                                self.notice("The reply hit the output limit; continuing.");
                                self.append_user(
                                    CUT_OFF_NOTE.into(),
                                    UserKind::Notice,
                                    Vec::new(),
                                )?;
                                continue;
                            }
                            self.notice("The reply keeps hitting the output limit.");
                        }
                        StopReason::Pause => {
                            pauses += 1;
                            if pauses <= MAX_PAUSE_CONTINUATIONS {
                                continue;
                            }
                        }
                        StopReason::Refusal => self.notice("The model declined to continue."),
                        // Whether to go on depends on the calls, not the stop reason.
                        _ if calls > 0 => continue,
                        _ => {}
                    }
                    if stop.is_cancelled() {
                        return Ok(TurnEnd::Stopped);
                    }
                    if self.control.try_end_turn() {
                        return Ok(TurnEnd::Completed);
                    }
                }
                SampleEnd::Cut(signal) => {
                    let blocks = slots.collect(Keep::FinishedAndText);
                    if has_substance(&blocks) {
                        self.keep_reply(blocks, StopReason::Cut, true, runner)
                            .await?;
                    }
                    failures = 0;
                    if signal == Signal::Stop {
                        return Ok(TurnEnd::Stopped);
                    }
                }
                SampleEnd::Failed(error) if slots.has_finished_content() => {
                    // Sending the request again could run the same call twice.
                    let blocks = slots.collect(Keep::Finished);
                    let calls = self
                        .keep_reply(blocks, StopReason::Cut, true, runner)
                        .await?;
                    self.notice(format!("The reply may be incomplete: {}", error.message));
                    failures = 0;
                    if stop.is_cancelled() {
                        return Ok(TurnEnd::Stopped);
                    }
                    if calls == 0 && self.control.try_end_turn() {
                        return Ok(TurnEnd::Completed);
                    }
                }
                SampleEnd::Failed(error) => {
                    if let Some(end) = self
                        .recover(error, &mut failures, &mut max_output, &mut compacted, stop)
                        .await?
                    {
                        return Ok(end);
                    }
                }
            }
        }
    }

    /// Handles a request that produced nothing worth keeping. `None` means
    /// try again.
    async fn recover(
        &mut self,
        error: ProviderError,
        failures: &mut u32,
        max_output: &mut u64,
        compacted: &mut bool,
        stop: &CancellationToken,
    ) -> Result<Option<TurnEnd>, String> {
        match error.kind {
            ErrorKind::Fatal => Err(error.message),
            ErrorKind::Overflow => {
                if error.message.contains("max_tokens") && *max_output > MIN_OUTPUT_TOKENS {
                    *max_output = (*max_output / 2).max(MIN_OUTPUT_TOKENS);
                    self.notice(format!(
                        "Lowering the output limit to {max_output} so the request fits."
                    ));
                    return Ok(None);
                }
                if *compacted || self.compact_failures >= MAX_CONSECUTIVE_COMPACT_FAILURES {
                    return Err(error.message);
                }
                *compacted = true;
                match self.compact_history(stop, true).await {
                    Ok(()) => Ok(None),
                    Err(CompactError::Stopped) => Ok(Some(TurnEnd::Stopped)),
                    Err(CompactError::Failed(reason)) => {
                        self.compact_failures += 1;
                        Err(format!(
                            "{} (compaction also failed: {reason})",
                            error.message
                        ))
                    }
                }
            }
            ErrorKind::Transient => {
                *failures += 1;
                if *failures > self.limits.max_retries {
                    return Err(format!(
                        "gave up after {} retries: {}",
                        self.limits.max_retries, error.message
                    ));
                }
                if let Ok(fresh) = transport::client(&self.provider.base_url) {
                    self.client = fresh;
                }
                let wait = retry::delay(&self.limits, *failures, &error);
                self.emit(Event::Retry {
                    reason: error.message,
                    attempt: *failures,
                    max: self.limits.max_retries,
                    delay_ms: wait.as_millis() as u64,
                });
                tokio::select! {
                    biased;
                    _ = stop.cancelled() => Ok(Some(TurnEnd::Stopped)),
                    // A new message does not wait for the retry timer.
                    _ = self.control.steered() => Ok(None),
                    _ = tokio::time::sleep(wait) => Ok(None),
                }
            }
        }
    }

    fn record_usage(&mut self, usage: Usage, context: bool) -> Result<(), String> {
        self.session
            .record_usage(self.provider.protocol, &self.provider.model, usage, context)
            .map_err(storage)?;
        self.emit_spent(usage);
        if context {
            self.emit(Event::Usage {
                input: usage.input,
                output: usage.output,
                context_window: self.provider.context_window,
            });
        }
        Ok(())
    }

    fn emit_spent(&self, usage: Usage) {
        self.emit(Event::Spent {
            input: usage.input,
            cached: usage.cached,
            output: usage.output,
        });
    }

    /// Stores the reply, then the results of its calls in call order.
    /// Returns how many calls it made.
    async fn keep_reply(
        &mut self,
        blocks: Vec<Block>,
        stop: StopReason,
        interrupted: bool,
        runner: Runner,
    ) -> Result<usize, String> {
        let calls: Vec<ToolCall> = blocks
            .iter()
            .filter_map(Block::as_tool_call)
            .cloned()
            .collect();
        let metrics = self.metrics.take();
        if !blocks.is_empty() {
            self.append(Entry::Assistant(Assistant {
                protocol: self.provider.protocol,
                model: self.provider.model.clone(),
                blocks,
                stop,
                interrupted,
                metrics,
                for_users: self.turn_resolved_for.clone(),
            }))?;
        }
        let count = calls.len();
        self.turn_calls += count;
        let results = runner.finish(calls).await;
        for user in self.toolbox.take_resolved_for() {
            if !self.turn_resolved_for.contains(&user) {
                self.turn_resolved_for.push(user);
            }
        }
        for (protocol, model, usage) in self.toolbox.take_spending() {
            self.session
                .record_usage(protocol, &model, usage, false)
                .map_err(storage)?;
            self.emit_spent(usage);
        }
        for (call, output) in results {
            let batch = self.session.batch();
            self.append(Entry::ToolResult {
                call_id: call.id,
                name: call.name,
                output: output.output,
                is_error: output.is_error,
                batch,
            })?;
        }
        Ok(count)
    }

    fn call_context(&self, stop: &CancellationToken) -> CallContext {
        CallContext {
            toolbox: self.toolbox.clone(),
            control: self.control.clone(),
            stop: stop.clone(),
            events: self.events.clone(),
            from: self.from.clone(),
            from_web: self.turn_from_web,
            requester: self.turn_requester.clone(),
        }
    }

    fn request(&self, history: &[Entry], max_output: u64) -> HttpRequest {
        provider::build_request(
            &self.provider,
            self.api_key.as_deref(),
            &RequestContext {
                system: &self.session.meta.system,
                tools: &self.session.meta.tools,
                history,
                session_id: self.cache_key.as_deref().unwrap_or(self.session.id()),
                max_output_tokens: max_output,
            },
        )
    }

    /// One request. Calls start running as soon as the model finishes them.
    async fn sample(
        &mut self,
        stop: &CancellationToken,
        max_output: u64,
        attempt: u32,
        runner: &mut Runner,
    ) -> Sample {
        let request = self.request(self.session.history(), max_output);
        let number = self.session.mark_sent();
        self.emit(Event::Request { number });
        let control = self.control.clone();
        let interrupted = async {
            tokio::select! {
                biased;
                _ = stop.cancelled() => Signal::Stop,
                _ = control.steered() => Signal::Steer,
            }
        };
        tokio::pin!(interrupted);
        let mut parser = provider::parser(self.provider.protocol);
        let sent = Instant::now();
        let (mut first, mut thought) = (None, false);
        let heavy = heavy_thinking(&self.provider);
        let timeouts = StreamTimeouts {
            first_token: self.limits.first_token_timeout(
                heavy,
                self.observed_thinking_stream,
                attempt,
            ),
            stream_idle: self.limits.stream_idle_timeout(heavy),
        };
        let end = stream_reply(
            &self.client,
            &request,
            timeouts,
            self.provider.protocol,
            parser.as_mut(),
            interrupted,
            |update| {
                first.get_or_insert_with(|| sent.elapsed());
                match update {
                    Update::Text(text) => self.emit(Event::TextDelta { text }),
                    Update::Thinking(text) => {
                        thought = true;
                        self.emit(Event::ThinkingDelta { text })
                    }
                    Update::ToolArgs { index, name, delta } => {
                        self.emit(Event::ToolArgsDelta { index, name, delta })
                    }
                    Update::ToolCall(call) => runner.start(call),
                }
            },
        )
        .await;
        if thought {
            self.observed_thinking_stream = true;
        }
        let metrics = parser.usage().map(|usage| Metrics {
            input: usage.input,
            cached: usage.cached,
            output: usage.output,
            reasoning: usage.reasoning,
            wait_ms: first.map(|first| first.as_millis() as u64),
            total_ms: sent.elapsed().as_millis() as u64,
            thought,
        });
        Sample {
            end,
            parser,
            metrics,
        }
    }

    /// Manual compaction while nothing is running. Messages sent meanwhile
    /// become the next turn.
    pub async fn compact_now(&mut self) -> Result<(), CompactError> {
        let stop = self.control.begin_turn();
        let result = self.compact_history(&stop, false).await;
        self.control.end_turn();
        result
    }

    /// Replaces the history with a summary. A steering message does not cut
    /// this short; a stop does. On failure the history is untouched.
    async fn compact_history(
        &mut self,
        stop: &CancellationToken,
        mid_task: bool,
    ) -> Result<(), CompactError> {
        if self.session.history().is_empty() {
            return Err(CompactError::Failed("there is nothing to compact".into()));
        }
        self.emit(Event::CompactStart);
        let result = self.summarize(stop).await.and_then(|summary| {
            let instructions = self.session.instructions();
            let open_requests = self
                .toolbox
                .request_service()
                .map(|svc| {
                    svc.open_for_session(self.session.id())
                        .into_iter()
                        .map(|r| {
                            let extra = if !r.pause_reason.is_empty() {
                                format!(" — {}", r.pause_reason)
                            } else {
                                String::new()
                            };
                            format!(
                                "[{}] ({}, by {}) {}{}",
                                r.id, r.status, r.requester, r.title, extra
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            let entry = compact::summary_entry(
                self.session.history(),
                &summary,
                StillInEffect {
                    instructions: (instructions != self.session.meta.instructions)
                        .then_some(instructions),
                    tasks: self.toolbox.tasks.running_lines(),
                    open_requests,
                    goal: self
                        .control
                        .goal()
                        .filter(|goal| goal.status == crate::goal::Status::Active)
                        .map(|goal| goal.text),
                    mid_task,
                },
                self.session.batch(),
            );
            self.session
                .compact(vec![entry])
                .map_err(|error| CompactError::Failed(storage(error)))?;
            self.emit(Event::History {
                entries: self.session.stamped(),
            });
            Ok(())
        });
        self.emit(Event::CompactEnd { ok: result.is_ok() });
        if result.is_ok() {
            // A successful compaction clears the failure breaker.
            self.compact_failures = 0;
        }
        result
    }

    async fn summarize(&mut self, stop: &CancellationToken) -> Result<String, CompactError> {
        let mut failures = 0u32;
        // Set once the conversation no longer fits as it is.
        let mut text_budget: Option<usize> = None;
        loop {
            if stop.is_cancelled() {
                return Err(CompactError::Stopped);
            }
            let batch = self.session.batch();
            let ask = |text: String| Entry::User {
                text,
                kind: UserKind::Notice,
                batch,
                images: Vec::new(),
                sender: None,
                for_users: Vec::new(),
            };
            // Normally the request only appends to what was already sent.
            let history = match text_budget {
                None => {
                    let mut history = self.session.history().to_vec();
                    history.push(ask(compact::PROMPT.into()));
                    history
                }
                Some(budget) => vec![ask(format!(
                    "{}\n\n# The conversation\n\n{}",
                    compact::PROMPT,
                    compact::transcript(self.session.history(), budget)
                ))],
            };
            let request = self.request(&history, self.provider.max_output_tokens);
            self.session.mark_sent();
            let mut parser = provider::parser(self.provider.protocol);
            let cancelled = async {
                stop.cancelled().await;
                Signal::Stop
            };
            tokio::pin!(cancelled);
            let heavy = heavy_thinking(&self.provider);
            let timeouts = StreamTimeouts {
                first_token: self.limits.idle_timeout(),
                stream_idle: self.limits.stream_idle_timeout(heavy),
            };
            let end = stream_reply(
                &self.client,
                &request,
                timeouts,
                self.provider.protocol,
                parser.as_mut(),
                cancelled,
                |_| {},
            )
            .await;
            if let Some(usage) = parser.usage()
                && (usage.input > 0 || usage.output > 0)
            {
                // A compaction request does not describe the conversation's size.
                self.record_usage(usage, false)
                    .map_err(CompactError::Failed)?;
            }
            let error = match end {
                SampleEnd::Cut(_) => return Err(CompactError::Stopped),
                SampleEnd::Failed(error) => error,
                SampleEnd::Complete => {
                    let blocks = parser.slots().collect(Keep::All);
                    if blocks.iter().any(|block| block.as_tool_call().is_some()) {
                        return Err(CompactError::Failed(
                            "the model called a tool instead of writing a summary".into(),
                        ));
                    }
                    let text: String = blocks
                        .iter()
                        .filter_map(|block| match &block.body {
                            crate::message::BlockBody::Text { text } => Some(text.as_str()),
                            _ => None,
                        })
                        .collect();
                    if parser.stop() != StopReason::EndTurn || text.trim().is_empty() {
                        return Err(CompactError::Failed(
                            "the model did not return a complete summary".into(),
                        ));
                    }
                    return Ok(text);
                }
            };
            match error.kind {
                ErrorKind::Fatal => return Err(CompactError::Failed(error.message)),
                ErrorKind::Overflow => {
                    let window = self.provider.context_window as usize;
                    let next = text_budget.map_or(window.saturating_mul(2), |budget| budget / 2);
                    if next < 1000 {
                        return Err(CompactError::Failed(error.message));
                    }
                    text_budget = Some(next);
                }
                ErrorKind::Transient => {
                    failures += 1;
                    if failures > self.limits.max_retries {
                        return Err(CompactError::Failed(error.message));
                    }
                    if let Ok(fresh) = transport::client(&self.provider.base_url) {
                        self.client = fresh;
                    }
                    let wait = retry::delay(&self.limits, failures, &error);
                    self.emit(Event::Retry {
                        reason: error.message,
                        attempt: failures,
                        max: self.limits.max_retries,
                        delay_ms: wait.as_millis() as u64,
                    });
                    tokio::select! {
                        _ = stop.cancelled() => return Err(CompactError::Stopped),
                        _ = tokio::time::sleep(wait) => {}
                    }
                }
            }
        }
    }
}

fn storage(error: std::io::Error) -> String {
    format!("could not write the session: {error}")
}

fn heavy_thinking(provider: &Provider) -> bool {
    let is_heavy = |value: Option<&serde_json::Value>| {
        value
            .and_then(serde_json::Value::as_str)
            .is_some_and(|level| {
                matches!(
                    level.to_ascii_lowercase().as_str(),
                    "high" | "xhigh" | "max" | "deep"
                )
            })
    };
    let extra = &provider.extra_body;
    is_heavy(extra.get("output_config").and_then(|o| o.get("effort")))
        || is_heavy(extra.get("reasoning").and_then(|o| o.get("effort")))
        || is_heavy(extra.get("reasoning_effort"))
        || is_heavy(
            extra
                .get("generationConfig")
                .and_then(|o| o.get("thinkingConfig"))
                .and_then(|o| o.get("thinkingLevel")),
        )
}

fn model_streams_thinking(history: &[Entry], model: &str) -> bool {
    history.iter().rev().take(24).any(|entry| {
        matches!(
            entry,
            Entry::Assistant(reply)
                if reply.model == model
                    && reply.blocks.iter().any(Block::is_thinking)
        )
    })
}

#[derive(Clone, Copy)]
struct StreamTimeouts {
    first_token: Duration,
    stream_idle: Duration,
}

/// Sends a request and feeds the response to `parser`, until it ends, fails
/// or `interrupted` resolves. Returning drops the connection.
async fn stream_reply(
    client: &reqwest::Client,
    request: &HttpRequest,
    timeouts: StreamTimeouts,
    protocol: Protocol,
    parser: &mut dyn Parser,
    mut interrupted: impl Future<Output = Signal> + Unpin,
    mut on_update: impl FnMut(Update),
) -> SampleEnd {
    let first_deadline = tokio::time::Instant::now() + timeouts.first_token;
    let mut stream = tokio::select! {
        biased;
        signal = &mut interrupted => return SampleEnd::Cut(signal),
        stream = transport::open(client, request, timeouts.first_token) => match stream {
            Ok(stream) => stream,
            Err(error) => return SampleEnd::Failed(error),
        },
    };
    let mut got_progress = false;
    let mut deadline = first_deadline;
    let mut updates = Vec::new();
    loop {
        let next = if parser.is_complete() {
            // Only usage can still be on its way; nothing is left to cut.
            match tokio::time::timeout(TRAILING_USAGE_WAIT, stream.next()).await {
                Ok(Ok(Some(event))) => event,
                _ => return SampleEnd::Complete,
            }
        } else {
            let window = if got_progress {
                timeouts.stream_idle
            } else {
                timeouts.first_token
            };
            let next = tokio::select! {
                biased;
                signal = &mut interrupted => return SampleEnd::Cut(signal),
                next = stream.next_before(deadline, window) => next,
            };
            match next {
                Ok(Some(event)) => event,
                Ok(None) => {
                    return SampleEnd::Failed(ProviderError::transient(
                        "the connection closed before the reply finished",
                    ));
                }
                Err(error) => return SampleEnd::Failed(error),
            }
        };
        let result = parser.feed(&next, &mut updates);
        let progressed = !updates.is_empty() || parser.is_complete();
        updates.drain(..).for_each(&mut on_update);
        if let Err(error) = result {
            return SampleEnd::Failed(error);
        }
        if progressed {
            got_progress = true;
            deadline = tokio::time::Instant::now() + timeouts.stream_idle;
        }
        if next.data == "[DONE]" && parser.is_complete() {
            return SampleEnd::Complete;
        }
        if parser.is_complete() && protocol != Protocol::OpenaiChat {
            return SampleEnd::Complete;
        }
    }
}

/// Sends `Interrupted` exactly once if the turn was stopped.
#[derive(Clone)]
struct StopReport {
    stop: CancellationToken,
    events: UnboundedSender<Event>,
    sent: Arc<Mutex<bool>>,
}

impl StopReport {
    fn new(stop: CancellationToken, events: UnboundedSender<Event>) -> Self {
        StopReport {
            stop,
            events,
            sent: Arc::default(),
        }
    }

    fn send(&self) {
        // Held while sending, so no caller returns before the event is out.
        let mut sent = self.sent.lock().unwrap_or_else(|p| p.into_inner());
        if self.stop.is_cancelled() && !*sent {
            *sent = true;
            let _ = self.events.send(Event::Interrupted);
        }
    }
}

/// Runs a reply's calls while it is still arriving. Reads may overlap; every
/// other call waits for all calls before it.
struct Runner {
    context: CallContext,
    /// Why no call may run, if none may.
    refuse: Option<&'static str>,
    handles: Vec<(String, JoinHandle<ToolOutput>)>,
    last_exclusive: Option<CancellationToken>,
    since_exclusive: Vec<CancellationToken>,
}

impl Runner {
    fn new(context: CallContext) -> Self {
        Runner {
            context,
            refuse: None,
            handles: Vec::new(),
            last_exclusive: None,
            since_exclusive: Vec::new(),
        }
    }

    fn start(&mut self, call: ToolCall) {
        // Each token is cancelled when its call is over.
        let done = CancellationToken::new();
        let mut after: Vec<CancellationToken> = self.last_exclusive.iter().cloned().collect();
        if tools::runs_in_parallel(&call.name) {
            self.since_exclusive.push(done.clone());
        } else {
            after.append(&mut self.since_exclusive);
            self.last_exclusive = Some(done.clone());
        }
        let context = self.context.clone();
        let refuse = self.refuse;
        let id = call.id.clone();
        let handle = tokio::spawn(async move {
            let _done = done.drop_guard();
            for earlier in after {
                earlier.cancelled().await;
            }
            if context.stop.is_cancelled() {
                return ToolOutput::error(tools::NOT_RUN);
            }
            if let Some(why) = refuse {
                return ToolOutput::error(why);
            }
            let _ = context.events.send(Event::ToolStart {
                id: call.id.clone(),
                name: call.name.clone(),
                summary: tools::summary(&call),
            });
            let output = tools::run(&call, &context).await;
            let _ = context.events.send(Event::ToolEnd {
                id: call.id.clone(),
                name: call.name.clone(),
                is_error: output.is_error,
                output: output.output.clone(),
            });
            output
        });
        self.handles.push((id, handle));
    }

    /// The results for `calls`, in their order.
    async fn finish(mut self, calls: Vec<ToolCall>) -> Vec<(ToolCall, ToolOutput)> {
        let mut results = Vec::new();
        for call in calls {
            let position = self.handles.iter().position(|(id, _)| *id == call.id);
            let output = match position {
                Some(position) => {
                    let (_, handle) = self.handles.remove(position);
                    handle.await.unwrap_or_else(|error| {
                        ToolOutput::error(format!("the tool failed: {error}"))
                    })
                }
                // The call is in the reply but was never reported complete.
                None => {
                    self.start(call.clone());
                    match self.handles.pop() {
                        Some((_, handle)) => handle.await.unwrap_or_else(|error| {
                            ToolOutput::error(format!("the tool failed: {error}"))
                        }),
                        None => ToolOutput::error(tools::NOT_RUN),
                    }
                }
            };
            results.push((call, output));
        }
        // Calls left out of the reply still finish before the loop goes on.
        for (_, handle) in self.handles {
            let _ = handle.await;
        }
        results
    }
}
