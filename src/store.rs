//! A session: an append-only record on disk and the history replayed from it.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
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
        /// Of `input`; absent in records written before it was kept.
        #[serde(default)]
        cached: u64,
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

/// What the subagents of a conversation used, from their records.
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
/// token the conversation and its subagents have used.
pub fn read_history(home: &Home, id: &str) -> io::Result<(Meta, Vec<Stamped>, u64, Spent)> {
    let replay = Replay::read(&record_path(home, id))?;
    let history = replay
        .stamps
        .iter()
        .zip(replay.history)
        .map(|(stamp, entry)| Stamped {
            id: stamp.id,
            at: stamp.at,
            entry,
        })
        .collect();
    let mut spent = delegated(home, id);
    let own = replay.spent;
    spent.add(own.input, own.cached, own.output);
    Ok((replay.meta, history, replay.last_input_tokens, spent))
}

struct Replay {
    meta: Meta,
    history: Vec<Entry>,
    stamps: Vec<Stamp>,
    next_id: u64,
    instructions: String,
    known_models: Vec<(String, String, Option<String>)>,
    requests: u64,
    last_input_tokens: u64,
    spent: Spent,
    /// The bytes that form complete lines, and the length of the file.
    complete: usize,
    length: usize,
}

impl Replay {
    fn read(path: &std::path::Path) -> io::Result<Replay> {
        let mut text = Vec::new();
        File::open(path)?.read_to_end(&mut text)?;
        // A line without its newline was only half written.
        let complete = text
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map_or(0, |end| end + 1);
        let mut meta = None;
        let mut history = Vec::new();
        let mut stamps: Vec<Stamp> = Vec::new();
        let mut next_id = 1;
        let mut instructions = String::new();
        let mut known_models = Vec::new();
        let mut requests = 0;
        let mut last_input_tokens = 0;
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
                    instructions = found.instructions.clone();
                    known_models = crate::prompt::parse_models_from_system(&found.system);
                    meta = Some(found);
                }
                Record::Entry { id, at, entry } => {
                    requests = requests.max(entry.batch().map_or(0, |batch| batch + 1));
                    next_id = next_id.max(id + 1);
                    stamps.push(Stamp { id, at });
                    history.push(entry);
                }
                Record::Compaction {
                    history: replaced,
                    id,
                    at,
                } => {
                    stamps = (0..replaced.len() as u64)
                        .map(|offset| Stamp {
                            id: id + offset,
                            at,
                        })
                        .collect();
                    next_id = next_id.max(id + replaced.len() as u64);
                    history = replaced;
                    last_input_tokens = 0;
                }
                Record::Rewind { before } => {
                    if let Some(end) = stamps.iter().position(|stamp| stamp.id == before) {
                        stamps.truncate(end);
                        history.truncate(end);
                        last_input_tokens = 0;
                    }
                }
                Record::Instructions { text } => instructions = text,
                Record::Tools { tools } => {
                    if let Some(found) = meta.as_mut() {
                        found.tools = tools;
                    }
                    retire_thinking(&mut history);
                }
                Record::Models { models } => known_models = models,
                Record::Usage {
                    input,
                    cached,
                    output,
                    context,
                    ..
                } => {
                    spent.add(input, cached, output);
                    requests += 1;
                    if context {
                        last_input_tokens = input + output;
                    }
                }
            }
        }
        let meta = meta.ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "the session has no header")
        })?;
        Ok(Replay {
            meta,
            history,
            stamps,
            next_id,
            instructions,
            known_models,
            requests,
            last_input_tokens,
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
    file: File,
    dir: PathBuf,
    home: Home,
    /// Token use recorded by this process, by model.
    spent: Vec<(Protocol, String, Usage)>,
    _lock: Lock,
}

/// What a subagent's record starts with.
pub struct SubagentSession<'a> {
    /// The folder of the conversation that starts it.
    pub parent: &'a std::path::Path,
    pub cwd: PathBuf,
    pub no_folder: bool,
    pub system: String,
    pub tools: Vec<ToolSpec>,
    pub instructions: String,
    /// What it starts with: the whole conversation for a fork.
    pub history: Vec<Entry>,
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
        new: NewSession,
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
        let codex = new.tools.iter().any(|tool| tool.name == "apply_patch");
        let mut system = crate::prompt::prompt_for(&cwd, no_folder, &instructions, codex)
            + &crate::skills::prompt_section(&skills);
        if let Some(extra) = extra_system
            && !extra.is_empty()
        {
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
        home::create_private_dir(&dir.join("outputs"))?;
        let file = OpenOptions::new()
            .append(true)
            .create_new(true)
            .mode(0o600)
            .open(record_path(home, &id))?;
        let known_models = crate::prompt::parse_models_from_system(&meta.system);
        let mut session = Session {
            meta: meta.clone(),
            history: Vec::new(),
            stamps: Vec::new(),
            next_id: 1,
            instructions,
            known_models,
            requests: 0,
            last_input_tokens: 0,
            file,
            dir,
            home: home.clone(),
            spent: Vec::new(),
            _lock: lock,
        };
        session.write(&Record::Meta(meta))?;
        Ok(session)
    }

    /// A record kept inside another conversation's folder, so it is not listed.
    pub fn subagent(new: SubagentSession<'_>) -> io::Result<Session> {
        let home = Home::new(
            new.parent
                .parent()
                .and_then(std::path::Path::parent)
                .ok_or_else(|| io::Error::other("the conversation has no data folder"))?,
        );
        let id = util::new_id();
        let agents = new.parent.join("agents");
        let dir = agents.join(&id);
        home::create_private_dir(&dir.join("outputs"))?;
        let meta = Meta {
            version: FORMAT_VERSION,
            id: id.clone(),
            created: util::unix_seconds(),
            cwd: new.cwd,
            no_folder: new.no_folder,
            system: new.system,
            tools: new.tools,
            instructions: new.instructions.clone(),
        };
        let lock = Lock::acquire(dir.join("lock"))?;
        let file = OpenOptions::new()
            .append(true)
            .create_new(true)
            .mode(0o600)
            .open(agents.join(format!("{id}.jsonl")))?;
        let known_models = crate::prompt::parse_models_from_system(&meta.system);
        let mut session = Session {
            meta: meta.clone(),
            history: Vec::new(),
            stamps: Vec::new(),
            next_id: 1,
            instructions: new.instructions,
            known_models,
            requests: 0,
            last_input_tokens: 0,
            file,
            dir,
            home,
            spent: Vec::new(),
            _lock: lock,
        };
        session.write(&Record::Meta(meta))?;
        // New entries join the last batch of what it starts with, so the
        // task is sent as part of the same user message.
        let batch = new.history.iter().rev().find_map(Entry::batch).unwrap_or(0);
        for entry in new.history {
            session.append(entry)?;
        }
        session.requests = batch;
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
            history: replay.history,
            stamps: replay.stamps,
            next_id: replay.next_id,
            instructions: replay.instructions,
            known_models: replay.known_models,
            requests: replay.requests,
            last_input_tokens: replay.last_input_tokens,
            file,
            home: home.clone(),
            spent: Vec::new(),
            _lock: lock,
        };
        home::create_private_dir(&session.outputs_dir())?;
        session.close_pending_calls(UNFINISHED_TOOL)?;
        Ok(session)
    }

    /// A new session that starts as a copy of another, up to but not
    /// including the entry `before`. The system prompt and tools stay the same,
    /// so what the model already saw is sent unchanged.
    pub fn fork(home: &Home, source: &str, before: Option<u64>) -> io::Result<String> {
        let replay = Replay::read(&record_path(home, source))?;
        let end = match before {
            Some(before) => replay
                .stamps
                .iter()
                .position(|stamp| stamp.id == before)
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        "that message is no longer in the conversation",
                    )
                })?,
            None => replay.history.len(),
        };
        let id = util::new_id();
        let mut meta = replay.meta;
        meta.id = id.clone();
        meta.created = util::unix_seconds();
        meta.instructions = replay.instructions;
        home::create_private_dir(&home.sessions().join(&id).join("outputs"))?;
        let mut file = OpenOptions::new()
            .append(true)
            .create_new(true)
            .mode(0o600)
            .open(record_path(home, &id))?;
        let mut write = |record: &Record| -> io::Result<()> {
            let mut line = serde_json::to_vec(record)?;
            line.push(b'\n');
            file.write_all(&line)
        };
        let system_models = crate::prompt::parse_models_from_system(&meta.system);
        write(&Record::Meta(meta))?;
        if !replay.known_models.is_empty() && replay.known_models != system_models {
            write(&Record::Models {
                models: replay.known_models,
            })?;
        }
        for (stamp, entry) in replay.stamps.iter().zip(replay.history).take(end) {
            write(&Record::Entry {
                id: stamp.id,
                at: stamp.at,
                entry,
            })?;
        }
        Ok(id)
    }

    /// Forks a session using an explicit history snapshot (e.g. the clean
    /// prefix already sent to the model while a tool call is still in flight).
    pub fn fork_with_history(
        home: &Home,
        source: &str,
        history: Vec<Entry>,
        instructions: String,
    ) -> io::Result<String> {
        let replay = Replay::read(&record_path(home, source))?;
        let id = util::new_id();
        let mut meta = replay.meta;
        meta.id = id.clone();
        meta.created = util::unix_seconds();
        meta.instructions = instructions;
        home::create_private_dir(&home.sessions().join(&id).join("outputs"))?;
        let mut file = OpenOptions::new()
            .append(true)
            .create_new(true)
            .mode(0o600)
            .open(record_path(home, &id))?;
        let mut write = |record: &Record| -> io::Result<()> {
            let mut line = serde_json::to_vec(record)?;
            line.push(b'\n');
            file.write_all(&line)
        };
        let system_models = crate::prompt::parse_models_from_system(&meta.system);
        write(&Record::Meta(meta))?;
        if !replay.known_models.is_empty() && replay.known_models != system_models {
            write(&Record::Models {
                models: replay.known_models,
            })?;
        }
        let now = util::unix_millis();
        for (idx, entry) in history.into_iter().enumerate() {
            write(&Record::Entry {
                id: (idx as u64) + 1,
                at: now,
                entry,
            })?;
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
        &self.history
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
        self.next_id
    }

    pub fn usage_totals(&self) -> Vec<(Protocol, String, Usage)> {
        self.spent.clone()
    }

    pub fn outputs_dir(&self) -> PathBuf {
        self.dir.join("outputs")
    }

    pub fn instructions(&self) -> &str {
        &self.instructions
    }

    pub fn known_models(&self) -> &[(String, String, Option<String>)] {
        &self.known_models
    }

    pub fn set_known_models(
        &mut self,
        models: Vec<(String, String, Option<String>)>,
    ) -> io::Result<()> {
        self.write(&Record::Models {
            models: models.clone(),
        })?;
        self.known_models = models;
        Ok(())
    }

    pub fn last_input_tokens(&self) -> u64 {
        self.last_input_tokens
    }

    /// The batch for user-side entries appended now.
    pub fn batch(&self) -> u64 {
        self.requests
    }

    /// Call right before a request goes out: what it contains is now fixed.
    pub fn mark_sent(&mut self) -> u64 {
        self.requests += 1;
        self.requests
    }

    /// The history with each entry's id and time.
    pub fn stamped(&self) -> Vec<Stamped> {
        self.stamps
            .iter()
            .zip(&self.history)
            .map(|(stamp, entry)| Stamped {
                id: stamp.id,
                at: stamp.at,
                entry: entry.clone(),
            })
            .collect()
    }

    pub fn append(&mut self, entry: Entry) -> io::Result<Stamped> {
        let stamp = Stamp {
            id: self.next_id,
            at: util::unix_millis(),
        };
        self.write(&Record::Entry {
            id: stamp.id,
            at: stamp.at,
            entry: entry.clone(),
        })?;
        self.next_id += 1;
        self.stamps.push(stamp);
        self.history.push(entry.clone());
        Ok(Stamped {
            id: stamp.id,
            at: stamp.at,
            entry,
        })
    }

    /// Forgets the entry `before` and all that followed. Old records stay in
    /// the file.
    pub fn rewind(&mut self, before: u64) -> io::Result<()> {
        let Some(end) = self.stamps.iter().position(|stamp| stamp.id == before) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "that message is no longer in the conversation",
            ));
        };
        self.write(&Record::Rewind { before })?;
        self.stamps.truncate(end);
        self.history.truncate(end);
        self.last_input_tokens = 0;
        Ok(())
    }

    /// The one rewrite of history. Old records stay in the file.
    pub fn compact(&mut self, history: Vec<Entry>) -> io::Result<()> {
        let (id, at) = (self.next_id, util::unix_millis());
        self.write(&Record::Compaction {
            history: history.clone(),
            id,
            at,
        })?;
        self.stamps = (0..history.len() as u64)
            .map(|offset| Stamp {
                id: id + offset,
                at,
            })
            .collect();
        self.next_id += history.len() as u64;
        self.history = history;
        self.last_input_tokens = 0;
        Ok(())
    }

    pub fn set_instructions(&mut self, text: String) -> io::Result<()> {
        self.write(&Record::Instructions { text: text.clone() })?;
        self.instructions = text;
        Ok(())
    }

    /// Appends any built-in tools from `expected` that are missing from this
    /// session's recorded tool declarations (for example after upgrading Iris).
    ///
    /// When every expected tool is already present, does nothing and writes no
    /// record so prompt caches stay untouched across ordinary restarts.
    pub fn sync_builtin_tools(&mut self, expected: &[ToolSpec]) -> io::Result<Vec<String>> {
        if self.meta.tools.is_empty() {
            return Ok(Vec::new());
        }
        let mut added = Vec::new();
        for tool in expected {
            if self.meta.tools.iter().all(|known| known.name != tool.name) {
                added.push(tool.name.clone());
                self.meta.tools.push(tool.clone());
            }
        }
        if !added.is_empty() {
            self.write(&Record::Tools {
                tools: self.meta.tools.clone(),
            })?;
            retire_thinking(&mut self.history);
        }
        Ok(added)
    }

    pub fn record_usage(
        &mut self,
        protocol: Protocol,
        model: &str,
        usage: crate::provider::Usage,
        context: bool,
    ) -> io::Result<()> {
        let (input, output) = (usage.input, usage.output);
        if context {
            self.last_input_tokens = input + output;
        }
        if let Err(error) = crate::usage::record(
            &self.home,
            util::unix_millis(),
            protocol.name(),
            model,
            (input, usage.cached, output),
        ) {
            eprintln!("iris: cannot record token use: {error}");
        }
        match self
            .spent
            .iter_mut()
            .find(|(p, m, _)| *p == protocol && m == model)
        {
            Some((_, _, total)) => {
                total.input += input;
                total.output += output;
            }
            None => self.spent.push((
                protocol,
                model.to_string(),
                Usage {
                    input,
                    output,
                    ..Usage::default()
                },
            )),
        }
        self.write(&Record::Usage {
            protocol,
            model: model.to_string(),
            input,
            cached: usage.cached,
            output,
            context,
        })
    }

    /// Every tool call must have a result before the next request.
    pub fn close_pending_calls(&mut self, output: &str) -> io::Result<()> {
        let mut pending: Vec<(String, String)> = Vec::new();
        for entry in &self.history {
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
        let mut line = serde_json::to_vec(record)?;
        line.push(b'\n');
        self.file.write_all(&line)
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
