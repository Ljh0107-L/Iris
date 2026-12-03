//! An update restart writes a resume marker for running sessions; the new daemon
//! consumes it and injects an `<update_restart>` prompt that continues the turn.

mod support;

use std::time::Duration;

use iris::message::Protocol;
use serde_json::json;
use support::daemon::World;
use support::script::{Point, call, reply, text};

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

async fn wait_pid(path: &std::path::Path) -> i32 {
    for _ in 0..200 {
        if let Ok(raw) = std::fs::read_to_string(path)
            && let Ok(pid) = raw.trim().parse::<i32>()
        {
            return pid;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("pid file {} was not written in time", path.display());
}

#[tokio::test(flavor = "multi_thread")]
async fn background_task_survives_update_restart_and_wakes_session_on_wake_on_and_exit() {
    let mut world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let info = client
        .call("sessions.create", json!({"cwd": world.project()}))
        .await;
    let id = info["id"].as_str().unwrap().to_string();
    client.call("session.open", json!({"id": id})).await;
    client.drop_pending();

    // Launch a non-interactive background command that outlives the daemon restart,
    // emits a wake_on marker after the new daemon boots, then prints final output and exits.
    world.server.push(reply(vec![call(
        "exec_command",
        json!({
            "command": "echo $$ > bg.pid; echo started; while [ ! -f go_marker ]; do sleep 0.05; done; echo READY_MARKER; while [ ! -f go_done ]; do sleep 0.05; done; echo ALL_DONE",
            "description": "Long worker",
            "background": true,
            "wake_on": "READY_MARKER"
        }),
    )]));
    world
        .server
        .push(reply(vec![text("Launched background worker.")]));
    // Subsequent wake turns after restart (wake_on match + completion).
    world
        .server
        .push(reply(vec![text("Saw wake_on marker after restart.")]));
    world
        .server
        .push(reply(vec![text("Saw completion after restart.")]));

    client
        .call("session.send", json!({"id": id, "text": "start worker"}))
        .await;
    let pid = wait_pid(&world.path("project/bg.pid")).await;
    // Wait for Turn 1 to finish before restarting.
    for _ in 0..200 {
        let live = client.call("session.open", json!({"id": id})).await["live"].clone();
        if live["running"] == false
            && live["entries"]
                .to_string()
                .contains("Launched background worker.")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    drop(client);

    // Update restart: shutdown with preserve_tasks=true leaves the process alive!
    world.stop_preserving_tasks().await;
    assert_eq!(
        unsafe { libc::kill(pid, 0) },
        0,
        "detached background command must survive update shutdown"
    );

    // Start the new daemon: it re-adopts the PID, tails the log, hits wake_on, and reports exit.
    world.start().await;
    let mut client = world.client().await;

    std::fs::write(world.path("project/go_marker"), b"1").unwrap();
    let mut saw_marker = false;
    for _ in 0..200 {
        let live = client.call("session.open", json!({"id": id})).await["live"].clone();
        let all = live["entries"].to_string();
        if all.contains("The text you asked to watch for appeared:")
            && all.contains("Saw wake_on marker after restart.")
            && live["running"] == false
        {
            saw_marker = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(saw_marker, "re-adopted task did not deliver wake_on marker");

    std::fs::write(world.path("project/go_done"), b"1").unwrap();
    let mut saw_done = false;
    for _ in 0..200 {
        let live = client.call("session.open", json!({"id": id})).await["live"].clone();
        let all = live["entries"].to_string();
        if all.contains("Saw completion after restart.")
            && all.contains("survived an Iris restart")
            && live["running"] == false
        {
            saw_done = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(saw_done, "re-adopted task did not wake session on exit");
    assert_eq!(world.server.violations(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn background_task_finishing_during_restart_window_reports_on_boot_while_normal_quit_kills() {
    let mut world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let info = client
        .call("sessions.create", json!({"cwd": world.project()}))
        .await;
    let id = info["id"].as_str().unwrap().to_string();
    client.call("session.open", json!({"id": id})).await;
    client.drop_pending();

    world.server.push(reply(vec![call(
        "exec_command",
        json!({
            "command": "echo $$ > short.pid; while [ ! -f allow_finish ]; do sleep 0.05; done; echo FINISHED_IN_WINDOW",
            "description": "Short worker",
            "background": true
        }),
    )]));
    world
        .server
        .push(reply(vec![text("Started short worker.")]));
    world
        .server
        .push(reply(vec![text("Got window completion report.")]));

    client
        .call("session.send", json!({"id": id, "text": "run short"}))
        .await;
    let pid = wait_pid(&world.path("project/short.pid")).await;
    for _ in 0..200 {
        let live = client.call("session.open", json!({"id": id})).await["live"].clone();
        if live["running"] == false
            && live["entries"]
                .to_string()
                .contains("Started short worker.")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    drop(client);

    // Stop preserving tasks, then let the process finish strictly inside the restart window.
    world.stop_preserving_tasks().await;
    assert_eq!(
        unsafe { libc::kill(pid, 0) },
        0,
        "short worker should still be alive when preserve-tasks shutdown completes"
    );
    std::fs::write(world.path("project/allow_finish"), b"1").unwrap();
    for _ in 0..100 {
        if unsafe { libc::kill(pid, 0) } != 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_ne!(
        unsafe { libc::kill(pid, 0) },
        0,
        "short worker should have exited before new daemon boot"
    );

    // Boot new irisd: it must still report the task's output and wake the session.
    world.start().await;
    let mut client = world.client().await;
    let mut reported = false;
    for _ in 0..150 {
        let live = client.call("session.open", json!({"id": id})).await["live"].clone();
        let all = live["entries"].to_string();
        if all.contains("Got window completion report.")
            && all.contains("while Iris was restarting")
            && live["running"] == false
        {
            reported = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        reported,
        "task that exited during restart window was not reported"
    );

    // Conversely, a plain shutdown (Cmd+Q without preserve_tasks) still kills local commands.
    world.server.push(reply(vec![call(
        "exec_command",
        json!({"command": "echo $$ > plain.pid; sleep 60", "background": true}),
    )]));
    world.server.push(reply(vec![text("Started long sleep.")]));
    client
        .call("session.send", json!({"id": id, "text": "sleep"}))
        .await;
    let plain_pid = wait_pid(&world.path("project/plain.pid")).await;
    for _ in 0..200 {
        let live = client.call("session.open", json!({"id": id})).await["live"].clone();
        if live["running"] == false && live["entries"].to_string().contains("Started long sleep.") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    drop(client);
    world.stop().await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_ne!(
        unsafe { libc::kill(plain_pid, 0) },
        0,
        "plain shutdown must kill local background commands"
    );
    assert_eq!(world.server.violations(), Vec::<String>::new());
}
