//! What an interface needs to draw a conversation, kept up to date from the
//! kernel's events. A client that attaches at any moment gets this, then the
//! events that follow it.

use std::borrow::Cow;
use std::collections::BTreeMap;

use serde::Serialize;

use crate::ask::Ask;
use crate::event::Event;
use crate::goal::Goal;
use crate::message::{Assistant, Block, Entry, UserKind};
use crate::store::{Spent, Stamped};
use crate::tasks::TaskList;
use crate::util;

/// Command output kept per running call; the log file has everything.
const TOOL_OUTPUT_CHARS: usize = 20_000;
/// Tool output kept in UI snapshots (matches the renderer's display limit).
pub(crate) const LIVE_TOOL_OUTPUT_CHARS: usize = 8_000;

fn clamp_chars(text: &str, max_chars: usize) -> String {
    if text.len() <= max_chars {
        return text.to_string();
    }
    match text.char_indices().nth(max_chars) {
        Some((cut, _)) => {
            let mut out = String::with_capacity(cut + 4);
            out.push_str(&text[..cut]);
            out.push_str("\n…");
            out
        }
        None => text.to_string(),
    }
}

/// Strips protocol-only `raw` payloads and clamps huge tool outputs for UI/CLI snapshots.
pub(crate) fn sanitize_entry(entry: &Entry) -> Entry {
    match entry {
        Entry::Assistant(reply) => Entry::Assistant(Assistant {
            protocol: reply.protocol,
            model: reply.model.clone(),
            blocks: reply
                .blocks
                .iter()
                .map(|block| Block {
                    body: block.body.clone(),
                    raw: None,
                })
                .collect(),
            stop: reply.stop,
            interrupted: reply.interrupted,
            metrics: reply.metrics,
        }),
        Entry::ToolResult {
            call_id,
            name,
            output,
            is_error,
            batch,
            images,
        } => Entry::ToolResult {
            call_id: call_id.clone(),
            name: name.clone(),
            output: clamp_chars(output, LIVE_TOOL_OUTPUT_CHARS),
            is_error: *is_error,
            batch: *batch,
            images: images.clone(),
        },
        Entry::User { .. } => entry.clone(),
    }
}

pub(crate) fn sanitize_stamped(stamped: &Stamped) -> Stamped {
    Stamped {
        id: stamped.id,
        at: stamped.at,
        entry: sanitize_entry(&stamped.entry),
    }
}

pub(crate) fn event_for_wire(event: &Event) -> Cow<'_, Event> {
    match event {
        Event::Entry { entry } => Cow::Owned(Event::Entry {
            entry: Box::new(sanitize_stamped(entry)),
        }),
        Event::History { entries } => Cow::Owned(Event::History {
            entries: entries.iter().map(sanitize_stamped).collect(),
        }),
        Event::ToolEnd {
            id,
            name,
            is_error,
            output,
        } if output.len() > LIVE_TOOL_OUTPUT_CHARS => Cow::Owned(Event::ToolEnd {
            id: id.clone(),
            name: name.clone(),
            is_error: *is_error,
            output: clamp_chars(output, LIVE_TOOL_OUTPUT_CHARS),
        }),
        _ => Cow::Borrowed(event),
    }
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
    pub retry: Option<Retry>,
    pub compacting: bool,
    pub context: Option<Context>,
    /// Notices and errors, which are not part of the history.
    pub notes: Vec<Note>,
    /// Questions waiting for the user.
    pub asks: Vec<Ask>,
    pub goal: Option<Goal>,
    /// Every token used, subagents included.
    pub spent: Spent,
    /// What runs in the background, and what recently ended.
    pub tasks: TaskList,
    /// The conversations of the subagents listed there.
    pub agents: BTreeMap<String, Live>,
}

impl Live {
    pub fn new(entries: Vec<Stamped>) -> Live {
        Live {
            entries: entries.iter().map(sanitize_stamped).collect(),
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
                self.entries.push(sanitize_stamped(entry));
            }
            Event::History { entries } => {
                self.entries = entries.iter().map(sanitize_stamped).collect();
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
                Some(LiveBlock::Text { text: current }) => current.push_str(text),
                _ => self
                    .reply()
                    .blocks
                    .push(LiveBlock::Text { text: text.clone() }),
            },
            Event::ThinkingDelta { text } => match self.reply().blocks.last_mut() {
                Some(LiveBlock::Thinking { text: current }) => current.push_str(text),
                _ => self
                    .reply()
                    .blocks
                    .push(LiveBlock::Thinking { text: text.clone() }),
            },
            Event::ToolArgsDelta { index, name, delta } => {
                let blocks = &mut self.reply().blocks;
                let existing = blocks.iter_mut().find_map(|block| match block {
                    LiveBlock::ToolCall {
                        index: found,
                        name,
                        arguments,
                    } if found == index => Some((name, arguments)),
                    _ => None,
                });
                match existing {
                    Some((current_name, arguments)) => {
                        if current_name.is_empty() {
                            current_name.clone_from(name);
                        }
                        arguments.push_str(delta);
                    }
                    None => blocks.push(LiveBlock::ToolCall {
                        index: *index,
                        name: name.clone(),
                        arguments: delta.clone(),
                    }),
                }
            }
            Event::ToolStart { id, name, summary } => {
                self.tools.insert(
                    id.clone(),
                    RunningTool {
                        name: name.clone(),
                        summary: summary.clone(),
                        output: String::new(),
                        started_at: util::unix_millis(),
                    },
                );
            }
            Event::CommandOutput { id, chunk } => {
                if let Some(tool) = self.tools.get_mut(id) {
                    tool.output.push_str(chunk);
                    keep_tail(&mut tool.output, TOOL_OUTPUT_CHARS);
                }
            }
            // The result entry that follows replaces the running state.
            Event::ToolEnd { id, output, .. } => {
                if let Some(tool) = self.tools.get_mut(id) {
                    tool.output = clamp_chars(output, LIVE_TOOL_OUTPUT_CHARS);
                }
            }
            Event::Usage {
                input,
                output,
                context_window,
            } => {
                self.context = Some(Context {
                    input: *input,
                    output: *output,
                    window: *context_window,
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
                    reason: reason.clone(),
                    attempt: *attempt,
                    max: *max,
                    delay_ms: *delay_ms,
                    at: util::unix_millis(),
                });
            }
            Event::CompactStart => self.compacting = true,
            Event::CompactEnd { .. } => {
                self.compacting = false;
                self.retry = None;
            }
            Event::Notice { text } => self.note("notice", text.clone()),
            Event::Error { text } => self.note("error", text.clone()),
            Event::Queue { steers, followups } => {
                self.queue = Queue {
                    steers: steers.clone(),
                    followups: followups.clone(),
                };
            }
            Event::TurnEnd => {
                self.running = false;
                self.turn_started_at = None;
                self.reply = None;
                self.tools.clear();
                self.retry = None;
                self.compacting = false;
            }
            Event::Asks { asks } => self.asks.clone_from(asks),
            Event::Goal { goal } => self.goal.clone_from(goal),
            Event::Tasks { list } => {
                self.tasks = list.clone();
                // What is no longer listed is forgotten.
                self.agents
                    .retain(|id, _| list.tasks.iter().any(|task| task.id == *id));
            }
            Event::Spent {
                input,
                cached,
                output,
            } => self.spent.add(*input, *cached, *output),
            Event::Agent { id, event } => {
                // What a subagent uses is part of what the conversation uses.
                if let Event::Spent {
                    input,
                    cached,
                    output,
                } = **event
                {
                    self.spent.add(input, cached, output);
                }
                self.agents.entry(id.clone()).or_default().apply(event);
            }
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
    use crate::message::{Protocol, StopReason};
    use serde_json::json;

    #[test]
    fn sanitize_strips_block_raw_and_clamps_long_tool_output() {
        let assistant = Entry::Assistant(Assistant {
            protocol: Protocol::Gemini,
            model: "gemini".into(),
            blocks: vec![
                Block::thinking("plan", Some(json!({"thoughtSignature": "huge-blob"}))),
                Block::text("answer", Some(json!({"raw": true}))),
            ],
            stop: StopReason::EndTurn,
            interrupted: false,
            metrics: None,
        });
        let Entry::Assistant(clean) = sanitize_entry(&assistant) else {
            panic!("expected assistant");
        };
        assert!(clean.blocks.iter().all(|b| b.raw.is_none()));

        let long_cjk = "测".repeat(LIVE_TOOL_OUTPUT_CHARS + 500);
        let tool = Entry::ToolResult {
            call_id: "c1".into(),
            name: "exec_command".into(),
            output: long_cjk,
            is_error: false,
            batch: 0,
            images: Vec::new(),
        };
        let Entry::ToolResult { output, .. } = sanitize_entry(&tool) else {
            panic!("expected tool result");
        };
        assert_eq!(output.chars().count(), LIVE_TOOL_OUTPUT_CHARS + 2);
        assert!(output.ends_with("\n…"));
    }
}
