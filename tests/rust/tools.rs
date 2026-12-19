//! Files and commands.

use std::sync::Arc;
use std::time::{Duration, Instant};

use iris::control::Control;
use iris::message::{Protocol, ToolCall};
use iris::tools::{self, CallContext, ToolOutput, Toolbox};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

struct Fixture {
    temp: tempfile::TempDir,
    context: CallContext,
}

fn fixture() -> Fixture {
    let temp = tempfile::tempdir().unwrap();
    let outputs = temp.path().join("outputs");
    std::fs::create_dir_all(&outputs).unwrap();
    let toolbox = Arc::new(Toolbox::new(
        temp.path().to_path_buf(),
        outputs,
        1_000,
        // Cargo sets this variable for tests; commands must not see it.
        vec!["CARGO_PKG_NAME".into()],
        crate::support::harness::provider(Protocol::Anthropic, "http://127.0.0.1:9"),
    ));
    let (events, _) = tokio::sync::mpsc::unbounded_channel();
    let control = Control::default();
    Fixture {
        temp,
        context: CallContext {
            toolbox,
            control,
            stop: CancellationToken::new(),
            events,
        },
    }
}

impl Fixture {
    async fn call(&self, name: &str, arguments: Value) -> ToolOutput {
        let call = ToolCall {
            id: "1".into(),
            name: name.into(),
            arguments: arguments.to_string(),
        };
        tools::run(&call, &self.context).await
    }

    async fn shell(&self, command: &str) -> ToolOutput {
        self.call("exec_command", json!({"command": command})).await
    }

    fn write(&self, name: &str, content: &str) {
        std::fs::write(self.temp.path().join(name), content).unwrap();
    }

    /// The process id a command writes. On a busy machine the shell can
    /// start well after the wait for it has run out.
    async fn pid(&self, name: &str) -> i32 {
        let began = Instant::now();
        loop {
            let text = std::fs::read_to_string(self.temp.path().join(name)).unwrap_or_default();
            if text.ends_with('\n')
                && let Ok(pid) = text.trim().parse()
            {
                return pid;
            }
            assert!(
                began.elapsed() < Duration::from_secs(20),
                "{name} was never written"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.temp.path().join(name)).unwrap()
    }
}

#[tokio::test]
async fn reading_files() {
    let f = fixture();
    f.write(
        "lines.txt",
        &(1..=5000)
            .map(|n| format!("line {n}\n"))
            .collect::<String>(),
    );
    let out = f.call("read_file", json!({"path": "lines.txt"})).await;
    assert!(out.output.contains("     1\tline 1\n"));
    assert!(out.output.contains("continue with offset="));
    let out = f
        .call(
            "read_file",
            json!({"path": "lines.txt", "offset": 4999, "limit": 10}),
        )
        .await;
    assert!(out.output.contains("line 5000") && !out.output.contains("continue"));
    std::fs::write(f.temp.path().join("bin"), [0u8, 1, 2]).unwrap();
    for (path, reason) in [
        ("bin", "binary"),
        (".", "directory"),
        ("absent", "No such file"),
    ] {
        let out = f.call("read_file", json!({"path": path})).await;
        assert!(out.is_error && out.output.contains(reason), "{out:?}");
    }
}

#[tokio::test]
async fn a_change_by_the_user_is_never_silently_overwritten() {
    let f = fixture();
    f.write("file", "one\ntwo\n");
    let write = json!({"path": "file", "content": "mine\n"});
    let out = f.call("write_file", write.clone()).await;
    assert!(out.is_error && out.output.contains("read all of it first"));

    f.call("read_file", json!({"path": "file", "limit": 1}))
        .await;
    assert!(
        f.call("write_file", write.clone()).await.is_error,
        "a partial read"
    );

    f.call("read_file", json!({"path": "file"})).await;
    f.write("file", "one\ntwo\nthe user's line\n");
    let out = f.call("write_file", write.clone()).await;
    assert!(out.is_error && out.output.contains("changed after you read it"));

    // An exact edit keeps the user's line, says so, and still blocks a rewrite.
    let out = f
        .call(
            "edit_file",
            json!({"path": "file", "old_string": "two", "new_string": "2"}),
        )
        .await;
    assert!(!out.is_error && out.output.contains("other changes"));
    assert_eq!(f.read("file"), "one\n2\nthe user's line\n");
    assert!(f.call("write_file", write.clone()).await.is_error);

    f.call("read_file", json!({"path": "file"})).await;
    assert!(!f.call("write_file", write).await.is_error);
    assert_eq!(f.read("file"), "mine\n");
    let out = f
        .call(
            "write_file",
            json!({"path": "new/deep/file", "content": "x"}),
        )
        .await;
    assert!(!out.is_error);
}

#[tokio::test]
async fn failed_edits_say_why() {
    let f = fixture();
    f.write("file", "a\n    indented\nsame\nsame\n");
    for (old, reason) in [
        ("missing", "was not found"),
        ("a\n  indented", "different whitespace"),
        ("same", "appears 2 times"),
        ("", "is empty"),
    ] {
        let out = f
            .call(
                "edit_file",
                json!({"path": "file", "old_string": old, "new_string": "z"}),
            )
            .await;
        assert!(out.is_error && out.output.contains(reason), "{out:?}");
    }
    let out = f
        .call(
            "edit_file",
            json!({"path": "file", "old_string": "same", "new_string": "z", "replace_all": true}),
        )
        .await;
    assert!(out.output.contains("2 replacements"));
    assert_eq!(f.read("file"), "a\n    indented\nz\nz\n");
}

#[tokio::test]
async fn invalid_parameters_fail_before_any_effect() {
    let f = fixture();
    for invalid in [
        json!({"kind":"service","check_in_ms":1000}),
        json!({"kind":"server"}),
        json!({"interactive":"false"}),
        json!({"wait_ms":120001}),
        json!({"wait_ms":0,"yield_time_ms":500}),
        json!({"wake_on":["ok",5]}),
        json!({"backgound":true}),
    ] {
        let mut args = invalid;
        args["command"] = json!("touch unintended");
        let result = f.call("exec_command", args).await;
        assert!(result.is_error, "{result:?}");
    }
    assert!(!f.temp.path().join("unintended").exists());
    assert!(f.context.toolbox.processes.get(1).is_none());
    for plan in [
        json!([{"step":"A","status":"in_progress"},{"step":"B","status":"in_progress"}]),
        json!([{"step":"A","status":"completed","other":true}]),
    ] {
        assert!(f.call("update_plan", json!({"plan":plan})).await.is_error);
    }
}

#[tokio::test]
async fn explicit_file_intent_and_match_counts_are_preconditions() {
    let f = fixture();
    let write = |mode: &str| json!({"path":"example","content":"one one","mode":mode});
    assert!(f.call("write_file", write("replace")).await.is_error);
    assert!(!f.call("write_file", write("create")).await.is_error);
    assert!(f.call("write_file", write("create")).await.is_error);
    let edit = |n| json!({"path":"example","old_string":"one","new_string":"two","replace_all":true,"expected_matches":n});
    assert!(f.call("edit_file", edit(3)).await.is_error);
    assert_eq!(f.read("example"), "one one");
    assert!(!f.call("edit_file", edit(2)).await.is_error);
    assert_eq!(f.read("example"), "two two");
    assert!(!f.call("write_file", write("replace")).await.is_error);
}

#[tokio::test]
async fn explicit_job_settings_survive_legacy_flags_and_filtering() {
    let f = fixture();
    let job = f
        .call(
            "exec_command",
            json!({"command":"exec cat","background":true,
        "wait_ms":0,"kind":"job","check_in_ms":0,"interactive":true,"wake_on":["A|B"]}),
        )
        .await;
    for field in [
        "wait_ms=0",
        "job",
        "interactive=true",
        "check_in_ms=0",
        "A|B",
    ] {
        assert!(job.output.contains(field), "{job:?}");
    }
    assert!(
        f.context.toolbox.tasks.waiting(),
        "no reminders must not detach an awaited job"
    );
    let list = f
        .call("list_tasks", json!({"id":1,"state":"running"}))
        .await;
    assert!(list.output.contains("check_in_ms=0"));
    assert!(
        !f.call("list_tasks", json!({"state":"failed"}))
            .await
            .output
            .contains("command 1:")
    );
    let done = f
        .call(
            "write_stdin",
            json!({"session_id":1,"chars":"hi","close_input":true}),
        )
        .await;
    assert!(
        done.output.contains("Exit code: 0") && done.output.contains("hi"),
        "{done:?}"
    );
}

#[tokio::test]
async fn command_results() {
    let f = fixture();
    assert!(!f.shell("true").await.is_error);
    assert!(f.shell("exit 3").await.is_error);
    assert!(
        !f.shell("echo x | grep y").await.is_error,
        "no match is an answer"
    );
    assert!(f.shell("grep x /nonexistent-file").await.is_error);
    let out = f.shell("echo out; echo err >&2; echo again").await;
    assert!(out.output.contains("out\nerr\nagain"), "{out:?}");
    let out = f
        .shell("echo \"[$CARGO_PKG_NAME][$PAGER][$NO_COLOR][$TERM]\"")
        .await;
    assert!(out.output.contains("[][cat][1][dumb]"), "{out:?}");
    f.write("sub-file", "");
    let out = f
        .call(
            "exec_command",
            json!({"command": "pwd", "workdir": "sub-file"}),
        )
        .await;
    assert!(out.is_error && out.output.contains("not a directory"));
}

#[tokio::test]
async fn long_output_is_cut_for_the_model_and_whole_on_disk() {
    let f = fixture();
    let out = f.shell("seq 1 20000").await;
    assert!(out.output.chars().count() < 1_500);
    assert!(out.output.contains("characters omitted") && out.output.contains("20000"));
    let path = out
        .output
        .split("[full output: ")
        .nth(1)
        .and_then(|rest| rest.split(']').next())
        .expect("the path of the full output");
    assert_eq!(
        std::fs::read_to_string(path).unwrap().lines().count(),
        20000
    );
}

#[tokio::test]
async fn ctrl_c_is_data_for_write_command_but_an_interrupt_for_write_stdin() {
    let f = fixture();
    for _ in 0..2 {
        f.call(
            "exec_command",
            json!({"command": "exec cat", "interactive": true, "wait_ms": 250}),
        )
        .await;
    }
    let echoed = f
        .call(
            "write_command",
            json!({"id": 1, "input": "\u{3}", "close_input": true, "wait_ms": 5000}),
        )
        .await;
    assert!(echoed.output.contains('\u{3}'), "{}", echoed.output);
    let interrupted = f
        .call(
            "write_stdin",
            json!({"session_id": 2, "chars": "\u{3}", "yield_time_ms": 5000}),
        )
        .await;
    assert!(!interrupted.output.contains('\u{3}'));
    assert_eq!(
        f.context.toolbox.processes.get(2).unwrap().exit(),
        Some(None)
    );
}

#[tokio::test]
async fn long_commands_can_be_read_fed_and_stopped() {
    let f = fixture();
    let out = f
        .call(
            "exec_command",
            // The command blocks on input; the wait only has to outlast a
            // slow start.
            json!({"command": "echo ready; read name; echo \"hello $name\"", "wait_ms": 3000, "interactive": true}),
        )
        .await;
    assert!(out.output.contains("in the background with id 1") && out.output.contains("ready"));
    let out = f
        .call(
            "write_command",
            json!({"id": 1, "input": "iris\n", "wait_ms": 5000}),
        )
        .await;
    assert!(out.output.contains("hello iris") && out.output.contains("Exit code: 0"));
    assert!(!out.output.contains("ready"), "output is reported once");

    f.call(
        "exec_command",
        json!({"command": "cat", "wait_ms": 250, "interactive": true}),
    )
    .await;
    let out = f
        .call(
            "write_command",
            json!({"id": 2, "input": "last\n", "close_input": true}),
        )
        .await;
    assert!(out.output.contains("last") && out.output.contains("Exit code: 0"));

    let out = f.call("stop_command", json!({"id": 99})).await;
    assert!(out.is_error);
}

#[tokio::test]
async fn a_command_that_asks_for_input_does_not_hang() {
    let f = fixture();
    let began = Instant::now();
    let out = f
        .call(
            "exec_command",
            json!({"command": "echo asking; read name || echo nobody; cat", "wait_ms": 60000}),
        )
        .await;
    assert!(began.elapsed() < Duration::from_secs(5));
    assert!(out.output.contains("nobody") && out.output.contains("Exit code: 0"));
    // Typing into a command that took no input says what to do.
    f.call(
        "exec_command",
        json!({"command": "sleep 30", "wait_ms": 250}),
    )
    .await;
    let out = f
        .call("write_command", json!({"id": 2, "input": "y\n"}))
        .await;
    assert!(
        out.is_error && out.output.contains("input is closed"),
        "{}",
        out.output
    );
}

fn alive(pid: i32) -> bool {
    unsafe { libc::kill(pid, 0) == 0 }
}

#[tokio::test]
async fn stopping_a_command_ends_what_it_started() {
    let f = fixture();
    f.call(
        "exec_command",
        json!({"command": "sleep 60 & echo $! > child.pid; wait", "wait_ms": 500}),
    )
    .await;
    let child = f.pid("child.pid").await;
    assert!(alive(child));
    let out = f.call("stop_command", json!({"id": 1})).await;
    assert!(out.output.starts_with("Stopped."));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!alive(child), "a grandchild survived");

    // A command that ignores SIGTERM is killed.
    f.call(
        "exec_command",
        json!({"command": "trap '' TERM; echo $$ > stubborn.pid; sleep 60", "wait_ms": 500}),
    )
    .await;
    f.pid("stubborn.pid").await;
    let began = Instant::now();
    f.call("stop_command", json!({"id": 2})).await;
    assert!(began.elapsed() < Duration::from_secs(3));
    assert!(f.context.toolbox.processes.running().is_empty());
}

#[tokio::test]
async fn dropping_the_toolbox_leaves_nothing_running() {
    let f = fixture();
    f.call(
        "exec_command",
        json!({"command": "echo $$ > leader.pid; sleep 60", "wait_ms": 500}),
    )
    .await;
    let pid = f.pid("leader.pid").await;
    f.context.toolbox.processes.kill_all();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!alive(pid));
}

#[tokio::test]
async fn a_command_that_leaves_a_child_behind_still_returns() {
    let f = fixture();
    let began = Instant::now();
    let out = f.shell("sleep 20 & echo done").await;
    assert!(began.elapsed() < Duration::from_secs(5));
    assert!(out.output.contains("done") && out.output.contains("Exit code: 0"));
    f.context.toolbox.processes.kill_all();
}

#[tokio::test]
async fn kill_all_reaches_children_of_a_command_that_already_exited() {
    let f = fixture();
    let out = f
        .shell("sleep 30 >/dev/null 2>&1 & echo $! > orphan.pid")
        .await;
    assert!(out.output.contains("Exit code: 0"));
    let orphan = f.pid("orphan.pid").await;
    assert!(alive(orphan));
    f.context.toolbox.processes.kill_all();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!alive(orphan), "it outlived Iris");
}

#[tokio::test]
async fn characters_split_between_reads_stay_whole() {
    let mut f = fixture();
    let (events, mut received) = tokio::sync::mpsc::unbounded_channel();
    f.context.events = events;
    // The three bytes of one character, written in two pieces around the
    // point where the first report is made.
    let first = f
        .call(
            "exec_command",
            json!({"command": "printf 'a\\344\\270'; sleep 0.8; printf '\\255b'", "wait_ms": 300}),
        )
        .await;
    let second = f
        .call("write_command", json!({"id": 1, "wait_ms": 5000}))
        .await;
    let reported = format!("{}{}", first.output, second.output);
    assert!(!reported.contains('\u{fffd}'), "{reported:?}");
    assert!(second.output.contains("中b"), "{second:?}");
    let mut live = String::new();
    while let Ok(event) = received.try_recv() {
        if let iris::event::Event::CommandOutput { chunk, .. } = event {
            live.push_str(&chunk);
        }
    }
    assert_eq!(live, "a中b");
}

#[tokio::test]
async fn tool_images_bound_pixels_and_bytes_before_entering_history() {
    let f = fixture();
    // A small file can still have a high vision-token cost.
    image::RgbImage::new(1400, 1400)
        .save(f.temp.path().join("square.png"))
        .unwrap();
    let square = f.call("view_image", json!({"path": "square.png"})).await;
    assert!(!square.is_error, "{}", square.output);
    let bytes = iris::util::decode_base64_strict(&square.images[0].data).unwrap();
    let decoded = image::load_from_memory(&bytes).unwrap();
    assert_eq!(square.images[0].media_type, "image/png");
    assert_eq!(decoded.width(), decoded.height());
    assert!(decoded.width() >= 1200 && decoded.width() * decoded.height() <= 1_500_000);
    assert!(square.output.contains("resized from 1400×1400"));

    // Conversely, a noisy image fits the pixel budget but not the byte budget.
    let path = f.temp.path().join("noise.png");
    let mut state = 1u32;
    image::RgbImage::from_fn(640, 480, |_, _| {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        let [r, g, b, _] = state.to_be_bytes();
        image::Rgb([r, g, b])
    })
    .save(&path)
    .unwrap();
    let original = std::fs::read(&path).unwrap();
    assert!(original.len() > 768 * 1024);
    let noise = f.call("read_file", json!({"path": "noise.png"})).await;
    assert!(!noise.is_error, "{}", noise.output);
    assert!(noise.images[0].data.len() <= 1024 * 1024);
    assert_eq!(noise.images[0].media_type, "image/jpeg");
    assert!(noise.output.contains("640×480"));
    assert_eq!(std::fs::read(path).unwrap(), original);
}

#[tokio::test]
async fn large_opaque_tool_pngs_get_a_smaller_copy_without_resizing() {
    let f = fixture();
    let path = f.temp.path().join("plot.png");
    let mut state = 1u32;
    let mut image = image::RgbaImage::from_fn(400, 320, |_, _| {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        let [r, g, b, _] = state.to_be_bytes();
        image::Rgba([r / 8, g / 8, b / 8, 255])
    });
    image.save(&path).unwrap();
    let original = std::fs::read(&path).unwrap();
    assert!((128 * 1024..768 * 1024).contains(&original.len()));
    let result = f.call("view_image", json!({"path": "plot.png"})).await;
    let copy = &result.images[0];
    assert_eq!(copy.media_type, "image/jpeg");
    let bytes = iris::util::decode_base64_strict(&copy.data).unwrap();
    assert!(bytes.len() <= original.len() * 3 / 4);
    let decoded = image::load_from_memory(&bytes).unwrap();
    assert_eq!((decoded.width(), decoded.height()), image.dimensions());
    assert_eq!(std::fs::read(&path).unwrap(), original);

    image.get_pixel_mut(0, 0)[3] = 0;
    image.save(&path).unwrap();
    let result = f.call("view_image", json!({"path": "plot.png"})).await;
    assert_eq!(result.images[0].media_type, "image/png");
    assert_eq!(
        iris::util::decode_base64_strict(&result.images[0].data).unwrap(),
        std::fs::read(&path).unwrap()
    );
}

#[tokio::test]
async fn read_file_and_view_image_load_single_and_multiple_images() {
    let f = fixture();
    // Write real valid PNG (12x8) and real valid GIF (4x3), plus a truncated fake PNG and a binary file.
    image::RgbImage::from_pixel(12, 8, image::Rgb([10, 80, 160]))
        .save(f.temp.path().join("plot.png"))
        .unwrap();
    image::RgbaImage::from_pixel(4, 3, image::Rgba([200, 50, 20, 255]))
        .save(f.temp.path().join("anim.gif"))
        .unwrap();
    let mut bad_png = Vec::from(&b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR"[..]);
    bad_png.extend_from_slice(&12u32.to_be_bytes());
    bad_png.extend_from_slice(&8u32.to_be_bytes());
    bad_png.extend_from_slice(&[8, 6, 0, 0, 0]);
    std::fs::write(f.temp.path().join("broken.png"), &bad_png).unwrap();
    std::fs::write(f.temp.path().join("raw.bin"), b"\x00\x01\x02\x03").unwrap();

    // read_file auto-detects valid raster images and returns them visually with dimensions.
    let single = f.call("read_file", json!({"path": "plot.png"})).await;
    assert!(!single.is_error, "{}", single.output);
    assert_eq!(single.images.len(), 1);
    assert_eq!(single.images[0].media_type, "image/png");
    assert_eq!(single.images[0].label.as_deref(), Some("plot.png"));
    assert_eq!(
        single.images[0].data,
        iris::util::base64(&std::fs::read(f.temp.path().join("plot.png")).unwrap())
    );
    assert!(single.output.contains("12×8"), "{}", single.output);

    // Truncated/corrupt image headers must be rejected instead of poisoning conversation history.
    let broken = f.call("read_file", json!({"path": "broken.png"})).await;
    assert!(
        broken.is_error,
        "truncated PNG must fail: {}",
        broken.output
    );
    assert!(broken.images.is_empty());

    // Non-image binaries are still rejected by read_file.
    let bin = f.call("read_file", json!({"path": "raw.bin"})).await;
    assert!(bin.is_error && bin.output.contains("binary"));

    // view_image loads multiple images in one call, deduplicates identical paths, and normalizes GIF -> PNG.
    let multi = f
        .call(
            "view_image",
            json!({"paths": ["plot.png", "plot.png", "anim.gif"]}),
        )
        .await;
    assert!(!multi.is_error, "{}", multi.output);
    assert_eq!(multi.images.len(), 2);
    assert_eq!(multi.images[0].media_type, "image/png");
    assert_eq!(multi.images[1].media_type, "image/png");
    assert_eq!(multi.images[1].label.as_deref(), Some("anim.gif"));
    assert!(
        multi.output.contains("4×3") && multi.output.contains("first frame from GIF"),
        "{}",
        multi.output
    );

    // Enforces per-call image limit on distinct paths.
    let nine: Vec<String> = (0..9).map(|i| format!("img{i}.png")).collect();
    let too_many = f.call("view_image", json!({"paths": nine})).await;
    assert!(too_many.is_error && too_many.output.contains("at most 8"));

    // Oversized images auto-scale cleanly to <= 1568px while preserving original dimensions in text.
    let big = image::RgbImage::from_pixel(2400, 1200, image::Rgb([40, 120, 200]));
    big.save(f.temp.path().join("wide4k.png")).unwrap();
    let single_big = f.call("read_file", json!({"path": "wide4k.png"})).await;
    assert!(!single_big.is_error, "{}", single_big.output);
    assert!(
        single_big
            .output
            .contains("1568×784, resized from 2400×1200"),
        "{}",
        single_big.output
    );
    let multi_big = f
        .call("view_image", json!({"paths": ["wide4k.png", "plot.png"]}))
        .await;
    assert!(!multi_big.is_error, "{}", multi_big.output);
    assert!(
        multi_big
            .output
            .contains("1568×784, resized from 2400×1200"),
        "{}",
        multi_big.output
    );

    let (mut provider, key) = f.context.toolbox.model();
    provider.model = "text-only".into();
    provider.models = vec![iris::config::Model {
        id: "text-only".into(),
        images: false,
        ..Default::default()
    }];
    f.context.toolbox.set_model(provider, key);
    let refused = f.call("view_image", json!({"path": "plot.png"})).await;
    assert!(refused.is_error && refused.output.contains("does not support images"));
}
