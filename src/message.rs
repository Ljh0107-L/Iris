//! The unified conversation format every protocol adapter translates.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Protocol {
    Anthropic,
    OpenaiResponses,
    OpenaiChat,
    Gemini,
}

impl Protocol {
    pub const ALL: [Protocol; 4] = [
        Protocol::Anthropic,
        Protocol::OpenaiResponses,
        Protocol::OpenaiChat,
        Protocol::Gemini,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Protocol::Anthropic => "anthropic",
            Protocol::OpenaiResponses => "openai-responses",
            Protocol::OpenaiChat => "openai-chat",
            Protocol::Gemini => "gemini",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UserKind {
    Input,
    Steer,
    /// A recurring schedule firing in its owning session.
    Cron,
    /// The first task sent to a new child by its parent session.
    Delegated,
    Interrupted,
    Notice,
    Summary,
    /// A command the user ran directly, with its output.
    Shell,
    /// Read only: converted to ordinary history during replay.
    #[serde(rename = "goal")]
    LegacyGoal,
    /// News of background tasks. Not from the user.
    Task,
}

/// A picture attached to a message or returned by a tool, base64 encoded.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Image {
    pub media_type: String,
    pub data: String,
    /// Optional filename or path label (set by file-reading tools for UI & multi-image clarity).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// A message on its way into the conversation.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Outgoing {
    pub text: String,
    pub images: Vec<Image>,
    /// `text` is a command to run, not a message for the model.
    pub shell: bool,
    /// Set by the daemon, never inferred from text or accepted from an RPC.
    pub(crate) source: Source,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Source {
    #[default]
    User,
    Cron,
    Delegated,
}

impl Outgoing {
    pub(crate) fn cron(text: String) -> Self {
        Self {
            source: Source::Cron,
            ..Self::from(text)
        }
    }

    pub(crate) fn delegated(text: String) -> Self {
        Self {
            source: Source::Delegated,
            ..Self::from(text)
        }
    }

    pub(crate) fn is_user(&self) -> bool {
        self.source == Source::User
    }

    pub(crate) fn kind(&self, user_kind: UserKind) -> UserKind {
        match self.source {
            Source::User => user_kind,
            Source::Cron => UserKind::Cron,
            Source::Delegated => UserKind::Delegated,
        }
    }

    /// How a message waiting to be sent reads.
    pub fn shown(&self) -> String {
        if self.shell {
            format!("!{}", self.text)
        } else {
            self.text.clone()
        }
    }
}

impl From<String> for Outgoing {
    fn from(text: String) -> Self {
        Outgoing {
            text,
            ..Outgoing::default()
        }
    }
}

impl From<&str> for Outgoing {
    fn from(text: &str) -> Self {
        Outgoing::from(text.to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// The JSON text exactly as the model produced it.
    pub arguments: String,
}

impl ToolCall {
    /// The arguments as an object. Empty text means no arguments.
    pub fn parsed(&self) -> Result<Value, String> {
        if self.arguments.trim().is_empty() {
            return Ok(Value::Object(Default::default()));
        }
        match serde_json::from_str::<Value>(&self.arguments) {
            Ok(value @ Value::Object(_)) => Ok(value),
            Ok(_) => Err("tool arguments must be a JSON object".into()),
            Err(error) => Err(format!("tool arguments are not valid JSON: {error}")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BlockBody {
    Text { text: String },
    Thinking { text: String },
    ToolCall(ToolCall),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Block {
    #[serde(flatten)]
    pub body: BlockBody,
    /// Protocol-native data, sent back unchanged to the same protocol.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<Value>,
}

impl Block {
    pub fn text(text: impl Into<String>, raw: Option<Value>) -> Self {
        Block {
            body: BlockBody::Text { text: text.into() },
            raw,
        }
    }

    pub fn thinking(text: impl Into<String>, raw: Option<Value>) -> Self {
        Block {
            body: BlockBody::Thinking { text: text.into() },
            raw,
        }
    }

    pub fn tool_call(call: ToolCall, raw: Option<Value>) -> Self {
        Block {
            body: BlockBody::ToolCall(call),
            raw,
        }
    }

    pub fn as_tool_call(&self) -> Option<&ToolCall> {
        match &self.body {
            BlockBody::ToolCall(call) => Some(call),
            _ => None,
        }
    }

    pub fn is_thinking(&self) -> bool {
        matches!(self.body, BlockBody::Thinking { .. })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    EndTurn,
    ToolUse,
    MaxTokens,
    /// Anthropic `pause_turn`: send the reply back and ask again.
    Pause,
    Refusal,
    /// The reply was cut short by the user or by a failure.
    Cut,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Assistant {
    pub protocol: Protocol,
    pub model: String,
    /// Effective Responses effort at this boundary, for stateless wire replay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    pub blocks: Vec<Block>,
    pub stop: StopReason,
    #[serde(default)]
    pub interrupted: bool,
    /// What the request that wrote this took. For interfaces; never sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metrics: Option<Metrics>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Metrics {
    /// All input tokens, cached ones included.
    pub input: u64,
    pub cached: u64,
    pub output: u64,
    pub reasoning: u64,
    /// From sending the request to the first output.
    pub wait_ms: Option<u64>,
    /// From sending the request to its end.
    pub total_ms: u64,
    /// Whether the reasoning was streamed, and so is inside the timing.
    pub thought: bool,
}

impl Assistant {
    /// Stops this reply's signed thinking from being sent again; its words stay
    /// for the interface. The Messages API ties each such block to everything
    /// before it, so it must not go back once any of that has changed.
    pub fn retire_thinking(&mut self) {
        if self.protocol == Protocol::Anthropic {
            for block in self.blocks.iter_mut().filter(|block| block.is_thinking()) {
                block.raw = None;
            }
        }
    }

    pub fn tool_calls(&self) -> impl Iterator<Item = &ToolCall> {
        self.blocks.iter().filter_map(Block::as_tool_call)
    }

    pub fn text(&self) -> String {
        self.blocks
            .iter()
            .filter_map(|block| match &block.body {
                BlockBody::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum Entry {
    User {
        text: String,
        kind: UserKind,
        batch: u64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<Image>,
    },
    Assistant(Assistant),
    ToolResult {
        call_id: String,
        name: String,
        output: String,
        is_error: bool,
        batch: u64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<Image>,
    },
}

impl Entry {
    pub fn batch(&self) -> Option<u64> {
        match self {
            Entry::User { batch, .. } | Entry::ToolResult { batch, .. } => Some(*batch),
            Entry::Assistant(_) => None,
        }
    }
}

/// Splits history into the runs adapters may merge into one wire message:
/// one assistant reply, or adjacent user-side entries first sent together.
/// Adjacent tool results always belong together: nothing can be sent between
/// the results of one reply.
pub fn groups(history: &[Entry]) -> Vec<&[Entry]> {
    history.chunk_by(joins).collect()
}

fn joins(previous: &Entry, next: &Entry) -> bool {
    if matches!(
        (previous, next),
        (Entry::ToolResult { .. }, Entry::ToolResult { .. })
    ) {
        return true;
    }
    next.batch().is_some() && next.batch() == previous.batch()
}
