//! The one process manager: start, collect output, wait, leave running,
//! read more, write input and stop.

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{ChildStdin, Command};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::control::Control;

/// Unread output kept in memory. The log file keeps everything.
const UNREAD_BYTES: usize = 1024 * 1024;
const MAX_RUNNING: usize = 64;
/// A command always gets this long, even when a message is already waiting.
pub const MIN_WAIT: Duration = Duration::from_millis(250);
/// How long output may trail the exit (a grandchild can hold the pipe open).
const DRAIN: Duration = Duration::from_millis(300);
const TERM_GRACE: Duration = Duration::from_millis(500);

/// Turns off pagers and colour.
const ENVIRONMENT: [(&str, &str); 5] = [
    ("PAGER", "cat"),
    ("GIT_PAGER", "cat"),
    ("GH_PAGER", "cat"),
    ("NO_COLOR", "1"),
    ("TERM", "dumb"),
];

#[derive(Default)]
struct Output {
    unread: Vec<u8>,
    dropped: usize,
    /// `None` while running; the code is `None` when a signal ended it.
    exit: Option<Option<i32>>,
    /// Bytes printed so far.
    total: u64,
    /// When the model last got output from it.
    heard: Option<Instant>,
    /// The model has been told how it ended.
    exit_told: bool,
}

pub struct Process {
    pub id: u32,
    pub command: String,
    pub log: PathBuf,
    pub cwd: PathBuf,
    started: Instant,
    group: i32,
    output: Mutex<Output>,
    changed: watch::Sender<u64>,
    stdin: tokio::sync::Mutex<Option<ChildStdin>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitEnd {
    Exited,
    TimedOut,
    /// A message from the user is waiting.
    Steered,
    /// The user stopped the turn.
    Stopped,
}

impl Process {
    fn output(&self) -> MutexGuard<'_, Output> {
        self.output
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn bump(&self) {
        self.changed.send_modify(|version| *version += 1);
    }

    pub fn exit(&self) -> Option<Option<i32>> {
        self.output().exit
    }

    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    /// The end of what it has printed, whether or not the model has seen it.
    pub fn tail(&self, bytes: u64) -> String {
        use std::io::{Read, Seek, SeekFrom};
        let read = || -> std::io::Result<Vec<u8>> {
            let mut file = std::fs::File::open(&self.log)?;
            let length = file.metadata()?.len();
            file.seek(SeekFrom::Start(length.saturating_sub(bytes)))?;
            let mut data = Vec::new();
            file.read_to_end(&mut data)?;
            Ok(data)
        };
        String::from_utf8_lossy(&read().unwrap_or_default()).into_owned()
    }

    /// Output not reported yet.
    pub fn take_unread(&self) -> String {
        let mut output = self.output();
        output.heard = Some(Instant::now());
        let end = if output.exit.is_some() {
            output.unread.len()
        } else {
            whole_characters(&output.unread)
        };
        let text = String::from_utf8_lossy(&output.unread[..end]).into_owned();
        output.unread.drain(..end);
        let dropped = std::mem::take(&mut output.dropped);
        if dropped > 0 {
            format!("[{dropped} earlier bytes are only in the log file]\n{text}")
        } else {
            text
        }
    }

    /// How many bytes it has printed, and how many of them the model has not
    /// been given.
    pub fn printed(&self) -> (u64, u64) {
        let output = self.output();
        (output.total, output.unread.len() as u64)
    }

    /// When the model last got output from it.
    pub fn heard(&self) -> Instant {
        self.output().heard.unwrap_or(self.started)
    }

    /// Starts counting silence again from now.
    pub fn mark_heard(&self) {
        self.output().heard = Some(Instant::now());
    }

    /// True for the first caller only: whoever tells the model how it ended.
    pub fn claim_exit(&self) -> bool {
        !std::mem::replace(&mut self.output().exit_told, true)
    }

    /// Fires whenever it prints or ends.
    pub fn watch(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    fn signal(&self, signal: i32) {
        // The child leads its own group, so this reaches what it started.
        unsafe {
            libc::killpg(self.group, signal);
        }
    }

    /// What Ctrl-C does in a terminal.
    pub fn interrupt(&self) {
        if self.exit().is_none() {
            self.signal(libc::SIGINT);
        }
    }

    async fn exited(&self) {
        let mut receiver = self.changed.subscribe();
        while self.exit().is_none() {
            if receiver.changed().await.is_err() {
                return;
            }
        }
    }

    /// Ends the command and everything in its process group.
    pub async fn kill(&self) {
        if self.exit().is_some() {
            return;
        }
        self.signal(libc::SIGTERM);
        if tokio::time::timeout(TERM_GRACE, self.exited())
            .await
            .is_err()
        {
            self.signal(libc::SIGKILL);
            let _ = tokio::time::timeout(DRAIN + TERM_GRACE, self.exited()).await;
        } else {
            // Members that ignored SIGTERM must not outlive the leader.
            self.signal(libc::SIGKILL);
        }
    }

    /// Waits for the exit, the time limit, a steering message or a stop,
    /// passing new output to `live` as it arrives.
    pub async fn wait(
        &self,
        limit: Duration,
        stop: &CancellationToken,
        control: &Control,
        mut live: impl FnMut(String),
    ) -> WaitEnd {
        let mut receiver = self.changed.subscribe();
        let mut shown = whole_characters(&self.output().unread);
        let deadline = tokio::time::sleep(limit);
        let steered = async {
            tokio::time::sleep(MIN_WAIT).await;
            control.steered().await;
        };
        tokio::pin!(deadline, steered);
        loop {
            let (chunk, exited) = {
                let output = self.output();
                let exited = output.exit.is_some();
                let end = if exited {
                    output.unread.len()
                } else {
                    whole_characters(&output.unread)
                };
                let start = shown.min(end);
                let chunk = String::from_utf8_lossy(&output.unread[start..end]).into_owned();
                shown = end;
                (chunk, exited)
            };
            if !chunk.is_empty() {
                live(chunk);
            }
            if exited {
                return WaitEnd::Exited;
            }
            tokio::select! {
                biased;
                _ = stop.cancelled() => return WaitEnd::Stopped,
                _ = &mut steered => return WaitEnd::Steered,
                _ = &mut deadline => return WaitEnd::TimedOut,
                result = receiver.changed() => {
                    if result.is_err() {
                        return WaitEnd::Exited;
                    }
                }
            }
        }
    }

    pub async fn write_input(&self, text: &str) -> std::io::Result<()> {
        let mut stdin = self.stdin.lock().await;
        let Some(pipe) = stdin.as_mut() else {
            return Err(std::io::Error::other("the command's input is closed"));
        };
        // A command that never reads must not hold the turn.
        tokio::time::timeout(Duration::from_secs(5), async {
            pipe.write_all(text.as_bytes()).await?;
            pipe.flush().await
        })
        .await
        .map_err(|_| std::io::Error::other("the command is not reading its input"))?
    }

    pub async fn close_input(&self) {
        self.stdin.lock().await.take();
    }
}

/// The length of `bytes` without a UTF-8 character still arriving at the end.
fn whole_characters(bytes: &[u8]) -> usize {
    // The lead byte of an unfinished character is among the last three.
    for back in 1..=bytes.len().min(3) {
        let byte = bytes[bytes.len() - back];
        let length = match byte {
            0xC2..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF4 => 4,
            0x80..=0xBF => continue,
            _ => 1,
        };
        return if length > back {
            bytes.len() - back
        } else {
            bytes.len()
        };
    }
    bytes.len()
}

#[derive(Default)]
pub struct Processes {
    all: Mutex<BTreeMap<u32, Arc<Process>>>,
    last_id: AtomicU32,
    /// Environment variables commands must not see.
    hidden_env: Vec<String>,
}

impl Processes {
    pub fn new(hidden_env: Vec<String>) -> Self {
        let mut processes = Processes::default();
        processes.hidden_env = hidden_env;
        processes
    }

    fn all(&self) -> MutexGuard<'_, BTreeMap<u32, Arc<Process>>> {
        self.all
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn get(&self, id: u32) -> Option<Arc<Process>> {
        self.all().get(&id).cloned()
    }

    pub fn running(&self) -> Vec<Arc<Process>> {
        self.all()
            .values()
            .filter(|process| process.exit().is_none())
            .cloned()
            .collect()
    }

    pub fn spawn(
        &self,
        command: &str,
        cwd: &Path,
        outputs: &Path,
        interactive: bool,
    ) -> std::io::Result<Arc<Process>> {
        if self.running().len() >= MAX_RUNNING {
            return Err(std::io::Error::other(
                "too many commands are running: stop one first",
            ));
        }
        // A resumed session already has logs: never overwrite one.
        let (id, log_path, mut log) = loop {
            let id = self.last_id.fetch_add(1, Ordering::Relaxed) + 1;
            let path = outputs.join(format!("command-{id}.log"));
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
            {
                Ok(file) => break (id, path, file),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        };
        // One pipe for both streams keeps their order.
        let (reader, writer) = std::io::pipe()?;
        let shell = std::env::var("SHELL")
            .ok()
            .filter(|shell| !shell.is_empty())
            .unwrap_or_else(|| "/bin/sh".into());
        let mut builder = Command::new(shell);
        builder
            .arg("-c")
            .arg(command)
            .current_dir(cwd)
            // A command nobody will type into reads an end of file at once
            // instead of waiting for ever.
            .stdin(if interactive {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(writer.try_clone()?)
            .stderr(writer)
            .process_group(0);
        for (name, value) in ENVIRONMENT {
            builder.env(name, value);
        }
        for name in &self.hidden_env {
            builder.env_remove(name);
        }
        let mut child = builder.spawn()?;
        // The builder still holds the write end; the reader needs it closed.
        drop(builder);
        let mut reader =
            tokio::net::unix::pipe::Receiver::from_owned_fd(std::os::fd::OwnedFd::from(reader))?;
        let group = child
            .id()
            .and_then(|pid| i32::try_from(pid).ok())
            .ok_or_else(|| std::io::Error::other("the command has no process id"))?;
        let process = Arc::new(Process {
            id,
            command: command.to_string(),
            log: log_path,
            cwd: cwd.to_path_buf(),
            started: Instant::now(),
            group,
            output: Mutex::default(),
            changed: watch::Sender::new(0),
            stdin: tokio::sync::Mutex::new(child.stdin.take()),
        });

        let (drained_tx, drained_rx) = tokio::sync::oneshot::channel::<()>();
        let collector = process.clone();
        tokio::spawn(async move {
            let mut buffer = [0u8; 8192];
            loop {
                match reader.read(&mut buffer).await {
                    Ok(0) | Err(_) => break,
                    Ok(length) => {
                        let _ = log.write_all(&buffer[..length]);
                        {
                            let mut output = collector.output();
                            output.unread.extend_from_slice(&buffer[..length]);
                            output.total += length as u64;
                            let excess = output.unread.len().saturating_sub(UNREAD_BYTES);
                            if excess > 0 {
                                output.unread.drain(..excess);
                                output.dropped += excess;
                            }
                        }
                        collector.bump();
                    }
                }
            }
            let _ = drained_tx.send(());
        });
        let waiter = process.clone();
        tokio::spawn(async move {
            let status = child.wait().await.ok().and_then(|status| status.code());
            let _ = tokio::time::timeout(DRAIN, drained_rx).await;
            waiter.output().exit = Some(status);
            waiter.bump();
        });
        self.all().insert(id, process.clone());
        Ok(process)
    }

    /// Ends every command at once. Nothing local outlives Iris.
    pub fn kill_all(&self) {
        // A command that already exited may have left children in its group.
        // Signalling a group with no members does nothing.
        for process in self.all().values() {
            process.signal(libc::SIGKILL);
        }
    }
}

impl Drop for Processes {
    fn drop(&mut self) {
        self.kill_all();
    }
}
