//! `irisd`: sessions that outlive the interface, spoken to over a Unix socket
//! in JSON lines. See docs/ipc.md.

mod commands;
mod cron;
mod discover;
pub mod files;
mod forward;
mod git;
pub mod host;
pub mod hub;
pub mod info;
pub mod live;
mod methods;
mod providers;
mod remote;
pub mod share;
pub mod side_chat;
mod ssh;
mod terminal;
mod update_resume;
pub mod web;
mod workspace;

use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::mpsc;

use crate::home::Home;
use hub::Hub;

/// Bumped when a client and daemon of different versions can no longer talk.
pub use files::decode_base64;

pub const PROTOCOL: u32 = 1;
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The longest path a Unix socket address holds on macOS, with room to spare.
const SOCKET_PATH_LIMIT: usize = 100;

/// Where the daemon for this data directory listens.
pub fn socket_path(home: &Home) -> PathBuf {
    let usual = home.run().join("irisd.sock");
    if usual.as_os_str().len() < SOCKET_PATH_LIMIT {
        return usual;
    }
    let mut hasher = DefaultHasher::new();
    home.root().hash(&mut hasher);
    let user = unsafe { libc::getuid() };
    PathBuf::from(format!("/tmp/irisd-{user}-{:x}.sock", hasher.finish()))
}

/// An exclusive lock held for the daemon's lifetime: one per data directory.
fn single_instance(home: &Home) -> io::Result<std::fs::File> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(home.run().join("irisd.lock"))?;
    let locked = unsafe {
        libc::flock(
            std::os::fd::AsRawFd::as_raw_fd(&file),
            libc::LOCK_EX | libc::LOCK_NB,
        )
    };
    if locked != 0 {
        return Err(io::Error::new(
            io::ErrorKind::AddrInUse,
            "irisd is already running for this data directory",
        ));
    }
    Ok(file)
}

async fn serve_client(hub: Arc<Hub>, stream: UnixStream, client: u64) {
    let (reader, mut writer) = stream.into_split();
    let (out, mut outgoing) = mpsc::unbounded_channel::<String>();
    hub.connect(client, out);
    let writing = tokio::spawn(async move {
        while let Some(mut line) = outgoing.recv().await {
            line.push('\n');
            if writer.write_all(line.as_bytes()).await.is_err() {
                break;
            }
        }
        let _ = writer.shutdown().await;
    });
    let mut lines = BufReader::new(reader).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let request: Value = match serde_json::from_str(&line) {
            Ok(request) => request,
            Err(error) => {
                hub.send_to(
                    client,
                    &json!({"id": null, "error": {"message": format!("invalid request: {error}")}}),
                );
                continue;
            }
        };
        // Ordering-sensitive requests run inline; independent queries run concurrently.
        methods::serve_request(&hub, client, request).await;
    }
    hub.disconnect(client);
    hub.share.remove_presence(&hub, client);
    let _ = writing.await;
}

/// Runs the daemon until asked to stop. Everything it started stops with it.
pub async fn serve(home: Home) -> io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};

    home.ensure()?;
    let _lock = single_instance(&home)?;
    let path = socket_path(&home);
    // The lock proves no daemon owns a socket left behind.
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    let hub = Hub::new(home);
    providers::forget_chatgpt_plan(&hub);
    remote::Remotes::restore(&hub);
    cron::start_scheduler(hub.clone(), hub.shutdown.clone());
    update_resume::spawn_resume(hub.clone());
    hub.share.auto_restore(hub.clone());
    let next = AtomicU64::new(1);
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (stream, _) = accepted?;
                let client = next.fetch_add(1, Ordering::Relaxed);
                tokio::spawn(serve_client(hub.clone(), stream, client));
            }
            _ = hub.shutdown.cancelled() => break,
            _ = terminate.recv() => break,
            _ = interrupt.recv() => break,
        }
    }
    let preserve =
        hub.preserve_tasks.load(Ordering::SeqCst) || update_resume::marker_exists(&hub.home);
    let hosts: Vec<_> = host::lock(&hub.hosts).values().cloned().collect();
    if preserve {
        let mut preserved = Vec::new();
        for host in &hosts {
            preserved.extend(host.preserved_tasks());
        }
        if let Err(error) = update_resume::write_preserved_tasks(&hub.home, &preserved) {
            eprintln!("irisd: cannot persist preserved background tasks: {error}");
        }
        for host in &hosts {
            host.shut_down_preserving_tasks();
        }
    } else {
        for host in &hosts {
            host.shut_down();
        }
    }
    hub.terminals.close_all();
    hub.share.shut_down();
    // Closing a connection leaves what runs on the host alone.
    hub.remotes.close_all();
    // Lets the last replies and records go out.
    tokio::time::sleep(Duration::from_millis(300)).await;
    if !preserve {
        for host in &hosts {
            host.shut_down();
        }
    }
    let _ = std::fs::remove_file(&path);
    Ok(())
}

/// Starts a daemon that survives its parent, logging to `run/irisd.log`.
fn start_detached(home: &Home) -> io::Result<()> {
    use std::os::unix::process::CommandExt;
    home.ensure()?;
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(home.run().join("irisd.log"))?;
    let mut command = std::process::Command::new(std::env::current_exe()?);
    command
        .arg("serve")
        .env("IRIS_HOME", home.root())
        .stdin(std::process::Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    unsafe {
        command.pre_exec(|| {
            // A new session: closing the app or an SSH connection leaves it be.
            libc::setsid();
            Ok(())
        });
    }
    command.spawn().map(|_| ())
}

async fn connect(home: &Home) -> io::Result<UnixStream> {
    let path = socket_path(home);
    if let Ok(stream) = UnixStream::connect(&path).await {
        return Ok(stream);
    }
    start_detached(home)?;
    for _ in 0..200 {
        tokio::time::sleep(Duration::from_millis(25)).await;
        if let Ok(stream) = UnixStream::connect(&path).await {
            return Ok(stream);
        }
    }
    Err(io::Error::other(format!(
        "irisd did not start; see {}",
        home.run().join("irisd.log").display()
    )))
}

/// Connects standard input and output to the daemon, starting it if needed.
/// This is how the app talks to it, here and over SSH.
pub async fn attach(home: Home) -> io::Result<()> {
    let stream = connect(&home).await?;
    let (mut reader, mut writer) = stream.into_split();
    let to_daemon = async {
        let mut input = tokio::io::stdin();
        tokio::io::copy(&mut input, &mut writer).await?;
        writer.shutdown().await
    };
    let from_daemon = async {
        let mut output = tokio::io::stdout();
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            let length = tokio::io::AsyncReadExt::read(&mut reader, &mut buffer).await?;
            if length == 0 {
                break;
            }
            output.write_all(&buffer[..length]).await?;
            output.flush().await?;
        }
        Ok::<(), io::Error>(())
    };
    tokio::select! {
        result = from_daemon => result,
        // When input ends the daemon closes the connection after replying.
        result = async { to_daemon.await?; std::future::pending::<io::Result<()>>().await } => result,
    }
}
