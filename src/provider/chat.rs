//! OpenAI Chat Completions, including compatible services.

use std::collections::HashMap;

use serde_json::{Value, json};

use super::*;
use crate::message::{Assistant, groups};

/// Field names compatible services use for reasoning text.
const REASONING_FIELDS: [&str; 2] = ["reasoning_content", "reasoning"];

pub fn request(
    provider: &Provider,
    key: Option<&str>,
    context: &RequestContext<'_>,
) -> HttpRequest {
    let mut headers = Vec::new();
    if let Some(key) = key {
        headers.push(("authorization".to_string(), format!("Bearer {key}")));
    }
    let tools: Vec<Value> = context
        .tools
        .iter()
        .map(|tool| {
            json!({
                "type": "function",
                "function": {
                    "name": tool.name,
                    "description": tool.description,
                    "parameters": tool.parameters,
                },
            })
        })
        .collect();
    let mut body = json!({
        "model": provider.model,
        "messages": messages(provider, context),
        "tools": tools,
        "stream": true,
        "stream_options": {"include_usage": true},
        "max_completion_tokens": context.max_output_tokens,
    });
    // Older compatible services only know `max_tokens`.
    if provider.extra_body.contains_key("max_tokens")
        && let Some(body) = body.as_object_mut()
    {
        body.remove("max_completion_tokens");
    }
    HttpRequest {
        url: url_of(provider, "chat/completions"),
        headers,
        body,
    }
}

fn messages(provider: &Provider, context: &RequestContext<'_>) -> Vec<Value> {
    let allow_images = provider.supports_images();
    let mut out = vec![json!({"role": "system", "content": context.system})];
    for group in groups(context.history) {
        let mut tool_images = Vec::new();
        // Tool messages must directly follow the calls they answer.
        for entry in group {
            match entry {
                Entry::ToolResult {
                    call_id,
                    name,
                    output,
                    images,
                    ..
                } => {
                    out.push(json!({
                        "role": "tool",
                        "tool_call_id": portable_id(call_id),
                        "content": output,
                    }));
                    if allow_images {
                        for image in images {
                            if let Some(label) = &image.label {
                                tool_images.push(
                                    json!({"type": "text", "text": format!("[Image from {name}: {label}]")}),
                                );
                            }
                            tool_images.push(
                                json!({"type": "image_url", "image_url": {"url": data_url(image)}}),
                            );
                        }
                    }
                }
                Entry::Assistant(reply) => out.extend(assistant_message(provider, reply)),
                Entry::User { .. } => {}
            }
        }
        let mut attached_tool_images = false;
        for entry in group {
            if let Entry::User { text, images, .. } = entry {
                if images.is_empty() && (attached_tool_images || tool_images.is_empty()) {
                    out.push(json!({"role": "user", "content": text}));
                    continue;
                }
                let mut content = if !attached_tool_images && !tool_images.is_empty() {
                    attached_tool_images = true;
                    std::mem::take(&mut tool_images)
                } else {
                    Vec::new()
                };
                if !text.is_empty() {
                    content.push(json!({"type": "text", "text": text}));
                }
                content.extend(images.iter().map(
                    |image| json!({"type": "image_url", "image_url": {"url": data_url(image)}}),
                ));
                out.push(json!({"role": "user", "content": content}));
            }
        }
        if !tool_images.is_empty() {
            out.push(json!({"role": "user", "content": tool_images}));
        }
    }
    out
}

fn assistant_message(provider: &Provider, reply: &Assistant) -> Option<Value> {
    let text = reply.text();
    let calls: Vec<Value> = reply
        .tool_calls()
        .map(|call| {
            let arguments = match call.parsed() {
                Ok(_) if !call.arguments.trim().is_empty() => call.arguments.clone(),
                _ => "{}".to_string(),
            };
            json!({
                "id": portable_id(&call.id),
                "type": "function",
                "function": {"name": call.name, "arguments": arguments},
            })
        })
        .collect();
    if text.is_empty() && calls.is_empty() {
        return None;
    }
    let mut message = json!({
        "role": "assistant",
        "content": if text.is_empty() { Value::Null } else { Value::String(text) },
    });
    if !calls.is_empty() {
        message["tool_calls"] = Value::Array(calls);
    }
    // Reasoning goes back only to the model that wrote it.
    if reply.protocol == Protocol::OpenaiChat && reply.model == provider.model {
        for block in &reply.blocks {
            if let (BlockBody::Thinking { text }, Some(raw)) = (&block.body, &block.raw) {
                let field = string(raw, "field");
                if REASONING_FIELDS.contains(&field) {
                    message[field] = Value::String(text.clone());
                }
            }
        }
    }
    Some(message)
}

#[derive(Default)]
pub struct ChatParser {
    slots: Slots,
    /// The text or reasoning block still growing.
    prose: Option<usize>,
    /// `tool_calls[].index` to slot.
    calls: HashMap<u64, usize>,
    usage: Option<Usage>,
    stop: Option<StopReason>,
}

impl ChatParser {
    fn close_prose(&mut self) {
        if let Some(slot) = self.prose.take() {
            self.slots.0[slot].done = true;
        }
    }

    /// A call is complete once something else starts or the reply finishes.
    fn close_calls(&mut self, truncated: bool, out: &mut Vec<Update>) {
        let mut open: Vec<usize> = self.calls.values().copied().collect();
        open.sort_unstable();
        for slot in open {
            let slot = &mut self.slots.0[slot];
            if slot.done {
                continue;
            }
            if let Some(call) = slot.block.as_tool_call() {
                if truncated && (call.arguments.is_empty() || call.parsed().is_err()) {
                    continue;
                }
                out.push(Update::ToolCall(call.clone()));
                slot.done = true;
            }
        }
    }

    fn prose_delta(&mut self, thinking: Option<&str>, more: &str, out: &mut Vec<Update>) {
        if more.is_empty() {
            return;
        }
        self.close_calls(false, out);
        let same_kind = self
            .prose
            .is_some_and(|slot| self.slots.0[slot].block.is_thinking() == thinking.is_some());
        if !same_kind {
            self.close_prose();
            let block = match thinking {
                Some(field) => Block::thinking("", Some(json!({"field": field}))),
                None => Block::text("", None),
            };
            self.prose = Some(self.slots.push(block, false));
        }
        let Some(slot) = self.prose else { return };
        match &mut self.slots.0[slot].block.body {
            BlockBody::Thinking { text } => {
                text.push_str(more);
                out.push(Update::Thinking(more.into()));
            }
            BlockBody::Text { text } => {
                text.push_str(more);
                out.push(Update::Text(more.into()));
            }
            BlockBody::ToolCall(_) => {}
        }
    }

    fn call_delta(&mut self, delta: &Value, out: &mut Vec<Update>) {
        let index = number(delta, "index");
        self.close_prose();
        let slot = match self.calls.get(&index) {
            Some(slot) => *slot,
            None => {
                self.close_calls(false, out);
                let id = match string(delta, "id") {
                    "" => format!("iris-call-{}", crate::util::new_id()),
                    id => id.to_string(),
                };
                let call = ToolCall {
                    id,
                    name: String::new(),
                    arguments: String::new(),
                };
                let slot = self.slots.push(Block::tool_call(call, None), false);
                self.calls.insert(index, slot);
                slot
            }
        };
        let function = &delta["function"];
        if let BlockBody::ToolCall(call) = &mut self.slots.0[slot].block.body {
            let name = string(function, "name");
            if call.name.is_empty() {
                call.name = name.into();
            }
            let more = string(function, "arguments");
            call.arguments.push_str(more);
            out.push(Update::ToolArgs {
                index: slot,
                name: call.name.clone(),
                delta: more.into(),
            });
        }
    }
}

impl Parser for ChatParser {
    fn feed(&mut self, event: &SseEvent, out: &mut Vec<Update>) -> Result<(), ProviderError> {
        if event.data == "[DONE]" {
            return Ok(());
        }
        let data = super::json(event)?;
        if data["error"].is_object() {
            let error = &data["error"];
            let code = match string(error, "code") {
                "" => string(error, "type"),
                code => code,
            };
            return Err(ProviderError::from_stream(code, string(error, "message")));
        }
        if data["usage"].is_object() {
            self.usage = Some(Usage {
                input: number(&data["usage"], "prompt_tokens"),
                cached: number(&data["usage"]["prompt_tokens_details"], "cached_tokens"),
                output: number(&data["usage"], "completion_tokens"),
                reasoning: number(
                    &data["usage"]["completion_tokens_details"],
                    "reasoning_tokens",
                ),
            });
        }
        let choice = &data["choices"][0];
        let delta = &choice["delta"];
        if let Some(field) = REASONING_FIELDS
            .iter()
            .find(|field| !string(delta, field).is_empty())
        {
            self.prose_delta(Some(field), string(delta, field), out);
        }
        self.prose_delta(None, string(delta, "content"), out);
        self.prose_delta(None, string(delta, "refusal"), out);
        if let Some(calls) = delta["tool_calls"].as_array() {
            for call in calls {
                self.call_delta(call, out);
            }
        }
        if let Some(reason) = choice["finish_reason"].as_str() {
            let truncated = reason == "length";
            self.close_prose();
            self.close_calls(truncated, out);
            self.stop = Some(match reason {
                "length" => StopReason::MaxTokens,
                "content_filter" => StopReason::Refusal,
                _ if !self.calls.is_empty() => StopReason::ToolUse,
                _ => StopReason::EndTurn,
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
