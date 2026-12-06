//! The four protocol adapters. They only translate: unified history into a
//! request, and a response stream back into unified blocks.

mod anthropic;
mod chat;
mod gemini;
mod responses;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::config::Provider;
use crate::message::{Block, BlockBody, Entry, Image, Protocol, StopReason, ToolCall};
use crate::retry::ProviderError;

pub use gemini::DUMMY_SIGNATURE;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

pub struct RequestContext<'a> {
    pub system: &'a str,
    pub tools: &'a [ToolSpec],
    pub history: &'a [Entry],
    pub session_id: &'a str,
    pub max_output_tokens: u64,
}

#[derive(Debug, Clone)]
pub struct HttpRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SseEvent {
    pub event: Option<String>,
    pub data: String,
}

/// Something new in a response stream.
#[derive(Debug, Clone, PartialEq)]
pub enum Update {
    Text(String),
    Thinking(String),
    ToolArgs {
        index: usize,
        name: String,
        delta: String,
    },
    /// The model finished writing this call: it may run now.
    ToolCall(ToolCall),
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Usage {
    /// All input tokens, cached ones included.
    pub input: u64,
    /// Of `input`, how many were read from the service's cache.
    pub cached: u64,
    pub output: u64,
    /// Of `output`, how many were reasoning, where the service says so.
    pub reasoning: u64,
}

/// What to keep of a reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Keep {
    /// The stream ended normally.
    All,
    /// It failed: only finished blocks.
    Finished,
    /// The user cut it off: finished blocks and the text written so far.
    FinishedAndText,
}

pub trait Parser: Send {
    fn feed(&mut self, event: &SseEvent, out: &mut Vec<Update>) -> Result<(), ProviderError>;
    /// The server said the reply is over.
    fn is_complete(&self) -> bool;
    fn stop(&self) -> StopReason;
    fn usage(&self) -> Option<Usage>;
    fn slots(&self) -> &Slots;
}

/// One block being assembled from a stream.
#[derive(Debug, Clone)]
pub struct Slot {
    pub block: Block,
    pub done: bool,
}

/// Blocks in arrival order.
#[derive(Debug, Default)]
pub struct Slots(pub Vec<Slot>);

impl Slots {
    pub fn push(&mut self, block: Block, done: bool) -> usize {
        self.0.push(Slot { block, done });
        self.0.len() - 1
    }

    /// Whether any text or tool call arrived completely. Once one has, the
    /// request must not be sent again.
    pub fn has_finished_content(&self) -> bool {
        self.0
            .iter()
            .any(|slot| slot.done && !slot.block.is_thinking() && !is_blank(&slot.block))
    }

    pub fn collect(&self, keep: Keep) -> Vec<Block> {
        let mut blocks: Vec<Block> = self
            .0
            .iter()
            .filter(|slot| match keep {
                Keep::All => slot.done || !matches!(slot.block.body, BlockBody::ToolCall(_)),
                Keep::Finished => slot.done,
                Keep::FinishedAndText => {
                    slot.done || matches!(slot.block.body, BlockBody::Text { .. })
                }
            })
            .filter(|slot| match &slot.block.body {
                // A finished part may carry no text and still must go back
                // (a signature). One that was cut off must say something:
                // services reject empty and blank text.
                BlockBody::Text { text } if slot.done => {
                    !text.is_empty() || slot.block.raw.is_some()
                }
                BlockBody::Text { text } => !text.trim().is_empty(),
                _ => true,
            })
            .map(|slot| slot.block.clone())
            .collect();
        if keep != Keep::All {
            // Reasoning with nothing after it is not known to be accepted back.
            while blocks.last().is_some_and(Block::is_thinking) {
                blocks.pop();
            }
        }
        blocks
    }
}

fn is_blank(block: &Block) -> bool {
    matches!(&block.body, BlockBody::Text { text } if text.is_empty())
}

/// Whether a reply says or does anything.
pub fn has_substance(blocks: &[Block]) -> bool {
    blocks
        .iter()
        .any(|block| !block.is_thinking() && !is_blank(block))
}

/// Where a request goes: `path` appended directly to `provider.base_url`.
/// Any version segment (`/v1`, `/v1beta`, etc.) belongs in `base_url` itself.
pub(crate) fn url_of(provider: &Provider, path: &str) -> String {
    format!("{}/{path}", provider.base_url.trim_end_matches('/'))
}

/// `base` with the version segment added when it has none.
pub(crate) fn endpoint(base: &str, version: &str, path: &str) -> String {
    let base = base.trim_end_matches('/');
    let last = base.rsplit('/').next().unwrap_or_default();
    let versioned = last
        .strip_prefix('v')
        .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()));
    if versioned {
        format!("{base}/{path}")
    } else {
        format!("{base}/{version}/{path}")
    }
}

fn merge_extra(body: &mut Value, extra: &Map<String, Value>) {
    let Some(body) = body.as_object_mut() else {
        return;
    };
    for (key, value) in extra {
        match (body.get_mut(key), value) {
            (Some(Value::Object(current)), Value::Object(added)) => {
                for (key, value) in added {
                    current.insert(key.clone(), value.clone());
                }
            }
            _ => {
                body.insert(key.clone(), value.clone());
            }
        }
    }
}

fn data_url(image: &Image) -> String {
    format!("data:{};base64,{}", image.media_type, image.data)
}

/// Tool call ids from another protocol, limited to characters all accept.
fn portable_id(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Maximum number of historical tool-result images sent on the wire in one request.
const MAX_WIRE_TOOL_IMAGES: usize = 12;
/// Maximum total base64 bytes of historical tool-result images sent on the wire (~9 MB raw).
const MAX_WIRE_TOOL_IMAGE_BYTES: usize = 12 * 1024 * 1024;
/// Generous ceiling for fresh (never-yet-observed) tool results right after the last assistant turn.
const MAX_WIRE_FRESH_IMAGE_BYTES: usize = 16 * 1024 * 1024;

/// Caps historical tool-result images sent on the wire so multi-turn image sessions
/// never hit HTTP payload limits (413) before compaction, preserves fresh unobserved
/// tool results, and strips all images cleanly when switching to a text-only model.
fn prepare_wire_history<'a>(
    history: &'a [Entry],
    allow_images: bool,
) -> std::borrow::Cow<'a, [Entry]> {
    let mut tool_img_count = 0usize;
    let mut tool_img_bytes = 0usize;
    let mut any_user_img = false;
    for entry in history {
        match entry {
            Entry::ToolResult { images, .. } => {
                tool_img_count += images.len();
                tool_img_bytes += images.iter().map(|i| i.data.len()).sum::<usize>();
            }
            Entry::User { images, .. } if !images.is_empty() => any_user_img = true,
            _ => {}
        }
    }
    if (allow_images
        && tool_img_count <= MAX_WIRE_TOOL_IMAGES
        && tool_img_bytes <= MAX_WIRE_TOOL_IMAGE_BYTES)
        || (!allow_images && tool_img_count == 0 && !any_user_img)
    {
        return std::borrow::Cow::Borrowed(history);
    }

    let mut trimmed = history.to_vec();
    if !allow_images {
        for entry in &mut trimmed {
            match entry {
                Entry::ToolResult { output, images, .. } if !images.is_empty() => {
                    images.clear();
                    if output.is_empty() {
                        output.push_str("[image omitted: current model does not support images]");
                    }
                }
                Entry::User { text, images, .. } if !images.is_empty() => {
                    let count = images.len();
                    images.clear();
                    let note = if count == 1 {
                        "[1 image omitted: current model does not support images]".to_string()
                    } else {
                        format!("[{count} images omitted: current model does not support images]")
                    };
                    if text.is_empty() {
                        *text = note;
                    } else {
                        text.push_str("\n\n");
                        text.push_str(&note);
                    }
                }
                _ => {}
            }
        }
        return std::borrow::Cow::Owned(trimmed);
    }

    // Entries after the final assistant turn are fresh tool results not yet seen by the model.
    let fresh_start = trimmed
        .iter()
        .rposition(|entry| matches!(entry, Entry::Assistant(_)))
        .map_or(0, |pos| pos + 1);

    // Retain all fresh images (up to MAX_WIRE_FRESH_IMAGE_BYTES) plus a strictly contiguous
    // suffix of older historical images within MAX_WIRE_TOOL_IMAGES / MAX_WIRE_TOOL_IMAGE_BYTES.
    let mut kept_count = 0usize;
    let mut kept_bytes = 0usize;
    let mut history_exhausted = false;
    for (entry_idx, entry) in trimmed.iter_mut().enumerate().rev() {
        let Entry::ToolResult { output, images, .. } = entry else {
            continue;
        };
        if images.is_empty() {
            continue;
        }
        let is_fresh = entry_idx >= fresh_start;
        let mut keep_flags = vec![false; images.len()];
        for (i, image) in images.iter().enumerate().rev() {
            let len = image.data.len();
            let keep = if is_fresh {
                kept_bytes + len <= MAX_WIRE_FRESH_IMAGE_BYTES || kept_count == 0
            } else if !history_exhausted
                && kept_count < MAX_WIRE_TOOL_IMAGES
                && kept_bytes + len <= MAX_WIRE_TOOL_IMAGE_BYTES
            {
                true
            } else {
                history_exhausted = true;
                false
            };
            if keep {
                keep_flags[i] = true;
                kept_count += 1;
                kept_bytes += len;
            }
        }
        let mut dropped_labels = Vec::new();
        let mut dropped = 0usize;
        let mut idx = 0usize;
        images.retain(|img| {
            let keep = keep_flags[idx];
            idx += 1;
            if !keep {
                dropped += 1;
                if let Some(label) = &img.label {
                    dropped_labels.push(label.clone());
                }
            }
            keep
        });
        if dropped > 0 {
            if !output.is_empty() {
                output.push('\n');
            }
            let detail = if dropped_labels.is_empty() {
                format!(
                    "{dropped} earlier image{}",
                    if dropped == 1 { "" } else { "s" }
                )
            } else {
                format!(
                    "earlier image{}: {}",
                    if dropped == 1 { "" } else { "s" },
                    dropped_labels.join(", ")
                )
            };
            output.push_str(&format!(
                "[{detail} omitted from request context; call view_image to inspect again]"
            ));
        }
    }
    std::borrow::Cow::Owned(trimmed)
}

pub fn build_request(
    provider: &Provider,
    api_key: Option<&str>,
    context: &RequestContext<'_>,
) -> HttpRequest {
    let wire_history = prepare_wire_history(context.history, provider.supports_images());
    let wire_context = RequestContext {
        system: context.system,
        tools: context.tools,
        history: &wire_history,
        session_id: context.session_id,
        max_output_tokens: context.max_output_tokens,
    };
    let mut request = match provider.protocol {
        Protocol::Anthropic => anthropic::request(provider, api_key, &wire_context),
        Protocol::OpenaiResponses => responses::request(provider, api_key, &wire_context),
        Protocol::OpenaiChat => chat::request(provider, api_key, &wire_context),
        Protocol::Gemini => gemini::request(provider, api_key, &wire_context),
    };
    merge_extra(&mut request.body, &provider.extra_body);
    request
        .headers
        .push(("content-type".into(), "application/json".into()));
    for (name, value) in &provider.headers {
        request
            .headers
            .retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
        request.headers.push((name.clone(), value.clone()));
    }
    request
}

pub fn parser(protocol: Protocol) -> Box<dyn Parser> {
    match protocol {
        Protocol::Anthropic => Box::<anthropic::AnthropicParser>::default(),
        Protocol::OpenaiResponses => Box::<responses::ResponsesParser>::default(),
        Protocol::OpenaiChat => Box::<chat::ChatParser>::default(),
        Protocol::Gemini => Box::<gemini::GeminiParser>::default(),
    }
}

/// The JSON payload of an event.
fn json(event: &SseEvent) -> Result<Value, ProviderError> {
    serde_json::from_str(&event.data)
        .map_err(|error| ProviderError::transient(format!("the server sent invalid JSON: {error}")))
}

fn string<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn number(value: &Value, key: &str) -> u64 {
    value.get(key).and_then(Value::as_u64).unwrap_or_default()
}

/// Appends to a string field of a JSON object.
fn append_field(object: &mut Value, key: &str, more: &str) {
    let mut text = string(object, key).to_string();
    text.push_str(more);
    object[key] = Value::String(text);
}

#[cfg(test)]
mod tests;
