//! End-to-end cron schedules through the real `irisd` and a fake model server:
//! the Agent creates a schedule with `cron_create`, the daemon fires it back
//! into the same session, and the RPCs the right panel uses list/toggle/delete.

use std::time::Duration;

use crate::support::daemon::{CHILD, Client, World, spawn_child};
use crate::support::script::{Point, call, reply, text};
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

fn tool_results(live: &Value) -> Vec<&Value> {
    live["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| &row["entry"])
        .filter(|entry| entry["role"] == "tool_result")
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn recurring_tools_return_a_usable_id_and_scope_prompt_details_to_the_owner() {
    let world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let owner = start(&mut client, &world).await;
    let other = start(&mut client, &world).await;
    world.server.push(reply(vec![
        call(
            "cron_create",
            json!({"name":"Once", "schedule":"4h", "prompt":"do not repeat", "once":true}),
        ),
        call(
            "cron_create",
            json!({"name":"Regular", "schedule":"4h", "prompt":"private recurring work"}),
        ),
    ]));
    world.server.push(reply(vec![text("Scheduled.")]));
    send(&mut client, &owner, "schedule it").await;
    world.asked(2).await;
    let live = client.rests(&owner).await;
    let results = tool_results(&live);
    assert_eq!(results[0]["is_error"], true);
    assert_eq!(results[1]["is_error"], false);
    let created = results[1]["output"].as_str().unwrap();
    let jobs = cron_list(&mut client, &owner).await;
    assert_eq!(jobs.len(), 1);
    let id = jobs[0]["id"].as_str().unwrap();
    assert!(created.contains(id), "{created}");
    assert!(created.contains(jobs[0]["next_local"].as_str().unwrap()));

    world
        .server
        .push(reply(vec![call("cron_list", json!({"id": id}))]));
    world.server.push(reply(vec![text("Not mine.")]));
    send(&mut client, &other, "check another session's id").await;
    world.asked(4).await;
    let other_live = client.rests(&other).await;
    assert_eq!(tool_results(&other_live)[0]["is_error"], true);
    assert!(!other_live.to_string().contains("private recurring work"));

    world.server.push(reply(vec![
        call("cron_list", json!({})),
        call("cron_list", json!({"id": id})),
        call("cron_delete", json!({"id": id})),
    ]));
    world.server.push(reply(vec![text("Cancelled.")]));
    send(&mut client, &owner, "inspect and cancel").await;
    world.asked(6).await;
    let live = client.rests(&owner).await;
    let results = tool_results(&live);
    let overview = results[2]["output"].as_str().unwrap();
    assert!(overview.contains(id) && !overview.contains("private recurring work"));
    let details: Value = serde_json::from_str(results[3]["output"].as_str().unwrap()).unwrap();
    assert_eq!(details["id"], id);
    assert_eq!(details["prompt"], "private recurring work");
    assert_eq!(results[4]["is_error"], false);
    assert!(cron_list(&mut client, &owner).await.is_empty());
    assert!(world.server.violations().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cron_after_esc_does_not_deliver_paused_session_news() {
    let world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let root = start(&mut client, &world).await;
    let child = spawn_child(&world, &mut client, &root, "Worker").await;
    let child_live = client.live(&child).await;
    assert_eq!(child_live["entries"][0]["entry"]["kind"], "delegated");
    world.server.push(reply(vec![call(
        "cron_create",
        json!({"name":"Tick", "schedule":"4h", "prompt":"run just this task"}),
    )]));
    world
        .server
        .push(reply(vec![text("Working.")]).pause_at(Point::Text));
    send(&mut client, &root, "schedule a tick").await;
    world.server.wait_paused(1).await;
    world.server.push_for(
        CHILD,
        reply(vec![call(
            "send_message",
            json!({"to":"parent", "message":"held report"}),
        )]),
    );
    world.server.push_for(CHILD, reply(vec![text("Reported.")]));
    send(&mut client, &child, "report now").await;
    world.asked(7).await;
    client.rests(&child).await;
    let inbox = world.path(&format!("data/sessions/{root}/inbox.jsonl"));
    assert!(inbox.exists());

    client.call("session.stop", json!({"id": root})).await;
    client.rests(&root).await;
    // Fire through the same queue as the timer without racing a second tick.
    world.server.push(reply(vec![text("Tick ran.")]));
    let id = cron_list(&mut client, &root).await[0]["id"].clone();
    client
        .call("cron.run", json!({"id": root, "cron_id": id}))
        .await;
    world.asked(8).await;
    let live = client.rests(&root).await;
    assert!(inbox.exists());
    assert!(!live.to_string().contains("held report"));
    let tick = live["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["entry"]["kind"] == "cron")
        .unwrap();
    let quoted = tick["entry"]["text"].as_str().unwrap();
    assert!(quoted.starts_with("<cron_event"));
    world.server.push(reply(vec![text("Read the report.")]));
    send(&mut client, &root, quoted).await;
    world.asked(9).await;
    let live = client.rests(&root).await;
    assert!(!inbox.exists());
    assert!(live.to_string().contains("held report"));
    assert!(
        live["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| { row["entry"]["kind"] == "input" && row["entry"]["text"] == quoted })
    );
    assert!(world.server.violations().is_empty());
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

#[tokio::test(flavor = "multi_thread")]
async fn an_archived_session_is_left_at_rest_by_its_schedule() {
    let world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let id = start(&mut client, &world).await;
    world.server.push(reply(vec![call(
        "cron_create",
        json!({"name": "Tick", "schedule": "1s", "prompt": "Say cron fired."}),
    )]));
    world.server.push(reply(vec![text("Schedule created.")]));
    for _ in 0..24 {
        world.server.push(reply(vec![text("cron tick")]));
    }
    send(&mut client, &id, "set a cron every second").await;
    // It fires at least once while the conversation is live.
    world.asked(3).await;
    client.rests(&id).await;

    client.call("session.archive", json!({"id": id})).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let asked = world.server.requests().len();
    let runs = cron_list(&mut client, &id).await[0]["run_count"].clone();
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(
        world.server.requests().len(),
        asked,
        "the schedule woke an archived session"
    );
    // A time that passes while it is archived is not counted as a run.
    assert_eq!(cron_list(&mut client, &id).await[0]["run_count"], runs);
    let listed = client.sessions().await;
    assert_eq!(listed[0]["archived"], true, "{listed:?}");
    assert_eq!(listed[0]["running"], false, "{listed:?}");
    // The schedule is kept, and goes on once the session is brought back.
    assert_eq!(cron_list(&mut client, &id).await.len(), 1);
    client
        .call("session.archive", json!({"id": id, "archived": false}))
        .await;
    world.asked(asked + 1).await;
    assert_eq!(world.server.violations(), Vec::<String>::new());
}
