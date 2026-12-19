//! A session: an append-only record on disk and the history replayed from it.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::home::{self, Home};
use crate::message::{Entry, Protocol};
use crate::provider::{ToolSpec, Usage};
use crate::util;

const FORMAT_VERSION: u32 = 1;
pub const UNFINISHED_TOOL: &str = "Not completed: Iris exited while this tool call was pending.";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Meta {
    pub version: u32,
    pub id: String,
    pub created: u64,
    pub cwd: PathBuf,
    pub no_folder: bool,
    /// Generated once and sent unchanged with every request.
    pub system: String,
    /// Generated once and sent unchanged with every request.
    pub tools: Vec<ToolSpec>,
    pub instructions: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Record {
    Meta(Meta),
    Entry {
        #[serde(default)]
        id: u64,
        #[serde(default)]
        at: u64,
        entry: Entry,
    },
    Compaction {
        history: Vec<Entry>,
        /// The id of the first replacement entry.
        #[serde(default)]
        id: u64,
        #[serde(default)]
        at: u64,
    },
    /// Drops the entry with this id and everything after it.
    Rewind {
        before: u64,
    },
    Instructions {
        text: String,
    },
    /// Appended when a newer Iris version adds built-in tools to an existing session.
    Tools {
        tools: Vec<ToolSpec>,
    },
    /// Appended when configured models change so existing sessions learn about them
    /// once without mutating their cached system prompt.
    Models {
        models: Vec<(String, String, Option<String>)>,
    },
    Usage {
        protocol: Protocol,
        model: String,
        input: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        cached: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        cache_write: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        cache_miss: Option<crate::provider::CacheMiss>,
        output: u64,
        /// False for requests that say nothing about how full the context is.
        context: bool,
    },
}

/// When an entry was written, and the number that names it for good.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    pub id: u64,
    pub at: u64,
}

/// A history entry with its stamp, as interfaces see it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Stamped {
    pub id: u64,
    pub at: u64,
    pub entry: Entry,
}

/// Every token a conversation has used: all its requests, those for
/// compaction and search included.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Spent {
    pub input: u64,
    /// Of `input`, how many were read from the service's cache.
    pub cached: u64,
    pub output: u64,
}

impl Spent {
    pub fn add(&mut self, input: u64, cached: u64, output: u64) {
        self.input += input;
        self.cached += cached;
        self.output += output;
    }
}

/// What the subagents of a conversation used, from the records versions before 1.2.0 kept of them.
fn delegated(home: &Home, id: &str) -> Spent {
    let mut spent = Spent::default();
    let Ok(entries) = fs::read_dir(home.sessions().join(id).join("agents")) else {
        return spent;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path
            .extension()
            .is_some_and(|extension| extension == "jsonl")
            && let Ok(replay) = Replay::read(&path)
        {
            let theirs = replay.spent;
            spent.add(theirs.input, theirs.cached, theirs.output);
        }
    }
    spent
}

/// Replays a record's history without locking or changing it. After it come
/// how many tokens the history took in the last request that was made of it
/// (0 if none has been made since it was last cut or compacted), and every
/// token the conversation has used.
pub fn read_history(home: &Home, id: &str) -> io::Result<(Meta, Vec<Stamped>, u64, Spent)> {
    let replay = Replay::read(&record_path(home, id))?;
    let state = replay.state;
    let history = stamped(&state.stamps, state.history);
    let mut spent = delegated(home, id);
    let own = replay.spent;
    spent.add(own.input, own.cached, own.output);
    Ok((replay.meta, history, state.last_input_tokens, spent))
}

fn stamped(stamps: &[Stamp], entries: impl IntoIterator<Item = Entry>) -> Vec<Stamped> {
    stamps
        .iter()
        .zip(entries)
        .map(|(&Stamp { id, at }, entry)| Stamped { id, at, entry })
        .collect()
}

#[derive(Debug)]
struct State {
    history: Vec<Entry>,
    /// One per history entry.
    stamps: Vec<Stamp>,
    next_id: u64,
    /// The instruction files as the model last heard them.
    instructions: String,
    /// The configured models as this session last heard them.
    known_models: Vec<(String, String, Option<String>)>,
    /// Requests sent so far; new user-side entries carry this number.
    requests: u64,
    last_input_tokens: u64,
}

impl State {
    fn new() -> Self {
        Self {
            history: Vec::new(),
            stamps: Vec::new(),
            next_id: 1,
            instructions: String::new(),
            known_models: Vec::new(),
            requests: 0,
            last_input_tokens: 0,
        }
    }

    fn push(&mut self, stamp: Stamp, entry: Entry) {
        self.next_id = self.next_id.max(stamp.id + 1);
        self.stamps.push(stamp);
        self.history.push(entry);
    }

    fn compact(&mut self, id: u64, at: u64, history: Vec<Entry>) {
        let end = id + history.len() as u64;
        self.stamps = (id..end).map(|id| Stamp { id, at }).collect();
        self.next_id = self.next_id.max(end);
        self.history = history;
        self.last_input_tokens = 0;
    }

    fn position(&self, id: u64) -> Option<usize> {
        self.stamps.iter().position(|stamp| stamp.id == id)
    }

    fn truncate(&mut self, end: usize) {
        self.stamps.truncate(end);
        self.history.truncate(end);
        self.last_input_tokens = 0;
    }
}

struct Replay {
    meta: Meta,
    state: State,
    spent: Spent,
    /// The bytes that form complete lines, and the length of the file.
    complete: usize,
    length: usize,
}

impl Replay {
    fn read(path: &std::path::Path) -> io::Result<Replay> {
        let text = fs::read(path)?;
        // A line without its newline was only half written.
        let complete = text
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map_or(0, |end| end + 1);
        let mut meta = None;
        let mut state = State::new();
        let mut spent = Spent::default();
        for (number, line) in text[..complete].split(|byte| *byte == b'\n').enumerate() {
            if line.is_empty() {
                continue;
            }
            let record: Record = serde_json::from_slice(line).map_err(|error| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{} line {}: {error}", path.display(), number + 1),
                )
            })?;
            match record {
                Record::Meta(found) => {
                    if found.version != FORMAT_VERSION {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("unsupported session version {}", found.version),
                        ));
                    }
                    state.instructions = found.instructions.clone();
                    state.known_models = crate::prompt::parse_models_from_system(&found.system);
                    meta = Some(found);
                }
                Record::Entry { id, at, entry } => {
                    state.requests = state
                        .requests
                        .max(entry.batch().map_or(0, |batch| batch + 1));
                    state.push(Stamp { id, at }, entry);
                }
                Record::Compaction { history, id, at } => state.compact(id, at, history),
                Record::Rewind { before } => {
                    if let Some(end) = state.position(before) {
                        state.truncate(end);
                    }
                }
                Record::Instructions { text } => state.instructions = text,
                Record::Tools { tools } => {
                    if let Some(found) = meta.as_mut() {
                        found.tools = tools;
                    }
                    state.last_input_tokens = 0;
                    retire_thinking(&mut state.history);
                }
                Record::Models { models } => state.known_models = models,
                Record::Usage {
                    input,
                    cached,
                    output,
                    context,
                    ..
                } => {
                    spent.add(input, cached.unwrap_or_default(), output);
                    state.requests += 1;
                    if context {
                        state.last_input_tokens = input + output;
                    }
                }
            }
        }
        let meta = meta.ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "the session has no header")
        })?;
        // Old sessions wrapped objectives in instructions to keep looping and call a retired tool.
        // Keep the original request visible, without replaying those instructions or changing IDs.
        for entry in &mut state.history {
            if let Entry::User { kind, text, .. } = entry
                && *kind == crate::message::UserKind::LegacyGoal
            {
                *kind = if text.starts_with("<goal>") {
                    crate::message::UserKind::Input
                } else {
                    crate::message::UserKind::Notice
                };
                if let Some((_, body)) = text.split_once("<goal>\n")
                    && let Some((objective, _)) = body.rsplit_once("\n</goal>")
                {
                    *text = objective.to_owned();
                }
            }
        }
        Ok(Replay {
            meta,
            state,
            spent,
            complete,
            length: text.len(),
        })
    }
}

/// Marks a session as in use by this process until dropped.
#[derive(Debug)]
struct Lock {
    path: PathBuf,
}

impl Lock {
    fn acquire(path: PathBuf) -> io::Result<Lock> {
        for _ in 0..2 {
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut file) => {
                    write!(file, "{}", std::process::id())?;
                    return Ok(Lock { path });
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    let owner = fs::read_to_string(&path)
                        .ok()
                        .and_then(|text| text.trim().parse::<i32>().ok());
                    // Signal 0 only asks whether the process exists.
                    if owner.is_some_and(|pid| unsafe { libc::kill(pid, 0) } == 0) {
                        return Err(io::Error::new(
                            io::ErrorKind::ResourceBusy,
                            "this session is open in another Iris process",
                        ));
                    }
                    fs::remove_file(&path)?;
                }
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::other("could not lock the session"))
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[derive(Debug)]
pub struct Session {
    pub meta: Meta,
    state: State,
    file: File,
    dir: PathBuf,
    home: Home,
    _lock: Lock,
}

pub struct NewSession {
    /// `None` creates a No Folder workspace.
    pub cwd: Option<PathBuf>,
    pub tools: Vec<ToolSpec>,
}

impl Session {
    pub fn create(home: &Home, new: NewSession) -> io::Result<Session> {
        Self::create_with_extra(home, new, None)
    }

    pub fn create_with_extra(
        home: &Home,
        mut new: NewSession,
        extra_system: Option<&str>,
    ) -> io::Result<Session> {
        home.ensure()?;
        let id = util::new_id();
        let created = util::unix_seconds();
        let (cwd, no_folder) = match new.cwd {
            Some(cwd) => (fs::canonicalize(cwd)?, false),
            None => {
                let dir = home
                    .workspaces()
                    .join(format!("{}-{id}", util::date_from_unix(created)));
                home::create_private_dir(&dir)?;
                (fs::canonicalize(dir)?, true)
            }
        };
        let instructions = crate::prompt::load_instructions(&cwd);
        let skills = crate::skills::list(home, &cwd);
        if skills.is_empty() {
            new.tools.retain(|tool| tool.name != "skill");
        }
        let codex = new.tools.iter().any(|tool| tool.name == "apply_patch");
        let desktop =
            extra_system.is_some() && new.tools.iter().any(|tool| tool.name == "spawn_session");
        let mut system = crate::prompt::prompt_for(&cwd, no_folder, &instructions, codex, desktop)
            + &crate::skills::prompt_section(&skills);
        if let Some(extra) = extra_system {
            system.push_str(extra);
        }
        let meta = Meta {
            version: FORMAT_VERSION,
            system,
            id: id.clone(),
            created,
            cwd,
            no_folder,
            tools: new.tools,
            instructions: instructions.clone(),
        };
        let lock = Lock::acquire(home.run().join(format!("{id}.lock")))?;
        let dir = home.sessions().join(&id);
        let file = create_record(home, &id)?;
        let known_models = crate::prompt::parse_models_from_system(&meta.system);
        let mut session = Session {
            meta: meta.clone(),
            state: State {
                instructions,
                known_models,
                ..State::new()
            },
            file,
            dir,
            home: home.clone(),
            _lock: lock,
        };
        session.write(&Record::Meta(meta))?;
        Ok(session)
    }

    pub fn open(home: &Home, id: &str) -> io::Result<Session> {
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid session id",
            ));
        }
        home.ensure()?;
        let path = record_path(home, id);
        let lock = Lock::acquire(home.run().join(format!("{id}.lock")))?;
        let replay = Replay::read(&path)?;
        let file = OpenOptions::new().append(true).open(&path)?;
        if replay.complete < replay.length {
            file.set_len(replay.complete as u64)?;
        }
        let mut session = Session {
            dir: home.sessions().join(id),
            meta: replay.meta,
            state: replay.state,
            file,
            home: home.clone(),
            _lock: lock,
        };
        home::create_private_dir(&session.outputs_dir())?;
        session.close_pending_calls(UNFINISHED_TOOL)?;
        Ok(session)
    }

    /// A new session that starts as a copy of another, up to but not
    /// including the entry `before`. The system and tool dialect are copied;
    /// the agent enforces the child's permissions independently of wire tools.
    pub fn fork(home: &Home, source: &str, before: Option<u64>) -> io::Result<String> {
        let replay = Replay::read(&record_path(home, source))?;
        let state = replay.state;
        // Up to `before`, whether or not that entry has been written yet.
        let end = match before {
            Some(before) => state.stamps.partition_point(|stamp| stamp.id < before),
            None => state.history.len(),
        };
        let id = util::new_id();
        let mut meta = replay.meta;
        meta.id = id.clone();
        meta.created = util::unix_seconds();
        meta.instructions = state.instructions;
        let mut file = create_record(home, &id)?;
        let mut write = |record: &Record| file.write_all(&util::json_line(record)?);
        let system_models = crate::prompt::parse_models_from_system(&meta.system);
        write(&Record::Meta(meta))?;
        if !state.known_models.is_empty() && state.known_models != system_models {
            write(&Record::Models {
                models: state.known_models,
            })?;
        }
        for (Stamp { id, at }, entry) in state.stamps.into_iter().zip(state.history).take(end) {
            write(&Record::Entry { id, at, entry })?;
        }
        Ok(id)
    }

    /// The id of the most recently written session.
    pub fn latest(home: &Home) -> Option<String> {
        fs::read_dir(home.sessions())
            .ok()?
            .filter_map(Result::ok)
            .filter_map(|file| {
                let path = file.path();
                if path.extension()? != "jsonl" {
                    return None;
                }
                let modified = file.metadata().ok()?.modified().ok()?;
                Some((modified, path.file_stem()?.to_str()?.to_string()))
            })
            .max()
            .map(|(_, id)| id)
    }

    pub fn id(&self) -> &str {
        &self.meta.id
    }

    pub fn history(&self) -> &[Entry] {
        &self.state.history
    }

    pub fn home(&self) -> &Home {
        &self.home
    }

    /// The conversation's own folder.
    pub fn dir(&self) -> &std::path::Path {
        &self.dir
    }

    /// The id the next history entry will get.
    pub fn next_id(&self) -> u64 {
        self.state.next_id
    }

    pub fn outputs_dir(&self) -> PathBuf {
        self.dir.join("outputs")
    }

    pub fn instructions(&self) -> &str {
        &self.state.instructions
    }

    pub fn known_models(&self) -> &[(String, String, Option<String>)] {
        &self.state.known_models
    }

    pub fn set_known_models(
        &mut self,
        models: Vec<(String, String, Option<String>)>,
    ) -> io::Result<()> {
        self.write(&Record::Models {
            models: models.clone(),
        })?;
        self.state.known_models = models;
        Ok(())
    }

    pub fn last_input_tokens(&self) -> u64 {
        self.state.last_input_tokens
    }

    /// The batch for user-side entries appended now.
    pub fn batch(&self) -> u64 {
        self.state.requests
    }

    /// Call right before a request goes out: what it contains is now fixed.
    pub fn mark_sent(&mut self) -> u64 {
        self.state.requests += 1;
        self.state.requests
    }

    /// The history with each entry's id and time.
    pub fn stamped(&self) -> Vec<Stamped> {
        stamped(&self.state.stamps, self.history().iter().cloned())
    }

    pub fn append(&mut self, entry: Entry) -> io::Result<Stamped> {
        let id = self.next_id();
        let at = util::unix_millis();
        self.write(&Record::Entry {
            id,
            at,
            entry: entry.clone(),
        })?;
        self.state.push(Stamp { id, at }, entry.clone());
        Ok(Stamped { id, at, entry })
    }

    /// Forgets the entry `before` and all that followed. Old records stay in
    /// the file.
    pub fn rewind(&mut self, before: u64) -> io::Result<()> {
        let Some(end) = self.state.position(before) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "that message is no longer in the conversation",
            ));
        };
        self.write(&Record::Rewind { before })?;
        self.state.truncate(end);
        Ok(())
    }

    /// The one rewrite of history. Old records stay in the file.
    pub fn compact(&mut self, history: Vec<Entry>) -> io::Result<()> {
        let (id, at) = (self.next_id(), util::unix_millis());
        self.write(&Record::Compaction {
            history: history.clone(),
            id,
            at,
        })?;
        self.state.compact(id, at, history);
        Ok(())
    }

    pub fn set_instructions(&mut self, text: String) -> io::Result<()> {
        self.write(&Record::Instructions { text: text.clone() })?;
        self.state.instructions = text;
        Ok(())
    }

    /// Reconcile the active client, role and model with the frozen MCP catalog.
    /// A changed tool prefix invalidates signatures and previous token estimates.
    pub fn sync_builtin_tools(&mut self, expected: &[ToolSpec]) -> io::Result<Vec<String>> {
        if self.meta.tools.is_empty() {
            return Ok(Vec::new());
        }
        let mut tools = expected.to_vec();
        tools.extend(
            self.meta
                .tools
                .iter()
                .filter(|t| {
                    if expected.is_empty() {
                        !crate::tools::REMOVED.contains(&t.name.as_str())
                    } else {
                        t.name.starts_with("mcp__")
                    }
                })
                .cloned(),
        );
        let added = expected
            .iter()
            .filter(|t| !self.meta.tools.iter().any(|old| old.name == t.name))
            .map(|t| t.name.clone())
            .collect();
        if tools != self.meta.tools {
            self.write(&Record::Tools {
                tools: tools.clone(),
            })?;
            self.meta.tools = tools;
            self.state.last_input_tokens = 0;
            retire_thinking(&mut self.state.history);
        }
        Ok(added)
    }

    pub fn record_usage(
        &mut self,
        protocol: Protocol,
        model: &str,
        usage: Usage,
        context: bool,
    ) -> io::Result<()> {
        let (input, output) = (usage.input, usage.output);
        if context {
            self.state.last_input_tokens = input + output;
        }
        if let Err(error) = crate::usage::record(
            &self.home,
            util::unix_millis(),
            protocol.name(),
            model,
            usage,
        ) {
            eprintln!("iris: cannot record token use: {error}");
        }
        self.write(&Record::Usage {
            protocol,
            model: model.to_string(),
            input,
            cached: usage.cache_read_reported.then_some(usage.cached),
            cache_write: usage.cache_write,
            cache_miss: usage.cache_miss,
            output,
            context,
        })
    }

    /// Every tool call must have a result before the next request.
    pub fn close_pending_calls(&mut self, output: &str) -> io::Result<()> {
        let mut pending: Vec<(String, String)> = Vec::new();
        for entry in self.history() {
            match entry {
                Entry::Assistant(reply) => pending.extend(
                    reply
                        .tool_calls()
                        .map(|call| (call.id.clone(), call.name.clone())),
                ),
                Entry::ToolResult { call_id, .. } => pending.retain(|(id, _)| id != call_id),
                Entry::User { .. } => {}
            }
        }
        for (call_id, name) in pending {
            let batch = self.batch();
            self.append(Entry::ToolResult {
                call_id,
                name,
                output: output.to_string(),
                is_error: true,
                batch,
                images: Vec::new(),
            })?;
        }
        Ok(())
    }

    fn write(&mut self, record: &Record) -> io::Result<()> {
        self.file.write_all(&util::json_line(record)?)
    }
}

/// Thinking signed before the tool list changed is not sent again.
fn retire_thinking(history: &mut [Entry]) {
    for entry in history {
        if let Entry::Assistant(reply) = entry {
            reply.retire_thinking();
        }
    }
}

fn record_path(home: &Home, id: &str) -> PathBuf {
    home.sessions().join(format!("{id}.jsonl"))
}

fn create_record(home: &Home, id: &str) -> io::Result<File> {
    home::create_private_dir(&home.sessions().join(id).join("outputs"))?;
    OpenOptions::new()
        .append(true)
        .create_new(true)
        .mode(0o600)
        .open(record_path(home, id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn dummy_tool(name: &str) -> ToolSpec {
        ToolSpec {
            name: name.into(),
            description: format!("tool {name}"),
            parameters: json!({"type": "object"}),
        }
    }

    #[test]
    fn old_objectives_reopen_without_loop_instructions_or_tools() -> io::Result<()> {
        use crate::message::UserKind;
        let dir = tempfile::tempdir()?;
        let home = Home::new(dir.path());
        let mut session = Session::create(
            &home,
            NewSession {
                cwd: None,
                tools: vec![dummy_tool("update_goal"), dummy_tool("read_file")],
            },
        )?;
        for prefix in ["", "Continue.\n\n"] {
            session.append(Entry::User {
                kind: UserKind::LegacyGoal,
                text: format!("{prefix}<goal>\nReview this\n</goal>\n\nCall update_goal"),
                batch: 0,
                images: vec![],
            })?;
        }
        let id = session.id().to_owned();
        drop(session);
        let mut session = Session::open(&home, &id)?;
        session.sync_builtin_tools(&[])?;
        assert_eq!(session.meta.tools, [dummy_tool("read_file")]);
        let [
            Entry::User {
                kind: UserKind::Input,
                text,
                ..
            },
            Entry::User {
                kind: UserKind::Notice,
                text: next,
                ..
            },
        ] = session.history()
        else {
            panic!("unexpected history")
        };
        assert_eq!(text, "Review this");
        assert_eq!(next, text);
        Ok(())
    }

    #[test]
    fn rewind_after_compaction_preserves_stamps_and_next_id_on_reopen() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let home = Home::new(dir.path());
        let mut session = Session::create(
            &home,
            NewSession {
                cwd: None,
                tools: vec![],
            },
        )?;
        let entry = Entry::ToolResult {
            call_id: "call".into(),
            name: "test".into(),
            output: "ok".into(),
            is_error: false,
            batch: 0,
            images: vec![],
        };
        session.append(entry.clone())?;
        session.compact(vec![entry.clone(), entry.clone()])?;
        session.rewind(3)?;
        assert_eq!(session.append(entry)?.id, 4);
        let id = session.id().to_owned();
        let history = session.stamped();
        assert_eq!(history[0].id, 2);
        assert_eq!(read_history(&home, &id)?.1, history);
        drop(session);
        let reopened = Session::open(&home, &id)?;
        assert_eq!(reopened.stamped(), history);
        assert_eq!(reopened.next_id(), 5);
        Ok(())
    }

    #[test]
    fn new_tools_retire_the_thinking_signed_before_them() {
        use crate::message::{Assistant, Block, StopReason};

        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().to_path_buf());
        let project = dir.path().join("project");
        fs::create_dir(&project).unwrap();
        let initial = vec![dummy_tool("read_file")];
        let mut session = Session::create(
            &home,
            NewSession {
                cwd: Some(project),
                tools: initial.clone(),
            },
        )
        .unwrap();
        let id = session.id().to_string();
        for protocol in [Protocol::Anthropic, Protocol::OpenaiResponses] {
            session
                .append(Entry::Assistant(Assistant {
                    protocol,
                    model: "m".into(),
                    blocks: vec![
                        Block::thinking("plan", Some(json!({"signature": "s"}))),
                        Block::text("ok", None),
                    ],
                    stop: StopReason::EndTurn,
                    interrupted: false,
                    effort: None,
                    metrics: None,
                }))
                .unwrap();
        }
        let signed = |session: &Session| -> Vec<bool> {
            session
                .history()
                .iter()
                .map(|entry| match entry {
                    Entry::Assistant(reply) => reply.blocks[0].raw.is_some(),
                    _ => false,
                })
                .collect()
        };
        session.sync_builtin_tools(&initial).unwrap();
        assert_eq!(signed(&session), [true, true], "nothing changed");
        let upgraded = vec![dummy_tool("read_file"), dummy_tool("view_image")];
        session.sync_builtin_tools(&upgraded).unwrap();
        assert_eq!(signed(&session), [false, true]);
        drop(session);
        let reopened = Session::open(&home, &id).unwrap();
        assert_eq!(signed(&reopened), [false, true]);
    }

    #[test]
    fn sync_builtin_tools_appends_missing_tools_and_is_noop_when_current() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().to_path_buf());
        let project = dir.path().join("project");
        fs::create_dir(&project).unwrap();

        let initial = vec![dummy_tool("read_file"), dummy_tool("spawn_session")];
        let mut session = Session::create(
            &home,
            NewSession {
                cwd: Some(project),
                tools: initial.clone(),
            },
        )
        .unwrap();
        let id = session.id().to_string();

        // Same version: no-op, file size does not grow.
        let size_before = fs::metadata(record_path(&home, &id)).unwrap().len();
        assert!(session.sync_builtin_tools(&initial).unwrap().is_empty());
        assert_eq!(
            fs::metadata(record_path(&home, &id)).unwrap().len(),
            size_before
        );

        // Newer version adds tools: appended in order, persisted, and inherited by reopen/fork.
        let upgraded = vec![
            dummy_tool("read_file"),
            dummy_tool("spawn_session"),
            dummy_tool("update_session_meta"),
            dummy_tool("delete_session"),
            dummy_tool("cron_create"),
        ];
        let added = session.sync_builtin_tools(&upgraded).unwrap();
        assert_eq!(
            added,
            vec!["update_session_meta", "delete_session", "cron_create"]
        );
        drop(session);

        let reopened = Session::open(&home, &id).unwrap();
        let names: Vec<&str> = reopened
            .meta
            .tools
            .iter()
            .map(|t| t.name.as_str())
            .collect();
        assert_eq!(
            names,
            vec![
                "read_file",
                "spawn_session",
                "update_session_meta",
                "delete_session",
                "cron_create",
            ]
        );
        drop(reopened);

        let forked_id = Session::fork(&home, &id, None).unwrap();
        let forked = Session::open(&home, &forked_id).unwrap();
        assert!(forked.meta.tools.iter().any(|t| t.name == "delete_session"));
    }
}
