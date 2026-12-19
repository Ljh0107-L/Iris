//! The tools the model can call.

mod arguments;
pub mod cron;
mod dialog;
pub mod files;
pub mod patch;
pub mod process;
mod search;
pub mod sessions;
mod specs;
mod web;

use std::path::PathBuf;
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
use crate::message::{Image, Protocol, ToolCall};
use crate::provider::Usage;
use crate::skills::Skill;
use crate::tasks::{Tasks, Watch};
use crate::util::{self, lock};
use process::{Process, Processes, WaitEnd};

/// How long a command may hold the turn before it moves to the background.
const DEFAULT_COMMAND_WAIT_MS: u64 = 30_000;
const MAX_COMMAND_WAIT_MS: u64 = 120_000;
const DEFAULT_POLL_WAIT_MS: u64 = 5_000;
/// A command the user typed is theirs to wait for.
const USER_COMMAND_WAIT: Duration = Duration::from_secs(600);

pub use specs::{NEED_THE_APP, NOT_FOR_CHILDREN, REMOVED, Toolset, specs, specs_for};
pub(crate) use specs::{Role, available};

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
        Self::with_images(output, Vec::new())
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
    /// The conversation these tools belong to.
    pub session_id: String,
    /// Effective local permissions, even when a wire prefix retains extra declarations.
    pub(crate) offered: Mutex<Option<Vec<String>>>,
    /// Daemon-backed session tree operations (first-class persistent sessions).
    sessions: Mutex<Option<Arc<dyn sessions::SessionTree>>>,
    /// Daemon-backed cron schedule operations (Agent self-wake-ups).
    crons: Mutex<Option<Arc<dyn cron::CronService>>>,
    /// What runs in the background.
    pub tasks: Arc<Tasks>,
    /// The entry the reply to the request under way is kept as: a fork ends
    /// before it.
    request_entry: std::sync::atomic::AtomicU64,
    /// The model in use, for requests tools make themselves.
    pub model: Mutex<(Provider, Option<String>)>,
    /// Token use of those requests, not yet recorded.
    pub spending: Mutex<Vec<(Protocol, String, Usage)>>,
    /// Shared by searches running in parallel in this turn.
    search_failures: std::sync::atomic::AtomicUsize,
}

impl Toolbox {
    /// Files and commands only: no skills or servers.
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
            session_id: String::new(),
            offered: Mutex::default(),
            sessions: Mutex::default(),
            crons: Mutex::default(),
            tasks: Arc::default(),
            request_entry: Default::default(),
            model: Mutex::new((provider, None)),
            spending: Mutex::default(),
            search_failures: Default::default(),
        }
    }

    pub fn set_session_tree(&self, tree: Arc<dyn sessions::SessionTree>) {
        *lock(&self.sessions) = Some(tree);
    }

    pub fn session_tree(&self) -> Option<Arc<dyn sessions::SessionTree>> {
        lock(&self.sessions).clone()
    }

    pub fn set_cron_service(&self, service: Arc<dyn cron::CronService>) {
        *lock(&self.crons) = Some(service);
    }

    pub fn cron_service(&self) -> Option<Arc<dyn cron::CronService>> {
        lock(&self.crons).clone()
    }

    pub fn model(&self) -> (Provider, Option<String>) {
        lock(&self.model).clone()
    }

    pub(crate) fn reset_search_failures(&self) {
        self.search_failures
            .store(0, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn set_model(&self, provider: Provider, api_key: Option<String>) {
        *lock(&self.model) = (provider, api_key);
    }

    pub(crate) fn request_entry(&self) -> u64 {
        self.request_entry
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub(crate) fn set_request_entry(&self, entry: u64) {
        self.request_entry
            .store(entry, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn spent(&self, protocol: Protocol, model: &str, usage: Usage) {
        lock(&self.spending).push((protocol, model.to_string(), usage));
    }

    pub fn take_spending(&self) -> Vec<(Protocol, String, Usage)> {
        std::mem::take(&mut *lock(&self.spending))
    }

    /// Ends every command and server this conversation started.
    pub fn shut_down(&self) {
        self.tasks.shut_down();
        self.processes.kill_all();
        self.mcp.close();
    }

    /// Update restart: keeps detachable non-interactive background commands alive
    /// so the replacement `irisd` binary can re-adopt them.
    pub fn shut_down_preserving_tasks(&self) {
        self.tasks.shut_down();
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
    std::iter::once(&arguments["path"])
        .chain(arguments["paths"].as_array().into_iter().flatten())
        .filter_map(Value::as_str)
        .filter(|path| !path.trim().is_empty())
        .map(str::to_owned)
        .collect()
}

async fn read_file_or_images(
    name: &str,
    arguments: Value,
    context: &CallContext,
) -> Result<ToolOutput, ToolOutput> {
    let path = match name {
        "read_file" => Some(required(&arguments, "path")?.to_owned()),
        _ => None,
    };
    let permit = tokio::select! {
        _ = context.stop.cancelled() => return Err(ToolOutput::error(NOT_RUN)),
        permit = IMAGE_WORKERS.acquire() => permit.ok(),
    };
    let toolbox = context.toolbox.clone();
    let stop = context.stop.clone();
    let allow_images = lock(&toolbox.model).0.supports_images();
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let number = |key: &str| arguments[key].as_u64().map(|value| value as usize);
        match path {
            Some(path) => files::read_or_image(
                &toolbox.seen,
                &toolbox.cwd.join(&path),
                &path,
                number("offset"),
                number("limit"),
                toolbox.max_output_chars,
                allow_images,
            ),
            None => files::view_images(
                &toolbox.cwd,
                &image_paths(&arguments),
                allow_images,
                Some(&stop),
            ),
        }
    })
    .await
    .map_err(|e| ToolOutput::error(format!("{name} failed: {e}")))
}

fn required<'a>(arguments: &'a Value, key: &str) -> Result<&'a str, ToolOutput> {
    arguments[key]
        .as_str()
        .ok_or_else(|| ToolOutput::error(format!("missing required string argument `{key}`")))
}

pub(crate) fn checked_arguments(call: &ToolCall) -> Result<Value, String> {
    let mut args = call.parsed()?;
    arguments::check(&call.name, &mut args)?;
    Ok(args)
}

pub async fn run(call: &ToolCall, context: &CallContext) -> ToolOutput {
    if lock(&context.toolbox.offered)
        .as_ref()
        .is_some_and(|names| !names.contains(&call.name))
    {
        if call.name == "reparent_session" {
            return ToolOutput::error("only the root session may call reparent_session");
        }
        return ToolOutput::error(format!(
            "there is no tool named `{}` in this session",
            call.name
        ));
    }
    let arguments = match checked_arguments(call) {
        Ok(arguments) => arguments,
        Err(error) => return ToolOutput::error(error),
    };
    match dispatch(call, arguments, context).await {
        Ok(output) | Err(output) => output,
    }
}

async fn dispatch(
    call: &ToolCall,
    args: Value,
    context: &CallContext,
) -> Result<ToolOutput, ToolOutput> {
    let arguments = &args;
    let toolbox = &context.toolbox;
    let path = || required(arguments, "path").map(|path| toolbox.cwd.join(path));
    Ok(match call.name.as_str() {
        name @ ("read_file" | "view_image") => read_file_or_images(name, args, context).await?,
        "write_file" => {
            let (path, content) = (path()?, required(arguments, "content")?);
            toolbox
                .journal
                .track_call(std::slice::from_ref(&path), Some(&call.id), || {
                    files::write(&toolbox.seen, &path, content, arguments["mode"].as_str())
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
                .track_call(std::slice::from_ref(&path), Some(&call.id), || {
                    files::edit(
                        &toolbox.seen,
                        &path,
                        old,
                        new,
                        all,
                        arguments["expected_matches"].as_u64(),
                    )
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
        "write_command" | "write_stdin" => write_command(call, arguments, context).await?,
        "list_tasks" => ToolOutput::ok(
            toolbox
                .tasks
                .describe(arguments["id"].as_u64(), arguments["state"].as_str()),
        ),
        "update_plan" => dialog::update_plan(arguments),
        "ask_user" => dialog::ask_user(call, arguments, context).await,
        "web_fetch" => web::fetch(arguments, context).await,
        "web_search" => web::search(arguments, context).await,
        "spawn_session" => sessions::spawn(arguments, context).await.into(),
        "send_message" => sessions::send_message(arguments, context).await.into(),
        "view_chat" => sessions::view(arguments, context).await.into(),
        "stop_session" => sessions::stop(arguments, context).await.into(),
        "list_sessions" => sessions::list(arguments, context).into(),
        "update_session_meta" => sessions::update_meta(arguments, context).await.into(),
        "delete_session" => sessions::delete(arguments, context).await.into(),
        "reparent_session" => sessions::reparent(arguments, context).await.into(),
        "cron_create" => cron::create(arguments, context).await.into(),
        "cron_list" => cron::list(arguments, context).into(),
        "cron_delete" => cron::delete(arguments, context).await.into(),
        "skill" => crate::skills::load(&toolbox.skills, required(arguments, "name")?).into(),
        name if name.starts_with("mcp__") => {
            tokio::select! {
                _ = context.stop.cancelled() => ToolOutput::error(NOT_RUN),
                result = toolbox.mcp.call(name, args) => match result {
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
            if process.exit().is_none() {
                return Err(ToolOutput::error(
                    "Termination requested; process exit not confirmed.",
                ));
            }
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
            .unwrap_or(default),
    )
}

/// A status line followed by the output not yet reported.
fn finish(process: &Process, status: &str, max_chars: usize) -> String {
    let output = process.take_unread();
    let body = match util::truncate_middle(&output, max_chars) {
        Some(cut) => format!(
            "{cut}\n\n[shown: {max_chars} characters] [full output: {}]",
            process.log.display()
        ),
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
    process: &Arc<Process>,
    limit: Duration,
    arguments: &Value,
    context: &CallContext,
    watch: Option<Watch>,
) -> ToolOutput {
    let max_chars = output_limit(arguments, context);
    let end = if limit.is_zero() {
        WaitEnd::TimedOut
    } else {
        process
            .wait(limit, &context.stop, &context.control, |chunk| {
                let _ = context.events.send(Event::CommandOutput {
                    id: call.id.clone(),
                    chunk,
                });
            })
            .await
    };
    let id = process.id;
    let log = process.log.display();
    // The user reads the result of their own command, so it speaks to them
    // as well as to the model.
    let users = call.name == "shell";
    let still_running = |why: &str| {
        let label = if context.toolbox.codex {
            "session ID"
        } else {
            "id"
        };
        let mut status = if users {
            format!("Still running in the background as command {id}.")
        } else {
            format!("{why} It runs in the background with {label} {id}.")
        };
        if let Some(policy) = &watch
            && !users
        {
            let kind = if policy.keeps_running {
                "service"
            } else {
                "job"
            };
            let wait = if context.toolbox.codex {
                "yield_time_ms"
            } else {
                "wait_ms"
            };
            status.push_str(&format!(" {kind}; {wait}={}; interactive={}; check_in_ms={}; wake_on={:?}. Exit will be reported.",
                limit.as_millis(), arguments["interactive"] == true, policy.check_in_ms.unwrap_or_default(), policy.wake_on));
        }
        let output = finish(process, &format!("{status} Full output: {log}"), max_chars);
        // A process may exit between taking its output and registering the
        // watcher. Once we return a running ID its exit must still be delivered.
        if let Some(watch) = watch {
            context.toolbox.tasks.add_command(process.clone(), watch);
        }
        ToolOutput::ok(output)
    };
    match (end, process.exit()) {
        (_, Some(code)) => {
            // This result is how the model learns of the end.
            process.claim_exit();
            context.toolbox.tasks.told(&id.to_string());
            exit_output(process, code, max_chars)
        }
        (WaitEnd::Steered, None) => {
            still_running("Returned early because the user sent a message.")
        }
        (WaitEnd::Stopped, None) => {
            still_running("The user interrupted the turn while you were waiting.")
        }
        (WaitEnd::TimedOut, None) if call.name == "exec_command" => {
            still_running("Started as a background task.")
        }
        (WaitEnd::TimedOut | WaitEnd::Exited, None) => {
            still_running(&format!("Waited {} ms.", limit.as_millis()))
        }
    }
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
        Some(dir) => toolbox.cwd.join(dir),
        None => toolbox.cwd.clone(),
    };
    if !cwd.is_dir() {
        return Err(ToolOutput::error(format!(
            "{} is not a directory",
            cwd.display()
        )));
    }
    let service = arguments["kind"] == "service";
    let check = arguments["check_in_ms"].as_u64();
    let watch = Watch {
        title: arguments["description"].as_str().map(str::to_owned),
        keeps_running: service,
        check_in_ms: Some(check.unwrap_or_else(|| {
            if service {
                0
            } else {
                toolbox.tasks.check_in().as_millis() as u64
            }
        })),
        wake_on: arguments["wake_on"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        users: false,
    };
    let process = toolbox
        .processes
        .spawn(
            command,
            &cwd,
            &toolbox.outputs,
            arguments["interactive"] == true,
        )
        .map_err(|error| ToolOutput::error(format!("could not start the command: {error}")))?;
    let default = if toolbox.codex {
        DEFAULT_YIELD_MS
    } else {
        DEFAULT_COMMAND_WAIT_MS
    };
    let limit = wait_limit(arguments, default);
    Ok(wait_and_report(call, &process, limit, arguments, context, Some(watch)).await)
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
    let watch = Watch {
        users: true,
        ..Watch::default()
    };
    wait_and_report(
        &call,
        &process,
        USER_COMMAND_WAIT,
        &Value::Null,
        context,
        Some(watch),
    )
    .await
}

async fn write_command(
    call: &ToolCall,
    arguments: &Value,
    context: &CallContext,
) -> Result<ToolOutput, ToolOutput> {
    let process = find(arguments, context)?;
    // Only Codex's write_stdin interprets Ctrl-C as an interrupt.
    let codex = call.name == "write_stdin";
    match arguments[if codex { "chars" } else { "input" }].as_str() {
        Some("\u{3}") if codex => process.interrupt(),
        Some(input) if !input.is_empty() => process
            .write_input(input)
            .await
            .map_err(|error| ToolOutput::error(format!("could not write input: {error}")))?,
        _ => {}
    }
    if arguments["close_input"] == true {
        process.close_input().await;
    }
    let limit = wait_limit(arguments, DEFAULT_POLL_WAIT_MS);
    // Stopping only ends the wait: the command is already in the background.
    Ok(wait_and_report(call, &process, limit, arguments, context, None).await)
}

/// How much output the model gets: it may ask for less than the limit.
fn output_limit(arguments: &Value, context: &CallContext) -> usize {
    let limit = context.toolbox.max_output_chars;
    arguments["max_output_tokens"]
        .as_u64()
        .map_or(limit, |tokens| {
            usize::try_from(tokens.saturating_mul(4))
                .unwrap_or(limit)
                .min(limit)
        })
}
