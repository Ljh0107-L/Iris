//! Anthropic Messages.

use std::collections::HashMap;

use serde_json::{Value, json};

use super::*;
use crate::message::{Assistant, groups};

pub fn request(
    provider: &Provider,
    key: Option<&str>,
    context: &RequestContext<'_>,
) -> HttpRequest {
    let mut headers = vec![("anthropic-version".to_string(), "2026-10-21".to_string())];
    if let Some(key) = key {
        headers.push(("x-api-key".into(), key.into()));
    }
    let tools: Vec<Value> = context
        .tools
        .iter()
        .map(|tool| {
            json!({
                "name": tool.name,
                "description": tool.description,
                "input_schema": tool.parameters,
            })
        })
        .collect();
    HttpRequest {
        url: url_of(provider, "messages"),
        headers,
        body: json!({
            "model": provider.model,
            "max_tokens": context.max_output_tokens,
            "stream": true,
            // Caches up to the last block without editing any message.
            "cache_control": {"type": "ephemeral"},
            "system": context.system,
            "tools": tools,
            "messages": messages(context.history, provider.supports_images()),
        }),
    }
}

fn messages(history: &[Entry], allow_images: bool) -> Vec<Value> {
    let mut out = Vec::new();
    for group in groups(history) {
        if let [Entry::Assistant(reply)] = group {
            let content = assistant_content(reply);
            if !content.is_empty() {
                out.push(json!({"role": "assistant", "content": content}));
            }
            continue;
        }
        // Tool results come first; any text follows them.
        let mut content = Vec::new();
        for entry in group {
            if let Entry::ToolResult {
                call_id,
                output,
                is_error,
                images,
                ..
            } = entry
            {
                let tool_content = if images.is_empty() || !allow_images {
                    json!(output)
                } else {
                    let multi = images.len() > 1;
                    let mut blocks = Vec::with_capacity(images.len() * 2 + 1);
                    if !output.is_empty() {
                        blocks.push(json!({"type": "text", "text": output}));
                    }
                    for image in images {
                        if multi && let Some(label) = &image.label {
                            blocks
                                .push(json!({"type": "text", "text": format!("[Image: {label}]")}));
                        }
                        blocks.push(json!({"type": "image", "source": {
                            "type": "base64",
                            "media_type": image.media_type,
                            "data": image.data,
                        }}));
                    }
                    Value::Array(blocks)
                };
                content.push(json!({
                    "type": "tool_result",
                    "tool_use_id": portable_id(call_id),
                    "content": tool_content,
                    "is_error": is_error,
                }));
            }
        }
        for entry in group {
            if let Entry::User { text, images, .. } = entry {
                for image in images {
                    content.push(json!({"type": "image", "source": {
                        "type": "base64",
                        "media_type": image.media_type,
                        "data": image.data,
                    }}));
                }
                // Empty text blocks are refused.
                if !text.is_empty() {
                    content.push(json!({"type": "text", "text": text}));
                }
            }
        }
        out.push(json!({"role": "user", "content": content}));
    }
    out
}

fn assistant_content(reply: &Assistant) -> Vec<Value> {
    let native = reply.protocol == Protocol::Anthropic;
    reply
        .blocks
        .iter()
        .filter_map(|block| {
            if native && let Some(raw) = &block.raw {
                return Some(raw.clone());
            }
            match &block.body {
                BlockBody::Text { text } if !text.is_empty() => {
                    Some(json!({"type": "text", "text": text}))
                }
                BlockBody::ToolCall(call) => Some(json!({
                    "type": "tool_use",
                    "id": portable_id(&call.id),
                    "name": call.name,
                    "input": call.parsed().unwrap_or_else(|_| json!({})),
                })),
                _ => None,
            }
        })
        .collect()
}

#[derive(Default)]
pub struct AnthropicParser {
    slots: Slots,
    /// Stream index to slot.
    open: HashMap<u64, usize>,
    usage: Option<Usage>,
    stop: Option<StopReason>,
    complete: bool,
}

impl AnthropicParser {
    fn read_usage(&mut self, usage: &Value) {
        let input = number(usage, "input_tokens")
            + number(usage, "cache_creation_input_tokens")
            + number(usage, "cache_read_input_tokens");
        let cached = number(usage, "cache_read_input_tokens");
        let output = number(usage, "output_tokens");
        if input == 0 && cached == 0 && output == 0 {
            return;
        }
        let current = self.usage.get_or_insert_default();
        if input > 0 {
            current.input = input;
        }
        current.cached = current.cached.max(cached);
        current.output = current.output.max(output);
    }

    fn start(&mut self, index: u64, raw: &Value, out: &mut Vec<Update>) {
        let block = match string(raw, "type") {
            "text" => {
                let text = string(raw, "text").to_string();
                if !text.is_empty() {
                    out.push(Update::Text(text.clone()));
                }
                Block::text(text, Some(raw.clone()))
            }
            "tool_use" => Block::tool_call(
                ToolCall {
                    id: string(raw, "id").into(),
                    name: string(raw, "name").into(),
                    arguments: String::new(),
                },
                Some(raw.clone()),
            ),
            // Thinking, redacted thinking and blocks this version does not
            // know are carried unchanged.
            _ => Block::thinking(string(raw, "thinking"), Some(raw.clone())),
        };
        let slot = self.slots.push(block, false);
        self.open.insert(index, slot);
    }

    fn delta(&mut self, index: u64, delta: &Value, out: &mut Vec<Update>) {
        let Some(slot) = self.open.get(&index).copied() else {
            return;
        };
        let Block { body, raw } = &mut self.slots.0[slot].block;
        let Some(raw) = raw else { return };
        match (string(delta, "type"), body) {
            ("text_delta", BlockBody::Text { text }) => {
                let more = string(delta, "text");
                text.push_str(more);
                append_field(raw, "text", more);
                out.push(Update::Text(more.into()));
            }
            ("thinking_delta", BlockBody::Thinking { text }) => {
                let more = string(delta, "thinking");
                text.push_str(more);
                append_field(raw, "thinking", more);
                if !more.is_empty() {
                    out.push(Update::Thinking(more.into()));
                }
            }
            ("signature_delta", _) => append_field(raw, "signature", string(delta, "signature")),
            ("input_json_delta", BlockBody::ToolCall(call)) => {
                let more = string(delta, "partial_json");
                call.arguments.push_str(more);
                out.push(Update::ToolArgs {
                    index: slot,
                    name: call.name.clone(),
                    delta: more.into(),
                });
            }
            ("citations_delta", _) => {
                if let Some(citation) = delta.get("citation") {
                    if !raw["citations"].is_array() {
                        raw["citations"] = json!([]);
                    }
                    if let Some(list) = raw["citations"].as_array_mut() {
                        list.push(citation.clone());
                    }
                }
            }
            _ => {}
        }
    }

    fn finish_block(&mut self, index: u64, out: &mut Vec<Update>) {
        let Some(slot) = self.open.remove(&index) else {
            return;
        };
        let slot = &mut self.slots.0[slot];
        slot.done = true;
        if let Block {
            body: BlockBody::ToolCall(call),
            raw: Some(raw),
        } = &mut slot.block
        {
            // Some compatible servers send the whole input at the start.
            if call.arguments.is_empty() && raw["input"].as_object().is_some_and(|o| !o.is_empty())
            {
                call.arguments = raw["input"].to_string();
            }
            raw["input"] = call.parsed().unwrap_or_else(|_| json!({}));
            out.push(Update::ToolCall(call.clone()));
        }
    }
}

impl Parser for AnthropicParser {
    fn feed(&mut self, event: &SseEvent, out: &mut Vec<Update>) -> Result<(), ProviderError> {
        let data = super::json(event)?;
        let index = number(&data, "index");
        match string(&data, "type") {
            "message_start" => self.read_usage(&data["message"]["usage"]),
            "content_block_start" => self.start(index, &data["content_block"], out),
            "content_block_delta" => self.delta(index, &data["delta"], out),
            "content_block_stop" => self.finish_block(index, out),
            "message_delta" => {
                self.read_usage(&data["usage"]);
                self.stop = match data["delta"]["stop_reason"].as_str() {
                    Some("tool_use") => Some(StopReason::ToolUse),
                    Some("max_tokens" | "model_context_window_exceeded") => {
                        Some(StopReason::MaxTokens)
                    }
                    Some("pause_turn") => Some(StopReason::Pause),
                    Some("refusal") => Some(StopReason::Refusal),
                    Some(_) => Some(StopReason::EndTurn),
                    None => self.stop,
                };
            }
            "message_stop" => self.complete = true,
            "error" => {
                let error = &data["error"];
                return Err(ProviderError::from_stream(
                    string(error, "type"),
                    string(error, "message"),
                ));
            }
            _ => {}
        }
        Ok(())
    }

    fn is_complete(&self) -> bool {
        self.complete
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
