//! The real `irisd` over its socket, against the fake provider.

use std::time::Duration;

use crate::support::daemon::{Client, World};
use crate::support::script::{Point, call, reply, text, thinking};
use iris::message::Protocol;
use serde_json::{Value, json};

async fn new_session(client: &mut Client, world: &World) -> String {
    let info = client
        .call("sessions.create", json!({"cwd": world.project()}))
        .await;
    info["id"].as_str().unwrap().to_string()
}

async fn open(client: &mut Client, id: &str) -> Value {
    let snapshot = client.call("session.open", json!({"id": id})).await;
    client.drop_pending();
    snapshot
}

fn user_texts(snapshot: &Value) -> Vec<String> {
    snapshot["live"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["entry"]["role"] == "user")
        .map(|e| e["entry"]["text"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_conversation_streams_and_is_listed() {
    for protocol in Protocol::ALL {
        let world = World::new(protocol).await;
        let mut client = world.client().await;
        let id = new_session(&mut client, &world).await;
        let snapshot = open(&mut client, &id).await;
        assert_eq!(snapshot["live"]["entries"], json!([]));
        world.server.push(reply(vec![
            thinking("hmm"),
            text("Running it."),
            call("exec_command", json!({"command": "echo from-daemon"})),
        ]));
        world.server.push(reply(vec![text("Done.")]));
        client
            .call(
                "session.send",
                json!({"id": id, "text": "Run the thing\nplease"}),
            )
            .await;
        client.idle().await;

        let kinds: Vec<&str> = client
            .log
            .iter()
            .filter(|e| e["event"] == "session")
            .filter_map(|e| e["data"]["type"].as_str())
            .collect();
        for expected in [
            "turn_start",
            "entry",
            "thinking_delta",
            "text_delta",
            "tool_args_delta",
            "tool_start",
            "command_output",
            "tool_end",
            "usage",
            "turn_end",
        ] {
            assert!(
                kinds.contains(&expected),
                "{}: no {expected}",
                protocol.name()
            );
        }
        // Numbered without gaps, so a client can tell it missed nothing.
        let numbers: Vec<u64> = client
            .log
            .iter()
            .filter(|e| e["event"] == "session")
            .filter_map(|e| e["seq"].as_u64())
            .collect();
        assert!(numbers.windows(2).all(|w| w[1] == w[0] + 1), "{numbers:?}");

        let list = client.call("sessions.list", json!({})).await;
        assert_eq!(list[0]["title"], "Run the thing");
        assert_eq!(list[0]["running"], false);
        assert_eq!(list[0]["model"], "fake-model");
        assert_eq!(world.server.violations(), Vec::<String>::new());
    }
}

/// A client that attaches at any moment has the whole picture.
#[tokio::test(flavor = "multi_thread")]
async fn reconnecting_in_the_middle_gives_a_complete_picture() {
    let mut world = World::new(Protocol::Anthropic).await;
    world.server.push(
        reply(vec![
            thinking("first thought"),
            text("half way through this"),
        ])
        .pause_at(Point::Text),
    );
    world.server.push(reply(vec![call(
        "exec_command",
        json!({"command": "echo tool-started; sleep 30"}),
    )]));
    world.server.push(reply(vec![text("all finished")]));

    let mut first = world.client().await;
    let id = new_session(&mut first, &world).await;
    open(&mut first, &id).await;
    first
        .call("session.send", json!({"id": id, "text": "begin"}))
        .await;
    world.server.wait_paused(1).await;
    first.wait_data("text_delta").await;
    // The interface goes away; the agent goes on.
    drop(first);

    let mut second = world.client().await;
    let snapshot = open(&mut second, &id).await;
    assert_eq!(snapshot["live"]["running"], true);
    assert_eq!(user_texts(&snapshot), ["begin"]);
    let blocks = &snapshot["live"]["reply"]["blocks"];
    assert_eq!(
        blocks[0],
        json!({"type": "thinking", "text": "first thought"})
    );
    assert!(
        blocks[1]["text"]
            .as_str()
            .unwrap()
            .starts_with("half way t")
    );

    world.server.release();
    // Events continue exactly after the snapshot.
    let next = second.wait(|e| e["event"] == "session").await;
    assert_eq!(
        next["seq"].as_u64(),
        snapshot["seq"].as_u64().map(|n| n + 1)
    );
    second.wait_data("turn_end").await;
    drop(second);

    // A new turn with a command running, watched from nowhere.
    let mut third = world.client().await;
    open(&mut third, &id).await;
    third
        .call("session.send", json!({"id": id, "text": "now a command"}))
        .await;
    third.wait_data("command_output").await;
    third
        .call(
            "session.send",
            json!({"id": id, "text": "queued up", "mode": "queue"}),
        )
        .await;
    third.wait_data("queue").await;
    drop(third);

    let mut fourth = world.client().await;
    let snapshot = open(&mut fourth, &id).await;
    let tools = snapshot["live"]["tools"].as_object().unwrap();
    let tool = tools.values().next().expect("the running command");
    assert_eq!(tool["name"], "exec_command");
    assert!(tool["output"].as_str().unwrap().contains("tool-started"));
    assert_eq!(snapshot["live"]["queue"]["followups"], json!(["queued up"]));
    assert!(snapshot["live"]["turn_started_at"].is_u64());

    // Take the queued message back, then stop.
    let taken = fourth.call("session.takeBack", json!({"id": id})).await;
    assert_eq!(taken["text"], "queued up");
    fourth.call("session.stop", json!({"id": id})).await;
    fourth.wait_data("turn_end").await;
    let after = open(&mut fourth, &id).await;
    assert_eq!(after["live"]["running"], false);
    assert_eq!(after["live"]["queue"]["followups"], json!([]));
    assert_eq!(after["live"]["tools"], json!({}));
    assert!(after["live"]["reply"].is_null());

    // What is on screen survives a restart of the daemon.
    let before = after["live"]["entries"].clone();
    world.stop().await;
    world.start().await;
    let mut fifth = world.client().await;
    let restored = open(&mut fifth, &id).await;
    assert_eq!(restored["live"]["entries"], before);
    world.server.push(reply(vec![text("resumed fine")]));
    // The third scripted reply was never asked for.
    fifth
        .call("session.send", json!({"id": id, "text": "continue"}))
        .await;
    fifth.idle().await;
    assert_eq!(world.server.violations(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn steering_through_the_daemon() {
    let world = World::new(Protocol::OpenaiResponses).await;
    world
        .server
        .push(reply(vec![text("a long answer")]).pause_at(Point::Text));
    world.server.push(reply(vec![text("changed")]));
    let mut client = world.client().await;
    let id = new_session(&mut client, &world).await;
    open(&mut client, &id).await;
    client
        .call("session.send", json!({"id": id, "text": "start"}))
        .await;
    world.server.wait_paused(1).await;
    client.wait_data("text_delta").await;
    client
        .call("session.send", json!({"id": id, "text": "turn left"}))
        .await;
    client.idle().await;
    let snapshot = open(&mut client, &id).await;
    assert_eq!(user_texts(&snapshot), ["start", "turn left"]);
    assert_eq!(world.server.violations(), Vec::<String>::new());
}

fn alive(pid: i32) -> bool {
    unsafe { libc::kill(pid, 0) == 0 }
}

async fn written_pid(path: &std::path::Path) -> i32 {
    for _ in 0..800 {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        if text.ends_with('\n')
            && let Ok(pid) = text.trim().parse()
        {
            return pid;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("no pid in {}", path.display());
}

#[tokio::test(flavor = "multi_thread")]
async fn shutting_down_ends_every_command() {
    let mut world = World::new(Protocol::Anthropic).await;
    world.server.push(reply(vec![call(
        "exec_command",
        json!({"command": "echo $$ > pid; sleep 60", "wait_ms": 60000}),
    )]));
    let mut client = world.client().await;
    let id = new_session(&mut client, &world).await;
    open(&mut client, &id).await;
    client
        .call("session.send", json!({"id": id, "text": "run"}))
        .await;
    let pid = written_pid(&world.path("project/pid")).await;
    let status = client.call("daemon.status", json!({})).await;
    assert_eq!(status["working"], json!([id]));
    world.stop().await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!alive(pid), "a command outlived the daemon");
    assert!(!world.socket().exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn attach_starts_a_daemon_that_outlives_the_connection() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let mut world = World::new(Protocol::Anthropic).await;
    world.stop().await;
    let mut attach = world
        .command("attach")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = attach.stdin.take().unwrap();
    let mut lines = BufReader::new(attach.stdout.take().unwrap()).lines();
    stdin
        .write_all(b"{\"id\":1,\"method\":\"hello\",\"params\":{\"protocol\":1}}\n")
        .await
        .unwrap();
    let hello: Value = serde_json::from_str(
        &tokio::time::timeout(Duration::from_secs(20), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(hello["result"]["protocol"], 1);
    attach.kill().await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    // Still there for the next connection.
    let mut client = world.client().await;
    let wrong = client.request("hello", json!({"protocol": 999})).await;
    assert!(wrong.unwrap_err().contains("protocol 1"));
    client.send("shutdown", json!({})).await;
    for _ in 0..200 {
        if !world.socket().exists() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("the attached daemon did not exit");
}

#[tokio::test(flavor = "multi_thread")]
async fn mistakes_are_reported() {
    let world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    for (method, params, reason) in [
        ("nonsense", json!({}), "unknown method"),
        ("session.open", json!({"id": "missing"}), "cannot open"),
        ("session.open", json!({}), "missing parameter"),
        (
            "sessions.create",
            json!({"cwd": "/no/such/folder"}),
            "not a folder",
        ),
        (
            "sessions.create",
            json!({"provider": "absent"}),
            "not in config.toml",
        ),
    ] {
        let error = client.request(method, params).await.unwrap_err();
        assert!(error.contains(reason), "{method}: {error}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn session_open_since_seq_and_close_and_raw_stripping() {
    let world = World::new(Protocol::Anthropic).await;
    world
        .server
        .push(reply(vec![thinking("private plan"), text("hello world")]));
    let mut client = world.client().await;
    let id = new_session(&mut client, &world).await;
    open(&mut client, &id).await;
    client
        .call("session.send", json!({"id": id, "text": "hi"}))
        .await;
    client.idle().await;

    // Close and re-open with matching since_seq: receives tiny unchanged ack.
    let full = client.call("session.open", json!({"id": id})).await;
    let seq = full["seq"].as_u64().unwrap();
    assert!(seq > 0);
    // Assistant blocks in `live` must have `raw` stripped.
    let entries = full["live"]["entries"].as_array().unwrap();
    let assistant = entries
        .iter()
        .find(|e| e["entry"]["role"] == "assistant")
        .unwrap();
    for block in assistant["entry"]["blocks"].as_array().unwrap() {
        assert!(block.get("raw").is_none(), "raw leaked into live: {block}");
    }

    client.call("session.close", json!({"id": id})).await;
    let unchanged = client
        .call("session.open", json!({"id": id, "since_seq": seq}))
        .await;
    assert_eq!(unchanged["unchanged"], true);
    assert_eq!(unchanged["seq"], seq);
    assert!(unchanged.get("live").is_none());

    // Mismatched since_seq returns full snapshot.
    let mismatch = client
        .call("session.open", json!({"id": id, "since_seq": seq - 1}))
        .await;
    assert!(mismatch.get("unchanged").is_none());
    assert!(mismatch["live"]["entries"].is_array());
}

#[tokio::test(flavor = "multi_thread")]
async fn what_removed_features_left_behind_is_cleared_when_the_daemon_starts() {
    let mut world = World::new(Protocol::Anthropic).await;
    world.stop().await;
    // A data directory as earlier versions left it: hosts, a share, the team
    // chat, a ChatGPT sign-in and its service, and a model marked Local only.
    // This version's configuration knows neither `auth` nor `local_only`.
    let data = world.path("data");
    let config = std::fs::read_to_string(data.join("config.toml")).unwrap();
    assert!(config.contains("[limits]"), "{config}");
    let old = config.replace(
        "[limits]",
        "# kept at home\n[[providers.fake.models]]\nid = \"fake-model\"\nlocal_only = true\nfast = true\n\n[providers.ChatGPT]\nprotocol = \"openai-responses\"\nbase_url = \"https://api.openai.com/v1\"\nauth = \"chatgpt\"\nmodel = \"gpt-plan\"\n\n[limits]",
    );
    std::fs::write(data.join("config.toml"), old).unwrap();
    for file in ["hosts.json", "share.json", "team-chat.json", "chatgpt.json"] {
        std::fs::write(data.join(file), "[]").unwrap();
    }
    for file in ["share-cert.pem", "share-key.pem", "share-openssl.cnf"] {
        std::fs::write(data.join("run").join(file), "x").unwrap();
    }

    world.start().await;
    let mut client = world.client().await;
    // The configuration can be read, and the model kept what else it had.
    let settings = client.call("settings.get", json!({})).await;
    // Either leftover alone would keep it from being read: both are gone.
    let names: Vec<&str> = settings["providers"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|service| service["name"].as_str())
        .collect();
    assert_eq!(names, ["fake"], "{settings}");
    assert_eq!(settings["default"], "fake");
    let model = &settings["providers"][0]["models"][0];
    assert_eq!(model["id"], "fake-model", "{settings}");
    assert_eq!(model["fast"], true, "{settings}");
    assert!(model.get("local_only").is_none(), "{settings}");
    let config = std::fs::read_to_string(data.join("config.toml")).unwrap();
    assert!(!config.contains("local_only"), "{config}");
    assert!(
        !config.contains("chatgpt") && !config.contains("ChatGPT"),
        "{config}"
    );
    assert!(
        config.contains("# kept at home") && config.contains("fast = true"),
        "{config}"
    );
    for file in ["hosts.json", "share.json", "team-chat.json", "chatgpt.json"] {
        assert!(!data.join(file).exists(), "{file} is still there");
    }
    for file in ["share-cert.pem", "share-key.pem", "share-openssl.cnf"] {
        assert!(
            !data.join("run").join(file).exists(),
            "{file} is still there"
        );
    }
    // What was removed cannot be asked for any more.
    for method in [
        "hosts.list",
        "share.status",
        "team.list",
        "presence.get",
        "side.ask",
        "sessions.spawn",
    ] {
        let refused = client.request(method, json!({})).await;
        assert!(
            refused
                .as_ref()
                .is_err_and(|error| error.contains("unknown method")),
            "{method}: {refused:?}"
        );
    }
    // And a conversation works as before.
    let id = new_session(&mut client, &world).await;
    open(&mut client, &id).await;
    world.server.push(reply(vec![text("Still here.")]));
    client
        .call("session.send", json!({"id": id, "text": "hello"}))
        .await;
    client.idle().await;
    assert_eq!(world.server.violations(), Vec::<String>::new());
}
