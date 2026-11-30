//! Replies written once and rendered into each protocol's stream.

use iris::message::Protocol;
use serde_json::{Value, json};

#[derive(Debug, Clone)]
pub enum Part {
    Thinking(String),
    Text(String),
    Call { name: String, args: Value },
}

pub fn thinking(text: &str) -> Part {
    Part::Thinking(text.into())
}

pub fn text(text: &str) -> Part {
    Part::Text(text.into())
}

pub fn call(name: &str, args: Value) -> Part {
    Part::Call {
        name: name.into(),
        args,
    }
}

/// Where a stream can be paused or broken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Point {
    /// Headers are out, no event is.
    FirstByte,
    /// Halfway through the first thinking part.
    Thinking,
    /// Halfway through the first text part.
    Text,
    /// Halfway through the arguments of the first call.
    ToolArgs,
    /// Every part is complete; the reply has not been declared over.
    End,
}

#[derive(Debug, Clone)]
pub enum Fault {
    /// Wait for the test to release, or for the client to hang up.
    Pause,
    /// Close the connection.
    Close,
    /// Report an error inside the stream, then close.
    Error { code: String, message: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Finish {
    Normal,
    MaxTokens,
    /// Anthropic `pause_turn`.
    Pause,
}

#[derive(Debug, Clone)]
pub struct Reply {
    pub parts: Vec<Part>,
    pub finish: Finish,
    pub input_tokens: u64,
    pub fault: Option<(Point, Fault)>,
}

#[derive(Debug, Clone)]
pub enum Step {
    Reply(Reply),
    Status {
        code: u16,
        headers: Vec<(String, String)>,
        body: String,
    },
}

pub fn reply(parts: Vec<Part>) -> Reply {
    Reply {
        parts,
        finish: Finish::Normal,
        input_tokens: 100,
        fault: None,
    }
}

impl Reply {
    pub fn at(mut self, point: Point, fault: Fault) -> Self {
        self.fault = Some((point, fault));
        self
    }

    pub fn pause_at(self, point: Point) -> Self {
        self.at(point, Fault::Pause)
    }

    pub fn using(mut self, input_tokens: u64) -> Self {
        self.input_tokens = input_tokens;
        self
    }

    pub fn paused_turn(mut self) -> Self {
        self.finish = Finish::Pause;
        self
    }

    pub fn truncated(mut self) -> Self {
        self.finish = Finish::MaxTokens;
        self
    }
}

impl From<Reply> for Step {
    fn from(reply: Reply) -> Step {
        Step::Reply(reply)
    }
}

pub fn status(code: u16, headers: &[(&str, &str)], body: &str) -> Step {
    Step::Status {
        code,
        headers: headers
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect(),
        body: body.into(),
    }
}

/// A piece of a rendered stream.
#[derive(Debug)]
pub enum Chunk {
    Send(String),
    /// A point the fault may apply to.
    Mark(Point),
}

/// Something the server issued that must come back unchanged.
#[derive(Debug, Clone)]
pub struct Issued {
    /// The signature, reasoning id or signed-part signature.
    pub key: String,
    /// The block exactly as it must be replayed.
    pub block: Value,
    /// The blocks of the same reply that precede it, as replayed.
    pub before: Vec<Value>,
}

pub struct Rendered {
    pub chunks: Vec<Chunk>,
    pub issued: Vec<Issued>,
}

fn halves(text: &str) -> (String, String) {
    let characters: Vec<char> = text.chars().collect();
    let middle = characters.len() / 2;
    (
        characters[..middle].iter().collect(),
        characters[middle..].iter().collect(),
    )
}

fn data(value: Value) -> Chunk {
    Chunk::Send(format!("data: {value}\n\n"))
}

fn named(value: Value) -> Chunk {
    let name = value["type"].as_str().unwrap_or_default().to_string();
    Chunk::Send(format!("event: {name}\ndata: {value}\n\n"))
}

struct Marks {
    thinking: bool,
    text: bool,
    args: bool,
}

impl Marks {
    /// Only the first part of each kind carries a mark.
    fn take(flag: &mut bool, point: Point, chunks: &mut Vec<Chunk>) {
        if std::mem::take(flag) {
            chunks.push(Chunk::Mark(point));
        }
    }
}

/// `number` makes ids and signatures unique across replies.
pub fn render(protocol: Protocol, reply: &Reply, number: usize) -> Rendered {
    let mut marks = Marks {
        thinking: true,
        text: true,
        args: true,
    };
    match protocol {
        Protocol::Anthropic => anthropic(reply, number, &mut marks),
        Protocol::OpenaiResponses => responses(reply, number, &mut marks),
        Protocol::OpenaiChat => chat(reply, number, &mut marks),
        Protocol::Gemini => gemini(reply, number, &mut marks),
    }
}

fn has_call(reply: &Reply) -> bool {
    reply.parts.iter().any(|p| matches!(p, Part::Call { .. }))
}

fn anthropic(reply: &Reply, number: usize, marks: &mut Marks) -> Rendered {
    let mut chunks = vec![Chunk::Mark(Point::FirstByte)];
    let mut issued = Vec::new();
    let mut blocks: Vec<Value> = Vec::new();
    chunks.push(named(json!({"type": "message_start", "message": {
        "id": format!("msg_{number}"), "role": "assistant", "content": [],
        "usage": {"input_tokens": reply.input_tokens, "output_tokens": 1}}})));
    for (index, part) in reply.parts.iter().enumerate() {
        let start = |block: Value| {
            named(json!({"type": "content_block_start", "index": index, "content_block": block}))
        };
        let delta = |delta: Value| {
            named(json!({"type": "content_block_delta", "index": index, "delta": delta}))
        };
        match part {
            Part::Thinking(content) => {
                let signature = format!("sig-{number}-{index}");
                chunks.push(start(
                    json!({"type": "thinking", "thinking": "", "signature": ""}),
                ));
                let (a, b) = halves(content);
                chunks.push(delta(json!({"type": "thinking_delta", "thinking": a})));
                Marks::take(&mut marks.thinking, Point::Thinking, &mut chunks);
                chunks.push(delta(json!({"type": "thinking_delta", "thinking": b})));
                chunks.push(delta(
                    json!({"type": "signature_delta", "signature": signature}),
                ));
                let block =
                    json!({"type": "thinking", "thinking": content, "signature": signature});
                issued.push(Issued {
                    key: signature,
                    block: block.clone(),
                    before: blocks.clone(),
                });
                blocks.push(block);
            }
            Part::Text(content) => {
                chunks.push(start(json!({"type": "text", "text": ""})));
                let (a, b) = halves(content);
                chunks.push(delta(json!({"type": "text_delta", "text": a})));
                Marks::take(&mut marks.text, Point::Text, &mut chunks);
                chunks.push(delta(json!({"type": "text_delta", "text": b})));
                blocks.push(json!({"type": "text", "text": content}));
            }
            Part::Call { name, args } => {
                let id = format!("toolu_{number}_{index}");
                chunks.push(start(
                    json!({"type": "tool_use", "id": id, "name": name, "input": {}}),
                ));
                let (a, b) = halves(&args.to_string());
                chunks.push(delta(
                    json!({"type": "input_json_delta", "partial_json": a}),
                ));
                Marks::take(&mut marks.args, Point::ToolArgs, &mut chunks);
                if !(reply.finish == Finish::MaxTokens && index + 1 == reply.parts.len()) {
                    chunks.push(delta(
                        json!({"type": "input_json_delta", "partial_json": b}),
                    ));
                }
                blocks.push(json!({"type": "tool_use", "id": id, "name": name, "input": args}));
            }
        }
        chunks.push(named(json!({"type": "content_block_stop", "index": index})));
    }
    chunks.push(Chunk::Mark(Point::End));
    let reason = match reply.finish {
        Finish::MaxTokens => "max_tokens",
        Finish::Pause => "pause_turn",
        Finish::Normal if has_call(reply) => "tool_use",
        Finish::Normal => "end_turn",
    };
    chunks.push(named(json!({"type": "message_delta",
        "delta": {"stop_reason": reason}, "usage": {"output_tokens": 20}})));
    chunks.push(named(json!({"type": "message_stop"})));
    Rendered { chunks, issued }
}

fn responses(reply: &Reply, number: usize, marks: &mut Marks) -> Rendered {
    let mut chunks = vec![Chunk::Mark(Point::FirstByte)];
    let mut issued = Vec::new();
    let mut items: Vec<Value> = Vec::new();
    chunks.push(named(
        json!({"type": "response.created", "response": {"id": format!("resp_{number}")}}),
    ));
    for (index, part) in reply.parts.iter().enumerate() {
        let added = |item: Value| {
            named(
                json!({"type": "response.output_item.added", "output_index": index, "item": item}),
            )
        };
        let delta = |kind: &str, more: String| {
            named(json!({"type": kind, "output_index": index, "delta": more}))
        };
        let done = |item: Value| {
            named(json!({"type": "response.output_item.done", "output_index": index, "item": item}))
        };
        match part {
            Part::Thinking(content) => {
                let id = format!("rs_{number}_{index}");
                chunks.push(added(json!({"type": "reasoning", "id": id, "summary": []})));
                let (a, b) = halves(content);
                chunks.push(delta("response.reasoning_summary_text.delta", a));
                Marks::take(&mut marks.thinking, Point::Thinking, &mut chunks);
                chunks.push(delta("response.reasoning_summary_text.delta", b));
                let item = json!({"type": "reasoning", "id": id,
                    "summary": [{"type": "summary_text", "text": content}],
                    "encrypted_content": format!("enc-{number}-{index}")});
                chunks.push(done(item.clone()));
                issued.push(Issued {
                    key: id,
                    block: item.clone(),
                    before: items.clone(),
                });
                items.push(item);
            }
            Part::Text(content) => {
                let id = format!("msg_{number}_{index}");
                chunks.push(added(
                    json!({"type": "message", "id": id, "role": "assistant",
                    "content": [], "phase": "commentary"}),
                ));
                let (a, b) = halves(content);
                chunks.push(delta("response.output_text.delta", a));
                Marks::take(&mut marks.text, Point::Text, &mut chunks);
                chunks.push(delta("response.output_text.delta", b));
                let item = json!({"type": "message", "id": id, "role": "assistant",
                    "status": "completed", "phase": "commentary",
                    "content": [{"type": "output_text", "text": content}]});
                chunks.push(done(item.clone()));
                items.push(item);
            }
            Part::Call { name, args } => {
                let id = format!("fc_{number}_{index}");
                let call_id = format!("call_{number}_{index}");
                chunks.push(added(json!({"type": "function_call", "id": id,
                    "call_id": call_id, "name": name, "arguments": ""})));
                let full = args.to_string();
                let (a, b) = halves(&full);
                chunks.push(delta("response.function_call_arguments.delta", a.clone()));
                Marks::take(&mut marks.args, Point::ToolArgs, &mut chunks);
                let truncated = reply.finish == Finish::MaxTokens && index + 1 == reply.parts.len();
                if !truncated {
                    chunks.push(delta("response.function_call_arguments.delta", b));
                }
                let item = json!({"type": "function_call", "id": id, "call_id": call_id,
                    "name": name, "arguments": if truncated { a } else { full }});
                chunks.push(done(item.clone()));
                items.push(item);
            }
        }
    }
    chunks.push(Chunk::Mark(Point::End));
    let usage = json!({"input_tokens": reply.input_tokens, "output_tokens": 20});
    chunks.push(named(match reply.finish {
        Finish::Normal => json!({"type": "response.completed",
            "response": {"status": "completed", "usage": usage}}),
        Finish::MaxTokens => json!({"type": "response.incomplete", "response": {
            "status": "incomplete", "usage": usage,
            "incomplete_details": {"reason": "max_output_tokens"}}}),
        Finish::Pause => unreachable!("only Anthropic pauses a turn"),
    }));
    Rendered { chunks, issued }
}

fn chat(reply: &Reply, number: usize, marks: &mut Marks) -> Rendered {
    let mut chunks = vec![Chunk::Mark(Point::FirstByte)];
    let delta = |delta: Value| data(json!({"choices": [{"index": 0, "delta": delta}]}));
    chunks.push(delta(json!({"role": "assistant"})));
    let mut calls = 0;
    for (index, part) in reply.parts.iter().enumerate() {
        match part {
            Part::Thinking(content) => {
                let (a, b) = halves(content);
                chunks.push(delta(json!({"reasoning_content": a})));
                Marks::take(&mut marks.thinking, Point::Thinking, &mut chunks);
                chunks.push(delta(json!({"reasoning_content": b})));
            }
            Part::Text(content) => {
                let (a, b) = halves(content);
                chunks.push(delta(json!({"content": a})));
                Marks::take(&mut marks.text, Point::Text, &mut chunks);
                chunks.push(delta(json!({"content": b})));
            }
            Part::Call { name, args } => {
                let (a, b) = halves(&args.to_string());
                chunks.push(delta(json!({"tool_calls": [{"index": calls,
                    "id": format!("call_{number}_{index}"), "type": "function",
                    "function": {"name": name, "arguments": a}}]})));
                Marks::take(&mut marks.args, Point::ToolArgs, &mut chunks);
                if !(reply.finish == Finish::MaxTokens && index + 1 == reply.parts.len()) {
                    chunks.push(delta(
                        json!({"tool_calls": [{"index": calls, "function": {"arguments": b}}]}),
                    ));
                }
                calls += 1;
            }
        }
    }
    chunks.push(Chunk::Mark(Point::End));
    let reason = match reply.finish {
        Finish::MaxTokens => "length",
        Finish::Pause => unreachable!("only Anthropic pauses a turn"),
        Finish::Normal if has_call(reply) => "tool_calls",
        Finish::Normal => "stop",
    };
    chunks.push(data(
        json!({"choices": [{"index": 0, "delta": {}, "finish_reason": reason}]}),
    ));
    chunks.push(data(json!({"choices": [],
        "usage": {"prompt_tokens": reply.input_tokens, "completion_tokens": 20}})));
    chunks.push(Chunk::Send("data: [DONE]\n\n".into()));
    Rendered {
        chunks,
        issued: Vec::new(),
    }
}

fn gemini(reply: &Reply, number: usize, marks: &mut Marks) -> Rendered {
    let mut chunks = vec![Chunk::Mark(Point::FirstByte)];
    let mut issued = Vec::new();
    let event = |part: &Value| {
        data(json!({"candidates": [{"content": {"role": "model", "parts": [part]}}]}))
    };
    let mut first_call = true;
    for (index, part) in reply.parts.iter().enumerate() {
        match part {
            Part::Thinking(content) => {
                let (a, b) = halves(content);
                chunks.push(event(&json!({"text": a, "thought": true})));
                Marks::take(&mut marks.thinking, Point::Thinking, &mut chunks);
                chunks.push(event(&json!({"text": b, "thought": true})));
                // The signature arrives in a part with empty text.
                let signed = json!({"text": "", "thought": true,
                    "thoughtSignature": format!("sig-{number}-{index}")});
                chunks.push(event(&signed));
                issued.push(Issued {
                    key: format!("sig-{number}-{index}"),
                    block: signed,
                    before: Vec::new(),
                });
            }
            Part::Text(content) => {
                let (a, b) = halves(content);
                chunks.push(event(&json!({"text": a})));
                Marks::take(&mut marks.text, Point::Text, &mut chunks);
                chunks.push(event(&json!({"text": b})));
            }
            Part::Call { name, args } => {
                let mut part = json!({"functionCall": {
                    "id": format!("fc-{number}-{index}"), "name": name, "args": args}});
                if std::mem::take(&mut first_call) {
                    let signature = format!("sig-{number}-{index}");
                    part["thoughtSignature"] = json!(signature);
                    issued.push(Issued {
                        key: signature,
                        block: part.clone(),
                        before: Vec::new(),
                    });
                }
                // Arguments arrive whole, so "halfway" is half an event.
                let Chunk::Send(full) = event(&part) else {
                    unreachable!()
                };
                let (a, b) = halves(&full);
                if marks.args {
                    chunks.push(Chunk::Send(a));
                    Marks::take(&mut marks.args, Point::ToolArgs, &mut chunks);
                    chunks.push(Chunk::Send(b));
                } else {
                    chunks.push(Chunk::Send(full));
                }
            }
        }
    }
    chunks.push(Chunk::Mark(Point::End));
    let reason = match reply.finish {
        Finish::MaxTokens => "MAX_TOKENS",
        Finish::Pause => unreachable!("only Anthropic pauses a turn"),
        Finish::Normal => "STOP",
    };
    chunks.push(data(json!({
        "candidates": [{"content": {"role": "model", "parts": []}, "finishReason": reason}],
        "usageMetadata": {"promptTokenCount": reply.input_tokens, "candidatesTokenCount": 20}})));
    Rendered { chunks, issued }
}

pub fn error_event(protocol: Protocol, code: &str, message: &str) -> String {
    let value = match protocol {
        Protocol::Anthropic => {
            json!({"type": "error", "error": {"type": code, "message": message}})
        }
        Protocol::OpenaiResponses => {
            json!({"type": "error", "code": code, "message": message})
        }
        Protocol::OpenaiChat => json!({"error": {"code": code, "message": message}}),
        Protocol::Gemini => json!({"error": {"status": code, "message": message}}),
    };
    format!("data: {value}\n\n")
}
