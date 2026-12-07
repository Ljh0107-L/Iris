//! Conversations on another machine, against a temporary SSH server on this
//! one: installing `irisd`, keys that stay in memory, forwarding, a dropped
//! line, and work that goes on after the app is gone.
//!
//! The server is this user's own `sshd` process with its own keys,
//! configuration and `known_hosts` in a temporary folder. Nothing under
//! `~/.ssh` is read or written.

mod support;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use iris::message::Protocol;
use serde_json::{Value, json};
use support::daemon::{Client, World};
use support::script::{Point, call, reply, text};

/// A temporary SSH server and the data folder `irisd` uses behind it.
struct Host {
    temp: tempfile::TempDir,
    server: std::process::Child,
}

impl Host {
    fn start() -> Host {
        let temp = tempfile::Builder::new()
            .prefix("issh")
            .tempdir_in("/tmp")
            .unwrap();
        let dir = temp.path().canonicalize().unwrap();
        let at = |name: &str| dir.join(name).display().to_string();
        for key in ["hostkey", "userkey"] {
            let status = Command::new("ssh-keygen")
                .args(["-q", "-t", "ed25519", "-N", "", "-f", &at(key)])
                .status()
                .unwrap();
            assert!(status.success());
        }
        std::fs::copy(dir.join("userkey.pub"), dir.join("authorized_keys")).unwrap();
        std::fs::create_dir(dir.join("project")).unwrap();
        // A port that is free now.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        std::fs::write(
            dir.join("sshd_config"),
            format!(
                "Port {port}\nListenAddress 127.0.0.1\nHostKey {}\nAuthorizedKeysFile {}\nPasswordAuthentication no\nKbdInteractiveAuthentication no\nUsePAM no\nStrictModes no\nPidFile {}\nAllowTcpForwarding yes\n",
                at("hostkey"),
                at("authorized_keys"),
                at("sshd.pid"),
            ),
        )
        .unwrap();
        let user = String::from_utf8(Command::new("id").arg("-un").output().unwrap().stdout)
            .unwrap()
            .trim()
            .to_string();
        let entry = |name: &str, port: u16| {
            format!(
                "Host {name}\n  HostName 127.0.0.1\n  Port {port}\n  User {user}\n  IdentityFile {}\n  IdentitiesOnly yes\n  IdentityAgent none\n  UserKnownHostsFile {}\n  GlobalKnownHostsFile /dev/null\n  StrictHostKeyChecking accept-new\n",
                at("userkey"),
                at("known_hosts"),
            )
        };
        std::fs::write(
            dir.join("ssh_config"),
            entry("testbox", port) + &entry("deadbox", 1),
        )
        .unwrap();
        let server = Command::new("/usr/sbin/sshd")
            .args(["-D", "-f", &at("sshd_config"), "-E", &at("sshd.log")])
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        let began = Instant::now();
        while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            assert!(
                began.elapsed() < Duration::from_secs(10),
                "sshd did not start"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        Host { temp, server }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.temp.path().canonicalize().unwrap().join(name)
    }

    /// The data folder on the "other machine".
    fn data(&self) -> String {
        self.path("remote-data").display().to_string()
    }

    fn project(&self) -> String {
        self.path("project").display().to_string()
    }

    async fn world(&self, protocol: Protocol) -> World {
        let mut world = World::new(protocol).await;
        world.env.push((
            "IRIS_SSH_CONFIG",
            self.path("ssh_config").display().to_string(),
        ));
        // Started again so that it sees the variable.
        world.stop().await;
        world.start().await;
        world
    }

    /// Ends the `ssh` processes the app started, as a lost network would.
    fn cut_connections(&self) {
        let pattern = format!("ssh -F {}", self.path("ssh_config").display());
        Command::new("pkill")
            .args(["-9", "-f", "--", &pattern])
            .status()
            .unwrap();
    }

    /// Every byte `irisd` keeps on the other machine, apart from itself.
    fn files(&self) -> Vec<(PathBuf, Vec<u8>)> {
        fn walk(dir: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if entry.file_name() != "bin" {
                        walk(&path, out);
                    }
                } else if let Ok(bytes) = std::fs::read(&path) {
                    out.push((path, bytes));
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.path("remote-data"), &mut out);
        out
    }

    fn assert_no_key(&self) {
        let files = self.files();
        assert!(!files.is_empty());
        for (path, bytes) in files {
            assert!(
                !bytes.windows(8).any(|w| w == b"test-key"),
                "the key was written to {}",
                path.display()
            );
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        // The daemon on the "other machine" goes on by design: end it here.
        let ours = self.path("remote-data/bin/irisd").display().to_string();
        let _ = Command::new("pkill").args(["-9", "-f", &ours]).status();
        let _ = self.server.kill();
        let _ = self.server.wait();
    }
}

async fn host_state(client: &mut Client, name: &str) -> Value {
    let list = client.call("hosts.list", json!({})).await;
    list["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|host| host["name"] == name)
        .cloned()
        .unwrap_or(Value::Null)
}

async fn until_status(client: &mut Client, name: &str, status: &str) -> Value {
    let began = Instant::now();
    loop {
        let state = host_state(client, name).await;
        if state["status"] == status {
            return state;
        }
        assert!(
            began.elapsed() < Duration::from_secs(60),
            "{name} never became {status}: {state}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn add(client: &mut Client, host: &Host, route: &str) -> Value {
    client
        .call(
            "hosts.add",
            json!({"name": "testbox", "directory": host.data(), "route": route}),
        )
        .await;
    until_status(client, "testbox", "connected").await
}

async fn start(client: &mut Client, host: &Host) -> String {
    let info = client
        .call(
            "sessions.create",
            json!({"host": "testbox", "cwd": host.project()}),
        )
        .await;
    let id = info["id"].as_str().unwrap().to_string();
    assert!(id.starts_with("testbox~"), "{id}");
    assert_eq!(info["host"], "testbox");
    client.call("session.open", json!({"id": id})).await;
    client.drop_pending();
    id
}

async fn idle(client: &mut Client, id: &str) {
    client
        .wait(|e| e["event"] == "session" && e["session"] == id && e["data"]["type"] == "idle")
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn installs_irisd_and_works_through_this_computer() {
    let host = Host::start();
    let world = host.world(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let listed = client.call("hosts.list", json!({})).await;
    let names: Vec<&Value> = listed["available"]
        .as_array()
        .unwrap()
        .iter()
        .map(|alias| &alias["name"])
        .collect();
    assert_eq!(names, ["testbox", "deadbox"]);
    assert!(!host.path("remote-data/bin/irisd").exists());

    let state = add(&mut client, &host, "auto").await;
    // The fake service is on "this computer", so the host goes through it.
    assert_eq!(state["forwarded"], json!(["fake"]));
    assert!(host.path("remote-data/bin/irisd").exists());

    let id = start(&mut client, &host).await;
    world.server.push(reply(vec![call(
        "exec_command",
        json!({"command": "pwd > where.txt"}),
    )]));
    world.server.push(reply(vec![text("Done on the host.")]));
    client
        .call("session.send", json!({"id": id, "text": "where are you?"}))
        .await;
    idle(&mut client, &id).await;
    assert_eq!(
        std::fs::read_to_string(host.path("project/where.txt"))
            .unwrap()
            .trim(),
        host.project()
    );
    // The fake service checks the key on every request.
    assert_eq!(world.server.violations(), Vec::<String>::new());
    assert_eq!(world.server.requests()[0].headers["x-api-key"], "test-key");
    host.assert_no_key();
    // The conversation lives there and is listed here.
    let sessions = client.call("sessions.list", json!({})).await;
    assert_eq!(sessions[0]["id"], id.as_str());
    assert_eq!(sessions[0]["title"], "where are you?");
    assert!(
        world
            .path("data/sessions")
            .read_dir()
            .unwrap()
            .next()
            .is_none()
    );

    // Files, folders, uploads and a terminal, all on the host.
    let files = client.call("files.list", json!({"id": id})).await;
    assert!(files.to_string().contains("where.txt"), "{files}");
    let dirs = client
        .call(
            "fs.dirs",
            json!({"host": "testbox", "path": host.temp.path().to_str().unwrap()}),
        )
        .await;
    assert!(dirs["dirs"].as_array().unwrap().contains(&json!("project")));
    let local = world.path("project/notes.txt");
    std::fs::write(&local, "from this computer").unwrap();
    let sent = client
        .call("files.upload", json!({"id": id, "path": local}))
        .await;
    let there = PathBuf::from(sent["path"].as_str().unwrap());
    assert!(there.starts_with(host.path("remote-data")));
    assert_eq!(
        std::fs::read_to_string(there).unwrap(),
        "from this computer"
    );
    let term = client.call("terminal.open", json!({"id": id})).await["term"].clone();
    assert!(term.as_str().unwrap().starts_with("testbox~"), "{term}");
    client
        .call(
            "terminal.write",
            json!({"term": term, "data": "echo remote-$((6*7))\n"}),
        )
        .await;
    let mut seen = Vec::new();
    while !String::from_utf8_lossy(&seen).contains("remote-42") {
        let event = client.wait(|e| e["event"] == "terminal").await;
        assert_eq!(event["term"], term);
        seen.extend(iris::daemon::decode_base64(event["data"].as_str().unwrap()).unwrap());
    }
    client.call("terminal.close", json!({"term": term})).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_line_is_made_again() {
    let host = Host::start();
    let world = host.world(Protocol::Anthropic).await;
    let mut client = world.client().await;
    add(&mut client, &host, "forward").await;
    let id = start(&mut client, &host).await;
    // The command is still going when the line drops.
    world.server.push(reply(vec![call(
        "exec_command",
        json!({"command": "sleep 3; echo survived > survived.txt"}),
    )]));
    world.server.push(reply(vec![text("Still here.")]));
    client
        .call("session.send", json!({"id": id, "text": "wait a bit"}))
        .await;
    client.wait(|e| e["data"]["type"] == "tool_start").await;
    host.cut_connections();
    client
        .wait(|e| e["event"] == "hosts" && e["data"][0]["status"] == "reconnecting")
        .await;
    until_status(&mut client, "testbox", "connected").await;
    // Opening again gives the whole conversation, with what happened meanwhile.
    let began = Instant::now();
    let snapshot = loop {
        let snapshot = client.call("session.open", json!({"id": id})).await;
        if snapshot.to_string().contains("Still here.") && snapshot["live"]["running"] == false {
            break snapshot;
        }
        assert!(began.elapsed() < Duration::from_secs(40), "{snapshot}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    assert_eq!(snapshot["info"]["id"], id.as_str());
    assert!(host.path("project/survived.txt").exists());
    // The new tunnel has a new port, and the conversation uses it.
    world
        .server
        .push(reply(vec![text("Through the new tunnel.")]));
    client.drop_pending();
    client
        .call("session.send", json!({"id": id, "text": "again"}))
        .await;
    idle(&mut client, &id).await;
    let snapshot = client.call("session.open", json!({"id": id})).await;
    assert!(snapshot.to_string().contains("Through the new tunnel."));
    assert_eq!(world.server.violations(), Vec::<String>::new());
    host.assert_no_key();
}

#[tokio::test(flavor = "multi_thread")]
async fn work_on_a_host_goes_on_after_the_app_is_gone() {
    let host = Host::start();
    let mut world = host.world(Protocol::Anthropic).await;
    let mut client = world.client().await;
    // Going to the service directly, the host needs this computer for nothing.
    let state = add(&mut client, &host, "direct").await;
    assert_eq!(state["forwarded"], json!([]));
    let id = start(&mut client, &host).await;
    world.server.push(reply(vec![call(
        "exec_command",
        json!({"command": "sleep 3; echo finished > finished.txt"}),
    )]));
    world
        .server
        .push(reply(vec![text("All finished without you.")]));
    client
        .call("session.send", json!({"id": id, "text": "long job"}))
        .await;
    client.wait(|e| e["data"]["type"] == "tool_start").await;
    // The app and its daemon are gone, as after ⌘Q.
    let status = client.call("daemon.status", json!({})).await;
    assert_eq!(
        status["working"],
        json!([]),
        "work on hosts is not asked about"
    );
    drop(client);
    world.stop().await;
    assert!(!host.path("project/finished.txt").exists());
    let began = Instant::now();
    while world.server.unused() > 0 || !host.path("project/finished.txt").exists() {
        assert!(
            began.elapsed() < Duration::from_secs(30),
            "the host stopped"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // Back again, the host is connected and the conversation is whole.
    world.start().await;
    let mut client = world.client().await;
    until_status(&mut client, "testbox", "connected").await;
    let began = Instant::now();
    loop {
        let snapshot = client.call("session.open", json!({"id": id})).await;
        if snapshot.to_string().contains("All finished without you.") {
            break;
        }
        assert!(began.elapsed() < Duration::from_secs(20), "{snapshot}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert_eq!(world.server.violations(), Vec::<String>::new());
    host.assert_no_key();
    // Disconnecting keeps the conversation listed, as offline.
    client
        .call("hosts.disconnect", json!({"name": "testbox"}))
        .await;
    let sessions = client.call("sessions.list", json!({})).await;
    assert_eq!(sessions[0]["offline"], true);
    let refused = client
        .request("session.send", json!({"id": id, "text": "anyone?"}))
        .await;
    assert!(refused.unwrap_err().contains("not connected"));
    client
        .call("hosts.remove", json!({"name": "testbox"}))
        .await;
    assert_eq!(client.call("sessions.list", json!({})).await, json!([]));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_older_irisd_is_replaced_and_a_bad_host_is_reported() {
    let host = Host::start();
    let world = host.world(Protocol::Anthropic).await;
    // An earlier build is installed there and running, idle. Signing a copy
    // under another name makes it differ and still run.
    let bin = host.path("remote-data/bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::copy(env!("CARGO_BIN_EXE_irisd"), bin.join("irisd")).unwrap();
    let signed = Command::new("codesign")
        .args(["-f", "-s", "-", "-i", "older.irisd"])
        .arg(bin.join("irisd"))
        .output()
        .unwrap();
    assert!(signed.status.success(), "{signed:?}");
    let older = std::fs::read(bin.join("irisd")).unwrap();
    let current = std::fs::read(env!("CARGO_BIN_EXE_irisd")).unwrap();
    assert_ne!(older, current);
    let mut old_daemon = Command::new(bin.join("irisd"))
        .arg("serve")
        .env("IRIS_HOME", host.data())
        .env("HOME", host.path("project"))
        .stdin(Stdio::null())
        .spawn()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(800)).await;

    let mut client = world.client().await;
    let state = add(&mut client, &host, "auto").await;
    assert_eq!(state["message"], "");
    let began = Instant::now();
    while old_daemon.try_wait().unwrap().is_none() {
        assert!(
            began.elapsed() < Duration::from_secs(10),
            "the old daemon stayed"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // The program the app's daemon started from is what is installed now.
    let installed = std::fs::read(bin.join("irisd")).unwrap();
    assert_ne!(installed, older);
    let id = start(&mut client, &host).await;
    assert!(id.starts_with("testbox~"));

    // A host that does not answer fails once, with the reason, and stays so.
    client.call("hosts.add", json!({"name": "deadbox"})).await;
    let state = until_status(&mut client, "deadbox", "failed").await;
    assert!(
        state["message"].as_str().unwrap().contains("refused"),
        "{state}"
    );
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(host_state(&mut client, "deadbox").await["status"], "failed");
    let bad = client
        .request("hosts.add", json!({"name": "-oProxyCommand=touch /tmp/x"}))
        .await;
    assert!(bad.is_err());
    // A busy older remote irisd is also replaced on connect and its running
    // session is automatically resumed with an `<update_restart>` prompt once
    // `remote.configure` delivers credentials to the new daemon.
    let busy_host = Host::start();
    let busy_world = busy_host.world(Protocol::Anthropic).await;
    let busy_bin = busy_host.path("remote-data/bin");
    std::fs::create_dir_all(&busy_bin).unwrap();
    std::fs::copy(env!("CARGO_BIN_EXE_irisd"), busy_bin.join("irisd")).unwrap();
    let signed = Command::new("codesign")
        .args(["-f", "-s", "-", "-i", "older.busy.irisd"])
        .arg(busy_bin.join("irisd"))
        .output()
        .unwrap();
    assert!(signed.status.success(), "{signed:?}");
    let mut busy_old = Command::new(busy_bin.join("irisd"))
        .arg("serve")
        .env("IRIS_HOME", busy_host.data())
        .env("HOME", busy_host.path("project"))
        .stdin(Stdio::null())
        .spawn()
        .unwrap();
    let busy_sock = busy_host.path("remote-data/run/irisd.sock");
    for _ in 0..100 {
        if busy_sock.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Talk directly to the older remote daemon to start a running turn paused mid-stream.
    let mut direct = Client::connect(&busy_sock).await;
    let base_url = format!("{}/v1", busy_world.server.url);
    direct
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
    let raw_id = direct
        .call(
            "sessions.create",
            json!({"cwd": busy_host.path("project").display().to_string()}),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    busy_world
        .server
        .push(reply(vec![text("Working before upgrade…")]).pause_at(Point::Text));
    busy_world
        .server
        .push(reply(vec![text("Resumed on upgraded remote irisd.")]));
    direct
        .call(
            "session.send",
            json!({"id": raw_id, "text": "keep working"}),
        )
        .await;
    busy_world.server.wait_paused(1).await;
    drop(direct);

    // Connect the newer local daemon: it deploys the new binary, writes
    // update-resume.json on the host, shuts down the busy older daemon, starts
    // the new one, configures it, and the new remote daemon resumes the session.
    let mut busy_client = busy_world.client().await;
    let busy_state = add(&mut busy_client, &busy_host, "auto").await;
    assert_eq!(busy_state["message"], "");
    let began = Instant::now();
    while busy_old.try_wait().unwrap().is_none() {
        assert!(
            began.elapsed() < Duration::from_secs(12),
            "the busy older daemon was not replaced"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let prefixed_id = format!("testbox~{raw_id}");
    let began = Instant::now();
    loop {
        if busy_world
            .server
            .bodies()
            .iter()
            .any(|b| b.to_string().contains("<update_restart"))
        {
            break;
        }
        assert!(
            began.elapsed() < Duration::from_secs(20),
            "upgraded remote daemon did not resume busy session; bodies={}",
            busy_world.server.bodies().len()
        );
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    let began = Instant::now();
    loop {
        let snap = busy_client
            .call("session.open", json!({"id": prefixed_id}))
            .await;
        if snap
            .to_string()
            .contains("Resumed on upgraded remote irisd.")
        {
            break;
        }
        assert!(began.elapsed() < Duration::from_secs(20), "{snap}");
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    assert_eq!(busy_world.server.violations(), Vec::<String>::new());
}

/// A host added by hand, with its own port and key file, which the SSH
/// configuration says nothing about.
#[tokio::test(flavor = "multi_thread")]
async fn a_host_added_by_hand_is_reached_with_its_port_and_key() {
    let host = Host::start();
    let config = std::fs::read_to_string(host.path("ssh_config")).unwrap();
    let port: u16 = config
        .lines()
        .find_map(|line| line.trim().strip_prefix("Port "))
        .unwrap()
        .parse()
        .unwrap();
    let user = config
        .lines()
        .find_map(|line| line.trim().strip_prefix("User "))
        .unwrap()
        .to_string();
    // Everything the entry says but the port and the key.
    let rest = format!(
        "Host 127.0.0.1\n  IdentitiesOnly yes\n  IdentityAgent none\n  UserKnownHostsFile {}\n  GlobalKnownHostsFile /dev/null\n  StrictHostKeyChecking accept-new\n",
        host.path("known_hosts").display()
    );
    std::fs::write(host.path("ssh_config"), config + &rest).unwrap();
    let world = host.world(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let listed = client.call("hosts.list", json!({})).await;
    assert_eq!(listed["available"][0]["name"], "testbox");
    assert_eq!(
        listed["available"][0]["detail"],
        format!("{user}@127.0.0.1:{port}")
    );
    client
        .call(
            "hosts.add",
            json!({"name": "by-hand", "address": format!("{user}@127.0.0.1"), "port": port.to_string(),
                   "identity_file": host.path("userkey").display().to_string(),
                   "directory": host.data()}),
        )
        .await;
    let state = until_status(&mut client, "by-hand", "connected").await;
    assert_eq!(state["enabled"], true);
    client
        .call("hosts.disconnect", json!({"name": "by-hand"}))
        .await;
    assert_eq!(host_state(&mut client, "by-hand").await["enabled"], false);
    for bad in [
        json!({"name": "x", "address": "-oProxyCommand=x"}),
        json!({"name": "x", "port": "99999"}),
        json!({"name": "x", "identity_file": "-oProxyCommand=x"}),
    ] {
        assert!(client.request("hosts.add", bad).await.is_err());
    }
}

/// A model set to be used only on this computer is neither offered to a host nor
/// asked there, and a save that is slow to reach the host does not undo a later one.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_kept_for_this_computer_is_not_used_on_a_host() {
    let host = Host::start();
    let world = host.world(Protocol::Anthropic).await;
    let mut client = world.client().await;
    let base_url = format!("{}/v1", world.server.url);
    let models = |kept: bool| {
        json!({"name": "fake", "previous_name": "fake", "protocol": "anthropic",
               "base_url": base_url,
               "models": [{"id": "fake-model"}, {"id": "mac-model", "local_only": kept}]})
    };
    client.call("providers.save", models(false)).await;
    add(&mut client, &host, "auto").await;

    // The host works with the model while it is allowed to.
    let there = |model: &str| json!({"host": "testbox", "cwd": host.project(), "provider": "fake", "model": model});
    let id = client.call("sessions.create", there("mac-model")).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    client.call("session.open", json!({"id": id})).await;
    world.server.push(reply(vec![text("Allowed.")]));
    client
        .call("session.send", json!({"id": id, "text": "hello"}))
        .await;
    idle(&mut client, &id).await;

    // An address that never answers keeps a push waiting for eight seconds. The
    // address is removed and the model kept here before that push gets through:
    // it must not arrive last and undo this.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let slow = format!("http://0.0.0.0:{}/v1", silent.local_addr().unwrap().port());
    client
        .call(
            "providers.save",
            json!({"name": "slow", "protocol": "anthropic", "base_url": slow,
                   "models": [{"id": "slow-model"}]}),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    client
        .call("providers.delete", json!({"name": "slow"}))
        .await;
    let saved = client.call("providers.save", models(true)).await;
    assert!(saved.to_string().contains("\"local_only\":true"), "{saved}");
    tokio::time::sleep(Duration::from_secs(12)).await;
    let refused = client
        .request("sessions.create", there("mac-model"))
        .await
        .unwrap_err();
    assert!(refused.contains("only on your own computer"), "{refused}");

    // The conversation already using it says so at its next request.
    let asked = world.server.bodies().len();
    client.drop_pending();
    client
        .call("session.send", json!({"id": id, "text": "again"}))
        .await;
    let failed = client.wait(|e| e["data"]["type"] == "error").await;
    assert!(
        failed["data"]["text"]
            .as_str()
            .unwrap()
            .contains("only on your own computer"),
        "{failed}"
    );
    idle(&mut client, &id).await;
    assert_eq!(world.server.bodies().len(), asked, "it was asked anyway");

    // Another model carries the conversation on.
    client
        .call("session.update", json!({"id": id, "model": "fake-model"}))
        .await;
    world.server.push(reply(vec![text("Carried on.")]));
    client
        .call("session.send", json!({"id": id, "text": "now?"}))
        .await;
    idle(&mut client, &id).await;
    assert_eq!(world.server.bodies().last().unwrap()["model"], "fake-model");

    // This computer still has it.
    let here = client
        .call(
            "sessions.create",
            json!({"cwd": world.project(), "provider": "fake", "model": "mac-model"}),
        )
        .await;
    assert_eq!(here["model"], "mac-model");
}
