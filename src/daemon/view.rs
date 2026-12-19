//! A conversation as text, for the model of another session to read.

use crate::message::{Entry, UserKind};
use crate::store::Stamped;

use super::info::Info;

const DEFAULT_ENTRIES: usize = 30;
const MAX_ENTRIES: usize = 200;
/// Characters of one message, of one tool result and of the whole answer.
const MESSAGE_CHARS: usize = 2_000;
const RESULT_CHARS: usize = 600;
const TOTAL_CHARS: usize = 40_000;

fn clipped(text: &str, limit: usize) -> String {
    let text = text.trim();
    let Some((cut, _)) = text.char_indices().nth(limit) else {
        return text.to_string();
    };
    let (head, rest) = text.split_at(cut);
    format!("{head}… [{} more characters]", rest.chars().count())
}

fn line(stamped: &Stamped) -> Vec<String> {
    let id = stamped.id;
    match &stamped.entry {
        Entry::User {
            text, kind, images, ..
        } => {
            let who = match kind {
                UserKind::Input => "user",
                UserKind::Steer => "user (while it worked)",
                UserKind::Cron => "scheduled task",
                UserKind::Delegated => "task from parent session",
                UserKind::Task => "news",
                _ => "note",
            };
            let pictures = match images.len() {
                0 => String::new(),
                1 => " [1 image]".into(),
                n => format!(" [{n} images]"),
            };
            vec![format!(
                "#{id} {who}{pictures}: {}",
                clipped(text, MESSAGE_CHARS)
            )]
        }
        Entry::Assistant(reply) => {
            let mut lines = Vec::new();
            let text = reply.text();
            if !text.trim().is_empty() {
                lines.push(format!(
                    "#{id} assistant: {}",
                    clipped(&text, MESSAGE_CHARS)
                ));
            }
            for call in reply.tool_calls() {
                lines.push(format!(
                    "#{id} assistant called {} {}",
                    call.name,
                    clipped(&call.arguments, RESULT_CHARS)
                ));
            }
            lines
        }
        Entry::ToolResult {
            name,
            output,
            is_error,
            ..
        } => vec![format!(
            "#{id} {name} {}: {}",
            if *is_error { "failed" } else { "returned" },
            clipped(output, RESULT_CHARS)
        )],
    }
}

/// The latest `limit` entries of a conversation before the entry `before`,
/// oldest first, under a line saying whose they are.
pub fn render(
    info: &Info,
    state: &str,
    history: &[Stamped],
    limit: Option<usize>,
    before: Option<u64>,
) -> String {
    let title = info.display_title();
    let mut out = format!(
        "Session {} \"{title}\" [{state}{}] {}/{} in {}\n",
        info.id,
        if info.archived { ", archived" } else { "" },
        info.provider,
        info.model,
        info.cwd.display()
    );
    let end = match before {
        Some(before) => history.partition_point(|stamped| stamped.id < before),
        None => history.len(),
    };
    let wanted = limit.unwrap_or(DEFAULT_ENTRIES).clamp(1, MAX_ENTRIES);
    let mut start = end.saturating_sub(wanted);
    // Newest first until the answer is full, so a long entry costs older ones.
    let mut blocks: Vec<String> = Vec::new();
    let mut used = 0;
    for index in (start..end).rev() {
        let block = line(&history[index]).join("\n");
        used += block.chars().count();
        if used > TOTAL_CHARS && !blocks.is_empty() {
            start = index + 1;
            break;
        }
        blocks.push(block);
    }
    blocks.reverse();
    if blocks.is_empty() {
        out.push_str(if history.is_empty() {
            "Nothing has been said in it yet."
        } else {
            "There are no entries before that one."
        });
        return out;
    }
    let first = history[start].id;
    let last = history[end - 1].id;
    out.push_str(&format!(
        "Entries #{first} to #{last} of {}, oldest first.{}\n\n",
        history.len(),
        if start > 0 {
            format!(" Earlier ones: call view_chat again with before set to {first}.")
        } else {
            String::new()
        }
    ));
    out.push_str(&blocks.join("\n"));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(id: u64, text: &str) -> Stamped {
        said_as(id, text, UserKind::Input)
    }

    fn said_as(id: u64, text: &str, kind: UserKind) -> Stamped {
        Stamped {
            id,
            at: 0,
            entry: Entry::User {
                text: text.into(),
                kind,
                batch: id,
                images: Vec::new(),
            },
        }
    }

    #[test]
    fn automatic_tasks_are_not_attributed_to_the_user() {
        let history = [
            said_as(1, "tick", UserKind::Cron),
            said_as(2, "work", UserKind::Delegated),
            said(3, "hello"),
        ];
        let shown = render(&Info::default(), "idle", &history, None, None);
        assert!(shown.contains("#1 scheduled task: tick"));
        assert!(shown.contains("#2 task from parent session: work"));
        assert!(shown.contains("#3 user: hello"));
    }

    #[test]
    fn the_latest_entries_are_shown_and_earlier_ones_are_a_call_away() {
        let history: Vec<Stamped> = (1..=10)
            .map(|id| said(id, &format!("message {id}")))
            .collect();
        let info = Info {
            id: "abc".into(),
            title: "Worker".into(),
            ..Info::default()
        };
        let latest = render(&info, "idle", &history, Some(3), None);
        assert!(
            latest.starts_with("Session abc \"Worker\" [idle]"),
            "{latest}"
        );
        assert!(latest.contains("Entries #8 to #10 of 10"), "{latest}");
        assert!(latest.contains("before set to 8"), "{latest}");
        assert!(latest.contains("#10 user: message 10") && !latest.contains("message 7"));
        let earlier = render(&info, "idle", &history, Some(100), Some(8));
        assert!(earlier.contains("Entries #1 to #7 of 10") && !earlier.contains("before set to"));
        assert!(render(&info, "idle", &history, None, Some(1)).contains("no entries before"));
        assert!(render(&info, "idle", &[], None, None).contains("Nothing has been said"));
    }

    #[test]
    fn the_room_for_an_answer_is_counted_in_characters() {
        let history: Vec<Stamped> = (1..=30).map(|id| said(id, &"字".repeat(1_500))).collect();
        let shown = render(&Info::default(), "idle", &history, None, None);
        // 40 000 characters hold 26 of them; counted in bytes it would be 8.
        assert!(
            shown.contains("Entries #5 to #30 of 30"),
            "{}",
            &shown[..200]
        );
    }

    #[test]
    fn long_entries_are_cut_and_say_so() {
        let history = vec![said(1, &"x".repeat(5_000))];
        let shown = render(&Info::default(), "running", &history, None, None);
        assert!(shown.contains("[3000 more characters]"), "{}", shown.len());
    }
}
