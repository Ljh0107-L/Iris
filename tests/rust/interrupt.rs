//! Stop and steer at every moment, on every protocol. After each, the next
//! request must pass the documented rules.

use std::time::{Duration, Instant};

use crate::support::harness::Harness;
use crate::support::script::{Point, call, reply, status, text, thinking};
use iris::event::Event;
use iris::message::{Entry, Protocol, UserKind};
use serde_json::json;

const STEER: &str = "change course";
const AFTER_STOP: &str = "next message";
const NOTE: &str = "The user interrupted the previous turn.";

#[derive(Debug, Clone, Copy, PartialEq)]
enum Signal {
    Steer,
    Stop,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Moment {
    FirstByte,
    Thinking,
    Text,
    ToolArgs,
    Command,
    Retry,
    Compaction,
}

/// Lets the client read what the server has already written.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(150)).await;
}

/// A steer is answered at once, so its reply must be scripted before it is
/// sent.
fn fire(harness: &Harness, signal: Signal) {
    match signal {
        Signal::Steer => {
            harness.server.push(reply(vec![text("understood")]));
            harness.control.steer(STEER);
        }
        Signal::Stop => harness.control.stop(),
    }
}

/// After a stop the turn is over, and the next message must be accepted.
async fn finish(harness: &mut Harness, signal: Signal) {
    match signal {
        Signal::Steer => {
            harness.idle().await;
            let body = harness.last_body().to_string();
            assert!(body.contains(STEER), "the steering message was not sent");
            assert!(!body.contains(NOTE), "steering is not an interruption");
            assert_eq!(harness.count(|e| *e == Event::Interrupted), 0);
            assert_eq!(
                harness.count(|e| *e == Event::TurnEnd),
                1,
                "steering stays in the same turn"
            );
        }
        Signal::Stop => {
            harness.idle().await;
            assert_eq!(harness.count(|e| *e == Event::Interrupted), 1);
            harness.server.push(reply(vec![text("ok after stop")]));
            harness.run(AFTER_STOP).await;
            let body = harness.last_body().to_string();
            assert!(body.contains(NOTE) && body.contains(AFTER_STOP));
        }
    }
    harness.assert_clean();
}

async fn during_stream(protocol: Protocol, signal: Signal, moment: Moment) {
    let mut harness = Harness::new(protocol).await;
    let parts = match moment {
        Moment::ToolArgs => vec![
            thinking("pondering the problem"),
            text("Let me check."),
            call("exec_command", json!({"command": "touch should-not-exist"})),
        ],
        _ => vec![
            thinking("pondering the problem"),
            text("partial answer here"),
        ],
    };
    let point = match moment {
        Moment::FirstByte => Point::FirstByte,
        Moment::Thinking => Point::Thinking,
        Moment::Text => Point::Text,
        _ => Point::ToolArgs,
    };
    harness.server.push(reply(parts).pause_at(point));
    harness.start("first task");
    harness.server.wait_paused(1).await;
    match moment {
        Moment::Thinking => {
            harness
                .wait_event("thinking", |e| matches!(e, Event::ThinkingDelta { .. }))
                .await;
        }
        Moment::Text => {
            harness
                .wait_event("text", |e| matches!(e, Event::TextDelta { .. }))
                .await;
        }
        _ => settle().await,
    }
    fire(&harness, signal);
    // The connection is dropped, not drained.
    harness.server.wait_hung_up(1).await;
    finish(&mut harness, signal).await;

    let next = harness.server.bodies()[1].to_string();
    assert!(next.contains("first task"));
    assert!(
        !next.contains("should-not-exist"),
        "an unfinished call was kept"
    );
    assert!(!harness.project.join("should-not-exist").exists());
    match moment {
        Moment::FirstByte | Moment::Thinking => {
            assert!(!next.contains("pondering"), "unfinished reasoning was kept");
            assert!(!next.contains("partial"));
        }
        Moment::Text => {
            assert!(next.contains("partial a"), "the written text was dropped");
            assert!(!next.contains("partial answer here"));
        }
        _ => assert!(next.contains("Let me check."), "finished text was dropped"),
    }
}

async fn during_command(protocol: Protocol, signal: Signal) {
    let mut harness = Harness::new(protocol).await;
    harness.server.push(reply(vec![
        thinking("run it"),
        call(
            "exec_command",
            json!({"command": "echo started; sleep 30; echo finished"}),
        ),
        call("write_file", json!({"path": "after.txt", "content": "x"})),
    ]));
    harness.start("first task");
    harness
        .wait_event(
            "output",
            |e| matches!(e, Event::CommandOutput { chunk, .. } if chunk.contains("started")),
        )
        .await;
    let began = Instant::now();
    fire(&harness, signal);
    finish(&mut harness, signal).await;
    assert!(
        began.elapsed() < Duration::from_secs(8),
        "the signal waited for the command"
    );

    let results = harness.tool_results();
    assert_eq!(results.len(), 2, "every call has exactly one result");
    let after = harness.project.join("after.txt");
    match signal {
        Signal::Steer => {
            assert!(
                results[0].1.contains("in the background with id 1"),
                "{results:?}"
            );
            assert!(results[0].1.contains("started") && !results[0].2);
            assert!(after.exists(), "steering does not cancel tools");
            assert_eq!(harness.toolbox.processes.running().len(), 1);
        }
        Signal::Stop => {
            assert!(
                results[0].1.contains("The user interrupted the turn")
                    && results[0].1.contains("runs in the background with id 1"),
                "{results:?}"
            );
            assert!(results[0].1.contains("started") && !results[0].2);
            assert!(results[1].1.starts_with("Not run"), "{results:?}");
            assert!(!after.exists());
            assert_eq!(harness.toolbox.processes.running().len(), 1);
            // The model is told it was interrupted and what still runs.
            let next = harness.server.bodies().last().unwrap().to_string();
            assert!(next.contains(NOTE));
            assert!(next.contains("Act on their next correction"));
            assert!(next.contains("paused during unrelated questions and automatic wake-ups"));
            assert!(next.contains("command 1: echo started"));
        }
    }
    harness.toolbox.processes.kill_all();
}

async fn during_retry(protocol: Protocol, signal: Signal) {
    let mut harness = Harness::new(protocol).await;
    harness
        .server
        .push(status(529, &[("retry-after", "30")], "overloaded_error"));
    harness.start("first task");
    harness
        .wait_event("retry", |e| matches!(e, Event::Retry { .. }))
        .await;
    let began = Instant::now();
    fire(&harness, signal);
    finish(&mut harness, signal).await;
    assert!(
        began.elapsed() < Duration::from_secs(8),
        "the signal waited for the retry timer"
    );
}

fn has_summary(history: &[Entry]) -> bool {
    history.iter().any(|e| {
        matches!(
            e,
            Entry::User {
                kind: UserKind::Summary,
                ..
            }
        )
    })
}

async fn during_compaction(protocol: Protocol, signal: Signal) {
    let mut harness = Harness::new(protocol).await;
    harness
        .server
        .push(reply(vec![thinking("hm"), text("first answer")]).using(99_000));
    harness.run("first task").await;

    harness
        .server
        .push(reply(vec![text("SUMMARY of the work")]).pause_at(Point::Text));
    harness.seen.clear();
    harness.start("second task");
    harness.server.wait_paused(1).await;
    harness
        .wait_event("compaction", |e| *e == Event::CompactStart)
        .await;
    settle().await;
    fire(&harness, signal);
    match signal {
        Signal::Steer => {
            // Compaction is not cut short: let it finish.
            settle().await;
            harness.server.release();
            finish(&mut harness, signal).await;
            let body = harness.last_body().to_string();
            assert!(body.contains("SUMMARY of the work") && body.contains("second task"));
            assert!(has_summary(&harness.history()));
        }
        Signal::Stop => {
            harness.server.wait_hung_up(1).await;
            harness.idle().await;
            assert_eq!(harness.count(|e| *e == Event::Interrupted), 1);
            assert!(
                !has_summary(&harness.history()),
                "history must be untouched"
            );
            // The context is still full, so the next turn compacts first.
            harness.server.push(reply(vec![text("SUMMARY again")]));
            harness.server.push(reply(vec![text("ok after stop")]));
            harness.run(AFTER_STOP).await;
            let body = harness.last_body().to_string();
            assert!(body.contains("SUMMARY again") && body.contains(AFTER_STOP));
            harness.assert_clean();
        }
    }
}

async fn matrix(protocol: Protocol) {
    for signal in [Signal::Steer, Signal::Stop] {
        for moment in [
            Moment::FirstByte,
            Moment::Thinking,
            Moment::Text,
            Moment::ToolArgs,
            Moment::Command,
            Moment::Retry,
            Moment::Compaction,
        ] {
            println!("{} · {signal:?} · {moment:?}", protocol.name());
            match moment {
                Moment::Command => during_command(protocol, signal).await,
                Moment::Retry => during_retry(protocol, signal).await,
                Moment::Compaction => during_compaction(protocol, signal).await,
                _ => during_stream(protocol, signal, moment).await,
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn anthropic() {
    matrix(Protocol::Anthropic).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn openai_responses() {
    matrix(Protocol::OpenaiResponses).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn openai_chat() {
    matrix(Protocol::OpenaiChat).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn gemini() {
    matrix(Protocol::Gemini).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn queued_messages_wait_for_the_turn_to_end() {
    for protocol in Protocol::ALL {
        let mut harness = Harness::new(protocol).await;
        harness
            .server
            .push(reply(vec![text("working on it")]).pause_at(Point::Text));
        harness.server.push(reply(vec![text("second done")]));
        harness.start("first task");
        harness.server.wait_paused(1).await;
        harness.control.queue("queued one");
        harness.control.queue("taken back");
        let back = harness.control.take_back().map(|m| m.text);
        assert_eq!(back.as_deref(), Some("taken back"));
        settle().await;
        assert_eq!(harness.server.requests().len(), 1, "Tab must not interrupt");
        harness.server.release();
        harness.idle().await;
        let bodies = harness.server.bodies();
        assert!(!bodies[0].to_string().contains("queued one"));
        assert!(bodies[1].to_string().contains("queued one"));
        assert!(!bodies[1].to_string().contains("taken back"));
        assert_eq!(harness.count(|e| *e == Event::TurnEnd), 2);
        harness.assert_clean();
    }
}

// One thread: both messages are waiting before the agent can react.
#[tokio::test]
async fn several_steers_go_out_once_each_in_order() {
    for protocol in Protocol::ALL {
        let mut harness = Harness::new(protocol).await;
        harness
            .server
            .push(reply(vec![text("working on it")]).pause_at(Point::Text));
        harness.start("first task");
        harness.server.wait_paused(1).await;
        harness.server.push(reply(vec![text("done")]));
        harness.control.steer("steer-one");
        harness.control.steer("steer-two");
        harness.idle().await;
        let body = harness.last_body().to_string();
        assert_eq!(body.matches("steer-one").count(), 1);
        assert_eq!(body.matches("steer-two").count(), 1);
        assert!(body.find("steer-one") < body.find("steer-two"));
        harness.assert_clean();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_steer_not_yet_delivered_at_stop_becomes_the_next_turn() {
    // Compaction is the one moment a steer stays undelivered for a while.
    let mut harness = Harness::new(Protocol::Anthropic).await;
    harness
        .server
        .push(reply(vec![text("first answer")]).using(99_000));
    harness.run("first task").await;
    harness
        .server
        .push(reply(vec![text("SUMMARY")]).pause_at(Point::Text));
    harness.start("second task");
    harness.server.wait_paused(1).await;
    harness.control.steer("held steer");
    harness.server.push(reply(vec![text("SUMMARY 2")]));
    harness.server.push(reply(vec![text("answered")]));
    harness.control.stop();
    harness.idle().await;
    assert!(harness.last_body().to_string().contains("held steer"));
    harness.assert_clean();
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_while_polling_leaves_a_background_command_running() {
    let mut harness = Harness::new(Protocol::Anthropic).await;
    harness.server.push(reply(vec![call(
        "exec_command",
        json!({"command": "sleep 30", "wait_ms": 250}),
    )]));
    harness.server.push(reply(vec![call(
        "write_command",
        json!({"id": 1, "wait_ms": 30000}),
    )]));
    harness.start("start it");
    harness
        .wait_event(
            "second call",
            |e| matches!(e, Event::ToolStart { name, .. } if name == "write_command"),
        )
        .await;
    settle().await;
    harness.control.stop();
    harness.idle().await;
    assert_eq!(harness.toolbox.processes.running().len(), 1);
    harness.server.push(reply(vec![text("ok")]));
    harness.run("still there?").await;
    harness.assert_clean();
    harness.toolbox.processes.kill_all();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_task_list_left_behind_is_brought_up_to_date() {
    const LEFT: &str = "Your task list was left unfinished";
    const CHANGED: &str = "Your task list still has unfinished steps";
    let plan = |status: &str| {
        call(
            "update_plan",
            json!({"plan": [{"step": "Build", "status": status}]}),
        )
    };
    let mut harness = Harness::new(Protocol::Anthropic).await;
    // Stopped with steps left: the model is told once, with the next message.
    harness.server.push(reply(vec![plan("in_progress")]));
    harness
        .server
        .push(reply(vec![text("building")]).pause_at(Point::Text));
    harness.start("build it");
    harness.server.wait_paused(1).await;
    harness.control.stop();
    harness.idle().await;
    harness
        .server
        .push(reply(vec![text("fine")]).pause_at(Point::Text));
    harness.start("never mind");
    harness.server.wait_paused(2).await;
    assert!(harness.last_body().to_string().contains(LEFT));
    // That list is gone already: a message sent now has nothing to change.
    fire(&harness, Signal::Steer);
    harness.idle().await;
    assert!(!harness.last_body().to_string().contains(CHANGED));

    // A message into a turn that works through a list asks for the list too.
    harness.server.push(reply(vec![plan("pending")]));
    harness
        .server
        .push(reply(vec![text("working")]).pause_at(Point::Text));
    harness.start("build it again");
    harness.server.wait_paused(3).await;
    harness
        .server
        .push(reply(vec![call("update_plan", json!({"plan": []}))]));
    harness.server.push(reply(vec![text("dropped")]));
    harness.control.steer(STEER);
    harness.idle().await;
    let body = harness.last_body().to_string();
    assert_eq!(body.matches(CHANGED).count(), 1);
    assert!(body.find(STEER) < body.find(CHANGED));
    assert!(body.contains("Plan cleared."));

    // Cleared or done, a list needs no word.
    for steps in [json!([]), json!([{"step": "Build", "status": "completed"}])] {
        harness
            .server
            .push(reply(vec![call("update_plan", json!({"plan": steps}))]));
        harness
            .server
            .push(reply(vec![text("more")]).pause_at(Point::Text));
        let paused = harness.server.bodies().len();
        harness.start("go on");
        while harness.server.bodies().len() < paused + 2 {
            settle().await;
        }
        settle().await;
        harness.control.stop();
        harness.idle().await;
    }
    harness.server.push(reply(vec![text("ok")]));
    harness.run("bye").await;
    let body = harness.last_body().to_string();
    assert_eq!(body.matches(LEFT).count(), 1);
    assert_eq!(body.matches(CHANGED).count(), 1);
    harness.assert_clean();
}
