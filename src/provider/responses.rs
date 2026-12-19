//! OpenAI Responses, with history held by the client (`store: false`).

use std::collections::HashMap;

use serde_json::{Value, json};

use super::*;
use crate::message::Assistant;

/// Per-endpoint compatibility state. Never use a response ID to load history:
/// the only use of this transient value is cache diagnostics.
#[derive(Default)]
pub(crate) struct ResponseCache {
    child: bool,
    pub baseline: Option<String>,
    no_comparison: bool,
    no_updates: bool,
    no_allowlist: bool,
}

impl ResponseCache {
    pub fn new(child: bool) -> Self {
        Self {
            child,
            ..Default::default()
        }
    }

    pub fn supported(p: &Provider) -> bool {
        p.protocol == Protocol::OpenaiResponses && uses_developer_prefix(&p.model)
    }

    pub fn effort<'a>(&self, p: &'a Provider) -> Option<&'a str> {
        let extra = &p.extra_body;
        if !Self::supported(p)
            || self.no_updates
            || [
                "input",
                "previous_response_id",
                "context_management",
                "conversation",
            ]
            .iter()
            .any(|k| extra.contains_key(*k))
            || extra.get("truncation").is_some_and(|v| v != "disabled")
            || extra
                .get("reasoning")
                .and_then(|r| r.get("mode"))
                .is_some_and(|m| m != "standard")
        {
            return None;
        }
        crate::thinking::request_effort(p).filter(|level| crate::thinking::LEVELS.contains(level))
    }

    /// Retry only a rejected, Iris-generated field, at most once per feature.
    /// Never guess from authentication, quota, timeout or partial-stream errors.
    pub fn rejected(&mut self, p: &Provider, body: &Value, error: &ProviderError) -> bool {
        if !Self::supported(p)
            || error.kind != crate::retry::ErrorKind::Fatal
            || !(error.message.starts_with("HTTP 400:") || error.message.starts_with("HTTP 422:"))
        {
            return false;
        }
        let msg = error.message.to_ascii_lowercase();
        if !self.no_comparison
            && !p.extra_body.contains_key("prompt_cache_options")
            && body
                .pointer("/prompt_cache_options/comparison_response_id")
                .is_some()
            && (msg.contains("prompt_cache_options") || msg.contains("comparison_response_id"))
        {
            self.no_comparison = true;
            self.baseline = None;
        } else if !self.no_allowlist
            && self.child
            && !p.extra_body.contains_key("tool_choice")
            && body["tool_choice"]["type"] == "allowed_tools"
            && (msg.contains("allowed_tools") || msg.contains("tool_choice"))
        {
            self.no_allowlist = true;
        } else if self.effort(p).is_some()
            && msg.contains("configuration_update")
            && body["input"]
                .as_array()
                .is_some_and(|v| v.iter().any(|i| i["type"] == "configuration_update"))
        {
            self.no_updates = true;
        } else {
            return false;
        }
        true
    }

    fn restrict(&self, body: &mut Value) {
        if !self.child {
            return;
        }
        let Some(tools) = body["tools"].as_array_mut() else {
            return;
        };
        let allowed = |t: &Value| !crate::tools::NOT_FOR_CHILDREN.contains(&string(t, "name"));
        if tools.iter().all(allowed) {
            return;
        }
        if self.no_allowlist {
            tools.retain(allowed);
            return;
        }
        let names: Vec<_> = tools
            .iter()
            .filter(|t| allowed(t))
            .map(|t| json!({"type":"function", "name":t["name"]}))
            .collect();
        body["tool_choice"] = json!({"type":"allowed_tools","mode":"auto","tools":names});
    }
}

pub fn request(
    provider: &Provider,
    key: Option<&str>,
    context: &RequestContext<'_>,
    cache: &ResponseCache,
) -> HttpRequest {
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
    let (mut items, base) = input(context.history, &provider.model, cache.effort(provider));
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
    merge_extra(&mut body, &provider.extra_body);
    if let Some(base) = base {
        body["reasoning"]["effort"] = json!(base);
    }
    if ResponseCache::supported(provider)
        && !provider.extra_body.contains_key("tools")
        && !provider.extra_body.contains_key("tool_choice")
    {
        cache.restrict(&mut body);
    }
    if prefix
        && !cache.no_comparison
        && !provider.extra_body.contains_key("prompt_cache_options")
        && let Some(id) = &cache.baseline
    {
        body["prompt_cache_options"] = json!({"comparison_response_id":id});
    }
    HttpRequest {
        url: url_of(provider, "responses"),
        headers: bearer(key),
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

fn image_part(image: &Image) -> Value {
    json!({"type": "input_image", "image_url": data_url(image)})
}

fn input<'a>(
    history: &'a [Entry],
    model: &str,
    current: Option<&'a str>,
) -> (Vec<Value>, Option<&'a str>) {
    let mut items = Vec::new();
    let (mut base, mut active) = (None, None);
    // Reconstruct each change at its original request boundary. This also
    // works after restart, rewind and fork; compaction drops the old replies.
    let mut select = |items: &mut Vec<Value>, level: &'a str| {
        base.get_or_insert(level);
        if active.replace(level).is_some_and(|prior| prior != level) {
            let before_user = items.last().is_some_and(|item| item["role"] == "user");
            items.insert(
                items.len() - usize::from(before_user),
                json!({"type":"configuration_update","reasoning":{"effort":level}}),
            );
        }
    };
    for entry in history {
        match entry {
            Entry::User { text, images, .. } => {
                let mut content: Vec<Value> = images.iter().map(image_part).collect();
                if !text.is_empty() {
                    content.push(json!({"type": "input_text", "text": text}));
                }
                items.push(json!({"type": "message", "role": "user", "content": content}));
            }
            Entry::Assistant(reply) => {
                if current.is_some()
                    && reply.protocol == Protocol::OpenaiResponses
                    && reply.model == model
                    && let Some(level) = reply.effort.as_deref()
                {
                    select(&mut items, level);
                }
                assistant_items(reply, &mut items);
            }
            Entry::ToolResult {
                call_id,
                output,
                images,
                ..
            } => {
                items.push(json!({
                    "type": "function_call_output",
                    "call_id": portable_id(call_id),
                    "output": tool_output(output, images, "input_text", image_part),
                }));
            }
        }
    }
    if let Some(level) = current {
        select(&mut items, level);
    }
    (items, base)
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
    response_id: Option<String>,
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
            BlockBody::ToolCall(call) => append_args(call, slot, more, out),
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
        if response["usage"].is_object() {
            self.usage = Some(Usage::responses(response));
        }
        self.complete = true;
    }
}

impl Usage {
    pub(crate) fn responses(response: &Value) -> Self {
        let usage = &response["usage"];
        Self {
            input: number(usage, "input_tokens"),
            output: number(usage, "output_tokens"),
            reasoning: number(&usage["output_tokens_details"], "reasoning_tokens"),
            ..Self::openai_cache(response, &usage["input_tokens_details"])
        }
    }

    pub(super) fn openai_cache(response: &Value, details: &Value) -> Self {
        let read = details["cached_tokens"].as_u64();
        let diagnostic = &response["prompt_cache_diagnostics"];
        Self {
            cached: read.unwrap_or_default(),
            cache_read_reported: read.is_some(),
            cache_write: details["cache_write_tokens"].as_u64(),
            cache_miss: (diagnostic["type"] == "cache_miss").then(|| {
                let reason = &diagnostic["reason"];
                let kind = reason.get("type").unwrap_or(reason);
                CacheMiss::deserialize(kind).unwrap_or(CacheMiss::Other)
            }),
            ..Self::default()
        }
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
                self.response_id = data["response"]["id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                self.ended(&data["response"]);
                self.stop = Some(self.slots.normal_stop());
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

    fn response_id(&self) -> Option<&str> {
        self.response_id.as_deref()
    }

    fn slots(&self) -> &Slots {
        &self.slots
    }
}
