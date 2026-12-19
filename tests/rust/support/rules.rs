//! The documented rules a request must satisfy. Each check returns the first
//! violation. The rules come from each service's public documentation. Where
//! the documents are silent, the checks take the stricter reading.

use std::collections::HashMap;

use iris::message::Protocol;
use iris::provider::DUMMY_SIGNATURE;
use serde_json::Value;

use super::script::Issued;

/// An issued block and the request that produced it.
#[derive(Debug, Clone)]
pub struct Record {
    pub issued: Issued,
    pub request: Value,
}

pub type Ledger = HashMap<String, Record>;

macro_rules! ensure {
    ($condition:expr, $($message:tt)*) => {
        if !$condition {
            return Err(format!($($message)*));
        }
    };
}

fn list<'a>(value: &'a Value, what: &str) -> Result<&'a Vec<Value>, String> {
    value
        .as_array()
        .ok_or_else(|| format!("{what} is not a list"))
}

fn text_of(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

pub fn check(
    protocol: Protocol,
    headers: &HashMap<String, String>,
    body: &Value,
    ledger: &Ledger,
) -> Result<(), String> {
    check_after(protocol, headers, body, ledger, false)
}

/// `paused` is true right after a `pause_turn`, the one case where a request
/// ends with the assistant's message.
pub fn check_after(
    protocol: Protocol,
    headers: &HashMap<String, String>,
    body: &Value,
    ledger: &Ledger,
    paused: bool,
) -> Result<(), String> {
    match protocol {
        Protocol::Anthropic => anthropic(headers, body, ledger, paused),
        Protocol::OpenaiResponses => responses(body, ledger),
        Protocol::OpenaiChat => chat(body),
        Protocol::Gemini => gemini(body, ledger),
    }
}

fn anthropic(
    headers: &HashMap<String, String>,
    body: &Value,
    ledger: &Ledger,
    paused: bool,
) -> Result<(), String> {
    ensure!(
        headers.get("anthropic-version").map(String::as_str) == Some("2026-10-21"),
        "missing anthropic-version"
    );
    for removed in ["temperature", "top_p", "top_k"] {
        ensure!(body.get(removed).is_none(), "{removed} was removed");
    }
    ensure!(body["max_tokens"].as_u64().is_some(), "missing max_tokens");
    let messages = list(&body["messages"], "messages")?;
    ensure!(!messages.is_empty(), "no messages");
    ensure!(
        messages[0]["role"] == "user",
        "first message is not from the user"
    );
    ensure!(
        messages
            .last()
            .is_some_and(|m| m["role"] == if paused { "assistant" } else { "user" }),
        "prefill is not supported: the last message must be from the user"
    );
    let mut open: Vec<String> = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        let content = list(&message["content"], "content")?;
        ensure!(!content.is_empty(), "message {index} is empty");
        for block in content {
            if block["type"] == "text" {
                ensure!(!text_of(&block["text"]).is_empty(), "empty text block");
            }
        }
        match message["role"].as_str() {
            Some("assistant") => {
                ensure!(open.is_empty(), "tool_use without tool_result: {open:?}");
                for (position, block) in content.iter().enumerate() {
                    match block["type"].as_str() {
                        Some("tool_use") => {
                            ensure!(block["input"].is_object(), "tool input is not an object");
                            open.push(text_of(&block["id"]).to_string());
                        }
                        Some("thinking") => {
                            let signature = text_of(&block["signature"]);
                            ensure!(!signature.is_empty(), "thinking without a signature");
                            let record = ledger
                                .get(signature)
                                .ok_or("thinking block this server never issued")?;
                            ensure!(
                                *block == record.issued.block,
                                "thinking block was modified: {block}"
                            );
                            // The documented prefix check.
                            ensure!(
                                body["system"] == record.request["system"],
                                "prefix check: system changed"
                            );
                            ensure!(
                                body["tools"] == record.request["tools"],
                                "prefix check: tools changed"
                            );
                            let before = list(&record.request["messages"], "issued messages")?;
                            ensure!(
                                messages[..index] == before[..],
                                "prefix check: an earlier message changed"
                            );
                            ensure!(
                                content[..position] == record.issued.before[..],
                                "prefix check: content before the block changed"
                            );
                        }
                        _ => {}
                    }
                }
            }
            Some("user") => {
                let results = content
                    .iter()
                    .take_while(|block| block["type"] == "tool_result")
                    .count();
                ensure!(
                    content[results..]
                        .iter()
                        .all(|b| b["type"] != "tool_result"),
                    "tool_result after other content"
                );
                for block in &content[..results] {
                    let id = text_of(&block["tool_use_id"]);
                    let found = open.iter().position(|call| call == id);
                    ensure!(found.is_some(), "tool_result without tool_use: {id}");
                    open.remove(found.unwrap_or_default());
                }
                ensure!(
                    open.is_empty(),
                    "tool_use ids were found without tool_result blocks immediately after: {open:?}"
                );
            }
            other => return Err(format!("unexpected role {other:?}")),
        }
    }
    Ok(())
}

fn responses(body: &Value, ledger: &Ledger) -> Result<(), String> {
    ensure!(body["store"] == false, "store must be false");
    let input = list(&body["input"], "input")?;
    let mut open: Vec<String> = Vec::new();
    for (index, item) in input.iter().enumerate() {
        match item["type"].as_str() {
            Some("message") => {
                if item["role"] == "user" {
                    ensure!(open.is_empty(), "function_call without output: {open:?}");
                }
                ensure!(item["content"].is_array(), "message without content");
            }
            Some("reasoning") => {
                let record = ledger
                    .get(text_of(&item["id"]))
                    .ok_or("reasoning item this server never issued")?;
                ensure!(*item == record.issued.block, "reasoning item was modified");
                let next = input.get(index + 1);
                ensure!(
                    next.is_some_and(|n| n["type"] == "function_call"
                        || n["role"] == "assistant"
                        || n["type"] == "reasoning"),
                    "reasoning item without what followed it"
                );
                ensure!(
                    body["instructions"] == record.request["instructions"]
                        && body["tools"] == record.request["tools"],
                    "prefix changed: instructions or tools"
                );
                let before = list(&record.request["input"], "issued input")?;
                let mut expected = before.clone();
                expected.extend(record.issued.before.iter().cloned());
                ensure!(
                    input[..index] == expected[..],
                    "prefix changed before reasoning"
                );
            }
            Some("function_call") => open.push(text_of(&item["call_id"]).to_string()),
            Some("configuration_update") => {
                ensure!(open.is_empty(), "update splits a tool batch");
                ensure!(
                    item["reasoning"]["effort"].is_string(),
                    "update without effort"
                );
            }
            Some("function_call_output") => {
                let id = text_of(&item["call_id"]);
                let found = open.iter().position(|call| call == id);
                ensure!(found.is_some(), "output without function_call: {id}");
                open.remove(found.unwrap_or_default());
            }
            other => return Err(format!("unexpected item type {other:?}")),
        }
    }
    ensure!(open.is_empty(), "function_call without output: {open:?}");
    Ok(())
}

fn chat(body: &Value) -> Result<(), String> {
    let messages = list(&body["messages"], "messages")?;
    ensure!(
        messages.first().is_some_and(|m| m["role"] == "system"),
        "no system message"
    );
    let mut open: Vec<String> = Vec::new();
    for message in &messages[1..] {
        let role = text_of(&message["role"]);
        if role == "tool" {
            let id = text_of(&message["tool_call_id"]);
            let found = open.iter().position(|call| call == id);
            ensure!(found.is_some(), "tool message without a call: {id}");
            open.remove(found.unwrap_or_default());
            continue;
        }
        ensure!(open.is_empty(), "tool_calls not answered: {open:?}");
        match role {
            "user" => ensure!(
                message["content"].is_string()
                    || message["content"].as_array().is_some_and(|c| !c.is_empty()),
                "user without content"
            ),
            "assistant" => {
                let calls = message["tool_calls"].as_array();
                ensure!(
                    message["content"].is_string() || calls.is_some_and(|c| !c.is_empty()),
                    "empty assistant message"
                );
                for call in calls.into_iter().flatten() {
                    let arguments = text_of(&call["function"]["arguments"]);
                    ensure!(
                        serde_json::from_str::<Value>(arguments).is_ok(),
                        "arguments are not JSON"
                    );
                    open.push(text_of(&call["id"]).to_string());
                }
            }
            other => return Err(format!("unexpected role {other}")),
        }
    }
    ensure!(open.is_empty(), "tool_calls not answered: {open:?}");
    Ok(())
}

fn gemini(body: &Value, ledger: &Ledger) -> Result<(), String> {
    let contents = list(&body["contents"], "contents")?;
    ensure!(!contents.is_empty(), "no contents");
    ensure!(
        contents.last().is_some_and(|c| c["role"] == "user"),
        "the last content must be from the user"
    );
    let mut open: Vec<Value> = Vec::new();
    for content in contents {
        let parts = list(&content["parts"], "parts")?;
        ensure!(!parts.is_empty(), "empty content");
        match content["role"].as_str() {
            Some("model") => {
                ensure!(open.is_empty(), "functionCall without functionResponse");
                let mut first_call = true;
                for part in parts {
                    let signature = part["thoughtSignature"].as_str();
                    if let Some(signature) = signature
                        && signature != DUMMY_SIGNATURE
                    {
                        let record = ledger
                            .get(signature)
                            .ok_or("signature this server never issued")?;
                        ensure!(
                            *part == record.issued.block,
                            "a signed part was merged, split or modified: {part}"
                        );
                    }
                    if let Some(call) = part.get("functionCall") {
                        if std::mem::take(&mut first_call) {
                            ensure!(
                                signature.is_some(),
                                "function call is missing a thought_signature"
                            );
                        }
                        open.push(call.clone());
                    }
                }
            }
            Some("user") => {
                let responses = parts
                    .iter()
                    .take_while(|p| p.get("functionResponse").is_some())
                    .count();
                ensure!(
                    parts[responses..]
                        .iter()
                        .all(|p| p.get("functionResponse").is_none()),
                    "functionResponse after other parts"
                );
                ensure!(
                    responses == open.len(),
                    "{} calls but {responses} responses",
                    open.len()
                );
                for (call, part) in open.drain(..).zip(parts) {
                    let response = &part["functionResponse"];
                    ensure!(response["name"] == call["name"], "responses out of order");
                    ensure!(response.get("id") == call.get("id"), "response id differs");
                    ensure!(
                        response["response"].is_object(),
                        "response is not an object"
                    );
                }
            }
            other => return Err(format!("unexpected role {other:?}")),
        }
    }
    ensure!(open.is_empty(), "functionCall without functionResponse");
    Ok(())
}
