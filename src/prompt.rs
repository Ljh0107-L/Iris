//! The system prompt and the project's instruction files.

use std::path::Path;

use crate::util;

const INSTRUCTION_FILES: [&str; 2] = ["AGENTS.md", "CLAUDE.md"];
const MAX_INSTRUCTION_BYTES: usize = 32 * 1024;

const INTRO: &str = "You are Iris, a coding agent working on the user's computer.\n\n";

pub(crate) fn project_root(cwd: &Path) -> &Path {
    cwd.ancestors()
        .find(|dir| dir.join(".git").exists())
        .unwrap_or(cwd)
}

/// Directories from the repository root down to `cwd`. Outside a repository,
/// only `cwd`.
fn project_dirs(cwd: &Path) -> Vec<&Path> {
    let root = project_root(cwd);
    let mut dirs: Vec<_> = cwd
        .ancestors()
        .take_while(|dir| dir.starts_with(root))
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
    prompt_for(cwd, no_folder, instructions, false, true)
}

pub(crate) fn operating_rules(codex: bool, desktop: bool) -> String {
    let (editing, wait, read) = if codex {
        (
            "Read the relevant lines with a shell command before editing. Use `apply_patch` for targeted edits. If the patch misses, read the current lines and anchor the change on distinctive nearby code.",
            "yield_time_ms",
            "write_stdin",
        )
    } else {
        (
            "Use `read_file` before editing. For a targeted change use `edit_file` with a unique excerpt. For `write_file`, choose `mode=create` for new files and `mode=replace` for a full rewrite after reading the entire file. If the file has changed, read it again and adapt your edit.",
            "wait_ms",
            "write_command",
        )
    };
    let mut rules = format!(
        include_str!("prompt/core.md"),
        editing = editing,
        wait = wait,
        read = read,
    );
    if desktop {
        rules.push_str(include_str!("prompt/desktop.md"));
    }
    rules
}

pub(crate) fn prompt_for(
    cwd: &Path,
    no_folder: bool,
    instructions: &str,
    codex: bool,
    desktop: bool,
) -> String {
    let location = if no_folder {
        "This conversation has no project folder. The working directory is a private scratch space for it."
    } else {
        "The working directory is the user's project."
    };
    let mut prompt = format!(
        "{INTRO}{rules}\
         \n\
         # Environment\n\
         - Working directory: {cwd}\n\
         - {location}\n\
         - Platform: {os}\n\
         - Date when the conversation started: {date}\n",
        cwd = cwd.display(),
        os = std::env::consts::OS,
        date = util::date_from_unix(util::unix_seconds()),
        rules = operating_rules(codex, desktop),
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

/// Older conversations retain their original system prompt.
pub const SESSION_RULES_TAG: &str = "<session_rules_updated>";
const UPDATE_TAG: &str = "<iris_rules>";
const UPDATE_END: &str = "</iris_rules>";

pub(crate) fn updated_rules(text: &str) -> Option<&str> {
    let (_, notice) = text.rsplit_once(UPDATE_TAG)?;
    notice.split_once(UPDATE_END).map(|(rules, _)| rules.trim())
}

/// Compare the rendered rules alone. Environment, project files and the app
/// version can change independently of the instructions the model needs.
pub(crate) fn update(system: &str, codex: bool, desktop: bool) -> Option<String> {
    let current = operating_rules(codex, desktop);
    let previous = system.strip_prefix(INTRO).unwrap_or(system);
    let previous = previous
        .split_once("\n# Environment\n")
        .map_or(previous, |(rules, _)| rules);
    if previous.trim() == current.trim() {
        return None;
    }
    Some(format!(
        "Use these Iris instructions in place of earlier operating rules. Follow the current tool list.\n{UPDATE_TAG}\n{current}{UPDATE_END}"
    ))
}

/// Whether `system` was written by a version in which sessions reported to
/// each other by themselves.
pub fn has_old_session_rules(system: &str) -> bool {
    system.contains("a child session reports back")
        || system.contains("automatically sent back to your parent session")
}

pub fn session_rules_notice() -> String {
    format!(
        "{SESSION_RULES_TAG}\nIris changed how sessions talk to each other. This replaces what your system prompt says about it:\n\
         - A child's final reply stays in its session. Send the parent a message with the outcome.\n\
         - Use send_message for results, blockers and changed work. Use `parent` to report to the session that started you. Delivery can be delayed by interruption or wake limits.\n\
         - view_chat reads without notifying the session. Use list_sessions with scope=all only when the task requires it.\n\
         - send_session, share_status, share_start and share_manage no longer exist, and Iris no longer runs on SSH hosts.\n\
         </session_rules_updated>"
    )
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
    let Some((_, section)) = system.split_once(marker) else {
        return Vec::new();
    };
    section
        .lines()
        .take_while(|line| !line.starts_with("# "))
        .filter_map(|line| {
            let rest = line.strip_prefix("- provider: `")?;
            let (provider, after_provider) = rest.split_once("`, model: `")?;
            let (model_id, tail) = after_provider.split_once('`')?;
            let name = tail
                .trim()
                .strip_prefix('(')
                .and_then(|s| s.strip_suffix(')'))
                .map(str::trim)
                .filter(|n| !n.is_empty() && *n != model_id)
                .map(str::to_string);
            Some((provider.to_string(), model_id.to_string(), name))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_model_is_told_what_background_tasks_are_and_how_to_use_them() {
        for codex in [false, true] {
            let prompt = prompt_for(Path::new("/tmp"), false, "", codex, true);
            for said in [
                "# Sessions and background tasks",
                "check_in_ms=0",
                "list_tasks",
                "spawn_session",
                "Leave completed sessions available",
                "send_message",
                "For a progress check",
                "Your final reply stays in your session",
                "# Scheduled wake-ups (Cron)",
                "cron_create",
            ] {
                assert!(prompt.contains(said), "{said}");
            }
            assert!(!prompt.contains("description one line"));
            // A new conversation is not told about rules it never had.
            assert!(!has_old_session_rules(&prompt), "{prompt}");
            assert_eq!(prompt.contains("write_command"), !codex);
            assert_eq!(prompt.contains("write_stdin"), codex);
            assert_eq!(prompt.contains("apply_patch"), codex);
            assert_eq!(prompt.contains("read_file"), !codex);
            assert!(prompt.contains("Reply in the user's language"));
            assert!(update(&prompt, codex, true).is_none());
            assert!(update(&prompt, !codex, true).is_some());
            assert!(update(&prompt, codex, false).is_some());
            let cli = operating_rules(codex, false);
            assert!(!cli.contains("spawn_session") && !cli.contains("cron_create"));
        }
    }

    #[test]
    fn rule_updates_follow_content_and_ignore_project_text() {
        let rules = operating_rules(false, true);
        let prompt = system_prompt(Path::new("/tmp"), false, &rules);
        assert!(update(&prompt, false, true).is_none());
        // Same heading, changed body, current rules quoted in project text.
        let old = prompt.replacen("Use your judgment", "Ask first", 1);
        let notice = update(&old, false, true).unwrap();
        let summary = format!("Summary\n{notice}\nOther context");
        let effective = updated_rules(&summary).unwrap();
        assert_eq!(effective, rules.trim());
        assert!(update(effective, false, true).is_none());
        assert!(update(effective, false, false).is_some());
    }

    #[test]
    fn the_model_is_told_what_really_happens_to_its_calls() {
        let prompt = system_prompt(Path::new("/tmp"), false, "");
        assert!(prompt.contains("without an approval dialog"));
        assert!(!prompt.contains("may be asked to approve"));
    }

    #[test]
    fn the_prompt_names_dedicated_search_tools_and_work_discipline() {
        let prompt = system_prompt(Path::new("/tmp"), false, "");
        for said in [
            "grep_files",
            "glob_files",
            "path:line",
            "commands and writes are serialized",
            "State which checks passed",
            "Keep changes within the requested scope",
        ] {
            assert!(prompt.contains(said), "{said}");
        }
        assert!(!prompt.contains("keeps_running"));
    }
}
