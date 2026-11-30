//! What files looked like before the agent changed them, so a conversation can
//! be taken back together with its edits. Changes made by commands are not
//! seen here.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use serde::{Deserialize, Serialize};

use crate::home;
use crate::util;

/// Larger files are changed without keeping a copy.
const MAX_COPY_BYTES: u64 = 50 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Before {
    /// The name of the saved copy.
    copy: String,
    mode: u32,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Record {
    Change {
        /// The id the history's next entry had when the change was made: a
        /// change belongs after the entry `at` if `anchor` is greater.
        anchor: u64,
        path: PathBuf,
        /// `None` if the file did not exist.
        before: Option<Before>,
        /// A fingerprint of the result; `None` if the file was removed.
        after: Option<u64>,
    },
    /// Changes made after the entry `after` were undone.
    Restored { after: u64 },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FileRestore {
    pub path: PathBuf,
    /// "restore", "delete" or "recreate".
    pub action: &'static str,
    /// The file is not as the agent left it: someone else changed it since,
    /// and restoring discards that too.
    pub changed_since: bool,
}

pub struct Journal {
    dir: PathBuf,
    anchor: AtomicU64,
    lock: Mutex<()>,
}

/// FNV-1a: stable across builds, which the fingerprint on disk needs.
fn fingerprint(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn current(path: &Path) -> Option<u64> {
    fs::read(path).ok().map(|bytes| fingerprint(&bytes))
}

struct Target {
    before: Option<Before>,
    expected: Option<u64>,
}

impl Journal {
    pub fn new(dir: PathBuf) -> Journal {
        Journal {
            dir,
            anchor: AtomicU64::new(0),
            lock: Mutex::new(()),
        }
    }

    pub fn set_anchor(&self, anchor: u64) {
        self.anchor.store(anchor, Ordering::SeqCst);
    }

    fn locked(&self) -> MutexGuard<'_, ()> {
        self.lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn log(&self) -> PathBuf {
        self.dir.join("changes.jsonl")
    }

    fn append(&self, record: &Record) -> std::io::Result<()> {
        let mut line = serde_json::to_vec(record)?;
        line.push(b'\n');
        fs::OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .open(self.log())?
            .write_all(&line)
    }

    fn copy(&self, path: &Path) -> Result<Option<Before>, String> {
        let metadata = match fs::metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("{}: {error}", path.display())),
        };
        if !metadata.is_file() || metadata.len() > MAX_COPY_BYTES {
            return Err("no copy".into());
        }
        let name = util::new_id();
        let bytes = fs::read(path).map_err(|error| error.to_string())?;
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(self.dir.join(&name))
            .and_then(|mut file| file.write_all(&bytes))
            .map_err(|error| format!("cannot keep a copy for rewinding: {error}"))?;
        Ok(Some(Before {
            copy: name,
            mode: metadata.permissions().mode(),
        }))
    }

    /// Runs `change`, which may modify `paths`, keeping what they were.
    pub fn track<T>(&self, paths: &[PathBuf], change: impl FnOnce() -> T) -> T {
        let _held = self.locked();
        let anchor = self.anchor.load(Ordering::SeqCst);
        let ready = home::create_private_dir(&self.dir).is_ok();
        let before: Vec<_> = paths
            .iter()
            .map(|path| {
                // Through a link, the file it leads to is what changes.
                let path = fs::canonicalize(path).unwrap_or_else(|_| path.clone());
                let saved = if ready {
                    self.copy(&path)
                } else {
                    Err("no folder".into())
                };
                let was = current(&path);
                (path, saved, was)
            })
            .collect();
        let result = change();
        for (path, saved, was) in before {
            let now = current(&path);
            let Ok(saved) = saved else { continue };
            if now == was {
                if let Some(saved) = saved {
                    let _ = fs::remove_file(self.dir.join(saved.copy));
                }
                continue;
            }
            let record = Record::Change {
                anchor,
                path,
                before: saved,
                after: now,
            };
            if let Err(error) = self.append(&record) {
                eprintln!("iris: cannot record a change for rewinding: {error}");
            }
        }
        result
    }

    /// For each file changed after the entry `after`: what it was at that
    /// point, and what the agent last left in it.
    fn targets(&self, after: u64) -> Result<BTreeMap<PathBuf, Target>, String> {
        let text = match fs::read_to_string(self.log()) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(error.to_string()),
        };
        let mut changes = Vec::new();
        for line in text.lines() {
            // A line cut off by a crash says nothing.
            match serde_json::from_str::<Record>(line) {
                Ok(Record::Change {
                    anchor,
                    path,
                    before,
                    after,
                }) => changes.push((anchor, path, before, after)),
                Ok(Record::Restored { after }) => changes.retain(|change| change.0 <= after),
                Err(_) => {}
            }
        }
        let mut targets: BTreeMap<PathBuf, Target> = BTreeMap::new();
        for (anchor, path, before, result) in changes {
            if anchor <= after {
                continue;
            }
            targets
                .entry(path)
                .and_modify(|target| target.expected = result)
                .or_insert(Target {
                    before,
                    expected: result,
                });
        }
        Ok(targets)
    }

    fn plan(&self, path: &Path, target: &Target) -> Option<FileRestore> {
        let now = current(path);
        let wanted = target
            .before
            .as_ref()
            .and_then(|before| current(&self.dir.join(&before.copy)));
        if now == wanted {
            return None;
        }
        Some(FileRestore {
            path: path.to_path_buf(),
            action: match (&target.before, now) {
                (None, _) => "delete",
                (Some(_), None) => "recreate",
                (Some(_), Some(_)) => "restore",
            },
            changed_since: now != target.expected,
        })
    }

    /// What restoring to the point of the entry `after` would do.
    pub fn preview(&self, after: u64) -> Result<Vec<FileRestore>, String> {
        let _held = self.locked();
        Ok(self
            .targets(after)?
            .iter()
            .filter_map(|(path, target)| self.plan(path, target))
            .collect())
    }

    /// Puts files back as they were at the point of the entry `after`.
    pub fn restore(&self, after: u64) -> Result<Vec<FileRestore>, String> {
        let _held = self.locked();
        let targets = self.targets(after)?;
        let mut done = Vec::new();
        let mut failed = Vec::new();
        for (path, target) in &targets {
            let Some(step) = self.plan(path, target) else {
                continue;
            };
            let result = match &target.before {
                None => fs::remove_file(path),
                Some(before) => fs::read(self.dir.join(&before.copy)).and_then(|bytes| {
                    if let Some(parent) = path.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    fs::write(path, bytes)?;
                    fs::set_permissions(path, fs::Permissions::from_mode(before.mode))
                }),
            };
            match result {
                Ok(()) => done.push(step),
                Err(error) => failed.push(format!("{}: {error}", path.display())),
            }
        }
        if !failed.is_empty() {
            // Left unrecorded, so trying again covers every file.
            return Err(format!(
                "some files could not be restored:\n{}",
                failed.join("\n")
            ));
        }
        self.append(&Record::Restored { after })
            .map_err(|error| error.to_string())?;
        Ok(done)
    }
}
