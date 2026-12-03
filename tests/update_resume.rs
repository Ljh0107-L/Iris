//! An update restart writes a resume marker for running sessions; the new daemon
//! consumes it and injects an `<update_restart>` prompt that continues the turn.

mod support;

use std::time::Duration;

use iris::message::Protocol;
use serde_json::json;
use support::daemon::World;
use support::script::{Point, reply, text};

#[tokio::test(flavor = "multi_thread")]
async fn update_marker_resumes_the_interrupted_session_after_daemon_restart() {
    let mut world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let info = client
        .call("sessions.create", json!({"cwd": world.project()}))
        .await;
    let id = info["id"].as_str().unwrap().to_string();
    client.call("session.open", json!({"id": id})).await;
    client.drop_pending();

    // The first turn streams a reply and pauses mid-stream, so the session is running.
    world
        .server
        .push(reply(vec![text("Working on it…")]).pause_at(Point::Text));
    // The reply the resumed turn consumes after the daemon restarts.
    world
        .server
        .push(reply(vec![text("Continued after update.")]));

    client
        .call("session.send", json!({"id": id, "text": "keep going"}))
        .await;
    world.server.wait_paused(1).await;

    // The update installer asks the old daemon to mark running sessions.
    let prepared = client
        .request("update.prepareRestart", json!({"version": "9.9.9"}))
        .await
        .expect("prepareRestart");
    assert_eq!(prepared["version"], "9.9.9");
    assert!(
        prepared["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s.as_str() == Some(id.as_str())),
        "running session marked: {prepared}"
    );
    let marker_path = world.path("data/update-resume.json");
    assert!(marker_path.exists(), "resume marker written");
    let marker: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&marker_path).unwrap()).unwrap();
    assert_eq!(marker["to_version"], "9.9.9");
    assert!(!marker["sessions"].as_array().unwrap().is_empty());

    // Restart the daemon with the same data directory (the update swap equivalent).
    world.stop().await;
    world.start().await;
    let mut client = world.client().await;

    // The marker is consumed and the status RPC reports it to the interface.
    let status = client
        .request("update.resumeStatus", json!({}))
        .await
        .expect("resumeStatus");
    assert_eq!(status["version"], "9.9.9");
    assert!(
        status["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s.as_str() == Some(id.as_str())),
        "resume status: {status}"
    );
    assert!(!marker_path.exists(), "marker consumed");

    // The resumed session received the structured restart prompt and ran a turn.
    let mut saw_restart = false;
    for _ in 0..150 {
        let bodies = world.server.bodies();
        if bodies.iter().any(|b| {
            let s = b.to_string();
            s.contains("<update_restart") && s.contains("9.9.9")
        }) {
            saw_restart = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        saw_restart,
        "the update restart prompt never reached the model"
    );

    // The resumed turn made a second model request after the restart and got its reply.
    let mut ran_again = false;
    for _ in 0..150 {
        if world.server.requests().len() >= 2 {
            ran_again = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(ran_again, "the resumed turn did not run");

    assert_eq!(world.server.violations(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn remote_update_marker_waits_for_configure_before_resuming() {
    let mut world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let info = client
        .call("sessions.create", json!({"cwd": world.project()}))
        .await;
    let id = info["id"].as_str().unwrap().to_string();
    drop(client);
    world.stop().await;

    // Remove the on-disk config.toml so the daemon can only reach the provider
    // after `remote.configure` pushes credentials into memory (like an SSH host).
    std::fs::remove_file(world.path("data/config.toml")).unwrap();

    // Write a remote-style update-resume marker with `wait_for_configure: true`.
    let marker = json!({
        "from_version": "1.2.1",
        "to_version": "9.9.9",
        "at_ms": 1,
        "sessions": [id],
        "wait_for_configure": true,
    });
    std::fs::write(
        world.path("data/update-resume.json"),
        serde_json::to_vec_pretty(&marker).unwrap(),
    )
    .unwrap();

    world
        .server
        .push(reply(vec![text("Resumed after remote configure.")]));
    world.start().await;
    let mut client = world.client().await;

    // Without remote.configure yet, no request has fired (even past the local 1.2s delay).
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(world.server.requests().len(), 0);

    // Push credentials via remote.configure; the waiting resume task now fires.
    let base_url = format!("{}/v1", world.server.url);
    client
        .call(
            "remote.configure",
            json!({
                "default": "fake",
                "providers": {
                    "fake": {
                        "protocol": "anthropic",
                        "base_url": base_url,
                        "model": "fake-model",
                        "max_output_tokens": 4000,
                        "context_window": 100000
                    }
                },
                "keys": {"fake": "test-key"},
                "limits": {"retry_base_ms": 5}
            }),
        )
        .await;

    let mut resumed = false;
    for _ in 0..100 {
        if world.server.bodies().iter().any(|b| {
            let s = b.to_string();
            s.contains("<update_restart") && s.contains("9.9.9")
        }) {
            resumed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(resumed, "remote resume did not run after remote.configure");
    assert_eq!(world.server.violations(), Vec::<String>::new());
}
