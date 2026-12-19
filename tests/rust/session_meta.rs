//! What a session may do to the sessions of its tree: rename itself and its
//! descendants, delete descendants, and as the root move them; and how a
//! conversation of an earlier version is brought up to date when opened.

use std::time::Duration;

use crate::support::daemon::{CHILD, Client, World, spawn_child};
use crate::support::script::{Point, call, reply, text, thinking};
use iris::message::Protocol;
use serde_json::{Value, json};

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

    // A child under root, at rest, and an unrelated root session that the
    // Agent must not be able to rename.
    let child_id = spawn_child(&world, &mut client, &root, "Worker 2 · Parser / Pass 2").await;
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

    let child_id = spawn_child(&world, &mut client, &root, "Disposable Worker").await;
    let grandchild_id = spawn_child(&world, &mut client, &child_id, "Grandchild").await;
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
async fn an_older_session_gets_the_tools_and_the_rules_of_this_version_when_reopened() {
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

    // Rewrite the persisted Meta header as an older Iris wrote it: without the
    // tools added since, with the ones taken away since, and with a system
    // prompt that still says sessions report to each other by themselves.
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
                    | "send_message"
                    | "view_chat"
            )
        )
    });
    for removed in ["send_session", "share_status"] {
        let mut tool = meta["tools"][0].clone();
        tool["name"] = json!(removed);
        meta["tools"].as_array_mut().unwrap().push(tool);
    }
    // Tools that are still there, as an earlier version described them.
    for tool in meta["tools"].as_array_mut().unwrap() {
        match tool["name"].as_str() {
            Some("list_sessions") => tool["parameters"]["properties"] = json!({}),
            Some("spawn_session") => {
                tool["description"] = json!(
                    "Create a child session. Its final reply arrives later as a session report."
                )
            }
            Some("reparent_session") => {
                tool["parameters"]["properties"]["note"] = json!({"type": "string"})
            }
            _ => {}
        }
    }
    let old_system = format!(
        "{}\n- You are told automatically when a background command ends or a child session reports back.\n",
        meta["system"]
            .as_str()
            .unwrap()
            .replace("# Iris operating rules", "# Previous rules")
    );
    meta["system"] = json!(old_system);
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
        "send_message",
        "view_chat",
    ] {
        assert!(
            sent_tools.iter().any(|name| name == expected),
            "missing upgraded tool `{expected}` in {sent_tools:?}"
        );
    }
    // Tools this version took away are no longer offered.
    for removed in ["send_session", "share_status"] {
        assert!(
            sent_tools.iter().all(|name| name != removed),
            "`{removed}` is still offered: {sent_tools:?}"
        );
    }
    // Tools that stayed are described as this version describes them.
    let sent = |name: &str| {
        upgraded["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == name)
            .unwrap_or_else(|| panic!("{name} is not offered"))
            .clone()
    };
    assert!(
        sent("list_sessions")["input_schema"]["properties"]["all"].is_object(),
        "{}",
        sent("list_sessions")
    );
    assert!(
        !sent("spawn_session")["description"]
            .as_str()
            .unwrap()
            .contains("session report"),
        "{}",
        sent("spawn_session")
    );
    assert!(
        sent("reparent_session")["input_schema"]["properties"]
            .get("note")
            .is_none(),
        "{}",
        sent("reparent_session")
    );
    // The system prompt stays as it was written; what changed is said once.
    assert_eq!(
        upgraded["system"]
            .to_string()
            .matches("reports back")
            .count(),
        1
    );
    let told = upgraded["messages"].to_string();
    assert_eq!(told.matches("<iris_rules>").count(), 1);
    assert!(told.contains("check_in_ms=0"));
    assert_eq!(told.matches("<session_rules_updated>").count(), 1, "{told}");
    assert!(
        told.contains("A child's final reply stays in its session"),
        "{told}"
    );

    for _ in 0..200 {
        let live = client.call("session.open", json!({"id": session})).await["live"].clone();
        if live["running"] == false && live.to_string().contains("Upgraded.") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    world.server.push(reply(vec![text("Still here.")]));
    client
        .call("session.send", json!({"id": session, "text": "and again"}))
        .await;
    world.asked(4).await;
    let later = world.server.bodies()[3].clone();
    assert_eq!(
        later["messages"]
            .to_string()
            .matches("<iris_rules>")
            .count(),
        1
    );
    assert_eq!(
        later["messages"]
            .to_string()
            .matches("<session_rules_updated>")
            .count(),
        1,
        "told again: {later}"
    );
    assert!(
        later["tools"]
            .as_array()
            .unwrap()
            .iter()
            .all(|tool| tool["name"] != "send_session")
    );
    assert_eq!(world.server.violations(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn root_can_reparent_running_worker_and_depth_limit_and_permissions_are_enforced() {
    let world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let root = start(&mut client, &world).await;

    // An idle level-1 lead under root, and a chain down to depth 4 (5 levels
    // total: root=0, lead2=1, d2=2, d3=3, leaf=4) to test depth and cycles.
    let lead_id = spawn_child(&world, &mut client, &root, "Team Lead").await;
    let lead2_id = spawn_child(&world, &mut client, &root, "Lead 2").await;
    let d2_id = spawn_child(&world, &mut client, &lead2_id, "Depth 2").await;
    let d3_id = spawn_child(&world, &mut client, &d2_id, "Depth 3").await;
    let leaf_id = spawn_child(&world, &mut client, &d3_id, "Depth 4 Leaf").await;
    let list = list_sessions(&mut client).await;
    assert_eq!(find(&list, &leaf_id)["parent_id"], d3_id.as_str());

    // Depth-4 leaf cannot spawn a depth-5 child (5-level limit: root=0 through leaf=4).
    world.server.push_for(
        CHILD,
        reply(vec![call(
            "spawn_session",
            json!({"title": "Depth 5 Denied", "prompt": "Go deeper."}),
        )]),
    );
    world
        .server
        .push_for(CHILD, reply(vec![text("It was refused.")]));
    let asked = world.server.requests().len();
    client
        .call("session.send", json!({"id": leaf_id, "text": "go deeper"}))
        .await;
    world.asked(asked + 2).await;
    let leaf_live = client.rests(&leaf_id).await;
    let too_deep = leaf_live["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["entry"]["role"] == "tool_result")
        .expect("the spawn was answered");
    assert_eq!(too_deep["entry"]["is_error"], true);
    assert!(
        too_deep["entry"]["output"]
            .as_str()
            .unwrap()
            .contains("maximum session nesting depth (4)"),
        "{too_deep}"
    );
    assert!(
        list_sessions(&mut client)
            .await
            .iter()
            .all(|s| s["title"] != "Depth 5 Denied")
    );

    // A running worker under root, paused mid-reply.
    world.server.push(reply(vec![call(
        "spawn_session",
        json!({"title": "Running Worker", "prompt": "Worker task"}),
    )]));
    world.server.push(reply(vec![text("Started the worker.")]));
    world.server.push_for(
        CHILD,
        reply(vec![text("Worker finished intact.")]).pause_at(Point::Text),
    );
    let asked = world.server.requests().len();
    client
        .call(
            "session.send",
            json!({"id": root, "text": "start a worker"}),
        )
        .await;
    world.server.wait_paused(1).await;
    world.asked(asked + 3).await;
    client.rests(&root).await;
    let list = list_sessions(&mut client).await;
    let worker_id = list
        .iter()
        .find(|s| s["title"] == "Running Worker")
        .expect("worker listed")["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Root executes:
    // 1. Reparent running worker under `lead` (valid, lossless)
    // 2. Attempt cycle: reparent `lead2` under its own descendant `leaf` -> error
    // 3. Attempt exceeding max depth: reparent `lead2` (height 3) under `lead` (depth 1) -> depth 5 -> error
    // 4. Attempt reparenting under depth-4 `leaf` -> depth 5 -> error
    world.server.push(reply(vec![
        call(
            "reparent_session",
            json!({"id": worker_id, "new_parent_id": lead_id}),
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
    let asked = world.server.requests().len();
    client
        .call(
            "session.send",
            json!({"id": root, "text": "reorganize tree"}),
        )
        .await;
    world.asked(asked + 2).await;
    let root_live = client.rests(&root).await;

    // The worker was moved while it went on working.
    let list = list_sessions(&mut client).await;
    let moved = find(&list, &worker_id);
    assert_eq!(
        moved["parent_id"],
        lead_id.as_str(),
        "worker parent_id updated"
    );
    assert_eq!(
        moved["running"], true,
        "worker stayed running uninterrupted"
    );

    // One call went through, saying that nobody was told; the others were refused.
    let results: Vec<(String, bool)> = root_live["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["entry"]["role"] == "tool_result" && e["entry"]["name"] == "reparent_session")
        .map(|e| {
            (
                e["entry"]["output"].as_str().unwrap_or("").to_string(),
                e["entry"]["is_error"] == true,
            )
        })
        .collect();
    assert_eq!(results.len(), 4, "{results:?}");
    assert!(
        !results[0].1 && results[0].0.contains("Neither was told"),
        "{results:?}"
    );
    let errors: Vec<&String> = results
        .iter()
        .filter(|(_, failed)| *failed)
        .map(|(said, _)| said)
        .collect();
    assert_eq!(
        errors.len(),
        3,
        "expected 3 rejected reparent calls: {errors:?}"
    );
    assert!(errors[0].contains("own descendants"), "{errors:?}");
    assert!(errors[1].contains("maximum tree depth"), "{errors:?}");
    assert!(errors[2].contains("maximum tree depth"), "{errors:?}");

    // The worker finishes under its new parent: neither `lead` nor root is
    // told or woken, by the move or by the end of its work.
    let lead_before = client.live(&lead_id).await["entries"]
        .as_array()
        .unwrap()
        .len();
    let asked = world.server.requests().len();
    world.server.release();
    let worker_live = client.rests(&worker_id).await;
    assert!(
        worker_live["entries"]
            .to_string()
            .contains("Worker finished intact.")
    );
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(world.server.requests().len(), asked, "a turn started");
    for id in [&lead_id, &root] {
        let live = client.live(id).await;
        assert!(
            !live["entries"]
                .to_string()
                .contains("Worker finished intact."),
            "{id} was told: {}",
            live["entries"]
        );
    }
    assert_eq!(
        client.live(&lead_id).await["entries"]
            .as_array()
            .unwrap()
            .len(),
        lead_before
    );

    // Non-root session calling reparent_session must be rejected.
    world.server.push_for(
        CHILD,
        reply(vec![call(
            "reparent_session",
            json!({"id": worker_id, "new_parent_id": root}),
        )]),
    );
    world
        .server
        .push_for(CHILD, reply(vec![text("Denied as expected.")]));
    client
        .call(
            "session.send",
            json!({"id": lead_id, "text": "try reparenting as non-root"}),
        )
        .await;
    world.asked(asked + 2).await;
    let lead_live = client.rests(&lead_id).await;
    assert!(
        lead_live["entries"].as_array().unwrap().iter().any(|e| {
            e["entry"]["role"] == "tool_result"
                && e["entry"]["is_error"] == true
                && e["entry"]["output"]
                    .as_str()
                    .unwrap_or("")
                    .contains("only the root session")
        }),
        "non-root reparent_session was not rejected: {}",
        lead_live["entries"]
    );
    assert_eq!(world.server.violations(), Vec::<String>::new());
}
