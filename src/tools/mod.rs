//! The tools the model can call.

pub mod cron;
mod dialog;
pub mod files;
pub mod patch;
pub mod process;
mod search;
pub mod share;
mod specs;
pub mod subagent;
mod web;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use tokio::sync::Semaphore;
use tokio::sync::mpsc::UnboundedSender;
use tokio_util::sync::CancellationToken;

use crate::config::Provider;
use crate::control::Control;
use crate::event::Event;
use crate::journal::Journal;
use crate::mcp;
use crate::message::{Entry, Image, Protocol, ToolCall};
use crate::provider::Usage;
use crate::skills::Skill;
use crate::tasks::{Tasks, Watch};
use crate::util;
use process::{Process, Processes, WaitEnd};

/// How long a command may hold the turn before it moves to the background.
const DEFAULT_COMMAND_WAIT_MS: u64 = 30_000;
const MAX_COMMAND_WAIT_MS: u64 = 120_000;
const DEFAULT_POLL_WAIT_MS: u64 = 5_000;
const BACKGROUND_START: Duration = Duration::from_millis(500);
/// A command the user typed is theirs to wait for.
const USER_COMMAND_WAIT: Duration = Duration::from_secs(600);

pub use specs::{NOT_FOR_SUBAGENTS, Toolset, specs, specs_for};

const DEFAULT_YIELD_MS: u64 = 10_000;
pub const NOT_RUN: &str = "Not run: the user stopped the turn before this call started.";

#[derive(Debug, Clone, PartialEq)]
pub struct ToolOutput {
    pub output: String,
    pub is_error: bool,
    pub images: Vec<Image>,
}

impl ToolOutput {
    pub fn ok(output: impl Into<String>) -> Self {
        ToolOutput {
            output: output.into(),
            is_error: false,
            images: Vec::new(),
        }
    }

    pub fn with_images(output: impl Into<String>, images: Vec<Image>) -> Self {
        ToolOutput {
            output: output.into(),
            is_error: false,
            images,
        }
    }

    pub fn error(output: impl Into<String>) -> Self {
        ToolOutput {
            output: output.into(),
            is_error: true,
            images: Vec::new(),
        }
    }
}

impl From<Result<String, String>> for ToolOutput {
    fn from(result: Result<String, String>) -> Self {
        match result {
            Ok(text) => ToolOutput::ok(text),
            Err(text) => ToolOutput::error(text),
        }
    }
}

/// What every tool call of a session shares.
pub struct Toolbox {
    pub cwd: PathBuf,
    pub outputs: PathBuf,
    pub max_output_chars: usize,
    pub seen: files::Seen,
    pub processes: Processes,
    /// Keeps what files were before they were changed.
    pub journal: Arc<Journal>,
    /// Commands are described the way Codex describes them.
    pub codex: bool,
    pub skills: Vec<Skill>,
    pub mcp: Arc<mcp::Servers>,
    /// What a child session starts from. `None` where there can be none.
    pub parent: Option<subagent::Parent>,
    /// Daemon-backed session tree operations (first-class persistent sessions).
    sessions: Mutex<Option<Arc<dyn subagent::SessionTree>>>,
    /// Daemon-backed cron schedule operations (Agent self-wake-ups).
    crons: Mutex<Option<Arc<dyn cron::CronService>>>,
    /// Daemon-backed whole-host Web Share controls (owner turns only).
    share: Mutex<Option<Arc<dyn share::ShareService>>>,
    /// What runs in the background.
    pub tasks: Arc<Tasks>,
    /// The history and instructions of the request under way, which a fork
    /// starts from.
    sent: Mutex<(Vec<Entry>, String)>,
    /// The model in use, for requests tools make themselves.
    pub model: Mutex<(Provider, Option<String>)>,
    /// Token use of those requests, not yet recorded.
    pub spending: Mutex<Vec<(Protocol, String, Usage)>>,
    /// Shared by searches running in parallel in this turn.
    search_failures: std::sync::atomic::AtomicUsize,
}

impl Toolbox {
    /// Files and commands only: no skills, servers or subagents.
    pub fn new(
        cwd: PathBuf,
        outputs: PathBuf,
        max_output_chars: usize,
        hidden_env: Vec<String>,
        provider: Provider,
    ) -> Toolbox {
        Toolbox {
            journal: Arc::new(Journal::new(outputs.join("changes"))),
            mcp: Arc::new(mcp::Servers::new(
                Default::default(),
                cwd.clone(),
                hidden_env.clone(),
            )),
            processes: Processes::new(hidden_env),
            cwd,
            outputs,
            max_output_chars,
            seen: files::Seen::default(),
            codex: false,
            skills: Vec::new(),
            parent: None,
            sessions: Mutex::default(),
            crons: Mutex::default(),
            share: Mutex::default(),
            tasks: Arc::default(),
            sent: Mutex::default(),
            model: Mutex::new((provider, None)),
            spending: Mutex::default(),
            search_failures: Default::default(),
        }
    }

    pub fn set_session_tree(&self, tree: Arc<dyn subagent::SessionTree>) {
        *self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(tree);
    }

    pub fn session_tree(&self) -> Option<Arc<dyn subagent::SessionTree>> {
        self.sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn set_cron_service(&self, service: Arc<dyn cron::CronService>) {
        *self
            .crons
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(service);
    }

    pub fn cron_service(&self) -> Option<Arc<dyn cron::CronService>> {
        self.crons
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn set_share_service(&self, service: Arc<dyn share::ShareService>) {
        *self
            .share
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(service);
    }

    pub fn share_service(&self) -> Option<Arc<dyn share::ShareService>> {
        self.share
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn model(&self) -> (Provider, Option<String>) {
        self.model
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub(crate) fn reset_search_failures(&self) {
        self.search_failures
            .store(0, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn set_model(&self, provider: Provider, api_key: Option<String>) {
        *self
            .model
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = (provider, api_key);
    }

    pub(crate) fn sent(&self) -> (Vec<Entry>, String) {
        self.sent
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub(crate) fn set_sent(&self, history: Vec<Entry>, instructions: String) {
        *self
            .sent
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = (history, instructions);
    }

    pub fn spent(&self, protocol: Protocol, model: &str, usage: Usage) {
        self.spending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push((protocol, model.to_string(), usage));
    }

    pub fn take_spending(&self) -> Vec<(Protocol, String, Usage)> {
        std::mem::take(
            &mut *self
                .spending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }

    /// Ends every command, subagent and server this conversation started.
    pub fn shut_down(&self) {
        self.tasks.shut_down();
        self.processes.kill_all();
        self.mcp.close();
    }

    /// Update restart: keeps detachable non-interactive background commands alive
    /// so the replacement `irisd` binary can re-adopt them.
    pub fn shut_down_preserving_tasks(&self) {
        self.tasks.shut_down_preserving_commands();
        self.processes.preserve_detachable();
        self.mcp.close();
    }
}

/// What one call additionally needs.
#[derive(Clone)]
pub struct CallContext {
    pub toolbox: Arc<Toolbox>,
    pub control: Control,
    pub stop: CancellationToken,
    pub events: UnboundedSender<Event>,
    /// The subagent making the call, if it is not the conversation's agent.
    pub from: Option<String>,
    /// True when the active turn was initiated or steered by a shared web visitor.
    pub from_web: bool,
}

/// Whether a call may run alongside others like it.
pub fn runs_in_parallel(name: &str) -> bool {
    matches!(
        name,
        "read_file" | "view_image" | "web_fetch" | "web_search" | "grep_files" | "glob_files"
    )
}

/// The command an `exec_command` call runs, in either toolset's spelling.
pub fn command_argument(arguments: &Value) -> Option<&str> {
    arguments["command"]
        .as_str()
        .or_else(|| arguments["cmd"].as_str())
}

/// One line saying what a call does.
pub fn summary(call: &ToolCall) -> String {
    let arguments = call.parsed().unwrap_or_default();
    if call.name == "apply_patch" {
        let paths = arguments["input"]
            .as_str()
            .and_then(|input| patch::paths(input).ok());
        return paths.unwrap_or_default().join(", ");
    }
    if call.name == "view_image" {
        let paths = image_paths(&arguments);
        if paths.len() > 1 {
            return format!("{} images", paths.len());
        }
        if let Some(first) = paths.first() {
            return first.clone();
        }
    }
    let text = [
        "command",
        "cmd",
        "description",
        "pattern",
        "path",
        "url",
        "query",
        "name",
        "id",
        "session_id",
    ]
    .iter()
    .find_map(|key| match &arguments[*key] {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    })
    .unwrap_or_default();
    let mut line: String = text
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(120)
        .collect();
    if line.len() < text.len() {
        line.push('…');
    }
    line
}

/// Bounds concurrent CPU-heavy image decoding/resizing on blocking worker threads.
static IMAGE_WORKERS: Semaphore = Semaphore::const_new(4);

fn image_paths(arguments: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(single) = arguments["path"].as_str()
        && !single.trim().is_empty()
    {
        out.push(single.to_string());
    }
    if let Some(list) = arguments["paths"].as_array() {
        for item in list {
            if let Some(path) = item.as_str()
                && !path.trim().is_empty()
            {
                out.push(path.to_string());
            }
        }
    }
    out
}

fn required<'a>(arguments: &'a Value, key: &str) -> Result<&'a str, ToolOutput> {
    arguments[key]
        .as_str()
        .ok_or_else(|| ToolOutput::error(format!("missing required string argument `{key}`")))
}

fn resolve(cwd: &Path, path: &str) -> PathBuf {
    let path = Path::new(path);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    }
}

pub async fn run(call: &ToolCall, context: &CallContext) -> ToolOutput {
    let arguments = match call.parsed() {
        Ok(arguments) => arguments,
        Err(error) => return ToolOutput::error(error),
    };
    match dispatch(call, &arguments, context).await {
        Ok(output) | Err(output) => output,
    }
}

async fn dispatch(
    call: &ToolCall,
    arguments: &Value,
    context: &CallContext,
) -> Result<ToolOutput, ToolOutput> {
    let toolbox = &context.toolbox;
    // A fork has the same tool list as the original, to share its cache.
    if context.from.is_some() && NOT_FOR_SUBAGENTS.contains(&call.name.as_str()) {
        return Err(ToolOutput::error(format!(
            "a subagent cannot use {}",
            call.name
        )));
    }
    let path = || required(arguments, "path").map(|path| resolve(&toolbox.cwd, path));
    let number = |key: &str| arguments[key].as_u64().map(|value| value as usize);
    let allow_images = toolbox.model().0.supports_images();
    Ok(match call.name.as_str() {
        "read_file" => {
            let raw_path = required(arguments, "path")?.to_string();
            let resolved = resolve(&toolbox.cwd, &raw_path);
            let offset = number("offset");
            let limit = number("limit");
            let max_chars = toolbox.max_output_chars;
            let toolbox_clone = toolbox.clone();
            let _permit = tokio::select! {
                _ = context.stop.cancelled() => return Ok(ToolOutput::error(NOT_RUN)),
                permit = IMAGE_WORKERS.acquire() => permit.ok(),
            };
            tokio::task::spawn_blocking(move || {
                files::read_or_image(
                    &toolbox_clone.seen,
                    &resolved,
                    &raw_path,
                    offset,
                    limit,
                    max_chars,
                    allow_images,
                )
            })
            .await
            .unwrap_or_else(|e| ToolOutput::error(format!("read_file failed: {e}")))
        }
        "view_image" => {
            let paths = image_paths(arguments);
            let cwd = toolbox.cwd.clone();
            let stop = context.stop.clone();
            let _permit = tokio::select! {
                _ = context.stop.cancelled() => return Ok(ToolOutput::error(NOT_RUN)),
                permit = IMAGE_WORKERS.acquire() => permit.ok(),
            };
            tokio::task::spawn_blocking(move || {
                files::view_images(&cwd, &paths, allow_images, Some(&stop))
            })
            .await
            .unwrap_or_else(|e| ToolOutput::error(format!("view_image failed: {e}")))
        }
        "write_file" => {
            let (path, content) = (path()?, required(arguments, "content")?);
            toolbox
                .journal
                .track(std::slice::from_ref(&path), || {
                    files::write(&toolbox.seen, &path, content)
                })
                .into()
        }
        "edit_file" => {
            let path = path()?;
            let old = required(arguments, "old_string")?;
            let new = required(arguments, "new_string")?;
            let all = arguments["replace_all"].as_bool().unwrap_or(false);
            toolbox
                .journal
                .track(std::slice::from_ref(&path), || {
                    files::edit(&toolbox.seen, &path, old, new, all)
                })
                .into()
        }
        "apply_patch" => patch::apply(
            &toolbox.cwd,
            required(arguments, "input")?,
            &toolbox.journal,
        )
        .into(),
        "grep_files" => search::grep_files(arguments, &toolbox.cwd, toolbox.max_output_chars),
        "glob_files" => search::glob_files(arguments, &toolbox.cwd, toolbox.max_output_chars),
        "exec_command" => exec_command(call, arguments, context).await?,
        "write_command" => write_command(call, arguments, context).await?,
        "write_stdin" => write_stdin(call, arguments, context).await?,
        "list_tasks" => ToolOutput::ok(toolbox.tasks.describe()),
        "update_plan" => dialog::update_plan(arguments),
        "ask_user" => dialog::ask_user(call, arguments, context).await,
        "update_goal" => {
            let status = required(arguments, "status")?;
            let summary = arguments["summary"].as_str().unwrap_or_default();
            context.control.report_goal(status, summary).into()
        }
        "web_fetch" => web::fetch(arguments, context).await,
        "web_search" => web::search(arguments, context).await,
        "spawn_session" => subagent::spawn(arguments, context).await.into(),
        "send_session" => subagent::send(arguments, context).await.into(),
        "stop_session" => subagent::stop(arguments, context).await.into(),
        "list_sessions" => ToolOutput::ok(subagent::list(context)),
        "update_session_meta" => subagent::update_meta(arguments, context).await.into(),
        "delete_session" => subagent::delete(arguments, context).await.into(),
        "reparent_session" => subagent::reparent(arguments, context).await.into(),
        "cron_create" => cron::create(arguments, context).await.into(),
        "cron_list" => ToolOutput::ok(cron::list(context)),
        "cron_delete" => cron::delete(arguments, context).await.into(),
        "share_status" => share::status(context).into(),
        "share_start" => share::start(arguments, context).await.into(),
        "share_manage" => share::manage(arguments, context).await.into(),
        "skill" => crate::skills::load(&toolbox.skills, required(arguments, "name")?).into(),
        name if name.starts_with("mcp__") => {
            tokio::select! {
                _ = context.stop.cancelled() => ToolOutput::error(NOT_RUN),
                result = toolbox.mcp.call(name, arguments.clone()) => match result {
                    Ok((text, images, is_error)) => {
                        let text = util::truncate_middle(&text, toolbox.max_output_chars)
                            .unwrap_or(text);
                        // Keep images in ToolOutput for history/UI; provider wire prep strips
                        // them cleanly when targeting a text-only (`images = false`) model.
                        ToolOutput { output: text, is_error, images }
                    }
                    Err(error) => ToolOutput::error(error),
                },
            }
        }
        "stop_command" => {
            let process = find(arguments, context)?;
            toolbox.tasks.stopping_by_model(&process.id.to_string());
            process.kill().await;
            process.claim_exit();
            let output = finish(&process, "Stopped.", toolbox.max_output_chars);
            ToolOutput::ok(output)
        }
        other => ToolOutput::error(format!("there is no tool named `{other}`")),
    })
}

fn find(arguments: &Value, context: &CallContext) -> Result<Arc<Process>, ToolOutput> {
    let id = arguments["id"]
        .as_u64()
        .or_else(|| arguments["session_id"].as_u64())
        .and_then(|id| u32::try_from(id).ok())
        .ok_or_else(|| ToolOutput::error("missing required integer argument `id`"))?;
    context
        .toolbox
        .processes
        .get(id)
        .ok_or_else(|| ToolOutput::error(format!("there is no command with id {id}")))
}

/// How long a call may wait: never long enough to stall the conversation.
fn wait_limit(arguments: &Value, default: u64) -> Duration {
    Duration::from_millis(
        arguments["wait_ms"]
            .as_u64()
            .or_else(|| arguments["yield_time_ms"].as_u64())
            .unwrap_or(default)
            .clamp(process::MIN_WAIT.as_millis() as u64, MAX_COMMAND_WAIT_MS),
    )
}

/// A status line followed by the output not yet reported.
fn finish(process: &Process, status: &str, max_chars: usize) -> String {
    let output = process.take_unread();
    let body = match util::truncate_middle(&output, max_chars) {
        Some(cut) => format!("{cut}\n\n[full output: {}]", process.log.display()),
        None if output.is_empty() => "(no new output)".to_string(),
        None => output,
    };
    format!("{status}\n\n{body}")
}

/// Commands for which exit code 1 is an answer, not a failure.
pub(crate) fn exit_one_is_normal(command: &str) -> bool {
    let last = command
        .rsplit(['|', ';', '&', '\n'])
        .find(|part| !part.trim().is_empty())
        .unwrap_or_default();
    let mut words = last.split_whitespace();
    match words.next() {
        Some("grep" | "rg" | "egrep" | "fgrep" | "find" | "diff" | "test" | "[") => true,
        Some("git") => matches!(words.next(), Some("diff" | "grep")),
        _ => false,
    }
}

fn exit_output(process: &Process, code: Option<i32>, max_chars: usize) -> ToolOutput {
    let status = match code {
        Some(code) => format!("Exit code: {code}"),
        None => "Ended by a signal.".to_string(),
    };
    let failed = match code {
        Some(0) => false,
        Some(1) => !exit_one_is_normal(&process.command),
        _ => true,
    };
    ToolOutput {
        output: finish(process, &status, max_chars),
        is_error: failed,
        images: Vec::new(),
    }
}

async fn wait_and_report(
    call: &ToolCall,
    process: &Process,
    limit: Duration,
    max_chars: usize,
    context: &CallContext,
) -> (WaitEnd, ToolOutput) {
    let end = process
        .wait(limit, &context.stop, &context.control, |chunk| {
            let _ = context.events.send(Event::CommandOutput {
                id: call.id.clone(),
                chunk,
            });
        })
        .await;
    let id = process.id;
    let log = process.log.display();
    // The user reads the result of their own command, so it speaks to them
    // as well as to the model.
    let users = call.name == "shell";
    let still_running = |why: &str| {
        if users {
            let status =
                format!("Still running in the background as command {id}. Full output: {log}");
            return ToolOutput::ok(finish(process, &status, max_chars));
        }
        let how = if context.toolbox.codex {
            format!(
                "It runs in the background with session ID {id}. You will be told when it ends, so do not poll or sleep for it. write_stdin reads more; send \\u0003 to interrupt it."
            )
        } else {
            format!(
                "It runs in the background with id {id}. You will be told when it ends, so do not poll or sleep for it. write_command reads more; stop_command ends it."
            )
        };
        let status = format!("{why} {how} Full output: {log}");
        ToolOutput::ok(finish(process, &status, max_chars))
    };
    let output = match (end, process.exit()) {
        (_, Some(code)) => {
            // This result is how the model learns of the end.
            process.claim_exit();
            context.toolbox.tasks.told(&id.to_string());
            exit_output(process, code, max_chars)
        }
        (WaitEnd::Steered, None) => {
            still_running("Returned early because the user sent a message.")
        }
        (WaitEnd::Stopped, None) => still_running(
            "The user interrupted the turn while you were waiting. The command was NOT stopped.",
        ),
        (WaitEnd::TimedOut | WaitEnd::Exited, None) => {
            still_running(&format!("Not finished after {} ms.", limit.as_millis()))
        }
    };
    (end, output)
}

async fn exec_command(
    call: &ToolCall,
    arguments: &Value,
    context: &CallContext,
) -> Result<ToolOutput, ToolOutput> {
    let command = command_argument(arguments)
        .ok_or_else(|| ToolOutput::error("missing required string argument `command`"))?;
    let toolbox = &context.toolbox;
    let cwd = match arguments["workdir"].as_str() {
        Some(dir) => resolve(&toolbox.cwd, dir),
        None => toolbox.cwd.clone(),
    };
    if !cwd.is_dir() {
        return Err(ToolOutput::error(format!(
            "{} is not a directory",
            cwd.display()
        )));
    }
    let flag = |key: &str| arguments[key].as_bool().unwrap_or(false);
    let process = toolbox
        .processes
        .spawn(command, &cwd, &toolbox.outputs, flag("interactive"))
        .map_err(|error| ToolOutput::error(format!("could not start the command: {error}")))?;
    let default = if toolbox.codex {
        DEFAULT_YIELD_MS
    } else {
        DEFAULT_COMMAND_WAIT_MS
    };
    // One sent to the background is watched just long enough to show that
    // it started.
    let background = flag("background");
    let limit = if background {
        BACKGROUND_START
    } else {
        wait_limit(arguments, default)
    };
    let (end, mut output) = wait_and_report(
        call,
        &process,
        limit,
        output_limit(arguments, context),
        context,
    )
    .await;
    if background && end == WaitEnd::TimedOut && process.exit().is_none() {
        let waited = format!("Not finished after {} ms.", limit.as_millis());
        output.output = output
            .output
            .replacen(&waited, "Started as a background task.", 1);
    }
    // Whatever ended the wait, a command still running carries on.
    if process.exit().is_none() {
        let text = |key: &str| arguments[key].as_str().map(str::to_string);
        toolbox.tasks.add_command(
            process,
            Watch {
                title: text("description"),
                keeps_running: flag("keeps_running"),
                wake_on: text("wake_on"),
                users: false,
            },
        );
    }
    Ok(output)
}

/// A command the user typed with `!`: it is waited for until they stop
/// waiting, and then carries on in the background.
pub async fn run_user_command(command: &str, id: &str, context: &CallContext) -> ToolOutput {
    let toolbox = &context.toolbox;
    let process = match toolbox
        .processes
        .spawn(command, &toolbox.cwd, &toolbox.outputs, false)
    {
        Ok(process) => process,
        Err(error) => return ToolOutput::error(format!("could not start the command: {error}")),
    };
    let call = ToolCall {
        id: id.to_string(),
        name: "shell".into(),
        arguments: String::new(),
    };
    let (_, output) = wait_and_report(
        &call,
        &process,
        USER_COMMAND_WAIT,
        context.toolbox.max_output_chars,
        context,
    )
    .await;
    if process.exit().is_none() {
        toolbox.tasks.add_command(
            process,
            Watch {
                users: true,
                ..Watch::default()
            },
        );
    }
    output
}

async fn write_command(
    call: &ToolCall,
    arguments: &Value,
    context: &CallContext,
) -> Result<ToolOutput, ToolOutput> {
    let process = find(arguments, context)?;
    if let Some(input) = arguments["input"].as_str()
        && !input.is_empty()
    {
        process
            .write_input(input)
            .await
            .map_err(|error| ToolOutput::error(format!("could not write input: {error}")))?;
    }
    if arguments["close_input"].as_bool().unwrap_or(false) {
        process.close_input().await;
    }
    let limit = wait_limit(arguments, DEFAULT_POLL_WAIT_MS);
    // Stopping only ends the wait: the command is already in the background.
    let max_chars = output_limit(arguments, context);
    Ok(wait_and_report(call, &process, limit, max_chars, context)
        .await
        .1)
}

/// Codex's `write_stdin`, over the same commands.
async fn write_stdin(
    call: &ToolCall,
    arguments: &Value,
    context: &CallContext,
) -> Result<ToolOutput, ToolOutput> {
    let process = find(arguments, context)?;
    match arguments["chars"].as_str() {
        Some("\u{3}") => process.interrupt(),
        Some(chars) if !chars.is_empty() => process
            .write_input(chars)
            .await
            .map_err(|error| ToolOutput::error(format!("could not write input: {error}")))?,
        _ => {}
    }
    let limit = wait_limit(arguments, DEFAULT_POLL_WAIT_MS);
    let max_chars = output_limit(arguments, context);
    Ok(wait_and_report(call, &process, limit, max_chars, context)
        .await
        .1)
}

/// How much output the model gets: it may ask for less than the limit.
fn output_limit(arguments: &Value, context: &CallContext) -> usize {
    let limit = context.toolbox.max_output_chars;
    arguments["max_output_tokens"]
        .as_u64()
        .map_or(limit, |tokens| {
            usize::try_from(tokens.saturating_mul(4))
                .unwrap_or(limit)
                .clamp(limit.min(1_000), limit)
        })
}
