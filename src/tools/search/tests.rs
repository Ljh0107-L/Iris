use super::*;
use serde_json::json;
use std::fs;
use tempfile::TempDir;

fn dir_with(files: &[(&str, &str)]) -> TempDir {
    let dir = TempDir::new().unwrap();
    for (relative, contents) in files {
        let path = dir.path().join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }
    dir
}

async fn find(dir: &TempDir, contents: bool, args: Value) -> String {
    search(
        args,
        dir.path().to_owned(),
        contents,
        100_000,
        CancellationToken::new(),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn grep_finds_literal_and_regex_with_line_numbers() {
    let dir = dir_with(&[
        ("src/a.rs", "fn alpha() {\n    let marker = 1;\n}\n"),
        ("src/b.rs", "fn beta() {\n    // marker here\n}\n"),
        ("notes.txt", "nothing relevant\n"),
    ]);
    let hits = find(&dir, true, json!({"pattern":"marker"})).await;
    assert_eq!(
        hits,
        "src/a.rs:2:    let marker = 1;\nsrc/b.rs:2:    // marker here"
    );
    let regex = find(
        &dir,
        true,
        json!({"pattern":"fn (alpha|beta)", "path":"src"}),
    )
    .await;
    assert_eq!(regex, "src/a.rs:1:fn alpha() {\nsrc/b.rs:1:fn beta() {");
}

#[tokio::test]
async fn grep_case_insensitive_and_glob_filter() {
    let dir = dir_with(&[("src/a:b.rs", "Marker:x\r\n"), ("b.txt", "MARKER\n")]);
    for glob in ["*.rs", "src/*", "**/*.rs"] {
        let result = find(
            &dir,
            true,
            json!({"pattern":"marker","ignore_case":true,"glob":glob}),
        )
        .await;
        assert_eq!(result, "src/a:b.rs:1:Marker:x");
    }
    assert!(
        find(&dir, true, json!({"pattern":"marker"}))
            .await
            .starts_with("No matches")
    );
}

#[tokio::test]
async fn invalid_patterns_and_missing_directories_are_errors() {
    let dir = dir_with(&[("a", "x")]);
    for (contents, args, expected) in [
        (true, json!({"pattern":"("}), "regex"),
        (false, json!({"pattern":"["}), "invalid glob"),
        (
            true,
            json!({"pattern":"x","path":"absent"}),
            "not a directory",
        ),
    ] {
        let err = search(
            args,
            dir.path().to_owned(),
            contents,
            1000,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert!(err.contains(expected), "{err}");
    }
}

#[tokio::test]
async fn grep_skips_hidden_and_dependency_dirs() {
    let dir = dir_with(&[
        (".git/config", ""),
        (".gitignore", "cache/\n*.generated.rs\n"),
        ("cache/file.rs", "marker"),
        ("src/x.generated.rs", "marker"),
        (".hidden/x.rs", "marker"),
        ("node_modules/dep/x.rs", "marker"),
        ("src/target/x.rs", "marker"),
        ("src/x.rs", "marker"),
    ]);
    for hidden in [false, true] {
        let grep = find(
            &dir,
            true,
            json!({"pattern":"marker","glob":"*.rs","hidden":hidden}),
        )
        .await;
        let glob = find(&dir, false, json!({"pattern":"*.rs","hidden":hidden})).await;
        if hidden {
            assert_eq!(grep, ".hidden/x.rs:1:marker\nsrc/x.rs:1:marker");
            assert_eq!(glob, ".hidden/x.rs\nsrc/x.rs");
        } else {
            assert_eq!(grep, "src/x.rs:1:marker");
            assert_eq!(glob, "src/x.rs");
        }
    }
}

#[tokio::test]
async fn glob_matches_recursive_and_basename_patterns() {
    let dir = dir_with(&[
        ("src/main.rs", ""),
        ("src/deep/lib.rs", ""),
        ("Cargo.toml", ""),
        ("README.md", ""),
    ]);
    for pattern in ["**/*.rs", "*.rs", "src/**/*.{rs,ts}"] {
        assert_eq!(
            find(&dir, false, json!({"pattern":pattern})).await,
            "src/deep/lib.rs\nsrc/main.rs"
        );
    }
    assert_eq!(
        find(&dir, false, json!({"pattern":"*.toml"})).await,
        "Cargo.toml"
    );
    assert!(
        find(&dir, false, json!({"pattern":"**/*.py"}))
            .await
            .starts_with("No files match")
    );
}

#[tokio::test]
async fn results_are_capped() {
    let dir = dir_with(&[("a.txt", ""), ("b.rs", ""), ("c.rs", "")]);
    let files = find(&dir, false, json!({"pattern":"*.rs","max_results":0})).await;
    assert!(
        files.starts_with("b.rs\n[limit: 1 files reached"),
        "{files}"
    );
    fs::write(dir.path().join("a.txt"), "marker\n".repeat(100_000)).unwrap();
    let hits = find(&dir, true, json!({"pattern":"marker","max_results":5})).await;
    assert_eq!(hits.matches(":marker").count(), 5);
    assert!(hits.contains("5 matches reached"));
}

#[tokio::test]
async fn grep_skips_binary_and_oversize_files_and_caps_long_lines() {
    let dir = dir_with(&[("data.bin", "\0marker"), ("normal", "marker")]);
    fs::write(dir.path().join("large"), "marker".repeat(400_000)).unwrap();
    fs::write(
        dir.path().join("text"),
        format!("marker{}", "字".repeat(700)),
    )
    .unwrap();
    let hits = find(&dir, true, json!({"pattern":"marker"})).await;
    assert_eq!(
        hits,
        format!("normal:1:marker\ntext:1:marker{}…", "字".repeat(494))
    );
}

#[tokio::test]
async fn stop_releases_the_turn_even_while_search_io_is_blocked() {
    let stop = CancellationToken::new();
    let (started, ready) = tokio::sync::oneshot::channel();
    let (release, blocked) = std::sync::mpsc::channel();
    let search = bounded(&stop, TIMEOUT, |worker| async move {
        tokio::task::spawn_blocking(move || {
            started.send(worker).unwrap();
            let _ = blocked.recv_timeout(Duration::from_secs(5));
            Ok("late result".to_owned())
        })
        .await
        .unwrap()
    });
    let (output, worker) = tokio::join!(search, async {
        let worker = ready.await.unwrap();
        stop.cancel();
        worker
    });
    assert!(worker.is_cancelled());
    release.send(()).unwrap();
    assert_eq!(output, ToolOutput::error(INTERRUPTED));
}

#[tokio::test]
async fn timeout_or_stop_kills_the_running_search_process() {
    for interrupt in [true, false] {
        let dir = TempDir::new().unwrap();
        let pid_file = dir.path().join("pid");
        let mut cmd = Command::new("/bin/sh");
        cmd.current_dir(dir.path())
            .args(["-c", "echo $$ > pid; exec sleep 30"]);
        let query = Query {
            cwd: dir.path().into(),
            root: dir.path().into(),
            hidden: false,
            glob: None,
            limit: 10,
        };
        let stop = CancellationToken::new();
        let duration = if interrupt {
            TIMEOUT
        } else {
            Duration::from_secs(1)
        };
        let search = bounded(&stop, duration, |_| async {
            grep(cmd, &query).await.map(|lines| lines.join("\n"))
        });
        let (result, pid) = tokio::join!(search, async {
            let pid = tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    if let Ok(s) = fs::read_to_string(&pid_file)
                        && let Ok(pid) = s.trim().parse::<i32>()
                    {
                        break pid;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            if interrupt {
                stop.cancel();
            }
            pid
        });
        assert!(result.is_error);
        assert!(result.output.contains(if interrupt {
            "Interrupted"
        } else {
            "timed out"
        }));
        tokio::time::timeout(Duration::from_secs(3), async {
            // Signal 0 only tests for existence (including a zombie).
            while unsafe { libc::kill(pid, 0) } == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("search subprocess was not reaped");
    }
}
