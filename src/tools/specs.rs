//! A session keeps its command dialect. Capabilities follow its role and model.

use serde_json::{Value, json};

use crate::config::Provider;
use crate::message::Protocol;
use crate::provider::ToolSpec;

use super::{DEFAULT_COMMAND_WAIT_MS, DEFAULT_POLL_WAIT_MS, DEFAULT_YIELD_MS, MAX_COMMAND_WAIT_MS};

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

fn exec_command(toolset: Toolset) -> ToolSpec {
    let (command, wait, default, read) = match toolset {
        Toolset::Standard => (
            "command",
            "wait_ms",
            DEFAULT_COMMAND_WAIT_MS,
            "write_command",
        ),
        Toolset::Codex => ("cmd", "yield_time_ms", DEFAULT_YIELD_MS, "write_stdin"),
    };
    let properties = json!({
        (command): {"type": "string","minLength":1},
        "description": {"type": "string", "description": "What the command does, in a few words, in the user's language. The user reads it in place of the command."},
        "workdir": {"type":"string","description":"Absolute or relative to the session directory (default .). Each call starts fresh."},
        (wait): wait_field(default),
        "kind": {"type":"string","enum":["job","service"],"description":"job (default) finishes; service stays up and skips progress checks. Both report exit."},
        "check_in_ms": {"type":"integer","minimum":0,"maximum":86400000,"description":"Job progress reminder base interval: omit to inherit, 0 to disable, or 1000–86400000 ms. Services only accept 0. Independent of exit notifications."},
        "wake_on": {"type":"array","items":{"type":"string","minLength":1},"description":"Notify once on the first single-line literal match in new background output. Check initial output too. [] disables."},
        "interactive": {"type": "boolean", "description": "Keep stdin open for later input. Default false."},
        "max_output_tokens": output_field(),
    });
    spec(
        "exec_command",
        &format!(
            include_str!("../prompt/exec_command.md"),
            wait = wait,
            read = read
        ),
        properties,
        &[command],
    )
}

fn wait_field(default: u64) -> Value {
    json!({"type":"integer","minimum":0,"maximum":MAX_COMMAND_WAIT_MS,
        "description":format!("Maximum time this call waits in ms. 0 returns immediately. Default {default}.")})
}

fn output_field() -> Value {
    json!({"type":"integer","minimum":1,"description":"Optional output budget, estimated at 4 characters/token, capped by the session."})
}

fn stop_command() -> ToolSpec {
    spec(
        "stop_command",
        "Terminate the process group for a command in this session. Use the ID from exec_command or list_tasks. When several jobs have similar titles, check the command line first. Read the termination result before launching a replacement that needs the same port or files.",
        json!({"id":{"type":"integer","minimum":1,"description":"Numeric command ID from exec_command."}}),
        &["id"],
    )
}

fn standard() -> Vec<ToolSpec> {
    vec![
        spec(
            "read_file",
            "Read a text file or an image (PNG, JPEG, GIF, WebP). Text lines are returned with their numbers; images are returned visually.",
            json!({
                "path": {"type": "string", "description": "Absolute, or relative to the working directory."},
                "offset": {"type": "integer", "minimum":1,"description": "First line, counting from 1 (text files only)."},
                "limit": {"type": "integer", "minimum":1,"description": "How many lines. Default 2000 (text files only)."},
            }),
            &["path"],
        ),
        spec(
            "write_file",
            "Create a file, or replace one you have read completely.",
            json!({
                "path": {"type": "string"},
                "content": {"type": "string"},
                "mode": {"type":"string","enum":["create","replace"],"description":"Choose explicitly. create requires absence; replace requires a full, unchanged read. Omit for legacy auto-detection."},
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
                "expected_matches": {"type":"integer","minimum":1,"description":"Require this exact match count. For multiple matches also set replace_all=true."},
            }),
            &["path", "old_string", "new_string"],
        ),
        exec_command(Toolset::Standard),
        spec(
            "write_command",
            "Read new output from a command by id. Omit input for a read. For a command started with interactive=true, send input including a newline to submit a line, or set close_input=true for EOF. Use this when the next step depends on specific output. Iris delivers completion automatically.",
            json!({
                "id": {"type": "integer","minimum":1},
                "input": {"type": "string", "description": "Text for the command's standard input. Include newlines."},
                "close_input": {"type": "boolean", "description": "Close standard input after writing."},
                "wait_ms": wait_field(DEFAULT_POLL_WAIT_MS),
                "max_output_tokens": output_field(),
            }),
            &["id"],
        ),
        stop_command(),
    ]
}

fn codex() -> Vec<ToolSpec> {
    vec![
        exec_command(Toolset::Codex),
        spec(
            "write_stdin",
            "Read new output from a command. Use the numeric command ID as session_id. Omit chars for a read. For a command started with interactive=true, include a newline to submit a line, or set close_input=true for EOF. Send \\u0003 to interrupt the process. Iris delivers completion automatically.",
            json!({
                "session_id": {"type": "integer","minimum":1},
                "chars": {"type": "string"},
                "yield_time_ms": wait_field(DEFAULT_POLL_WAIT_MS),
                "close_input": {"type":"boolean","description":"Close stdin after writing."},
                "max_output_tokens": output_field(),
            }),
            &["session_id"],
        ),
        stop_command(),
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
            "Track meaningful milestones. Send the full list each time, with at most one step in progress.",
            json!({
                "explanation": {"type": "string"},
                "plan": {"type": "array", "items": {
                    "type": "object", "additionalProperties":false,
                    "properties": {
                        "step": {"type": "string","minLength":1},
                        "status": {"type": "string", "enum": super::dialog::PLAN_STATUSES},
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
                "questions": {"type": "array", "minItems":1,"maxItems":4, "items": {
                    "type": "object","additionalProperties":false,
                    "properties": {
                        "question": {"type": "string","minLength":1},
                        "header": {"type": "string", "description": "A word or two."},
                        "options": {"type": "array", "items": {
                            "type": "object","additionalProperties":false,
                            "properties": {"label": {"type": "string","minLength":1}, "description": {"type": "string"}},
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
            "list_tasks",
            "Inspect background commands in this session. Use state=\"running\" to see what's still active, id for one command, or omit filters for active and recently finished tasks. After an interruption or compaction, match the command line and ID to the work you plan to resume. Reuse an existing process when it's doing the requested work. Check the recorded status and log before retrying a failed command. For ordinary waiting, rely on the exit notification.",
            json!({"id":{"type":"integer","minimum":1},"state":{"type":"string","enum":["running","done","failed","stopped"]}}),
            &[],
        ),
        spec(
            "grep_files",
            "Search file contents with bundled ripgrep. Returns `path:line:line text` hits sorted by path and line. Respects .gitignore and .ignore; skips hidden files by default, dependencies, build directories and files over 2 MB. Prefer a narrow path and glob. The 30-second timeout applies to the whole search; max_results limits hits, not files scanned.",
            json!({
                "pattern": {"type": "string", "description": "Regular expression to search for, e.g. `fn \\w+` or a literal like `TODO`."},
                "path": {"type": "string", "description": "Directory to search. Default: the working directory."},
                "glob": {"type": "string", "description": "Only search files whose relative path or name matches this glob, e.g. `*.rs` or `**/*.ts`."},
                "ignore_case": {"type": "boolean", "description": "Case-insensitive matching. Default false."},
                "hidden": {"type": "boolean", "description": "Include hidden files and directories. Default false."},
                "max_results": {"type": "integer","minimum":1,"maximum":1000,"description": "Maximum matches. Default 200."},
            }),
            &["pattern"],
        ),
        spec(
            "glob_files",
            "Find files by glob within a directory. Respects .gitignore and .ignore. Hidden entries are optional; .git, node_modules, target, __pycache__, .venv and venv are skipped during traversal. Narrow path if the search times out after 30 seconds.",
            json!({
                "pattern": {"type": "string", "description": "Glob: `*` matches within a name, `?` matches one character, `**` matches across directories."},
                "path": {"type": "string", "description": "Directory to search in. Default: the working directory."},
                "hidden": {"type": "boolean", "description": "Include hidden files and directories. Default false."},
                "max_results": {"type": "integer","minimum":1,"maximum":2000,"description": "Maximum files returned. Default 500."},
            }),
            &["pattern"],
        ),
        spec(
            "view_image",
            "Inspect 1–8 local images (PNG, JPEG, GIF, WebP). Use an array even for one image.",
            json!({
                "paths": {"type": "array","minItems":1,"maxItems":8,"items":{"type":"string","minLength":1}},
            }),
            &["paths"],
        ),
        spec(
            "web_search",
            "Search through the current model service and return sources. Write a standalone query using public terms only. Two consecutive failures pause search for this turn.",
            json!({"query": {"type": "string","minLength":1},"max_output_tokens":output_field()}),
            &["query"],
        ),
        spec(
            "web_fetch",
            "Fetch a web page and read it as text.",
            json!({"url": {"type": "string","minLength":1},"max_output_tokens":output_field()}),
            &["url"],
        ),
        spec(
            "spawn_session",
            include_str!("../prompt/spawn_session.md"),
            json!({
                "title": {"type":"string","minLength":1,"maxLength":120,"description":"Short name in the user's language."},
                "prompt": {"type": "string", "description": "The full task message for the child session, including what you want reported back to you with send_message."},
                "fork": {"type":"boolean","description":"true copies conversation history up to this request. false (default) starts with only your assignment. Both share the project."},
                "provider": {"type":"string","minLength":1,"description":"Configured provider or inherit. Omit to resolve by model."},
                "model": {"type":"string","minLength":1,"description":"Configured model ID or inherit. Omit for parent's model or the new provider's default."},
                "effort": {"type":"string","enum":["inherit","default","low","medium","high","xhigh","max"],"description":"Omit to inherit on the same model or use the target default."},
                "speed": {"type":"string","enum":["inherit","default","fast","ultrafast"],"description":"Cannot exceed the parent's paid tier. Omit to inherit on the same model or use the target default."},
            }),
            &["title", "prompt"],
        ),
        spec(
            "send_message",
            include_str!("../prompt/send_message.md"),
            json!({
                "to": {"type": "string", "description": "Use the exact session ID supplied by the user, spawn_session or list_sessions. Use `parent` for the session that started this one."},
                "message": {"type": "string", "description": "The whole message. The recipient sees only this text, so include every detail it needs."},
            }),
            &["to", "message"],
        ),
        spec(
            "view_chat",
            "Read a session in your tree when its work is relevant, or another local session the user asks about. The other session continues undisturbed. Returns the latest messages and tool calls in chronological order. To read earlier entries, pass the first entry number as `before`.",
            json!({
                "id": {"type": "string", "description": "The session id."},
                "limit": {"type": "integer","minimum":1,"maximum":200,"description": "How many entries at most. Default 30."},
                "before": {"type": "integer", "description": "Only entries before this entry number."},
            }),
            &["id"],
        ),
        spec(
            "stop_session",
            "Interrupt a running descendant's current turn. Its commands and descendants keep running. To stop a command owned by a child, ask that session to stop it by ID and report the result.",
            json!({"id": {"type": "string", "description": "The child session id."}}),
            &["id"],
        ),
        spec(
            "list_sessions",
            "Look up a session by title or check the session tree. For a child named 'Parser review', call list_sessions with {\"scope\":\"tree\"} and match its title. If several match, use the parent and task to identify the right one. With a known ID, go straight to send_message.",
            json!({"scope":{"type":"string","enum":["tree","all"],"description":"tree (default) covers this session's entire tree, including children and siblings. Choose all only when the user asks to search beyond this tree; it includes archived sessions."},"all":{"type":"boolean","description":"Legacy alias; prefer scope."}}),
            &[],
        ),
        spec(
            "update_session_meta",
            "Rename this session or a descendant without interrupting it. Keep titles short.",
            json!({
                "id": {"type": "string","minLength":1,"description": "Descendant ID or self (default)."},
                "title": {"type": "string","minLength":1,"maxLength":120},
            }),
            &["title"],
        ),
        spec(
            "delete_session",
            "Permanently delete a descendant subtree including its history and schedules. Use only when the user explicitly requests deletion of that subtree. Check the target and its descendants with list_sessions first.",
            json!({
                "id": {"type": "string", "description": "Descendant session id to delete (from list_sessions or spawn_session)."},
            }),
            &["id"],
        ),
        spec(
            "reparent_session",
            "Root session only: move an existing descendant session under a new parent within your tree without stopping or interrupting it. Nobody is told by itself: send_message the new parent and the moved session if they need to know. The resulting tree must stay within 5 levels (depth 0 root through depth 4; max depth 4).",
            json!({
                "id": {"type": "string", "description": "Descendant session id to move."},
                "new_parent_id": {"type": "string", "description": "Target parent session id within this tree (may be the root or a descendant within the 5-level limit)."},
            }),
            &["id", "new_parent_id"],
        ),
        spec(
            "cron_create",
            "Create a recurring wake-up in this session while Iris is running. Use for requests like 'every weekday at 9' (0 9 * * 1-5, local time) or 'every 30 minutes' (30m). For 'once in 30 minutes', explain that Iris schedules support recurrence only. Check cron_list if a matching schedule may already exist. Write a self-contained prompt with the action, target and reporting condition for one run. Return the schedule ID and next local run time to the user.",
            json!({
                "name": {"type": "string", "description": "Short label for the schedule, in the user's language (e.g. \"Morning status report\")."},
                "schedule": {"type": "string", "description": "5-field cron expression or interval such as `0 */4 * * *`, `30m`, `4h`, `1d`."},
                "prompt": {"type": "string", "description": "The self-contained task to run at every fire: objective, commands/CLIs to call, and what to do with the result."},
            }),
            &["name", "schedule", "prompt"],
        ),
        spec(
            "cron_list",
            "List this session's scheduled wake-ups (ids, name, schedule, next run, run count and last status).",
            json!({"id":{"type":"string","minLength":1,"description":"Show details including prompt for this schedule only."}}),
            &[],
        ),
        spec(
            "cron_delete",
            "Cancel future runs of one schedule in this session by ID. Work already started continues independently.",
            json!({"id": {"type": "string", "description": "The schedule id."}}),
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

/// Tools a child session does not get: the user is at its root's side.
pub const NOT_FOR_CHILDREN: [&str; 2] = ["ask_user", "reparent_session"];

/// Tools the daemon serves: the command-line client has no other sessions
/// and no schedules, and does not offer them.
pub const NEED_THE_APP: [&str; 11] = [
    "spawn_session",
    "send_message",
    "view_chat",
    "stop_session",
    "list_sessions",
    "update_session_meta",
    "delete_session",
    "reparent_session",
    "cron_create",
    "cron_list",
    "cron_delete",
];

/// Built-in tools of earlier versions, taken out of a conversation that still
/// lists them when it is opened.
pub const REMOVED: [&str; 5] = [
    "update_goal",
    "send_session",
    "share_status",
    "share_start",
    "share_manage",
];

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

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    Standalone,
    Root,
    Child,
}

pub(crate) fn available(
    set: Toolset,
    role: Role,
    provider: &Provider,
    has_skills: bool,
) -> Vec<ToolSpec> {
    let mut specs = specs_for(set);
    specs.retain_mut(|tool| {
        let name = tool.name.as_str();
        if (role == Role::Standalone && NEED_THE_APP.contains(&name))
            || (role == Role::Child && NOT_FOR_CHILDREN.contains(&name))
        {
            return false;
        }
        match name {
            "web_search" => provider.protocol != Protocol::OpenaiChat,
            "view_image" => provider.supports_images(),
            "skill" => has_skills,
            "read_file" if !provider.supports_images() => {
                tool.description =
                    "Read a text file with line numbers. This model cannot read images.".into();
                true
            }
            _ => true,
        }
    });
    specs
}

#[test]
fn command_schemas_keep_each_protocols_argument_names() {
    for (set, command, wait) in [
        (Toolset::Standard, "command", "wait_ms"),
        (Toolset::Codex, "cmd", "yield_time_ms"),
    ] {
        let schema = exec_command(set).parameters;
        assert_eq!(schema["required"], json!([command]));
        let fields = &schema["properties"];
        assert_eq!(fields[command]["type"], "string");
        assert_eq!(fields[wait]["type"], "integer");
        assert!(fields.get("max_output_tokens").is_some());
        assert_eq!(fields[wait]["minimum"], 0);
        assert!(fields.get("background").is_none());
    }
}
