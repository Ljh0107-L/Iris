//! What the model is told about each tool. A conversation keeps the list it
//! started with.

use serde_json::{Value, json};

use crate::config::Provider;
use crate::message::Protocol;
use crate::provider::ToolSpec;

/// Which set of file and command tools a model gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Toolset {
    /// Separate read, write and edit tools.
    Standard,
    /// `apply_patch` and resumable commands, as Codex gives OpenAI's models.
    Codex,
}

impl Toolset {
    /// The `toolset` setting, or else the model's family.
    pub fn for_provider(provider: &Provider) -> Toolset {
        match provider.toolset.as_deref() {
            Some("codex") => return Toolset::Codex,
            Some("standard") => return Toolset::Standard,
            _ => {}
        }
        let openai = matches!(
            provider.protocol,
            Protocol::OpenaiResponses | Protocol::OpenaiChat
        );
        let model = provider.model.to_ascii_lowercase();
        let model = model.rsplit('/').next().unwrap_or_default();
        let reasoning = model
            .strip_prefix('o')
            .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()));
        if openai && (model.starts_with("gpt-") || model.starts_with("codex") || reasoning) {
            Toolset::Codex
        } else {
            Toolset::Standard
        }
    }
}

fn spec(name: &str, description: &str, properties: Value, required: &[&str]) -> ToolSpec {
    ToolSpec {
        name: name.into(),
        description: description.into(),
        parameters: json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        }),
    }
}

fn standard() -> Vec<ToolSpec> {
    vec![
        spec(
            "read_file",
            "Read a text file. Lines are returned with their numbers.",
            json!({
                "path": {"type": "string", "description": "Absolute, or relative to the working directory."},
                "offset": {"type": "integer", "description": "First line, counting from 1."},
                "limit": {"type": "integer", "description": "How many lines. Default 2000."},
            }),
            &["path"],
        ),
        spec(
            "write_file",
            "Create a file, or replace one you have read completely.",
            json!({
                "path": {"type": "string"},
                "content": {"type": "string"},
            }),
            &["path", "content"],
        ),
        spec(
            "edit_file",
            "Replace exact text in a file. old_string must match exactly and be unique unless replace_all is set.",
            json!({
                "path": {"type": "string"},
                "old_string": {"type": "string"},
                "new_string": {"type": "string"},
                "replace_all": {"type": "boolean"},
            }),
            &["path", "old_string", "new_string"],
        ),
        spec(
            "exec_command",
            "Run a shell command, in the foreground or, with background set, as a background task. Its input is empty unless interactive is set. If it has not ended after wait_ms, or the user sends a message or interrupts, it moves to the background and you get its id. When a command left in the background ends you are told, in a new turn if you have ended yours, so never poll or sleep to wait for it: do other work, or end your turn.",
            json!({
                "command": {"type": "string"},
                "description": {"type": "string", "description": "What the command does, in a few words, in the user's language. The user reads it in place of the command."},
                "workdir": {"type": "string", "description": "Default: the working directory."},
                "wait_ms": {"type": "integer", "description": "How long to wait before it moves to the background. Default 30000, at most 120000."},
                "background": {"type": "boolean", "description": "Run it as a background task: you get its id at once instead of waiting."},
                "keeps_running": {"type": "boolean", "description": "Set for a server, watcher or anything else meant to stay up. You are still told if it ends, but not woken to check on it."},
                "wake_on": {"type": "string", "description": "Text to watch the background output for, such as \"Listening on\". Separate alternatives with |. You are told the first time one appears."},
                "interactive": {"type": "boolean", "description": "Keep standard input open so you can type into it. Without this its input is empty."},
            }),
            &["command"],
        ),
        spec(
            "write_command",
            "Read new output from a running command, and optionally send input to an interactive one first. Not for waiting: you are told when a command ends.",
            json!({
                "id": {"type": "integer"},
                "input": {"type": "string", "description": "Text for the command's standard input. Include newlines."},
                "close_input": {"type": "boolean", "description": "Close standard input after writing."},
                "wait_ms": {"type": "integer", "description": "How long to wait for more output. Default 5000, at most 120000."},
            }),
            &["id"],
        ),
        spec(
            "stop_command",
            "Stop a running command and everything it started.",
            json!({"id": {"type": "integer"}}),
            &["id"],
        ),
    ]
}

fn codex() -> Vec<ToolSpec> {
    vec![
        spec(
            "exec_command",
            "Run a shell command, in the foreground or, with background set, as a background task. Its input is empty unless interactive is set. If it has not ended after yield_time_ms, or the user sends a message or interrupts, it moves to the background and you get a session ID. When a command left in the background ends you are told, in a new turn if you have ended yours, so never poll or sleep to wait for it: do other work, or end your turn.",
            json!({
                "cmd": {"type": "string", "description": "The shell command."},
                "description": {"type": "string", "description": "What the command does, in a few words, in the user's language. The user reads it in place of the command."},
                "workdir": {"type": "string", "description": "Default: the working directory."},
                "yield_time_ms": {"type": "integer", "description": "How long to wait before it moves to the background. Default 10000, at most 120000."},
                "background": {"type": "boolean", "description": "Run it as a background task: you get its id at once instead of waiting."},
                "keeps_running": {"type": "boolean", "description": "Set for a server, watcher or anything else meant to stay up. You are still told if it ends, but not woken to check on it."},
                "wake_on": {"type": "string", "description": "Text to watch the background output for, such as \"Listening on\". Separate alternatives with |. You are told the first time one appears."},
                "interactive": {"type": "boolean", "description": "Keep standard input open so you can type into it. Without this its input is empty."},
                "max_output_tokens": {"type": "integer", "description": "Longer output is cut in the middle."},
            }),
            &["cmd"],
        ),
        spec(
            "write_stdin",
            "Send characters to a running command and read its new output. With no characters, only read. Send \\u0003 to interrupt it.",
            json!({
                "session_id": {"type": "integer"},
                "chars": {"type": "string"},
                "yield_time_ms": {"type": "integer", "description": "How long to wait. Default 5000."},
                "max_output_tokens": {"type": "integer"},
            }),
            &["session_id"],
        ),
        spec(
            "apply_patch",
            "Edit files with a patch.\nThe patch starts with `*** Begin Patch` and ends with `*** End Patch`. Between them, one section per file: `*** Add File: path` followed by lines starting with `+`; `*** Delete File: path`; or `*** Update File: path`, optionally followed by `*** Move to: new path`, then chunks. A chunk starts with `@@`, optionally followed by a line that comes before the change (such as a function header), then lines starting with a space (unchanged), `-` (removed) or `+` (added). Give about three unchanged lines around each change. `*** End of File` marks a change at the end of the file. Paths are relative to the working directory.",
            json!({"input": {"type": "string", "description": "The whole patch."}}),
            &["input"],
        ),
    ]
}

/// The tools both sets share.
fn common() -> Vec<ToolSpec> {
    vec![
        spec(
            "update_plan",
            "Keep the task list the user sees. Use it for work with several steps: send the whole list each time, with at most one step in progress.",
            json!({
                "explanation": {"type": "string"},
                "plan": {"type": "array", "items": {
                    "type": "object",
                    "properties": {
                        "step": {"type": "string"},
                        "status": {"type": "string", "enum": ["pending", "in_progress", "completed"]},
                    },
                    "required": ["step", "status"],
                }},
            }),
            &["plan"],
        ),
        spec(
            "ask_user",
            "Ask the user when you cannot go on without a decision that is theirs to make. Offer options when you can; they may also type their own answer.",
            json!({
                "questions": {"type": "array", "description": "One to four questions.", "items": {
                    "type": "object",
                    "properties": {
                        "question": {"type": "string"},
                        "header": {"type": "string", "description": "A word or two."},
                        "options": {"type": "array", "items": {
                            "type": "object",
                            "properties": {"label": {"type": "string"}, "description": {"type": "string"}},
                            "required": ["label"],
                        }},
                        "multi_select": {"type": "boolean"},
                    },
                    "required": ["question"],
                }},
            }),
            &["questions"],
        ),
        spec(
            "update_goal",
            "Only while working toward a goal: say that it is reached, or that you cannot go on without the user.",
            json!({
                "status": {"type": "string", "enum": ["complete", "blocked"]},
                "summary": {"type": "string", "description": "What was done and how you checked it, or what is in the way."},
            }),
            &["status", "summary"],
        ),
        spec(
            "list_tasks",
            "List this session's background commands, with their ids and status.",
            json!({}),
            &[],
        ),
        spec(
            "grep_files",
            "Search file contents with a regular expression. Returns `path:line:line text` hits sorted by path and line. Skips hidden files and dependency/build directories (.git, node_modules, target and the like). Prefer this over shell grep or rg for searching the codebase.",
            json!({
                "pattern": {"type": "string", "description": "Regular expression to search for, e.g. `fn \\w+` or a literal like `TODO`."},
                "path": {"type": "string", "description": "Directory to search. Default: the working directory."},
                "glob": {"type": "string", "description": "Only search files whose relative path or name matches this glob, e.g. `*.rs` or `**/*.ts`."},
                "ignore_case": {"type": "boolean", "description": "Case-insensitive matching. Default false."},
                "hidden": {"type": "boolean", "description": "Include hidden files and directories. Default false."},
                "max_results": {"type": "integer", "description": "Maximum matches. Default 200, at most 1000."},
            }),
            &["pattern"],
        ),
        spec(
            "glob_files",
            "Find files by a glob pattern, e.g. `**/*.rs`, `*.toml` or `src/**`. Returns sorted paths relative to the working directory. Skips hidden files and dependency/build directories unless hidden is set.",
            json!({
                "pattern": {"type": "string", "description": "Glob: `*` matches within a name, `?` matches one character, `**` matches across directories."},
                "path": {"type": "string", "description": "Directory to search in. Default: the working directory."},
                "hidden": {"type": "boolean", "description": "Include hidden files and directories. Default false."},
                "max_results": {"type": "integer", "description": "Maximum files returned. Default 500, at most 2000."},
            }),
            &["pattern"],
        ),
        spec(
            "web_search",
            "Search the web.",
            json!({"query": {"type": "string"}}),
            &["query"],
        ),
        spec(
            "web_fetch",
            "Fetch a web page and read it as text.",
            json!({"url": {"type": "string"}}),
            &["url"],
        ),
        spec(
            "spawn_session",
            SPAWN_SESSION,
            json!({
                "title": {"type": "string", "description": "Short name for the child session (a few words, in the user's language)."},
                "description": {"type": "string", "description": "One-line summary of what this child session is responsible for."},
                "prompt": {"type": "string", "description": "The full task message to send to the child session, including what to report back."},
                "fork": {"type": "boolean", "description": "When true, copies this session's conversation history so the child starts with your context and shares prompt cache. Default false."},
                "provider": {"type": "string", "description": "Optional provider name from Available models; defaults to this session's provider."},
                "model": {"type": "string", "description": "Optional model id (from the chosen provider or any configured provider); defaults to this session's model."},
                "effort": {"type": "string", "enum": ["low", "medium", "high", "xhigh", "max"], "description": "Optional thinking effort level for the child session."},
            }),
            &["title", "prompt"],
        ),
        spec(
            "send_session",
            "Send a follow-up message to a child session. If it has finished, it resumes with its full history; if it is still running, it receives your message before its next step.",
            json!({
                "id": {"type": "string", "description": "The child session id."},
                "message": {"type": "string", "description": "The message to send."},
            }),
            &["id", "message"],
        ),
        spec(
            "stop_session",
            "Stop a running child session and the commands it started.",
            json!({"id": {"type": "string", "description": "The child session id."}}),
            &["id"],
        ),
        spec(
            "list_sessions",
            "List the sessions in the current session tree (ids, parent_ids, titles, descriptions, models and states).",
            json!({}),
            &[],
        ),
        spec(
            "skill",
            "Load the instructions of one of the skills listed in the system prompt.",
            json!({"name": {"type": "string"}}),
            &["name"],
        ),
    ]
}

/// Tools a child session running in standalone fallback mode does not get.
/// In daemon mode, child sessions are full first-class sessions that can nest.
pub const NOT_FOR_SUBAGENTS: [&str; 2] = ["ask_user", "update_goal"];

const SPAWN_SESSION: &str = "Create and start a child session in the background. Every child is a full first-class session (there are no agent types): it has its own persistent history, full tool access, can spawn further child sessions (up to depth 4), and can run on any configured provider/model.

You get its session id immediately; its final reply arrives later as a session report (starting a new turn if you have ended yours). Never poll or wait with sleep: carry on with independent work, or end your turn.

Set `fork: true` when the child needs your current conversation context (and to share prompt cache). Otherwise give it a complete, self-contained `prompt` (objective, paths, constraints, and what to report). Split work by independent scope; child sessions share the working directory, so do not run two at once that edit the same files.

Use `provider`, `model`, and `effort` when a task benefits from a different model (e.g. a faster model for narrow checks or a stronger model for deep analysis).";

/// The built-in tools of a set.
pub fn specs_for(toolset: Toolset) -> Vec<ToolSpec> {
    let mut specs = match toolset {
        Toolset::Standard => standard(),
        Toolset::Codex => codex(),
    };
    specs.extend(common());
    specs
}

pub fn specs() -> Vec<ToolSpec> {
    specs_for(Toolset::Standard)
}
