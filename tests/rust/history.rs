//! The history sent to a model only grows; the system prompt and tools stay
//! as they were for the whole session; sessions survive restarts.

use std::io::Write;

use crate::support::harness::{Harness, conversation, frozen};
use crate::support::script::{Point, call, reply, status, text, thinking};
use iris::event::Event;
use iris::message::{Entry, Protocol};
use iris::store::{NewSession, Session, UNFINISHED_TOOL};
use serde_json::{Value, json};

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

#[tokio::test]
async fn parallel_images_keep_their_prefix_until_more_images_arrive() {
    let mut harness = Harness::new(Protocol::Anthropic).await;
    let paths: Vec<_> = (0..16).map(|i| format!("plot{i}.png")).collect();
    for path in &paths {
        image::RgbImage::new(2, 2)
            .save(harness.project.join(path))
            .unwrap();
    }
    harness.server.push(reply(vec![
        thinking("before images"),
        call("view_image", json!({"paths": &paths[..8]})),
        call("view_image", json!({"paths": &paths[8..]})),
    ]));
    harness
        .server
        .push(reply(vec![thinking("saw all images"), text("done")]));
    harness.run("compare the plots").await;
    harness.assert_clean();
    let first = harness.last_body();
    let count = |body: &Value| body.to_string().matches("\"type\":\"image\"").count();
    assert_eq!(count(&first), 16);

    // The same bytes and signatures must survive a text turn and a restart.
    harness.server.push(reply(vec![text("still done")]));
    harness.run("what did you see?").await;
    let follow_up = harness.last_body();
    assert!(is_prefix(&conversation(&first), &conversation(&follow_up)));
    assert!(follow_up.to_string().contains("saw all images"));
    harness.reopen();
    harness.server.push(reply(vec![call(
        "view_image",
        json!({"path": "plot0.png"}),
    )]));
    harness.server.push(reply(vec![text("checked")]));
    harness.run("look again").await;
    harness.assert_clean();
    let bodies = harness.server.bodies();
    assert!(is_prefix(
        &conversation(&follow_up),
        &conversation(&bodies[3])
    ));

    // Only a new image triggers a six-image eviction and invalidates the
    // thinking that depended on the old prefix. The saved results stay whole.
    let last = bodies.last().unwrap();
    assert_eq!(count(last), 11);
    assert!(last.to_string().contains("before images"));
    assert!(!last.to_string().contains("saw all images"));
    let stored: usize = harness
        .history()
        .iter()
        .filter_map(|e| match e {
            Entry::ToolResult { images, .. } => Some(images.len()),
            _ => None,
        })
        .sum();
    assert_eq!(stored, 17);
}

/// Old images are left out once there are many. The fake service refuses signed
/// thinking whose past has changed, so this also covers what goes back with them.
#[tokio::test]
async fn piling_up_images_never_sends_back_thinking_whose_past_changed() {
    let mut harness = Harness::new(Protocol::Anthropic).await;
    // A 1×1 PNG.
    let png: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f,
        0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8,
        0xcf, 0xc0, 0xf0, 0x1f, 0x00, 0x05, 0x00, 0x01, 0xff, 0x89, 0x99, 0x3d, 0x1d, 0x00, 0x00,
        0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];
    std::fs::write(harness.project.join("a.png"), png).unwrap();
    for turn in 0..30 {
        harness.server.push(reply(vec![
            thinking(&format!("look {turn}")),
            call("view_image", json!({"path": "a.png"})),
        ]));
    }
    harness
        .server
        .push(reply(vec![thinking("enough"), text("done")]));
    harness.run("look at it many times").await;
    harness.assert_clean();

    let bodies = harness.server.bodies();
    let count = |body: &Value, kind: &str| {
        body.to_string()
            .matches(&format!("\"type\":\"{kind}\""))
            .count()
    };
    let last = bodies.last().unwrap();
    assert!(count(last, "image") <= 12, "{}", count(last, "image"));
    assert!(count(last, "thinking") > 0, "all thinking was dropped");
    // What was sent changes only when a batch of images is left out.
    let changes = bodies
        .windows(2)
        .filter(|pair| !is_prefix(&conversation(&pair[0]), &conversation(&pair[1])))
        .count();
    assert!((1..=4).contains(&changes), "{changes} rewrites");
}
