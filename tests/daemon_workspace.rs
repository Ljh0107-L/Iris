//! Files, images, commands, Git review and the terminal through `irisd`.

mod support;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use iris::daemon::files::decode_base64;
use iris::message::Protocol;
use serde_json::json;
use support::daemon::{Client, World};
use support::script::{call, reply, text};

async fn session(client: &mut Client, world: &World) -> String {
    let info = client
        .call("sessions.create", json!({"cwd": world.project()}))
        .await;
    let id = info["id"].as_str().unwrap().to_string();
    client.call("session.open", json!({"id": id})).await;
    client.drop_pending();
    id
}

fn write(world: &World, name: &str, content: &str) {
    let path = world.path("project").join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn files_are_listed_read_and_found() {
    let world = World::new(Protocol::Anthropic).await;
    write(&world, "src/main.rs", "fn main() {}\n");
    write(&world, "src/lib/helpers.rs", "// help\n");
    write(&world, "README.md", "# Title\n");
    write(&world, "node_modules/pkg/index.js", "x");
    std::fs::write(world.path("project/pic.png"), [0x89, b'P', b'N', b'G']).unwrap();
    std::fs::write(world.path("project/blob"), [0u8, 1, 2]).unwrap();
    let mut client = world.client().await;
    let id = session(&mut client, &world).await;

    let list = client
        .call("files.list", json!({"id": id, "path": ""}))
        .await;
    let names: Vec<&str> = list["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        ["node_modules", "src", "blob", "pic.png", "README.md"]
    );

    let file = client
        .call("files.read", json!({"id": id, "path": "src/main.rs"}))
        .await;
    assert_eq!(file["kind"], "text");
    assert_eq!(file["content"], "fn main() {}\n");
    let image = client
        .call("files.read", json!({"id": id, "path": "pic.png"}))
        .await;
    assert_eq!(image["kind"], "image");
    assert!(
        image["dataUrl"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,")
    );
    let blob = client
        .call("files.read", json!({"id": id, "path": "blob"}))
        .await;
    assert_eq!(blob["kind"], "binary");
    let bytes = client
        .call("files.bytes", json!({"id": id, "path": "blob"}))
        .await;
    assert_eq!(
        decode_base64(bytes["data"].as_str().unwrap()).unwrap(),
        [0, 1, 2]
    );
    let missing = client
        .request("files.read", json!({"id": id, "path": "nope"}))
        .await;
    assert!(missing.is_err());

    let found = client
        .call("files.search", json!({"id": id, "query": "hel"}))
        .await;
    assert_eq!(found[0]["path"], "src/lib/helpers.rs");
    let folder = client
        .call(
            "files.search",
            json!({"cwd": world.project(), "query": "lib"}),
        )
        .await;
    assert_eq!(folder[0]["path"], "src/lib/");
    let all = client
        .call("files.search", json!({"id": id, "query": ""}))
        .await;
    assert!(!all.to_string().contains("node_modules"));
}

#[tokio::test(flavor = "multi_thread")]
async fn images_reach_every_protocol() {
    for protocol in Protocol::ALL {
        let world = World::new(protocol).await;
        world.server.push(reply(vec![text("I see a picture.")]));
        let mut client = world.client().await;
        let id = session(&mut client, &world).await;
        client
            .call(
                "session.send",
                json!({"id": id, "text": "what is this?",
                       "images": [{"media_type": "image/png", "data": "iVBORw0KGgo="}]}),
            )
            .await;
        client.idle().await;
        let body = world.server.bodies()[0].to_string();
        assert!(body.contains("iVBORw0KGgo="), "{}: {body}", protocol.name());
        let marker = match protocol {
            Protocol::Anthropic => "\"media_type\":\"image/png\"",
            Protocol::OpenaiResponses => "\"input_image\"",
            Protocol::OpenaiChat => "\"image_url\"",
            Protocol::Gemini => "\"inlineData\"",
        };
        assert!(body.contains(marker), "{}", protocol.name());
        assert_eq!(world.server.violations(), Vec::<String>::new());
        let bad = client
            .request(
                "session.send",
                json!({"id": id, "text": "x", "images": [{"media_type": "text/html", "data": ""}]}),
            )
            .await;
        assert!(bad.unwrap_err().contains("not supported"));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_command_of_your_own_runs_without_the_model_and_is_remembered() {
    let world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let id = session(&mut client, &world).await;
    client
        .call(
            "session.send",
            json!({"id": id, "text": "echo from-bang; exit 2", "shell": true}),
        )
        .await;
    client.idle().await;
    assert!(world.server.requests().is_empty(), "no model request");
    let snapshot = client.call("session.open", json!({"id": id})).await;
    let entry = &snapshot["live"]["entries"][0]["entry"];
    assert_eq!(entry["kind"], "shell");
    let recorded = entry["text"].as_str().unwrap();
    assert!(recorded.contains("$ echo from-bang; exit 2") && recorded.contains("Exit code: 2"));
    assert_eq!(snapshot["live"]["tools"], json!({}));

    // The model sees what happened; stopping ends a long one.
    world.server.push(reply(vec![text("It failed with 2.")]));
    client
        .call("session.send", json!({"id": id, "text": "what happened?"}))
        .await;
    client.idle().await;
    assert!(world.server.bodies()[0].to_string().contains("from-bang"));
    client.drop_pending();
    client
        .call(
            "session.send",
            json!({"id": id, "text": "sleep 30", "shell": true}),
        )
        .await;
    client.wait_data("tool_start").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    client.call("session.stop", json!({"id": id})).await;
    client.wait_data("turn_end").await;
    let after = client.call("session.open", json!({"id": id})).await;
    let last = after["live"]["entries"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .clone();
    // Esc stops the waiting, not the command.
    let text = last["entry"]["text"].as_str().unwrap();
    assert!(
        text.contains("Still running in the background as command"),
        "{text}"
    );
    let tasks = &after["live"]["tasks"]["tasks"];
    assert_eq!(tasks[0]["state"], "running", "{tasks}");
    assert_eq!(tasks[0]["waited"], false);
    assert_eq!(world.server.violations(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn custom_slash_commands_are_expanded() {
    let world = World::new(Protocol::Anthropic).await;
    write(
        &world,
        ".claude/commands/review.md",
        "---\ndescription: Review a file\nargument-hint: <file>\n---\nReview $1 carefully. All: $ARGUMENTS\n",
    );
    std::fs::create_dir_all(world.path("data/commands")).unwrap();
    std::fs::write(world.path("data/commands/hello.md"), "Say hello.\n").unwrap();
    let mut client = world.client().await;
    let id = session(&mut client, &world).await;
    let list = client.call("commands.list", json!({"id": id})).await;
    assert_eq!(list[1]["name"], "review");
    assert_eq!(list[1]["description"], "Review a file");
    assert_eq!(list[1]["argumentHint"], "<file>");
    assert_eq!(list[0]["name"], "hello");
    world.server.push(reply(vec![text("reviewed")]));
    client
        .call(
            "session.send",
            json!({"id": id, "text": "/review src/a.rs now"}),
        )
        .await;
    client.idle().await;
    let body = world.server.bodies()[0].to_string();
    assert!(body.contains("Review src/a.rs carefully. All: src/a.rs now"));
    assert!(body.contains("<command>/review src/a.rs now</command>"));
    // Something that only looks like a command goes as it is.
    world.server.push(reply(vec![text("ok")]));
    client
        .call(
            "session.send",
            json!({"id": id, "text": "/etc/hosts is a file"}),
        )
        .await;
    client.idle().await;
    assert!(
        world.server.bodies()[1]
            .to_string()
            .contains("/etc/hosts is a file")
    );
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@t.test"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(status.status.success(), "git {args:?}: {status:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_branch_of_the_folder_is_reported() {
    let world = World::new(Protocol::Anthropic).await;
    let project = world.path("project");
    let mut client = world.client().await;
    let id = session(&mut client, &world).await;
    assert_eq!(
        client.call("git.branch", json!({"id": id})).await,
        json!(null)
    );
    git(&project, &["init", "-q", "-b", "main"]);
    write(&world, "kept.txt", "one\n");
    git(&project, &["add", "."]);
    git(&project, &["commit", "-q", "-m", "start"]);
    assert_eq!(client.call("git.branch", json!({"id": id})).await, "main");
}

async fn terminal_output(client: &mut Client, so_far: &mut String, wanted: &str) {
    while !so_far.contains(wanted) {
        let event = client.wait(|e| e["event"] == "terminal").await;
        let bytes = decode_base64(event["data"].as_str().unwrap()).unwrap();
        so_far.push_str(&String::from_utf8_lossy(&bytes));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_terminal_runs_a_shell_and_survives_reconnecting() {
    let mut world = World::new(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let id = session(&mut client, &world).await;
    let term = client
        .call("terminal.open", json!({"id": id, "cols": 100, "rows": 30}))
        .await["term"]
        .clone();
    let mut output = String::new();
    client
        .call("terminal.write", json!({"term": term, "data": "echo sum-$((20+22)); tty; stty size; echo $$ > shell.pid\n"}))
        .await;
    terminal_output(&mut client, &mut output, "30 100").await;
    assert!(
        output.contains("sum-42") && output.contains("/dev/tty"),
        "{output}"
    );
    client
        .call(
            "terminal.resize",
            json!({"term": term, "cols": 77, "rows": 20}),
        )
        .await;
    client
        .call(
            "terminal.write",
            json!({"term": term, "data": "stty size\n"}),
        )
        .await;
    terminal_output(&mut client, &mut output, "20 77").await;
    drop(client);

    // A new interface finds the terminal and what it showed.
    let mut again = world.client().await;
    again.call("session.open", json!({"id": id})).await;
    let list = again.call("terminal.list", json!({"id": id})).await;
    assert_eq!(list[0]["term"], term);
    let shown = decode_base64(list[0]["data"].as_str().unwrap()).unwrap();
    assert!(String::from_utf8_lossy(&shown).contains("sum-42"));

    let pid: i32 = std::fs::read_to_string(world.path("project/shell.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    world.stop().await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_ne!(unsafe { libc::kill(pid, 0) }, 0, "the shell outlived irisd");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_to_the_model_is_not_needed_for_tools_to_keep_working() {
    // A guard that the new attach path leaves the ordinary loop alone.
    let world = World::new(Protocol::Anthropic).await;
    write(&world, "a.txt", "alpha");
    world
        .server
        .push(reply(vec![call("read_file", json!({"path": "a.txt"}))]));
    world.server.push(reply(vec![text("read it")]));
    let mut client = world.client().await;
    let id = session(&mut client, &world).await;
    client
        .call("session.send", json!({"id": id, "text": "read a.txt"}))
        .await;
    client.idle().await;
    assert!(world.server.bodies()[1].to_string().contains("alpha"));
    assert_eq!(world.server.violations(), Vec::<String>::new());
}
