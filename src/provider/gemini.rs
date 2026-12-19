//! Google Gemini, `generateContent`.

use std::collections::HashSet;

use serde_json::{Value, json};

use super::*;
use crate::message::{Assistant, groups};

/// Documented stand-in for history that carries no signature.
pub const DUMMY_SIGNATURE: &str = "skip_thought_signature_validator";
/// Ids Iris made up because the server sent none. They are never sent.
const SYNTHETIC_ID: &str = "iris-call-";

pub fn request(
    provider: &Provider,
    key: Option<&str>,
    context: &RequestContext<'_>,
) -> HttpRequest {
    let mut headers = Vec::new();
    if let Some(key) = key {
        headers.push(("x-goog-api-key".to_string(), key.to_string()));
    }
    let tools: Vec<Value> = context
        .tools
        .iter()
        .map(|tool| {
            json!({
                "name": tool.name,
                "description": tool.description,
                "parametersJsonSchema": tool.parameters,
            })
        })
        .collect();
    let model = provider.model.trim_start_matches("models/");
    let mut body = json!({
        "contents": contents(context.history),
        "generationConfig": {"maxOutputTokens": context.max_output_tokens},
    });
    if !context.system.is_empty() {
        body["systemInstruction"] = json!({"parts": [{"text": context.system}]});
    }
    if !tools.is_empty() {
        body["tools"] = json!([{"functionDeclarations": tools}]);
        // Vertex AI and Gemini Enterprise proxies stream function call args
        // incrementally when asked; the public Developer API does not accept
        // this field.
        if !provider
            .base_url
            .contains("generativelanguage.googleapis.com")
        {
            body["toolConfig"] = json!({
                "functionCallingConfig": {
                    "mode": "AUTO",
                    "streamFunctionCallArguments": true,
                }
            });
        }
    }
    HttpRequest {
        url: url_of(
            provider,
            &format!("models/{model}:streamGenerateContent?alt=sse"),
        ),
        headers,
        body,
    }
}

fn image_part(image: &Image) -> Value {
    json!({"inlineData": {"mimeType": image.media_type, "data": image.data}})
}

fn contents(history: &[Entry]) -> Vec<Value> {
    // Ids the server itself issued; only those are echoed back.
    let native_ids: HashSet<&str> = history
        .iter()
        .filter_map(|entry| match entry {
            Entry::Assistant(reply) if reply.protocol == Protocol::Gemini => Some(reply),
            _ => None,
        })
        .flat_map(Assistant::tool_calls)
        .map(|call| call.id.as_str())
        .filter(|id| !id.starts_with(SYNTHETIC_ID))
        .collect();
    let mut out = Vec::new();
    for group in groups(history) {
        if let [Entry::Assistant(reply)] = group {
            let parts = model_parts(reply);
            if !parts.is_empty() {
                out.push(json!({"role": "model", "parts": parts}));
            }
            continue;
        }
        let mut responses = Vec::new();
        let mut tool_images = Vec::new();
        let mut user = Vec::new();
        for entry in group {
            match entry {
                Entry::ToolResult {
                    call_id,
                    name,
                    output,
                    is_error,
                    images,
                    ..
                } => {
                    let key = if *is_error { "error" } else { "output" };
                    let mut response = json!({"name": name, "response": {key: output}});
                    if native_ids.contains(call_id.as_str()) {
                        response["id"] = json!(call_id);
                    }
                    responses.push(json!({"functionResponse": response}));
                    for image in images {
                        if let Some(label) = &image.label {
                            tool_images
                                .push(json!({"text": format!("[Image from {name}: {label}]")}));
                        }
                        tool_images.push(image_part(image));
                    }
                }
                Entry::User { text, images, .. } => {
                    user.extend(images.iter().map(image_part));
                    if !text.is_empty() {
                        user.push(json!({"text": text}));
                    }
                }
                Entry::Assistant(_) => {}
            }
        }
        // Keep function responses in their own turn: Gemini rejects a trailing
        // user turn that mixes functionResponse parts with plain text or inlineData.
        if !responses.is_empty() {
            out.push(json!({"role": "user", "parts": responses}));
        }
        if !tool_images.is_empty() || !user.is_empty() {
            tool_images.extend(user);
            out.push(json!({"role": "user", "parts": tool_images}));
        }
    }
    out
}

fn model_parts(reply: &Assistant) -> Vec<Value> {
    let native = reply.protocol == Protocol::Gemini;
    let mut signed = false;
    reply
        .blocks
        .iter()
        .filter_map(|block| {
            if native && let Some(raw) = &block.raw {
                // Scrub leaked trailing `<ctrlN>` control tokens from stored unsigned
                // text blocks so poisoned history never triggers a self-reinforcing loop.
                if raw.get("thoughtSignature").is_none()
                    && !raw["thought"].as_bool().unwrap_or(false)
                    && let Some(text) = raw.get("text").and_then(Value::as_str)
                    && let Some(cleaned) = strip_trailing_ctrl_tokens(text)
                {
                    if cleaned.is_empty() {
                        return None;
                    }
                    let mut copy = raw.clone();
                    copy["text"] = json!(cleaned);
                    return Some(copy);
                }
                return Some(raw.clone());
            }
            match &block.body {
                BlockBody::Text { text } => {
                    let text = strip_trailing_ctrl_tokens(text).unwrap_or(text.as_str());
                    (!text.is_empty()).then(|| json!({"text": text}))
                }
                BlockBody::ToolCall(call) => {
                    let mut part = json!({"functionCall": {
                        "name": call.name,
                        "args": call.parsed().unwrap_or_else(|_| json!({})),
                    }});
                    if !native && !signed {
                        part["thoughtSignature"] = json!(DUMMY_SIGNATURE);
                        signed = true;
                    }
                    Some(part)
                }
                _ => None,
            }
        })
        .collect()
}

/// A function call whose arguments are arriving across multiple `partialArgs`
/// chunks (`streamFunctionCallArguments: true` on Vertex/Gemini 3+).
struct StreamingCall {
    slot: usize,
    call: ToolCall,
    native_id: bool,
    thought_signature: Option<Value>,
    args: Value,
    /// Streaming JSON emission state for `Update::ToolArgs`.
    open_string_field: Option<String>,
    emitted_field: bool,
}

impl StreamingCall {
    fn apply_partial(&mut self, partial: &Value, delta: &mut String) {
        let value = if partial["stringValue"].is_string() {
            &partial["stringValue"]
        } else if partial["numberValue"].is_number() {
            &partial["numberValue"]
        } else if partial["boolValue"].is_boolean() {
            &partial["boolValue"]
        } else if partial.get("nullValue").is_some() {
            &Value::Null
        } else {
            return;
        };
        let path = parse_json_path(string(partial, "jsonPath"));
        set_json_path(&mut self.args, &path, value);

        // Only top-level fields stream to the preview. The final call carries
        // the full object, including nested arrays and fields.
        let [PathSeg::Key(field)] = path.as_slice() else {
            return;
        };
        if !value.is_string() || self.open_string_field.as_deref() != Some(*field) {
            self.close_open_string(delta);
            if self.emitted_field {
                delta.push(',');
            }
            self.emitted_field = true;
            delta.push_str(&json!(field).to_string());
            delta.push(':');
            if value.is_string() {
                delta.push('"');
                self.open_string_field = Some((*field).into());
            }
        }
        let encoded = value.to_string();
        if value.is_string() {
            delta.push_str(&encoded[1..encoded.len() - 1]);
            if partial["willContinue"] != true {
                self.close_open_string(delta);
            }
        } else {
            delta.push_str(&encoded);
        }
    }

    fn close_open_string(&mut self, delta: &mut String) {
        if self.open_string_field.take().is_some() {
            delta.push('"');
        }
    }

    fn finish(mut self, slots: &mut Slots, out: &mut Vec<Update>) {
        let mut tail = String::new();
        self.close_open_string(&mut tail);
        tail.push('}');
        out.push(Update::ToolArgs {
            index: self.slot,
            name: self.call.name.clone(),
            delta: tail,
        });
        self.call.arguments = self.args.to_string();
        let mut raw = json!({"functionCall": {"name": self.call.name}});
        raw["functionCall"]["args"] = self.args;
        if self.native_id {
            raw["functionCall"]["id"] = json!(self.call.id);
        }
        if let Some(sig) = self.thought_signature {
            raw["thoughtSignature"] = sig;
        }
        let entry = &mut slots.0[self.slot];
        entry.block = Block::tool_call(self.call.clone(), Some(raw));
        entry.done = true;
        out.push(Update::ToolCall(self.call));
    }
}

enum PathSeg<'a> {
    Key(&'a str),
    Index(usize),
}

fn parse_json_path(path: &str) -> Vec<PathSeg<'_>> {
    let mut rest = path.strip_prefix('$').unwrap_or(path);
    let mut out = Vec::new();
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix('.') {
            let end = after.find(['.', '[']).unwrap_or(after.len());
            if end > 0 {
                out.push(PathSeg::Key(&after[..end]));
            }
            rest = &after[end..];
        } else if let Some((inner, tail)) = rest.strip_prefix('[').and_then(|s| s.split_once(']')) {
            let key = inner.trim_matches(['"', '\'']);
            if let Ok(index) = inner.parse() {
                out.push(PathSeg::Index(index));
            } else if !key.is_empty() {
                out.push(PathSeg::Key(key));
            }
            rest = tail;
        } else {
            break;
        }
    }
    out
}

fn set_json_path(mut cur: &mut Value, path: &[PathSeg<'_>], value: &Value) {
    if path.is_empty() {
        return;
    }
    for seg in path {
        cur = match *seg {
            PathSeg::Key(key) => {
                if !cur.is_object() {
                    *cur = json!({});
                }
                &mut cur[key]
            }
            PathSeg::Index(index) => {
                if !cur.is_array() {
                    *cur = json!([]);
                }
                let list = cur.as_array_mut().unwrap();
                if index >= list.len() {
                    let Some(len) = index.checked_add(1) else {
                        return;
                    };
                    list.resize(len, Value::Null);
                }
                &mut list[index]
            }
        };
    }
    match (cur, value) {
        (Value::String(text), Value::String(more)) => text.push_str(more),
        (target, value) => *target = value.clone(),
    }
}

/// Consecutive leaked `<ctrlN>` control tokens that indicate a degenerate end-of-turn loop.
const CTRL_LOOP_LIMIT: usize = 3;
/// Cap on buffered whitespace after a held `<ctrlN>` before treating it as a loop.
const CTRL_HELD_MAX_BYTES: usize = 256;

enum CtrlMatch {
    Complete(usize),
    Partial,
    None,
}

/// Matches a Gemini control token `<ctrlN>` (1..=4 ASCII digits) at the start of `s`,
/// or a partial prefix of one at the end of `s`.
fn match_ctrl_at(s: &str) -> CtrlMatch {
    const PREFIX: &str = "<ctrl";
    let Some(suffix) = s.strip_prefix(PREFIX) else {
        return if !s.is_empty() && PREFIX.starts_with(s) {
            CtrlMatch::Partial
        } else {
            CtrlMatch::None
        };
    };
    let digits = suffix
        .bytes()
        .take(4)
        .take_while(u8::is_ascii_digit)
        .count();
    match suffix.as_bytes().get(digits) {
        None => CtrlMatch::Partial,
        Some(b'>') if digits > 0 => CtrlMatch::Complete(PREFIX.len() + digits + 1),
        _ => CtrlMatch::None,
    }
}

/// Strips leaked trailing `<ctrlN>` control tokens (and any partial `<ctrl...` cut mid-tag
/// after a `<ctrlN>` run) from stored text. Returns `None` if no trailing `<ctrlN>` exists.
pub(crate) fn strip_trailing_ctrl_tokens(text: &str) -> Option<&str> {
    let mut candidate = text.trim_end();
    if let Some(lt) = candidate.rfind('<')
        && matches!(match_ctrl_at(&candidate[lt..]), CtrlMatch::Partial)
    {
        candidate = candidate[..lt].trim_end();
    }
    let mut cur = candidate;
    while cur.ends_with('>')
        && let Some(lt) = cur.rfind('<')
        && matches!(match_ctrl_at(&cur[lt..]), CtrlMatch::Complete(len) if lt + len == cur.len())
    {
        cur = cur[..lt].trim_end();
    }
    (cur.len() < candidate.len()).then_some(cur)
}

/// Streaming filter for leaked Gemini `<ctrlN>` tokens (e.g. `<ctrl46>`).
/// Holds trailing `<ctrlN>` tokens (and split prefixes across chunk boundaries) until
/// either real prose follows (flushed verbatim) or the part ends / loops (dropped).
#[derive(Default)]
struct CtrlFilter {
    held: String,
}

impl CtrlFilter {
    /// Processes `chunk`, appending safe text to `emit`. Returns `true` when a
    /// degenerate `<ctrlN>` repetition loop is detected and the stream should stop.
    fn push(&mut self, chunk: &str, emit: &mut String) -> bool {
        if self.held.is_empty() && !chunk.contains('<') {
            emit.push_str(chunk);
            return false;
        }
        let mut buf = std::mem::take(&mut self.held);
        buf.push_str(chunk);
        let mut rest = buf.as_str();
        while let Some(lt) = rest.find('<') {
            let safe = rest[..lt].trim_end();
            emit.push_str(safe);
            let mut tail = &rest[lt..];
            rest = &rest[safe.len()..];
            let mut streak = 0;
            while let CtrlMatch::Complete(len) = match_ctrl_at(tail) {
                streak += 1;
                if streak >= CTRL_LOOP_LIMIT {
                    return true;
                }
                tail = &tail[len..];
                let end_of_token = tail.is_empty();
                tail = tail.trim_start();
                if tail.is_empty() && !end_of_token && rest.len() > CTRL_HELD_MAX_BYTES {
                    return true;
                }
            }
            if tail.is_empty() || matches!(match_ctrl_at(tail), CtrlMatch::Partial) {
                self.held.push_str(rest);
                return false;
            }
            // Preserve tokens before prose. On a literal '<', consume it too.
            let consumed = rest.len() - tail.len() + usize::from(streak == 0);
            emit.push_str(&rest[..consumed]);
            rest = &rest[consumed..];
        }
        emit.push_str(rest);
        false
    }

    /// Finalizes the stream at a part or turn boundary. Trailing `<ctrlN>` tokens are
    /// dropped (returning `true`), while a non-`<ctrlN>` partial prefix like `<` is flushed.
    fn finish(&mut self, emit: &mut String) -> bool {
        let held = std::mem::take(&mut self.held);
        if held.is_empty() {
            return false;
        }
        if strip_trailing_ctrl_tokens(&held).is_some() {
            return true;
        }
        emit.push_str(&held);
        false
    }
}

#[derive(Default)]
pub struct GeminiParser {
    slots: Slots,
    /// The unsigned text or thought part still growing.
    growing: Option<usize>,
    /// Tracks whether the active `CtrlFilter` stream is thinking or text, plus a template
    /// raw part in case the first chunk was entirely held before flushing.
    ctrl: CtrlFilter,
    ctrl_thought: bool,
    ctrl_template: Option<Value>,
    /// A function call whose arguments are arriving via `partialArgs`.
    streaming_call: Option<StreamingCall>,
    usage: Option<Usage>,
    stop: Option<StopReason>,
}

impl GeminiParser {
    fn append_growing(
        &mut self,
        thought: bool,
        template: &Value,
        text: &str,
        out: &mut Vec<Update>,
    ) {
        if text.is_empty() {
            return;
        }
        out.push(if thought {
            Update::Thinking(text.into())
        } else {
            Update::Text(text.into())
        });
        if let Some(slot) = self.growing {
            let Block { body, raw } = &mut self.slots.0[slot].block;
            if let BlockBody::Text { text: current } | BlockBody::Thinking { text: current } = body
            {
                current.push_str(text);
            }
            if let Some(raw) = raw {
                append_field(raw, "text", text);
            }
            return;
        }
        let mut raw = template.clone();
        if let Some(obj) = raw.as_object_mut() {
            obj.insert("text".into(), Value::String(text.to_string()));
        }
        let block = if thought {
            Block::thinking(text, Some(raw))
        } else {
            Block::text(text, Some(raw))
        };
        self.growing = Some(self.slots.push(block, false));
    }

    fn trim_growing_tail(&mut self) {
        let Some(slot) = self.growing else { return };
        let Block { body, raw } = &mut self.slots.0[slot].block;
        if let BlockBody::Text { text } | BlockBody::Thinking { text } = body {
            let trimmed_len = text.trim_end().len();
            if trimmed_len < text.len() {
                text.truncate(trimmed_len);
                if let Some(obj) = raw.as_mut().and_then(Value::as_object_mut) {
                    obj.insert("text".into(), Value::String(text.clone()));
                }
            }
        }
    }

    fn close(&mut self, out: &mut Vec<Update>) {
        let mut flushed = String::new();
        let dropped_ctrl = self.ctrl.finish(&mut flushed);
        let template = self.ctrl_template.take();
        if !flushed.is_empty() {
            let fallback = template.unwrap_or_else(|| json!({"text": ""}));
            self.append_growing(self.ctrl_thought, &fallback, &flushed, out);
        } else if dropped_ctrl {
            self.trim_growing_tail();
        }
        if let Some(slot) = self.growing.take() {
            self.slots.0[slot].done = true;
        }
    }

    fn finish_streaming_call(&mut self, out: &mut Vec<Update>) {
        if let Some(call) = self.streaming_call.take() {
            call.finish(&mut self.slots, out);
        }
    }

    fn part(&mut self, part: &Value, out: &mut Vec<Update>) {
        if let Some(function) = part.get("functionCall") {
            self.close(out);
            let will_continue = function["willContinue"].as_bool().unwrap_or(false);
            let partials = function["partialArgs"].as_array();
            let name = string(function, "name");

            let mut delta = String::new();
            if !name.is_empty() && (will_continue || partials.is_some()) {
                self.finish_streaming_call(out);
            }
            if self.streaming_call.is_none() {
                if name.is_empty() {
                    return;
                }
                let id = string(function, "id");
                let args = function.get("args");
                let mut call = ToolCall {
                    id: if id.is_empty() {
                        format!("{SYNTHETIC_ID}{}", crate::util::new_id())
                    } else {
                        id.into()
                    },
                    name: name.into(),
                    arguments: String::new(),
                };
                if !will_continue && partials.is_none() {
                    // A single-chunk call must be replayed exactly as received.
                    call.arguments = args.map(Value::to_string).unwrap_or_else(|| "{}".into());
                    out.push(Update::ToolArgs {
                        index: self.slots.0.len(),
                        name: call.name.clone(),
                        delta: call.arguments.clone(),
                    });
                    self.slots
                        .push(Block::tool_call(call.clone(), Some(part.clone())), true);
                    out.push(Update::ToolCall(call));
                    return;
                }
                self.streaming_call = Some(StreamingCall {
                    slot: self.slots.push(Block::tool_call(call.clone(), None), false),
                    call,
                    native_id: !id.is_empty(),
                    thought_signature: None,
                    args: args.cloned().unwrap_or_else(|| json!({})),
                    open_string_field: None,
                    emitted_field: false,
                });
                delta.push('{');
            }
            let streaming = self.streaming_call.as_mut().unwrap();
            if streaming.thought_signature.is_none() {
                streaming.thought_signature = part.get("thoughtSignature").cloned();
            }
            for partial in partials.into_iter().flatten() {
                streaming.apply_partial(partial, &mut delta);
            }
            if !delta.is_empty() {
                out.push(Update::ToolArgs {
                    index: streaming.slot,
                    name: streaming.call.name.clone(),
                    delta,
                });
            }
            if !will_continue {
                self.finish_streaming_call(out);
            }
            return;
        }
        self.finish_streaming_call(out);
        let thought = part["thought"].as_bool().unwrap_or(false);
        let text = string(part, "text");
        let signed = part.get("thoughtSignature").is_some();
        // A signed part stays exactly as sent: never merged or split.
        if signed || part.get("text").is_none() {
            self.close(out);
            if !text.is_empty() {
                out.push(if thought {
                    Update::Thinking(text.into())
                } else {
                    Update::Text(text.into())
                });
            }
            let block = if thought {
                Block::thinking(text, Some(part.clone()))
            } else {
                Block::text(text, Some(part.clone()))
            };
            self.slots.push(block, true);
            return;
        }
        let continues = (self.growing.is_some() || self.ctrl_template.is_some())
            && self.ctrl_thought == thought;
        if !continues {
            self.close(out);
            self.ctrl_thought = thought;
        }
        if self.growing.is_none() && self.ctrl_template.is_none() {
            self.ctrl_template = Some(part.clone());
        }
        let mut clean = String::new();
        let loop_hit = self.ctrl.push(text, &mut clean);
        self.append_growing(thought, part, &clean, out);
        if loop_hit {
            self.trim_growing_tail();
            self.close(out);
            self.stop = Some(self.slots.normal_stop());
        }
    }
}

impl Usage {
    pub(crate) fn gemini(usage: &Value) -> Self {
        let read = usage["cachedContentTokenCount"].as_u64();
        let reasoning = number(usage, "thoughtsTokenCount");
        Self {
            input: number(usage, "promptTokenCount"),
            cached: read.unwrap_or_default(),
            cache_read_reported: read.is_some(),
            output: number(usage, "candidatesTokenCount") + reasoning,
            reasoning,
            ..Self::default()
        }
    }
}

impl Parser for GeminiParser {
    fn feed(&mut self, event: &SseEvent, out: &mut Vec<Update>) -> Result<(), ProviderError> {
        let data = super::json(event)?;
        if data["error"].is_object() {
            let error = &data["error"];
            return Err(ProviderError::from_stream(
                string(error, "status"),
                string(error, "message"),
            ));
        }
        let usage = &data["usageMetadata"];
        if usage.is_object() {
            self.usage = Some(Usage::gemini(usage));
        }
        if data["promptFeedback"]["blockReason"].is_string() {
            self.stop = Some(StopReason::Refusal);
        }
        let candidate = &data["candidates"][0];
        if let Some(parts) = candidate["content"]["parts"].as_array() {
            for part in parts {
                self.part(part, out);
                if self.stop.is_some() {
                    break;
                }
            }
        }
        if self.stop.is_some() {
            return Ok(());
        }
        if let Some(reason) = candidate["finishReason"]
            .as_str()
            .filter(|reason| !reason.is_empty() && *reason != "FINISH_REASON_UNSPECIFIED")
        {
            self.close(out);
            self.finish_streaming_call(out);
            self.stop = Some(match reason {
                // A reply with tool calls may still end with STOP.
                "STOP" => self.slots.normal_stop(),
                "MAX_TOKENS" => StopReason::MaxTokens,
                "MALFORMED_FUNCTION_CALL" | "MALFORMED_RESPONSE" => {
                    return Err(ProviderError::transient(format!(
                        "the model produced an invalid reply: {reason}"
                    )));
                }
                "MISSING_THOUGHT_SIGNATURE" | "UNEXPECTED_TOOL_CALL" => {
                    return Err(ProviderError::fatal(format!(
                        "the server rejected the conversation: {reason}"
                    )));
                }
                _ => StopReason::Refusal,
            });
        }
        Ok(())
    }

    fn is_complete(&self) -> bool {
        self.stop.is_some()
    }

    fn stop(&self) -> StopReason {
        self.stop.unwrap_or(StopReason::EndTurn)
    }

    fn usage(&self) -> Option<Usage> {
        self.usage
    }

    fn slots(&self) -> &Slots {
        &self.slots
    }
}
