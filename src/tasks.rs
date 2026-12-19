//! What runs in the background of a conversation: commands that outlived the
//! call that started them. The model is told when one ends, so
//! it never has to poll, and it is woken to look at one it has waited on too
//! long without news.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::{self, UnboundedSender};

use crate::control::{Control, TaskNotice};
use crate::event::Event;
use crate::tools::process::Process;
use crate::tools::{exit_one_is_normal, process};
use crate::util;

/// Finished tasks kept for the list. Older ones are only counted.
const KEPT: usize = 32;
/// Output shown with a task's details, and sent to the model with its news.
const TAIL_BYTES: u64 = 4_000;
/// Lets a call that is waiting on a command report its end first, and ends
/// that come together arrive together.
const SETTLE: Duration = Duration::from_millis(150);

const HEADER: &str = "[Iris: automatic news of background tasks and messages from other sessions. Use the user's latest request to decide what needs follow-up.]";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Command,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Running,
    Done,
    Failed,
    Stopped,
}

impl State {
    fn name(self) -> &'static str {
        match self {
            State::Running => "running",
            State::Done => "done",
            State::Failed => "failed",
            State::Stopped => "stopped",
        }
    }
}

/// One row of the list.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TaskView {
    /// The command's number.
    pub id: String,
    pub kind: Kind,
    /// What it is doing, in words; the command itself if nobody said.
    pub title: String,
    pub state: State,
    /// How it ended, such as `exit 1`.
    pub status: Option<String>,
    /// The model expects to hear from it.
    pub waited: bool,
    pub started_at: u64,
    pub ended_at: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct TaskList {
    /// Oldest first.
    pub tasks: Vec<TaskView>,
    /// Every command that ended, including those no longer listed, and how
    /// many of them failed.
    pub finished: u32,
    pub failed: u32,
}

/// Everything shown when one task is opened.
#[derive(Debug, Clone, Serialize)]
pub struct TaskDetail {
    #[serde(flatten)]
    pub view: TaskView,
    pub command: Option<String>,
    pub output: String,
    pub log: Option<PathBuf>,
}

/// When to wake the model about a task it has heard nothing of. Waking it
/// twice with nothing new in between makes the next wait longer.
#[derive(Debug, Clone)]
pub struct CheckIn {
    base: Duration,
    pub interval: Duration,
    quiet: bool,
    progress: u64,
}

impl CheckIn {
    pub fn new(base: Duration, progress: u64) -> CheckIn {
        CheckIn {
            base,
            interval: base,
            quiet: false,
            progress,
        }
    }

    /// The model is being woken; `progress` is any measure that grows while
    /// the task gets somewhere.
    pub fn fired(&mut self, progress: u64) {
        let quiet = progress == self.progress;
        if !quiet {
            self.interval = self.base;
        } else if self.quiet {
            self.interval = (self.interval * 2).min(self.base * 4);
        }
        self.quiet = quiet;
        self.progress = progress;
    }
}

/// Metadata persisted for a running detachable background command so a new
/// `irisd` binary can re-adopt it after an update restart without killing it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreservedTask {
    pub session_id: String,
    pub id: u32,
    pub pid: i32,
    pub pgid: i32,
    pub start_time: u64,
    pub command: String,
    pub cwd: PathBuf,
    pub log_path: PathBuf,
    pub title: String,
    #[serde(default, deserialize_with = "saved_patterns")]
    pub wake_on: Vec<String>,
    #[serde(default)]
    pub check_in_ms: Option<u64>,
    #[serde(default)]
    pub keeps_running: bool,
    #[serde(default)]
    pub users: bool,
    pub started_at: u64,
    #[serde(default)]
    pub read_offset: u64,
}

// Older daemons persisted a pipe-delimited string or null.
fn saved_patterns<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Patterns {
        Old(String),
        New(Vec<String>),
    }
    Ok(match Option::<Patterns>::deserialize(d)? {
        Some(Patterns::Old(s)) => s
            .split('|')
            .filter(|p| !p.is_empty())
            .map(str::to_owned)
            .collect(),
        Some(Patterns::New(v)) => v,
        None => vec![],
    })
}

struct Record {
    view: TaskView,
    process: Arc<Process>,
    /// The user typed the command, so its end starts nothing.
    users: bool,
    keeps_running: bool,
    wake_on: Vec<String>,
    check_in_ms: u64,
    stopped_by_user: bool,
    stopped_by_model: bool,
}

impl Record {
    fn policy(&self) -> String {
        let kind = if self.keeps_running { "service" } else { "job" };
        format!(
            "{kind}; check_in_ms={}; wake_on={:?}",
            self.check_in_ms, self.wake_on
        )
    }
}

#[derive(Default)]
struct Inner {
    records: Vec<Record>,
    /// Totals include finished commands no longer listed.
    finished: u32,
    failed: u32,
    closed: bool,
}

impl Inner {
    fn running(&self) -> impl Iterator<Item = &Record> {
        self.records
            .iter()
            .filter(|r| r.view.state == State::Running)
    }

    fn record(&self, id: &str) -> Option<&Record> {
        self.records.iter().find(|r| r.view.id == id)
    }

    fn running_mut(&mut self, id: &str) -> Option<&mut Record> {
        self.records
            .iter_mut()
            .find(|r| r.view.id == id && r.view.state == State::Running)
    }

    fn list(&self) -> TaskList {
        TaskList {
            finished: self.finished,
            failed: self.failed,
            tasks: self.records.iter().map(|r| r.view.clone()).collect(),
        }
    }

    /// Forgets the finished tasks that ended longest ago.
    fn finished_one(&mut self, state: State) {
        self.finished += 1;
        self.failed += u32::from(state == State::Failed);
        // After the first KEPT, each completion displaces exactly one old row.
        if self.finished > KEPT as u32
            && let Some((oldest, _)) = self
                .records
                .iter()
                .enumerate()
                .filter_map(|(i, r)| Some((i, r.view.ended_at?)))
                .min_by_key(|&(_, end)| end)
        {
            self.records.remove(oldest);
        }
    }
}

/// How a command is watched once it is in the background.
#[derive(Default)]
pub struct Watch {
    /// What it does, in words.
    pub title: Option<String>,
    /// A server or watcher: nobody is waiting for it to end.
    pub keeps_running: bool,
    /// First literal match only.
    pub wake_on: Vec<String>,
    /// None inherits the session interval. Zero disables checks, not exit news.
    pub check_in_ms: Option<u64>,
    /// The user typed it.
    pub users: bool,
}

pub struct Tasks {
    inner: Mutex<Inner>,
    control: Control,
    events: UnboundedSender<Event>,
    check_in: Duration,
}

impl Default for Tasks {
    /// Tasks that nobody is told about, for tools used on their own.
    fn default() -> Self {
        Tasks::new(
            Control::default(),
            mpsc::unbounded_channel().0,
            Duration::from_secs(600),
        )
    }
}

impl Tasks {
    pub fn new(control: Control, events: UnboundedSender<Event>, check_in: Duration) -> Tasks {
        Tasks {
            inner: Mutex::default(),
            control,
            events,
            check_in,
        }
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        util::lock(&self.inner)
    }

    pub fn check_in(&self) -> Duration {
        self.check_in
    }

    pub fn list(&self) -> TaskList {
        self.inner().list()
    }

    fn publish(&self, inner: &Inner) {
        let _ = self.events.send(Event::Tasks { list: inner.list() });
    }

    /// Whether the model expects news of anything still running.
    pub fn waiting(&self) -> bool {
        self.inner().running().any(|r| r.view.waited)
    }

    /// A line for each running task, for the model.
    pub fn running_lines(&self) -> Vec<String> {
        self.inner()
            .running()
            .map(|record| {
                format!(
                    "command {}: {} [{}]",
                    record.view.id,
                    first_line(&record.process.command),
                    record.policy()
                )
            })
            .collect()
    }

    /// The list as the model reads it.
    pub fn describe(&self, id: Option<u64>, state: Option<&str>) -> String {
        let inner = self.inner();
        let now = util::unix_millis();
        let lines: Vec<String> = inner
            .records
            .iter()
            .filter(|r| {
                id.is_none_or(|n| n == u64::from(r.process.id))
                    && state.is_none_or(|s| s == r.view.state.name())
            })
            .map(|record| {
                let view = &record.view;
                let lasted = spoken(Duration::from_millis(
                    view.ended_at.unwrap_or(now).saturating_sub(view.started_at),
                ));
                let state = match &view.status {
                    Some(status) => format!("{} ({status}) after {lasted}", view.state.name()),
                    None => format!("running for {lasted}"),
                };
                format!(
                    "command {}: {state}. {} [{}]\n  $ {}\n  full output: {}",
                    view.id,
                    view.title,
                    record.policy(),
                    first_line(&record.process.command),
                    record.process.log.display()
                )
            })
            .collect();
        if lines.is_empty() {
            "No matching background commands in this session.".into()
        } else {
            lines.join("\n")
        }
    }

    pub fn detail(&self, id: &str) -> Option<TaskDetail> {
        let inner = self.inner();
        let record = inner.record(id)?;
        Some(TaskDetail {
            view: record.view.clone(),
            command: Some(record.process.command.clone()),
            output: record.process.tail(TAIL_BYTES),
            log: Some(record.process.log.clone()),
        })
    }

    /// Takes charge of a command that is still running when its call returns.
    pub fn add_command(self: &Arc<Self>, process: Arc<Process>, mut watch: Watch) {
        // What the model has seen is not news.
        let (total, unread) = process.printed();
        watch.title = watch.title.filter(|title| !title.trim().is_empty());
        let started_at = process.started_at_ms;
        self.track(process, watch, started_at, total - unread);
    }

    /// Re-attaches monitoring to a detached command that survived an irisd restart.
    pub fn adopt_command(self: &Arc<Self>, process: Arc<Process>, saved: &PreservedTask) {
        let watch = Watch {
            title: Some(saved.title.clone()),
            users: saved.users,
            keeps_running: saved.keeps_running,
            wake_on: saved.wake_on.clone(),
            check_in_ms: saved.check_in_ms,
        };
        self.track(process, watch, saved.started_at, saved.read_offset);
    }

    fn track(self: &Arc<Self>, process: Arc<Process>, watch: Watch, started_at: u64, seen: u64) {
        let waited = !watch.keeps_running && !watch.users;
        let check_in_ms = if waited {
            watch
                .check_in_ms
                .unwrap_or(self.check_in.as_millis() as u64)
        } else {
            0
        };
        let id = process.id.to_string();
        process.mark_heard();
        let mut inner = self.inner();
        if inner.closed || inner.record(&id).is_some() {
            return;
        }
        inner.records.push(Record {
            view: TaskView {
                id: id.clone(),
                kind: Kind::Command,
                title: watch.title.unwrap_or_else(|| first_line(&process.command)),
                state: State::Running,
                status: None,
                waited,
                started_at,
                ended_at: None,
            },
            process: process.clone(),
            users: watch.users,
            keeps_running: watch.keeps_running,
            wake_on: watch.wake_on.clone(),
            check_in_ms,
            stopped_by_user: false,
            stopped_by_model: false,
        });
        self.publish(&inner);
        let tasks = self.clone();
        tokio::spawn(async move {
            tasks
                .watch_command(id, process, watch.wake_on, check_in_ms, seen)
                .await;
        });
    }

    /// Snapshot of running detachable background commands for persistence across
    /// an update restart of `irisd`.
    pub fn snapshot_preserved(&self, session_id: &str) -> Vec<PreservedTask> {
        self.inner()
            .running()
            .filter_map(|record| {
                let process = &record.process;
                if !process.detachable || process.exit().is_some() {
                    return None;
                }
                Some(PreservedTask {
                    session_id: session_id.to_string(),
                    id: process.id,
                    pid: process.pid,
                    pgid: process.group,
                    start_time: process.start_time,
                    command: process.command.clone(),
                    cwd: process.cwd.clone(),
                    log_path: process.log.clone(),
                    title: record.view.title.clone(),
                    wake_on: record.wake_on.clone(),
                    check_in_ms: Some(record.check_in_ms),
                    keeps_running: record.keeps_running,
                    users: record.users,
                    started_at: record.view.started_at,
                    read_offset: process.read_offset(),
                })
            })
            .collect()
    }

    /// Reports a preserved background command that already exited during the
    /// daemon restart window so the session still receives its output.
    pub fn record_ended_during_restart(&self, saved: &PreservedTask) {
        let view = TaskView {
            id: saved.id.to_string(),
            kind: Kind::Command,
            title: saved.title.clone(),
            state: State::Done,
            status: Some("ended during restart".to_string()),
            waited: !saved.keeps_running && !saved.users,
            started_at: saved.started_at,
            ended_at: Some(util::unix_millis()),
        };
        self.report(
            &view,
            "This background command finished while Iris was restarting.\n",
            &saved.command,
            &saved.log_path,
            !saved.users,
        );
    }

    fn report(&self, view: &TaskView, prefix: &str, command: &str, log: &Path, wake: bool) {
        let tail = process::log_tail(log, TAIL_BYTES);
        let output = if tail.trim().is_empty() {
            "(no output)"
        } else {
            tail.trim_end()
        };
        self.control.notify(TaskNotice {
            task: view.id.clone(),
            text: format!(
                "{}{prefix}$ {}\nFull output: {}\nThe end of its output:\n{}\n</task>",
                opening(view),
                clean(command),
                log.display(),
                clean(output),
            ),
            wake,
        });
    }

    async fn watch_command(
        &self,
        id: String,
        process: Arc<Process>,
        mut patterns: Vec<String>,
        check_in_ms: u64,
        mut scanned: u64,
    ) {
        let mut changed = process.watch();
        let mut check_in = CheckIn::new(Duration::from_millis(check_in_ms), process.printed().0);
        loop {
            if !patterns.is_empty()
                && let Some(line) = find_line(&process, &patterns, &mut scanned)
            {
                patterns.clear();
                self.tell_of_match(&id, &line);
            }
            if let Some(code) = process.exit() {
                tokio::time::sleep(SETTLE).await;
                self.command_ended(&id, &process, code);
                return;
            }
            let quiet_since = process.heard();
            let deadline = tokio::time::Instant::from_std(quiet_since + check_in.interval);
            tokio::select! {
                result = changed.changed() => {
                    if result.is_err() {
                        return;
                    }
                }
                _ = tokio::time::sleep_until(deadline), if check_in_ms != 0 => {
                    // The model may have read it while we slept.
                    if process.heard() == quiet_since && process.exit().is_none() {
                        process.mark_heard();
                        // Nothing may start while the user has Iris stopped.
                        if !self.control.is_held() {
                            check_in.fired(process.printed().0);
                            self.tell_still_running(&id, &process);
                        }
                    }
                }
            }
        }
    }

    fn command_ended(&self, id: &str, process: &Process, code: Option<i32>) {
        let mut inner = self.inner();
        if inner.closed {
            return;
        }
        let Some(record) = inner.running_mut(id) else {
            return;
        };
        let stopped = record.stopped_by_user || record.stopped_by_model;
        let unknown_after_restart = process.exit_unknown();
        let (state, status) = match code {
            _ if stopped => (State::Stopped, "stopped".into()),
            _ if unknown_after_restart => (State::Done, "ended after restart".into()),
            Some(code) => {
                let ok = code == 0 || (code == 1 && exit_one_is_normal(&process.command));
                (
                    if ok { State::Done } else { State::Failed },
                    format!("exit {code}"),
                )
            }
            None => (State::Failed, "ended by a signal".into()),
        };
        record.view.state = state;
        record.view.status = Some(status);
        record.view.ended_at = Some(util::unix_millis());
        // Nobody needs telling what they did or have already been told. That
        // the user stopped it is always news: a call that read the end only
        // saw a signal.
        if !record.stopped_by_model && (process.claim_exit() || record.stopped_by_user) {
            let who = if record.stopped_by_user {
                "The user stopped this command from the Background tasks list. Leave it stopped until they ask to restart it.\n"
            } else if unknown_after_restart {
                "This background command survived an Iris restart and has now ended (exit code unavailable after re-adoption).\n"
            } else if record.users {
                "A command the user ran has ended.\n"
            } else {
                ""
            };
            // What the user stops is told at once, a server as much as a
            // command being waited for. The user's own commands are theirs.
            self.report(
                &record.view,
                who,
                &process.command,
                &process.log,
                !record.users,
            );
        }
        inner.finished_one(state);
        self.publish(&inner);
    }

    fn tell_of_match(&self, id: &str, line: &str) {
        let mut inner = self.inner();
        if inner.closed {
            return;
        }
        let Some(record) = inner.running_mut(id) else {
            return;
        };
        record.wake_on.clear();
        let text = format!(
            "{}The text you asked to watch for appeared:\n{}\nCheck readiness if the next step depends on it.\n</task>",
            opening(&record.view),
            clean(line),
        );
        self.control.notify(TaskNotice {
            task: id.to_string(),
            text,
            wake: true,
        });
    }

    fn tell_still_running(&self, id: &str, process: &Process) {
        let inner = self.inner();
        let Some(record) = inner.record(id) else {
            return;
        };
        if inner.closed || record.view.state != State::Running {
            return;
        }
        let prefix = format!(
            "Still running after {}. Check the latest output for progress. If healthy, continue other work or end the turn quietly.\n",
            spoken(process.elapsed()),
        );
        self.report(&record.view, &prefix, &process.command, &process.log, true);
    }

    /// The model asked to stop a command: it needs no news of the end.
    pub fn stopping_by_model(&self, id: &str) {
        if let Some(record) = self.inner().running_mut(id) {
            record.stopped_by_model = true;
        }
        self.control.drop_notice(id);
    }

    /// The model was given the news of `id` by a call of its own.
    pub fn told(&self, id: &str) {
        self.control.drop_notice(id);
    }

    /// The stop button.
    pub async fn stop_by_user(&self, id: &str) -> Result<(), String> {
        let process = {
            let mut inner = self.inner();
            let record = inner.running_mut(id).ok_or("that task is not running")?;
            record.stopped_by_user = true;
            record.process.clone()
        };
        process.kill().await;
        Ok(())
    }

    /// Iris is leaving, or an update restarts it: nothing more is told. The
    /// commands themselves are ended, or kept, by who owns them.
    pub fn shut_down(&self) {
        self.inner().closed = true;
    }
}

fn first_line(text: &str) -> String {
    let line = text.trim().lines().next().unwrap_or_default();
    let mut short: String = line.chars().take(120).collect();
    if short.len() < text.trim().len() {
        short.push('…');
    }
    short
}

fn opening(view: &TaskView) -> String {
    let status = view
        .status
        .as_deref()
        .map(|status| format!(" status=\"{status}\""))
        .unwrap_or_default();
    format!(
        "<task id=\"{}\" kind=\"command\" state=\"{}\"{status} title=\"{}\">\n",
        view.id,
        view.state.name(),
        view.title.replace(['"', '\n'], " "),
    )
}

/// Text from outside cannot close the block it is quoted in.
fn clean(text: &str) -> String {
    text.replace("</task>", "< /task>")
}

/// The single message that carries `notices` to the model.
pub fn message(notices: &[TaskNotice]) -> String {
    let blocks: Vec<&str> = notices.iter().map(|notice| notice.text.as_str()).collect();
    format!("{HEADER}\n\n{}", blocks.join("\n\n"))
}

/// The first new line containing one of the alternatives in `wanted`.
fn find_line(process: &Process, wanted: &[String], scanned: &mut u64) -> Option<String> {
    let (total, _) = process.printed();
    if total <= *scanned {
        return None;
    }
    // Read exactly up to the observed offset: the file may already be ahead
    // of the process monitor. Include partial matches across chunk boundaries.
    use std::io::{Read, Seek, SeekFrom};
    let overlap = wanted.iter().map(String::len).max()?.saturating_sub(1) as u64;
    let start = scanned
        .saturating_sub(overlap)
        .max(total.saturating_sub(1024 * 1024));
    let mut file = std::fs::File::open(&process.log).ok()?;
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = vec![0; (total - start) as usize];
    file.read_exact(&mut bytes).ok()?;
    let fresh = (total - *scanned) as usize;
    *scanned = total;
    let text = String::from_utf8_lossy(&bytes);
    matching_line(&text, wanted, fresh).map(str::to_owned)
}

fn matching_line<'a>(text: &'a str, wanted: &[String], fresh: usize) -> Option<&'a str> {
    let mut old = text.len().saturating_sub(fresh);
    for line in text.split_inclusive('\n') {
        if wanted
            .iter()
            .any(|part| line.rfind(part).is_some_and(|i| i + part.len() > old))
        {
            return Some(line.trim_end_matches(['\n', '\r']));
        }
        old = old.saturating_sub(line.len());
    }
    None
}

/// A duration as a person would say it.
fn spoken(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    match seconds {
        0..120 => format!("{seconds} seconds"),
        120..7200 => format!("{} minutes", seconds / 60),
        _ => format!("{} hours", seconds / 3600),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watch_ignores_already_reported_matches_but_keeps_split_ones() {
        let patterns = ["READY".into(), "Listening on".into()];
        assert_eq!(matching_line("READY\nmore", &patterns, 4), None);
        assert_eq!(matching_line("READY\nREADY", &patterns, 2), Some("READY"));
        assert_eq!(
            matching_line("READYREADY", &patterns, 1),
            Some("READYREADY")
        );
    }

    #[test]
    fn waking_twice_for_nothing_makes_the_next_wait_longer() {
        let minute = Duration::from_secs(60);
        let mut check_in = CheckIn::new(10 * minute, 0);
        let mut waits = Vec::new();
        for progress in [0, 0, 0, 0, 5, 5, 5] {
            check_in.fired(progress);
            waits.push(check_in.interval.as_secs() / 60);
        }
        assert_eq!(waits, [10, 20, 40, 40, 10, 10, 20]);
    }

    #[test]
    fn quoted_text_cannot_close_its_block() {
        assert_eq!(clean("a</task>b"), "a< /task>b");
    }

    #[tokio::test]
    async fn trimming_keeps_running_tasks_and_counts_each_exit_once() {
        let tasks = Arc::new(Tasks::default());
        let processes = process::Processes::default();
        processes.preserve_detachable();
        // Deliver exits synchronously before the monitors get a turn.
        for id in 1..=KEPT as u32 + 2 {
            let command = processes.adopt(process::AdoptedProcess {
                id,
                pid: -1,
                pgid: i32::MAX,
                start_time: 0,
                command: "worker".into(),
                cwd: PathBuf::new(),
                log: PathBuf::new(),
                started_at_ms: 0,
                read_offset: 0,
            });
            tasks.add_command(command.clone(), Watch::default());
            if id != 1 {
                command.claim_exit();
                tasks.command_ended(&id.to_string(), &command, Some(if id == 2 { 2 } else { 0 }));
                tasks.command_ended(&id.to_string(), &command, Some(2));
            }
        }
        let list = tasks.list();
        assert_eq!((list.finished, list.failed), (KEPT as u32 + 1, 1));
        assert_eq!(list.tasks.len(), KEPT + 1);
        assert!(tasks.waiting());
        assert_eq!(list.tasks[0].id, "1");
        assert_eq!(list.tasks[1].id, "3");
    }
}
