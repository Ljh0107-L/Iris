//! The real `iris` program against the fake provider: a coding task, a
//! restart, where data goes, and the keys in a real terminal.

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::support::script::{Point, call, reply, text, thinking};
use crate::support::server::FakeServer;
use crate::support::{private_copy, test_home};
use iris::message::Protocol;
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};

struct World {
    server: FakeServer,
    temp: tempfile::TempDir,
    program: PathBuf,
}

impl World {
    async fn new(protocol: Protocol) -> World {
        let server = FakeServer::start(protocol).await;
        let temp = test_home(protocol, &server.url, "", "");
        let program = private_copy(Path::new(env!("CARGO_BIN_EXE_iris")), temp.path());
        World {
            server,
            temp,
            program,
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.temp.path().join(name)
    }

    /// A clean environment: a throwaway HOME, and data in IRIS_HOME.
    fn environment(&self) -> Vec<(&'static str, String)> {
        vec![
            ("HOME", self.path("user-home").display().to_string()),
            ("IRIS_HOME", self.path("data").display().to_string()),
            ("SHELL", "/bin/sh".into()),
            ("PATH", "/usr/bin:/bin".into()),
        ]
    }

    fn spawn(&self, arguments: &[&str]) -> Cli {
        let mut child = Command::new(&self.program)
            .args(arguments)
            .current_dir(self.path("project"))
            .env_clear()
            .envs(self.environment())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        Cli {
            child,
            stdin,
            lines,
            output: String::new(),
        }
    }
}

struct Cli {
    child: Child,
    stdin: ChildStdin,
    lines: tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    output: String,
}

impl Cli {
    async fn send(&mut self, line: &str) {
        self.stdin
            .write_all(format!("{line}\n").as_bytes())
            .await
            .unwrap();
    }

    /// Reads until a line containing `wanted`.
    async fn expect(&mut self, wanted: &str) {
        loop {
            let line = tokio::time::timeout(Duration::from_secs(15), self.lines.next_line()).await;
            let line = match line {
                Ok(Ok(Some(line))) => line,
                other => {
                    let why = self.autopsy().await;
                    panic!("no `{wanted}` ({other:?}); {why}\n{}", self.output)
                }
            };
            self.output.push_str(&line);
            self.output.push('\n');
            if line.contains(wanted) {
                return;
            }
        }
    }

    /// How the program ended and what it said on stderr.
    async fn autopsy(&mut self) -> String {
        let status = tokio::time::timeout(Duration::from_secs(2), self.child.wait()).await;
        let mut errors = String::new();
        if let Some(mut stderr) = self.child.stderr.take() {
            let reading = tokio::io::AsyncReadExt::read_to_string(&mut stderr, &mut errors);
            let _ = tokio::time::timeout(Duration::from_secs(2), reading).await;
        }
        format!("status {status:?}, stderr: {errors}")
    }

    async fn quit(mut self) -> String {
        // EOF waits for background work; SIGTERM requests an immediate, orderly shutdown.
        let pid = self.child.id().unwrap() as libc::pid_t;
        assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
        let status = tokio::time::timeout(Duration::from_secs(10), self.child.wait())
            .await
            .expect("did not quit")
            .unwrap();
        assert!(status.success(), "{status}");
        self.output
    }
}

/// The process id a command writes to `path`. A wait that times out does not
/// mean the shell has got that far: on a busy machine it can start late.
async fn written_pid(path: &Path) -> i32 {
    let began = Instant::now();
    loop {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        if text.ends_with('\n')
            && let Ok(pid) = text.trim().parse()
        {
            return pid;
        }
        assert!(
            began.elapsed() < Duration::from_secs(20),
            "{} was never written",
            path.display()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Every file under `root`, relative to it.
fn files_under(root: &Path) -> BTreeSet<String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeSet<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                out.insert(path.strip_prefix(root).unwrap().display().to_string());
            }
        }
    }
    let mut out = BTreeSet::new();
    walk(root, root, &mut out);
    out
}

#[tokio::test(flavor = "multi_thread")]
async fn read_edit_test_restart_and_continue() {
    for protocol in Protocol::ALL {
        println!("{}", protocol.name());
        let world = World::new(protocol).await;
        let project = world.path("project");
        std::fs::write(project.join("calc.sh"), "echo $(( $1 - $2 ))\n").unwrap();
        std::fs::write(
            project.join("test.sh"),
            "[ \"$(sh calc.sh 2 3)\" = 5 ] && echo PASS || { echo FAIL; exit 1; }\n",
        )
        .unwrap();
        let server = &world.server;
        server.push(reply(vec![
            thinking("find the bug"),
            text("Reading the code."),
            call("read_file", json!({"path": "calc.sh"})),
        ]));
        server.push(reply(vec![call(
            "edit_file",
            json!({"path": "calc.sh", "old_string": "$1 - $2", "new_string": "$1 + $2"}),
        )]));
        server.push(reply(vec![call(
            "exec_command",
            json!({"command": "sh test.sh"}),
        )]));
        server.push(reply(vec![text("The tests pass now.")]));

        let mut cli = world.spawn(&[]);
        cli.send("fix the failing test").await;
        cli.expect("[idle]").await;
        let output = cli.quit().await;
        for expected in [
            "› fix the failing test",
            "Reading the code.",
            "● read_file calc.sh",
            "● exec_command sh test.sh",
            "PASS",
            "The tests pass now.",
        ] {
            assert!(output.contains(expected), "missing {expected}:\n{output}");
        }
        assert_eq!(
            std::fs::read_to_string(project.join("calc.sh")).unwrap(),
            "echo $(( $1 + $2 ))\n"
        );

        // A new process continues the same conversation.
        server.push(reply(vec![text("I changed minus to plus.")]));
        let mut cli = world.spawn(&["--resume", "last"]);
        cli.expect("resumed with").await;
        cli.send("what did you change?").await;
        cli.expect("[idle]").await;
        let output = cli.quit().await;
        assert!(output.contains("I changed minus to plus."));
        let body = server.bodies().pop().unwrap().to_string();
        for earlier in [
            "fix the failing test",
            "The tests pass now.",
            "PASS",
            "what did you change?",
        ] {
            assert!(body.contains(earlier), "the history lost {earlier}");
        }
        assert_eq!(server.violations(), Vec::<String>::new());
        assert_eq!(server.unused(), 0);

        // Data went to IRIS_HOME and nowhere else.
        assert_eq!(files_under(&world.path("user-home")), BTreeSet::new());
        assert!(!world.path("user-home/.iris").exists());
        assert_eq!(
            files_under(&project),
            BTreeSet::from(["calc.sh".to_string(), "test.sh".to_string()])
        );
        let data = files_under(&world.path("data"));
        for file in &data {
            assert!(
                file == "config.toml" || file == "usage.jsonl" || file.starts_with("sessions/"),
                "unexpected file: {file}"
            );
        }
        assert!(data.iter().any(|f| f.ends_with(".jsonl")));
        assert!(data.iter().any(|f| f.ends_with("outputs/command-1.log")));
        for dir in ["sessions", "workspaces", "run"] {
            assert!(world.path("data").join(dir).is_dir(), "{dir}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn no_folder_works_inside_the_data_directory() {
    let world = World::new(Protocol::Anthropic).await;
    world.server.push(reply(vec![call(
        "write_file",
        json!({"path": "note.txt", "content": "scratch"}),
    )]));
    world.server.push(reply(vec![text("saved")]));
    let mut cli = world.spawn(&["--no-folder"]);
    cli.send("make a note").await;
    cli.expect("[idle]").await;
    cli.quit().await;
    let files = files_under(&world.path("data/workspaces"));
    assert_eq!(files.len(), 1);
    assert!(
        files.iter().next().unwrap().ends_with("/note.txt"),
        "{files:?}"
    );
    assert_eq!(files_under(&world.path("project")), BTreeSet::new());
    assert_eq!(files_under(&world.path("user-home")), BTreeSet::new());
    assert_eq!(world.server.violations(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn quitting_leaves_no_command_running() {
    let world = World::new(Protocol::Anthropic).await;
    world.server.push(reply(vec![call(
        "exec_command",
        json!({"command": "echo $$ > pid; sleep 60", "wait_ms": 300}),
    )]));
    world.server.push(reply(vec![text("left it running")]));
    let mut cli = world.spawn(&[]);
    cli.send("start a server").await;
    cli.expect("[idle]").await;
    let pid = written_pid(&world.path("project/pid")).await;
    assert_eq!(unsafe { libc::kill(pid, 0) }, 0);
    cli.quit().await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_ne!(unsafe { libc::kill(pid, 0) }, 0, "it outlived Iris");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_end_of_piped_input_waits_for_the_work() {
    let world = World::new(Protocol::Gemini).await;
    world
        .server
        .push(reply(vec![text("answered before leaving")]));
    let mut cli = world.spawn(&[]);
    cli.send("hello").await;
    let Cli {
        child,
        stdin,
        mut lines,
        ..
    } = cli;
    drop(stdin);
    let mut output = String::new();
    while let Some(line) = lines.next_line().await.unwrap() {
        output.push_str(&line);
        output.push('\n');
    }
    assert!(output.contains("answered before leaving"), "{output}");
    let mut child = child;
    assert!(child.wait().await.unwrap().success());
}

/// A pseudo-terminal with the program on the other side.
struct Terminal {
    child: std::process::Child,
    input: std::fs::File,
    output: Arc<Mutex<Vec<u8>>>,
}

impl Terminal {
    fn start(world: &World) -> Terminal {
        let (mut master, mut slave) = (0, 0);
        let mut size = libc::winsize {
            ws_row: 40,
            ws_col: 120,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let opened = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut size,
            )
        };
        assert_eq!(opened, 0, "openpty");
        let master = unsafe { OwnedFd::from_raw_fd(master) };
        let slave = unsafe { OwnedFd::from_raw_fd(slave) };
        // The child must not hold the master, or it never sees the end.
        unsafe {
            libc::fcntl(
                std::os::fd::AsRawFd::as_raw_fd(&master),
                libc::F_SETFD,
                libc::FD_CLOEXEC,
            );
        }
        let mut command = std::process::Command::new(&world.program);
        command
            .current_dir(world.path("project"))
            .env_clear()
            .envs(world.environment())
            .env("TERM", "xterm")
            .stdin(Stdio::from(slave.try_clone().unwrap()))
            .stdout(Stdio::from(slave.try_clone().unwrap()))
            .stderr(Stdio::from(slave));
        unsafe {
            command.pre_exec(|| {
                // Make the pseudo-terminal the controlling terminal.
                libc::setsid();
                libc::ioctl(0, libc::TIOCSCTTY as _, 0);
                Ok(())
            });
        }
        let child = command.spawn().unwrap();
        drop(command);
        let input = std::fs::File::from(master.try_clone().unwrap());
        let mut reading = std::fs::File::from(master);
        let output = Arc::new(Mutex::new(Vec::new()));
        let sink = output.clone();
        std::thread::spawn(move || {
            let mut buffer = [0u8; 4096];
            while let Ok(length) = reading.read(&mut buffer) {
                if length == 0 {
                    break;
                }
                sink.lock().unwrap().extend_from_slice(&buffer[..length]);
            }
        });
        Terminal {
            child,
            input,
            output,
        }
    }

    fn screen(&self) -> String {
        String::from_utf8_lossy(&self.output.lock().unwrap()).into_owned()
    }

    async fn expect(&mut self, wanted: &str) {
        let began = Instant::now();
        while !self.screen().contains(wanted) {
            assert!(
                began.elapsed() < Duration::from_secs(15),
                "no `{wanted}` on the screen (process: {:?}):\n{:?}",
                self.child.try_wait(),
                self.screen()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn keys(&mut self, keys: &str) {
        self.input.write_all(keys.as_bytes()).unwrap();
        // Separate key presses, so Escape is not read as the start of a sequence.
        tokio::time::sleep(Duration::from_millis(120)).await;
    }

    async fn quit(&mut self) {
        self.keys("\x04").await;
        let began = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            assert!(began.elapsed() < Duration::from_secs(10), "did not quit");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn enter_tab_escape_and_up_in_a_real_terminal() {
    let world = World::new(Protocol::Anthropic).await;
    let server = &world.server;
    server.push(reply(vec![text("alpha is being written")]).pause_at(Point::Text));
    server.push(reply(vec![text("steered reply goes on")]).pause_at(Point::Text));
    server.push(reply(vec![text("queued reply goes on")]).pause_at(Point::Text));
    server.push(reply(vec![text("final answer")]));

    let mut terminal = Terminal::start(&world);
    terminal.expect("› ").await;
    terminal.keys("first").await;
    terminal.keys("\r").await;
    server.wait_paused(1).await;
    terminal.expect("alpha is be").await;

    // Enter steers.
    terminal.keys("nudge\r").await;
    terminal.expect("» nudge").await;
    server.wait_paused(2).await;
    server.wait_hung_up(1).await;

    // Tab queues; Up takes it back for editing; Tab queues it again.
    terminal.keys("later").await;
    terminal.keys("\t").await;
    terminal.expect("[queued: later]").await;
    terminal.keys("\x1b[A").await;
    terminal.keys(" please").await;
    terminal.keys("\t").await;
    terminal.expect("[queued: later please]").await;
    assert_eq!(server.requests().len(), 2, "Tab must not interrupt");
    server.release();
    terminal.expect("› later please").await;
    server.wait_paused(3).await;

    // Escape stops.
    terminal.keys("\x1b").await;
    terminal.expect("[stopped]").await;
    server.wait_hung_up(2).await;
    terminal.keys("again\r").await;
    terminal.expect("final answer").await;
    assert!(!terminal.screen().contains("[idle]"));
    terminal.quit().await;
    let bodies: Vec<String> = server.bodies().iter().map(|b| b.to_string()).collect();
    assert!(bodies[1].contains("nudge") && bodies[1].contains("alpha is be"));
    assert!(bodies[2].contains("later please"));
    assert!(bodies[3].contains("again") && bodies[3].contains("interrupted the previous turn"));
    assert_eq!(server.violations(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn quitting_drops_queued_messages_instead_of_running_them() {
    let world = World::new(Protocol::Anthropic).await;
    world
        .server
        .push(reply(vec![text("busy with the first")]).pause_at(Point::Text));
    world
        .server
        .push(reply(vec![text("must never be asked for")]));
    let mut terminal = Terminal::start(&world);
    terminal.expect("› ").await;
    terminal.keys("first\r").await;
    world.server.wait_paused(1).await;
    terminal.keys("second\t").await;
    terminal.expect("[queued: second]").await;
    terminal.quit().await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(world.server.requests().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_command_line_client_offers_only_what_works_without_the_app() {
    let world = World::new(Protocol::Anthropic).await;
    world.server.push(reply(vec![text("hello")]));
    let mut cli = world.spawn(&[]);
    cli.send("/quit").await;
    cli.expect("[idle]").await;
    cli.quit().await;
    let asked = world.server.bodies()[0].clone();
    assert!(asked["messages"].to_string().contains("/quit"));
    let tools: Vec<&str> = asked["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    // Other sessions and schedules are the daemon's.
    for absent in iris::tools::NEED_THE_APP {
        assert!(!tools.contains(&absent), "{absent} in {tools:?}");
    }
    for present in ["read_file", "exec_command", "update_plan", "ask_user"] {
        assert!(tools.contains(&present), "{present} in {tools:?}");
    }
    // And the model is told so, in the last section of its instructions.
    let system = asked["system"].to_string();
    assert!(!system.contains("spawn_session") && !system.contains("cron_create"));
    let told = system
        .rfind("# Command-line client")
        .unwrap_or_else(|| panic!("no section for the command-line client: {system}"));
    assert!(!system[told + 1..].contains("\\n# "), "{}", &system[told..]);
    assert_eq!(world.server.violations(), Vec::<String>::new());
}
