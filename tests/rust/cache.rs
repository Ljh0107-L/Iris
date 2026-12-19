//! Exercise actual requests and replays without relying on a provider cache.
use crate::support::daemon::World;
use crate::support::harness::{Harness, provider};
use crate::support::script::{call, reply, status, text, thinking};
use iris::message::Protocol::OpenaiResponses;
use serde_json::{Value, json};

const MODEL: &str = "gpt-6.3-astra";

fn effort(h: &Harness, level: &str) {
    let mut p = provider(OpenaiResponses, &h.server.url);
    p.model = MODEL.into();
    iris::thinking::apply(&mut p, level);
    h.control.set_target(p, Some("test-key".into()));
}

fn updates(body: &Value) -> Vec<&str> {
    body["input"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["type"] == "configuration_update")
        .map(|item| item["reasoning"]["effort"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn effort_changes_preserve_reasoning_on_replay_and_reset_after_compact() {
    let mut h = Harness::new(OpenaiResponses).await;
    for (i, level) in ["low", "high", "high", "medium"].into_iter().enumerate() {
        if i == 2 {
            h.reopen();
        }
        effort(&h, level);
        h.server.push(reply(vec![thinking("plan"), text("done")]));
        h.run("next").await;
        let body = h.last_body();
        assert_eq!(body["reasoning"]["effort"], "low");
        let expected = ["high", "medium"];
        assert_eq!(updates(&body), expected[..[0, 1, 1, 2][i]]);
        if i == 1 || i == 3 {
            let input = body["input"].as_array().unwrap();
            assert_eq!(input[input.len() - 2]["type"], "configuration_update");
            assert_eq!(input.last().unwrap()["role"], "user");
        }
    }
    h.server.push(reply(vec![text("handoff")]));
    h.start_compaction();
    h.idle().await;
    assert_eq!(updates(&h.last_body()), ["high", "medium"]);
    h.server.push(reply(vec![text("ok")]));
    h.run("continue").await;
    let body = h.last_body();
    assert_eq!(body["reasoning"]["effort"], "medium");
    assert!(updates(&body).is_empty());
    h.assert_clean();
}

#[tokio::test]
async fn gateway_rejecting_updates_gets_one_compatible_retry() {
    let mut h = Harness::new(OpenaiResponses).await;
    effort(&h, "low");
    h.server.push(reply(vec![text("ready")]));
    h.run("start").await;
    effort(&h, "high");
    h.server.push(status(
        400,
        &[],
        "unsupported input type configuration_update",
    ));
    h.server.push(reply(vec![text("ok")]));
    h.run("more").await;
    h.server.push(reply(vec![text("ok")]));
    h.run("more again").await;
    let bodies = h.server.bodies();
    assert_eq!(bodies.len(), 4);
    assert_eq!(updates(&bodies[1]), ["high"]);
    for b in &bodies[2..] {
        assert_eq!(b["reasoning"]["effort"], "high");
        assert!(updates(b).is_empty());
    }
    h.assert_clean();
}

#[tokio::test(flavor = "multi_thread")]
async fn fork_shares_wire_prefix_but_not_parent_permissions() {
    let mut world = World::with_config(OpenaiResponses,
        "headers = { x-session-id = \"{session_uuid}\" }\n[[providers.fake.models]]\nid = \"gpt-6.3-astra\"").await;
    let mut client = world.client().await;
    let root = client
        .call(
            "sessions.create",
            json!({"cwd":world.project(),"model":MODEL}),
        )
        .await;
    let id = &root["id"];
    let marker = "You are now a forked child session";
    world.server.push(reply(vec![call(
        "spawn_session",
        json!({
            "title":"branch","prompt":"read only","fork":true
        }),
    )]));
    world.server.push(reply(vec![text("ok")]));
    // Simulate a relay ignoring tool_choice. No question should reach the UI.
    world.server.push_for(
        marker,
        reply(vec![call(
            "ask_user",
            json!({"questions":[{"question":"continue?"}]}),
        )]),
    );
    world.server.push_for(marker, reply(vec![text("done")]));
    client
        .call("session.send", json!({"id":id,"text":"fork now"}))
        .await;
    world.asked(4).await;
    let sessions = client.sessions().await;
    let child = sessions.iter().find(|s| s["parent_id"] == *id).unwrap()["id"].clone();
    client.rests(child.as_str().unwrap()).await;
    client.rests(id.as_str().unwrap()).await;
    let parent = &world.server.bodies()[0];
    let forked = world.server.bodies_with(marker);
    let branch = &forked[0];
    assert_eq!(branch["prompt_cache_key"], *id);
    assert_eq!(branch["tools"], parent["tools"]);
    assert!(
        branch["input"]
            .as_array()
            .unwrap()
            .starts_with(parent["input"].as_array().unwrap())
    );
    assert_eq!(branch["tool_choice"]["type"], "allowed_tools");
    for name in ["ask_user", "reparent_session"] {
        assert!(
            branch["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["name"] == name)
        );
        assert!(
            !branch["tool_choice"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["name"] == name)
        );
    }
    assert!(
        forked[1]["input"]
            .to_string()
            .contains("no tool named `ask_user`")
    );
    let requests = world.server.requests();
    let branch_request = requests
        .iter()
        .find(|r| r.body.to_string().contains(marker))
        .unwrap();
    assert_ne!(
        requests[0].headers["x-session-id"],
        branch_request.headers["x-session-id"]
    );
    world.stop().await;
    world.start().await;
    let mut client = world.client().await;
    world.server.push_for(marker, reply(vec![text("resumed")]));
    client
        .call("session.send", json!({"id":child,"text":"again"}))
        .await;
    world.asked(5).await;
    assert_eq!(world.server.bodies_with(marker)[2]["prompt_cache_key"], *id);
    assert_eq!(world.server.violations(), Vec::<String>::new());
}
