//! Streamed replies replayed from a local fake, for every protocol: text,
//! reasoning, tool calls, broken streams and errors.

use crate::support::harness::{Harness, conversation};
use crate::support::script::{Fault, Point, call, reply, status, text, thinking};
use iris::event::Event;
use iris::message::{BlockBody, Entry, Protocol, UserKind};
use serde_json::{Value, json};

fn retries(harness: &Harness) -> usize {
    harness.count(|e| matches!(e, Event::Retry { .. }))
}

fn streamed_text(harness: &Harness) -> String {
    harness
        .seen
        .iter()
        .filter_map(|e| match e {
            Event::TextDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

fn replies(harness: &Harness) -> Vec<iris::message::Assistant> {
    harness
        .history()
        .into_iter()
        .filter_map(|e| match e {
            Entry::Assistant(a) => Some(a),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn text_reasoning_and_tool_calls_round_trip() {
    for protocol in Protocol::ALL {
        println!("{}", protocol.name());
        let mut harness = Harness::new(protocol).await;
        std::fs::write(harness.project.join("a.txt"), "alpha content\n").unwrap();
        harness.server.push(reply(vec![
            thinking("I should look at the file"),
            text("I will read it. 中文 ✓"),
            call("read_file", json!({"path": "a.txt"})),
            call(
                "exec_command",
                json!({"command": "cat a.txt; echo from-shell"}),
            ),
        ]));
        harness.server.push(reply(vec![text("All done.")]));
        harness.run("look at a.txt").await;
        harness.assert_clean();

        let thought: String = harness
            .seen
            .iter()
            .filter_map(|e| match e {
                Event::ThinkingDelta { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(thought, "I should look at the file");
        assert_eq!(streamed_text(&harness), "I will read it. 中文 ✓All done.");

        let first = &replies(&harness)[0];
        let kinds: Vec<&str> = first
            .blocks
            .iter()
            .filter_map(|b| match &b.body {
                BlockBody::Text { text } if !text.is_empty() => Some("text"),
                BlockBody::Thinking { text } if !text.is_empty() => Some("thinking"),
                BlockBody::ToolCall(_) => Some("call"),
                _ => None,
            })
            .collect();
        assert_eq!(kinds, ["thinking", "text", "call", "call"]);

        let results = harness.tool_results();
        assert!(results[0].1.contains("alpha content") && !results[0].2);
        assert!(results[1].1.contains("from-shell") && results[1].1.contains("Exit code: 0"));

        // What must be sent back unchanged is in the second request.
        let second = harness.server.bodies()[1].to_string();
        match protocol {
            Protocol::Anthropic => assert!(second.contains("sig-1-0")),
            Protocol::OpenaiResponses => {
                assert!(second.contains("enc-1-0") && second.contains("\"phase\":\"commentary\""))
            }
            Protocol::OpenaiChat => assert!(second.contains("\"reasoning_content\":\"I should")),
            Protocol::Gemini => assert!(second.contains("sig-1-0") && second.contains("sig-1-2")),
        }

        let request = &harness.server.requests()[0];
        let (name, value) = match protocol {
            Protocol::Anthropic => ("x-api-key", "test-key"),
            Protocol::Gemini => ("x-goog-api-key", "test-key"),
            _ => ("authorization", "Bearer test-key"),
        };
        assert_eq!(request.headers.get(name).map(String::as_str), Some(value));
        assert!(!request.path.contains("test-key"));
    }
}

#[tokio::test]
async fn a_drop_before_anything_finished_is_retried() {
    for protocol in Protocol::ALL {
        for point in [Point::FirstByte, Point::Thinking, Point::Text] {
            let mut harness = Harness::new(protocol).await;
            harness.server.push(
                reply(vec![thinking("first try"), text("broken off")]).at(point, Fault::Close),
            );
            harness.server.push(reply(vec![text("whole answer")]));
            harness.run("go").await;
            harness.assert_clean();
            assert_eq!(retries(&harness), 1, "{} {point:?}", protocol.name());
            let bodies = harness.server.bodies();
            assert_eq!(bodies[0], bodies[1], "the retry sends the same request");
            assert_eq!(replies(&harness).len(), 1);
            assert_eq!(replies(&harness)[0].text(), "whole answer");
        }
    }
}

#[tokio::test]
async fn a_drop_after_a_finished_call_runs_it_once_and_goes_on() {
    for protocol in Protocol::ALL {
        println!("{}", protocol.name());
        let mut harness = Harness::new(protocol).await;
        harness.server.push(
            reply(vec![
                text("running"),
                call("exec_command", json!({"command": "echo once >> log.txt"})),
                // On Chat Completions the first call is complete once this starts.
                call("read_file", json!({"path": "log.txt"})),
            ])
            .at(Point::End, Fault::Close),
        );
        harness.server.push(reply(vec![text("finished")]));
        harness.run("go").await;
        harness.assert_clean();
        assert_eq!(retries(&harness), 0, "the request must not be sent again");
        assert_eq!(
            std::fs::read_to_string(harness.project.join("log.txt")).unwrap(),
            "once\n"
        );
        assert!(
            harness
                .seen
                .iter()
                .any(|e| matches!(e, Event::Notice { text } if text.contains("incomplete")))
        );
        assert!(replies(&harness)[0].interrupted);
    }
}

#[tokio::test]
async fn a_drop_after_finished_text_ends_the_turn() {
    let mut harness = Harness::new(Protocol::Anthropic).await;
    harness
        .server
        .push(reply(vec![text("a finished block")]).at(Point::End, Fault::Close));
    harness.run("go").await;
    harness.assert_clean();
    assert_eq!(harness.server.requests().len(), 1);
    assert_eq!(replies(&harness)[0].text(), "a finished block");
}

#[tokio::test]
async fn errors_inside_a_stream() {
    for protocol in Protocol::ALL {
        let (temporary, permanent) = match protocol {
            Protocol::Anthropic => ("overloaded_error", "invalid_request_error"),
            Protocol::Gemini => ("UNAVAILABLE", "INVALID_ARGUMENT"),
            _ => ("server_error", "invalid_request_error"),
        };
        let broken = |code: &str| {
            reply(vec![thinking("hmm"), text("half")]).at(
                Point::Text,
                Fault::Error {
                    code: code.into(),
                    message: "something happened".into(),
                },
            )
        };
        let mut harness = Harness::new(protocol).await;
        harness.server.push(broken(temporary));
        harness.server.push(reply(vec![text("recovered")]));
        harness.run("go").await;
        harness.assert_clean();
        assert_eq!(retries(&harness), 1);

        let mut harness = Harness::new(protocol).await;
        harness.server.push(broken(permanent));
        harness.run("go").await;
        assert_eq!(harness.server.requests().len(), 1, "{}", protocol.name());
        assert!(harness.errors()[0].contains("something happened"));
        // The conversation goes on afterwards.
        harness.server.push(reply(vec![text("fine now")]));
        harness.seen.clear();
        harness.run("again").await;
        harness.assert_clean();
    }
}

#[tokio::test]
async fn http_errors() {
    for protocol in Protocol::ALL {
        for (step, retried) in [
            (status(500, &[], "boom"), true),
            (status(529, &[], "overloaded_error"), true),
            (
                status(429, &[("retry-after-ms", "5")], "rate_limit_error"),
                true,
            ),
            (status(400, &[], "invalid_request_error: bad"), false),
            (status(401, &[], "authentication_error"), false),
            (status(429, &[], "insufficient_quota"), false),
            (status(503, &[("x-should-retry", "false")], "no"), false),
        ] {
            let mut harness = Harness::new(protocol).await;
            harness.server.push(step);
            if retried {
                harness.server.push(reply(vec![text("ok")]));
            }
            harness.run("go").await;
            assert_eq!(retries(&harness), usize::from(retried));
            assert_eq!(harness.errors().len(), usize::from(!retried));
            assert_eq!(harness.server.unused(), 0);
        }
    }
}

#[tokio::test]
async fn retries_run_out() {
    let mut harness = Harness::new(Protocol::OpenaiChat).await;
    for _ in 0..4 {
        harness.server.push(status(500, &[], "still broken"));
    }
    harness.run("go").await;
    assert_eq!(retries(&harness), 3);
    assert!(harness.errors()[0].contains("gave up after 3 retries"));
    assert_eq!(harness.server.requests().len(), 4);
}

#[tokio::test]
async fn a_stalled_stream_is_dropped_and_retried() {
    for protocol in Protocol::ALL {
        let mut harness = Harness::with(protocol, |_, limits| limits.idle_timeout_ms = 400).await;
        harness
            .server
            .push(reply(vec![text("never finishes")]).pause_at(Point::Text));
        harness.server.push(reply(vec![text("ok")]));
        harness.run("go").await;
        harness.assert_clean();
        assert_eq!(retries(&harness), 1);
        harness.server.wait_hung_up(1).await;
    }
}

#[tokio::test]
async fn an_empty_reply_is_an_error() {
    for protocol in Protocol::ALL {
        let mut harness = Harness::new(protocol).await;
        harness.server.push(reply(vec![]));
        harness.server.push(reply(vec![thinking("only thought")]));
        harness.server.push(reply(vec![text("something")]));
        harness.run("go").await;
        harness.assert_clean();
        assert_eq!(retries(&harness), 2, "{}", protocol.name());
        assert_eq!(replies(&harness).len(), 1);
    }
}

#[tokio::test]
async fn a_call_cut_off_by_the_output_limit_does_not_run() {
    // Gemini sends calls whole, so it cannot cut one in half.
    for protocol in [
        Protocol::Anthropic,
        Protocol::OpenaiResponses,
        Protocol::OpenaiChat,
    ] {
        let mut harness = Harness::new(protocol).await;
        harness.server.push(
            reply(vec![
                text("writing"),
                call("exec_command", json!({"command": "touch should-not-exist"})),
            ])
            .truncated(),
        );
        harness.server.push(reply(vec![text("smaller steps")]));
        harness.run("go").await;
        harness.assert_clean();
        assert!(!harness.project.join("should-not-exist").exists());
        assert!(harness.tool_results().is_empty(), "{}", protocol.name());
        assert!(
            harness
                .last_body()
                .to_string()
                .contains("cut off by the output limit")
        );
    }
}

#[tokio::test]
async fn pause_turn_sends_the_reply_back_without_a_new_message() {
    let mut harness = Harness::new(Protocol::Anthropic).await;
    harness
        .server
        .push(reply(vec![thinking("searching"), text("one moment")]).paused_turn());
    harness.server.push(reply(vec![text("here it is")]));
    harness.run("go").await;
    harness.assert_clean();
    let messages = conversation(&harness.server.bodies()[1]);
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[1]["role"], "assistant");
}

fn has_summary(harness: &Harness) -> bool {
    harness.history().iter().any(|e| {
        matches!(
            e,
            Entry::User {
                kind: UserKind::Summary,
                ..
            }
        )
    })
}

#[tokio::test]
async fn a_full_context_is_compacted_in_the_middle_of_a_task() {
    for protocol in Protocol::ALL {
        println!("{}", protocol.name());
        let mut harness = Harness::new(protocol).await;
        harness.server.push(
            reply(vec![
                thinking("work"),
                call("exec_command", json!({"command": "echo step-one-output"})),
            ])
            .using(98_000),
        );
        harness
            .server
            .push(reply(vec![text("SUMMARY: ran step one")]));
        harness.server.push(reply(vec![text("task finished")]));
        harness.run("do the two steps").await;
        harness.assert_clean();
        let bodies = harness.server.bodies();
        // The summary request still carries the tool result.
        assert!(bodies[1].to_string().contains("step-one-output"));
        let after = bodies[2].to_string();
        assert!(after.contains("SUMMARY: ran step one"));
        assert!(
            after.contains("do the two steps"),
            "the user's words are kept"
        );
        assert!(after.contains("Continue the task"));
        assert!(!after.contains("step-one-output") && !after.contains("sig-1-0"));
        assert!(has_summary(&harness));
    }
}

#[tokio::test]
async fn compact_bounds_prefill_and_decode_on_all_protocols() {
    for protocol in Protocol::ALL {
        let mut harness = Harness::with(protocol, |provider, _| {
            provider.max_output_tokens = 150_000;
            // A legacy relay can supply the output field itself.
            if protocol == Protocol::OpenaiChat {
                provider
                    .extra_body
                    .insert("max_tokens".into(), json!(150_000));
            }
        })
        .await;
        let limit = |body: &Value| {
            match protocol {
                Protocol::OpenaiChat | Protocol::Anthropic => &body["max_tokens"],
                Protocol::OpenaiResponses => &body["max_output_tokens"],
                Protocol::Gemini => &body["generationConfig"]["maxOutputTokens"],
            }
            .as_u64()
            .unwrap()
        };
        harness
            .server
            .push(reply(vec![text("first")]).using(99_000));
        harness.run("first request").await;
        // Even the tool-free transcript may exceed a relay's real window.
        harness
            .server
            .push(status(400, &[], "prefill + decode > context"));
        harness
            .server
            .push(reply(vec![text("summary of first request")]));
        harness.server.push(reply(vec![text("done")]));
        harness
            .run(&format!("{}continue here", "界".repeat(9000)))
            .await;
        harness.assert_clean();
        let bodies = harness.server.bodies();
        assert_eq!(bodies.len(), 4);
        assert!(limit(&bodies[0]) < 98_000);
        assert!(bodies[1].to_string().contains("# The conversation"));
        // The short transcript leaves more than half the window for the summary.
        assert!((49_000..89_000).contains(&limit(&bodies[1])));
        assert!(limit(&bodies[2]) < limit(&bodies[1]));
        assert!(bodies[2].to_string().len() < bodies[1].to_string().len());
        assert!(bodies[2].to_string().contains("continue here"));
        assert!(bodies[3].to_string().contains("summary of first request"));
        assert!(limit(&bodies[3]) < 98_000);
        assert!(limit(&bodies[3]) > limit(&bodies[2]));
    }
}

#[tokio::test]
async fn manual_compact_uses_the_model_limit_and_recovers_from_relay_overflow() {
    let mut harness = Harness::with(Protocol::Anthropic, |provider, _| {
        provider.max_output_tokens = 32_768;
    })
    .await;
    harness.server.push(reply(vec![text("answer")]));
    harness.run("task").await;
    harness
        .server
        .push(status(400, &[], "prefill + decode > context"));
    harness.server.push(reply(vec![text("handoff")]));
    harness.start_compaction();
    harness.idle().await;
    harness.assert_clean();
    let bodies = harness.server.bodies();
    assert_eq!(bodies[0]["max_tokens"], 32_768);
    assert_eq!(bodies[1]["max_tokens"], 32_768);
    assert_eq!(bodies[2]["max_tokens"], 32_768);
    assert!(bodies[2]["tools"].as_array().is_none_or(Vec::is_empty));
    assert!(bodies[2].to_string().contains("# The conversation"));
    assert!(has_summary(&harness));
}

#[tokio::test]
async fn auto_compact_keeps_the_model_output_budget_near_the_context_limit() {
    let mut harness = Harness::with(Protocol::OpenaiResponses, |provider, _| {
        provider.context_window = 500_000;
        provider.max_output_tokens = 32_000;
    })
    .await;
    harness
        .server
        .push(reply(vec![text("first")]).using(469_081));
    harness.run("start").await;
    let summary = "交接".repeat(5_000);
    harness.server.push(reply(vec![text(&summary)]));
    harness.server.push(reply(vec![text("done")]));
    harness.run("continue").await;
    harness.assert_clean();

    let bodies = harness.server.bodies();
    assert_eq!(bodies.len(), 3);
    assert_eq!(bodies[1]["max_output_tokens"], 32_000);
    assert!(bodies[1].to_string().contains("# The conversation"));
    assert!(bodies[2].to_string().contains(&summary));
    assert!(has_summary(&harness));
}

#[tokio::test]
async fn compact_does_not_replace_history_when_the_summary_cannot_fit() {
    let mut harness = Harness::new(Protocol::Anthropic).await;
    harness.server.push(reply(vec![text("answer")]));
    harness.run("keep this").await;
    let before = harness.history();
    harness
        .server
        .push(reply(vec![text(&"界".repeat(100_000))]));
    harness.start_compaction();
    harness.idle().await;
    assert_eq!(harness.history(), before);
    assert_eq!(
        harness.count(|event| *event == Event::CompactEnd { ok: false }),
        1
    );
}

#[tokio::test]
async fn context_overflow_errors() {
    for protocol in Protocol::ALL {
        // Too long: compact, then go on.
        let mut harness = Harness::new(protocol).await;
        harness.server.push(reply(vec![text("first")]));
        harness.run("one").await;
        harness
            .server
            .push(status(400, &[], "prompt is too long: 210000 > 200000"));
        harness.server.push(reply(vec![text("SUMMARY")]));
        harness.server.push(reply(vec![text("second")]));
        harness.run("two").await;
        harness.assert_clean();
        assert!(has_summary(&harness));

        // Too long even to summarize: fall back to a plain transcript.
        let mut harness = Harness::new(protocol).await;
        harness.server.push(reply(vec![text("first")]));
        harness.run("one").await;
        harness.server.push(status(400, &[], "prompt is too long"));
        harness.server.push(status(400, &[], "prompt is too long"));
        harness.server.push(reply(vec![text("SUMMARY")]));
        harness.server.push(reply(vec![text("second")]));
        harness.run("two").await;
        harness.assert_clean();
        let bodies = harness.server.bodies();
        assert!(bodies[3].to_string().contains("# The conversation"));
    }
}

#[tokio::test]
async fn the_output_limit_is_lowered_before_compacting() {
    let mut harness = Harness::new(Protocol::Anthropic).await;
    harness.server.push(status(
        400,
        &[],
        "input length and `max_tokens` exceed context limit",
    ));
    harness.server.push(reply(vec![text("fits now")]));
    harness.run("go").await;
    harness.assert_clean();
    let bodies = harness.server.bodies();
    assert_eq!(bodies[0]["max_tokens"], 4000);
    assert_eq!(bodies[1]["max_tokens"], 2000);
    assert_eq!(conversation(&bodies[0]), conversation(&bodies[1]));
}

#[tokio::test]
async fn manual_compaction_and_its_failures() {
    for protocol in Protocol::ALL {
        let mut harness = Harness::new(protocol).await;
        harness.server.push(reply(vec![text("answer")]));
        harness.run("question").await;
        let before = harness.history();

        for bad in [
            reply(vec![call("exec_command", json!({"command": "touch nope"}))]),
            reply(vec![thinking("no text")]),
            reply(vec![text("half a summary")]).truncated(),
        ] {
            harness.server.push(bad);
            harness.start_compaction();
            harness.idle().await;
            assert_eq!(
                harness.history(),
                before,
                "a failed summary changes nothing"
            );
        }
        assert!(!harness.project.join("nope").exists());

        harness.server.push(reply(vec![text("SUMMARY")]));
        harness.start_compaction();
        harness.idle().await;
        assert_eq!(harness.history().len(), 1);
        harness.server.push(reply(vec![text("next answer")]));
        harness.run("next question").await;
        harness.assert_clean();
    }
}

#[tokio::test]
async fn parallel_calls_keep_their_order() {
    for protocol in Protocol::ALL {
        let mut harness = Harness::new(protocol).await;
        std::fs::write(harness.project.join("one"), "ONE").unwrap();
        std::fs::write(harness.project.join("two"), "TWO").unwrap();
        harness.server.push(reply(vec![
            call(
                "exec_command",
                json!({"command": "sleep 0.4; echo slow >> order"}),
            ),
            call("exec_command", json!({"command": "echo fast >> order"})),
            call("read_file", json!({"path": "one"})),
            call("read_file", json!({"path": "two"})),
            call("no_such_tool", json!({})),
        ]));
        harness.server.push(reply(vec![text("done")]));
        harness.run("go").await;
        harness.assert_clean();
        assert_eq!(
            std::fs::read_to_string(harness.project.join("order")).unwrap(),
            "slow\nfast\n",
            "commands run one after another"
        );
        let results = harness.tool_results();
        assert!(results[2].1.contains("ONE") && results[3].1.contains("TWO"));
        assert!(results[4].2 && results[4].1.contains("no tool named"));
    }
}

#[tokio::test]
async fn switching_protocols_keeps_the_conversation() {
    use crate::support::harness::provider;
    use crate::support::rules::check;
    use iris::config::Provider;
    use iris::provider::{RequestContext, build_request};

    // A history written on one protocol must be acceptable to the others.
    for from in Protocol::ALL {
        let mut harness = Harness::new(from).await;
        harness.server.push(reply(vec![
            thinking("private reasoning"),
            text("running"),
            call("exec_command", json!({"command": "echo hi"})),
        ]));
        harness.server.push(reply(vec![text("done")]));
        harness.run("go").await;
        let mut history = harness.history();
        history.push(Entry::User {
            text: "and now elsewhere".into(),
            kind: UserKind::Input,
            batch: 99,
            images: Vec::new(),
        });
        for to in Protocol::ALL.into_iter().filter(|p| *p != from) {
            let target: Provider = provider(to, "http://localhost:1");
            let request = build_request(
                &target,
                None,
                &RequestContext {
                    system: "S",
                    tools: &[],
                    history: &history,
                    session_id: "s",
                    max_output_tokens: 100,
                },
            );
            let headers = request.headers.iter().cloned().collect();
            check(to, &headers, &request.body, &Default::default())
                .unwrap_or_else(|e| panic!("{} to {}: {e}", from.name(), to.name()));
            let body: Value = request.body;
            assert!(!body.to_string().contains("private reasoning"));
        }
    }
}

async fn drain_http_request(socket: &mut tokio::net::TcpStream) {
    use tokio::io::AsyncReadExt;
    let mut data = Vec::new();
    let mut buf = [0u8; 8192];
    let header_end = loop {
        if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        match socket.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => data.extend_from_slice(&buf[..n]),
        }
    };
    let head = String::from_utf8_lossy(&data[..header_end]);
    let content_len: usize = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse().ok())
                .flatten()
        })
        .unwrap_or(0);
    let mut have = data.len().saturating_sub(header_end + 4);
    while have < content_len {
        match socket.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => have += n,
        }
    }
}

#[tokio::test]
async fn ping_only_stream_times_out_and_retries_without_zero_usage() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};
    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let connections = Arc::new(AtomicUsize::new(0));
    let conn_counter = connections.clone();

    let server_task = tokio::spawn(async move {
        for attempt in 0..2 {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            conn_counter.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                drain_http_request(&mut socket).await;
                let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
                if socket.write_all(head.as_bytes()).await.is_err() {
                    return;
                }
                if attempt == 0 {
                    // Emit a zero-usage message_start, then keep sending SSE comments and
                    // Anthropic ping events faster than first_token_timeout_ms forever.
                    let start = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m1\",\"usage\":{\"input_tokens\":0,\"output_tokens\":0}}}\n\n";
                    let _ = socket.write_all(start.as_bytes()).await;
                    let _ = socket.flush().await;
                    for _ in 0..60 {
                        tokio::time::sleep(Duration::from_millis(40)).await;
                        let ping = ": keepalive\n\nevent: ping\ndata: {\"type\":\"ping\"}\n\n";
                        if socket.write_all(ping.as_bytes()).await.is_err() {
                            break;
                        }
                        let _ = socket.flush().await;
                    }
                } else {
                    let body = concat!(
                        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m2\",\"usage\":{\"input_tokens\":42,\"output_tokens\":0}}}\n\n",
                        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
                        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"recovered\"}}\n\n",
                        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
                        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":7}}\n\n",
                        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
                    );
                    let _ = socket.write_all(body.as_bytes()).await;
                    let _ = socket.flush().await;
                    let _ = socket.shutdown().await;
                }
            });
        }
    });

    let mut harness = Harness::with(Protocol::Anthropic, |provider, limits| {
        provider.base_url = format!("http://{addr}/v1");
        limits.first_token_timeout_ms = 220;
        limits.idle_timeout_ms = 5_000;
        limits.retry_base_ms = 10;
    })
    .await;

    let started = Instant::now();
    harness.run("hello").await;
    let elapsed = started.elapsed();
    server_task.abort();

    assert!(
        elapsed < Duration::from_secs(2),
        "SSE comments/pings must not extend first_token_timeout_ms (took {elapsed:?})"
    );
    assert_eq!(
        connections.load(Ordering::SeqCst),
        2,
        "retry must use a fresh TCP connection"
    );
    assert_eq!(retries(&harness), 1);
    assert_eq!(streamed_text(&harness), "recovered");
    assert_eq!(replies(&harness).len(), 1);

    // Verify zero-usage aborted message_start did not emit any 0/0 usage event.
    let usages: Vec<(u64, u64)> = harness
        .seen
        .iter()
        .filter_map(|e| match e {
            Event::Usage { input, output, .. } => Some((*input, *output)),
            _ => None,
        })
        .collect();
    assert_eq!(usages, vec![(42, 7)]);
}

#[tokio::test]
async fn mid_stream_ping_stall_times_out_at_stream_idle() {
    use std::time::{Duration, Instant};
    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server_task = tokio::spawn(async move {
        let Ok((mut socket, _)) = listener.accept().await else {
            return;
        };
        drain_http_request(&mut socket).await;
        let head = concat!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n",
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m1\",\"usage\":{\"input_tokens\":10,\"output_tokens\":0}}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"partial\"}}\n\n",
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        );
        if socket.write_all(head.as_bytes()).await.is_err() {
            return;
        }
        let _ = socket.flush().await;
        for _ in 0..60 {
            tokio::time::sleep(Duration::from_millis(40)).await;
            let ping = ": keepalive\n\nevent: ping\ndata: {\"type\":\"ping\"}\n\n";
            if socket.write_all(ping.as_bytes()).await.is_err() {
                break;
            }
            let _ = socket.flush().await;
        }
    });

    let mut harness = Harness::with(Protocol::Anthropic, |provider, limits| {
        provider.base_url = format!("http://{addr}/v1");
        limits.first_token_timeout_ms = 4_000;
        limits.stream_idle_timeout_ms = 220;
        limits.idle_timeout_ms = 8_000;
    })
    .await;

    let started = Instant::now();
    harness.run("hello").await;
    let elapsed = started.elapsed();
    server_task.abort();

    assert!(
        elapsed < Duration::from_secs(2),
        "mid-stream stall should time out at stream_idle_timeout_ms, not first_token_timeout_ms (took {elapsed:?})"
    );
    assert_eq!(streamed_text(&harness), "partial");
    assert_eq!(replies(&harness).len(), 1);
    let notices: Vec<&str> = harness
        .seen
        .iter()
        .filter_map(|e| match e {
            Event::Notice { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        notices
            .iter()
            .any(|n| n.contains("incomplete") && n.contains("stalled")),
        "expected incomplete-reply notice after mid-stream stall: {notices:?}"
    );
}

#[tokio::test]
async fn gemini_ctrl_loop_ends_cleanly_and_whitespace_does_not_extend_idle() {
    use std::time::{Duration, Instant};
    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpListener;

    // 1. Gemini streaming a `<ctrl46>` storm ends cleanly right after the 3rd tag,
    //    preserving the real prose and saving zero `<ctrl46>` to history.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let ctrl_server = tokio::spawn(async move {
        let Ok((mut socket, _)) = listener.accept().await else {
            return;
        };
        drain_http_request(&mut socket).await;
        let head = concat!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n",
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"*(Summary complete.)*\"}]}}]}\n\n",
        );
        if socket.write_all(head.as_bytes()).await.is_err() {
            return;
        }
        let _ = socket.flush().await;
        for _ in 0..500 {
            let chunk = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"\\n<ctrl46>\"}]}}]}\n\n";
            if socket.write_all(chunk.as_bytes()).await.is_err() {
                break;
            }
            let _ = socket.flush().await;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });

    let mut harness = Harness::with(Protocol::Gemini, |provider, limits| {
        provider.base_url = format!("http://{addr}/v1beta");
        limits.first_token_timeout_ms = 4_000;
        limits.stream_idle_timeout_ms = 2_000;
        limits.idle_timeout_ms = 8_000;
    })
    .await;

    let started = Instant::now();
    harness.run("check status").await;
    let elapsed = started.elapsed();
    ctrl_server.abort();

    assert!(
        elapsed < Duration::from_secs(2),
        "ctrl46 storm should end immediately instead of hanging (took {elapsed:?})"
    );
    assert_eq!(streamed_text(&harness), "*(Summary complete.)*");
    let saved = replies(&harness);
    assert_eq!(saved.len(), 1);
    let saved_text: String = saved[0]
        .blocks
        .iter()
        .filter_map(|b| match &b.body {
            BlockBody::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(saved_text, "*(Summary complete.)*");

    // 2. Pure-whitespace text deltas must not keep extending stream_idle_timeout_ms forever.
    let ws_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_addr = ws_listener.local_addr().unwrap();
    let ws_server = tokio::spawn(async move {
        let Ok((mut socket, _)) = ws_listener.accept().await else {
            return;
        };
        drain_http_request(&mut socket).await;
        let head = concat!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n",
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"hello\"}]}}]}\n\n",
        );
        if socket.write_all(head.as_bytes()).await.is_err() {
            return;
        }
        let _ = socket.flush().await;
        for _ in 0..80 {
            tokio::time::sleep(Duration::from_millis(40)).await;
            let chunk =
                "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"    \"}]}}]}\n\n";
            if socket.write_all(chunk.as_bytes()).await.is_err() {
                break;
            }
            let _ = socket.flush().await;
        }
    });

    let mut ws_harness = Harness::with(Protocol::Gemini, |provider, limits| {
        provider.base_url = format!("http://{ws_addr}/v1beta");
        limits.first_token_timeout_ms = 4_000;
        limits.stream_idle_timeout_ms = 220;
        limits.idle_timeout_ms = 8_000;
        limits.max_retries = 0;
    })
    .await;

    let started = Instant::now();
    ws_harness.run("hello").await;
    let elapsed = started.elapsed();
    ws_server.abort();

    assert!(
        elapsed < Duration::from_secs(2),
        "whitespace-only deltas must time out at stream_idle_timeout_ms (took {elapsed:?})"
    );
    assert!(
        ws_harness
            .seen
            .iter()
            .any(|e| matches!(e, Event::Error { text } if text.contains("stalled"))),
        "expected stalled error after whitespace-only stream: {:?}",
        ws_harness.seen
    );
}
