//! The four protocol adapters. They only translate: unified history into a
//! request, and a response stream back into unified blocks.

mod anthropic;
mod chat;
mod gemini;
mod responses;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::config::Provider;
use crate::message::{Block, BlockBody, Entry, Image, Protocol, StopReason, ToolCall};
use crate::retry::ProviderError;

pub use gemini::DUMMY_SIGNATURE;
pub(crate) use responses::ResponseCache;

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
    /// A missing read counter is not a reported zero.
    pub cache_read_reported: bool,
    pub cache_write: Option<u64>,
    pub cache_miss: Option<CacheMiss>,
    pub output: u64,
    /// Of `output`, how many were reasoning, where the service says so.
    pub reasoning: u64,
}

/// Only these categories can reach the usage logs, never diagnostic text or IDs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheMiss {
    ModelChanged,
    PromptCacheKeyChanged,
    ServiceTierChanged,
    ToolsChanged,
    TextFormatChanged,
    ReasoningEffortChanged,
    VerbosityChanged,
    ContextCompacted,
    InputChanged,
    PrefixMismatch,
    PromptTooShort,
    CacheExpired,
    CacheEvicted,
    #[serde(other)]
    Other,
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
    /// Only for an in-memory comparison with the next request.
    fn response_id(&self) -> Option<&str> {
        None
    }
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
    fn normal_stop(&self) -> StopReason {
        if self.0.iter().any(|s| s.block.as_tool_call().is_some()) {
            StopReason::ToolUse
        } else {
            StopReason::EndTurn
        }
    }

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
    if without_version(base).is_some() {
        format!("{base}/{path}")
    } else {
        format!("{base}/{version}/{path}")
    }
}

pub(crate) fn without_version(base: &str) -> Option<&str> {
    let (prefix, version) = base.rsplit_once('/')?;
    version
        .strip_prefix('v')?
        .starts_with(|c: char| c.is_ascii_digit())
        .then_some(prefix)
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

fn bearer(key: Option<&str>) -> Vec<(String, String)> {
    key.into_iter()
        .map(|k| ("authorization".into(), format!("Bearer {k}")))
        .collect()
}

/// Anthropic and Responses carry images inside the tool result itself.
fn tool_output(
    output: &str,
    images: &[Image],
    text_type: &str,
    image_part: fn(&Image) -> Value,
) -> Value {
    if images.is_empty() {
        return Value::String(output.into());
    }
    let text = |s: &str| json!({"type":text_type, "text":s});
    let mut parts = Vec::with_capacity(images.len() * 2 + 1);
    if !output.is_empty() {
        parts.push(text(output));
    }
    for image in images {
        if images.len() > 1
            && let Some(label) = &image.label
        {
            parts.push(text(&format!("[Image: {label}]")));
        }
        parts.push(image_part(image));
    }
    Value::Array(parts)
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

/// Normal budget when adding tool images to history.
const MAX_WIRE_TOOL_IMAGES: usize = 12;
const MAX_WIRE_TOOL_IMAGE_BYTES: usize = 12 * 1024 * 1024;
/// One batch of parallel calls may need more room. Bound even tiny images
/// (vision tokens) and old, less compressed results (base64 bytes).
const MAX_WIRE_FRESH_IMAGES: usize = 16;
const MAX_WIRE_FRESH_IMAGE_BYTES: usize = 16 * 1024 * 1024;
/// How many images are left out at a time. One at a time would change what was
/// already sent, and so lose the cache, with every new image.
const WIRE_IMAGE_STEP: usize = 6;

/// Replay a request boundary. `out..seen` is the previous request's window;
/// `seen..` is the new batch. A text-only follow-up must not evict images just
/// because the model has now seen a batch larger than the normal budget.
fn left_out(sizes: &[usize], seen: usize, mut out: usize) -> usize {
    if seen == sizes.len() {
        return out;
    }
    let mut bytes = sizes[out..].iter().sum::<usize>();
    while out < seen
        && (sizes.len() - out > MAX_WIRE_TOOL_IMAGES || bytes > MAX_WIRE_TOOL_IMAGE_BYTES)
    {
        let next = (out + WIRE_IMAGE_STEP).min(seen);
        bytes -= sizes[out..next].iter().sum::<usize>();
        out = next;
    }
    // Images the model has not seen go only if the request would be too big.
    while sizes.len() - out > MAX_WIRE_FRESH_IMAGES || bytes > MAX_WIRE_FRESH_IMAGE_BYTES {
        bytes -= sizes[out];
        out += 1;
    }
    out
}

/// Caps historical tool-result images sent on the wire so multi-turn image sessions
/// never hit HTTP payload limits (413) before compaction, and strips all images
/// cleanly when switching to a text-only model.
///
/// What a request leaves out depends on the history alone, so it can be told what
/// each earlier request left out: signed thinking goes back only if everything
/// before it is still as it was when it was signed.
fn prepare_wire_history<'a>(
    history: &'a [Entry],
    allow_images: bool,
) -> std::borrow::Cow<'a, [Entry]> {
    if !allow_images {
        let any = history.iter().any(|entry| match entry {
            Entry::User { images, .. } | Entry::ToolResult { images, .. } => !images.is_empty(),
            Entry::Assistant(_) => false,
        });
        if !any {
            return std::borrow::Cow::Borrowed(history);
        }
        let mut trimmed = history.to_vec();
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

    let mut sizes = Vec::new();
    let mut seen = 0;
    let mut out = 0;
    // For each reply: where it is, the images before it, and how many of those
    // its request left out.
    let mut replies = Vec::new();
    for (index, entry) in history.iter().enumerate() {
        match entry {
            Entry::ToolResult { images, .. } => {
                sizes.extend(images.iter().map(|image| image.data.len()));
            }
            Entry::Assistant(_) => {
                out = left_out(&sizes, seen, out);
                replies.push((index, sizes.len(), out));
                seen = sizes.len();
            }
            Entry::User { .. } => {}
        }
    }
    let out = left_out(&sizes, seen, out);
    if out == 0 {
        return std::borrow::Cow::Borrowed(history);
    }

    // Don't clone the base64 of every omitted image just to drain it again.
    let mut trimmed = Vec::with_capacity(history.len());
    let mut remaining = out;
    for entry in history {
        let Entry::ToolResult {
            call_id,
            name,
            output,
            is_error,
            batch,
            images,
        } = entry
        else {
            trimmed.push(entry.clone());
            continue;
        };
        let here = remaining.min(images.len());
        if here == 0 {
            trimmed.push(entry.clone());
            continue;
        }
        remaining -= here;
        let dropped_labels: Vec<_> = images[..here]
            .iter()
            .filter_map(|image| image.label.as_deref())
            .collect();
        let mut output = output.clone();
        if !output.is_empty() {
            output.push('\n');
        }
        let plural = if here == 1 { "" } else { "s" };
        let detail = if dropped_labels.is_empty() {
            format!("{here} earlier image{plural}")
        } else {
            format!("earlier image{plural}: {}", dropped_labels.join(", "))
        };
        output.push_str(&format!(
            "[{detail} omitted from request context; call view_image to inspect again]"
        ));
        trimmed.push(Entry::ToolResult {
            call_id: call_id.clone(),
            name: name.clone(),
            output,
            is_error: *is_error,
            batch: *batch,
            images: images[here..].to_vec(),
        });
    }
    for (index, images_before, left_then) in replies {
        if out.min(images_before) != left_then
            && let Entry::Assistant(reply) = &mut trimmed[index]
        {
            reply.retire_thinking();
        }
    }
    std::borrow::Cow::Owned(trimmed)
}

pub(crate) const SESSION_UUID: &str = "{session_uuid}";

pub fn build_request(
    provider: &Provider,
    api_key: Option<&str>,
    context: &RequestContext<'_>,
) -> HttpRequest {
    build_request_with_cache(provider, api_key, context, &ResponseCache::default())
}

pub(crate) fn build_request_with_cache(
    provider: &Provider,
    api_key: Option<&str>,
    context: &RequestContext<'_>,
    cache: &ResponseCache,
) -> HttpRequest {
    let wire_history = prepare_wire_history(context.history, provider.supports_images());
    let wire_context = RequestContext {
        history: &wire_history,
        ..*context
    };
    let mut request = match provider.protocol {
        Protocol::Anthropic => anthropic::request(provider, api_key, &wire_context),
        Protocol::OpenaiResponses => responses::request(provider, api_key, &wire_context, cache),
        Protocol::OpenaiChat => chat::request(provider, api_key, &wire_context),
        Protocol::Gemini => gemini::request(provider, api_key, &wire_context),
    };
    if provider.protocol != Protocol::OpenaiResponses {
        merge_extra(&mut request.body, &provider.extra_body);
    }
    // A compatible endpoint may require an alternate field (notably Chat's
    // max_tokens). A configured override can lower, but not undo, the budget.
    if !provider.extra_body.is_empty() {
        for path in [
            "/max_tokens",
            "/max_completion_tokens",
            "/max_output_tokens",
            "/generationConfig/maxOutputTokens",
        ] {
            if let Some(limit) = request.body.pointer_mut(path)
                && limit
                    .as_u64()
                    .is_some_and(|n| n > context.max_output_tokens)
            {
                *limit = json!(context.max_output_tokens);
            }
        }
    }
    request
        .headers
        .push(("content-type".into(), "application/json".into()));
    for (name, value) in &provider.headers {
        request
            .headers
            .retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
        // A persisted Iris session keeps the same UUID across turns, retries and restarts.
        let value = if value == SESSION_UUID {
            uuid::Uuid::new_v5(
                &uuid::Uuid::NAMESPACE_URL,
                format!("iris:session:{}", context.session_id).as_bytes(),
            )
            .to_string()
        } else {
            value.clone()
        };
        request.headers.push((name.clone(), value));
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
    match object.get_mut(key) {
        Some(Value::String(text)) => text.push_str(more),
        _ => object[key] = Value::String(more.into()),
    }
}

fn append_args(call: &mut ToolCall, index: usize, more: &str, out: &mut Vec<Update>) {
    call.arguments.push_str(more);
    out.push(Update::ToolArgs {
        index,
        name: call.name.clone(),
        delta: more.into(),
    });
}

#[cfg(test)]
mod tests;
