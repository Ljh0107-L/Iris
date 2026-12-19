//! The one process manager: start, collect output, wait, leave running,
//! read more, write input and stop.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{ChildStdin, Command};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::control::Control;
use crate::util;

/// Unread output kept in memory. The log file keeps everything.
const UNREAD_BYTES: usize = 1024 * 1024;
const MAX_RUNNING: usize = 64;
/// A command always gets this long, even when a message is already waiting.
pub const MIN_WAIT: Duration = Duration::from_millis(250);
/// How long output may trail the exit (a grandchild can hold the pipe open).
const DRAIN: Duration = Duration::from_millis(300);
const TERM_GRACE: Duration = Duration::from_millis(500);
/// Poll interval for tailing disk log files of detached non-interactive commands.
const TAIL_INTERVAL: Duration = Duration::from_millis(25);
/// The longest between two looks at the log of a command that prints nothing.
const TAIL_IDLE_INTERVAL: Duration = Duration::from_millis(200);
/// Poll interval for re-adopted commands surviving across an irisd restart.
const ADOPT_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Returns a stable process start timestamp to guard against PID reuse across
/// daemon restarts. Returns `None` if the process no longer exists or is a zombie.
pub fn process_start_time(pid: i32) -> Option<u64> {
    if pid <= 0 {
        return None;
    }
    #[cfg(target_os = "macos")]
    {
        let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        let ret = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                info.as_mut_ptr().cast(),
                size,
            )
        };
        if ret != size {
            return None;
        }
        let info = unsafe { info.assume_init() };
        // SZOMB (5) on macOS means the process has already exited.
        if info.pbi_status == 5 {
            return None;
        }
        Some(
            info.pbi_start_tvsec
                .wrapping_mul(1_000_000)
                .wrapping_add(info.pbi_start_tvusec),
        )
    }
    #[cfg(target_os = "linux")]
    {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let after_comm = stat.rfind(')')?;
        let mut fields = stat[after_comm + 1..].split_whitespace();
        let state = fields.next()?;
        if state == "Z" || state == "X" {
            return None;
        }
        // Field 3 (state) was index 0; field 22 (starttime) is 18 fields after state.
        fields.nth(18)?.parse::<u64>().ok()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        if unsafe { libc::kill(pid, 0) } == 0 {
            Some(0)
        } else {
            None
        }
    }
}

/// Checks whether `pid` is still alive and matches the recorded `start_time`.
pub fn is_process_alive(pid: i32, start_time: u64) -> bool {
    if pid <= 0 {
        return false;
    }
    let exists = unsafe { libc::kill(pid, 0) } == 0
        || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
    exists
        && process_start_time(pid).is_some_and(|current| start_time == 0 || current == start_time)
}

pub(crate) fn log_tail(path: &Path, bytes: u64) -> String {
    let read = || -> std::io::Result<Vec<u8>> {
        let mut file = File::open(path)?;
        let length = file.metadata()?.len();
        file.seek(SeekFrom::Start(length.saturating_sub(bytes)))?;
        let mut data = Vec::new();
        file.read_to_end(&mut data)?;
        Ok(data)
    };
    String::from_utf8_lossy(&read().unwrap_or_default()).into_owned()
}

/// A command's log, read as it grows. The file is opened once: a command
/// that runs for an hour is looked at tens of thousands of times.
struct Tail {
    file: Option<File>,
    /// How long until the next look: longer while nothing is printed.
    wait: Duration,
}

impl Tail {
    fn new() -> Tail {
        Tail {
            file: None,
            wait: TAIL_INTERVAL,
        }
    }

    /// Passes what was printed since the last look on to `process`.
    fn read(&mut self, process: &Process) {
        let file = match &mut self.file {
            Some(file) => file,
            None => {
                let Ok(mut file) = File::open(&process.log) else {
                    return;
                };
                if file.seek(SeekFrom::Start(process.read_offset())).is_err() {
                    return;
                }
                self.file.insert(file)
            }
        };
        let mut chunk = [0u8; 8192];
        let mut read_any = false;
        while let Ok(n @ 1..) = file.read(&mut chunk) {
            process.output().append(&chunk[..n]);
            read_any = true;
        }
        if read_any {
            process.bump();
            self.wait = TAIL_INTERVAL;
        } else {
            self.wait = (self.wait * 2).min(TAIL_IDLE_INTERVAL);
        }
    }
}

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
    /// True when an adopted process exited without an observable waitpid status.
    exit_unknown: bool,
    /// Bytes printed so far, also the resume offset for a detached log.
    total: u64,
    /// When the model last got output from it.
    heard: Option<Instant>,
    /// The model has been told how it ended.
    exit_told: bool,
}

impl Output {
    fn append(&mut self, bytes: &[u8]) {
        self.total += bytes.len() as u64;
        self.unread.extend_from_slice(bytes);
        let excess = self.unread.len().saturating_sub(UNREAD_BYTES);
        if excess > 0 {
            self.unread.drain(..excess);
            self.dropped += excess;
        }
    }

    fn readable_len(&self) -> usize {
        if self.exit.is_some() {
            self.unread.len()
        } else {
            whole_characters(&self.unread)
        }
    }
}

pub struct Process {
    pub id: u32,
    pub command: String,
    pub log: PathBuf,
    pub cwd: PathBuf,
    pub pid: i32,
    pub group: i32,
    pub start_time: u64,
    /// True for non-interactive commands redirected directly to disk with setsid.
    pub detachable: bool,
    pub started_at_ms: u64,
    started: Instant,
    output: Mutex<Output>,
    changed: watch::Sender<u64>,
    stdin: tokio::sync::Mutex<Option<ChildStdin>>,
}

/// Parameters for re-adopting a detached command that survived an irisd restart.
pub struct AdoptedProcess {
    pub id: u32,
    pub pid: i32,
    pub pgid: i32,
    pub start_time: u64,
    pub command: String,
    pub cwd: PathBuf,
    pub log: PathBuf,
    pub started_at_ms: u64,
    pub read_offset: u64,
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
        util::lock(&self.output)
    }

    fn bump(&self) {
        self.changed.send_modify(|version| *version += 1);
    }

    pub fn exit(&self) -> Option<Option<i32>> {
        self.output().exit
    }

    pub fn exit_unknown(&self) -> bool {
        self.output().exit_unknown
    }

    pub fn read_offset(&self) -> u64 {
        self.output().total
    }

    pub fn elapsed(&self) -> Duration {
        let wall_ms = util::unix_millis().saturating_sub(self.started_at_ms);
        self.started.elapsed().max(Duration::from_millis(wall_ms))
    }

    /// The end of what it has printed, whether or not the model has seen it.
    pub fn tail(&self, bytes: u64) -> String {
        log_tail(&self.log, bytes)
    }

    /// Output not reported yet.
    pub fn take_unread(&self) -> String {
        let mut output = self.output();
        output.heard = Some(Instant::now());
        let end = output.readable_len();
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
        let mut receiver = self.watch();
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
        let timeout = tokio::time::timeout(TERM_GRACE, self.exited()).await;
        // Members that ignored SIGTERM must not outlive the leader.
        self.signal(libc::SIGKILL);
        if timeout.is_err() {
            let _ = tokio::time::timeout(DRAIN + TERM_GRACE, self.exited()).await;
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
        let mut receiver = self.watch();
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
                let end = output.readable_len();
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
    /// Set during update restarts so Drop leaves detachable background commands alive.
    preserve_on_drop: AtomicBool,
}

impl Processes {
    pub fn new(hidden_env: Vec<String>) -> Self {
        let mut processes = Processes::default();
        processes.hidden_env = hidden_env;
        processes
    }

    fn all(&self) -> MutexGuard<'_, BTreeMap<u32, Arc<Process>>> {
        util::lock(&self.all)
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

    /// Marks detachable commands to survive Drop (used for update restarts).
    pub fn preserve_detachable(&self) {
        self.preserve_on_drop.store(true, Ordering::SeqCst);
    }

    fn register(
        &self,
        spec: AdoptedProcess,
        detachable: bool,
        stdin: Option<ChildStdin>,
    ) -> Arc<Process> {
        let process = Arc::new(Process {
            id: spec.id,
            command: spec.command,
            log: spec.log,
            cwd: spec.cwd,
            pid: spec.pid,
            group: spec.pgid,
            start_time: spec.start_time,
            detachable,
            started_at_ms: spec.started_at_ms,
            started: Instant::now(),
            output: Mutex::new(Output {
                total: spec.read_offset,
                ..Output::default()
            }),
            changed: watch::Sender::new(0),
            stdin: tokio::sync::Mutex::new(stdin),
        });
        self.all().insert(spec.id, process.clone());
        process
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
        let (id, log_path, log_file) = loop {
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
        let shell = std::env::var("SHELL")
            .ok()
            .filter(|shell| !shell.is_empty())
            .unwrap_or_else(|| "/bin/sh".into());
        let mut builder = Command::new(shell);
        builder
            .arg("-c")
            .arg(command)
            .current_dir(cwd)
            .envs(ENVIRONMENT);
        for name in &self.hidden_env {
            builder.env_remove(name);
        }

        let pipe = if interactive {
            let (reader, writer) = std::io::pipe()?;
            builder
                .stdin(Stdio::piped())
                .stdout(writer.try_clone()?)
                .stderr(writer)
                .process_group(0);
            let reader = tokio::net::unix::pipe::Receiver::from_owned_fd(reader.into())?;
            Some((reader, log_file))
        } else {
            // Non-interactive commands redirect stdout/stderr directly to their
            // disk log file inside an independent session (`setsid`) so irisd
            // exiting during an update restart never sends SIGPIPE or SIGHUP.
            builder
                .stdin(Stdio::null())
                .stdout(log_file.try_clone()?)
                .stderr(log_file);
            unsafe {
                builder.pre_exec(|| {
                    libc::setsid();
                    Ok(())
                });
            }
            None
        };
        let mut child = builder.spawn()?;
        // The builder still holds the write end; the reader needs it closed.
        drop(builder);
        let pid = child
            .id()
            .and_then(|p| i32::try_from(p).ok())
            .ok_or_else(|| std::io::Error::other("the command has no process id"))?;
        let spec = AdoptedProcess {
            id,
            command: command.to_string(),
            log: log_path,
            cwd: cwd.to_path_buf(),
            pid,
            pgid: pid,
            start_time: process_start_time(pid).unwrap_or(0),
            started_at_ms: util::unix_millis(),
            read_offset: 0,
        };
        let process = self.register(spec, !interactive, child.stdin.take());
        let monitor = process.clone();
        tokio::spawn(async move {
            let status = if let Some((mut reader, mut log)) = pipe {
                let collector = monitor.clone();
                let drained = tokio::spawn(async move {
                    let mut buffer = [0u8; 8192];
                    while let Ok(n @ 1..) = reader.read(&mut buffer).await {
                        let _ = log.write_all(&buffer[..n]);
                        collector.output().append(&buffer[..n]);
                        collector.bump();
                    }
                });
                let status = child.wait().await;
                let _ = tokio::time::timeout(DRAIN, drained).await;
                status
            } else {
                let mut tail = Tail::new();
                let status = loop {
                    tokio::select! {
                        biased;
                        res = child.wait() => break res,
                        _ = tokio::time::sleep(tail.wait) => tail.read(&monitor),
                    }
                };
                // Drain any bytes flushed just before process exit.
                tail.read(&monitor);
                status
            };
            monitor.output().exit = Some(status.ok().and_then(|s| s.code()));
            monitor.bump();
        });
        Ok(process)
    }

    /// Re-adopts a detached non-interactive command that survived an irisd restart,
    /// resuming tail monitoring and liveness checks via PID + process start time.
    pub fn adopt(&self, spec: AdoptedProcess) -> Arc<Process> {
        self.last_id.fetch_max(spec.id, Ordering::Relaxed);
        let process = self.register(spec, true, None);
        let monitor = process.clone();
        tokio::spawn(async move {
            let mut tail = Tail::new();
            let mut tick = tokio::time::interval(ADOPT_POLL_INTERVAL);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            while is_process_alive(monitor.pid, monitor.start_time) {
                tail.read(&monitor);
                tick.tick().await;
            }
            tail.read(&monitor);
            {
                let mut output = monitor.output();
                output.exit_unknown = true;
                output.exit = Some(Some(0));
            }
            monitor.bump();
        });
        process
    }

    /// Ends every command at once. Nothing local outlives Iris.
    pub fn kill_all(&self) {
        self.kill_groups(false);
    }

    fn kill_groups(&self, preserve_detachable: bool) {
        // A command that already exited may have left children in its group.
        // Signalling a group with no members does nothing.
        for process in self.all().values() {
            if !preserve_detachable || !process.detachable {
                process.signal(libc::SIGKILL);
            }
        }
    }
}

impl Drop for Processes {
    fn drop(&mut self) {
        self.kill_groups(self.preserve_on_drop.load(Ordering::SeqCst));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unread_cap_does_not_change_the_resume_position() {
        let mut output = Output {
            total: 123,
            ..Output::default()
        };
        output.append(&vec![b'a'; UNREAD_BYTES]);
        output.append(&[0xe4, 0xb8]);
        assert_eq!(output.readable_len(), UNREAD_BYTES - 2);
        output.append(&[0xad]);
        assert_eq!(output.readable_len(), UNREAD_BYTES);
        assert_eq!(output.total, 123 + UNREAD_BYTES as u64 + 3);
        assert_eq!(output.dropped, 3);
        assert!(output.unread.ends_with("中".as_bytes()));
    }

    #[test]
    fn tail_handles_missing_files_and_split_utf8() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("output.log");
        assert_eq!(log_tail(&path, 10), "");
        std::fs::write(&path, "中文").unwrap();
        assert_eq!(log_tail(&path, 10), "中文");
        assert_eq!(log_tail(&path, 4), "�文");
    }
}
