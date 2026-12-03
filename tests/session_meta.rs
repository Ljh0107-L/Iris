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
    // Turn 3: clear the descendant's description with "".
    // Turn 4: attempt the unrelated session -> tool error, then the model replies.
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
        json!({"id": child_id, "description": ""}),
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

    // The descendant rename and explicit empty description clear both land.
    for _ in 0..200 {
        let list = list_sessions(&mut client).await;
        let info = find(&list, &child_id);
        if info["title"] == "Worker 2 · Parser" && info["description"] == "" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let list = list_sessions(&mut client).await;
    let child_info = find(&list, &child_id);
    assert_eq!(child_info["title"], "Worker 2 · Parser");
    assert_eq!(child_info["description"], "");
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

#[tokio::test(flavor = "multi_thread")]
async fn agent_can_delete_descendant_sessions_and_not_self_or_outsiders() {
    let world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let root = start(&mut client, &world).await;

    let child = client
        .call(
            "sessions.spawn",
            json!({"parent_id": root, "title": "Disposable Worker"}),
        )
        .await;
    let child_id = child["id"].as_str().unwrap().to_string();
    let grandchild = client
        .call(
            "sessions.spawn",
            json!({"parent_id": child_id, "title": "Grandchild"}),
        )
        .await;
    let grandchild_id = grandchild["id"].as_str().unwrap().to_string();
    let outsider = start(&mut client, &world).await;

    // 1) Try deleting self -> rejected.
    // 2) Try deleting outsider -> rejected.
    // 3) Delete child -> cascades to grandchild.
    world
        .server
        .push(reply(vec![call("delete_session", json!({"id": root}))]));
    world
        .server
        .push(reply(vec![call("delete_session", json!({"id": outsider}))]));
    world
        .server
        .push(reply(vec![call("delete_session", json!({"id": child_id}))]));
    world.server.push(reply(vec![text("Cleaned up.")]));

    client
        .call(
            "session.send",
            json!({"id": root, "text": "clean up child session"}),
        )
        .await;

    let mut deleted = false;
    for _ in 0..200 {
        let list = list_sessions(&mut client).await;
        if list
            .iter()
            .all(|s| s["id"] != child_id && s["id"] != grandchild_id)
        {
            deleted = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(deleted, "child and grandchild were not cascade-deleted");
    let list = list_sessions(&mut client).await;
    assert!(list.iter().any(|s| s["id"] == root));
    assert!(list.iter().any(|s| s["id"] == outsider));

    // Verify self and outsider attempts were rejected with tool errors.
    for _ in 0..100 {
        let live = client.call("session.open", json!({"id": root})).await["live"].clone();
        if !live["running"].as_bool().unwrap_or(true) {
            let errors: Vec<String> = live["entries"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|e| e["entry"]["role"] == "tool_result" && e["entry"]["is_error"] == true)
                .map(|e| e["entry"]["output"].as_str().unwrap_or("").to_string())
                .collect();
            assert!(
                errors.iter().any(|m| m.contains("current session itself")),
                "{errors:?}"
            );
            assert!(
                errors
                    .iter()
                    .any(|m| m.contains("not a child or descendant")),
                "{errors:?}"
            );
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(world.server.violations(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn older_session_receives_newly_added_builtin_tools_after_reopen() {
    let mut world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let session = start(&mut client, &world).await;
    drop(client);
    world.stop().await;

    // Rewrite the persisted Meta header to strip newer v1.2.1/v1.2.2 tools,
    // simulating a session created by an older Iris binary (e.g. v1.2.0).
    let record_path = world.path(&format!("data/sessions/{session}.jsonl"));
    let raw = std::fs::read_to_string(&record_path).unwrap();
    let mut lines: Vec<String> = raw.lines().map(str::to_string).collect();
    let mut meta: Value = serde_json::from_str(&lines[0]).unwrap();
    meta["tools"].as_array_mut().unwrap().retain(|t| {
        !matches!(
            t["name"].as_str(),
            Some(
                "update_session_meta"
                    | "delete_session"
                    | "cron_create"
                    | "cron_list"
                    | "cron_delete"
            )
        )
    });
    lines[0] = serde_json::to_string(&meta).unwrap();
    std::fs::write(&record_path, format!("{}\n", lines.join("\n"))).unwrap();

    world.start().await;
    let mut client = world.client().await;
    world.server.push(reply(vec![call(
        "update_session_meta",
        json!({"title": "Upgraded Session"}),
    )]));
    world.server.push(reply(vec![text("Upgraded.")]));
    client
        .call(
            "session.send",
            json!({"id": session, "text": "rename yourself"}),
        )
        .await;

    let mut renamed = false;
    for _ in 0..200 {
        let list = list_sessions(&mut client).await;
        if find(&list, &session)["title"] == "Upgraded Session" {
            renamed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(renamed, "older session did not receive update_session_meta");

    // The request sent to the model must declare all newly added built-in tools.
    let sent_tools: Vec<String> = world.server.bodies()[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str().map(str::to_string))
        .collect();
    for expected in [
        "update_session_meta",
        "delete_session",
        "cron_create",
        "cron_list",
        "cron_delete",
    ] {
        assert!(
            sent_tools.iter().any(|name| name == expected),
            "missing upgraded tool `{expected}` in {sent_tools:?}"
        );
    }
    assert_eq!(world.server.violations(), Vec::<String>::new());
}
