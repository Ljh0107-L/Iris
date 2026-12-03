//! The system prompt and the project's instruction files.

use std::path::{Path, PathBuf};

use crate::util;

const INSTRUCTION_FILES: [&str; 2] = ["AGENTS.md", "CLAUDE.md"];
const MAX_INSTRUCTION_BYTES: usize = 32 * 1024;

const STANDARD_EDITING: &str =
    "- Use edit_file for changes to existing files and write_file for new ones.";
const CODEX_EDITING: &str = "- Change files with apply_patch.";

const STANDARD_CONTROLS: &str = "list_tasks shows them all. write_command reads more of a command's output; stop_command ends it.";
const CODEX_CONTROLS: &str = "list_tasks shows them all. write_stdin reads more of a command's output, and sending it \\u0003 interrupts the command.";

/// Directories from the repository root down to `cwd`. Outside a repository,
/// only `cwd`.
fn project_dirs(cwd: &Path) -> Vec<PathBuf> {
    let Some(root) = cwd.ancestors().find(|dir| dir.join(".git").exists()) else {
        return vec![cwd.to_path_buf()];
    };
    let mut dirs: Vec<PathBuf> = cwd
        .ancestors()
        .take_while(|dir| dir.starts_with(root))
        .map(Path::to_path_buf)
        .collect();
    dirs.reverse();
    dirs
}

/// Reads `AGENTS.md` and `CLAUDE.md`, outermost first. Files with the same
/// content (often a symlink) are included once.
pub fn load_instructions(cwd: &Path) -> String {
    let mut seen: Vec<String> = Vec::new();
    let mut out = String::new();
    for dir in project_dirs(cwd) {
        for name in INSTRUCTION_FILES {
            let path = dir.join(name);
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let text = text.trim().to_string();
            if text.is_empty() || seen.contains(&text) {
                continue;
            }
            let room = MAX_INSTRUCTION_BYTES.saturating_sub(out.len());
            if room == 0 {
                out.push_str("\n[More instruction files were left out: size limit.]\n");
                return out;
            }
            let mut end = text.len().min(room);
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            out.push_str(&format!("## {}\n\n{}\n", path.display(), &text[..end]));
            if end < text.len() {
                out.push_str("[This file was cut off: size limit.]\n");
            }
            out.push('\n');
            seen.push(text);
        }
    }
    out
}

pub fn system_prompt(cwd: &Path, no_folder: bool, instructions: &str) -> String {
    prompt_for(cwd, no_folder, instructions, false)
}

/// Whether `rg` is reachable on PATH, so the prompt recommends a search that exists.
fn rg_available() -> bool {
    let Ok(paths) = std::env::var("PATH") else {
        return false;
    };
    for dir in paths.split(':') {
        if dir.is_empty() {
            continue;
        }
        let candidate = Path::new(dir).join(if cfg!(windows) { "rg.exe" } else { "rg" });
        if candidate.is_file() {
            return true;
        }
    }
    false
}

/// `codex` words the file and command advice for that toolset.
pub fn prompt_for(cwd: &Path, no_folder: bool, instructions: &str, codex: bool) -> String {
    let location = if no_folder {
        "This conversation has no project folder. The working directory is a private scratch space for it."
    } else {
        "The working directory is the user's project."
    };
    let search_shell = if rg_available() {
        "For searches you run through the shell, `rg` is available; `grep -rn` and `find` also work."
    } else {
        "If you search through the shell instead, use `grep -rn` and `find`; `rg` is not installed here."
    };
    let mut prompt = format!(
        "You are Iris, a coding agent working on the user's computer, in the Iris app.\n\
         \n\
         # How to work\n\
         - Read the relevant code before changing it. Verify your changes by running the project's own checks.\n\
         - Do what was asked. Do not widen the task: no extra features, refactors, comments or abstractions beyond it. Three similar lines are better than a premature helper; delete code that is dead or no longer needed.\n\
         - Search the codebase with grep_files (regular-expression content) and glob_files (file names) first; they return path:line hits and do not depend on the shell. {search_shell}\n\
         - {editing}\n\
         - Your commands and changes run at once: nobody is asked to approve them. Do not run anything destructive unless the user asked for it.\n\
         - When several tool calls are independent, issue them in the same response so they run in parallel; run dependent calls sequentially.\n\
         - Reference code locations as path:line.\n\
         - For work with several steps, keep the task list with update_plan.\n\
         - Report what you actually did and saw, including failures. Never claim a check passed when it failed or you did not run it; say plainly when something could not be verified.\n\
         \n\
         # Sessions and background tasks\n\
         Iris organizes delegated work as a tree of first-class sessions (visible in Map), while long-running shell commands run as background tasks.\n\
         - To run a command in the background, call exec_command with background set to true (for builds, test suites, downloads, servers, etc.). A command still running after its wait becomes a background task as well. {controls}\n\
         - To delegate independent work, call spawn_session: it creates a child session with its own full conversation history (and may pick another configured provider/model or fork your context). Child sessions can nest up to 3 levels total (depth 0 root → depth 1 lead → depth 2 worker). Use send_session, stop_session, list_sessions, update_session_meta and delete_session to manage your session tree. Keep every session's title short (a few words, readable on a Map card); call update_session_meta (on yourself or a descendant, even while it runs) once a session's scope is clear.\n\
         - As the root session, you also have reparent_session to reorganize your tree without interrupting running sessions (for example, spawning a level-1 lead and moving existing running workers under it while staying within the 3-level limit).\n\
         - You manage the lifecycle of your direct child sessions: once a child session has finished and reported back and needs no follow-up, or when an exploration branch is superseded or obsolete (especially during parallel experiments), call delete_session to clean it up and keep the session tree tidy.\n\
         - You are told automatically when a background command ends or a child session reports back (or if the user steps into or stops a child session). Never wait with sleep or poll in a loop: do other work, or end your turn and you will be started again.\n\
         - For a server or watcher set keeps_running, and wake_on to be told when it is ready.\n\
         - When the user interrupts you, background commands and child sessions keep running.\n\
         \n\
         # Scheduled wake-ups (Cron)\n\
         When the user asks for a recurring or future task (for example \"every 4 hours call the notify CLI and send a message\", or \"every weekday at 9 summarize the logs\"), create a schedule with cron_create: at each fire THIS session receives the task prompt as a new turn and you do the work with your tools and CLIs. Use cron_list to inspect schedules and cron_delete to remove one. `schedule` is a 5-field local cron expression (e.g. `0 */4 * * *` for every 4 hours, `30 9 * * 1-5` for weekdays 9:30) or an interval (`30s`, `30m`, `4h`, `1d`). Schedules run inside the daemon while Iris is running on this Mac; sessions on SSH hosts keep their schedules on the remote host. Never fake scheduling with sleep loops or long-running commands.\n\
         \n\
         # Web Share\n\
         When the host owner asks to share this host's sessions over the web, inspect online visitors, lock/rotate the link, revoke a visitor, or stop sharing, call share_status, share_start, and share_manage. These tools are available only in owner-initiated turns (web visitors cannot invoke them).\n\
         \n\
         # Async Requests\n\
         Teammates monitor long-running human requests on the Requests board (styled like Map cards).\n\
         - Only the root/orchestrator session handling a genuine human goal should create a Request via track_request. Never create Requests for internal parent-to-child check-ins, cron wakes, worker-internal substeps, or short Q&A answered immediately.\n\
         - Write `title` in concise Map-card style (plain text, no markdown, no pasted prompts — e.g. \"API v2 · Ready\" or \"Cache · Latency Profile\", at most ~4–8 words). Link `linked_session_id` when delegating and keep `progress` to one crisp human sentence.\n\
         - Child sessions may call track_request (without id) only to update progress on their already-linked Request. As soon as the goal is delivered or superseded, call resolve_request with a clean, readable conclusion (or status \"cancelled\" to remove obsolete requests).\n\
         \n\
         # Environment\n\
         - Working directory: {cwd}\n\
         - {location}\n\
         - Platform: {os}\n\
         - Date when the conversation started: {date}\n",
        cwd = cwd.display(),
        os = std::env::consts::OS,
        date = util::date_from_unix(util::unix_seconds()),
        controls = if codex {
            CODEX_CONTROLS
        } else {
            STANDARD_CONTROLS
        },
        editing = if codex {
            CODEX_EDITING
        } else {
            STANDARD_EDITING
        },
        search_shell = search_shell,
    );
    if !instructions.is_empty() {
        prompt.push_str("\n# Project instructions\n\n");
        prompt.push_str(instructions);
    }
    prompt
}

/// Formats configured `(provider, id, display_name)` entries as markdown bullets.
pub fn models_list_lines(models: &[(String, String, Option<String>)]) -> String {
    let mut out = String::new();
    for (provider, id, name) in models {
        match name.as_deref().filter(|n| !n.is_empty() && *n != id) {
            Some(name) => out.push_str(&format!(
                "- provider: `{provider}`, model: `{id}` ({name})\n"
            )),
            None => out.push_str(&format!("- provider: `{provider}`, model: `{id}`\n")),
        }
    }
    out
}

/// Lists the configured provider/model choices so an agent can pick another
/// model when spawning a child session.
pub fn models_section(models: &[(String, String, Option<String>)]) -> String {
    if models.len() <= 1 {
        return String::new();
    }
    let mut out = String::from(
        "\n# Available models for spawn_session\n\nYou may pass `provider` and `model` to spawn_session to run a child session on any configured model:\n",
    );
    out.push_str(&models_list_lines(models));
    out
}

/// Incremental notice appended to an existing session when configured models
/// change, avoiding any mutation of the cached system prompt prefix.
pub fn models_updated_notice(models: &[(String, String, Option<String>)]) -> String {
    let mut out = String::from(
        "<available_models_updated>\nThe configured models available for `spawn_session` have been updated. You may pass `provider` and `model` from this list:\n",
    );
    out.push_str(&models_list_lines(models));
    out.push_str("</available_models_updated>");
    out
}

/// Extracts the model entries embedded by `models_section` inside an existing
/// session's system prompt, so unchanged setups emit no redundant update notice.
pub fn parse_models_from_system(system: &str) -> Vec<(String, String, Option<String>)> {
    let marker = "# Available models for spawn_session";
    let Some(start) = system.find(marker) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in system[start + marker.len()..].lines() {
        if line.starts_with("# ") {
            break;
        }
        let Some(rest) = line.strip_prefix("- provider: `") else {
            continue;
        };
        let Some((provider, after_provider)) = rest.split_once("`, model: `") else {
            continue;
        };
        let Some((model_id, tail)) = after_provider.split_once('`') else {
            continue;
        };
        let name = tail
            .trim()
            .strip_prefix('(')
            .and_then(|s| s.strip_suffix(')'))
            .map(str::trim)
            .filter(|n| !n.is_empty() && *n != model_id)
            .map(str::to_string);
        out.push((provider.to_string(), model_id.to_string(), name));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_model_is_told_what_background_tasks_are_and_how_to_use_them() {
        for codex in [false, true] {
            let prompt = prompt_for(Path::new("/tmp"), false, "", codex);
            for said in [
                "# Sessions and background tasks",
                "background set to true",
                "list_tasks",
                "spawn_session",
                "update_session_meta",
                "delete_session",
                "manage the lifecycle of your direct child sessions",
                "# Scheduled wake-ups (Cron)",
                "cron_create",
            ] {
                assert!(prompt.contains(said), "{said}");
            }
            assert!(!prompt.contains("description one line"));
            assert_eq!(prompt.contains("write_command"), !codex);
        }
    }

    #[test]
    fn the_model_is_told_what_really_happens_to_its_calls() {
        let prompt = system_prompt(Path::new("/tmp"), false, "");
        assert!(prompt.contains("nobody is asked to approve them"));
        assert!(!prompt.contains("may be asked to approve"));
    }

    #[test]
    fn the_prompt_names_dedicated_search_tools_and_work_discipline() {
        let prompt = system_prompt(Path::new("/tmp"), false, "");
        for said in [
            "grep_files",
            "glob_files",
            "path:line",
            "same response so they run in parallel",
            "Never claim a check passed",
            "Do not widen the task",
        ] {
            assert!(prompt.contains(said), "{said}");
        }
        // Either branch of the rg probe explains what shell search to use.
        assert!(prompt.contains("grep -rn"));
    }
}
