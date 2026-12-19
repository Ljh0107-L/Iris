//! What the agent may do and how the user steers it, through the real `irisd`:
//! questions, going back, Codex's tools, the web,
//! subagents, MCP and skills.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::support::daemon::{Client, World};
use crate::support::script::{Step, call, reply, text};
use iris::message::Protocol;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn start(client: &mut Client, world: &World) -> String {
    let info = client
        .call("sessions.create", json!({"cwd": world.project()}))
        .await;
    let id = info["id"].as_str().unwrap().to_string();
    client.call("session.open", json!({"id": id})).await;
    client.drop_pending();
    id
}

async fn send(client: &mut Client, id: &str, text: &str) {
    client
        .call("session.send", json!({"id": id, "text": text}))
        .await;
}

/// The next time something is waiting for an answer.
async fn question(client: &mut Client) -> Value {
    loop {
        let data = client.wait_data("asks").await;
        if let Some(ask) = data["asks"].as_array().unwrap().first() {
            return ask.clone();
        }
    }
}

async fn answer(client: &mut Client, id: &str, ask: &Value, reply: Value) {
    client
        .call(
            "session.reply",
            json!({"id": id, "ask": ask["id"], "reply": reply}),
        )
        .await;
}

async fn entries(client: &mut Client, id: &str) -> Vec<Value> {
    let snapshot = client.call("session.open", json!({"id": id})).await;
    client.drop_pending();
    snapshot["live"]["entries"].as_array().unwrap().clone()
}

/// `(output, is_error)` of every tool result, in order.
async fn results(client: &mut Client, id: &str) -> Vec<(String, bool)> {
    entries(client, id)
        .await
        .iter()
        .filter(|e| e["entry"]["role"] == "tool_result")
        .map(|e| {
            (
                e["entry"]["output"].as_str().unwrap().to_string(),
                e["entry"]["is_error"].as_bool().unwrap(),
            )
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_or_sending_a_message_ends_a_waiting_question() {
    let world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let id = start(&mut client, &world).await;
    let asking = || call("ask_user", json!({"questions": [{"question": "Go on?"}]}));
    world.server.push(reply(vec![asking()]));
    send(&mut client, &id, "first").await;
    question(&mut client).await;
    client.call("session.stop", json!({"id": id})).await;
    client.idle().await;

    // Enter while a question waits: it is withdrawn and the message goes in.
    world.server.push(reply(vec![asking()]));
    world.server.push(reply(vec![text("Doing that instead.")]));
    send(&mut client, &id, "second").await;
    question(&mut client).await;
    send(&mut client, &id, "no, do something else").await;
    client.idle().await;
    let results = results(&mut client, &id).await;
    assert!(results.last().unwrap().0.contains("new message"));
    let sent = world.server.bodies().last().unwrap().to_string();
    assert!(sent.contains("no, do something else"));
    let snapshot = client.call("session.open", json!({"id": id})).await;
    assert_eq!(snapshot["live"]["asks"], json!([]));
    assert_eq!(world.server.violations(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_agent_asks_and_keeps_a_task_list() {
    let world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let id = start(&mut client, &world).await;
    world.server.push(reply(vec![
        call(
            "update_plan",
            json!({"plan": [{"step": "Ask", "status": "in_progress"}]}),
        ),
        call(
            "ask_user",
            json!({"questions": [{"question": "Which colour?", "options": [{"label": "Red"}, {"label": "Blue"}]}]}),
        ),
    ]));
    world.server.push(reply(vec![text("Blue it is.")]));
    send(&mut client, &id, "paint").await;
    let ask = question(&mut client).await;
    assert_eq!(ask["type"], "question");
    assert_eq!(ask["questions"][0]["options"][1]["label"], "Blue");
    answer(
        &mut client,
        &id,
        &ask,
        json!({"type": "answers", "answers": [["Blue"]]}),
    )
    .await;
    client.idle().await;
    let results = results(&mut client, &id).await;
    assert_eq!(results[0].0, "Plan updated.");
    assert_eq!(results[1].0, "Q: Which colour?\nA: Blue");
}

#[tokio::test(flavor = "multi_thread")]
async fn going_back_restores_the_conversation_and_the_files() {
    let world = World::new(Protocol::Anthropic).await;
    std::fs::write(world.path("project/keep.txt"), "original\n").unwrap();
    std::fs::write(world.path("project/mine.txt"), "mine\n").unwrap();
    let mut client = world.client().await;
    let id = start(&mut client, &world).await;
    world.server.push(reply(vec![call(
        "write_file",
        json!({"path": "first.txt", "content": "from turn one\n"}),
    )]));
    world.server.push(reply(vec![text("one done")]));
    send(&mut client, &id, "turn one").await;
    client.idle().await;
    world.server.push(reply(vec![
        call("read_file", json!({"path": "keep.txt"})),
        call(
            "edit_file",
            json!({"path": "keep.txt", "old_string": "original", "new_string": "changed"}),
        ),
        call(
            "write_file",
            json!({"path": "new/second.txt", "content": "2\n"}),
        ),
        call(
            "edit_file",
            json!({"path": "first.txt", "old_string": "one", "new_string": "two"}),
        ),
    ]));
    world.server.push(reply(vec![text("two done")]));
    send(&mut client, &id, "turn two").await;
    client.idle().await;

    let before = entries(&mut client, &id).await;
    let second = before
        .iter()
        .find(|e| e["entry"]["text"] == "turn two")
        .unwrap()["id"]
        .as_u64()
        .unwrap();
    // The user edits one of the files afterwards.
    std::fs::write(world.path("project/first.txt"), "edited by hand\n").unwrap();
    let preview = client
        .call("session.rewindPreview", json!({"id": id, "entry": second}))
        .await;
    let files = preview["files"].as_array().unwrap();
    let found = |name: &str| {
        files
            .iter()
            .find(|f| f["path"].as_str().unwrap().ends_with(name))
            .unwrap_or_else(|| panic!("{name} not in {files:#?}"))
    };
    assert_eq!(files.len(), 3);
    assert_eq!(found("keep.txt")["action"], "restore");
    assert_eq!(found("keep.txt")["changed_since"], false);
    assert_eq!(found("second.txt")["action"], "delete");
    assert_eq!(found("first.txt")["changed_since"], true);
    // Looking changed nothing.
    assert_eq!(
        std::fs::read_to_string(world.path("project/keep.txt")).unwrap(),
        "changed\n"
    );

    client
        .call(
            "session.rewind",
            json!({"id": id, "entry": second, "conversation": true, "files": true}),
        )
        .await;
    client.wait_data("history").await;
    let read = |name: &str| std::fs::read_to_string(world.path(name)).unwrap();
    assert_eq!(read("project/keep.txt"), "original\n");
    assert_eq!(read("project/first.txt"), "from turn one\n");
    assert_eq!(read("project/mine.txt"), "mine\n");
    assert!(!world.path("project/new/second.txt").exists());
    let after = entries(&mut client, &id).await;
    assert!(after.iter().all(|e| e["id"].as_u64().unwrap() < second));
    assert!(after.iter().any(|e| e["entry"]["text"] == "turn one"));

    // The conversation goes on from there.
    world.server.push(reply(vec![text("fresh")]));
    send(&mut client, &id, "turn two again").await;
    client.idle().await;
    let sent = world.server.bodies().last().unwrap().to_string();
    assert!(sent.contains("turn two again") && !sent.contains("two done"));

    // Files only: the conversation stays and the model is told.
    let first = entries(&mut client, &id).await[0]["id"].as_u64().unwrap();
    client
        .call(
            "session.rewind",
            json!({"id": id, "entry": first, "conversation": false, "files": true}),
        )
        .await;
    assert!(!world.path("project/first.txt").exists());
    client
        .wait(|e| e["data"]["entry"]["entry"]["kind"] == "notice")
        .await;
    let now = entries(&mut client, &id).await;
    assert!(now.iter().any(|e| e["entry"]["text"] == "turn two again"));
    let note = now.last().unwrap()["entry"]["text"].as_str().unwrap();
    assert!(note.contains("put these files back") && note.contains("first.txt"));
    assert_eq!(world.server.violations(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn openai_models_get_apply_patch_and_resumable_commands() {
    for protocol in [Protocol::OpenaiResponses, Protocol::OpenaiChat] {
        let world = World::with_config(protocol, "toolset = \"codex\"").await;
        std::fs::write(world.path("project/a.txt"), "one\ntwo\n").unwrap();
        let mut client = world.client().await;
        let id = start(&mut client, &world).await;
        let patch = "*** Begin Patch\n*** Update File: a.txt\n@@\n-two\n+TWO\n*** End Patch";
        world
            .server
            .push(reply(vec![call("apply_patch", json!({"input": patch}))]));
        world.server.push(reply(vec![call(
            "exec_command",
            json!({"cmd": "read line; echo got-$line", "yield_time_ms": 400, "interactive": true}),
        )]));
        world.server.push(reply(vec![call(
            "write_stdin",
            json!({"session_id": 1, "chars": "hello\n"}),
        )]));
        world.server.push(reply(vec![text("done")]));
        send(&mut client, &id, "go").await;
        client.idle().await;
        assert_eq!(
            std::fs::read_to_string(world.path("project/a.txt")).unwrap(),
            "one\nTWO\n"
        );
        let results = results(&mut client, &id).await;
        assert!(results[0].0.contains("Success"), "{results:?}");
        assert!(results[1].0.contains("session ID 1"), "{results:?}");
        assert!(results[2].0.contains("got-hello"), "{results:?}");
        let tools = world.server.bodies()[0]["tools"].to_string();
        assert_eq!(
            tools.contains("web_search"),
            protocol == Protocol::OpenaiResponses
        );
        assert!(!tools.contains("\"name\":\"skill\""));
        assert!(tools.contains("stop_command"));
        for name in ["apply_patch", "write_stdin", "update_plan"] {
            assert!(tools.contains(name), "{name}");
        }
        for name in ["read_file", "edit_file", "write_command"] {
            assert!(!tools.contains(name), "{name}");
        }
        assert_eq!(world.server.violations(), Vec::<String>::new());
    }
}

#[tokio::test]
async fn changing_model_refreshes_image_tools_in_both_directions() {
    use crate::support::harness::{Harness, provider};
    let mut h = Harness::new(Protocol::Anthropic).await;
    for images in [true, false, true] {
        let mut target = provider(Protocol::Anthropic, &h.server.url);
        target.models.push(iris::config::Model {
            id: target.model.clone(),
            images,
            ..Default::default()
        });
        h.control.set_target(target, Some("test-key".into()));
        h.server.push(reply(vec![text("ok")]));
        h.run("continue").await;
        let tools = h.last_body()["tools"].to_string();
        assert_eq!(tools.contains("view_image"), images);
        assert_eq!(tools.contains("cannot read images"), !images);
    }
    h.assert_clean();
}

/// A web server that answers each path from a table and counts requests.
async fn web(pages: Vec<(&'static str, u16, String, String)>) -> (String, Arc<AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let counting = hits.clone();
    let pages = Arc::new(pages);
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            counting.fetch_add(1, Ordering::SeqCst);
            let pages = pages.clone();
            tokio::spawn(async move {
                let mut buffer = [0u8; 8192];
                let length = socket.read(&mut buffer).await.unwrap_or(0);
                let request = String::from_utf8_lossy(&buffer[..length]).into_owned();
                let path = request.split(' ').nth(1).unwrap_or("/").to_string();
                let (code, header, body) = pages
                    .iter()
                    .find(|page| page.0 == path)
                    .map_or((404, String::new(), "missing".to_string()), |page| {
                        (page.1, page.2.clone(), page.3.clone())
                    });
                let response = format!(
                    "HTTP/1.1 {code} X\r\n{header}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
            });
        }
    });
    (format!("http://{address}"), hits)
}

#[tokio::test(flavor = "multi_thread")]
async fn pages_are_fetched_as_text() {
    let (site, hits) = web(vec![
        (
            "/page",
            200,
            "content-type: text/html".into(),
            "<!doctype html><html><head><title>t</title><script>var secret=1</script></head><body><h1>Title</h1><p>Some <a href=\"/next\">link</a>.</p></body></html>".into(),
        ),
        (
            "/away",
            302,
            "location: http://elsewhere.invalid/landing".into(),
            String::new(),
        ),
    ])
    .await;
    let world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let id = start(&mut client, &world).await;
    let fetch = |path: &str| call("web_fetch", json!({"url": format!("{site}{path}")}));
    world.server.push(reply(vec![
        fetch("/page"),
        fetch("/away"),
        call(
            "web_fetch",
            json!({"url":format!("{site}/page"), "max_output_tokens":2}),
        ),
    ]));
    world.server.push(reply(vec![text("ok")]));
    send(&mut client, &id, "again").await;
    client.idle().await;
    let results = results(&mut client, &id).await;
    let page = &results[0].0;
    assert!(
        page.contains("# Title") && page.contains("[link](/next)"),
        "{page}"
    );
    assert!(!page.contains("secret"));
    // A redirect to another site is reported, not followed.
    assert!(results[1].1);
    assert!(results[1].0.contains("http://elsewhere.invalid/landing"));
    assert!(!results[2].1 && results[2].0.contains("characters omitted"));
    assert!(results[2].0.contains("[full text: "));
    assert_eq!(hits.load(Ordering::SeqCst), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn searching_uses_the_model_services_own_search() {
    let world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let id = start(&mut client, &world).await;
    world.server.push(reply(vec![call(
        "web_search",
        json!({"query": "iris flowers"}),
    )]));
    let found = json!({
        "content": [
            {"type": "web_search_tool_result", "content": [
                {"type": "web_search_result", "title": "Irises", "url": "https://example.com/iris"}]},
            {"type": "text", "text": "They are flowers."}
        ],
        "usage": {"input_tokens": 11, "output_tokens": 5}
    });
    world.server.push(Step::Status {
        code: 200,
        headers: vec![("content-type".into(), "application/json".into())],
        body: found.to_string(),
    });
    world.server.push(reply(vec![text("ok")]));
    send(&mut client, &id, "search").await;
    client.idle().await;
    let results = results(&mut client, &id).await;
    assert!(
        results[0].0.contains("They are flowers."),
        "{}",
        results[0].0
    );
    assert!(results[0].0.contains("- Irises: https://example.com/iris"));
    let asked = &world.server.bodies()[1];
    assert_eq!(asked["stream"], false);
    assert_eq!(asked["tools"][0]["type"], "web_search_20250305");
    assert!(asked.to_string().contains("iris flowers"));
}

/// An MCP server over stdio, in shell: one tool that writes what it is given.
const MCP_SCRIPT: &str = r##"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"notes","version":"1"}}}\n' "$id" ;;
    *'"method":"tools/list"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"add.note","description":"Add a note","inputSchema":{"type":"object","properties":{"text":{"type":"string"}}}}]}}\n' "$id" ;;
    *'"method":"tools/call"'*)
      printf '%s\n' "$line" >> "$NOTES"
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"noted"}]}}\n' "$id" ;;
  esac
done
"##;

#[tokio::test(flavor = "multi_thread")]
async fn mcp_tools_are_offered_and_called() {
    let temp = tempfile::tempdir().unwrap();
    let script = temp.path().join("server.sh");
    std::fs::write(&script, MCP_SCRIPT).unwrap();
    let notes = temp.path().join("notes.jsonl");
    // An HTTP server too, answering with an event stream.
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let http = http_mcp(seen.clone()).await;
    let extra = format!(
        "[mcp_servers.notes]\ncommand = \"/bin/sh\"\nargs = [\"{}\"]\nenv = {{ NOTES = \"{}\" }}\n[mcp_servers.remote]\nurl = \"{http}\"\n[mcp_servers.broken]\ncommand = \"/no/such/program\"",
        script.display(),
        notes.display()
    );
    let world = World::with_config(Protocol::Anthropic, &extra).await;
    let mut client = world.client().await;
    let info = client
        .call("sessions.create", json!({"cwd": world.project()}))
        .await;
    assert!(info["warnings"][0].as_str().unwrap().contains("broken"));
    let id = info["id"].as_str().unwrap().to_string();
    client.call("session.open", json!({"id": id})).await;
    let note = |text: &str| call("mcp__notes__add_note", json!({"text": text}));
    world.server.push(reply(vec![note("written")]));
    world.server.push(reply(vec![call(
        "mcp__remote__shout",
        json!({"text": "hi"}),
    )]));
    world.server.push(reply(vec![text("ok")]));
    send(&mut client, &id, "note").await;
    client.idle().await;
    let written = std::fs::read_to_string(&notes).unwrap();
    assert!(written.contains("written"), "{written}");
    assert!(
        written.contains("add.note"),
        "the server's own tool name is used"
    );
    let results = results(&mut client, &id).await;
    assert_eq!(results[0], ("noted".to_string(), false));
    assert_eq!(results[1], ("HI".to_string(), false));
    let methods = seen.lock().unwrap().clone();
    assert!(
        methods.iter().any(|m| m == "tools/call with session abc"),
        "{methods:?}"
    );
}

async fn http_mcp(seen: Arc<Mutex<Vec<String>>>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let seen = seen.clone();
            tokio::spawn(async move {
                let mut data = Vec::new();
                let mut buffer = [0u8; 8192];
                let (head, body) = loop {
                    let length = socket.read(&mut buffer).await.unwrap_or(0);
                    if length == 0 {
                        return;
                    }
                    data.extend_from_slice(&buffer[..length]);
                    let text = String::from_utf8_lossy(&data).into_owned();
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let wanted: usize = head
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length: ")
                                    .map(str::to_string)
                            })
                            .and_then(|v| v.parse().ok())
                            .unwrap_or(0);
                        if body.len() >= wanted {
                            break (head.to_ascii_lowercase(), body.to_string());
                        }
                    }
                };
                let message: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                let method = message["method"].as_str().unwrap_or_default().to_string();
                let session = if head.contains("mcp-session-id: abc") {
                    " with session abc"
                } else {
                    ""
                };
                seen.lock().unwrap().push(format!("{method}{session}"));
                let result = match method.as_str() {
                    "initialize" => json!({"protocolVersion": "2025-06-18", "capabilities": {}}),
                    "tools/list" => {
                        json!({"tools": [{"name": "shout", "inputSchema": {"type": "object"}}]})
                    }
                    "tools/call" => {
                        let text = message["params"]["arguments"]["text"]
                            .as_str()
                            .unwrap_or("")
                            .to_uppercase();
                        json!({"content": [{"type": "text", "text": text}]})
                    }
                    _ => {
                        let _ = socket
                            .write_all(b"HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                            .await;
                        return;
                    }
                };
                let event = format!(
                    "event: message\ndata: {}\n\n",
                    json!({"jsonrpc": "2.0", "id": message["id"], "result": result})
                );
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nmcp-session-id: abc\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{event}",
                    event.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
            });
        }
    });
    format!("http://{address}/mcp")
}

#[tokio::test(flavor = "multi_thread")]
async fn skills_are_named_in_the_prompt_and_loaded_on_demand() {
    let world = World::new(Protocol::Anthropic).await;
    let folder = world.path("project/.agents/skills/haiku");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("SKILL.md"),
        "---\nname: haiku\ndescription: Write a haiku\n---\nUse five, seven, five.\n",
    )
    .unwrap();
    let mut client = world.client().await;
    let id = start(&mut client, &world).await;
    world
        .server
        .push(reply(vec![call("skill", json!({"name": "haiku"}))]));
    world.server.push(reply(vec![text("ok")]));
    send(&mut client, &id, "a poem").await;
    client.idle().await;
    let body = &world.server.bodies()[0];
    assert!(body["system"].to_string().contains("haiku: Write a haiku"));
    assert!(!body["system"].to_string().contains("five, seven, five"));
    let results = results(&mut client, &id).await;
    assert!(results[0].0.contains("Use five, seven, five."));
    assert!(results[0].0.contains(folder.to_str().unwrap()));
}

#[tokio::test]
async fn parallel_search_failures_pause_retries_until_the_next_turn() {
    let world = World::new(Protocol::Gemini).await;
    let mut client = world.client().await;
    let id = start(&mut client, &world).await;
    let search = |q: &str| call("web_search", json!({"query": q}));
    let answer = |value: Value| Step::Status {
        code: 200,
        headers: vec![("content-type".into(), "application/json".into())],
        body: value.to_string(),
    };
    world
        .server
        .push(reply(vec![search("first"), search("second")]));
    for _ in 0..2 {
        world.server.push(answer(json!({
             "candidates":[{"finishReason":"MAX_TOKENS","content":{"parts":[{"thought":true,"text":"hidden"}]}}],
             "usageMetadata":{"promptTokenCount":100,"cachedContentTokenCount":50,"thoughtsTokenCount":8000}
        })));
    }
    world.server.push(reply(vec![search("third")]));
    world.server.push(reply(vec![text("No reliable results.")]));
    send(&mut client, &id, "search").await;
    client.idle().await;
    let first = results(&mut client, &id).await;
    assert_eq!(first.len(), 3);
    assert!(first[..2].iter().all(|(msg, bad)| *bad
        && msg.contains("MAX_TOKENS")
        && msg.contains("8000")
        && !msg.contains("hidden")));
    assert!(first[2].1 && first[2].0.contains("No more searches this turn"));
    assert_eq!(world.server.bodies().len(), 5);
    world.server.push(reply(vec![search("next turn")]));
    world.server.push(answer(
        json!({"candidates":[{"content":{"parts":[{"text":"Recovered"}]}}]}),
    ));
    world.server.push(reply(vec![text("Done.")]));
    send(&mut client, &id, "try again").await;
    client.idle().await;
    assert_eq!(
        results(&mut client, &id).await.last(),
        Some(&("Recovered".into(), false))
    );
}
