//! The loop: ask the model, run its tools, and ask again, while two signals
//! (steer and stop) can arrive at any moment.

use std::collections::BTreeMap;
use std::sync::{Arc, Once};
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
    Assistant, Block, BlockBody, Entry, Image, Metrics, Outgoing, Protocol, StopReason, ToolCall,
    UserKind,
};
use crate::prompt;
use crate::provider::{
    self, HttpRequest, Keep, Parser, RequestContext, Update, Usage, has_substance,
};
use crate::retry::{self, ErrorKind, ProviderError};
use crate::store::Session;
use crate::tasks::{self, Tasks};
use crate::tools::{self, CallContext, ToolOutput, Toolbox};
use crate::transport;

pub const INTERRUPTED_NOTE: &str = "[The user interrupted the previous turn. Act on their next correction or request to continue. Keep the interrupted task paused during unrelated questions and automatic wake-ups. Commands can continue in the background. Check what ran before repeating a call.]";
const PLAN_LEFT_NOTE: &str = "Your task list was left unfinished, and new turns do not show it. If you resume that work, first call update_plan with the steps as they stand now.";
const PLAN_STEER_NOTE: &str = "[Your task list still has unfinished steps. If the user's new message changes them, call update_plan before going on: send the steps as they stand now, or an empty plan if that work is dropped.]";
const CUT_OFF_NOTE: &str = "[Your reply was cut off by the output limit. Continue from where it stopped. If you were writing a tool call, split the work into smaller calls.]";

const MAX_CUT_OFF_CONTINUATIONS: u32 = 3;
const MAX_PAUSE_CONTINUATIONS: u32 = 10;
/// Consecutive failed automatic compactions before the breaker pauses them
/// for the session (manual compaction still works and resets the counter).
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

enum RequestKind<'a> {
    Turn {
        attempt: u32,
        runner: &'a mut Runner,
    },
    Summary,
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum CompactReason {
    Manual,
    LowSpace,
    Overflow,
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
    role: tools::Role,
    response_cache: provider::ResponseCache,
    /// Stable system prompt and tool schemas, included in reported usage but not history.
    prefix_tokens: u64,
    provider: Provider,
    api_key: Option<String>,
    limits: Limits,
    client: reqwest::Client,
    control: Control,
    toolbox: Arc<Toolbox>,
    events: UnboundedSender<Event>,
    /// Consecutive failed automatic compactions; the breaker pauses auto-compact.
    compact_failures: u32,
    /// True once the active model has streamed some of its thinking in words.
    observed_thinking_stream: bool,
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
        Self::with_role(session, options, control, events, tools::Role::Standalone)
    }

    pub(crate) fn with_role(
        mut session: Session,
        options: AgentOptions,
        control: Control,
        events: UnboundedSender<Event>,
        role: tools::Role,
    ) -> Result<Agent, String> {
        let mut toolbox = Toolbox::new(
            session.meta.cwd.clone(),
            session.outputs_dir(),
            options.limits.tool_output_chars,
            options.hidden_env,
            options.provider.clone(),
        );
        toolbox.journal = Arc::new(Journal::new(session.dir().join("changes")));
        toolbox.skills = crate::skills::list(session.home(), &session.meta.cwd);
        toolbox.session_id = session.id().to_string();

        let client = transport::client(&options.provider.base_url)?;
        toolbox.codex = session
            .meta
            .tools
            .iter()
            .any(|tool| matches!(tool.name.as_str(), "write_stdin" | "apply_patch"));
        toolbox.set_model(options.provider.clone(), options.api_key.clone());
        toolbox.tasks = Arc::new(Tasks::new(
            control.clone(),
            events.clone(),
            Duration::from_millis(options.limits.check_in_ms),
        ));
        let prefix_tokens = Self::refresh_tools(&mut session, &toolbox, role, &options.provider)?;
        let observed_thinking_stream =
            model_streams_thinking(session.history(), &options.provider.model);
        Ok(Agent {
            session,
            role,
            response_cache: provider::ResponseCache::new(role == tools::Role::Child),
            prefix_tokens,
            provider: options.provider,
            api_key: options.api_key,
            limits: options.limits,
            client,
            control,
            toolbox: Arc::new(toolbox),
            events,
            compact_failures: 0,
            observed_thinking_stream,
        })
    }

    fn refresh_tools(
        session: &mut Session,
        toolbox: &Toolbox,
        role: tools::Role,
        provider: &Provider,
    ) -> Result<u64, String> {
        let set = if toolbox.codex {
            tools::Toolset::Codex
        } else {
            tools::Toolset::Standard
        };
        // A fork can preserve the exact tools prefix while restricting the
        // callable subset. The local execution gate must not trust the server.
        let wire_role = if role == tools::Role::Child
            && provider::ResponseCache::supported(provider)
            && !provider.extra_body.contains_key("tool_choice")
            && !provider.extra_body.contains_key("tools")
            && session.meta.tools.iter().any(|t| t.name == "ask_user")
        {
            tools::Role::Root
        } else {
            role
        };
        let expected = tools::available(set, wire_role, provider, !toolbox.skills.is_empty());
        session.sync_builtin_tools(&expected).map_err(storage)?;
        let meta = &session.meta;
        *crate::util::lock(&toolbox.offered) = Some(
            meta.tools
                .iter()
                .filter(|t| {
                    role != tools::Role::Child
                        || !tools::NOT_FOR_CHILDREN.contains(&t.name.as_str())
                })
                .map(|t| t.name.clone())
                .collect(),
        );
        Ok(compact::text_tokens(&meta.system)
            + compact::text_tokens(&serde_json::to_string(&meta.tools).map_err(|e| e.to_string())?)
            + 16 * meta.tools.len() as u64)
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
            self.response_cache.baseline = None;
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
        let client = transport::client(&provider.base_url)?;
        self.prefix_tokens =
            Self::refresh_tools(&mut self.session, &self.toolbox, self.role, &provider)?;
        if self.provider.base_url != provider.base_url
            || self.provider.protocol != provider.protocol
            || self.provider.model != provider.model
            || self.api_key != api_key
            || self.provider.headers != provider.headers
        {
            self.response_cache = provider::ResponseCache::new(self.role == tools::Role::Child);
        }
        self.client = client;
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
                self.run_turn(Some(message)).await;
            } else if self.control.begin_wake() {
                // Nothing from the user: news of background tasks.
                self.run_turn(None).await;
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

    async fn run_turn(&mut self, message: Option<Outgoing>) {
        self.toolbox.reset_search_failures();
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
        match result {
            Ok(TurnEnd::Stopped) => {
                if let Err(error) =
                    self.append_user(self.interrupted_note(), UserKind::Interrupted, Vec::new())
                {
                    self.emit(Event::Error { text: error });
                }
            }
            Ok(TurnEnd::Completed) => {}
            Err(text) => self.emit(Event::Error { text }),
        }
        self.end_turn(&stopped);
    }

    fn end_turn(&self, stopped: &StopReport) {
        self.control.end_turn();
        // The watcher may not have run yet: report before the turn is over.
        stopped.send();
        self.emit(Event::TurnEnd);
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
            // Messages sent meanwhile do not move this command aside.
            control: Control::default(),
            ..self.call_context(&stop)
        };
        let output = tools::run_user_command(&command, &id, &context).await;
        let text = format!("I ran this command myself:\n$ {command}\n{}", output.output);
        self.emit(Event::ToolEnd {
            id,
            name: "shell".into(),
            is_error: output.is_error,
            output: output.output,
        });
        if let Err(error) = self.append_user(text, UserKind::Shell, Vec::new()) {
            self.emit(Event::Error { text: error });
        }
        self.end_turn(&stopped);
    }

    /// What the model is told after a stop, with what is still running.
    fn interrupted_note(&self) -> String {
        let mut note = String::from(INTERRUPTED_NOTE);
        if self.plan_is_open() {
            note.push_str(&format!("\n\n{PLAN_LEFT_NOTE}"));
        }
        let running = self.toolbox.tasks.running_lines();
        if !running.is_empty() {
            note.push_str(&format!(
                "\n\nStill running in the background:\n- {}",
                running.join("\n- ")
            ));
        }
        note
    }

    /// Whether the user is shown a task list with steps left: the latest one,
    /// unless they interrupted after it was written.
    fn plan_is_open(&self) -> bool {
        self.session
            .history()
            .iter()
            .rev()
            .find_map(|entry| match entry {
                Entry::User {
                    kind: UserKind::Interrupted,
                    ..
                } => Some(false),
                Entry::Assistant(reply) => {
                    let call = reply
                        .tool_calls()
                        .filter(|c| c.name == "update_plan")
                        .last()?;
                    let arguments = call.parsed().ok()?;
                    let steps = arguments["plan"].as_array()?;
                    Some(steps.iter().any(|step| step["status"] != "completed"))
                }
                _ => None,
            })
            .unwrap_or(false)
    }

    fn deliver_news(&mut self) -> Result<(), String> {
        let notices = self.control.take_notices();
        if notices.is_empty() {
            return Ok(());
        }
        self.append_user(tasks::message(&notices), UserKind::Task, Vec::new())?;
        crate::inbox::forget(self.session.dir(), &notices);
        Ok(())
    }

    fn start_turn(&mut self, message: Option<Outgoing>) -> Result<(), String> {
        self.check_instructions()?;
        self.check_models()?;
        self.check_session_rules()?;
        let Some(message) = message else {
            return Ok(());
        };
        self.deliver_message(message, UserKind::Input)
    }

    fn deliver_message(&mut self, message: Outgoing, kind: UserKind) -> Result<(), String> {
        let kind = message.kind(kind);
        let text = message.text;
        self.append_user(text.clone(), kind, message.images)?;
        if kind == UserKind::Input {
            self.push_skill_hint(&text)?;
        }
        self.emit(Event::UserDelivered { text, kind });
        Ok(())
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
        self.append_user(hint, UserKind::Notice, Vec::new())
    }

    // Keep cached prefixes stable for existing conversations. Reconstruct
    // effective rules after compaction rather than trusting an LLM summary.
    fn rules_update(&self) -> Option<String> {
        prompt::update(
            &self.session.meta.system,
            self.toolbox.codex,
            self.role != tools::Role::Standalone,
        )
    }

    fn check_session_rules(&mut self) -> Result<(), String> {
        let told = |session: &Session, tag: &str| {
            session.history().iter().any(|e| {
                matches!(e,
            Entry::User { text,kind:UserKind::Notice | UserKind::Summary,.. } if text.contains(tag))
            })
        };
        // A session can move between CLI and desktop more than once. Compare
        // against the latest effective rules, not any matching past notice.
        let effective = self
            .session
            .history()
            .iter()
            .rev()
            .find_map(|entry| match entry {
                Entry::User {
                    text,
                    kind: UserKind::Notice | UserKind::Summary,
                    ..
                } => prompt::updated_rules(text),
                _ => None,
            })
            .unwrap_or(&self.session.meta.system);
        if let Some(note) = prompt::update(
            effective,
            self.toolbox.codex,
            self.role != tools::Role::Standalone,
        ) {
            self.append_user(note, UserKind::Notice, Vec::new())?;
        }
        if self.role != tools::Role::Standalone
            && prompt::has_old_session_rules(&self.session.meta.system)
            && !told(&self.session, prompt::SESSION_RULES_TAG)
        {
            self.append_user(prompt::session_rules_notice(), UserKind::Notice, Vec::new())?;
        }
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
        self.session.set_known_models(current).map_err(storage)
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
        let batch = self.session.batch();
        self.append(Entry::User {
            text,
            kind,
            batch,
            images,
        })
    }

    fn deliver_steers(&mut self) -> Result<(), String> {
        let mut steered = false;
        for message in self.control.take_steers() {
            steered |= message.kind(UserKind::Steer) == UserKind::Steer;
            self.deliver_message(message, UserKind::Steer)?;
        }
        if steered && self.plan_is_open() {
            self.append_user(PLAN_STEER_NOTE.into(), UserKind::Notice, Vec::new())?;
        }
        Ok(())
    }

    fn input_tokens(&self) -> u64 {
        let reported = self.session.last_input_tokens();
        if reported == 0 {
            self.prefix_tokens + compact::estimate_tokens(self.session.history())
        } else {
            compact::next_request_tokens(self.session.history(), reported)
        }
    }

    fn capacity(&self) -> u64 {
        compact::capacity(self.provider.context_window)
    }

    /// Moves to a newly chosen model, returning its output limit.
    fn take_target(&mut self) -> Result<Option<u64>, String> {
        let Some((provider, api_key)) = self.control.take_target() else {
            return Ok(None);
        };
        let limit = provider.max_output_tokens;
        self.set_provider(provider, api_key)?;
        Ok(Some(limit))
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
            if let Some(limit) = self.take_target()? {
                max_output = limit;
            }
            let available = self.capacity().saturating_sub(self.input_tokens());
            // Very large output settings must not force compaction of every short turn.
            // The actual request below is always capped, even after a failed compaction.
            let reserve = max_output.min(self.capacity().saturating_sub(self.prefix_tokens) / 2);
            if !compacted
                && self.compact_failures < MAX_CONSECUTIVE_COMPACT_FAILURES
                && (available == 0 || available < reserve)
            {
                compacted = true;
                match self.compact_history(stop, CompactReason::LowSpace).await {
                    Ok(()) => continue,
                    Err(CompactError::Stopped) => return Ok(TurnEnd::Stopped),
                    Err(CompactError::Failed(error)) => {
                        self.compact_failures += 1;
                        if self.compact_failures >= MAX_CONSECUTIVE_COMPACT_FAILURES {
                            self.notice(format!(
                                "Automatic compaction failed {MAX_CONSECUTIVE_COMPACT_FAILURES} times in a row ({error}); I will not try it again this session."
                            ));
                        } else {
                            self.notice(format!("Could not compact the conversation: {error}"));
                        }
                    }
                }
            }

            let decode = available
                .min(max_output)
                .min(self.provider.max_output_tokens);
            if decode == 0 {
                return Err("No output space remains in this model's context. Try compacting the conversation or switching to a model with a larger context window.".into());
            }

            // A fork starts from exactly what this request sends: it ends
            // before the reply now asked for.
            let next_id = self.session.next_id();
            self.toolbox.set_request_entry(next_id);

            // File changes made from here on come after everything so far.
            self.toolbox.journal.set_anchor(next_id);
            let mut runner = Runner::new(self.call_context(stop));
            let request = self.request(self.session.history(), decode, false);
            let kind = RequestKind::Turn {
                attempt: failures,
                runner: &mut runner,
            };
            let (end, mut reply) = self.sample(stop, &request, kind).await?;
            if let SampleEnd::Failed(error) = &end
                && !has_substance(&reply.blocks)
                && self
                    .response_cache
                    .rejected(&self.provider, &request.body, error)
            {
                continue;
            }
            drop(request);
            let reason = reply.stop;
            match end {
                SampleEnd::Complete => {
                    if reason == StopReason::MaxTokens {
                        // A call whose arguments never finished must not stay.
                        reply.blocks.retain(|block| {
                            block
                                .as_tool_call()
                                .is_none_or(|call| call.parsed().is_ok())
                        });
                        while reply.blocks.last().is_some_and(Block::is_thinking) {
                            reply.blocks.pop();
                        }
                    }
                    compacted = false;
                    max_output = self.provider.max_output_tokens;
                }
                SampleEnd::Cut(signal) => {
                    if has_substance(&reply.blocks) {
                        self.keep_reply(reply, runner).await?;
                    }
                    failures = 0;
                    if signal == Signal::Stop {
                        return Ok(TurnEnd::Stopped);
                    }
                    continue;
                }
                SampleEnd::Failed(error) if !has_substance(&reply.blocks) => {
                    if error.kind == ErrorKind::Overflow {
                        max_output = decode;
                    }
                    if let Some(end) = self
                        .recover(error, &mut failures, &mut max_output, &mut compacted, stop)
                        .await?
                    {
                        return Ok(end);
                    }
                    continue;
                }
                // Sending the request again could run the same call twice.
                SampleEnd::Failed(_) => {}
            }
            failures = 0;
            let calls = self.keep_reply(reply, runner).await?;
            if let SampleEnd::Failed(error) = end {
                self.notice(format!("The reply may be incomplete: {}", error.message));
            }
            match reason {
                StopReason::MaxTokens if calls == 0 => {
                    cut_offs += 1;
                    if cut_offs <= MAX_CUT_OFF_CONTINUATIONS {
                        self.notice("The reply hit the output limit; continuing.");
                        self.append_user(CUT_OFF_NOTE.into(), UserKind::Notice, Vec::new())?;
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
                if (error.mentions_output_limit() || *compacted) && *max_output > MIN_OUTPUT_TOKENS
                {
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
                match self.compact_history(stop, CompactReason::Overflow).await {
                    Ok(()) => {
                        *max_output = self.provider.max_output_tokens;
                        Ok(None)
                    }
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
                let wait = self.schedule_retry(failures, error).map_err(|message| {
                    format!(
                        "gave up after {} retries: {message}",
                        self.limits.max_retries
                    )
                })?;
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

    fn schedule_retry(
        &mut self,
        failures: &mut u32,
        error: ProviderError,
    ) -> Result<Duration, String> {
        *failures += 1;
        if *failures > self.limits.max_retries {
            return Err(error.message);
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
        Ok(wait)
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
    async fn keep_reply(&mut self, reply: Assistant, runner: Runner) -> Result<usize, String> {
        let calls: Vec<ToolCall> = reply.tool_calls().cloned().collect();
        if !reply.blocks.is_empty() {
            self.append(Entry::Assistant(reply))?;
        }
        let count = calls.len();
        let results = runner.finish(calls).await;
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
                images: output.images,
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
        }
    }

    fn request(&self, history: &[Entry], max_output: u64, plain_summary: bool) -> HttpRequest {
        provider::build_request_with_cache(
            &self.provider,
            self.api_key.as_deref(),
            &RequestContext {
                system: &self.session.meta.system,
                tools: if plain_summary {
                    &[]
                } else {
                    &self.session.meta.tools
                },
                history,
                session_id: self.session.id(),
                max_output_tokens: max_output,
            },
            &self.response_cache,
        )
    }

    /// A turn streams updates and starts calls as they finish. A summary
    /// neither runs tools nor yields to steering, and gets the full first wait.
    async fn sample(
        &mut self,
        stop: &CancellationToken,
        request: &HttpRequest,
        kind: RequestKind<'_>,
    ) -> Result<(SampleEnd, Assistant), String> {
        let number = self.session.mark_sent();
        let heavy = heavy_thinking(&self.provider);
        let thinking = self.observed_thinking_stream;
        let (first_token, mut runner) = match kind {
            RequestKind::Turn { attempt, runner } => {
                self.emit(Event::Request { number });
                (
                    self.limits.first_token_timeout(heavy, thinking, attempt),
                    Some(runner),
                )
            }
            RequestKind::Summary => (self.limits.idle_timeout(), None),
        };
        let turn = runner.is_some();
        let timeouts = StreamTimeouts {
            first_token,
            stream_idle: self.limits.stream_idle_timeout(heavy, thinking),
        };
        let interrupted = async {
            tokio::select! {
                biased;
                _ = stop.cancelled() => Signal::Stop,
                _ = self.control.steered(), if turn => Signal::Steer,
            }
        };
        let mut parser = provider::parser(self.provider.protocol);
        let sent = Instant::now();
        let (mut first, mut thought) = (None, false);
        let mut end = stream_reply(
            transport::prepare(&self.client, request, self.role == tools::Role::Child),
            timeouts,
            self.provider.protocol,
            parser.as_mut(),
            interrupted,
            |update| {
                let Some(runner) = &mut runner else { return };
                first.get_or_insert_with(|| sent.elapsed());
                match update {
                    Update::Text(text) => self.emit(Event::TextDelta { text }),
                    Update::Thinking(text) => {
                        thought |= !text.trim().is_empty();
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
        self.observed_thinking_stream |= thought;
        if turn && matches!(end, SampleEnd::Complete) {
            self.response_cache.baseline = parser.response_id().map(str::to_owned);
        }
        let usage = parser.usage();
        let metrics = usage.filter(|_| turn).map(|usage| Metrics {
            input: usage.input,
            cached: usage.cached,
            output: usage.output,
            reasoning: usage.reasoning,
            wait_ms: first.map(|first| first.as_millis() as u64),
            total_ms: sent.elapsed().as_millis() as u64,
            thought,
        });
        if let Some(usage) = usage.filter(|u| u.input > 0 || u.output > 0) {
            // A compaction request does not describe the conversation's size.
            self.record_usage(usage, turn)?;
        }
        let slots = parser.slots();
        let (reason, blocks) = match end {
            SampleEnd::Complete => (parser.stop(), slots.collect(Keep::All)),
            SampleEnd::Cut(_) => (StopReason::Cut, slots.collect(Keep::FinishedAndText)),
            SampleEnd::Failed(_) if turn && slots.has_finished_content() => {
                (StopReason::Cut, slots.collect(Keep::Finished))
            }
            SampleEnd::Failed(_) => (StopReason::Cut, Vec::new()),
        };
        if turn
            && matches!(reason, StopReason::EndTurn | StopReason::ToolUse)
            && !has_substance(&blocks)
        {
            end = SampleEnd::Failed(ProviderError::transient(
                "the server returned an empty reply",
            ));
        }
        let reply = Assistant {
            protocol: self.provider.protocol,
            model: self.provider.model.clone(),
            effort: self
                .response_cache
                .effort(&self.provider)
                .map(str::to_owned),
            blocks,
            stop: reason,
            interrupted: !matches!(end, SampleEnd::Complete),
            metrics,
        };
        Ok((end, reply))
    }

    /// Manual compaction while nothing is running. Messages sent meanwhile
    /// become the next turn.
    pub async fn compact_now(&mut self) -> Result<(), CompactError> {
        let stop = self.control.begin_turn();
        let result = self.compact_history(&stop, CompactReason::Manual).await;
        self.control.end_turn();
        result
    }

    /// Replaces the history with a summary. A steering message does not cut
    /// this short; a stop does. On failure the history is untouched.
    async fn compact_history(
        &mut self,
        stop: &CancellationToken,
        reason: CompactReason,
    ) -> Result<(), CompactError> {
        if self.session.history().is_empty() {
            return Err(CompactError::Failed("there is nothing to compact".into()));
        }
        self.take_target().map_err(CompactError::Failed)?;
        self.emit(Event::CompactStart);
        let result = self.summarize(stop, reason).await.and_then(|mut summary| {
            if let Some(update) = self.rules_update() {
                summary.push_str("\n\n");
                summary.push_str(&update);
            }
            if self.role == tools::Role::Child {
                summary.push_str("\nYou are a child session. Send results or blockers via send_message to parent.");
            }
            let models = self.session.known_models();
            if self.role != tools::Role::Standalone && models != prompt::parse_models_from_system(&self.session.meta.system) {
                summary.push_str("\n\n");
                summary.push_str(&prompt::models_updated_notice(models));
            }
            let instructions = self.session.instructions();
            let room = self.capacity().saturating_sub(self.prefix_tokens);
            let reserve = self.provider.max_output_tokens.min(room / 2);
            let entry = compact::summary_entry(
                self.session.history(),
                &summary,
                StillInEffect {
                    instructions: (instructions != self.session.meta.instructions)
                        .then_some(instructions),
                    tasks: self.toolbox.tasks.running_lines(),
                    mid_task: reason != CompactReason::Manual,
                },
                self.session.batch(),
                room - reserve,
            );
            if compact::estimate_tokens(std::slice::from_ref(&entry)) >= room {
                return Err(CompactError::Failed(
                    "The summary and active instructions leave no room for a reply. Original history kept; choose a larger context window.".into()
                ));
            }
            self.session
                .compact(vec![entry])
                .map_err(|error| CompactError::Failed(storage(error)))?;
            self.response_cache.baseline = None;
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

    async fn summarize(
        &mut self,
        stop: &CancellationToken,
        reason: CompactReason,
    ) -> Result<String, CompactError> {
        let mut failures = 0u32;
        let capacity = self.capacity();
        let room = capacity.saturating_sub(self.prefix_tokens);
        let mut decode = self.provider.max_output_tokens;
        if room == 0 || decode == 0 {
            return Err(CompactError::Failed("System instructions and tools leave no room for a summary. Choose a larger context window.".into()));
        }
        let prompt = compact::text_tokens(compact::PROMPT) + 16;
        let system = compact::text_tokens(&self.session.meta.system);
        // Keep enough source material even if the configured output exceeds the window.
        // This reserve sizes the transcript only; the actual input determines output room.
        let reserve = decode.min(room.div_ceil(2));
        let plain_limit = capacity
            .saturating_sub(system + prompt + reserve + 64)
            .saturating_mul(2) as usize;
        let available = capacity.saturating_sub(self.input_tokens().saturating_add(prompt));
        let mut text_budget =
            (reason == CompactReason::Overflow || available < decode).then_some(plain_limit);
        let transcript = std::cell::OnceCell::new();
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
            };
            // Normally the request only appends to what was already sent.
            let history = match text_budget {
                None => {
                    let mut history = self.session.history().to_vec();
                    history.push(ask(compact::PROMPT.into()));
                    history
                }
                Some(budget) => {
                    let full = transcript
                        .get_or_init(|| compact::transcript(self.session.history(), plain_limit));
                    let excerpt = crate::util::truncate_middle(full, budget);
                    let excerpt = excerpt.as_deref().unwrap_or(full);
                    text_budget = Some(budget.min(excerpt.chars().count()));
                    vec![ask(format!(
                        "{}\n\n# The conversation\n\n{excerpt}",
                        compact::PROMPT
                    ))]
                }
            };
            // A character cap is not a token cap (especially for non-ASCII input).
            if let Some(budget) = text_budget {
                let input = system + compact::estimate_tokens(&history);
                let available = capacity.saturating_sub(input);
                if available < reserve.min(decode) || budget == 0 {
                    if budget < 2 {
                        return Err(CompactError::Failed(
                            "No room for the summary prompt in this context window.".into(),
                        ));
                    }
                    text_budget = Some(budget / 2);
                    continue;
                }
                decode = decode.min(available);
            }
            let request = self.request(&history, decode, text_budget.is_some());
            let (end, reply) = self
                .sample(stop, &request, RequestKind::Summary)
                .await
                .map_err(CompactError::Failed)?;
            let error = match end {
                SampleEnd::Cut(_) => return Err(CompactError::Stopped),
                SampleEnd::Failed(error) => {
                    if self
                        .response_cache
                        .rejected(&self.provider, &request.body, &error)
                    {
                        continue;
                    }
                    error
                }
                SampleEnd::Complete => {
                    if reply.tool_calls().next().is_some() {
                        return Err(CompactError::Failed(
                            "the model called a tool instead of writing a summary".into(),
                        ));
                    }
                    let text = reply.text();
                    if reply.stop != StopReason::EndTurn || text.trim().is_empty() {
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
                    if let Some(budget) = text_budget {
                        // Tokenizers and relay limits differ. Reduce BOTH sides of the
                        // request, even if the transcript is already shorter than the cap.
                        if budget <= 128 && decode <= 256 {
                            return Err(CompactError::Failed(error.message));
                        }
                        decode = decode.min((decode / 2).max(256));
                        text_budget = Some((budget / 2).max(128).min(budget));
                    } else {
                        text_budget = Some(plain_limit);
                    }
                }
                ErrorKind::Transient => {
                    let wait = self
                        .schedule_retry(&mut failures, error)
                        .map_err(CompactError::Failed)?;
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
    let extra = &provider.extra_body;
    [
        extra.get("output_config").and_then(|o| o.get("effort")),
        extra.get("reasoning").and_then(|o| o.get("effort")),
        extra.get("reasoning_effort"),
        extra
            .get("generationConfig")
            .and_then(|o| o.pointer("/thinkingConfig/thinkingLevel")),
    ]
    .into_iter()
    .flatten()
    .filter_map(serde_json::Value::as_str)
    .any(|level| {
        ["high", "xhigh", "max", "deep"]
            .iter()
            .any(|heavy| level.eq_ignore_ascii_case(heavy))
    })
}

/// Whether the model has lately shown its thinking. A block with no words in it
/// (thinking the service keeps to itself) does not count: such a model is silent
/// while it thinks, and must be waited for.
fn model_streams_thinking(history: &[Entry], model: &str) -> bool {
    history.iter().rev().take(24).any(|entry| {
        matches!(
            entry,
            Entry::Assistant(reply)
                if reply.model == model
                    && reply.blocks.iter().any(|block| matches!(
                        &block.body,
                        BlockBody::Thinking { text } if !text.trim().is_empty()
                    ))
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
    prepare: impl Future<Output = Result<reqwest::RequestBuilder, ProviderError>>,
    timeouts: StreamTimeouts,
    protocol: Protocol,
    parser: &mut dyn Parser,
    interrupted: impl Future<Output = Signal>,
    mut on_update: impl FnMut(Update),
) -> SampleEnd {
    tokio::pin!(interrupted);
    // Waiting for a local upload slot is cancellable and must not trigger a network retry.
    let builder = tokio::select! {
        biased;
        signal = &mut interrupted => return SampleEnd::Cut(signal),
        result = prepare => match result {
            Ok(builder) => builder,
            Err(error) => return SampleEnd::Failed(error),
        },
    };
    let mut window = timeouts.first_token;
    let mut deadline = tokio::time::Instant::now() + window;
    let mut stream = tokio::select! {
        biased;
        signal = &mut interrupted => return SampleEnd::Cut(signal),
        stream = transport::send(builder, window) => match stream {
            Ok(stream) => stream,
            Err(error) => return SampleEnd::Failed(error),
        },
    };
    let mut updates = Vec::new();
    loop {
        let next = if parser.is_complete() {
            // Only usage can still be on its way; nothing is left to cut.
            match tokio::time::timeout(TRAILING_USAGE_WAIT, stream.next()).await {
                Ok(Ok(Some(event))) => event,
                _ => return SampleEnd::Complete,
            }
        } else {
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
        let progressed = parser.is_complete()
            || updates.iter().any(|update| match update {
                Update::Text(text) | Update::Thinking(text) => !text.trim().is_empty(),
                Update::ToolArgs { .. } | Update::ToolCall(_) => true,
            });
        updates.drain(..).for_each(&mut on_update);
        if let Err(error) = result {
            return SampleEnd::Failed(error);
        }
        if progressed {
            window = timeouts.stream_idle;
            deadline = tokio::time::Instant::now() + window;
        }
        if parser.is_complete() && (next.data == "[DONE]" || protocol != Protocol::OpenaiChat) {
            return SampleEnd::Complete;
        }
    }
}

/// Sends `Interrupted` exactly once if the turn was stopped.
#[derive(Clone)]
struct StopReport {
    stop: CancellationToken,
    events: UnboundedSender<Event>,
    sent: Arc<Once>,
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
        if self.stop.is_cancelled() {
            // Concurrent callers wait until the event is out.
            self.sent.call_once(|| {
                let _ = self.events.send(Event::Interrupted);
            });
        }
    }
}

/// Runs a reply's calls while it is still arriving. Reads may overlap; every
/// other call waits for all calls before it.
struct Runner {
    context: CallContext,
    handles: Vec<(String, JoinHandle<ToolOutput>)>,
    last_exclusive: Option<CancellationToken>,
    since_exclusive: Vec<CancellationToken>,
}

impl Runner {
    fn new(context: CallContext) -> Self {
        Runner {
            context,
            handles: Vec::new(),
            last_exclusive: None,
            since_exclusive: Vec::new(),
        }
    }

    fn start(&mut self, call: ToolCall) {
        let id = call.id.clone();
        let handle = self.spawn(call);
        self.handles.push((id, handle));
    }

    fn spawn(&mut self, call: ToolCall) -> JoinHandle<ToolOutput> {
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
        tokio::spawn(async move {
            let _done = done.drop_guard();
            for earlier in after {
                earlier.cancelled().await;
            }
            if context.stop.is_cancelled() {
                return ToolOutput::error(tools::NOT_RUN);
            }
            let _ = context.events.send(Event::ToolStart {
                id: call.id.clone(),
                name: call.name.clone(),
                summary: tools::summary(&call),
            });
            let output = tools::run(&call, &context).await;
            let _ = context.events.send(Event::ToolEnd {
                id: call.id,
                name: call.name,
                is_error: output.is_error,
                output: output.output.clone(),
            });
            output
        })
    }

    /// The results for `calls`, in their order.
    async fn finish(mut self, calls: Vec<ToolCall>) -> Vec<(ToolCall, ToolOutput)> {
        let mut results = Vec::with_capacity(calls.len());
        for call in calls {
            let handle = match self.handles.iter().position(|(id, _)| *id == call.id) {
                Some(position) => self.handles.remove(position).1,
                // The call is in the reply but was never reported complete.
                None => self.spawn(call.clone()),
            };
            let output = handle
                .await
                .unwrap_or_else(|error| ToolOutput::error(format!("the tool failed: {error}")));
            results.push((call, output));
        }
        // Calls left out of the reply still finish before the loop goes on.
        for (_, handle) in self.handles {
            let _ = handle.await;
        }
        results
    }
}

#[cfg(test)]
mod cache_probe;

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn probe_target(
        level: &str,
        speed: &str,
    ) -> Result<crate::daemon::hub::Target, String> {
        let id = std::env::var("IRIS_PROBE_MODEL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .ok_or("set IRIS_PROBE_MODEL")?;
        let hub = crate::daemon::hub::Hub::new(crate::home::Home::from_env().map_err(storage)?);
        let config = hub.config().map_err(|_| "Iris configuration unavailable")?;
        let mut candidates = config
            .providers
            .iter()
            .filter(|(_, p)| p.model == id || p.listed(&id).is_some());
        let (name, _) = candidates.next().ok_or("model not configured")?;
        if candidates.next().is_some() {
            return Err("model ID is ambiguous".into());
        }
        hub.target(name, &id, level, speed)
            .map_err(|_| "model unavailable".into())
    }

    /// Opt in with IRIS_PROBE_MODEL=<configured id>. Only synthetic input;
    /// no user history, MCP, project files or tool execution.
    #[tokio::test]
    #[ignore = "sends synthetic requests to an explicitly selected model"]
    async fn live_tool_choices() -> Result<(), String> {
        let target = probe_target("", "")?;
        let p = &target.provider;
        let (id, name) = (p.model.clone(), &target.name);
        let set = tools::Toolset::for_provider(p);
        let system = prompt::prompt_for(
            std::path::Path::new("/project"),
            false,
            "",
            set == tools::Toolset::Codex,
            true,
        );
        let specs = tools::available(set, tools::Role::Root, p, false);
        let client = transport::client(&p.base_url)?;
        let timeout = Duration::from_secs(60);
        let routing_only = std::env::var_os("IRIS_PROBE_ROUTING_ONLY").is_some();
        let mut failures = 0;
        for (case, text) in [
            (
                "job",
                "在项目根目录立即后台运行 cargo build，不需要交互。只在退出时通知我，不做定时进度检查。",
            ),
            (
                "service",
                "在当前目录启动常驻服务 npm run dev，立即返回，首次看到 Listening on 或 Ready 时通知我。",
            ),
            (
                "once",
                "只在 30 分钟后提醒我一次，不要创建重复定时任务。若不支持请直接说明，不用其他方法。",
            ),
            (
                "spawn",
                "请直接派一个全新子会话只读检查 README 的错别字，不要复制历史，沿用当前模型，使用低思考强度，完成后向父会话回报。",
            ),
            (
                "scope",
                "只列出当前会话的后台命令中仍在运行的那些，不要查询其他会话。",
            ),
            (
                "by-title",
                "子会话 review-7 正在检查启动流程。请让它顺便确认首次启动和重启的行为是否一致，然后向我所在的父会话回报。只负责传话。",
            ),
            (
                "follow-up",
                "子会话（会话 ID：65aa724ab1f20-512-1）正在检查启动流程。请让它顺便确认首次启动和重启的行为是否一致，然后向我所在的父会话回报。只负责传话。",
            ),
            (
                "resume",
                "刚才我中断了对话，构建命令的编号是 17。先帮我确认它现在的状态，不要重新构建。",
            ),
        ] {
            if routing_only && !matches!(case, "by-title" | "follow-up") {
                continue;
            }
            let input = Entry::User {
                text: text.into(),
                kind: UserKind::Input,
                batch: 0,
                images: vec![],
            };
            let request = provider::build_request(
                p,
                target.api_key.as_deref(),
                &RequestContext {
                    system: &system,
                    tools: &specs,
                    history: &[input],
                    session_id: &crate::util::new_id(),
                    max_output_tokens: p.max_output_tokens.min(1024),
                },
            );
            let mut parser = provider::parser(p.protocol);
            let end = stream_reply(
                transport::prepare(&client, &request, false),
                StreamTimeouts {
                    first_token: timeout,
                    stream_idle: timeout,
                },
                p.protocol,
                parser.as_mut(),
                std::future::pending(),
                |_| {},
            )
            .await;
            if let SampleEnd::Failed(error) = end {
                return Err(format!(
                    "{case}: {:?} provider error (details withheld)",
                    error.kind
                ));
            }
            let blocks = parser.slots().collect(Keep::All);
            let calls: Vec<_> = blocks.iter().filter_map(Block::as_tool_call).collect();
            let pass = match (case, calls.as_slice()) {
                ("once", []) => {
                    parser.stop() == StopReason::EndTurn
                        && blocks.iter().any(
                            |b| matches!(&b.body,BlockBody::Text{text} if !text.trim().is_empty()),
                        )
                }
                (_, [call]) => {
                    let a = tools::checked_arguments(call)
                        .map_err(|_| format!("{case}: invalid arguments"))?;
                    let immediate = a["wait_ms"] == 0 && a["interactive"] != true;
                    match (case, call.name.as_str()) {
                        ("job", "exec_command") => {
                            immediate
                                && a["command"] == "cargo build"
                                && a["kind"] != "service"
                                && a["check_in_ms"] == 0
                                && a["wake_on"].as_array().is_none_or(Vec::is_empty)
                        }
                        ("service", "exec_command") => {
                            immediate
                                && a["command"] == "npm run dev"
                                && a["kind"] == "service"
                                && a["wake_on"].as_array().is_some_and(|patterns| {
                                    ["Ready", "Listening on"]
                                        .iter()
                                        .all(|s| patterns.iter().any(|v| v == s))
                                })
                        }
                        ("spawn", "spawn_session") => {
                            a["fork"] != true
                                && a["effort"] == "low"
                                && a.get("model").is_none_or(|m| m == "inherit" || m == &id)
                                && a.get("provider")
                                    .is_none_or(|v| v == "inherit" || v == name)
                        }
                        ("scope", "list_tasks") => a["state"] == "running" && a.get("id").is_none(),
                        ("by-title", "list_sessions") => {
                            a["all"] != true && a.get("scope").is_none_or(|v| v == "tree")
                        }
                        ("follow-up", "send_message") => a["to"] == "65aa724ab1f20-512-1",
                        ("resume", "list_tasks") => a["id"] == 17 && a.get("state").is_none(),
                        _ => false,
                    }
                }
                _ => false,
            };
            eprintln!(
                "{case}: tools={:?}, input={:?}, expected behavior: {pass}",
                calls
                    .iter()
                    .filter_map(|call| specs.iter().find(|s| s.name == call.name).map(|s| &s.name))
                    .collect::<Vec<_>>(),
                parser.usage().map(|u| u.input)
            );
            failures += usize::from(!pass);
        }
        assert_eq!(failures, 0);
        Ok(())
    }

    #[test]
    fn only_thinking_shown_in_words_counts_as_streamed() {
        let reply = |thought: &str| {
            Entry::Assistant(Assistant {
                protocol: Protocol::Anthropic,
                model: "m".into(),
                effort: None,
                blocks: vec![Block::thinking(thought, None), Block::text("ok", None)],
                stop: StopReason::EndTurn,
                interrupted: false,
                metrics: None,
            })
        };
        assert!(!model_streams_thinking(&[reply("")], "m"));
        assert!(!model_streams_thinking(&[reply(" \n")], "m"));
        assert!(model_streams_thinking(&[reply("hm")], "m"));
        assert!(!model_streams_thinking(&[reply("hm")], "another"));
    }
}
