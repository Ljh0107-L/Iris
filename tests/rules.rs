//! The fake server's checks must catch violations, or passing them would
//! prove nothing.

mod support;

use std::collections::HashMap;

use iris::message::Protocol;
use serde_json::{Value, json};
use support::rules::{Ledger, Record, check};
use support::script::Issued;

fn headers() -> HashMap<String, String> {
    HashMap::from([("anthropic-version".into(), "2026-10-21".into())])
}

fn rejected(protocol: Protocol, body: Value, ledger: &Ledger, reason: &str) {
    let result = check(protocol, &headers(), &body, ledger);
    let error = result.expect_err(&format!("accepted a request that should fail: {reason}"));
    assert!(
        error.contains(reason),
        "wrong reason: {error} (expected {reason})"
    );
}

fn accepted(protocol: Protocol, body: &Value, ledger: &Ledger) {
    check(protocol, &headers(), body, ledger).expect("a valid request was rejected");
}

#[test]
fn anthropic_pairing_and_prefix() {
    let user = json!({"role": "user", "content": [{"type": "text", "text": "hi"}]});
    let thought = json!({"type": "thinking", "thinking": "t", "signature": "s1"});
    let call = json!({"type": "tool_use", "id": "a", "name": "x", "input": {}});
    let result = json!({"type": "tool_result", "tool_use_id": "a", "content": "ok"});
    let body = |messages: Value| json!({"system": "S", "tools": [], "max_tokens": 1, "messages": messages});
    let ledger: Ledger = HashMap::from([(
        "s1".to_string(),
        Record {
            issued: Issued {
                key: "s1".into(),
                block: thought.clone(),
                before: vec![],
            },
            request: body(json!([user])),
        },
    )]);
    let good = body(json!([
        user,
        {"role": "assistant", "content": [thought, call]},
        {"role": "user", "content": [result, {"type": "text", "text": "more"}]},
    ]));
    accepted(Protocol::Anthropic, &good, &ledger);

    let mut system = good.clone();
    system["system"] = json!("changed");
    rejected(Protocol::Anthropic, system, &ledger, "system changed");

    let mut earlier = good.clone();
    earlier["messages"][0]["content"][0]["text"] = json!("edited");
    rejected(
        Protocol::Anthropic,
        earlier,
        &ledger,
        "earlier message changed",
    );

    let mut modified = good.clone();
    modified["messages"][1]["content"][0]["thinking"] = json!("edited");
    rejected(Protocol::Anthropic, modified, &ledger, "was modified");

    let mut order = good.clone();
    order["messages"][2]["content"] = json!([{"type": "text", "text": "first"}, result]);
    rejected(
        Protocol::Anthropic,
        order,
        &ledger,
        "tool_result after other content",
    );

    let missing = body(json!([
        user,
        {"role": "assistant", "content": [call]},
        {"role": "user", "content": [{"type": "text", "text": "no result"}]},
    ]));
    rejected(Protocol::Anthropic, missing, &ledger, "without tool_result");

    let prefill =
        body(json!([user, {"role": "assistant", "content": [{"type": "text", "text": "x"}]}]));
    rejected(Protocol::Anthropic, prefill, &ledger, "prefill");
}

#[test]
fn responses_pairing_and_reasoning() {
    let user = json!({"type": "message", "role": "user", "content": []});
    let reasoning = json!({"type": "reasoning", "id": "r1", "encrypted_content": "e"});
    let call = json!({"type": "function_call", "call_id": "c", "name": "x", "arguments": "{}"});
    let output = json!({"type": "function_call_output", "call_id": "c", "output": "ok"});
    let body =
        |input: Value| json!({"instructions": "S", "tools": [], "store": false, "input": input});
    let ledger: Ledger = HashMap::from([(
        "r1".to_string(),
        Record {
            issued: Issued {
                key: "r1".into(),
                block: reasoning.clone(),
                before: vec![],
            },
            request: body(json!([user])),
        },
    )]);
    accepted(
        Protocol::OpenaiResponses,
        &body(json!([user, reasoning, call, output])),
        &ledger,
    );
    rejected(
        Protocol::OpenaiResponses,
        body(json!([user, reasoning, user])),
        &ledger,
        "without what followed it",
    );
    rejected(
        Protocol::OpenaiResponses,
        body(json!([user, call, user])),
        &ledger,
        "without output",
    );
    rejected(
        Protocol::OpenaiResponses,
        body(json!([user, output])),
        &ledger,
        "without function_call",
    );
    rejected(
        Protocol::OpenaiResponses,
        body(json!([user, user, reasoning, call, output])),
        &ledger,
        "prefix changed",
    );
}

#[test]
fn chat_pairing() {
    let system = json!({"role": "system", "content": "S"});
    let user = json!({"role": "user", "content": "u"});
    let calls = json!({"role": "assistant", "content": null,
        "tool_calls": [{"id": "c", "function": {"name": "x", "arguments": "{}"}}]});
    let tool = json!({"role": "tool", "tool_call_id": "c", "content": "ok"});
    let body = |messages: Value| json!({"messages": messages});
    accepted(
        Protocol::OpenaiChat,
        &body(json!([system, user, calls, tool, user])),
        &HashMap::new(),
    );
    for (messages, reason) in [
        (json!([system, user, calls, user, tool]), "not answered"),
        (json!([system, user, calls]), "not answered"),
        (json!([system, user, tool]), "without a call"),
        (
            json!([system, user, {"role": "assistant", "content": null}, user]),
            "empty assistant",
        ),
    ] {
        rejected(
            Protocol::OpenaiChat,
            body(messages),
            &HashMap::new(),
            reason,
        );
    }
}

#[test]
fn gemini_order_and_signatures() {
    let user = json!({"role": "user", "parts": [{"text": "u"}]});
    let first = json!({"functionCall": {"name": "a", "args": {}}, "thoughtSignature": "g1"});
    let second = json!({"functionCall": {"name": "b", "args": {}}});
    let response =
        |name: &str| json!({"functionResponse": {"name": name, "response": {"output": ""}}});
    let ledger: Ledger = HashMap::from([(
        "g1".to_string(),
        Record {
            issued: Issued {
                key: "g1".into(),
                block: first.clone(),
                before: vec![],
            },
            request: Value::Null,
        },
    )]);
    let body = |contents: Value| json!({"contents": contents});
    let model = json!({"role": "model", "parts": [first, second]});
    accepted(
        Protocol::Gemini,
        &body(
            json!([user, model, {"role": "user", "parts": [response("a"), response("b"), {"text": "x"}]}]),
        ),
        &ledger,
    );
    rejected(
        Protocol::Gemini,
        body(json!([user, model, {"role": "user", "parts": [response("b"), response("a")]}])),
        &ledger,
        "out of order",
    );
    rejected(
        Protocol::Gemini,
        body(json!([user, model, user])),
        &ledger,
        "responses",
    );
    let unsigned = json!({"role": "model", "parts": [{"functionCall": {"name": "a", "args": {}}}]});
    rejected(
        Protocol::Gemini,
        body(json!([user, unsigned, {"role": "user", "parts": [response("a")]}])),
        &ledger,
        "missing a thought_signature",
    );
    let mut merged = model.clone();
    merged["parts"][0]["functionCall"]["args"] = json!({"edited": true});
    rejected(
        Protocol::Gemini,
        body(json!([user, merged, {"role": "user", "parts": [response("a"), response("b")]}])),
        &ledger,
        "modified",
    );
}
