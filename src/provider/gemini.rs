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
    }
    HttpRequest {
        url: url_of(
            provider,
            "v1beta",
            &format!("models/{model}:streamGenerateContent?alt=sse"),
        ),
        headers,
        body,
    }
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
        let mut user = Vec::new();
        for entry in group {
            match entry {
                Entry::ToolResult {
                    call_id,
                    name,
                    output,
                    is_error,
                    ..
                } => {
                    let key = if *is_error { "error" } else { "output" };
                    let mut response = json!({"name": name, "response": {key: output}});
                    if native_ids.contains(call_id.as_str()) {
                        response["id"] = json!(call_id);
                    }
                    responses.push(json!({"functionResponse": response}));
                }
                Entry::User { text, images, .. } => {
                    user.extend(images.iter().map(|image| {
                        json!({"inlineData": {"mimeType": image.media_type, "data": image.data}})
                    }));
                    if !text.is_empty() {
                        user.push(json!({"text": text}));
                    }
                }
                Entry::Assistant(_) => {}
            }
        }
        // Keep function responses in their own turn: Gemini rejects a trailing
        // user turn that mixes functionResponse parts with plain text.
        if !responses.is_empty() {
            out.push(json!({"role": "user", "parts": responses}));
        }
        if !user.is_empty() {
            out.push(json!({"role": "user", "parts": user}));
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
                return Some(raw.clone());
            }
            match &block.body {
                BlockBody::Text { text } if !text.is_empty() => Some(json!({"text": text})),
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

#[derive(Default)]
pub struct GeminiParser {
    slots: Slots,
    /// The unsigned text or thought part still growing.
    growing: Option<usize>,
    usage: Option<Usage>,
    stop: Option<StopReason>,
}

impl GeminiParser {
    fn close(&mut self) {
        if let Some(slot) = self.growing.take() {
            self.slots.0[slot].done = true;
        }
    }

    fn part(&mut self, part: &Value, out: &mut Vec<Update>) {
        if let Some(function) = part.get("functionCall") {
            self.close();
            let id = match string(function, "id") {
                "" => format!("{SYNTHETIC_ID}{}", crate::util::new_id()),
                id => id.to_string(),
            };
            let call = ToolCall {
                id,
                name: string(function, "name").into(),
                arguments: function
                    .get("args")
                    .map(Value::to_string)
                    .unwrap_or_else(|| "{}".into()),
            };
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
        let thought = part["thought"].as_bool().unwrap_or(false);
        let text = string(part, "text");
        let signed = part.get("thoughtSignature").is_some();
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
        // A signed part stays exactly as sent: never merged or split.
        if signed || part.get("text").is_none() {
            self.close();
            self.slots.push(block, true);
            return;
        }
        let continues = self
            .growing
            .is_some_and(|slot| self.slots.0[slot].block.is_thinking() == thought);
        if !continues {
            self.close();
            self.growing = Some(self.slots.push(block, false));
            return;
        }
        let Some(slot) = self.growing else { return };
        let Block { body, raw } = &mut self.slots.0[slot].block;
        if let BlockBody::Text { text: current } | BlockBody::Thinking { text: current } = body {
            current.push_str(text);
        }
        if let Some(raw) = raw {
            append_field(raw, "text", text);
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
            self.usage = Some(Usage {
                input: number(usage, "promptTokenCount"),
                cached: number(usage, "cachedContentTokenCount"),
                reasoning: number(usage, "thoughtsTokenCount"),
                output: number(usage, "candidatesTokenCount") + number(usage, "thoughtsTokenCount"),
            });
        }
        if data["promptFeedback"]["blockReason"].is_string() {
            self.stop = Some(StopReason::Refusal);
        }
        let candidate = &data["candidates"][0];
        if let Some(parts) = candidate["content"]["parts"].as_array() {
            for part in parts {
                self.part(part, out);
            }
        }
        if let Some(reason) = candidate["finishReason"]
            .as_str()
            .filter(|reason| !reason.is_empty() && *reason != "FINISH_REASON_UNSPECIFIED")
        {
            self.close();
            let called = self
                .slots
                .0
                .iter()
                .any(|slot| slot.block.as_tool_call().is_some());
            self.stop = Some(match reason {
                // A reply with tool calls may still end with STOP.
                "STOP" if called => StopReason::ToolUse,
                "STOP" => StopReason::EndTurn,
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
