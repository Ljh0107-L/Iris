//! Background work through the real `irisd`: commands that outlive their
//! call and the turns their news starts, and which model a child session is
//! started on. What sessions say to each other is in `session_messages.rs`.

use std::time::Duration;

use crate::support::daemon::{CHILD, Client, World};
use crate::support::script::{call, reply, text};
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

async fn send(client: &mut Client, id: &str, text: &str) {
    client
        .call("session.send", json!({"id": id, "text": text}))
        .await;
}

async fn open(client: &mut Client, id: &str) -> Value {
    let snapshot = client.call("session.open", json!({"id": id})).await;
    snapshot["live"].clone()
}

/// The entries of one kind of user-side message.
fn said(live: &Value, kind: &str) -> Vec<String> {
    live["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["entry"]["role"] == "user" && e["entry"]["kind"] == kind)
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

/// Waits until the conversation has had `count` requests answered and rests.
async fn settle(client: &mut Client, world: &World, id: &str, count: usize) -> Value {
    for _ in 0..400 {
        if world.server.requests().len() >= count {
            let live = open(client, id).await;
            if live["running"] == false {
                return live;
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!(
        "{} requests arrived, not {count}",
        world.server.requests().len()
    );
}

/// Nothing more is asked of the model for a while.
async fn stays_quiet(world: &World, count: usize) {
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(world.server.requests().len(), count, "a turn started");
}

fn bg(command: &str) -> crate::support::script::Part {
    call(
        "exec_command",
        json!({"command": command, "description": "Do the thing", "wait_ms": 250}),
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn a_background_command_that_ends_starts_a_turn_by_itself() {
    let world = World::with_limits(Protocol::Anthropic, "check_in_ms = 300").await;
    let mut client = world.client().await;
    let id = start(&mut client, &world).await;
    // Disabling this job's periodic check must not suppress the exit event.
    world.server.push(reply(vec![call(
        "exec_command",
        json!({"command":"echo begun; sleep 1; echo finished; exit 3",
                "kind":"job","wait_ms":0,"check_in_ms":0,"description":"Do the thing"}),
    )]));
    world.server.push(reply(vec![text("I will wait.")]));
    world.server.push(reply(vec![text("It failed with 3.")]));
    send(&mut client, &id, "run it").await;
    let live = settle(&mut client, &world, &id, 3).await;

    let news = said(&live, "task");
    assert_eq!(news.len(), 1, "{news:?}");
    assert!(news[0].starts_with("[Iris: automatic news of background tasks"));
    assert!(news[0].contains("<task id=\"1\" kind=\"command\" state=\"failed\" status=\"exit 3\""));
    assert!(news[0].contains("finished"), "{}", news[0]);
    assert_eq!(live["tasks"]["tasks"][0]["state"], "failed");
    assert_eq!(live["tasks"]["tasks"][0]["title"], "Do the thing");
    assert_eq!(live["tasks"]["failed"], 1);
    let task = client
        .call("session.task", json!({"id": id, "task": "1"}))
        .await;
    assert!(task["command"].as_str().unwrap().starts_with("echo begun"));
    assert!(task["output"].as_str().unwrap().contains("finished"));
    stays_quiet(&world, 3).await;
    assert_eq!(world.server.violations(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_end_the_model_already_read_is_not_told_again() {
    let world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let id = start(&mut client, &world).await;
    world.server.push(reply(vec![bg("sleep 1; echo finished")]));
    world.server.push(reply(vec![call(
        "write_command",
        json!({"id": 1, "wait_ms": 10000}),
    )]));
    world.server.push(reply(vec![text("Done.")]));
    send(&mut client, &id, "run it").await;
    let live = settle(&mut client, &world, &id, 3).await;
    assert!(outputs(&live)[1].0.contains("finished"));
    stays_quiet(&world, 3).await;
    assert!(said(&open(&mut client, &id).await, "task").is_empty());
    assert_eq!(world.server.violations(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn watched_output_wakes_and_a_server_is_left_alone() {
    let world = World::with_limits(Protocol::Anthropic, "check_in_ms = 400").await;
    let mut client = world.client().await;
    let id = start(&mut client, &world).await;
    world.server.push(reply(vec![call(
        "exec_command",
        json!({"command": "sleep 1; echo 'Listening on 3000'; sleep 30", "wait_ms": 250,
               "kind": "service", "wake_on": ["Listening on","ERROR"]}),
    )]));
    world.server.push(reply(vec![text("Starting.")]));
    world.server.push(reply(vec![text("It is up.")]));
    send(&mut client, &id, "serve").await;
    let live = settle(&mut client, &world, &id, 3).await;
    assert!(said(&live, "task")[0].contains("Listening on 3000"));
    // Kept running: no check-ins, although they come every 400 ms here.
    stays_quiet(&world, 3).await;
    // Stopped from the list, even a server: the model hears of it at once.
    world
        .server
        .push(reply(vec![text("You stopped the server.")]));
    client
        .call("session.stopTask", json!({"id": id, "task": "1"}))
        .await;
    let live = settle(&mut client, &world, &id, 4).await;
    let news = said(&live, "task").pop().unwrap();
    assert!(news.contains("The user stopped this command"), "{news}");
    assert!(news.contains("state=\"stopped\""));
    stays_quiet(&world, 4).await;
    assert_eq!(live["tasks"]["tasks"][0]["state"], "stopped");
    assert_eq!(live["tasks"]["failed"], 0);
    assert_eq!(world.server.violations(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_task_waited_on_too_long_wakes_the_model_to_look() {
    let world = World::with_limits(Protocol::Anthropic, "check_in_ms = 700").await;
    let mut client = world.client().await;
    let id = start(&mut client, &world).await;
    world
        .server
        .push(reply(vec![bg("while true; do sleep 1; done")]));
    world.server.push(reply(vec![text("Waiting.")]));
    // Woken to look, the model gives up on a loop that never ends.
    world
        .server
        .push(reply(vec![call("stop_command", json!({"id": 1}))]));
    world.server.push(reply(vec![text("It was stuck.")]));
    send(&mut client, &id, "run it").await;
    let live = settle(&mut client, &world, &id, 4).await;
    let news = said(&live, "task");
    assert_eq!(news.len(), 1, "{news:?}");
    assert!(news[0].contains("state=\"running\"") && news[0].contains("Still running after"));
    // Its own stop is not news to it.
    stays_quiet(&world, 4).await;
    assert_eq!(world.server.violations(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn after_esc_nothing_starts_until_the_user_says_something() {
    let world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let id = start(&mut client, &world).await;
    world.server.push(reply(vec![call(
        "exec_command",
        json!({"command": "echo begun; sleep 2; echo survived > survived.txt"}),
    )]));
    send(&mut client, &id, "run it").await;
    client.wait_data("command_output").await;
    // A command still being waited on counts as running, for the quit question.
    let status = client.call("daemon.status", json!({})).await;
    assert_eq!(status["commands"], 1);
    client.call("session.stop", json!({"id": id})).await;
    let live = settle(&mut client, &world, &id, 1).await;
    assert!(
        outputs(&live)[0]
            .0
            .contains("runs in the background with id 1")
    );
    assert!(said(&live, "interrupted")[0].contains("command 1: echo begun"));

    // It carries on, and its end starts nothing.
    for _ in 0..100 {
        if world.path("project/survived.txt").exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(world.path("project/survived.txt").exists());
    stays_quiet(&world, 1).await;

    // The news goes along with the user's next message.
    world.server.push(reply(vec![text("It had finished.")]));
    send(&mut client, &id, "how did it go?").await;
    let live = settle(&mut client, &world, &id, 2).await;
    assert_eq!(said(&live, "task").len(), 1);
    let sent = world.server.bodies()[1].to_string();
    assert!(sent.find("how did it go?").unwrap() < sent.find("<task id=").unwrap());
    assert_eq!(world.server.violations(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn cross_provider_spawn_and_model_list_in_prompt() {
    let world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    // Add a second provider pointing to the same mock server with a distinct model id.
    let url = format!("{}/v1", world.server.url);
    client
        .call(
            "providers.save",
            json!({
                "name": "secondary",
                "protocol": "anthropic",
                "base_url": url,
                "model": "second-model",
                "models": [{"id": "second-model", "name": "Second Model"}],
                "api_key": "test-key"
            }),
        )
        .await;

    let root_id = start(&mut client, &world).await;
    world.server.push(reply(vec![call(
        "spawn_session",
        json!({
            "title": "Cross-Model Worker",
            "prompt": "Run on secondary.",
            "provider": "secondary",
            "model": "second-model"
        }),
    )]));
    world
        .server
        .push(reply(vec![text("Delegated to secondary.")]));
    world
        .server
        .push_for(CHILD, reply(vec![text("Done from secondary.")]));

    send(&mut client, &root_id, "use second-model").await;
    let live = settle(&mut client, &world, &root_id, 3).await;
    assert!(
        world.server.bodies()[0]["system"]
            .to_string()
            .contains("# Available models for spawn_session")
    );
    assert!(
        world.server.bodies()[0]["system"]
            .to_string()
            .contains("second-model")
    );
    let child_req = &world.server.bodies_with(CHILD)[0];
    assert_eq!(child_req["model"], "second-model");
    let listed = client.call("sessions.list", json!({})).await;
    let child = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["parent_id"] == root_id)
        .unwrap();
    assert_eq!(child["provider"], "secondary");
    assert_eq!(child["model"], "second-model");
    let child_live = client.rests(child["id"].as_str().unwrap()).await;
    assert!(
        child_live["entries"]
            .to_string()
            .contains("Done from secondary.")
    );
    // What the child wrote stays with the child.
    assert!(said(&live, "task").is_empty());
    assert_eq!(world.server.violations(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn archiving_ends_background_work_and_forgets_its_news() {
    let world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let id = start(&mut client, &world).await;
    world.server.push(reply(vec![call(
        "exec_command",
        json!({"command": "echo begun; sleep 30"}),
    )]));
    send(&mut client, &id, "run it").await;
    client.wait_data("command_output").await;
    client.call("session.stop", json!({"id": id})).await;
    settle(&mut client, &world, &id, 1).await;
    client.call("session.archive", json!({"id": id})).await;
    assert_eq!(open(&mut client, &id).await["tasks"]["tasks"], json!([]));
    let status = client.call("daemon.status", json!({})).await;
    assert_eq!(status["commands"], 0);

    client
        .call("session.archive", json!({"id": id, "archived": false}))
        .await;
    world.server.push(reply(vec![text("ok")]));
    send(&mut client, &id, "hello again").await;
    let live = settle(&mut client, &world, &id, 2).await;
    assert!(said(&live, "task").is_empty());
    assert_eq!(world.server.violations(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_command_can_start_in_the_background_and_the_tasks_can_be_listed() {
    let world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let id = start(&mut client, &world).await;
    world.server.push(reply(vec![call(
        "exec_command",
        json!({"command": "echo up; sleep 30", "description": "Serve", "background": true}),
    )]));
    world
        .server
        .push(reply(vec![call("list_tasks", json!({}))]));
    world.server.push(reply(vec![text("It is running.")]));
    send(&mut client, &id, "use a background task").await;
    let live = settle(&mut client, &world, &id, 3).await;
    let results = outputs(&live);
    assert!(
        results[0]
            .0
            .starts_with("Started as a background task. It runs in the background with id 1."),
        "{}",
        results[0].0
    );
    assert!(
        results[1].0.starts_with("command 1: running for"),
        "{}",
        results[1].0
    );
    assert!(results[1].0.contains("Serve") && results[1].0.contains("$ echo up; sleep 30"));
    let first = &world.server.bodies()[0];
    assert!(
        first["system"]
            .to_string()
            .contains("# Sessions and background tasks")
    );
    assert!(
        first["tools"]
            .to_string()
            .contains("Run it as a background task")
    );
    client
        .call("session.stopTask", json!({"id": id, "task": "1"}))
        .await;
    assert_eq!(world.server.violations(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_is_told_even_when_the_model_was_reading_the_command() {
    let world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let id = start(&mut client, &world).await;
    world.server.push(reply(vec![bg("sleep 30")]));
    world.server.push(reply(vec![call(
        "write_command",
        json!({"id": 1, "wait_ms": 60000}),
    )]));
    // The result only saw a signal, so the news still has to follow it.
    world.server.push(reply(vec![text("You stopped it.")]));
    send(&mut client, &id, "run it and watch").await;
    client
        .wait(|e| e["data"]["type"] == "tool_start" && e["data"]["name"] == "write_command")
        .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    client
        .call("session.stopTask", json!({"id": id, "task": "1"}))
        .await;
    // The news may arrive before or after the next request has gone out.
    let mut news = Vec::new();
    for _ in 0..80 {
        news = said(&open(&mut client, &id).await, "task");
        if !news.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(news.len(), 1, "{news:?}");
    assert!(news[0].contains("The user stopped this command"));
}

#[tokio::test(flavor = "multi_thread")]
async fn existing_session_sees_added_models_without_mutating_system_prompt() {
    let world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let root_id = start(&mut client, &world).await;

    // Turn 1: single provider only — no <available_models_updated> notice.
    world.server.push(reply(vec![text("Turn 1 ok.")]));
    send(&mut client, &root_id, "first turn").await;
    settle(&mut client, &world, &root_id, 1).await;
    let first_body = world.server.bodies()[0].clone();
    let first_system = first_body["system"].clone();
    assert!(
        !first_body["messages"]
            .to_string()
            .contains("<available_models_updated>")
    );

    // Add a second provider after the session was already created.
    let url = format!("{}/v1", world.server.url);
    client
        .call(
            "providers.save",
            json!({
                "name": "secondary",
                "protocol": "anthropic",
                "base_url": url,
                "model": "nova-pro-id",
                "models": [{"id": "nova-pro-id", "name": "Nova Pro"}],
                "api_key": "test-key"
            }),
        )
        .await;

    // Turn 2: system prompt prefix stays byte-identical (KV-cache safe), while a
    // one-time <available_models_updated> notice informs the session.
    world.server.push(reply(vec![text("Turn 2 ok.")]));
    send(&mut client, &root_id, "second turn").await;
    settle(&mut client, &world, &root_id, 2).await;
    let second_body = world.server.bodies()[1].clone();
    assert_eq!(second_body["system"], first_system);
    let second_msgs = second_body["messages"].to_string();
    assert!(
        second_msgs.contains("<available_models_updated>")
            && second_msgs.contains("nova-pro-id")
            && second_msgs.contains("Nova Pro"),
        "{second_msgs}"
    );

    // Turn 3: no further model changes -> notice is NOT emitted a second time.
    world.server.push(reply(vec![text("Turn 3 ok.")]));
    send(&mut client, &root_id, "third turn").await;
    settle(&mut client, &world, &root_id, 3).await;
    let third_msgs = world.server.bodies()[2]["messages"].to_string();
    assert_eq!(
        third_msgs.matches("<available_models_updated>").count(),
        1,
        "notice should only be emitted once per change: {third_msgs}"
    );
    assert_eq!(world.server.violations(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn spawn_session_matches_models_case_insensitively_across_providers_and_lists_all_on_mismatch()
 {
    let world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let url = format!("{}/v1", world.server.url);
    client
        .call(
            "providers.save",
            json!({
                "name": "secondary",
                "protocol": "anthropic",
                "base_url": url,
                "model": "nova-pro-id",
                "models": [{"id": "nova-pro-id", "name": "Nova Pro"}],
                "api_key": "test-key"
            }),
        )
        .await;

    let root_id = start(&mut client, &world).await;
    // 1) Unknown model returns all configured provider / model id / display names.
    // 2) Case-insensitive display-name match across providers without specifying provider.
    world.server.push(reply(vec![call(
        "spawn_session",
        json!({"title": "Bad", "prompt": "check", "model": "does-not-exist"}),
    )]));
    world.server.push(reply(vec![call(
        "spawn_session",
        json!({"title": "Matched", "prompt": "run check", "model": "nova pro"}),
    )]));
    world.server.push(reply(vec![text("Spawned after retry.")]));
    world
        .server
        .push_for(CHILD, reply(vec![text("Nova Pro finished.")]));

    send(&mut client, &root_id, "try spawning").await;
    let live = settle(&mut client, &world, &root_id, 4).await;
    let res = outputs(&live);
    assert!(res[0].1, "unknown model must return tool error");
    assert!(
        res[0].0.contains("secondary")
            && res[0].0.contains("nova-pro-id")
            && res[0].0.contains("Nova Pro")
            && res[0].0.contains("fake"),
        "error must list all configured models: {}",
        res[0].0
    );
    assert!(
        !res[1].1,
        "case-insensitive cross-provider match failed: {}",
        res[1].0
    );

    let listed = client.call("sessions.list", json!({})).await;
    let child = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["parent_id"] == root_id)
        .expect("child created");
    assert_eq!(child["provider"], "secondary");
    assert_eq!(child["model"], "nova-pro-id");
    assert_eq!(world.server.violations(), Vec::<String>::new());
}
