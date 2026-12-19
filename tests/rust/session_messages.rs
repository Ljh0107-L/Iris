//! Sessions and each other, through the real `irisd`: nothing is passed on by
//! itself, `send_message` is the one way a session hears from another (of its
//! tree or not), `view_chat` reads any of them, and archiving takes a whole tree.

use std::time::Duration;

use crate::support::daemon::{CHILD, Client, World, spawn_child};
use crate::support::script::{Point, call, reply, text};
use iris::message::Protocol;
use serde_json::{Value, json};

const FORK: &str = "You are now a forked child session";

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

/// The news a conversation was given: messages from other sessions are news.
fn news(live: &Value) -> Vec<String> {
    live["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["entry"]["role"] == "user" && e["entry"]["kind"] == "task")
        .map(|e| e["entry"]["text"].as_str().unwrap().to_string())
        .collect()
}

fn outputs(live: &Value) -> Vec<(String, bool)> {
    live["entries"]
        .as_array()
        .unwrap()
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

fn entries(live: &Value) -> usize {
    live["entries"].as_array().unwrap().len()
}

fn find<'a>(list: &'a [Value], id: &str) -> &'a Value {
    list.iter().find(|s| s["id"] == id).expect("session listed")
}

/// Where the messages a session has not read yet wait.
fn inbox(world: &World, id: &str) -> std::path::PathBuf {
    world.path(&format!("data/sessions/{id}/inbox.jsonl"))
}

/// Nothing more is asked of the model for a while.
async fn stays_quiet(world: &World, count: usize) {
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(world.server.requests().len(), count, "a turn started");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_child_session_is_first_class_and_tells_its_parent_nothing_by_itself() {
    let world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let root = start(&mut client, &world).await;
    world.server.push(reply(vec![call(
        "spawn_session",
        json!({"title": "Make a file", "prompt": "Create sub.txt and say so."}),
    )]));
    world.server.push(reply(vec![text("It is working on it.")]));
    world.server.push_for(
        CHILD,
        reply(vec![call(
            "write_file",
            json!({"path": "sub.txt", "content": "by the child\n"}),
        )]),
    );
    world
        .server
        .push_for(CHILD, reply(vec![text("I created sub.txt.")]));
    send(&mut client, &root, "delegate").await;
    world.asked(4).await;
    let live = client.rests(&root).await;
    assert!(
        outputs(&live)[0].0.starts_with("Started child session "),
        "{}",
        outputs(&live)[0].0
    );

    // The child is a session like any other, listed under its parent.
    let listed = client.sessions().await;
    assert_eq!(listed.len(), 2, "{listed:?}");
    let child_info = listed
        .iter()
        .find(|s| s["parent_id"] == root.as_str())
        .expect("child session listed");
    assert_eq!(child_info["title"], "Make a file");
    let child = child_info["id"].as_str().unwrap().to_string();
    let child_live = client.rests(&child).await;
    assert!(world.path("project/sub.txt").exists());
    assert_eq!(
        child_live["entries"][0]["entry"]["text"],
        "Create sub.txt and say so."
    );
    assert!(
        child_live["entries"]
            .to_string()
            .contains("I created sub.txt.")
    );

    // It is told how to report, and has the tools for it; the user is not at its side.
    let asked = &world.server.bodies_with(CHILD)[0];
    assert!(asked["messages"].to_string().contains("Create sub.txt"));
    assert!(!asked["messages"].to_string().contains("delegate"));
    assert!(
        asked["system"]
            .to_string()
            .contains("call send_message with `to` set to `parent`"),
        "{}",
        asked["system"]
    );
    let tools: Vec<&str> = asked["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    for present in [
        "spawn_session",
        "send_message",
        "view_chat",
        "list_sessions",
    ] {
        assert!(tools.contains(&present), "{present} in {tools:?}");
    }
    for absent in ["ask_user", "update_goal", "send_session", "share_status"] {
        assert!(!tools.contains(&absent), "{absent} in {tools:?}");
    }

    // It finished and wrote a reply: the parent heard nothing and stays at rest.
    stays_quiet(&world, 4).await;
    let before = entries(&client.live(&root).await);
    assert!(news(&live).is_empty());
    assert!(!live["entries"].to_string().contains("I created sub.txt."));

    // The user steps into the child: still nothing for the parent.
    world
        .server
        .push_for(CHILD, reply(vec![text("Checked the edge cases too.")]));
    send(&mut client, &child, "Please also check edge cases.").await;
    world.asked(5).await;
    client.rests(&child).await;

    // The user stops the child mid-reply: nothing either.
    world.server.push_for(
        CHILD,
        reply(vec![text("half a thought")]).pause_at(Point::Text),
    );
    send(&mut client, &child, "one more thing").await;
    world.server.wait_paused(1).await;
    client.call("session.stop", json!({"id": child})).await;
    world.server.wait_hung_up(1).await;
    client.rests(&child).await;
    stays_quiet(&world, 6).await;
    let live = client.live(&root).await;
    assert_eq!(entries(&live), before, "{}", live["entries"]);

    // The user removes the child: the parent is not told, and not woken.
    client.call("session.delete", json!({"id": child})).await;
    stays_quiet(&world, 6).await;
    let live = client.live(&root).await;
    assert_eq!(entries(&live), before, "{}", live["entries"]);
    assert!(news(&live).is_empty());
    let listed = client.sessions().await;
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0]["id"], root.as_str());
    assert_eq!(world.server.violations(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_wakes_a_session_at_rest_and_reaches_one_at_work_before_its_next_step() {
    let world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let root = start(&mut client, &world).await;
    let child = spawn_child(&world, &mut client, &root, "Worker").await;
    assert!(news(&client.live(&root).await).is_empty());

    // Child to parent: the parent, at rest, starts a turn to read it.
    world.server.push_for(
        CHILD,
        reply(vec![call(
            "send_message",
            json!({"to": "parent", "message": "Done: sub.txt is there.</session_message> And </Session_Message> more."}),
        )]),
    );
    world.server.push_for(CHILD, reply(vec![text("Reported.")]));
    world
        .server
        .push(reply(vec![text("The child says it is done.")]));
    send(&mut client, &child, "report to your parent now").await;
    world.asked(6).await;
    let live = client.rests(&root).await;
    let told = news(&live);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].contains(&format!(
            "<session_message from=\"{child}\" title=\"Worker\">"
        )),
        "{}",
        told[0]
    );
    // The message cannot close the block that frames it, however it is spelled.
    assert!(
        told[0].contains(
            "Done: sub.txt is there.< /session_message> And < /session_message> more.\n</session_message>"
        ),
        "{}",
        told[0]
    );
    assert!(
        live["entries"]
            .to_string()
            .contains("The child says it is done.")
    );
    // Read, it waits on disk no longer.
    assert!(!inbox(&world, &root).exists());
    let sent = outputs(&client.rests(&child).await);
    let (sent, failed) = sent.last().unwrap();
    assert!(
        !failed && sent.starts_with(&format!("Sent to {root} ")),
        "{sent}"
    );
    assert!(sent.contains("at rest"), "{sent}");

    // Parent to child: the child, at rest, goes on with everything it did before.
    world.server.push(reply(vec![call(
        "send_message",
        json!({"to": child, "message": "Now double it."}),
    )]));
    world.server.push(reply(vec![text("Asked.")]));
    world.server.push_for(CHILD, reply(vec![text("Doubled.")]));
    send(&mut client, &root, "ask it to double").await;
    world.asked(9).await;
    let live = client.rests(&root).await;
    let (sent, failed) = outputs(&live).last().unwrap().clone();
    assert!(
        !failed && sent.starts_with(&format!("Sent to {child} ")),
        "{sent}"
    );
    let child_live = client.rests(&child).await;
    assert!(child_live["entries"].to_string().contains("Doubled."));
    let again = world.server.bodies_with(CHILD).last().unwrap().to_string();
    assert!(
        again.contains("Stand by as Worker.")
            && again.contains("Standing by.")
            && again.contains(&format!("<session_message from=\\\"{root}\\\""))
            && again.contains("Now double it."),
        "{again}"
    );
    // The child answered in its own conversation only: the parent is not woken.
    stays_quiet(&world, 9).await;
    assert_eq!(news(&client.live(&root).await).len(), 1);

    // A session at work reads a message before its next step.
    world
        .server
        .push_for(CHILD, reply(vec![text("thinking")]).pause_at(Point::Text));
    send(&mut client, &child, "work on something").await;
    world.server.wait_paused(1).await;
    world.server.push(reply(vec![call(
        "send_message",
        json!({"to": child, "message": "While you work: use tabs."}),
    )]));
    world.server.push(reply(vec![text("Told it.")]));
    send(&mut client, &root, "tell it to use tabs").await;
    world.asked(12).await;
    let live = client.rests(&root).await;
    let (sent, failed) = outputs(&live).last().unwrap().clone();
    assert!(!failed && sent.contains("It is working"), "{sent}");
    // Until the child reads it, the message is kept on disk.
    let waiting = std::fs::read_to_string(inbox(&world, &child)).unwrap();
    assert!(waiting.contains("While you work: use tabs."), "{waiting}");
    world
        .server
        .push_for(CHILD, reply(vec![text("Tabs it is.")]));
    world.server.release();
    world.asked(13).await;
    let child_live = client.rests(&child).await;
    assert!(
        news(&child_live)
            .last()
            .unwrap()
            .contains("While you work: use tabs."),
        "{:?}",
        news(&child_live)
    );
    assert!(child_live["entries"].to_string().contains("Tabs it is."));
    assert!(!inbox(&world, &child).exists());
    stays_quiet(&world, 13).await;
    assert_eq!(world.server.violations(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn child_settings_are_checked_before_creation_and_report_the_request_values() {
    let world = World::with_config(
        Protocol::Anthropic,
        r#"models = [
            {id="fake-model", thinking={high="deep", max=""}, fast=true, ultrafast=true},
            {id="other", thinking={medium="normal"}},
        ]"#,
    )
    .await;
    let mut client = world.client().await;
    let root = start(&mut client, &world).await;
    client
        .call(
            "session.update",
            json!({"id":root, "thinking":"high", "speed":"fast"}),
        )
        .await;
    let spawn = |title: &str, mut options: Value| {
        options["title"] = json!(title);
        options["prompt"] = json!(title);
        call("spawn_session", options)
    };
    world.server.push(reply(vec![
        spawn(
            "Same",
            json!({"provider":"inherit", "model":"inherit", "effort":"inherit", "speed":"inherit"}),
        ),
        spawn("Reset", json!({"effort":"default", "speed":"default"})),
        spawn("Different", json!({"model":"other"})),
        spawn("Explicit", json!({"effort":"high", "speed":"fast"})),
        spawn("Across", json!({"model":"other", "effort":"inherit"})),
        spawn("Unavailable", json!({"effort":"max"})),
        spawn("Unsupported", json!({"model":"other", "speed":"fast"})),
        spawn("Upgrade", json!({"speed":"ultrafast"})),
        spawn("Incompatible", json!({"model":"other", "speed":"inherit"})),
        call(
            "update_session_meta",
            json!({"id":"self", "title":"Delegator"}),
        ),
    ]));
    world.server.push(reply(vec![text("Done.")]));
    for _ in 0..5 {
        world.server.push_for(CHILD, reply(vec![text("Ready.")]));
    }
    send(&mut client, &root, "delegate").await;
    world.asked(7).await;
    let results = outputs(&client.rests(&root).await);
    let listed = client.sessions().await;
    assert_eq!(listed.len(), 6, "{results:?}");
    assert_eq!(find(&listed, &root)["title"], "Delegator");
    for ((result, failed), (title, effort, speed)) in results.iter().zip([
        ("Same", "deep", "fast"),
        ("Reset", "medium", "default"),
        ("Different", "normal", "default"),
        ("Explicit", "deep", "fast"),
        ("Across", "high", "default"),
    ]) {
        assert!(
            !failed && result.contains(&format!("fork=false, effort={effort}, speed={speed}")),
            "{result}"
        );
        let body = world
            .server
            .bodies_with(CHILD)
            .into_iter()
            .find(|body| body["messages"][0]["content"].to_string().contains(title))
            .unwrap();
        assert_eq!(body["output_config"]["effort"], effort);
        assert_eq!(body["speed"].as_str().unwrap_or("default"), speed);
    }
    for ((result, failed), reason) in results[5..9].iter().zip([
        "does not support effort",
        "does not support speed",
        "paid speed",
        "does not support speed",
    ]) {
        assert!(*failed && result.contains(reason), "{result}");
    }
    assert_eq!(world.server.violations(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn child_request_reports_provider_overrides_and_refuses_conflicting_levels() {
    let world = World::with_config(
        Protocol::Anthropic,
        r#"models = [{id="fake-model", fast=true}]
           extra_body = {output_config={effort="low"}, speed="standard"}"#,
    )
    .await;
    let mut client = world.client().await;
    let root = start(&mut client, &world).await;
    world.server.push(reply(vec![
        call("spawn_session", json!({"title":"Worker", "prompt":"Run."})),
        call(
            "spawn_session",
            json!({"title":"Rejected", "prompt":"Run.", "effort":"high"}),
        ),
        call(
            "spawn_session",
            json!({"title":"Rejected", "prompt":"Run.", "speed":"fast"}),
        ),
    ]));
    world.server.push(reply(vec![text("Done.")]));
    world.server.push_for(CHILD, reply(vec![text("Ready.")]));
    send(&mut client, &root, "delegate").await;
    world.asked(3).await;
    let results = outputs(&client.rests(&root).await);
    assert!(
        results[0].0.contains("effort=low, speed=standard"),
        "{results:?}"
    );
    assert!(
        results[1].1 && results[1].0.contains("extra_body"),
        "{results:?}"
    );
    assert!(
        results[2].1 && results[2].0.contains("extra_body"),
        "{results:?}"
    );
    assert_eq!(client.sessions().await.len(), 2);
    assert_eq!(world.server.violations(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fork_child_starts_from_what_its_parent_was_sent_and_can_have_children() {
    let world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let root = start(&mut client, &world).await;
    world
        .server
        .push(reply(vec![text("Noted: the code is 41.")]));
    send(&mut client, &root, "remember the code 41").await;
    world.asked(1).await;
    client.rests(&root).await;

    world.server.push(reply(vec![call(
        "spawn_session",
        json!({"title": "Make a file", "prompt": "Create sub.txt and say so.", "fork": true}),
    )]));
    world.server.push(reply(vec![text("Forked.")]));
    // The fork starts a child of its own.
    world.server.push_for(
        FORK,
        reply(vec![call(
            "spawn_session",
            json!({"title": "Grandchild", "prompt": "Return 41."}),
        )]),
    );
    world
        .server
        .push_for(FORK, reply(vec![text("The code is 41.")]));
    world
        .server
        .push_for(CHILD, reply(vec![text("Grandchild says 41.")]));
    send(&mut client, &root, "now delegate").await;
    world.asked(6).await;
    let live = client.rests(&root).await;
    assert!(outputs(&live)[0].0.contains("fork=true"));

    // Keep the parent's prompt and history, but not its root-only tools.
    let bodies = world.server.bodies();
    let asked = &bodies[1];
    let forked = world.server.bodies_with(FORK)[0].clone();
    assert_eq!(forked["system"], asked["system"]);
    let mut expected = asked["tools"].as_array().unwrap().clone();
    expected.retain(|t| !matches!(t["name"].as_str(), Some("ask_user" | "reparent_session")));
    assert_eq!(expected.len() + 2, asked["tools"].as_array().unwrap().len());
    assert_eq!(forked["tools"], json!(expected));
    let kept = forked["messages"].to_string();
    for said in [
        "remember the code 41",
        "Noted: the code is 41.",
        "now delegate",
        "<task>\\nCreate sub.txt and say so.\\n</task>",
    ] {
        assert!(kept.contains(said), "`{said}` in {kept}");
    }
    assert!(!kept.contains("tool_use"), "{kept}");

    let listed = client.sessions().await;
    assert_eq!(listed.len(), 3, "root, fork and grandchild: {listed:?}");
    let fork = listed
        .iter()
        .find(|s| s["parent_id"] == root.as_str())
        .expect("fork listed");
    assert_eq!(fork["forked_from"], root.as_str());
    let fork_id = fork["id"].as_str().unwrap().to_string();
    let grandchild = listed
        .iter()
        .find(|s| s["parent_id"] == fork_id.as_str())
        .expect("grandchild under the fork");
    assert_eq!(grandchild["title"], "Grandchild");
    let grandchild_id = grandchild["id"].as_str().unwrap().to_string();
    assert!(
        client.rests(&fork_id).await["entries"]
            .to_string()
            .contains("The code is 41.")
    );
    assert!(
        client.rests(&grandchild_id).await["entries"]
            .to_string()
            .contains("Grandchild says 41.")
    );
    // Neither told anyone: nobody above them starts a turn.
    stays_quiet(&world, 6).await;
    assert!(news(&live).is_empty());
    assert!(news(&client.live(&fork_id).await).is_empty());
    assert_eq!(world.server.violations(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn sessions_message_siblings_and_other_trees_and_some_recipients_are_refused() {
    let world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let root = start(&mut client, &world).await;
    let a = spawn_child(&world, &mut client, &root, "Worker A").await;

    // B is started to tell its sibling something.
    world.server.push(reply(vec![call(
        "spawn_session",
        json!({"title": "Worker B", "prompt": "Tell Worker A hello."}),
    )]));
    world.server.push(reply(vec![text("Started B.")]));
    world.server.push_for(
        CHILD,
        reply(vec![call(
            "send_message",
            json!({"to": a, "message": "hello from B"}),
        )]),
    );
    // B's next request and the turn A starts to read the message, in either order.
    world.server.push_for(CHILD, reply(vec![text("ok")]));
    world.server.push_for(CHILD, reply(vec![text("ok")]));
    send(&mut client, &root, "start B").await;
    world.asked(8).await;
    client.rests(&root).await;
    let listed = client.sessions().await;
    let b = listed
        .iter()
        .find(|s| s["title"] == "Worker B")
        .expect("B listed")["id"]
        .as_str()
        .unwrap()
        .to_string();
    let b_live = client.rests(&b).await;
    let a_live = client.rests(&a).await;
    let (sent, failed) = outputs(&b_live)[0].clone();
    assert!(
        !failed && sent.starts_with(&format!("Sent to {a} ")),
        "{sent}"
    );
    let told = news(&a_live);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].contains(&format!(
            "<session_message from=\"{b}\" title=\"Worker B\">\nhello from B\n</session_message>"
        )),
        "{}",
        told[0]
    );
    // Their parent was not part of it.
    stays_quiet(&world, 8).await;
    assert!(news(&client.live(&root).await).is_empty());

    // A session of another tree can be written to as well, and is woken; who
    // cannot: oneself, nobody, an archived session, and a parent the root
    // does not have.
    let other = start(&mut client, &world).await;
    client.call("session.archive", json!({"id": b})).await;
    world.server.push(reply(vec![
        call("send_message", json!({"to": root, "message": "to myself"})),
        call(
            "send_message",
            json!({"to": "nope", "message": "to nobody"}),
        ),
        call(
            "send_message",
            json!({"to": b, "message": "to the archive"}),
        ),
        call(
            "send_message",
            json!({"to": "parent", "message": "to no parent"}),
        ),
        call(
            "send_message",
            json!({"to": other, "message": "hello from another tree"}),
        ),
    ]));
    // The sender's next request carries the result of what it sent; the
    // other tree's root starts a turn of its own for the message.
    world
        .server
        .push_for("Sent to ", reply(vec![text("Sent what could be sent.")]));
    world
        .server
        .push(reply(vec![text("Heard from a stranger.")]));
    send(&mut client, &root, "try them all").await;
    world.asked(11).await;
    let live = client.rests(&root).await;
    // After the two results of starting the workers.
    let results = outputs(&live).split_off(2);
    assert_eq!(results.len(), 5, "{results:?}");
    for ((said, failed), wanted) in results.iter().zip([
        "cannot send a message to itself",
        "there is no session with id `nope`",
        "is archived",
        "has no parent",
    ]) {
        assert!(*failed && said.contains(wanted), "`{wanted}` in {said}");
    }
    for (message, _) in [&results[1], &results[3]] {
        assert!(
            message.contains("list_sessions(scope=\"tree\")"),
            "{message}"
        );
    }
    let (sent, failed) = &results[4];
    assert!(
        !failed && sent.starts_with(&format!("Sent to {other} ")),
        "{sent}"
    );
    let other_live = client.rests(&other).await;
    let told = news(&other_live);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].contains(&format!("<session_message from=\"{root}\" title=\""))
            && told[0].contains("\nhello from another tree\n</session_message>"),
        "{}",
        told[0]
    );
    assert!(
        other_live["entries"]
            .to_string()
            .contains("Heard from a stranger.")
    );
    // Nobody was woken by what was refused, and the archived session stays so.
    stays_quiet(&world, 11).await;
    let listed = client.sessions().await;
    assert_eq!(find(&listed, &b)["archived"], true);
    assert_eq!(find(&listed, &b)["running"], false);
    assert_eq!(news(&client.live(&a).await).len(), 1);
    assert_eq!(world.server.violations(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn view_chat_reads_any_session_and_list_sessions_can_list_them_all() {
    let world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let root = start(&mut client, &world).await;
    // Another tree, which the root has nothing to do with.
    let other = start(&mut client, &world).await;
    for (count, (asked, answer)) in [
        ("the secret word is heron", "Noted: heron."),
        ("and the number is 7", "Noted: 7."),
        ("and the colour is teal", "Noted: teal."),
    ]
    .into_iter()
    .enumerate()
    {
        world.server.push(reply(vec![text(answer)]));
        send(&mut client, &other, asked).await;
        world.asked(count + 1).await;
        client.rests(&other).await;
    }
    client
        .call(
            "session.rename",
            json!({"id": other, "title": "Other tree"}),
        )
        .await;
    let gone = start(&mut client, &world).await;
    client.call("session.archive", json!({"id": gone})).await;

    let other_live = client.live(&other).await;
    let ids: Vec<u64> = other_live["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["id"].as_u64().unwrap())
        .collect();
    assert_eq!(ids.len(), 6, "{}", other_live["entries"]);
    let second_last = ids[ids.len() - 2];
    world.server.push(reply(vec![
        call("view_chat", json!({"id": other})),
        call("view_chat", json!({"id": other, "limit": 2})),
        call(
            "view_chat",
            json!({"id": other, "limit": 2, "before": second_last}),
        ),
        call("view_chat", json!({"id": "nope"})),
        call("list_sessions", json!({})),
        call("list_sessions", json!({"all": true})),
        call("list_sessions", json!({"scope":"tree"})),
        call("list_sessions", json!({"scope":"all"})),
        call("list_sessions", json!({"scope":"all", "all":true})),
        call("list_sessions", json!({"scope":"tree", "all":true})),
        call("list_sessions", json!({"scope":"all", "all":false})),
    ]));
    world.server.push(reply(vec![text("Read.")]));
    send(&mut client, &root, "look around").await;
    world.asked(5).await;
    let live = client.rests(&root).await;
    let out = outputs(&live);
    assert_eq!(out.len(), 11, "{out:?}");

    // The whole conversation of a session of another tree.
    let (whole, failed) = &out[0];
    assert!(
        !failed && whole.starts_with(&format!("Session {other} \"Other tree\" [idle]")),
        "{whole}"
    );
    for said in [
        "the secret word is heron",
        "Noted: heron.",
        "Noted: 7.",
        "and the colour is teal",
        "Noted: teal.",
    ] {
        assert!(whole.contains(said), "`{said}` in {whole}");
    }
    assert!(!whole.contains("before set to"), "{whole}");

    // The latest two, and how to read on; then the two before those.
    let (latest, _) = &out[1];
    assert!(
        latest.contains("and the colour is teal") && latest.contains("Noted: teal."),
        "{latest}"
    );
    assert!(
        !latest.contains("heron") && !latest.contains("Noted: 7."),
        "{latest}"
    );
    assert!(
        latest.contains(&format!("before set to {second_last}")),
        "{latest}"
    );
    let (earlier, _) = &out[2];
    assert!(
        earlier.contains("and the number is 7") && earlier.contains("Noted: 7."),
        "{earlier}"
    );
    assert!(
        !earlier.contains("teal") && !earlier.contains("heron"),
        "{earlier}"
    );

    let (missing, failed) = &out[3];
    assert!(
        *failed
            && missing.contains("there is no session with id `nope`")
            && missing.contains("list_sessions(scope=\"tree\")"),
        "{missing}"
    );

    // Its own tree by default; with `all`, every tree and what is archived.
    let (tree, _) = &out[4];
    assert!(tree.contains(&format!("{root} (you)")), "{tree}");
    assert!(!tree.contains(&other) && !tree.contains(&gone), "{tree}");
    let (all, _) = &out[5];
    assert!(all.contains(&format!("{root} (you)")), "{all}");
    assert!(
        all.contains(&format!("- {other} [idle] \"Other tree\"")),
        "{all}"
    );
    assert!(all.contains(&format!("- {gone} [idle, archived]")), "{all}");
    assert_eq!(out[6], out[4]);
    assert_eq!(out[7], out[5]);
    assert_eq!(out[8], out[5]);
    for (result, failed) in &out[9..] {
        assert!(*failed && result.contains("conflict"), "{result}");
    }

    // Reading disturbed nobody.
    stays_quiet(&world, 5).await;
    assert_eq!(entries(&client.live(&other).await), 6);
    assert_eq!(world.server.violations(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn archiving_a_session_takes_the_sessions_under_it_and_stops_them() {
    let world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let root = start(&mut client, &world).await;
    world.server.push(reply(vec![call(
        "spawn_session",
        json!({"title": "Make a file", "prompt": "Create sub.txt and say so."}),
    )]));
    world.server.push(reply(vec![text("It is working on it.")]));
    world.server.push_for(
        CHILD,
        reply(vec![text("half a thought")]).pause_at(Point::Text),
    );
    send(&mut client, &root, "delegate").await;
    world.server.wait_paused(1).await;
    world.asked(3).await;
    client.rests(&root).await;
    let listed = client.sessions().await;
    let child = listed
        .iter()
        .find(|s| s["parent_id"] == root.as_str())
        .expect("child listed")["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(find(&listed, &child)["running"], true);

    // Archiving the parent archives the child with it, and ends its work.
    client.call("session.archive", json!({"id": root})).await;
    world.server.wait_hung_up(1).await;
    let listed = client.sessions().await;
    for id in [&root, &child] {
        assert_eq!(find(&listed, id)["archived"], true, "{listed:?}");
        assert_eq!(find(&listed, id)["running"], false, "{listed:?}");
    }
    let status = client.call("daemon.status", json!({})).await;
    assert_eq!(status["working"], json!([]));
    stays_quiet(&world, 3).await;

    // Both come back together, and can be talked to again with what they had.
    client
        .call("session.archive", json!({"id": root, "archived": false}))
        .await;
    let listed = client.sessions().await;
    for id in [&root, &child] {
        assert_eq!(find(&listed, id)["archived"], false, "{listed:?}");
    }
    world
        .server
        .push_for(CHILD, reply(vec![text("Back at it.")]));
    send(&mut client, &child, "carry on").await;
    world.asked(4).await;
    let child_live = client.rests(&child).await;
    assert!(child_live["entries"].to_string().contains("Back at it."));
    let again = world.server.bodies_with(CHILD).last().unwrap().to_string();
    assert!(
        again.contains("Create sub.txt and say so.") && again.contains("carry on"),
        "{again}"
    );
    world.server.push(reply(vec![text("Hello again.")]));
    send(&mut client, &root, "hello again").await;
    world.asked(5).await;
    let live = client.rests(&root).await;
    assert!(live["entries"].to_string().contains("Hello again."));
    assert!(news(&live).is_empty());
    assert_eq!(world.server.violations(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_a_child_turn_reports_and_leaves_its_command_running() {
    let world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let root = start(&mut client, &world).await;
    let child = spawn_child(&world, &mut client, &root, "Worker").await;
    world.server.push_for(
        CHILD,
        reply(vec![call(
            "exec_command",
            json!({"command":"sleep 30", "wait_ms":0}),
        )]),
    );
    world
        .server
        .push_for(CHILD, reply(vec![text("Working.")]).pause_at(Point::Text));
    send(&mut client, &child, "start a background command").await;
    world.server.wait_paused(1).await;
    world
        .server
        .push(reply(vec![call("stop_session", json!({"id":child}))]));
    world.server.push(reply(vec![text("Interrupted.")]));
    send(&mut client, &root, "interrupt the worker").await;
    world.server.wait_hung_up(1).await;
    let results = outputs(&client.rests(&root).await);
    let (said, failed) = results.last().unwrap();
    assert!(
        !failed && said.contains("current turn only") && said.contains("Commands still running: 1"),
        "{said}"
    );
    let live = client.rests(&child).await;
    assert_eq!(live["tasks"]["tasks"][0]["state"], "running");
    client
        .call("session.stopTask", json!({"id":child, "task":"1"}))
        .await;
    assert_eq!(world.server.violations(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_another_stopped_is_woken_by_a_message_and_one_the_user_stopped_reads_it_later() {
    let mut world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let root = start(&mut client, &world).await;
    world.server.push(reply(vec![call(
        "spawn_session",
        json!({"title": "Worker", "prompt": "Work on the first idea."}),
    )]));
    world.server.push(reply(vec![text("Started.")]));
    world.server.push_for(
        CHILD,
        reply(vec![text("half a thought")]).pause_at(Point::Text),
    );
    send(&mut client, &root, "delegate").await;
    world.server.wait_paused(1).await;
    world.asked(3).await;
    client.rests(&root).await;
    let child = client
        .sessions()
        .await
        .iter()
        .find(|s| s["parent_id"] == root.as_str())
        .expect("child listed")["id"]
        .as_str()
        .unwrap()
        .to_string();

    // The parent stops the child and gives it other work: a session that
    // another session stopped starts a turn for a message.
    world
        .server
        .push(reply(vec![call("stop_session", json!({"id": child}))]));
    world.server.push(reply(vec![call(
        "send_message",
        json!({"to": child, "message": "Do the second idea instead."}),
    )]));
    world.server.push(reply(vec![text("Redirected.")]));
    world
        .server
        .push_for(CHILD, reply(vec![text("Doing the second idea.")]));
    send(&mut client, &root, "redirect it").await;
    world.server.wait_hung_up(1).await;
    world.asked(7).await;
    let live = client.rests(&root).await;
    let results = outputs(&live);
    assert!(
        results[1].0.starts_with("Stopped child session "),
        "{results:?}"
    );
    let (sent, failed) = &results[2];
    assert!(
        !failed && sent.starts_with(&format!("Sent to {child} ")),
        "{sent}"
    );
    assert!(!sent.contains("The user stopped it"), "{sent}");
    let child_live = client.rests(&child).await;
    assert!(
        news(&child_live)
            .iter()
            .any(|told| told.contains("Do the second idea instead.")),
        "{:?}",
        news(&child_live)
    );
    assert!(
        child_live["entries"]
            .to_string()
            .contains("Doing the second idea.")
    );
    assert!(!inbox(&world, &child).exists());

    // The user stops the child with Esc: now a message starts nothing, the
    // sender is told so, and the message waits on disk.
    world
        .server
        .push_for(CHILD, reply(vec![text("half again")]).pause_at(Point::Text));
    send(&mut client, &child, "work some more").await;
    world.server.wait_paused(2).await;
    client.call("session.stop", json!({"id": child})).await;
    world.server.wait_hung_up(2).await;
    client.rests(&child).await;
    world.server.push(reply(vec![call(
        "send_message",
        json!({"to": child, "message": "Are you there?"}),
    )]));
    world.server.push(reply(vec![text("Asked.")]));
    send(&mut client, &root, "ask whether it is there").await;
    world.asked(10).await;
    let live = client.rests(&root).await;
    let (sent, failed) = outputs(&live).last().unwrap().clone();
    assert!(!failed && sent.contains("The user stopped it"), "{sent}");
    stays_quiet(&world, 10).await;
    let child_live = client.live(&child).await;
    assert_eq!(child_live["running"], false);
    assert!(
        !child_live["entries"].to_string().contains("Are you there?"),
        "{}",
        child_live["entries"]
    );
    let waiting = std::fs::read_to_string(inbox(&world, &child)).unwrap();
    assert_eq!(waiting.matches("Are you there?").count(), 1, "{waiting}");

    // Quitting does not lose it: after a restart the user's next message
    // has the child read it, once, and it waits on disk no longer.
    drop(client);
    world.stop().await;
    assert!(inbox(&world, &child).exists());
    world.start().await;
    let mut client = world.client().await;
    world
        .server
        .push_for(CHILD, reply(vec![text("Yes, I am here.")]));
    send(&mut client, &child, "carry on").await;
    world.asked(11).await;
    let child_live = client.rests(&child).await;
    assert!(
        child_live["entries"]
            .to_string()
            .contains("Yes, I am here.")
    );
    let asked = world.server.bodies_with(CHILD).last().unwrap()["messages"].to_string();
    assert!(asked.contains("carry on"), "{asked}");
    assert_eq!(asked.matches("Are you there?").count(), 1, "{asked}");
    assert!(!inbox(&world, &child).exists());
    world
        .server
        .push_for(CHILD, reply(vec![text("Still here.")]));
    send(&mut client, &child, "and again").await;
    world.asked(12).await;
    client.rests(&child).await;
    let asked = world.server.bodies_with(CHILD).last().unwrap()["messages"].to_string();
    assert_eq!(asked.matches("Are you there?").count(), 1, "{asked}");
    assert_eq!(world.server.violations(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn sessions_not_in_memory_are_archived_too_and_an_archived_one_takes_no_message() {
    let mut world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let root = start(&mut client, &world).await;
    let child = spawn_child(&world, &mut client, &root, "Worker").await;
    // A daemon that has opened neither of them.
    drop(client);
    world.stop().await;
    world.start().await;
    let mut client = world.client().await;

    client.call("session.archive", json!({"id": root})).await;
    let listed = client.sessions().await;
    for id in [&root, &child] {
        assert_eq!(find(&listed, id)["archived"], true, "{listed:?}");
        assert_eq!(find(&listed, id)["running"], false, "{listed:?}");
    }
    // The user's own message is refused as well, and starts nothing.
    for id in [&root, &child] {
        let refused = client
            .request("session.send", json!({"id": id, "text": "hello"}))
            .await;
        assert!(
            refused
                .as_ref()
                .is_err_and(|error| error.contains("archived")),
            "{refused:?}"
        );
    }
    stays_quiet(&world, 3).await;

    // Brought back, they are as they were.
    client
        .call("session.archive", json!({"id": root, "archived": false}))
        .await;
    let listed = client.sessions().await;
    for id in [&root, &child] {
        assert_eq!(find(&listed, id)["archived"], false, "{listed:?}");
    }
    world
        .server
        .push_for(CHILD, reply(vec![text("Back at it.")]));
    send(&mut client, &child, "carry on").await;
    world.asked(4).await;
    client.rests(&child).await;
    let again = world.server.bodies_with(CHILD).last().unwrap().to_string();
    assert!(
        again.contains("Stand by as Worker.") && again.contains("carry on"),
        "{again}"
    );
    assert_eq!(world.server.violations(), Vec::<String>::new());
}
