//! The history sent to a model only grows; the system prompt and tools stay
//! as they were for the whole session; sessions survive restarts.

mod support;

use std::io::Write;

use iris::event::Event;
use iris::message::{Entry, Protocol};
use iris::store::{NewSession, Session, UNFINISHED_TOOL};
use serde_json::{Value, json};
use support::harness::{Harness, conversation, frozen};
use support::script::{Point, call, reply, status, text, thinking};

/// Messages as the model reads them. The system message of Chat Completions
/// is one of them.
fn is_prefix(earlier: &[Value], later: &[Value]) -> bool {
    later.len() >= earlier.len() && later[..earlier.len()] == *earlier
}

#[tokio::test]
async fn sent_history_only_grows_except_at_compaction() {
    for protocol in Protocol::ALL {
        println!("{}", protocol.name());
        let mut harness = Harness::new(protocol).await;
        std::fs::write(harness.project.join("AGENTS.md"), "unused").unwrap();

        // A task with tools.
        harness.server.push(reply(vec![
            thinking("plan"),
            text("looking"),
            call("exec_command", json!({"command": "echo one"})),
        ]));
        harness
            .server
            .push(reply(vec![thinking("so"), text("one done")]));
        harness.run("task one").await;

        // Steer in the middle of a reply.
        harness
            .server
            .push(reply(vec![thinking("a"), text("a long reply")]).pause_at(Point::Text));
        harness.server.push(reply(vec![
            thinking("b"),
            call("exec_command", json!({"command": "echo two"})),
        ]));
        harness.server.push(reply(vec![text("two done")]));
        harness.start("task two");
        harness.server.wait_paused(1).await;
        harness
            .wait_event("text", |e| matches!(e, Event::TextDelta { .. }))
            .await;
        harness.control.steer("a steer");
        harness.idle().await;

        // Stop while the model writes arguments, then retry after an error.
        harness.server.push(
            reply(vec![
                thinking("c"),
                text("about to call"),
                call("exec_command", json!({"command": "echo never"})),
            ])
            .pause_at(Point::ToolArgs),
        );
        harness.start("task three");
        harness.server.wait_paused(2).await;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        harness.control.stop();
        harness.idle().await;
        harness.server.push(status(529, &[], "overloaded_error"));
        harness
            .server
            .push(reply(vec![thinking("d"), text("four done")]));
        harness.run("task four").await;

        // Restart Iris after the instruction files changed.
        std::fs::write(harness.project.join("AGENTS.md"), "NEW RULE: be brief").unwrap();
        harness.reopen();
        harness
            .server
            .push(reply(vec![thinking("e"), text("five done")]));
        harness.run("task five").await;
        harness.assert_clean();

        let before = harness.server.bodies();
        // The changed instructions arrive as a message.
        assert!(before.last().unwrap().to_string().contains("NEW RULE"));
        for pair in before.windows(2) {
            assert!(
                is_prefix(&conversation(&pair[0]), &conversation(&pair[1])),
                "{}: sent history was rewritten:\n{:#}\n{:#}",
                protocol.name(),
                pair[0],
                pair[1]
            );
        }

        // Compaction: the summary request still only appends; the next
        // request starts over; from there it only grows again.
        harness.server.push(reply(vec![text("SUMMARY")]));
        harness.start_compaction();
        harness.idle().await;
        harness.server.push(reply(vec![
            thinking("f"),
            call("exec_command", json!({"command": "echo six"})),
        ]));
        harness.server.push(reply(vec![text("six done")]));
        harness.run("task six").await;
        // And after a restart that follows a compaction.
        harness.reopen();
        harness.server.push(reply(vec![text("seven done")]));
        harness.run("task seven").await;
        harness.assert_clean();

        let bodies = harness.server.bodies();
        let rewrites: Vec<usize> = (1..bodies.len())
            .filter(|i| !is_prefix(&conversation(&bodies[i - 1]), &conversation(&bodies[*i])))
            .collect();
        assert_eq!(rewrites, [before.len() + 1], "only compaction may rewrite");

        let original = frozen(protocol, &bodies[0]);
        // Neither file existed when the session began, and the system prompt
        // does not pick them up later.
        assert!(!original.0.to_string().contains("NEW RULE"));
        assert!(!original.0.to_string().contains("unused"));
        for body in &bodies {
            assert_eq!(frozen(protocol, body), original, "system or tools changed");
        }
        // The changed instructions are restated after compaction.
        assert!(bodies[before.len() + 1].to_string().contains("NEW RULE"));
    }
}

#[tokio::test]
async fn a_session_is_resumed_from_its_record() {
    for protocol in Protocol::ALL {
        let mut harness = Harness::new(protocol).await;
        harness.server.push(reply(vec![
            thinking("remember"),
            call("exec_command", json!({"command": "echo kept"})),
        ]));
        harness.server.push(reply(vec![text("the answer is 42")]));
        harness.run("remember this").await;
        let history = harness.history();
        harness.reopen();
        assert_eq!(harness.history(), history);
        harness.server.push(reply(vec![text("42")]));
        harness.run("what was it?").await;
        harness.assert_clean();
        let body = harness.last_body().to_string();
        assert!(body.contains("the answer is 42") && body.contains("remember this"));
    }
}

fn new_session(harness: &Harness) -> Session {
    Session::create(
        &harness.home,
        NewSession {
            cwd: Some(harness.project.clone()),
            tools: vec![],
        },
    )
    .unwrap()
}

#[tokio::test]
async fn a_record_cut_short_by_a_crash_still_opens() {
    let harness = Harness::new(Protocol::Anthropic).await;
    let mut session = new_session(&harness);
    let id = session.id().to_string();
    let batch = session.batch();
    session
        .append(Entry::User {
            text: "hello".into(),
            kind: iris::message::UserKind::Input,
            batch,
            images: Vec::new(),
            sender: None,
            for_users: Vec::new(),
        })
        .unwrap();
    session
        .append(
            serde_json::from_value(json!({
                "role": "assistant", "protocol": "anthropic", "model": "m", "stop": "tool_use",
                "blocks": [
                    {"type": "tool_call", "id": "a", "name": "exec_command", "arguments": "{}"},
                    {"type": "tool_call", "id": "b", "name": "read_file", "arguments": "{}"}
                ]
            }))
            .unwrap(),
        )
        .unwrap();
    // In use: a second process must not write the same record.
    let busy = Session::open(&harness.home, &id).unwrap_err();
    assert!(busy.to_string().contains("open in another"));
    drop(session);

    let record = harness.home.sessions().join(format!("{id}.jsonl"));
    std::fs::OpenOptions::new()
        .append(true)
        .open(&record)
        .unwrap()
        .write_all(b"{\"type\":\"entry\",\"entry\":{\"role\":\"us")
        .unwrap();
    let session = Session::open(&harness.home, &id).unwrap();
    let results: Vec<_> = session
        .history()
        .iter()
        .filter_map(|e| match e {
            Entry::ToolResult {
                call_id,
                output,
                is_error,
                ..
            } => Some((call_id.clone(), output.clone(), *is_error)),
            _ => None,
        })
        .collect();
    assert_eq!(
        results,
        [
            ("a".into(), UNFINISHED_TOOL.into(), true),
            ("b".into(), UNFINISHED_TOOL.into(), true)
        ]
    );
    drop(session);
    // The half line is gone, so the record stays readable.
    let session = Session::open(&harness.home, &id).unwrap();
    assert_eq!(session.history().len(), 4);
    assert!(Session::open(&harness.home, "../escape").is_err());
}

#[tokio::test]
async fn a_stale_lock_is_taken_over() {
    let harness = Harness::new(Protocol::Anthropic).await;
    let session = new_session(&harness);
    let id = session.id().to_string();
    drop(session);
    // A process id that cannot exist.
    std::fs::write(harness.home.run().join(format!("{id}.lock")), "999999999").unwrap();
    assert!(Session::open(&harness.home, &id).is_ok());
}

#[tokio::test]
async fn instruction_files_are_read_from_the_repository_root_down() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("repo");
    let nested = root.join("a/b");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::create_dir_all(root.join(".git")).unwrap();
    std::fs::write(temp.path().join("AGENTS.md"), "OUTSIDE").unwrap();
    std::fs::write(root.join("AGENTS.md"), "ROOT RULE").unwrap();
    std::os::unix::fs::symlink("AGENTS.md", root.join("CLAUDE.md")).unwrap();
    std::fs::write(nested.join("CLAUDE.md"), "NESTED RULE").unwrap();
    let text = iris::prompt::load_instructions(&nested);
    assert_eq!(text.matches("ROOT RULE").count(), 1);
    assert!(text.find("ROOT RULE") < text.find("NESTED RULE"));
    assert!(!text.contains("OUTSIDE"));
    let prompt = iris::prompt::system_prompt(&nested, false, &text);
    assert!(prompt.contains("ROOT RULE") && prompt.contains("NESTED RULE"));
}
