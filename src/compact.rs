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
            Entry::ToolResult { output, images, .. } => output.len() + images.len() * 6400,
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
/// Recent tool results keep a longer excerpt; old ones are cut harder so the
/// summarizer spends its budget on what just happened.
const RECENT_FULL_RESULTS: usize = 6;
const RECENT_RESULT_CHARS: usize = 2000;
const OLD_RESULT_CHARS: usize = 300;

pub fn transcript(history: &[Entry], max_chars: usize) -> String {
    let total_results = history
        .iter()
        .filter(|entry| matches!(entry, Entry::ToolResult { .. }))
        .count();
    let mut result_ordinal = 0usize;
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
            Entry::ToolResult {
                name,
                output,
                images,
                ..
            } => {
                let cap = if result_ordinal + RECENT_FULL_RESULTS >= total_results {
                    RECENT_RESULT_CHARS
                } else {
                    OLD_RESULT_CHARS
                };
                result_ordinal += 1;
                let short = util::truncate_middle(output, cap);
                let output = short.as_deref().unwrap_or(output);
                if images.is_empty() {
                    out.push_str(&format!("RESULT {name}: {output}\n\n"));
                } else {
                    out.push_str(&format!(
                        "RESULT {name} [{} image(s)]: {output}\n\n",
                        images.len()
                    ));
                }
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
        sender: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool_result(output: &str) -> Entry {
        Entry::ToolResult {
            call_id: "c1".into(),
            name: "exec_command".into(),
            output: output.into(),
            is_error: false,
            batch: 1,
            images: Vec::new(),
        }
    }

    #[test]
    fn old_tool_results_are_cut_harder_than_recent_ones() {
        let old = format!(
            "{}{}",
            "a".repeat(400),
            format!("OLDMARKER_{}", "x".repeat(20)) + &"b".repeat(560)
        );
        let recent = format!(
            "{}{}",
            "c".repeat(400),
            format!("RECENTMARKER_{}", "y".repeat(20)) + &"d".repeat(560)
        );
        let mut history = vec![tool_result(&old)];
        for _ in 0..6 {
            history.push(tool_result("short result"));
        }
        history.push(tool_result(&recent));
        let text = transcript(&history, 1_000_000);
        assert!(
            text.contains("RECENTMARKER_"),
            "recent long result kept whole"
        );
        assert!(!text.contains("OLDMARKER_"), "old result's middle was cut");
        assert!(text.contains("characters omitted"), "the cut is marked");
    }
}
