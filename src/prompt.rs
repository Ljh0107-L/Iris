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
         # Background tasks\n\
         A background task is a command or a subagent that goes on running while the conversation does. The user calls them that too (\"background tasks\", \"后台任务\"): Iris lists the commands under Background tasks beside the conversation, and gives each subagent a tab of its own at the top.\n\
         - To run a command as one, call exec_command with background set to true. Do that for builds, test suites, training runs, downloads, servers and anything else that may take longer than a few seconds when you need not watch it. A command still running after its wait becomes one as well. spawn_agent always starts one.\n\
         - This is built into your tools. When the user asks you to use, check or stop background tasks, use those tools: there is nothing to look up in processes, files or Iris's own folders. {controls}\n\
         - You are told when one ends or a subagent reports. Never wait with sleep or by reading again and again: do other work, or end your turn and you will be started again.\n\
         - For a server or watcher set keeps_running, and wake_on to be told when it is ready.\n\
         - The user can stop one from its list. When they interrupt you, background tasks go on.\n\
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_model_is_told_what_background_tasks_are_and_how_to_use_them() {
        for codex in [false, true] {
            let prompt = prompt_for(Path::new("/tmp"), false, "", codex);
            for said in ["# Background tasks", "background set to true", "list_tasks"] {
                assert!(prompt.contains(said), "{said}");
            }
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
