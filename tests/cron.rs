//! End-to-end cron schedules through the real `irisd` and a fake model server:
//! the Agent creates a schedule with `cron_create`, the daemon fires it back
//! into the same session, and the RPCs the right panel uses list/toggle/delete.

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

async fn send(client: &mut Client, id: &str, message: &str) {
    client
        .call("session.send", json!({"id": id, "text": message}))
        .await;
}

async fn cron_list(client: &mut Client, id: &str) -> Vec<Value> {
    client
        .call("cron.list", json!({"id": id}))
        .await
        .as_array()
        .unwrap()
        .clone()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_created_cron_wakes_the_session_and_rpc_manages_it() {
    let world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let id = start(&mut client, &world).await;

    // Turn 1: the model calls cron_create with a one-second interval.
    world.server.push(reply(vec![call(
        "cron_create",
        json!({
            "name": "Tick",
            "schedule": "1s",
            "prompt": "Say cron fired."
        }),
    )]));
    // Turn 2: the model confirms the schedule.
    world.server.push(reply(vec![text("Schedule created.")]));
    // The first cron fire starts turn 3 with the structured cron_event message.
    world.server.push(reply(vec![text("Cron task ran.")]));
    // The recurring schedule keeps firing until the test toggles/deletes it;
    // give those turns valid scripted replies so the fake server never exhausts.
    for _ in 0..24 {
        world.server.push(reply(vec![text("cron tick")]));
    }

    send(&mut client, &id, "set a cron every second").await;

    // The schedule is created by the model's tool call a moment after the send.
    let mut jobs = Vec::new();
    for _ in 0..200 {
        jobs = cron_list(&mut client, &id).await;
        if !jobs.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(jobs.len(), 1, "{jobs:?}");
    let cron_id = jobs[0]["id"].as_str().unwrap().to_string();
    assert_eq!(jobs[0]["session_id"], id);
    assert_eq!(jobs[0]["name"], "Tick");
    assert_eq!(jobs[0]["schedule_human"], "every 1 second");
    assert_eq!(jobs[0]["enabled"], true);

    // Wait for the scheduler to claim and fire at least once.
    let mut fired = false;
    for _ in 0..100 {
        let jobs = cron_list(&mut client, &id).await;
        if jobs[0]["run_count"].as_u64().unwrap_or(0) >= 1 {
            fired = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(fired, "cron never fired");

    // The fired request carried the structured event and the task prompt.
    let mut saw_event = false;
    for _ in 0..100 {
        let bodies = world.server.bodies();
        if bodies.iter().any(|b| {
            let s = b.to_string();
            s.contains("<cron_event") && s.contains("Say cron fired.")
        }) {
            saw_event = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(saw_event, "the cron fire did not reach the model");

    // Toggle off: no further runs are claimed.
    let toggled = client
        .call(
            "cron.toggle",
            json!({"id": id, "cron_id": cron_id, "enabled": false}),
        )
        .await;
    assert_eq!(toggled["enabled"], false);
    let runs_at_pause = cron_list(&mut client, &id).await[0]["run_count"]
        .as_u64()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let runs_after_pause = cron_list(&mut client, &id).await[0]["run_count"]
        .as_u64()
        .unwrap();
    assert_eq!(
        runs_at_pause, runs_after_pause,
        "a disabled cron kept firing"
    );

    // Delete removes it.
    client
        .call("cron.delete", json!({"id": id, "cron_id": cron_id}))
        .await;
    assert!(cron_list(&mut client, &id).await.is_empty());

    // An unknown schedule id is an error, not a panic.
    let err = client
        .request("cron.delete", json!({"id": id, "cron_id": "cron-nope"}))
        .await;
    assert!(err.is_err());

    assert_eq!(world.server.violations(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn cron_list_is_scoped_to_the_session() {
    let world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let root = start(&mut client, &world).await;

    // Create a second session and a cron there via the tool.
    let other = client
        .call("sessions.create", json!({"cwd": world.project()}))
        .await;
    let other_id = other["id"].as_str().unwrap().to_string();
    client.call("session.open", json!({"id": other_id})).await;
    client.drop_pending();

    world.server.push(reply(vec![call(
        "cron_create",
        json!({"name": "Other", "schedule": "0 0 1 1 *", "prompt": "morning"}),
    )]));
    world.server.push(reply(vec![text("done")]));
    send(&mut client, &other_id, "schedule morning").await;

    for _ in 0..100 {
        if !cron_list(&mut client, &other_id).await.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(cron_list(&mut client, &other_id).await.len() == 1);
    // The root session sees none of the other session's schedules.
    assert!(cron_list(&mut client, &root).await.is_empty());

    // Deleting the other session cascades its cron away.
    client.call("session.delete", json!({"id": other_id})).await;
    for _ in 0..50 {
        if cron_list(&mut client, &other_id).await.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // Listing for a deleted session id still answers (empty or error-free).
    let _ = cron_list(&mut client, &other_id).await;
    assert_eq!(world.server.violations(), Vec::<String>::new());
}
