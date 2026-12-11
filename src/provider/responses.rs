//! OpenAI Responses, with history held by the client (`store: false`).

use std::collections::HashMap;

use serde_json::{Value, json};

use super::*;
use crate::message::Assistant;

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
                "name": tool.name,
                "description": tool.description,
                "parameters": tool.parameters,
                "strict": false,
            })
        })
        .collect();
    let mut items = input(context.history, provider.supports_images());
    // GPT-6.2+ renders top-level instructions after the conversation, outside
    // the reusable prefix. Keep the session's stable guidance at the front.
    // Explicit wire overrides must still replace, not duplicate, that guidance.
    let prefix = uses_developer_prefix(&provider.model)
        && !provider.extra_body.contains_key("input")
        && !provider.extra_body.contains_key("instructions");
    if prefix && !context.system.is_empty() {
        items.insert(
            0,
            json!({
                "type":"message", "role":"developer",
                "content":[{"type":"input_text","text":context.system}]
            }),
        );
    }
    let mut body = json!({
        "model": provider.model,
        "input": items,
        "tools": tools,
        "stream": true,
        "store": false,
        "include": ["reasoning.encrypted_content"],
        "prompt_cache_key": context.session_id,
        "max_output_tokens": context.max_output_tokens,
    });
    if !prefix {
        body["instructions"] = json!(context.system);
    }
    HttpRequest {
        url: url_of(provider, "responses"),
        headers,
        body,
    }
}

fn uses_developer_prefix(model: &str) -> bool {
    let slug = model.rsplit('/').next().unwrap_or(model);
    let Some(version) = slug.strip_prefix("gpt-6.") else {
        return false;
    };
    let minor = version.split('-').next().unwrap_or_default();
    minor.parse::<u32>().is_ok_and(|v| v >= 2)
}

fn input(history: &[Entry], allow_images: bool) -> Vec<Value> {
    let mut items = Vec::new();
    for entry in history {
        match entry {
            Entry::User { text, images, .. } => {
                let mut content: Vec<Value> = images
                    .iter()
                    .map(|image| json!({"type": "input_image", "image_url": data_url(image)}))
                    .collect();
                if !text.is_empty() {
                    content.push(json!({"type": "input_text", "text": text}));
                }
                items.push(json!({"type": "message", "role": "user", "content": content}));
            }
            Entry::Assistant(reply) => assistant_items(reply, &mut items),
            Entry::ToolResult {
                call_id,
                output,
                images,
                ..
            } => {
                let payload = if images.is_empty() || !allow_images {
                    json!(output)
                } else {
                    let multi = images.len() > 1;
                    let mut parts = Vec::with_capacity(images.len() * 2 + 1);
                    if !output.is_empty() {
                        parts.push(json!({"type": "input_text", "text": output}));
                    }
                    for image in images {
                        if multi && let Some(label) = &image.label {
                            parts.push(
                                json!({"type": "input_text", "text": format!("[Image: {label}]")}),
                            );
                        }
                        parts.push(json!({"type": "input_image", "image_url": data_url(image)}));
                    }
                    Value::Array(parts)
                };
                items.push(json!({
                    "type": "function_call_output",
                    "call_id": portable_id(call_id),
                    "output": payload,
                }));
            }
        }
    }
    items
}

fn assistant_items(reply: &Assistant, items: &mut Vec<Value>) {
    let native = reply.protocol == Protocol::OpenaiResponses;
    for block in &reply.blocks {
        if native && let Some(raw) = &block.raw {
            items.push(raw.clone());
            continue;
        }
        match &block.body {
            BlockBody::Text { text } if !text.is_empty() => items.push(message_item(text, None)),
            BlockBody::ToolCall(call) => items.push(json!({
                "type": "function_call",
                "call_id": portable_id(&call.id),
                "name": call.name,
                "arguments": call.arguments,
            })),
            _ => {}
        }
    }
}

fn message_item(text: &str, phase: Option<&Value>) -> Value {
    let mut item = json!({
        "type": "message",
        "role": "assistant",
        "content": [{"type": "output_text", "text": text}],
    });
    if let Some(phase) = phase {
        item["phase"] = phase.clone();
    }
    item
}

/// The visible text of a finished output item.
fn item_text(item: &Value, list: &str) -> String {
    item[list]
        .as_array()
        .map(|parts| {
            parts
                .iter()
                .map(|part| {
                    let text = string(part, "text");
                    if text.is_empty() {
                        string(part, "refusal")
                    } else {
                        text
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

#[derive(Default)]
pub struct ResponsesParser {
    slots: Slots,
    /// `output_index` to slot.
    open: HashMap<u64, usize>,
    usage: Option<Usage>,
    stop: Option<StopReason>,
    complete: bool,
}

impl ResponsesParser {
    fn added(&mut self, index: u64, item: &Value) {
        let block = match string(item, "type") {
            // Until the item is finished, `raw` is what a cut-off message
            // would be sent back as.
            "message" => Block::text("", Some(message_item("", item.get("phase")))),
            "function_call" => Block::tool_call(
                ToolCall {
                    id: string(item, "call_id").into(),
                    name: string(item, "name").into(),
                    arguments: string(item, "arguments").into(),
                },
                None,
            ),
            _ => Block::thinking("", None),
        };
        let slot = self.slots.push(block, false);
        self.open.insert(index, slot);
    }

    fn delta(&mut self, index: u64, more: &str, out: &mut Vec<Update>) {
        let Some(slot) = self.open.get(&index).copied() else {
            return;
        };
        let slot_index = slot;
        let Block { body, raw } = &mut self.slots.0[slot].block;
        match body {
            BlockBody::Text { text } => {
                text.push_str(more);
                if let Some(raw) = raw {
                    append_field(&mut raw["content"][0], "text", more);
                }
                out.push(Update::Text(more.into()));
            }
            BlockBody::Thinking { text } => {
                text.push_str(more);
                out.push(Update::Thinking(more.into()));
            }
            BlockBody::ToolCall(call) => {
                call.arguments.push_str(more);
                out.push(Update::ToolArgs {
                    index: slot_index,
                    name: call.name.clone(),
                    delta: more.into(),
                });
            }
        }
    }

    fn finished(&mut self, index: u64, item: &Value, out: &mut Vec<Update>) {
        if !self.open.contains_key(&index) {
            // Some compatible servers skip the `added` event.
            self.added(index, item);
        }
        let Some(slot) = self.open.remove(&index) else {
            return;
        };
        let slot = &mut self.slots.0[slot];
        slot.done = true;
        slot.block.raw = Some(item.clone());
        match &mut slot.block.body {
            BlockBody::Text { text } => {
                let full = item_text(item, "content");
                if !full.is_empty() {
                    *text = full;
                }
            }
            BlockBody::Thinking { text } => {
                if text.is_empty() {
                    *text = item_text(item, "summary");
                }
            }
            BlockBody::ToolCall(call) => {
                if let Some(arguments) = item.get("arguments").and_then(Value::as_str) {
                    call.arguments = arguments.into();
                }
                out.push(Update::ToolCall(call.clone()));
            }
        }
    }

    fn ended(&mut self, response: &Value) {
        let usage = &response["usage"];
        if usage.is_object() {
            self.usage = Some(Usage {
                input: number(usage, "input_tokens"),
                cached: number(&usage["input_tokens_details"], "cached_tokens"),
                output: number(usage, "output_tokens"),
                reasoning: number(&usage["output_tokens_details"], "reasoning_tokens"),
            });
        }
        self.complete = true;
    }
}

impl Parser for ResponsesParser {
    fn feed(&mut self, event: &SseEvent, out: &mut Vec<Update>) -> Result<(), ProviderError> {
        if event.data == "[DONE]" {
            return Ok(());
        }
        let data = super::json(event)?;
        let index = number(&data, "output_index");
        match string(&data, "type") {
            "response.output_item.added" => self.added(index, &data["item"]),
            "response.output_text.delta"
            | "response.refusal.delta"
            | "response.reasoning_summary_text.delta"
            | "response.reasoning_text.delta"
            | "response.function_call_arguments.delta" => {
                self.delta(index, string(&data, "delta"), out)
            }
            "response.output_item.done" => self.finished(index, &data["item"], out),
            "response.completed" => {
                self.ended(&data["response"]);
                let called = self
                    .slots
                    .0
                    .iter()
                    .any(|slot| slot.block.as_tool_call().is_some());
                self.stop = Some(if called {
                    StopReason::ToolUse
                } else {
                    StopReason::EndTurn
                });
            }
            "response.incomplete" => {
                self.ended(&data["response"]);
                let reason = string(&data["response"]["incomplete_details"], "reason");
                self.stop = Some(if reason == "content_filter" {
                    StopReason::Refusal
                } else {
                    StopReason::MaxTokens
                });
            }
            "response.failed" => {
                let error = &data["response"]["error"];
                return Err(ProviderError::from_stream(
                    string(error, "code"),
                    string(error, "message"),
                ));
            }
            "error" => {
                let error = if data["error"].is_object() {
                    &data["error"]
                } else {
                    &data
                };
                return Err(ProviderError::from_stream(
                    string(error, "code"),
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
