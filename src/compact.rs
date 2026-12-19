//! Compaction: Iris writes a summary and replaces the whole history with it,
//! so nothing carries old replies or reasoning across the cut.

use crate::message::{BlockBody, Entry, UserKind};
use crate::util;

const RECENT_USER_BYTES: usize = 20_000;
const ENTRY_OVERHEAD: u64 = 12;

// Allow for provider-specific tokenization, role markers and wire formatting.
pub fn capacity(window: u64) -> u64 {
    window.saturating_sub((window / 50).min(2048))
}

pub fn text_tokens(text: &str) -> u64 {
    (text.len() as u64).div_ceil(3)
}

pub const PROMPT: &str = "Context is running low. Do not call any tools. Write a handoff summary of this conversation for yourself to continue from. Cover: the task and the progress so far with key decisions; constraints and preferences the user stated; what remains to be done; and facts needed to continue, such as file paths, commands and ids. Distinguish the user's own requests from delegated tasks, scheduled wake-ups, background news and internal notes. Preserve any instruction to stop. Reply with the summary only.";

/// A rough size in tokens, used before the server has reported one.
pub fn estimate_tokens(history: &[Entry]) -> u64 {
    let bytes: usize = history
        .iter()
        .map(|entry| match entry {
            // A picture costs on the order of 1600 tokens.
            Entry::User { text, images, .. } => text.len() + images.len() * 4800,
            Entry::ToolResult { output, images, .. } => output.len() + images.len() * 4800,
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
    (bytes as u64).div_ceil(3) + history.len() as u64 * ENTRY_OVERHEAD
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
    last_reported.saturating_add(estimate_tokens(&history[since..]))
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
            Entry::User { text, kind, .. } => {
                let source = match kind {
                    UserKind::Input | UserKind::Steer => "USER",
                    UserKind::Cron => "CRON",
                    UserKind::Delegated => "DELEGATED TASK",
                    UserKind::Task => "TASK OR SESSION NEWS",
                    UserKind::Interrupted => "INTERRUPTION",
                    UserKind::Summary => "PREVIOUS SUMMARY",
                    UserKind::Shell => "SHELL COMMAND AND OUTPUT",
                    UserKind::Notice | UserKind::LegacyGoal => "NOTICE",
                };
                out.push_str(&format!("{source}: {text}\n\n"));
            }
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
    /// The model was in the middle of a task.
    pub mid_task: bool,
}

/// The single entry that replaces the history.
pub fn summary_entry(
    history: &[Entry],
    summary: &str,
    keep: StillInEffect<'_>,
    batch: u64,
    token_budget: u64,
) -> Entry {
    let mut text = format!(
        "This conversation was compacted: earlier replies and tool output were replaced by this summary.\n\n# Summary\n\n{}\n",
        summary.trim()
    );
    let recent_at = text.len();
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
    if keep.mid_task {
        text.push_str("\nContinue the task you were working on.\n");
    }
    // Verbatim copies are optional. Never refill the window we just freed.
    const HEADING: &str = "\n# The user's recent messages, word for word\n";
    let mut room = (token_budget
        .saturating_sub(ENTRY_OVERHEAD)
        .saturating_mul(3) as usize)
        .saturating_sub(text.len() + HEADING.len())
        .min(RECENT_USER_BYTES);
    let mut recent = Vec::new();
    for entry in history.iter().rev() {
        if let Entry::User {
            text,
            kind: UserKind::Input | UserKind::Steer,
            ..
        } = entry
        {
            let Some(left) = room.checked_sub(text.len() + 6) else {
                break;
            };
            room = left;
            recent.push(text.as_str());
        }
    }
    if !recent.is_empty() {
        recent.reverse();
        text.insert_str(
            recent_at,
            &format!("{HEADING}\n---\n{}\n", recent.join("\n\n---\n")),
        );
    }
    Entry::User {
        text,
        kind: UserKind::Summary,
        batch,
        images: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_human_messages_are_labelled_and_quoted_as_the_user() {
        let history = [
            (UserKind::Input, "<cron_event>quoted</cron_event>"),
            (UserKind::Cron, "scheduled work"),
            (UserKind::Delegated, "parent request"),
            (UserKind::Task, "background result"),
            (UserKind::Notice, "internal note"),
            (UserKind::Summary, "prior context"),
            (UserKind::Interrupted, "stopped"),
            (UserKind::Shell, "command output"),
            (UserKind::Steer, "a correction"),
        ]
        .map(|(kind, text)| Entry::User {
            text: text.into(),
            kind,
            batch: 1,
            images: vec![],
        });
        let plain = transcript(&history, 10_000);
        assert_eq!(plain.matches("USER: ").count(), 2);
        assert!(plain.contains("USER: <cron_event>quoted</cron_event>"));
        assert!(plain.contains("CRON: scheduled work"));
        assert!(plain.contains("DELEGATED TASK: parent request"));
        let keep = StillInEffect {
            instructions: None,
            tasks: vec![],
            mid_task: false,
        };
        let Entry::User { text, .. } = summary_entry(&history, "summary", keep, 2, 10_000) else {
            unreachable!()
        };
        assert!(text.ends_with("\n---\n<cron_event>quoted</cron_event>\n\n---\na correction\n"));
    }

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
