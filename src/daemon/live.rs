//! What an interface needs to draw a conversation, kept up to date from the
//! kernel's events. A client that attaches at any moment gets this, then the
//! events that follow it.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::ask::Ask;
use crate::event::Event;
use crate::message::{Entry, UserKind};
use crate::store::{Spent, Stamped};
use crate::tasks::TaskList;
use crate::util;

/// Command output kept per running call; the log file has everything.
const TOOL_OUTPUT_CHARS: usize = 20_000;
/// Tool output kept in UI snapshots (matches the renderer's display limit).
pub(crate) const LIVE_TOOL_OUTPUT_CHARS: usize = 8_000;

fn clamp_output(text: &mut String) {
    if text.len() > LIVE_TOOL_OUTPUT_CHARS
        && let Some((cut, _)) = text.char_indices().nth(LIVE_TOOL_OUTPUT_CHARS)
    {
        text.truncate(cut);
        text.push_str("\n…");
        // The live history may outlast the command by days.
        text.shrink_to_fit();
    }
}

/// Strips protocol-only `raw` payloads and clamps huge tool outputs for UI/CLI snapshots.
fn sanitize_entry(stamped: &mut Stamped) {
    match &mut stamped.entry {
        Entry::Assistant(reply) => {
            for block in &mut reply.blocks {
                block.raw = None;
            }
        }
        Entry::ToolResult { output, .. } => clamp_output(output),
        Entry::User { .. } => {}
    }
}

/// The daemon owns this event, not the agent's record. Prepare it once for
/// both the wire and the live snapshot, even for a full history replacement.
pub(super) fn event_for_wire(mut event: Event) -> Event {
    match &mut event {
        Event::Entry { entry } => sanitize_entry(entry),
        Event::History { entries } => entries.iter_mut().for_each(sanitize_entry),
        Event::ToolEnd { output, .. } => clamp_output(output),
        _ => {}
    }
    event
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LiveBlock {
    Text {
        text: String,
    },
    Thinking {
        text: String,
    },
    ToolCall {
        index: usize,
        name: String,
        arguments: String,
    },
}

/// The reply being written.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Reply {
    pub started_at: u64,
    pub blocks: Vec<LiveBlock>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct RunningTool {
    pub name: String,
    pub summary: String,
    /// Output so far.
    pub output: String,
    pub started_at: u64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Retry {
    pub reason: String,
    pub attempt: u32,
    pub max: u32,
    pub delay_ms: u64,
    pub at: u64,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq)]
pub struct Context {
    pub input: u64,
    pub output: u64,
    pub window: u64,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct Queue {
    pub steers: Vec<String>,
    pub followups: Vec<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Note {
    /// `notice` or `error`.
    pub kind: &'static str,
    pub text: String,
    /// The note follows this entry.
    pub after: u64,
    pub at: u64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Live {
    pub entries: Vec<Stamped>,
    pub reply: Option<Reply>,
    /// Calls that have started and have no result in the history yet.
    pub tools: BTreeMap<String, RunningTool>,
    pub queue: Queue,
    pub running: bool,
    /// When the current turn began.
    pub turn_started_at: Option<u64>,
    /// Request start or last nonempty model delta, including while nobody watches.
    pub model_activity_at: Option<u64>,
    pub retry: Option<Retry>,
    pub compacting: bool,
    pub context: Option<Context>,
    /// Notices and errors, which are not part of the history.
    pub notes: Vec<Note>,
    /// Questions waiting for the user.
    pub asks: Vec<Ask>,
    /// Every token used.
    pub spent: Spent,
    /// What runs in the background, and what recently ended.
    pub tasks: TaskList,
}

impl Live {
    pub fn new(mut entries: Vec<Stamped>) -> Live {
        entries.iter_mut().for_each(sanitize_entry);
        Live {
            entries,
            ..Live::default()
        }
    }

    fn note(&mut self, kind: &'static str, text: String) {
        let after = self.entries.last().map_or(0, |entry| entry.id);
        self.notes.push(Note {
            kind,
            text,
            after,
            at: util::unix_millis(),
        });
    }

    fn reply(&mut self) -> &mut Reply {
        self.reply.get_or_insert_with(|| Reply {
            started_at: util::unix_millis(),
            blocks: Vec::new(),
        })
    }

    pub fn apply(&mut self, event: &Event) {
        self.apply_wire(event_for_wire(event.clone()));
    }

    pub(super) fn apply_wire(&mut self, event: Event) {
        match &event {
            Event::Request { .. } => self.model_activity_at = Some(util::unix_millis()),
            Event::TextDelta { text }
            | Event::ThinkingDelta { text }
            | Event::ToolArgsDelta { delta: text, .. }
                if !text.is_empty() =>
            {
                self.model_activity_at = Some(util::unix_millis());
            }
            Event::Entry { entry } if matches!(entry.entry, Entry::Assistant(_)) => {
                self.model_activity_at = None;
            }
            Event::TurnStart
            | Event::TurnEnd
            | Event::Retry { .. }
            | Event::CompactStart
            | Event::History { .. }
            | Event::Interrupted
            | Event::Error { .. } => self.model_activity_at = None,
            _ => {}
        }
        match event {
            Event::TurnStart => {
                self.running = true;
                self.turn_started_at = Some(util::unix_millis());
            }
            Event::Entry { entry } => {
                match &entry.entry {
                    Entry::Assistant(_) => self.reply = None,
                    Entry::ToolResult { call_id, .. } => {
                        self.tools.remove(call_id);
                    }
                    Entry::User {
                        kind: UserKind::Shell,
                        ..
                    } => self.tools.clear(),
                    Entry::User { .. } => {}
                }
                self.entries.push(*entry);
            }
            Event::History { entries } => {
                self.entries = entries;
                self.reply = None;
                self.tools.clear();
                self.notes.clear();
                // What the server last reported no longer describes it.
                self.context = None;
            }
            Event::Request { .. } => {
                // What an abandoned attempt streamed is gone.
                self.reply = None;
                self.retry = None;
            }
            Event::TextDelta { text } => match self.reply().blocks.last_mut() {
                Some(LiveBlock::Text { text: current }) => current.push_str(&text),
                _ => self.reply().blocks.push(LiveBlock::Text { text }),
            },
            Event::ThinkingDelta { text } => match self.reply().blocks.last_mut() {
                Some(LiveBlock::Thinking { text: current }) => current.push_str(&text),
                _ => self.reply().blocks.push(LiveBlock::Thinking { text }),
            },
            Event::ToolArgsDelta { index, name, delta } => {
                let blocks = &mut self.reply().blocks;
                let existing = blocks.iter_mut().find_map(|block| match block {
                    LiveBlock::ToolCall {
                        index: found,
                        name,
                        arguments,
                    } if *found == index => Some((name, arguments)),
                    _ => None,
                });
                match existing {
                    Some((current_name, arguments)) => {
                        if current_name.is_empty() {
                            *current_name = name;
                        }
                        arguments.push_str(&delta);
                    }
                    None => blocks.push(LiveBlock::ToolCall {
                        index,
                        name,
                        arguments: delta,
                    }),
                }
            }
            Event::ToolStart { id, name, summary } => {
                self.tools.insert(
                    id,
                    RunningTool {
                        name,
                        summary,
                        output: String::new(),
                        started_at: util::unix_millis(),
                    },
                );
            }
            Event::CommandOutput { id, chunk } => {
                if let Some(tool) = self.tools.get_mut(&id) {
                    tool.output.push_str(&chunk);
                    keep_tail(&mut tool.output, TOOL_OUTPUT_CHARS);
                }
            }
            // The result entry that follows replaces the running state.
            Event::ToolEnd { id, output, .. } => {
                if let Some(tool) = self.tools.get_mut(&id) {
                    tool.output = output;
                }
            }
            Event::Usage {
                input,
                output,
                context_window,
            } => {
                self.context = Some(Context {
                    input,
                    output,
                    window: context_window,
                });
            }
            Event::Retry {
                reason,
                attempt,
                max,
                delay_ms,
            } => {
                self.reply = None;
                self.retry = Some(Retry {
                    reason,
                    attempt,
                    max,
                    delay_ms,
                    at: util::unix_millis(),
                });
            }
            Event::CompactStart => self.compacting = true,
            Event::CompactEnd { .. } => {
                self.compacting = false;
                self.retry = None;
            }
            Event::Notice { text } => self.note("notice", text),
            Event::Error { text } => self.note("error", text),
            Event::Queue { steers, followups } => {
                self.queue = Queue { steers, followups };
            }
            Event::TurnEnd => {
                self.running = false;
                self.turn_started_at = None;
                self.reply = None;
                self.tools.clear();
                self.retry = None;
                self.compacting = false;
            }
            Event::Asks { asks } => self.asks = asks,
            Event::Tasks { list } => self.tasks = list,
            Event::Spent {
                input,
                cached,
                output,
            } => self.spent.add(input, cached, output),
            Event::UserDelivered { .. } | Event::Interrupted | Event::Idle => {}
        }
    }
}

fn keep_tail(text: &mut String, max_chars: usize) {
    // Cheap check first: bytes bound characters from above.
    if text.len() <= max_chars {
        return;
    }
    if let Some((cut, _)) = text.char_indices().rev().nth(max_chars) {
        text.drain(..cut);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::{Assistant, Block, Protocol, StopReason};
    use serde_json::json;

    #[test]
    fn model_activity_survives_unwatched_streams_and_ignores_queue_updates() {
        let mut live = Live::default();
        live.apply_wire(Event::TurnStart);
        assert_eq!(live.model_activity_at, None);
        live.apply_wire(Event::Request { number: 1 });
        assert!(live.model_activity_at.is_some());
        live.model_activity_at = Some(1);
        live.apply_wire(Event::Queue {
            steers: vec![],
            followups: vec!["later".into()],
        });
        live.apply_wire(Event::TextDelta { text: "".into() });
        assert_eq!(live.model_activity_at, Some(1));
        live.apply_wire(Event::ThinkingDelta { text: "hm".into() });
        assert!(json!(live)["model_activity_at"].as_u64().unwrap() > 1);
        live.apply_wire(Event::TurnEnd);
        assert_eq!(live.model_activity_at, None);
    }

    #[test]
    fn sanitize_strips_block_raw_and_clamps_long_tool_output() {
        let assistant = Entry::Assistant(Assistant {
            protocol: Protocol::Gemini,
            model: "gemini".into(),
            effort: None,
            blocks: vec![
                Block::thinking("plan", Some(json!({"thoughtSignature": "huge-blob"}))),
                Block::text("answer", Some(json!({"raw": true}))),
            ],
            stop: StopReason::EndTurn,
            interrupted: false,
            metrics: None,
        });
        let long_cjk = "测".repeat(LIVE_TOOL_OUTPUT_CHARS + 500);
        let tool = Entry::ToolResult {
            call_id: "c1".into(),
            name: "exec_command".into(),
            output: long_cjk,
            is_error: false,
            batch: 0,
            images: Vec::new(),
        };
        let entries = vec![
            Stamped {
                id: 1,
                at: 0,
                entry: assistant,
            },
            Stamped {
                id: 2,
                at: 0,
                entry: tool,
            },
        ];
        let mut live = Live::default();
        live.apply(&Event::History {
            entries: entries.clone(),
        });
        assert_eq!(live.entries, Live::new(entries).entries);
        let Entry::Assistant(clean) = &live.entries[0].entry else {
            panic!("expected assistant");
        };
        assert!(clean.blocks.iter().all(|b| b.raw.is_none()));
        let Entry::ToolResult { output, .. } = &live.entries[1].entry else {
            panic!("expected tool result");
        };
        assert_eq!(output.chars().count(), LIVE_TOOL_OUTPUT_CHARS + 2);
        assert!(output.ends_with("\n…"));
    }
}
