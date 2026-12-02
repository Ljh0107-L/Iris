//! The Agent can rename its own session and descendant sessions via
//! `update_session_meta`, while unrelated sessions are rejected.

mod support;

use std::time::Duration;

use iris::message::Protocol;
use serde_json::{Value, json};
use support::daemon::{Client, World};
use support::script::{call, reply, text};

async fn start(client: &mut Client, world: &World) -> String {
    let info = client
        .call("sessions.create", json!({"cwd": world.project()}))
        .await;
    let id = info["id"].as_str().unwrap().to_string();
    client.call("session.open", json!({"id": id})).await;
    client.drop_pending();
    id
}

async fn list_sessions(client: &mut Client) -> Vec<Value> {
    client
        .call("sessions.list", json!({}))
        .await
        .as_array()
        .unwrap()
        .clone()
}

fn find<'a>(list: &'a [Value], id: &str) -> &'a Value {
    list.iter().find(|s| s["id"] == id).expect("session listed")
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_can_rename_itself_and_descendant_sessions() {
    let world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let root = start(&mut client, &world).await;

    // A child under root (created from the panel/RPC, no prompt -> idle), and an
    // unrelated root session that the Agent must not be able to rename.
    let child = client
        .call(
            "sessions.spawn",
            json!({"parent_id": root, "title": "Worker 2 · Parser / Pass 2", "description": "long auto summary"}),
        )
        .await;
    let child_id = child["id"].as_str().unwrap().to_string();
    let other = client
        .call("sessions.create", json!({"cwd": world.project()}))
        .await;
    let other_id = other["id"].as_str().unwrap().to_string();
    client.call("session.open", json!({"id": other_id})).await;
    client.drop_pending();

    // Turn 1: rename this session (no id). Turn 2: rename the descendant.
    // Turn 3: attempt the unrelated session -> tool error, then the model replies.
    world.server.push(reply(vec![call(
        "update_session_meta",
        json!({"title": "Workspace", "description": "The main orchestration session"}),
    )]));
    world.server.push(reply(vec![call(
        "update_session_meta",
        json!({"id": child_id, "title": "Worker 2 · Parser", "description": "parser pass 2"}),
    )]));
    world.server.push(reply(vec![call(
        "update_session_meta",
        json!({"id": other_id, "title": "Hijacked"}),
    )]));
    world.server.push(reply(vec![text("Renamed what I may.")]));

    client
        .call(
            "session.send",
            json!({"id": root, "text": "rename the sessions to short titles"}),
        )
        .await;

    // The self rename lands.
    for _ in 0..200 {
        let list = list_sessions(&mut client).await;
        if find(&list, &root)["title"] == "Workspace" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let list = list_sessions(&mut client).await;
    let root_info = find(&list, &root);
    assert_eq!(root_info["title"], "Workspace");
    assert_eq!(root_info["description"], "The main orchestration session");
    assert_eq!(root_info["renamed"], true);

    // The descendant rename lands while the child exists.
    for _ in 0..200 {
        let list = list_sessions(&mut client).await;
        if find(&list, &child_id)["title"] == "Worker 2 · Parser" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let list = list_sessions(&mut client).await;
    let child_info = find(&list, &child_id);
    assert_eq!(child_info["title"], "Worker 2 · Parser");
    assert_eq!(child_info["description"], "parser pass 2");
    assert_eq!(child_info["parent_id"], root);

    // The unrelated session is untouched by the rejected call.
    let other_info = find(&list, &other_id);
    assert_ne!(other_info["title"], "Hijacked");

    // The rejected tool call was recorded as an error result in the root transcript.
    let mut saw_rejection = false;
    for _ in 0..100 {
        let live = client.call("session.open", json!({"id": root})).await["live"].clone();
        let entries = live["entries"].as_array().unwrap();
        if entries.iter().any(|e| {
            e["entry"]["role"] == "tool_result"
                && e["entry"]["is_error"] == true
                && e["entry"]["output"]
                    .as_str()
                    .unwrap_or("")
                    .contains("not this session or a descendant")
        }) {
            saw_rejection = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        saw_rejection,
        "the out-of-tree rename was not rejected as a tool error"
    );

    assert_eq!(world.server.violations(), Vec::<String>::new());
}
