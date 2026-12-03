//! What the kernel tells an interface. Events are not stored.

use serde::Serialize;

use crate::ask::Ask;
use crate::goal::Goal;
use crate::message::UserKind;
use crate::store::Stamped;
use crate::tasks::TaskList;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    TurnStart,
    /// An entry was added to the history.
    Entry {
        entry: Box<Stamped>,
    },
    /// The history was replaced, by compaction or by going back.
    History {
        entries: Vec<Stamped>,
    },
    /// A user message entered the history and goes out with the next request.
    UserDelivered {
        text: String,
        kind: UserKind,
        #[serde(default)]
        internal: bool,
    },
    Request {
        number: u64,
    },
    TextDelta {
        text: String,
    },
    ThinkingDelta {
        text: String,
    },
    /// Tool arguments while the model is still writing them.
    /// `index` tells apart calls written at the same time.
    ToolArgsDelta {
        index: usize,
        name: String,
        delta: String,
    },
    ToolStart {
        id: String,
        name: String,
        summary: String,
    },
    CommandOutput {
        id: String,
        chunk: String,
    },
    ToolEnd {
        id: String,
        name: String,
        is_error: bool,
        output: String,
    },
    Usage {
        input: u64,
        output: u64,
        context_window: u64,
    },
    /// Tokens a request used, whatever it was for.
    Spent {
        input: u64,
        cached: u64,
        output: u64,
    },
    Retry {
        reason: String,
        attempt: u32,
        max: u32,
        delay_ms: u64,
    },
    CompactStart,
    CompactEnd {
        ok: bool,
    },
    Notice {
        text: String,
    },
    Error {
        text: String,
    },
    Interrupted,
    TurnEnd,
    /// The undelivered messages changed. Sent by `irisd`.
    Queue {
        steers: Vec<String>,
        followups: Vec<String>,
    },
    /// The questions waiting for the user changed. Sent by `irisd`.
    Asks {
        asks: Vec<Ask>,
    },
    /// The goal changed. Sent by `irisd`.
    Goal {
        goal: Option<Goal>,
    },
    /// What runs in the background changed.
    Tasks {
        #[serde(flatten)]
        list: TaskList,
    },
    /// Something happened in the conversation of a subagent.
    Agent {
        id: String,
        event: Box<Event>,
    },
    /// Nothing is running and nothing is queued.
    Idle,
}
