//! Integration tests for multi-user async Requests state machine and
//! `All | Mine` async wake attribution (`for_users` propagation).

mod support;

use std::time::Duration;

use iris::message::Protocol;
use serde_json::{Value, json};
use support::daemon::World;
use support::script::{Point, call, reply, text};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

async fn ws_connect(port: u16, cookie: &str, origin: &str) -> TcpStream {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let req = format!(
        "GET /ws HTTP/1.1\r\n\
         Host: 127.0.0.1:{port}\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Sec-WebSocket-Version: 13\r\n\
         Origin: {origin}\r\n\
         Cookie: {cookie}\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let n = stream.read(&mut chunk).await.unwrap();
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    assert!(String::from_utf8_lossy(&buf).contains("101"));
    stream
}

async fn ws_rpc(stream: &mut TcpStream, id: u64, method: &str, params: Value) -> Value {
    let msg = json!({"id": id, "method": method, "params": params}).to_string();
    let payload = msg.as_bytes();
    let mask = [0x11u8, 0x22, 0x33, 0x44];
    let mut frame = Vec::with_capacity(payload.len() + 14);
    frame.push(0x81);
    if payload.len() < 126 {
        frame.push(0x80 | (payload.len() as u8));
    } else {
        frame.push(0x80 | 126);
        frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    }
    frame.extend_from_slice(&mask);
    for (i, &b) in payload.iter().enumerate() {
        frame.push(b ^ mask[i % 4]);
    }
    stream.write_all(&frame).await.unwrap();

    loop {
        let mut head = [0u8; 2];
        stream.read_exact(&mut head).await.unwrap();
        let opcode = head[0] & 0x0F;
        let len_code = (head[1] & 0x7F) as u64;
        let len = match len_code {
            0..=125 => len_code as usize,
            126 => {
                let mut b = [0u8; 2];
                stream.read_exact(&mut b).await.unwrap();
                u16::from_be_bytes(b) as usize
            }
            _ => {
                let mut b = [0u8; 8];
                stream.read_exact(&mut b).await.unwrap();
                u64::from_be_bytes(b) as usize
            }
        };
        let mut data = vec![0u8; len];
        if len > 0 {
            stream.read_exact(&mut data).await.unwrap();
        }
        if opcode == 0x1 {
            let v: Value = serde_json::from_slice(&data).unwrap();
            if v["id"] == id {
                return v;
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn requests_auto_tracking_truthful_pause_resume_resolve_and_compaction() {
    let world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let root = client
        .call("sessions.create", json!({"cwd": world.project()}))
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    client.call("session.open", json!({"id": root})).await;
    client.drop_pending();

    // 1. Short question answered immediately creates ZERO requests.
    world.server.push(reply(vec![text("2 + 2 = 4.")]));
    client
        .call("session.send", json!({"id": root, "text": "what is 2+2?"}))
        .await;
    for _ in 0..100 {
        let live = client.call("session.open", json!({"id": root})).await["live"].clone();
        if live["running"] == false && !live["entries"].as_array().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let reqs = client.call("requests.list", json!({})).await;
    assert_eq!(
        reqs.as_array().unwrap().len(),
        0,
        "short Q&A must not create a request"
    );

    // 2. Turn that spawns a running child session -> kernel fallback auto-creates a Running request!
    world.server.push(reply(vec![call(
        "spawn_session",
        json!({"title": "Worker 2 Profiler", "prompt": "Profile parser pass."}),
    )]));
    world
        .server
        .push(reply(vec![text("Started Worker 2 Profiler.")]));
    world.server.push_for(
        "You are a child session",
        reply(vec![text(
            "Profiling done without calling resolve_request.",
        )])
        .pause_at(Point::Text),
    );
    world.server.push(reply(vec![text(
        "Noted Worker 2 finished (still not resolved).",
    )]));

    client
        .call(
            "session.send",
            json!({"id": root, "text": "Run full profiler pass on Worker 2"}),
        )
        .await;
    world.server.wait_paused(1).await;

    // Wait for root turn to end so fallback auto-tracking runs while child is still paused/running.
    let mut created_req = Value::Null;
    for _ in 0..150 {
        let list = client.call("requests.list", json!({})).await;
        if let Some(first) = list.as_array().and_then(|a| a.first()) {
            created_req = first.clone();
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(created_req["status"], "running", "{created_req}");
    assert_eq!(created_req["requester"], "Owner");
    assert!(created_req["linked_session_id"].is_string());
    assert!(
        created_req["prompt_excerpt"]
            .as_str()
            .unwrap()
            .contains("Run full profiler pass on Worker 2")
    );
    let req_id = created_req["id"].as_str().unwrap().to_string();

    // 3. Release child; neither child nor parent calls resolve_request -> truthful state derivation
    //    must flip the request to `paused` (NEVER fake `running`)!
    world.server.release();
    let mut paused_req = Value::Null;
    for _ in 0..200 {
        let list = client.call("requests.list", json!({})).await;
        if let Some(item) = list.as_array().unwrap().iter().find(|r| r["id"] == req_id)
            && item["status"] == "paused"
        {
            paused_req = item.clone();
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(
        paused_req["status"], "paused",
        "stalled request must become paused"
    );
    assert!(
        paused_req["pause_reason"]
            .as_str()
            .unwrap()
            .contains("Paused"),
        "{paused_req}"
    );

    // 4. Compaction preserves open tracked requests in the Summary entry.
    world
        .server
        .push(reply(vec![text("Compacted summary text.")]));
    client.call("session.compact", json!({"id": root})).await;
    let mut summary_text = String::new();
    for _ in 0..150 {
        let live = client.call("session.open", json!({"id": root})).await["live"].clone();
        if let Some(entry) = live["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["entry"]["kind"] == "summary")
        {
            summary_text = entry["entry"]["text"].as_str().unwrap_or("").to_string();
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(
        summary_text.contains("# Open tracked requests") && summary_text.contains(&req_id),
        "compaction must preserve open requests: {summary_text}"
    );

    // 5. Resume the paused request -> child session wakes and calls resolve_request -> Done + unread!
    world.server.push_for(
        "Resume request",
        reply(vec![call(
            "resolve_request",
            json!({"id": req_id, "summary": "Occupancy lifted to 62.5%."}),
        )]),
    );
    world.server.push_for(
        "Resolved request",
        reply(vec![text("Done: occupancy lifted to 62.5%.")]),
    );
    world
        .server
        .push_fallback(reply(vec![text("Root noted completion.")]));

    client.call("requests.resume", json!({"id": req_id})).await;

    let mut done_req = Value::Null;
    for _ in 0..200 {
        let list = client.call("requests.list", json!({})).await;
        if let Some(item) = list.as_array().unwrap().iter().find(|r| r["id"] == req_id)
            && item["status"] == "done"
        {
            done_req = item.clone();
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(done_req["status"], "done");
    assert_eq!(done_req["unread"], true);
    assert_eq!(done_req["summary"], "Occupancy lifted to 62.5%.");

    // Mark read & dismiss.
    let read_res = client
        .call("requests.markRead", json!({"id": req_id}))
        .await;
    assert_eq!(read_res["unread"], false);
    client.call("requests.dismiss", json!({"id": req_id})).await;
    let after = client.call("requests.list", json!({})).await;
    assert_eq!(after.as_array().unwrap().len(), 0);
    assert_eq!(world.server.violations(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn async_wake_turns_inherit_and_merge_for_users_attribution() {
    let world = World::new(Protocol::Anthropic).await;
    let mut owner = world.client().await;
    let session_id = owner
        .call("sessions.create", json!({"cwd": world.project()}))
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Start Web Share so Alice and Bob can send attributed prompts into the same session.
    let started = owner
        .call("share.start", json!({"mode": "addr", "port": "0"}))
        .await;
    let port = started["port"].as_u64().unwrap() as u16;
    let token = started["url"]
        .as_str()
        .unwrap()
        .split("#token=")
        .nth(1)
        .unwrap()
        .to_string();
    let origin = format!("http://127.0.0.1:{port}");
    let http = reqwest::Client::new();

    let redeem = |name: &str| {
        let http = http.clone();
        let origin = origin.clone();
        let token = token.clone();
        let name = name.to_string();
        async move {
            let r = http
                .post(format!("{origin}/api/auth/redeem"))
                .header("content-type", "application/json")
                .header("x-iris-web", "1")
                .header("origin", &origin)
                .body(json!({"token": token, "name": name}).to_string())
                .send()
                .await
                .unwrap();
            r.headers()
                .get("set-cookie")
                .unwrap()
                .to_str()
                .unwrap()
                .split(';')
                .next()
                .unwrap()
                .to_string()
        }
    };

    let alice_cookie = redeem("Alice").await;
    let bob_cookie = redeem("Bob").await;
    let mut alice_ws = ws_connect(port, &alice_cookie, &origin).await;
    let mut bob_ws = ws_connect(port, &bob_cookie, &origin).await;

    // Turn 1 (Alice): spawns a child session AND starts a short background command.
    world.server.push(reply(vec![
        call(
            "spawn_session",
            json!({"title": "Alice Child", "prompt": "Alice async job"}),
        ),
        call(
            "exec_command",
            json!({"command": "sleep 0.6; echo alice_cmd_done", "background": true}),
        ),
    ]));
    world.server.push(reply(vec![text("Alice jobs launched.")]));
    world.server.push_for(
        "You are a child session",
        reply(vec![text("Alice child report ready.")]),
    );
    for _ in 0..8 {
        world.server.push_fallback(reply(vec![text("Delivered.")]));
    }

    let res = ws_rpc(
        &mut alice_ws,
        1,
        "session.send",
        json!({"id": session_id, "text": "run my async analysis"}),
    )
    .await;
    assert!(res["error"].is_null());

    // Wait for both Alice's child report and background command completion wake(s) to land.
    let mut alice_task_entries: Vec<Value> = Vec::new();
    for _ in 0..200 {
        let live = owner.call("session.open", json!({"id": session_id})).await["live"].clone();
        let entries = live["entries"].as_array().unwrap();
        let tasks: Vec<Value> = entries
            .iter()
            .filter(|e| e["entry"]["role"] == "user" && e["entry"]["kind"] == "task")
            .cloned()
            .collect();
        let joined = serde_json::to_string(&tasks).unwrap();
        if joined.contains("Alice child report ready.")
            && joined.contains("alice_cmd_done")
            && live["running"] == false
        {
            alice_task_entries = tasks;
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert!(
        !alice_task_entries.is_empty(),
        "expected async task wake entries for Alice"
    );
    for entry in &alice_task_entries {
        let users = entry["entry"]["for_users"]
            .as_array()
            .expect("task wake entry carries for_users");
        assert!(
            users.iter().any(|u| u == "Alice"),
            "Alice wake entry missing Alice in for_users: {entry}"
        );
    }

    // Now test mixed multi-user wake merging:
    // Alice starts a background command (sleeps 1.4s), immediately followed by Bob starting one (sleeps 0.6s)
    // while parent is paused on Bob's final reply so both completions land in the SAME wake batch!
    world.server.push_for(
        "alice batch job",
        reply(vec![call(
            "exec_command",
            json!({"command": "sleep 1.4; echo MIX_ALICE", "background": true}),
        )]),
    );
    world
        .server
        .push_for("alice batch job", reply(vec![text("Alice batch started.")]));
    world.server.push_for(
        "bob batch job",
        reply(vec![call(
            "exec_command",
            json!({"command": "sleep 0.6; echo MIX_BOB", "background": true}),
        )]),
    );
    world.server.push_for(
        "bob batch job",
        reply(vec![text("Holding turn while both finish…")]).pause_at(Point::Text),
    );
    world
        .server
        .push_for("bob batch job", reply(vec![text("Merged wake handled.")]));

    ws_rpc(
        &mut alice_ws,
        2,
        "session.send",
        json!({"id": session_id, "text": "alice batch job"}),
    )
    .await;
    // Wait until Alice's command is running and turn settles.
    for _ in 0..100 {
        let live = owner.call("session.open", json!({"id": session_id})).await["live"].clone();
        if live["running"] == false && live["entries"].to_string().contains("Alice batch started.")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    ws_rpc(
        &mut bob_ws,
        1,
        "session.send",
        json!({"id": session_id, "text": "bob batch job"}),
    )
    .await;
    world.server.wait_paused(1).await;
    // Wait long enough for BOTH Alice's and Bob's background commands to exit while parent is paused.
    tokio::time::sleep(Duration::from_millis(1600)).await;
    world.server.release();

    let mut merged_found = false;
    for _ in 0..200 {
        let live = owner.call("session.open", json!({"id": session_id})).await["live"].clone();
        for e in live["entries"].as_array().unwrap() {
            if e["entry"]["kind"] == "task" {
                let txt = e["entry"]["text"].as_str().unwrap_or("");
                if txt.contains("MIX_ALICE") && txt.contains("MIX_BOB") {
                    let users: Vec<&str> = e["entry"]["for_users"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter_map(|v| v.as_str())
                        .collect();
                    assert!(
                        users.contains(&"Alice") && users.contains(&"Bob"),
                        "merged wake must contain both Alice and Bob: {users:?}"
                    );
                    merged_found = true;
                    break;
                }
            }
        }
        if merged_found {
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert!(
        merged_found,
        "expected a merged wake entry containing both MIX_ALICE and MIX_BOB with both requesters"
    );

    owner.call("share.stop", json!({})).await;
    assert_eq!(world.server.violations(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn internal_agent_messages_never_create_requests_and_gc_cleans_up() {
    let world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let root = client
        .call("sessions.create", json!({"cwd": world.project()}))
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    client.call("session.open", json!({"id": root})).await;

    // Create a child worker session manually (idle, no Request yet).
    let child = client
        .call(
            "sessions.spawn",
            json!({"parent_id": root, "title": "Worker 3 · Build"}),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Parent orchestrator sends an internal check-in via `send_session`; the child runs a
    // background command AND tries to call `track_request` without an existing linked Request.
    // Neither may create a garbage Request!
    world.server.push_for(
        "check on worker 3",
        reply(vec![call(
            "send_session",
            json!({"id": child, "message": "Internal patrol check-in: run compile now"}),
        )]),
    );
    world.server.push_for(
        "check on worker 3",
        reply(vec![text("Sent patrol check-in.")]),
    );
    world.server.push_for(
        "Internal patrol check-in",
        reply(vec![
            call(
                "exec_command",
                json!({"command": "sleep 30", "background": true, "description": "build firmware"}),
            ),
            call("track_request", json!({"title": "Child Rogue Request"})),
        ]),
    );
    world.server.push_for(
        "Internal patrol check-in",
        reply(vec![text("Child running build.")]),
    );

    client
        .call(
            "session.send",
            json!({"id": root, "text": "check on worker 3"}),
        )
        .await;

    // Wait until the child actually attempted and got rejected on `track_request`
    // and finished its turn with the background command running.
    let mut saw_child_rejection = false;
    for _ in 0..100 {
        let live = client.call("session.open", json!({"id": child})).await["live"].clone();
        let entries = live["entries"].as_array().unwrap();
        let rejected = entries.iter().any(|e| {
            e["entry"]["role"] == "tool_result"
                && e["entry"]["is_error"] == true
                && e["entry"]["output"]
                    .as_str()
                    .unwrap_or("")
                    .contains("only the root/orchestrator session")
        });
        let finished = live["running"] == false
            && live["entries"].to_string().contains("Child running build.");
        if rejected && finished {
            saw_child_rejection = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        saw_child_rejection,
        "child session should have had its rogue track_request rejected and completed its turn"
    );

    // Give any async turn-end hook a moment, then assert zero Requests exist.
    tokio::time::sleep(Duration::from_millis(150)).await;
    let list = client.call("requests.list", json!({})).await;
    assert_eq!(
        list.as_array().unwrap().len(),
        0,
        "internal parent->child send_session and child rogue track_request must create zero requests: {list}"
    );

    // Explicit root Request -> archiving root automatically garbage-collects its Requests.
    world.server.push_for(
        "prepare release",
        reply(vec![call(
            "track_request",
            json!({"title": "**API v2** · `Ready`", "progress": "Setting up API v2"}),
        )]),
    );
    world
        .server
        .push_for("prepare release", reply(vec![text("Tracking API v2.")]));
    client
        .call(
            "session.send",
            json!({"id": root, "text": "prepare release for teammates"}),
        )
        .await;
    for _ in 0..100 {
        let list = client.call("requests.list", json!({})).await;
        if list.as_array().unwrap().len() == 1 {
            // Markdown syntax is stripped cleanly from the Request title.
            assert_eq!(list[0]["title"], "API v2 · Ready");
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(
        client
            .call("requests.list", json!({}))
            .await
            .as_array()
            .unwrap()
            .len(),
        1
    );
    client
        .call("session.archive", json!({"id": root, "archived": true}))
        .await;
    let after_archive = client.call("requests.list", json!({})).await;
    assert_eq!(
        after_archive.as_array().unwrap().len(),
        0,
        "archiving a session must garbage-collect its requests: {after_archive}"
    );
}
