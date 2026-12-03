//! Integration tests for Session Side Chat:
//! - `side.ask`: read-only streaming query inheriting main session prefix (system/tools/history),
//!   per-client isolated, non-blocking during an active main turn, never mutating main history.
//! - `team.send` / `team.list`: persisted human-only side chat, real-time broadcast, 0 model tokens.

mod support;

use std::time::Duration;

use iris::message::Protocol;
use serde_json::{Value, json};
use support::daemon::World;
use support::script::{Point, reply, text};

#[tokio::test(flavor = "multi_thread")]
async fn side_ask_reuses_prefix_isolates_clients_and_never_touches_main_history() {
    let world = World::new(Protocol::Anthropic).await;
    let mut client_a = world.client().await;
    let mut client_b = world.client().await;

    let session_id = client_a
        .call("sessions.create", json!({"cwd": world.project()}))
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    client_a
        .call("session.open", json!({"id": session_id}))
        .await;
    client_b
        .call("session.open", json!({"id": session_id}))
        .await;
    client_a.drop_pending();
    client_b.drop_pending();

    // Turn 1 in main session establishes context.
    world
        .server
        .push(reply(vec![text("Step 2 finished in 42 ms.")]));
    client_a
        .call(
            "session.send",
            json!({"id": session_id, "text": "check step 2"}),
        )
        .await;
    client_a.idle().await;
    let main_entries_before = client_a
        .call("session.open", json!({"id": session_id}))
        .await["live"]["entries"]
        .as_array()
        .unwrap()
        .len();
    let main_req = world.server.bodies()[0].clone();

    // Start a paused Turn 2 in main so we ALSO prove `side.ask` never blocks on a running turn!
    world.server.push_for(
        "long follow-up",
        reply(vec![text("Main turn 2 still streaming.")]).pause_at(Point::Text),
    );
    world.server.push_for(
        "Read-only side question",
        reply(vec![text("Caching skipped the redundant parse.")]),
    );
    client_a
        .call(
            "session.send",
            json!({"id": session_id, "text": "long follow-up"}),
        )
        .await;
    world.server.wait_paused(1).await;

    client_a.drop_pending();
    client_b.drop_pending();

    // Client A sends a read-only `side.ask` with a quote while main Turn 2 is paused mid-stream.
    let res = client_a
        .call(
            "side.ask",
            json!({
                "id": session_id,
                "ask_id": "ask-42",
                "quote": "Step 2 finished in 42 ms.",
                "question": "Why did caching skip parsing?"
            }),
        )
        .await;
    assert_eq!(res["ask_id"], "ask-42");

    let done = client_a
        .wait(|e| e["event"] == "side_ask_done" && e["ask_id"] == "ask-42")
        .await;
    assert_eq!(done["text"], "Caching skipped the redundant parse.");
    assert!(done["error"].is_null());

    // Client B must NEVER receive Client A's private `side_ask` events.
    tokio::time::sleep(Duration::from_millis(100)).await;
    client_b.drop_pending();
    assert!(
        !client_b
            .log
            .iter()
            .any(|e| e["event"] == "side_ask" || e["event"] == "side_ask_done"),
        "private side_ask leaked to another client: {:?}",
        client_b.log
    );

    // Side query sent to the model must keep the exact same system prompt & tools (KV-cache safe)
    // and include Turn 1's main conversation history.
    let side_req = world
        .server
        .bodies_with("Read-only side question")
        .into_iter()
        .next()
        .expect("side request recorded");
    assert_eq!(side_req["system"], main_req["system"]);
    assert_eq!(side_req["tools"], main_req["tools"]);
    assert!(
        side_req["messages"]
            .to_string()
            .contains("Step 2 finished in 42 ms.")
    );

    // Finish main turn 2 and verify side question was NEVER persisted in main session history.
    world.server.release();
    for _ in 0..100 {
        let live = client_a
            .call("session.open", json!({"id": session_id}))
            .await["live"]
            .clone();
        if live["running"] == false {
            let all = live["entries"].to_string();
            assert!(!all.contains("Why did caching skip parsing?"));
            assert!(!all.contains("Caching skipped the redundant parse."));
            assert!(live["entries"].as_array().unwrap().len() > main_entries_before);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // Host-wide Team chat: persisted at host root, shared across all sessions, 0 model requests.
    let requests_before_team = world.server.requests().len();
    let sent = client_a
        .call(
            "team.send",
            json!({"session_id": session_id, "text": "@Bob take Worker 1 sync"}),
        )
        .await;
    assert_eq!(sent["sender"], "Owner");
    assert_eq!(sent["text"], "@Bob take Worker 1 sync");
    assert_eq!(sent["session_id"], session_id);

    let broadcast: Value = client_b
        .wait(|e| e["event"] == "team_chat" && e["message"]["text"] == "@Bob take Worker 1 sync")
        .await;
    assert_eq!(broadcast["message"]["session_id"], session_id);

    // Messages sent without any session_id (e.g. from Map / Requests) share the exact same host room.
    client_b
        .call("team.send", json!({"text": "Copy that, on Worker 1 now"}))
        .await;
    let listed = client_a.call("team.list", json!({})).await;
    let msgs = listed.as_array().unwrap();
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[0]["text"], "@Bob take Worker 1 sync");
    assert_eq!(msgs[0]["session_id"], session_id);
    assert_eq!(msgs[1]["text"], "Copy that, on Worker 1 now");
    assert!(msgs[1].get("session_id").is_none());

    // Team chat must NEVER wake the model (0 token cost).
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(world.server.requests().len(), requests_before_team);
    assert_eq!(world.server.violations(), Vec::<String>::new());
}
