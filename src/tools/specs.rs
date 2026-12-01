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
            "List this conversation's background tasks, commands and subagents, with their ids and how they are doing.",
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
            "spawn_agent",
            SPAWN_AGENT,
            json!({
                "description": {"type": "string", "description": "A few words naming the task, in the user's language."},
                "prompt": {"type": "string", "description": "The task and what to report."},
                "type": {"type": "string", "description": "general (default), explore, review, fork, or a type listed in the system prompt."},
                "model": {"type": "string", "description": "Only when the user asked for a particular model."},
            }),
            &["description", "prompt"],
        ),
        spec(
            "send_agent",
            "Send a subagent more to do. One that has reported starts again with everything it did before; one still working gets the message before its next step.",
            json!({"id": {"type": "string"}, "message": {"type": "string"}}),
            &["id", "message"],
        ),
        spec(
            "stop_agent",
            "Stop a running subagent and the commands it started.",
            json!({"id": {"type": "string"}}),
            &["id"],
        ),
        spec(
            "skill",
            "Load the instructions of one of the skills listed in the system prompt.",
            json!({"name": {"type": "string"}}),
            &["name"],
        ),
    ]
}

/// Tools a subagent does not get: it works alone and starts no others.
pub const NOT_FOR_SUBAGENTS: [&str; 6] = [
    "spawn_agent",
    "send_agent",
    "stop_agent",
    "ask_user",
    "update_goal",
    "update_plan",
];

/// When to start a subagent, normally and with Ultra on. Both are here so
/// that switching Ultra leaves the tool list, and so the cache, as it was.
const SPAWN_AGENT: &str = "Start a subagent: a second agent that does one task in the background and reports back. You get its id at once; its report arrives later as task news, in a new turn if you have ended yours. Never poll for it, and never guess what it will say.

Normally, start one only when the user asks for subagents or parallel work, or when answering takes reading a lot of material of which you need just the conclusion. Otherwise do the work yourself: a subagent costs several times the tokens of doing it. Wanting to be thorough, or a task with several parts, is not a reason.

With Ultra on (you are told when it is): use subagents readily. When a task means reading ten or more files, or has three or more independent parts, run those parts in parallel. Before you finish a substantial change, have a fresh subagent review it: give it the acceptance criteria and the commands to run, and do not accept a pass that shows no evidence.

Types: general (the default) starts with a fresh context and all the file and command tools. explore starts fresh, has no editing tools and is told to change nothing; use it to search and read. review starts fresh with no editing tools and is an independent adversarial checker for a finished change: it reads the diff and files, may run the checks, and its report ends with exactly one verdict line, `VERDICT: PASS` or `VERDICT: FAIL` with the problems. Use review before reporting a substantial change (three or more files, backend or infrastructure) made by you or by another agent; your own self-check does not replace it. fork is a copy of you that has this whole conversation and shares your cache; use it when the task needs what you already know. The system prompt may list more.

A general or explore subagent sees none of this conversation, so brief it: the objective, what to report and in what form, where to look and what to use, and what is out of bounds. A fork only needs the task. Split work by what can be done independently, not by role (planner, implementer, tester). Subagents share your working directory: never run two at once that may edit the same files.";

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
