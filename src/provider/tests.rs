//! Stream shapes the documents call out, replayed straight into the parsers.

use serde_json::json;

use super::*;

fn feed(protocol: Protocol, events: &[Value]) -> (Box<dyn Parser>, Vec<Update>) {
    let mut parser = parser(protocol);
    let mut updates = Vec::new();
    for value in events {
        let event = SseEvent {
            event: None,
            data: value.to_string(),
        };
        parser.feed(&event, &mut updates).expect("a valid event");
    }
    (parser, updates)
}

fn raws(blocks: &[Block]) -> Vec<Value> {
    blocks.iter().filter_map(|b| b.raw.clone()).collect()
}

#[test]
fn anthropic_keeps_blocks_as_received() {
    let start = |i: u64, block: Value| json!({"type": "content_block_start", "index": i, "content_block": block});
    let delta =
        |i: u64, delta: Value| json!({"type": "content_block_delta", "index": i, "delta": delta});
    let stop = |i: u64| json!({"type": "content_block_stop", "index": i});
    let (parser, _) = feed(
        Protocol::Anthropic,
        &[
            json!({"type": "message_start", "message": {"usage": {"input_tokens": 5,
                "cache_creation_input_tokens": 10, "cache_read_input_tokens": 100}}}),
            json!({"type": "ping"}),
            // Omitted thinking: empty text, only a signature.
            start(
                0,
                json!({"type": "thinking", "thinking": "", "signature": ""}),
            ),
            delta(0, json!({"type": "signature_delta", "signature": "S"})),
            stop(0),
            start(1, json!({"type": "redacted_thinking", "data": "opaque"})),
            stop(1),
            start(
                2,
                json!({"type": "tool_use", "id": "t", "name": "n", "input": {}}),
            ),
            stop(2),
            json!({"type": "something_new"}),
            json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"},
                "usage": {"output_tokens": 7}}),
            json!({"type": "message_stop"}),
        ],
    );
    assert_eq!(
        raws(&parser.slots().collect(Keep::All)),
        [
            json!({"type": "thinking", "thinking": "", "signature": "S"}),
            json!({"type": "redacted_thinking", "data": "opaque"}),
            json!({"type": "tool_use", "id": "t", "name": "n", "input": {}}),
        ]
    );
    // Input excludes the cache on the wire; Iris counts all of it.
    assert_eq!(
        parser.usage(),
        Some(Usage {
            input: 115,
            cached: 100,
            cache_read_reported: true,
            cache_write: Some(10),
            output: 7,
            ..Usage::default()
        })
    );
    assert!(parser.is_complete());
}

#[test]
fn responses_cache_diagnostics_keep_only_explicit_miss_categories() {
    let parse = |diagnostic: Value| {
        let event = json!({"type":"response.completed", "response":{
            "usage":{"input_tokens":120,"input_tokens_details":{"cached_tokens":80,"cache_write_tokens":30}},
            "prompt_cache_diagnostics":diagnostic
        }});
        feed(Protocol::OpenaiResponses, &[event]).0.usage().unwrap()
    };
    let usage = parse(json!({"type":"cache_miss","reason":"prefix_mismatch","id":"discard"}));
    assert_eq!(
        (usage.input, usage.cached, usage.cache_write),
        (120, 80, Some(30))
    );
    assert!(usage.cache_read_reported);
    assert_eq!(usage.cache_miss, Some(CacheMiss::PrefixMismatch));
    let unknown = parse(json!({"type":"cache_miss","reason":"private text"}));
    assert_eq!(json!(unknown.cache_miss), "other");
    assert_eq!(parse(json!({"type":"cache_hit"})).cache_miss, None);
    assert_eq!(parse(Value::Null).cache_miss, None);
}

#[test]
fn explicit_cache_zeroes_differ_from_unreported_counts() {
    let (parser, _) = feed(
        Protocol::OpenaiChat,
        &[json!({"usage":{
            "prompt_tokens":10, "prompt_tokens_details":{"cached_tokens":0,"cache_write_tokens":0}
        }})],
    );
    let usage = parser.usage().unwrap();
    assert!(usage.cache_read_reported);
    assert_eq!((usage.cached, usage.cache_write), (0, Some(0)));
    let (parser, _) = feed(
        Protocol::Gemini,
        &[json!({"usageMetadata":{"promptTokenCount":10,"cachedContentTokenCount":4}})],
    );
    let usage = parser.usage().unwrap();
    assert!(usage.cache_read_reported);
    assert_eq!(
        (usage.input, usage.cached, usage.cache_write),
        (10, 4, None)
    );
}

#[test]
fn gemini_never_merges_signed_parts() {
    let chunk = |parts: Value| json!({"candidates": [{"content": {"parts": parts}}]});
    let (parser, _) = feed(
        Protocol::Gemini,
        &[
            chunk(json!([{"text": "Hel"}])),
            chunk(json!([{"text": "lo"}])),
            // A signature arriving on an empty text part.
            chunk(json!([{"text": "", "thoughtSignature": "A"}])),
            chunk(json!([
                {"functionCall": {"name": "x", "args": {}}, "thoughtSignature": "B"},
                {"functionCall": {"name": "y", "args": {}}}
            ])),
            json!({"candidates": [{"finishReason": "STOP"}]}),
        ],
    );
    assert_eq!(parser.stop(), StopReason::ToolUse, "STOP with calls");
    assert_eq!(
        raws(&parser.slots().collect(Keep::All)),
        [
            json!({"text": "Hello"}),
            json!({"text": "", "thoughtSignature": "A"}),
            json!({"functionCall": {"name": "x", "args": {}}, "thoughtSignature": "B"}),
            json!({"functionCall": {"name": "y", "args": {}}}),
        ]
    );
}

#[test]
fn gemini_separates_function_responses_from_user_text_and_handles_edge_cases() {
    use crate::config::Provider;
    use crate::message::{Assistant, Entry, UserKind};

    let provider = Provider {
        protocol: Protocol::Gemini,
        base_url: "https://x.test".into(),
        exact_url: false,
        model: "gemini-test".into(),
        models: Vec::new(),
        api_key_env: None,
        api_key: None,
        max_output_tokens: 1024,
        context_window: 100_000,
        headers: Default::default(),
        extra_body: Default::default(),
        toolset: None,
    };
    let history = vec![
        Entry::User {
            text: "hi".into(),
            kind: UserKind::Input,
            batch: 1,
            images: Vec::new(),
        },
        Entry::Assistant(Assistant {
            protocol: Protocol::Gemini,
            model: "gemini-test".into(),
            blocks: vec![Block::tool_call(
                ToolCall {
                    id: "c1".into(),
                    name: "ping".into(),
                    arguments: "{}".into(),
                },
                Some(json!({"functionCall": {"id": "c1", "name": "ping", "args": {}}})),
            )],
            stop: StopReason::ToolUse,
            interrupted: false,
            effort: None,
            metrics: None,
        }),
        // Same batch: a tool result followed by background task news.
        Entry::ToolResult {
            call_id: "c1".into(),
            name: "ping".into(),
            output: "ok".into(),
            is_error: false,
            batch: 2,
            images: Vec::new(),
        },
        Entry::User {
            text: "[Iris: task done]".into(),
            kind: UserKind::Task,
            batch: 2,
            images: Vec::new(),
        },
    ];
    let req = build_request(
        &provider,
        None,
        &RequestContext {
            system: "",
            tools: &[],
            history: &history,
            session_id: "s1",
            max_output_tokens: 512,
        },
    );
    assert!(req.body.get("tools").is_none(), "empty tools omitted");
    assert!(
        req.body.get("systemInstruction").is_none(),
        "empty system omitted"
    );
    let contents = req.body["contents"].as_array().unwrap();
    assert_eq!(contents.len(), 4);
    assert_eq!(contents[2]["role"], "user");
    assert_eq!(contents[2]["parts"].as_array().unwrap().len(), 1);
    assert!(contents[2]["parts"][0].get("functionResponse").is_some());
    assert_eq!(contents[3]["role"], "user");
    assert_eq!(contents[3]["parts"], json!([{"text": "[Iris: task done]"}]));

    // Intermediate FINISH_REASON_UNSPECIFIED must not end the stream; missing args become "{}".
    let (parser, updates) = feed(
        Protocol::Gemini,
        &[
            json!({"candidates": [{"content": {"parts": [{"functionCall": {"name": "list_tasks"}}]}, "finishReason": "FINISH_REASON_UNSPECIFIED"}]}),
            json!({"candidates": [{"finishReason": "STOP"}]}),
        ],
    );
    assert_eq!(parser.stop(), StopReason::ToolUse);
    let call = updates.iter().find_map(|u| match u {
        Update::ToolCall(c) => Some(c),
        _ => None,
    });
    assert_eq!(call.unwrap().arguments, "{}");
}

#[test]
fn gemini_streams_partial_function_call_arguments() {
    let chunk = |part: Value| json!({"candidates": [{"content": {"parts": [part]}}]});
    let (parser, updates) = feed(
        Protocol::Gemini,
        &[
            chunk(json!({
                "functionCall": {"name": "write_file", "id": "call-1", "willContinue": true},
                "thoughtSignature": "SIG-1"
            })),
            chunk(json!({
                "functionCall": {
                    "partialArgs": [{"jsonPath": "$.path", "stringValue": "src/a.rs", "willContinue": true}],
                    "willContinue": true
                }
            })),
            chunk(json!({
                "functionCall": {
                    "partialArgs": [{"jsonPath": "$.path", "stringValue": ""}],
                    "willContinue": true
                }
            })),
            chunk(json!({
                "functionCall": {
                    "partialArgs": [{"jsonPath": "$.content", "stringValue": "fn main() {\n", "willContinue": true}],
                    "willContinue": true
                }
            })),
            chunk(json!({
                "functionCall": {
                    "partialArgs": [{"jsonPath": "$.content", "stringValue": "}\n"}],
                    "willContinue": true
                }
            })),
            chunk(json!({
                "functionCall": {
                    "partialArgs": [{"jsonPath": "$.count", "numberValue": 3}, {"jsonPath": "$.flag", "boolValue": true}],
                    "willContinue": true
                }
            })),
            chunk(json!({"functionCall": {}})),
            json!({"candidates": [{"finishReason": "STOP"}]}),
        ],
    );
    assert_eq!(parser.stop(), StopReason::ToolUse);
    let deltas: String = updates
        .iter()
        .filter_map(|u| match u {
            Update::ToolArgs { delta, .. } => Some(delta.as_str()),
            _ => None,
        })
        .collect();
    let streamed_json: Value =
        serde_json::from_str(&deltas).expect("streamed deltas form valid JSON");
    assert_eq!(
        streamed_json,
        json!({"path": "src/a.rs", "content": "fn main() {\n}\n", "count": 3, "flag": true})
    );
    let call = updates
        .iter()
        .find_map(|u| match u {
            Update::ToolCall(c) => Some(c),
            _ => None,
        })
        .expect("final ToolCall emitted");
    assert_eq!(call.id, "call-1");
    assert_eq!(call.name, "write_file");
    assert_eq!(call.parsed().unwrap(), streamed_json);
    // The stored raw block keeps the assembled args and thoughtSignature for replay.
    assert_eq!(
        raws(&parser.slots().collect(Keep::All)),
        [json!({
            "functionCall": {
                "name": "write_file",
                "id": "call-1",
                "args": {"path": "src/a.rs", "content": "fn main() {\n}\n", "count": 3, "flag": true}
            },
            "thoughtSignature": "SIG-1"
        })]
    );
}

#[test]
fn gemini_strips_leaked_ctrl_tokens_and_breaks_repetition_loops() {
    let chunk = |part: Value| json!({"candidates": [{"content": {"parts": [part]}}]});
    let text_of = |updates: &[Update]| -> String {
        updates
            .iter()
            .filter_map(|u| match u {
                Update::Text(t) => Some(t.as_str()),
                _ => None,
            })
            .collect()
    };

    // 1. Single leaked `\n<ctrl46>\n` split across chunks before a signed empty part + STOP.
    let (parser, updates) = feed(
        Protocol::Gemini,
        &[
            chunk(json!({"text": "All checks passed."})),
            chunk(json!({"text": "\n<ctrl"})),
            chunk(json!({"text": "46>\n"})),
            chunk(json!({"text": "", "thoughtSignature": "SIG-END"})),
            json!({"candidates": [{"finishReason": "STOP"}]}),
        ],
    );
    assert_eq!(parser.stop(), StopReason::EndTurn);
    assert_eq!(text_of(&updates), "All checks passed.");
    assert_eq!(
        raws(&parser.slots().collect(Keep::All)),
        [
            json!({"text": "All checks passed."}),
            json!({"text": "", "thoughtSignature": "SIG-END"}),
        ]
    );

    // 2. Legitimate prose mentioning `<ctrl46>` and a trailing `<` at EOF stay verbatim.
    let (parser, updates) = feed(
        Protocol::Gemini,
        &[
            chunk(json!({"text": "The leaked token is <ctrl46> and `<ctrl46>` plus x <"})),
            json!({"candidates": [{"finishReason": "STOP"}]}),
        ],
    );
    assert_eq!(
        text_of(&updates),
        "The leaked token is <ctrl46> and `<ctrl46>` plus x <"
    );
    assert_eq!(
        raws(&parser.slots().collect(Keep::All)),
        [json!({"text": "The leaked token is <ctrl46> and `<ctrl46>` plus x <"})]
    );

    // 3. Repeated `<ctrl46>` storm breaks immediately without waiting for finishReason.
    let mut parser = super::parser(Protocol::Gemini);
    let mut updates = Vec::new();
    for payload in [
        chunk(json!({"text": "*(Summary complete.)*\n"})),
        chunk(json!({"text": "<ctrl46>\n"})),
        chunk(json!({"text": "<ctrl"})),
        chunk(json!({"text": "46>\n<ctrl46>\n"})),
    ] {
        parser
            .feed(
                &SseEvent {
                    event: None,
                    data: payload.to_string(),
                },
                &mut updates,
            )
            .unwrap();
    }
    assert!(
        parser.is_complete(),
        "3 consecutive <ctrl46> must complete the reply"
    );
    assert_eq!(parser.stop(), StopReason::EndTurn);
    let blocks = parser.slots().collect(Keep::All);
    assert_eq!(raws(&blocks), [json!({"text": "*(Summary complete.)*"})]);

    // 4. Outgoing Gemini history scrubs poisoned trailing `<ctrl46>` storms (including
    //    truncated `<ctrl` tails from user-interrupted turns) while keeping signed parts.
    use crate::message::{Assistant, UserKind};
    let cfg = Provider {
        protocol: Protocol::Gemini,
        base_url: "https://example.invalid/v1beta".into(),
        exact_url: false,
        model: "gemini-test".into(),
        models: Vec::new(),
        api_key_env: None,
        api_key: None,
        max_output_tokens: 1024,
        context_window: 100_000,
        headers: Default::default(),
        extra_body: Default::default(),
        toolset: None,
    };
    let history = vec![
        Entry::User {
            text: "hi".into(),
            kind: UserKind::Input,
            batch: 0,
            images: Vec::new(),
        },
        Entry::Assistant(Assistant {
            protocol: Protocol::Gemini,
            model: "gemini".into(),
            blocks: vec![
                Block::text(
                    "回复正文。\n<ctrl46>\n<ctrl46>\n<ctrl",
                    Some(json!({"text": "回复正文。\n<ctrl46>\n<ctrl46>\n<ctrl"})),
                ),
                Block::text(
                    "",
                    Some(json!({"text": "", "thoughtSignature": "SIG-KEEP"})),
                ),
            ],
            stop: StopReason::Cut,
            interrupted: true,
            effort: None,
            metrics: None,
        }),
        Entry::User {
            text: "next".into(),
            kind: UserKind::Input,
            batch: 1,
            images: Vec::new(),
        },
    ];
    let req = build_request(
        &cfg,
        None,
        &RequestContext {
            system: "",
            tools: &[],
            history: &history,
            session_id: "s",
            max_output_tokens: 1024,
        },
    );
    let model_parts = req.body["contents"][1]["parts"].as_array().unwrap();
    assert_eq!(
        model_parts,
        &[
            json!({"text": "回复正文。"}),
            json!({"text": "", "thoughtSignature": "SIG-KEEP"}),
        ]
    );
}

#[test]
fn gemini_nested_partials_keep_arrays_and_late_signature() {
    let chunk = |part: Value| json!({"candidates": [{"content": {"parts": [part]}}]});
    let (parser, updates) = feed(
        Protocol::Gemini,
        &[
            chunk(
                json!({"functionCall": {"id":"native", "name":"edit", "willContinue":true,
            "partialArgs":[{"jsonPath":"$.edits[2]['text']", "stringValue":"中"},
                           {"jsonPath":"$.edits[2].flags[1]", "boolValue":false}]}}),
            ),
            chunk(
                json!({"thoughtSignature":"sig", "functionCall":{"partialArgs":[
            {"jsonPath":"$.edits[2].text", "stringValue":"\n\""},
            {"jsonPath":"$.edits[0]", "nullValue":null},
            {"jsonPath":"$['a.b']", "numberValue":3}]}}),
            ),
        ],
    );
    let args = json!({"edits":[null,null,{"text":"中\n\"", "flags":[null,false]}], "a.b":3});
    assert_eq!(
        raws(&parser.slots().collect(Keep::Finished)),
        [
            json!({"thoughtSignature":"sig", "functionCall":{"name":"edit","id":"native","args":args}})
        ]
    );
    assert!(
        matches!(updates.last(), Some(Update::ToolCall(call)) if call.parsed().unwrap() == args)
    );
}

#[test]
fn chat_does_not_execute_interleaved_calls_with_partial_arguments() {
    let part = |i: u64, args: &str| {
        json!({"choices":[{"delta":{"tool_calls":[
            {"index":i,"id":i.to_string(),"function":{"name":"run","arguments":args}}
        ]}}]})
    };
    let mut events = vec![
        part(0, "{\"n\":"),
        part(1, ""),
        part(0, "1}"),
        part(1, "{}"),
    ];
    let (parser, updates) = feed(Protocol::OpenaiChat, &events[..2]);
    assert!(!parser.slots().has_finished_content());
    assert!(!updates.iter().any(|u| matches!(u, Update::ToolCall(_))));
    events.push(json!({"choices":[{"finish_reason":"tool_calls"}]}));
    let (_, updates) = feed(Protocol::OpenaiChat, &events);
    let calls: Vec<_> = updates
        .iter()
        .filter_map(|u| match u {
            Update::ToolCall(call) => Some((call.id.as_str(), call.arguments.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(calls, [("0", "{\"n\":1}"), ("1", "{}")]);

    // A sequential, already complete call still runs before the stream ends.
    let (parser, updates) = feed(Protocol::OpenaiChat, &[part(0, "{}"), part(1, "{")]);
    assert!(parser.slots().has_finished_content());
    assert!(
        matches!(&updates[..], [Update::ToolArgs { .. }, Update::ToolCall(c), Update::ToolArgs { .. }] if c.id == "0")
    );

    // A truncated stream only releases the calls whose JSON was complete.
    let (_, updates) = feed(
        Protocol::OpenaiChat,
        &[
            part(0, "{"),
            part(1, "{}"),
            json!({"choices":[{"finish_reason":"length"}]}),
        ],
    );
    assert!(
        matches!(&updates[..], [Update::ToolArgs { .. }, Update::ToolArgs { .. }, Update::ToolCall(c)] if c.id == "1")
    );
}

#[test]
fn chat_assembles_parallel_calls_by_index() {
    let delta = |delta: Value| json!({"choices": [{"delta": delta}]});
    let part = |i: u64, id: &str, name: &str, args: &str| {
        delta(json!({"tool_calls": [{"index": i, "id": id,
            "function": {"name": name, "arguments": args}}]}))
    };
    let (parser, updates) = feed(
        Protocol::OpenaiChat,
        &[
            delta(json!({"reasoning": "hm"})),
            part(0, "a", "first", "{\"x\":"),
            delta(json!({"tool_calls": [{"index": 0, "function": {"arguments": "1}"}}]})),
            part(1, "b", "second", "{}"),
            json!({"choices": [{"delta": {}, "finish_reason": "stop"}]}),
            json!({"choices": [], "usage": {"prompt_tokens": 3, "completion_tokens": 4}}),
        ],
    );
    let calls: Vec<String> = updates
        .iter()
        .filter_map(|u| match u {
            Update::ToolCall(c) => Some(format!("{} {}", c.id, c.arguments)),
            _ => None,
        })
        .collect();
    assert_eq!(calls, ["a {\"x\":1}", "b {}"]);
    // Calls decide whether to go on, even when the reason says otherwise.
    assert_eq!(parser.stop(), StopReason::ToolUse);
    assert_eq!(
        parser.usage(),
        Some(Usage {
            input: 3,
            output: 4,
            ..Usage::default()
        })
    );
}

#[test]
fn responses_keeps_items_whole_and_a_cut_message_keeps_its_phase() {
    let added = |i: u64, item: Value| json!({"type": "response.output_item.added", "output_index": i, "item": item});
    let item = json!({"type": "reasoning", "id": "r", "encrypted_content": "E", "summary": []});
    let (parser, _) = feed(
        Protocol::OpenaiResponses,
        &[
            added(0, json!({"type": "reasoning", "id": "r"})),
            json!({"type": "response.output_item.done", "output_index": 0, "item": item}),
            added(
                1,
                json!({"type": "message", "id": "m", "phase": "final_answer"}),
            ),
            json!({"type": "response.output_text.delta", "output_index": 1, "delta": "cut he"}),
        ],
    );
    assert_eq!(
        raws(&parser.slots().collect(Keep::FinishedAndText)),
        [
            item,
            json!({"type": "message", "role": "assistant", "phase": "final_answer",
                "content": [{"type": "output_text", "text": "cut he"}]}),
        ]
    );
    // After a failure only finished items stay, and trailing reasoning goes.
    assert!(parser.slots().collect(Keep::Finished).is_empty());
}

#[test]
fn urls_take_a_base_with_or_without_the_version() {
    for base in ["https://x.test", "https://x.test/", "https://x.test/v1"] {
        assert_eq!(
            endpoint(base, "v1", "messages"),
            "https://x.test/v1/messages"
        );
    }
    assert_eq!(
        endpoint("https://x.test/api/v1beta", "v1beta", "models/m"),
        "https://x.test/api/v1beta/models/m"
    );
}

#[test]
fn url_of_appends_path_verbatim_without_injecting_version() {
    let make = |protocol, base_url: &str| crate::config::Provider {
        protocol,
        base_url: base_url.into(),
        exact_url: false,
        model: "m".into(),
        models: Vec::new(),
        api_key_env: None,
        api_key: None,
        max_output_tokens: 1024,
        context_window: 100_000,
        headers: Default::default(),
        extra_body: Default::default(),
        toolset: None,
    };
    let bare_gemini = make(Protocol::Gemini, "https://gw.test/proxy/gemini-gw/google");
    assert_eq!(
        url_of(&bare_gemini, "models/m:streamGenerateContent?alt=sse"),
        "https://gw.test/proxy/gemini-gw/google/models/m:streamGenerateContent?alt=sse"
    );
    let versioned_gemini = make(Protocol::Gemini, "https://gw.test/v1beta/");
    assert_eq!(
        url_of(&versioned_gemini, "models/m:streamGenerateContent?alt=sse"),
        "https://gw.test/v1beta/models/m:streamGenerateContent?alt=sse"
    );
    let anthropic = make(Protocol::Anthropic, "https://gw.test/v1/");
    assert_eq!(
        url_of(&anthropic, "messages"),
        "https://gw.test/v1/messages"
    );
    let bare_chat = make(Protocol::OpenaiChat, "https://gw.test/custom");
    assert_eq!(
        url_of(&bare_chat, "chat/completions"),
        "https://gw.test/custom/chat/completions"
    );
}

#[test]
fn a_cut_reply_never_keeps_empty_or_blank_text() {
    let start = |i: u64, block: Value| json!({"type": "content_block_start", "index": i, "content_block": block});
    for written in ["", "\n\n"] {
        let mut events = vec![
            start(0, json!({"type": "text", "text": "kept"})),
            json!({"type": "content_block_stop", "index": 0}),
            start(1, json!({"type": "text", "text": ""})),
        ];
        if !written.is_empty() {
            events.push(json!({"type": "content_block_delta", "index": 1,
                "delta": {"type": "text_delta", "text": written}}));
        }
        let (parser, _) = feed(Protocol::Anthropic, &events);
        let blocks = parser.slots().collect(Keep::FinishedAndText);
        assert_eq!(
            raws(&blocks),
            [json!({"type": "text", "text": "kept"})],
            "{written:?}"
        );
    }
}

#[test]
fn tool_image_windows_bound_fresh_batches_and_do_not_reopen_old_ones() {
    // Legacy tool results can exceed the new per-image budget. A fresh
    // 20 MiB batch must lose one image, not the entire batch on the next turn.
    let mib = 1024 * 1024;
    let sizes = [5 * mib; 5];
    let out = left_out(&sizes[..4], 0, 0);
    assert_eq!(out, 1);
    assert_eq!(left_out(&sizes[..4], 4, out), out);
    assert_eq!(left_out(&sizes, 4, out), 4);
    assert_eq!(left_out(&[17 * mib], 0, 0), 1);

    // Even tiny results have a hard limit, and two full calls still fit.
    assert_eq!(left_out(&[mib; 16], 0, 0), 0);
    assert_eq!(left_out(&[1; 24], 0, 0), 8);
    assert_eq!(left_out(&[1; 24], 24, 8), 8);
    assert_eq!(left_out(&[1; 25], 24, 8), 14);
}

#[test]
fn tool_result_images_serialize_across_all_four_protocols() {
    use crate::config::Model;
    use crate::message::{Assistant, UserKind};

    let make_provider = |protocol: Protocol, images_ok: bool| Provider {
        protocol,
        base_url: "https://example.invalid".into(),
        exact_url: false,
        model: "m1".into(),
        models: vec![Model {
            id: "m1".into(),
            images: images_ok,
            ..Default::default()
        }],
        api_key_env: None,
        api_key: None,
        max_output_tokens: 1024,
        context_window: 100_000,
        headers: Default::default(),
        extra_body: Default::default(),
        toolset: None,
    };

    let history = vec![
        Entry::User {
            text: "inspect plots".into(),
            kind: UserKind::Input,
            batch: 0,
            images: Vec::new(),
        },
        Entry::Assistant(Assistant {
            protocol: Protocol::Anthropic,
            model: "m1".into(),
            blocks: vec![Block::tool_call(
                ToolCall {
                    id: "c1".into(),
                    name: "view_image".into(),
                    arguments: r#"{"paths":["a.png","b.png"]}"#.into(),
                },
                None,
            )],
            stop: StopReason::ToolUse,
            interrupted: false,
            effort: None,
            metrics: None,
        }),
        Entry::ToolResult {
            call_id: "c1".into(),
            name: "view_image".into(),
            output: "Image: a.png (image/png, 4×4, 67 B)\nImage: b.png (image/png, 4×4, 67 B)"
                .into(),
            is_error: false,
            batch: 1,
            images: vec![
                Image {
                    media_type: "image/png".into(),
                    data: "AAAA".into(),
                    label: Some("a.png".into()),
                },
                Image {
                    media_type: "image/png".into(),
                    data: "BBBB".into(),
                    label: Some("b.png".into()),
                },
            ],
        },
    ];
    let ctx = RequestContext {
        system: "",
        tools: &[],
        history: &history,
        session_id: "s1",
        max_output_tokens: 512,
    };

    // 1. Anthropic Messages: tool_result.content array with summary + labeled image blocks.
    let ant = build_request(&make_provider(Protocol::Anthropic, true), None, &ctx);
    let ant_content = ant.body["messages"][2]["content"][0]["content"]
        .as_array()
        .expect("anthropic multimodal tool_result content");
    assert_eq!(ant_content.len(), 5);
    assert_eq!(ant_content[0]["type"], "text");
    assert_eq!(ant_content[1]["text"], "[Image: a.png]");
    assert_eq!(ant_content[2]["source"]["data"], "AAAA");
    assert_eq!(ant_content[3]["text"], "[Image: b.png]");
    assert_eq!(ant_content[4]["source"]["data"], "BBBB");

    // 2. OpenAI Responses: function_call_output.output array with summary + labeled input_image.
    let resp = build_request(&make_provider(Protocol::OpenaiResponses, true), None, &ctx);
    let resp_out = resp.body["input"][2]["output"]
        .as_array()
        .expect("responses multimodal function_call_output");
    assert_eq!(resp_out.len(), 5);
    assert_eq!(resp_out[0]["type"], "input_text");
    assert_eq!(resp_out[1]["text"], "[Image: a.png]");
    assert_eq!(resp_out[2]["type"], "input_image");
    assert_eq!(resp_out[2]["image_url"], "data:image/png;base64,AAAA");
    assert_eq!(resp_out[3]["text"], "[Image: b.png]");
    assert_eq!(resp_out[4]["image_url"], "data:image/png;base64,BBBB");

    // 3. Gemini: functionResponse turn + trailing user turn with labeled inlineData.
    let gem = build_request(&make_provider(Protocol::Gemini, true), None, &ctx);
    let gem_contents = gem.body["contents"].as_array().unwrap();
    assert_eq!(gem_contents.len(), 4);
    assert!(
        gem_contents[2]["parts"][0]
            .get("functionResponse")
            .is_some()
    );
    let gem_img_parts = gem_contents[3]["parts"].as_array().unwrap();
    assert_eq!(gem_img_parts.len(), 4);
    assert_eq!(gem_img_parts[0]["text"], "[Image from view_image: a.png]");
    assert_eq!(gem_img_parts[1]["inlineData"]["data"], "AAAA");
    assert_eq!(gem_img_parts[2]["text"], "[Image from view_image: b.png]");
    assert_eq!(gem_img_parts[3]["inlineData"]["data"], "BBBB");

    // 4. OpenAI Chat Completions: plain role:tool + trailing role:user with image_url parts.
    let chat = build_request(&make_provider(Protocol::OpenaiChat, true), None, &ctx);
    let chat_msgs = chat.body["messages"].as_array().unwrap();
    assert_eq!(chat_msgs[3]["role"], "tool");
    assert!(chat_msgs[3]["content"].is_string());
    assert_eq!(chat_msgs[4]["role"], "user");
    let chat_parts = chat_msgs[4]["content"].as_array().unwrap();
    assert_eq!(chat_parts.len(), 4);
    assert_eq!(
        chat_parts[1]["image_url"]["url"],
        "data:image/png;base64,AAAA"
    );
    assert_eq!(
        chat_parts[3]["image_url"]["url"],
        "data:image/png;base64,BBBB"
    );

    // 5. Text-only model (images: false) strips both user and tool images cleanly without failing.
    let ant_no_img = build_request(&make_provider(Protocol::Anthropic, false), None, &ctx);
    assert!(ant_no_img.body["messages"][2]["content"][0]["content"].is_string());
    let gem_no_img = build_request(&make_provider(Protocol::Gemini, false), None, &ctx);
    assert_eq!(gem_no_img.body["contents"].as_array().unwrap().len(), 3);

    // 6. The wire budget keeps at most 12 historical tool images, leaving older ones
    //    out six at a time with a short text placeholder, so sessions never hit 413.
    let mut long_history = Vec::new();
    for turn in 0..15u64 {
        long_history.push(Entry::User {
            text: format!("turn {turn}"),
            kind: UserKind::Input,
            batch: turn * 2,
            images: Vec::new(),
        });
        long_history.push(Entry::Assistant(Assistant {
            protocol: Protocol::Anthropic,
            model: "m1".into(),
            blocks: vec![Block::tool_call(
                ToolCall {
                    id: format!("c{turn}"),
                    name: "view_image".into(),
                    arguments: format!(r#"{{"path":"img{turn}.png"}}"#),
                },
                None,
            )],
            stop: StopReason::ToolUse,
            interrupted: false,
            effort: None,
            metrics: None,
        }));
        long_history.push(Entry::ToolResult {
            call_id: format!("c{turn}"),
            name: "view_image".into(),
            output: format!("Image: img{turn}.png (image/png, 100×100, 2 KB)"),
            is_error: false,
            batch: turn * 2 + 1,
            images: vec![Image {
                media_type: "image/png".into(),
                data: format!("IMG{turn:02}"),
                label: Some(format!("img{turn}.png")),
            }],
        });
    }
    let long_ctx = RequestContext {
        system: "",
        tools: &[],
        history: &long_history,
        session_id: "s-long",
        max_output_tokens: 512,
    };
    let capped = build_request(&make_provider(Protocol::Anthropic, true), None, &long_ctx);
    let body_str = capped.body.to_string();
    assert!(
        !body_str.contains("IMG00") && !body_str.contains("IMG05"),
        "oldest 6 images omitted"
    );
    assert!(
        body_str.contains("IMG06") && body_str.contains("IMG14"),
        "the rest kept"
    );
    assert!(body_str.contains("earlier image: img0.png omitted from request context"));

    // 7. Fresh unobserved parallel tool calls (e.g. two 8-image calls = 16 images) are
    //    never evicted before the model gets to observe them once.
    let make_fresh_imgs = |prefix: &str| -> Vec<Image> {
        (0..8)
            .map(|i| Image {
                media_type: "image/png".into(),
                data: format!("{prefix}{i}"),
                label: Some(format!("{prefix}_{i}.png")),
            })
            .collect()
    };
    let fresh_history = vec![
        Entry::User {
            text: "inspect 16 images".into(),
            kind: UserKind::Input,
            batch: 0,
            images: Vec::new(),
        },
        Entry::Assistant(Assistant {
            protocol: Protocol::Anthropic,
            model: "m1".into(),
            blocks: vec![
                Block::tool_call(
                    ToolCall {
                        id: "f1".into(),
                        name: "view_image".into(),
                        arguments: "{}".into(),
                    },
                    None,
                ),
                Block::tool_call(
                    ToolCall {
                        id: "f2".into(),
                        name: "view_image".into(),
                        arguments: "{}".into(),
                    },
                    None,
                ),
            ],
            stop: StopReason::ToolUse,
            interrupted: false,
            effort: None,
            metrics: None,
        }),
        Entry::ToolResult {
            call_id: "f1".into(),
            name: "view_image".into(),
            output: "batch 1".into(),
            is_error: false,
            batch: 1,
            images: make_fresh_imgs("FRESH_A"),
        },
        Entry::ToolResult {
            call_id: "f2".into(),
            name: "view_image".into(),
            output: "batch 2".into(),
            is_error: false,
            batch: 1,
            images: make_fresh_imgs("FRESH_B"),
        },
    ];
    let fresh_req = build_request(
        &make_provider(Protocol::Anthropic, true),
        None,
        &RequestContext {
            system: "",
            tools: &[],
            history: &fresh_history,
            session_id: "s-fresh",
            max_output_tokens: 512,
        },
    );
    let fresh_str = fresh_req.body.to_string();
    assert!(fresh_str.contains("FRESH_A0") && fresh_str.contains("FRESH_B7"));
}

#[test]
fn chat_session_header_is_stable_and_conversation_scoped() {
    let provider = crate::config::Config::parse(
        r#"
[providers.chat]
protocol = "openai-chat"
base_url = "https://example.test/v1"
model = "m"
headers = { x-session-id = "{session_uuid}", x-static = "fixed" }
extra_body = { max_tokens = 1024 }
"#,
    )
    .unwrap()
    .providers
    .remove("chat")
    .unwrap();
    let render = |session_id| {
        let request = build_request(
            &provider,
            Some("test"),
            &RequestContext {
                system: "",
                history: &[],
                tools: &[],
                session_id,
                max_output_tokens: 1024,
            },
        );
        assert_eq!(request.url, "https://example.test/v1/chat/completions");
        assert_eq!(request.body["max_tokens"], 1024);
        assert!(request.body.get("max_completion_tokens").is_none());
        let headers: std::collections::BTreeMap<_, _> = request.headers.into_iter().collect();
        assert_eq!(headers["authorization"], "Bearer test");
        assert_eq!(headers["x-static"], "fixed");
        uuid::Uuid::parse_str(&headers["x-session-id"]).unwrap()
    };
    assert_eq!(render("one"), render("one"));
    assert_ne!(render("one"), render("two"));
}

#[test]
fn cache_features_fall_back_independently_without_overriding_custom_options() {
    let mut p = crate::config::Config::parse(
        r#"
[providers.p]
protocol = "openai-responses"
base_url = "https://example.test/v1"
model = "gpt-6.3-astra"
"#,
    )
    .unwrap()
    .providers
    .remove("p")
    .unwrap();
    let (parser, _) = feed(
        p.protocol,
        &[json!({"type":"response.completed","response":{
            "id":"resp_test", "usage":{"input_tokens":123},
            "prompt_cache_diagnostics":{"type":"cache_miss","reason":"tools_changed"}
        }})],
    );
    assert_eq!(
        parser.usage().unwrap().cache_miss,
        Some(CacheMiss::ToolsChanged)
    );
    let mut cache = ResponseCache::new(true);
    cache.baseline = parser.response_id().map(str::to_owned);
    let specs = crate::tools::specs();
    let render = |p: &Provider, cache: &ResponseCache| {
        build_request_with_cache(
            p,
            None,
            &RequestContext {
                system: "stable",
                tools: &specs,
                history: &[],
                session_id: "test",
                max_output_tokens: 100,
            },
            cache,
        )
        .body
    };
    let a = render(&p, &cache);
    assert_eq!(
        a["prompt_cache_options"]["comparison_response_id"],
        "resp_test"
    );
    assert!(a.get("previous_response_id").is_none());
    let error = |code, text| ProviderError::from_status(code, text, None, None);
    assert!(!cache.rejected(&p, &a, &error(401, "bad allowed_tools")));
    assert!(!cache.rejected(&p, &a, &error(400, "invalid model")));
    assert!(cache.rejected(&p, &a, &error(400, "unknown prompt_cache_options")));
    let b = render(&p, &cache);
    assert!(b.get("prompt_cache_options").is_none());
    assert_eq!(b["tool_choice"]["type"], "allowed_tools");
    assert!(cache.rejected(&p, &b, &error(422, "unsupported allowed_tools")));
    let c = render(&p, &cache);
    assert!(c.get("tool_choice").is_none());
    assert!(
        c["tools"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["name"] != "ask_user" && t["name"] != "reparent_session")
    );
    assert!(!cache.rejected(&p, &c, &error(422, "unsupported allowed_tools")));
    p.extra_body
        .insert("prompt_cache_options".into(), json!({"ttl":"12h"}));
    let mut cache = ResponseCache::default();
    cache.baseline = Some("resp_test".into());
    let body = render(&p, &cache);
    assert_eq!(body["prompt_cache_options"], json!({"ttl":"12h"}));
    assert!(!cache.rejected(&p, &body, &error(400, "unknown prompt_cache_options")));
}

#[test]
fn responses_reuse_session_instructions_before_history() {
    use crate::message::UserKind;
    let mut provider = crate::config::Config::parse(
        r#"
[providers.p]
protocol = "openai-responses"
base_url = "https://example.test/v1"
model = "gpt-6.3-astra"
"#,
    )
    .unwrap()
    .providers
    .remove("p")
    .unwrap();
    let user = |s: &str| Entry::User {
        text: s.into(),
        kind: UserKind::Input,
        batch: 0,
        images: vec![],
    };
    let history = [user("one"), user("two")];
    let render = |p: &Provider, n: usize, system: &str| {
        build_request(
            p,
            None,
            &RequestContext {
                system,
                tools: &[],
                history: &history[..n],
                session_id: "test-session",
                max_output_tokens: 100,
            },
        )
        .body
    };
    for id in [
        "gpt-6.3-astra",
        "gpt-6.2-sol",
        "openai/gpt-6.2-astra-2026-11-17",
    ] {
        provider.select(id);
        let a = render(&provider, 1, "fixed");
        let b = render(&provider, 2, "fixed");
        assert!(a.get("instructions").is_none());
        assert_eq!(
            a["input"][0],
            json!({"type":"message","role":"developer","content":[{"type":"input_text","text":"fixed"}]})
        );
        assert_eq!(
            a["input"].as_array().unwrap(),
            &b["input"].as_array().unwrap()[..2]
        );
        assert_eq!(a["prompt_cache_key"], "test-session");
        assert_eq!(b["input"][2]["role"], "user");
        assert_eq!(render(&provider, 1, "")["input"][0]["role"], "user");
    }
    for id in ["gpt-6.1-sol", "gpt-6-astra", "other"] {
        provider.select(id);
        let a = render(&provider, 1, "fixed");
        assert_eq!(a["instructions"], "fixed");
        assert_eq!(a["input"][0]["role"], "user");
    }
    provider.select("gpt-6.3-astra");
    provider
        .extra_body
        .insert("instructions".into(), json!("override"));
    let a = render(&provider, 1, "fixed");
    assert_eq!(a["instructions"], "override");
    assert_eq!(a["input"][0]["role"], "user");
}
