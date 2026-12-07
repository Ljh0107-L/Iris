//! The Agent can rename its own session and descendant sessions via
//! `update_session_meta`, while unrelated sessions are rejected.

mod support;

use std::time::Duration;

use iris::message::Protocol;
use serde_json::{Value, json};
use support::daemon::{Client, World};
use support::script::{Point, call, reply, text, thinking};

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
            json!({"parent_id": root, "title": "Worker 2 · Parser / Pass 2"}),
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
        json!({"title": "Main"}),
    )]));
    world.server.push(reply(vec![call(
        "update_session_meta",
        json!({"id": child_id, "title": "Worker 2 · Parser"}),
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
        if find(&list, &root)["title"] == "Main" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let list = list_sessions(&mut client).await;
    let root_info = find(&list, &root);
    assert_eq!(root_info["title"], "Main");
    assert_eq!(root_info["renamed"], true);

    // The descendant rename lands.
    for _ in 0..200 {
        let list = list_sessions(&mut client).await;
        let info = find(&list, &child_id);
        if info["title"] == "Worker 2 · Parser" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let list = list_sessions(&mut client).await;
    let child_info = find(&list, &child_id);
    assert_eq!(child_info["title"], "Worker 2 · Parser");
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
    // A reply with signed thinking, made before the tools change.
    world
        .server
        .push(reply(vec![thinking("old plan"), text("Noted.")]));
    client
        .call("session.send", json!({"id": session, "text": "remember"}))
        .await;
    for _ in 0..200 {
        let live = client.call("session.open", json!({"id": session})).await["live"].clone();
        if live["running"] == false && live.to_string().contains("Noted.") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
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

    // The request sent to the model must declare all newly added built-in tools,
    // and must not send back the thinking signed under the old list.
    let upgraded = world.server.bodies()[1].clone();
    assert!(upgraded.to_string().contains("Noted."));
    assert!(!upgraded.to_string().contains("old plan"), "{upgraded}");
    let sent_tools: Vec<String> = upgraded["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str().map(str::to_string))
        .collect();
    for expected in [
        "update_session_meta",
        "delete_session",
        "reparent_session",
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

#[tokio::test(flavor = "multi_thread")]
async fn root_can_reparent_running_worker_and_depth_limit_and_permissions_are_enforced() {
    let world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let root = start(&mut client, &world).await;

    // Create a running worker under root (paused mid-reply) and an idle level-1 lead under root.
    world.server.push_for(
        "Worker task",
        reply(vec![text("Worker finished intact.")]).pause_at(Point::Text),
    );
    let worker = client
        .call(
            "sessions.spawn",
            json!({"parent_id": root, "title": "Running Worker", "prompt": "Worker task"}),
        )
        .await;
    let worker_id = worker["id"].as_str().unwrap().to_string();
    world.server.wait_paused(1).await;

    let lead = client
        .call(
            "sessions.spawn",
            json!({"parent_id": root, "title": "Team Lead"}),
        )
        .await;
    let lead_id = lead["id"].as_str().unwrap().to_string();

    // Create a chain down to depth 4 (5 levels total: root=0, d1=1, d2=2, d3=3, leaf=4)
    // to test depth > 4 and cycle rejections.
    let lead2 = client
        .call(
            "sessions.spawn",
            json!({"parent_id": root, "title": "Lead 2"}),
        )
        .await;
    let lead2_id = lead2["id"].as_str().unwrap().to_string();
    let d2 = client
        .call(
            "sessions.spawn",
            json!({"parent_id": lead2_id, "title": "Depth 2"}),
        )
        .await;
    let d2_id = d2["id"].as_str().unwrap().to_string();
    let d3 = client
        .call(
            "sessions.spawn",
            json!({"parent_id": d2_id, "title": "Depth 3"}),
        )
        .await;
    let d3_id = d3["id"].as_str().unwrap().to_string();
    let leaf = client
        .call(
            "sessions.spawn",
            json!({"parent_id": d3_id, "title": "Depth 4 Leaf"}),
        )
        .await;
    let leaf_id = leaf["id"].as_str().unwrap().to_string();

    // Depth-4 leaf cannot spawn a depth-5 child (5-level limit: root=0 through leaf=4).
    let too_deep = client
        .request(
            "sessions.spawn",
            json!({"parent_id": leaf_id, "title": "Depth 5 Denied"}),
        )
        .await;
    assert!(too_deep.is_err(), "depth 5 spawn must be rejected");
    assert!(
        too_deep
            .unwrap_err()
            .contains("maximum session nesting depth (4)"),
        "expected depth limit error"
    );

    // Root executes:
    // 1. Reparent running worker under `lead` (valid, lossless)
    // 2. Attempt cycle: reparent `lead2` under its own descendant `leaf` -> error
    // 3. Attempt exceeding max depth: reparent `lead2` (height 3) under `lead` (depth 1) -> depth 5 -> error
    // 4. Attempt reparenting under depth-4 `leaf` -> depth 5 -> error
    world.server.push(reply(vec![
        call(
            "reparent_session",
            json!({"id": worker_id, "new_parent_id": lead_id, "note": "Take over running worker"}),
        ),
        call(
            "reparent_session",
            json!({"id": lead2_id, "new_parent_id": leaf_id}),
        ),
        call(
            "reparent_session",
            json!({"id": lead2_id, "new_parent_id": lead_id}),
        ),
        call(
            "reparent_session",
            json!({"id": worker_id, "new_parent_id": leaf_id}),
        ),
    ]));
    world.server.push(reply(vec![text("Reorganized.")]));
    // When the moved worker finishes, its report wakes `lead` (NOT `root`), and lead replies.
    world.server.push_for(
        "Take over running worker",
        reply(vec![text("Lead received worker report.")]),
    );
    world.server.push_for(
        "Lead received worker report",
        reply(vec![text("Root heard from lead.")]),
    );

    client
        .call(
            "session.send",
            json!({"id": root, "text": "reorganize tree"}),
        )
        .await;

    // Wait for root's turn to finish and verify worker was reparented while still running.
    for _ in 0..200 {
        let live = client.call("session.open", json!({"id": root})).await["live"].clone();
        if live["running"] == false
            && live["entries"]
                .as_array()
                .is_some_and(|e| e.iter().any(|r| r["entry"]["role"] == "tool_result"))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let list = list_sessions(&mut client).await;
    let moved = find(&list, &worker_id);
    assert_eq!(moved["parent_id"], lead_id, "worker parent_id updated");
    assert_eq!(
        moved["running"], true,
        "worker stayed running uninterrupted"
    );

    // Verify invalid reparent attempts returned tool errors.
    let root_entries = client.call("session.open", json!({"id": root})).await["live"]["entries"]
        .as_array()
        .unwrap()
        .clone();
    let errors: Vec<String> = root_entries
        .iter()
        .filter(|e| e["entry"]["role"] == "tool_result" && e["entry"]["is_error"] == true)
        .map(|e| e["entry"]["output"].as_str().unwrap_or("").to_string())
        .collect();
    assert_eq!(
        errors.len(),
        3,
        "expected 3 rejected reparent calls: {errors:?}"
    );
    assert!(errors[0].contains("own descendants"), "{errors:?}");
    assert!(errors[1].contains("maximum tree depth"), "{errors:?}");
    assert!(errors[2].contains("maximum tree depth"), "{errors:?}");

    // Release the running worker: its report must arrive at `lead` (along with handoff note).
    world.server.release();
    let mut lead_got_report = false;
    for _ in 0..200 {
        let lead_live = client.call("session.open", json!({"id": lead_id})).await["live"].clone();
        let entries_str = lead_live["entries"].to_string();
        if entries_str.contains("Worker finished intact.")
            && entries_str.contains("Take over running worker")
            && lead_live["running"] == false
        {
            lead_got_report = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(
        lead_got_report,
        "new parent lead did not receive reparent handoff + worker report"
    );

    // Non-root session calling reparent_session must be rejected.
    world.server.push_for(
        "try reparenting as non-root",
        reply(vec![call(
            "reparent_session",
            json!({"id": worker_id, "new_parent_id": root}),
        )]),
    );
    world.server.push_for(
        "only the root session",
        reply(vec![text("Denied as expected.")]),
    );
    world.server.push_fallback(reply(vec![text("ok")]));
    client
        .call(
            "session.send",
            json!({"id": lead_id, "text": "try reparenting as non-root"}),
        )
        .await;
    let mut non_root_rejected = false;
    for _ in 0..200 {
        let lead_live = client.call("session.open", json!({"id": lead_id})).await["live"].clone();
        if lead_live["entries"].as_array().unwrap().iter().any(|e| {
            e["entry"]["role"] == "tool_result"
                && e["entry"]["is_error"] == true
                && e["entry"]["output"]
                    .as_str()
                    .unwrap_or("")
                    .contains("only the root session")
        }) {
            non_root_rejected = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(
        non_root_rejected,
        "non-root reparent_session was not rejected"
    );
    assert_eq!(world.server.violations(), Vec::<String>::new());
}
