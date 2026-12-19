//! Everyday session management through `irisd`.

use crate::support::daemon::{CHILD, Client, World, spawn_child};
use crate::support::script::{Point, call, reply, status, text, thinking};
use iris::message::Protocol;
use serde_json::{Value, json};

async fn create(client: &mut Client, cwd: Value) -> Value {
    client.call("sessions.create", json!({"cwd": cwd})).await
}

fn id(info: &Value) -> String {
    info["id"].as_str().unwrap().to_string()
}

async fn open(client: &mut Client, id: &str) -> Value {
    let snapshot = client.call("session.open", json!({"id": id})).await;
    client.drop_pending();
    snapshot
}

async fn say(client: &mut Client, session: &str, message: &str) {
    client
        .call("session.send", json!({"id": session, "text": message}))
        .await;
    client.idle().await;
}

fn conversation(snapshot: &Value) -> Vec<String> {
    snapshot["live"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| match e["entry"]["role"].as_str() {
            Some("user") => e["entry"]["text"].as_str().map(|t| format!("> {t}")),
            Some("assistant") => Some(
                e["entry"]["blocks"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|b| b["type"] == "text")
                    .map(|b| b["text"].as_str().unwrap())
                    .collect(),
            ),
            _ => None,
        })
        .collect()
}

fn entry_id(snapshot: &Value, message: &str) -> u64 {
    snapshot["live"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["entry"]["text"] == message)
        .and_then(|e| e["id"].as_u64())
        .expect("no such message")
}

#[tokio::test(flavor = "multi_thread")]
async fn rename_archive_and_delete() {
    let world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let first = id(&create(&mut client, json!(world.project())).await);
    open(&mut client, &first).await;
    world
        .server
        .push(reply(vec![text("The Zebra crossing is on Main Street.")]));
    say(&mut client, &first, "Where can I cross?").await;

    client
        .call(
            "session.rename",
            json!({"id": first, "title": "Crossing the road"}),
        )
        .await;
    // A title the user chose is not replaced.
    world.server.push(reply(vec![text("Yes.")]));
    say(&mut client, &first, "Is it safe? Ünïcode 路口").await;
    let list = client.call("sessions.list", json!({})).await;
    assert_eq!(list[0]["title"], "Crossing the road");

    client
        .call("session.archive", json!({"id": first, "archived": true}))
        .await;
    let list = client.call("sessions.list", json!({})).await;
    assert_eq!(list[0]["archived"], true);
    client
        .call("session.archive", json!({"id": first, "archived": false}))
        .await;

    client.call("session.delete", json!({"id": first})).await;
    let list = client.call("sessions.list", json!({})).await;
    assert_eq!(list, json!([]));
    let left: Vec<_> = std::fs::read_dir(world.path("data/sessions"))
        .unwrap()
        .collect();
    assert!(left.is_empty(), "{left:?}");
    assert_eq!(world.server.violations(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn no_folder_workspaces_keep_the_files_made_in_them() {
    let world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let empty = create(&mut client, Value::Null).await;
    let used = create(&mut client, Value::Null).await;
    for info in [&empty, &used] {
        assert_eq!(info["no_folder"], true);
        let cwd = info["cwd"].as_str().unwrap();
        assert!(cwd.starts_with(world.path("data/workspaces").to_str().unwrap()));
    }
    let kept = std::path::PathBuf::from(used["cwd"].as_str().unwrap());
    std::fs::write(kept.join("report.txt"), "work").unwrap();
    for info in [&empty, &used] {
        client.call("session.delete", json!({"id": id(info)})).await;
    }
    assert!(!std::path::Path::new(empty["cwd"].as_str().unwrap()).exists());
    assert!(kept.join("report.txt").exists(), "files were deleted");
}

#[tokio::test(flavor = "multi_thread")]
async fn forking_and_editing_an_earlier_message() {
    for protocol in Protocol::ALL {
        let world = World::new(protocol).await;
        let mut client = world.client().await;
        let original = id(&create(&mut client, json!(world.project())).await);
        open(&mut client, &original).await;
        world.server.push(reply(vec![thinking("a"), text("one")]));
        say(&mut client, &original, "first").await;
        world.server.push(reply(vec![
            thinking("b"),
            call("exec_command", json!({"command": "echo hi"})),
        ]));
        world.server.push(reply(vec![text("two")]));
        say(&mut client, &original, "second").await;
        let snapshot = open(&mut client, &original).await;

        // Fork before the second message: the copy goes its own way.
        let fork = client
            .call(
                "session.fork",
                json!({"id": original, "before": entry_id(&snapshot, "second")}),
            )
            .await;
        assert_eq!(fork["title"], "first (fork)");
        assert_eq!(fork["forked_from"], original.as_str());
        let fork = id(&fork);
        let copy = open(&mut client, &fork).await;
        assert_eq!(conversation(&copy), ["> first", "one"]);
        world
            .server
            .push(reply(vec![thinking("c"), text("forked answer")]));
        say(&mut client, &fork, "another way").await;
        assert_eq!(
            conversation(&open(&mut client, &original).await),
            ["> first", "one", "> second", "", "two"],
            "the original is untouched"
        );

        // Edit the second message of the original and go on from there.
        world
            .server
            .push(reply(vec![thinking("d"), text("edited answer")]));
        client
            .call(
                "session.edit",
                json!({"id": original, "entry": entry_id(&snapshot, "second"), "text": "second, better"}),
            )
            .await;
        client.idle().await;
        let after = open(&mut client, &original).await;
        assert_eq!(
            conversation(&after),
            ["> first", "one", "> second, better", "edited answer"]
        );
        let body = world.server.bodies().pop().unwrap().to_string();
        assert!(!body.contains("echo hi"), "what was edited away was sent");
        // What the model saw before is sent unchanged: the rules hold.
        assert_eq!(world.server.violations(), Vec::<String>::new());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fork_stands_beside_the_session_it_was_made_from() {
    let world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let root = id(&create(&mut client, json!(world.project())).await);
    open(&mut client, &root).await;
    let child = spawn_child(&world, &mut client, &root, "Worker").await;

    // A fork of a child session is a child of the same parent: its sibling.
    let fork = client.call("session.fork", json!({"id": child})).await;
    assert_eq!(fork["parent_id"], root.as_str());
    assert_eq!(fork["forked_from"], child.as_str());
    assert_eq!(fork["title"], "Worker (fork)");
    let sibling = id(&fork);
    assert_eq!(
        conversation(&open(&mut client, &sibling).await),
        ["> Stand by as Worker.", "Standing by."]
    );
    // It goes its own way from there, as the child session it is a copy of.
    world
        .server
        .push_for(CHILD, reply(vec![text("Forked and ready.")]));
    client
        .call("session.send", json!({"id": sibling, "text": "ready?"}))
        .await;
    world.asked(4).await;
    client.rests(&sibling).await;
    assert_eq!(
        conversation(&open(&mut client, &sibling).await),
        [
            "> Stand by as Worker.",
            "Standing by.",
            "> ready?",
            "Forked and ready."
        ]
    );
    assert_eq!(
        conversation(&open(&mut client, &child).await),
        ["> Stand by as Worker.", "Standing by."],
        "the original is untouched"
    );

    // A fork of a root session is a root session.
    let fork = client.call("session.fork", json!({"id": root})).await;
    assert_eq!(fork["parent_id"], Value::Null);
    assert_eq!(fork["forked_from"], root.as_str());
    let other_root = id(&fork);

    let listed = client.sessions().await;
    assert_eq!(listed.len(), 4, "{listed:?}");
    let parent_of = |wanted: &str| {
        listed
            .iter()
            .find(|session| session["id"] == wanted)
            .expect("listed")["parent_id"]
            .clone()
    };
    assert_eq!(parent_of(&child), root.as_str());
    assert_eq!(parent_of(&sibling), root.as_str());
    assert_eq!(parent_of(&other_root), Value::Null);
    // The copy of the root has none of the root's children.
    assert!(
        listed
            .iter()
            .all(|session| session["parent_id"] != other_root.as_str())
    );
    assert_eq!(world.server.violations(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_conversation_keeps_count_of_every_token_and_asks_for_its_speed() {
    let mut world = World::new(Protocol::Anthropic).await;
    let config = world.path("data/config.toml");
    let text_before = std::fs::read_to_string(&config)
        .unwrap()
        .replace("model = \"fake-model\"\napi_key", "api_key");
    let listed = "\n[[providers.fake.models]]\nid = \"fake-model\"\nfast = true\n";
    std::fs::write(&config, format!("{text_before}{listed}")).unwrap();
    let mut client = world.client().await;
    let info = client
        .call("sessions.create", json!({"cwd": world.project()}))
        .await;
    let id = info["id"].as_str().unwrap().to_string();
    client.call("session.open", json!({"id": id})).await;
    world.server.push(reply(vec![text("one")]));
    client
        .call("session.send", json!({"id": id, "text": "a"}))
        .await;
    client.idle().await;
    let first = client.call("session.open", json!({"id": id})).await["live"]["spent"].clone();
    assert!(first["input"].as_u64().unwrap() > 0, "{first}");

    // Effort is always asked for on a listed model; speed only when chosen.
    let sent = &world.server.bodies()[0];
    assert_eq!(sent["output_config"]["effort"], "medium");
    assert!(sent.get("speed").is_none());
    let updated = client
        .call("session.update", json!({"id": id, "speed": "fast"}))
        .await;
    assert_eq!(updated["speed"], "fast");
    world.server.push(reply(vec![text("two")]));
    client
        .call("session.send", json!({"id": id, "text": "b"}))
        .await;
    client.idle().await;
    assert_eq!(world.server.bodies()[1]["speed"], "fast");
    // A speed the model is not set to have is not sent.
    client
        .call("session.update", json!({"id": id, "speed": "ultrafast"}))
        .await;
    world.server.push(reply(vec![text("three")]));
    client
        .call("session.send", json!({"id": id, "text": "c"}))
        .await;
    client.idle().await;
    assert!(world.server.bodies()[2].get("speed").is_none());

    let counted = client.call("session.open", json!({"id": id})).await["live"]["spent"].clone();
    assert_eq!(
        counted["input"].as_u64().unwrap(),
        3 * first["input"].as_u64().unwrap()
    );
    // And it is the same after the daemon starts again.
    world.stop().await;
    world.start().await;
    let mut client = world.client().await;
    let again = client.call("session.open", json!({"id": id})).await;
    assert_eq!(again["live"]["spent"], counted);
}

#[tokio::test(flavor = "multi_thread")]
async fn model_protocol_routes_the_request_and_the_reply_on_a_shared_url() {
    let world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    client
        .call(
            "providers.save",
            json!({"name":"relay", "protocol":"openai-chat",
                   "base_url":format!("{}/v1", world.server.url), "api_key":"test-relay",
                   "models":[{"id":"chat"}, {"id":"fake-model", "protocol":"anthropic"}]}),
        )
        .await;
    let session = id(&create(&mut client, json!(world.project())).await);
    open(&mut client, &session).await;
    client
        .call(
            "session.update",
            json!({"id":session, "provider":"relay", "model":"fake-model"}),
        )
        .await;
    world.server.push(reply(vec![text("via messages")]));
    say(&mut client, &session, "test relay").await;
    assert_eq!(
        world.server.requests()[0].headers["x-api-key"],
        "test-relay"
    );
    let snapshot = open(&mut client, &session).await;
    assert_eq!(conversation(&snapshot), ["> test relay", "via messages"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn saved_keys_reach_idle_and_streaming_sessions_on_the_next_request() {
    let world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let mut service = json!({
        "name":"relay", "protocol":"openai-chat", "base_url":format!("{}/v1", world.server.url),
        "models":[{"id":"fake-model","protocol":"anthropic","fast":true}]
    });
    client.call("providers.save", service.clone()).await;
    let session = id(&client
        .call(
            "sessions.create",
            json!({
                "cwd":world.project(), "provider":"relay", "model":"fake-model",
                "thinking":"xhigh", "speed":"fast"
            }),
        )
        .await);
    open(&mut client, &session).await;
    world.server.push(status(401, &[], "missing key"));
    say(&mut client, &session, "first try").await;
    assert!(!world.server.requests()[0].headers.contains_key("x-api-key"));

    service["previous_name"] = json!("relay");
    service["api_key"] = json!("first-key");
    client.call("providers.save", service.clone()).await;
    world.server.push(
        reply(vec![text("working")])
            .paused_turn()
            .pause_at(Point::Text),
    );
    world.server.push(reply(vec![text("done")]));
    client
        .call("session.send", json!({"id":session,"text":"try again"}))
        .await;
    world.server.wait_paused(1).await;
    service["api_key"] = json!("rotated-key");
    client.call("providers.save", service).await;
    world.server.release();
    client.idle().await;

    let requests = world.server.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[1].headers["x-api-key"], "first-key");
    assert_eq!(requests[2].headers["x-api-key"], "rotated-key");
    assert_eq!(requests[2].body["output_config"]["effort"], "xhigh");
    assert_eq!(requests[2].body["speed"], "fast");
}

#[tokio::test(flavor = "multi_thread")]
async fn model_services_are_edited_and_keys_kept_in_the_keychain() {
    let world = World::new(Protocol::Anthropic).await;
    let config = world.path("data/config.toml");
    let mut text_before = std::fs::read_to_string(&config).unwrap();
    text_before.insert_str(0, "# my own comment\n");
    std::fs::write(&config, text_before).unwrap();
    let mut client = world.client().await;

    let secret = "sk-test-do-not-leak-1234567890";
    let saved = client
        .call(
            "providers.save",
            json!({"name": "second", "protocol": "anthropic",
                   "base_url": format!("{}/v1/messages", world.server.url), "api_key": secret,
                   "models": [{"id": "fake-large", "name": "Large", "context_window": 50000},
                              {"id": "fake-quiet", "images": false, "ultrafast": true,
                               "thinking": {"low": "", "medium": "", "high": "", "xhigh": "", "max": ""}},
                              {"id": "other-api", "protocol": "gemini", "fast": true}]}),
        )
        .await;
    let entry = saved["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "second")
        .unwrap();
    assert_eq!(entry["has_key"], true);
    // A pasted request address is saved as its base.
    assert_eq!(entry["base_url"], format!("{}/v1", world.server.url));
    assert_eq!(entry["model"], "fake-large");
    assert_eq!(entry["models"][0]["context_window"], 50000);
    assert_eq!(
        entry["models"][0]["levels"],
        json!(["low", "medium", "high", "xhigh", "max"])
    );
    assert_eq!(entry["models"][0]["speeds"], json!([]));
    assert_eq!(entry["models"][1]["levels"], json!([]));
    assert_eq!(entry["models"][1]["speeds"], json!(["ultrafast"]));
    assert_eq!(entry["models"][1]["images"], false);
    assert!(entry["models"][0]["protocol"].is_null());
    assert_eq!(entry["models"][2]["protocol"], "gemini");
    assert_eq!(entry["models"][2]["speeds"], json!([]));
    assert_eq!(entry["key_source"], "keychain");
    assert!(!saved.to_string().contains(secret), "the key was sent back");
    let written = std::fs::read_to_string(&config).unwrap();
    assert!(written.contains("# my own comment") && written.contains("[providers.second]"));
    assert!(!written.contains(secret), "the key is in config.toml");
    assert!(world.path("keys.keychain").exists());
    for file in std::fs::read_dir(world.path("data")).unwrap() {
        let path = file.unwrap().path();
        if path.is_file() {
            let bytes = std::fs::read(&path).unwrap();
            assert!(
                !String::from_utf8_lossy(&bytes).contains(secret),
                "{path:?}"
            );
        }
    }

    // The form asks with the saved key before anything is changed.
    let found = client
        .call(
            "providers.discover",
            json!({"previous_name": "second", "name": "second", "protocol": "anthropic",
                   "base_url": world.server.url}),
        )
        .await;
    let ids: Vec<&str> = found["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["fake-large", "fake-model"]);
    assert_eq!(world.server.model_list_headers()[0]["x-api-key"], secret);

    // Switch a conversation to it, with a thinking level: from the next request on.
    let session = id(&create(&mut client, json!(world.project())).await);
    open(&mut client, &session).await;
    world.server.push(reply(vec![text("with the first model")]));
    say(&mut client, &session, "one").await;
    let updated = client
        .call(
            "session.update",
            json!({"id": session, "provider": "second", "thinking": "high"}),
        )
        .await;
    assert_eq!(updated["model"], "fake-large");
    world.server.push(reply(vec![text("with the second")]));
    say(&mut client, &session, "two").await;
    let requests = world.server.requests();
    let (first, second) = (&requests[requests.len() - 2], &requests[requests.len() - 1]);
    assert_eq!(first.body["model"], "fake-model");
    assert!(first.body.get("thinking").is_none());
    assert_eq!(second.body["model"], "fake-large");
    assert_eq!(second.body["output_config"]["effort"], "high");
    assert_eq!(second.headers["x-api-key"], secret);

    // Another model of the same service, which does not think.
    let updated = client
        .call(
            "session.update",
            json!({"id": session, "model": "fake-quiet"}),
        )
        .await;
    assert_eq!(updated["model"], "fake-quiet");
    world.server.push(reply(vec![text("quietly")]));
    say(&mut client, &session, "three").await;
    let third = world.server.requests().last().unwrap().clone();
    assert_eq!(third.body["model"], "fake-quiet");
    assert!(third.body.get("thinking").is_none());

    // Renaming keeps the key; deleting forgets it.
    client
        .call(
            "providers.save",
            json!({"name": "renamed", "previous_name": "second", "protocol": "anthropic",
                   "base_url": world.server.url, "models": [{"id": "fake-large"}]}),
        )
        .await;
    client
        .call(
            "providers.discover",
            json!({"name": "renamed", "protocol": "anthropic", "base_url": world.server.url}),
        )
        .await;
    assert_eq!(world.server.model_list_headers()[1]["x-api-key"], secret);
    let settings = client
        .call(
            "providers.default",
            json!({"name": "renamed", "model": "fake-large"}),
        )
        .await;
    assert_eq!(settings["default"], "renamed");
    let settings = client
        .call("providers.delete", json!({"name": "renamed"}))
        .await;
    assert_eq!(settings["default"], "fake");
    let one = json!([{"id": "m"}]);
    for (params, reason) in [
        (
            json!({"name": "", "protocol": "anthropic", "base_url": "https://x", "models": one}),
            "short name",
        ),
        (
            json!({"name": "n", "protocol": "smtp", "base_url": "https://x", "models": one}),
            "unknown protocol",
        ),
        (
            json!({"name": "n", "protocol": "gemini", "base_url": "x.com", "models": one}),
            "base URL",
        ),
        (
            json!({"name": "n", "protocol": "gemini", "base_url": "https://x", "models": []}),
            "at least one model",
        ),
        (
            json!({"name": "n", "protocol": "gemini", "base_url": "https://x",
                   "models": [{"id": "m"}, {"id": "m"}]}),
            "twice",
        ),
        (
            json!({"name": "fake", "protocol": "gemini", "base_url": "https://x", "models": one}),
            "already exists",
        ),
    ] {
        let error = client.request("providers.save", params).await.unwrap_err();
        assert!(error.contains(reason), "{error}");
    }
    assert_eq!(world.server.violations(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn compaction_context_and_retries_reach_the_interface() {
    let world = World::new(Protocol::OpenaiChat).await;
    let mut client = world.client().await;
    let session = id(&create(&mut client, json!(world.project())).await);
    open(&mut client, &session).await;
    world.server.push(status(529, &[], "overloaded_error"));
    world
        .server
        .push(reply(vec![text("after a retry")]).using(1234));
    client
        .call("session.send", json!({"id": session, "text": "hello"}))
        .await;
    let retry = client.wait_data("retry").await;
    assert_eq!(retry["attempt"], 1);
    let usage = client.wait_data("usage").await;
    assert_eq!(usage["input"], 1234);
    client.idle().await;
    let snapshot = open(&mut client, &session).await;
    assert_eq!(snapshot["live"]["context"]["input"], 1234);

    world
        .server
        .push(reply(vec![text("SUMMARY")]).pause_at(Point::Text));
    client.call("session.compact", json!({"id": session})).await;
    client.wait_data("compact_start").await;
    world.server.wait_paused(1).await;
    assert_eq!(
        open(&mut client, &session).await["live"]["compacting"],
        true
    );
    world.server.release();
    client.wait_data("compact_end").await;
    let after = open(&mut client, &session).await;
    assert_eq!(after["live"]["entries"].as_array().unwrap().len(), 1);
    assert_eq!(after["live"]["entries"][0]["entry"]["kind"], "summary");
    assert!(after["live"]["context"].is_null(), "stale context use");
    assert_eq!(world.server.violations(), Vec::<String>::new());
}

/// A service that serves its API at the address itself, with no version segment,
/// is saved verbatim and receives requests at `{base_url}/chat/completions`.
#[tokio::test(flavor = "multi_thread")]
async fn a_service_without_a_version_segment_is_found_and_used_there() {
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen_paths: Arc<Mutex<Vec<String>>> = Arc::default();
    let recorded = seen_paths.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut buffer = [0u8; 8192];
            let length = socket.read(&mut buffer).await.unwrap_or(0);
            let head = String::from_utf8_lossy(&buffer[..length]).into_owned();
            let first_line = head.lines().next().unwrap_or_default().to_string();
            recorded.lock().unwrap().push(first_line.clone());
            let answer = if first_line.starts_with("POST /chat/completions ") {
                let body = concat!(
                    "data: {\"choices\":[{\"delta\":{\"content\":\"bare ok\"},\"finish_reason\":null}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":2}}\n\n",
                    "data: [DONE]\n\n"
                );
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                )
            } else {
                "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".into()
            };
            let _ = socket.write_all(answer.as_bytes()).await;
        }
    });
    let world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let saved = client
        .call(
            "providers.save",
            json!({"name": "root", "protocol": "openai-chat", "base_url": url, "api_key": "k",
                   "models": [{"id": "m"}]}),
        )
        .await;
    let entry = saved["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "root")
        .unwrap();
    assert_eq!(entry["base_url"], url);
    let written = std::fs::read_to_string(world.path("data/config.toml")).unwrap();
    assert!(
        written.contains(&format!("base_url = \"{url}\"")),
        "{written}"
    );

    let session = id(&create(&mut client, json!(world.project())).await);
    open(&mut client, &session).await;
    client
        .call(
            "session.update",
            json!({"id": session, "provider": "root", "model": "m"}),
        )
        .await;
    say(&mut client, &session, "ping").await;
    let paths = seen_paths.lock().unwrap().clone();
    assert!(
        paths
            .iter()
            .any(|line| line.starts_with("POST /chat/completions ")),
        "expected bare POST /chat/completions without /v1, got: {paths:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_conversation_opened_again_still_says_how_full_it_is() {
    let mut world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let session = id(&create(&mut client, json!(world.project())).await);
    open(&mut client, &session).await;
    world.server.push(reply(vec![text("Hello.")]));
    say(&mut client, &session, "hi").await;
    let before = open(&mut client, &session).await["live"]["context"].clone();
    assert!(before["input"].as_u64().unwrap() > 0, "{before}");
    drop(client);
    world.stop().await;
    world.start().await;
    let mut client = world.client().await;
    let after = open(&mut client, &session).await["live"]["context"].clone();
    let used = |c: &Value| c["input"].as_u64().unwrap() + c["output"].as_u64().unwrap();
    assert_eq!(used(&after), used(&before), "{after}");
    assert_eq!(after["window"], before["window"]);
}
