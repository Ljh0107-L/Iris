//! What files looked like before the agent changed them, so a conversation can
//! be taken back together with its edits. Changes made by commands are not
//! seen here.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call_id: Option<String>,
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

    fn log(&self) -> PathBuf {
        self.dir.join("changes.jsonl")
    }

    fn append(&self, record: &Record) -> std::io::Result<()> {
        let line = util::json_line(record)?;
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
        self.track_call(paths, None, change)
    }

    pub(crate) fn track_call<T>(
        &self,
        paths: &[PathBuf],
        call_id: Option<&str>,
        change: impl FnOnce() -> T,
    ) -> T {
        let _held = util::lock(&self.lock);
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
                call_id: call_id.map(String::from),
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

    /// The UI can reconstruct overwrites and repeated edits from existing
    /// rewind copies. Never infer the original from the current working file.
    pub(crate) fn originals(&self, keys: &[String]) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        let Ok(log) = fs::read_to_string(self.log()) else {
            return out;
        };
        let mut through = u64::MAX;
        let mut budget = 512 * 1024;
        for line in log.lines().rev() {
            match serde_json::from_str::<Record>(line) {
                Ok(Record::Restored { after }) => through = through.min(after),
                Ok(Record::Change {
                    anchor,
                    call_id: Some(id),
                    before: Some(before),
                    ..
                }) if anchor <= through => {
                    let key = format!("{anchor}:{id}");
                    if !keys.contains(&key) || out.contains_key(&key) {
                        continue;
                    }
                    let name = before.copy;
                    if !name.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-') {
                        continue;
                    }
                    let path = self.dir.join(name);
                    if let Ok(meta) = fs::symlink_metadata(&path)
                        && meta.is_file()
                        && meta.len() <= budget.min(128 * 1024)
                        && let Ok(text) = fs::read_to_string(path)
                    {
                        budget = budget.saturating_sub(text.len() as u64);
                        out.insert(key, text);
                        if out.len() == keys.len() || budget == 0 {
                            break;
                        }
                    }
                }
                _ => {}
            }
        }
        out
    }

    /// For each file changed after the entry `after`: what it was at that
    /// point, and what the agent last left in it.
    fn targets(&self, after: u64) -> Result<BTreeMap<PathBuf, Target>, String> {
        let text = match fs::read_to_string(self.log()) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(error.to_string()),
        };
        // Walking backwards, every later restore limits which anchors survive.
        // Keep the latest result and the earliest surviving copy for each path.
        let mut through = u64::MAX;
        let mut targets = BTreeMap::new();
        for line in text.lines().rev() {
            // A line cut off by a crash says nothing.
            match serde_json::from_str::<Record>(line) {
                Ok(Record::Change {
                    anchor,
                    path,
                    before,
                    after: expected,
                    ..
                }) if after < anchor && anchor <= through => {
                    let target = targets.entry(path).or_insert(Target {
                        before: None,
                        expected,
                    });
                    target.before = before;
                }
                Ok(Record::Restored { after }) => through = through.min(after),
                _ => {}
            }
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
        let _held = util::lock(&self.lock);
        Ok(self
            .targets(after)?
            .iter()
            .filter_map(|(path, target)| self.plan(path, target))
            .collect())
    }

    /// Puts files back as they were at the point of the entry `after`.
    pub fn restore(&self, after: u64) -> Result<Vec<FileRestore>, String> {
        let _held = util::lock(&self.lock);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_reads_original_by_call_and_anchor_until_restored() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::new(dir.path().join("changes"));
        let path = dir.path().join("example");
        fs::write(&path, "before").unwrap();
        journal.set_anchor(3);
        journal.track_call(std::slice::from_ref(&path), Some("write"), || {
            fs::write(&path, "after").unwrap()
        });
        fs::write(&path, "later").unwrap();
        let keys = ["3:write".into(), "4:write".into()];
        assert_eq!(
            journal.originals(&keys),
            BTreeMap::from([("3:write".into(), "before".into())])
        );
        journal.restore(2).unwrap();
        assert!(journal.originals(&keys).is_empty());
    }

    #[test]
    fn restores_only_discard_changes_that_precede_them() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::new(dir.path().into());
        fs::write(journal.log(), r#"{"type":"change","anchor":2,"path":"a","before":{"copy":"first","mode":384},"after":1}
{"type":"change","anchor":3,"path":"b","before":null,"after":2}
{"type":"restored","after":2}
{"type":"change","anchor":4,"path":"a","before":null,"after":3}
{"type":"change","anchor":5,"path":"a","before":null,"after":4}
{"type":"restored","after":4}
{"type":"change","anchor":"#).unwrap();
        let targets = journal.targets(1).unwrap();
        assert_eq!(targets.len(), 1);
        let target = &targets[Path::new("a")];
        assert_eq!(target.before.as_ref().unwrap().copy, "first");
        assert_eq!(target.expected, Some(3));
        assert!(journal.targets(4).unwrap().is_empty());
    }
}
