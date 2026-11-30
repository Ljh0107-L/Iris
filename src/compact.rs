//! Compaction: Iris writes a summary and replaces the whole history with it,
//! so nothing carries old replies or reasoning across the cut.

use crate::message::{BlockBody, Entry, UserKind};
use crate::util;

const RECENT_USER_CHARS: usize = 20_000;

pub const PROMPT: &str = "Context is running low. Do not call any tools. Write a handoff summary of this conversation for yourself to continue from. Cover: the task and the progress so far with key decisions; constraints and preferences the user stated; what remains to be done; and facts needed to continue, such as file paths, commands and ids. Reply with the summary only.";

/// A rough size in tokens, used before the server has reported one.
pub fn estimate_tokens(history: &[Entry]) -> u64 {
    let bytes: usize = history
        .iter()
        .map(|entry| match entry {
            // A picture costs on the order of 1600 tokens.
            Entry::User { text, images, .. } => text.len() + images.len() * 6400,
            Entry::ToolResult { output, .. } => output.len(),
            Entry::Assistant(reply) => reply
                .blocks
                .iter()
                .map(|block| match &block.body {
                    BlockBody::Text { text } | BlockBody::Thinking { text } => text.len(),
                    BlockBody::ToolCall(call) => call.arguments.len() + call.name.len(),
                })
                .sum(),
        })
        .sum();
    (bytes / 4) as u64
}

/// The expected size of the next request: what the server last reported plus
/// what has been added since.
pub fn next_request_tokens(history: &[Entry], last_reported: u64) -> u64 {
    if last_reported == 0 {
        return estimate_tokens(history);
    }
    let since = history
        .iter()
        .rposition(|entry| matches!(entry, Entry::Assistant(_)))
        .map_or(0, |index| index + 1);
    last_reported + estimate_tokens(&history[since..])
}

/// The conversation as plain text, for when it no longer fits as it is.
pub fn transcript(history: &[Entry], max_chars: usize) -> String {
    let mut out = String::new();
    for entry in history {
        match entry {
            Entry::User { text, .. } => out.push_str(&format!("USER: {text}\n\n")),
            Entry::Assistant(reply) => {
                let text = reply.text();
                if !text.is_empty() {
                    out.push_str(&format!("ASSISTANT: {text}\n\n"));
                }
                for call in reply.tool_calls() {
                    out.push_str(&format!("CALL {}: {}\n\n", call.name, call.arguments));
                }
            }
            Entry::ToolResult { name, output, .. } => {
                let short = util::truncate_middle(output, 2000);
                let output = short.as_deref().unwrap_or(output);
                out.push_str(&format!("RESULT {name}: {output}\n\n"));
            }
        }
    }
    util::truncate_middle(&out, max_chars).unwrap_or(out)
}

pub struct StillInEffect<'a> {
    /// Instruction files that differ from those in the system prompt.
    pub instructions: Option<&'a str>,
    /// A line for each task still running in the background.
    pub tasks: Vec<String>,
    /// What the user asked Iris to keep working toward.
    pub goal: Option<String>,
    /// The model was in the middle of a task.
    pub mid_task: bool,
}

/// The single entry that replaces the history.
pub fn summary_entry(
    history: &[Entry],
    summary: &str,
    keep: StillInEffect<'_>,
    batch: u64,
) -> Entry {
    let mut recent: Vec<&str> = Vec::new();
    let mut room = RECENT_USER_CHARS;
    for entry in history.iter().rev() {
        if let Entry::User {
            text,
            kind: UserKind::Input | UserKind::Steer,
            ..
        } = entry
        {
            if text.len() > room {
                break;
            }
            room -= text.len();
            recent.push(text);
        }
    }
    recent.reverse();
    let mut text = format!(
        "This conversation was compacted: earlier replies and tool output were replaced by this summary.\n\n# Summary\n\n{}\n",
        summary.trim()
    );
    if !recent.is_empty() {
        text.push_str("\n# The user's recent messages, word for word\n");
        for message in recent {
            text.push_str(&format!("\n---\n{message}\n"));
        }
    }
    if let Some(instructions) = keep.instructions {
        text.push_str(&format!(
            "\n# Project instructions now in effect (they replace those in the system prompt)\n\n{instructions}\n"
        ));
    }
    if !keep.tasks.is_empty() {
        text.push_str("\n# Still running in the background (you will be told when each ends)\n\n");
        for line in keep.tasks {
            text.push_str(&format!("- {line}\n"));
        }
    }
    if let Some(goal) = keep.goal {
        text.push_str(&format!("\n# The goal you are working toward\n\n{goal}\n"));
    }
    if keep.mid_task {
        text.push_str("\nContinue the task you were working on.\n");
    }
    Entry::User {
        text,
        kind: UserKind::Summary,
        batch,
        images: Vec::new(),
    }
}
