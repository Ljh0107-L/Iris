//! Token use, kept in one file of its own so that deleting a conversation
//! does not lose what it cost.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

use crate::home::Home;

#[derive(Debug, Serialize, Deserialize)]
struct Line {
    /// Unix milliseconds.
    at: u64,
    protocol: String,
    model: String,
    input: u64,
    /// Of `input`; absent in lines written by development builds before 1.0.0.
    #[serde(default)]
    cached: u64,
    output: u64,
}

/// One model's use within one hour. The interface adds hours into its own
/// local days.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Hour {
    /// Unix milliseconds at the start of the hour.
    pub at: u64,
    pub protocol: String,
    pub model: String,
    pub input: u64,
    pub cached: u64,
    pub output: u64,
    pub requests: u64,
}

const HOUR: u64 = 3_600_000;

fn file(home: &Home) -> std::path::PathBuf {
    home.root().join("usage.jsonl")
}

pub fn record(
    home: &Home,
    at: u64,
    protocol: &str,
    model: &str,
    (input, cached, output): (u64, u64, u64),
) -> io::Result<()> {
    let mut line = serde_json::to_vec(&Line {
        at,
        protocol: protocol.to_string(),
        model: model.to_string(),
        input,
        cached,
        output,
    })?;
    line.push(b'\n');
    // One write per line, so conversations writing at once do not mix.
    fs::OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(file(home))?
        .write_all(&line)
}

#[derive(Default)]
struct CachedUsage {
    dev: u64,
    ino: u64,
    offset: u64,
    hours: BTreeMap<(u64, String, String), Hour>,
}

const MAX_CACHED_PATHS: usize = 32;

fn cache() -> &'static Mutex<HashMap<PathBuf, CachedUsage>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedUsage>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn fold_lines(bytes: &[u8], hours: &mut BTreeMap<(u64, String, String), Hour>) {
    for line in bytes.split(|byte| *byte == b'\n') {
        if line.is_empty() {
            continue;
        }
        // A line cut off by a crash is skipped.
        let Ok(line) = serde_json::from_slice::<Line>(line) else {
            continue;
        };
        let at = line.at / HOUR * HOUR;
        let hour = hours
            .entry((at, line.protocol.clone(), line.model.clone()))
            .or_insert(Hour {
                at,
                protocol: line.protocol,
                model: line.model,
                input: 0,
                cached: 0,
                output: 0,
                requests: 0,
            });
        hour.input += line.input;
        hour.cached += line.cached;
        hour.output += line.output;
        hour.requests += 1;
    }
}

fn read(path: &Path) -> io::Result<Vec<Hour>> {
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if let Ok(mut map) = cache().lock() {
                map.remove(path);
            }
            return Ok(Vec::new());
        }
        Err(error) => return Err(error),
    };
    let dev = meta.dev();
    let ino = meta.ino();
    let len = meta.len();

    let mut guard = cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !guard.contains_key(path) && guard.len() >= MAX_CACHED_PATHS {
        guard.clear();
    }
    let entry = guard.entry(path.to_path_buf()).or_default();
    let same_file = entry.dev == dev && entry.ino == ino && len >= entry.offset;
    if same_file && len == entry.offset {
        return Ok(entry.hours.values().cloned().collect());
    }
    if !same_file {
        entry.dev = dev;
        entry.ino = ino;
        entry.offset = 0;
        entry.hours.clear();
    }
    let mut file = File::open(path)?;
    if entry.offset > 0 {
        file.seek(SeekFrom::Start(entry.offset))?;
    }
    let mut tail = Vec::with_capacity((len.saturating_sub(entry.offset)) as usize);
    file.read_to_end(&mut tail)?;
    // Advance offset only through the last complete newline so a half-written
    // trailing line is retried once finished (and skipped for now).
    let complete = tail
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |end| end + 1);
    if complete > 0 {
        fold_lines(&tail[..complete], &mut entry.hours);
        entry.offset += complete as u64;
    }
    if complete < tail.len()
        && let Ok(line) = serde_json::from_slice::<Line>(&tail[complete..])
    {
        let mut hours = entry.hours.clone();
        let at = line.at / HOUR * HOUR;
        let hour = hours
            .entry((at, line.protocol.clone(), line.model.clone()))
            .or_insert(Hour {
                at,
                protocol: line.protocol,
                model: line.model,
                input: 0,
                cached: 0,
                output: 0,
                requests: 0,
            });
        hour.input += line.input;
        hour.cached += line.cached;
        hour.output += line.output;
        hour.requests += 1;
        return Ok(hours.into_values().collect());
    }
    Ok(entry.hours.values().cloned().collect())
}

pub fn hours(home: &Home) -> Result<Vec<Hour>, String> {
    read(&file(home)).map_err(|error| format!("cannot read the usage record: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn use_is_added_up_by_hour_and_model() {
        let temp = tempfile::tempdir().unwrap();
        let home = Home::new(temp.path());
        assert_eq!(hours(&home).unwrap(), Vec::new());
        record(&home, HOUR + 5, "anthropic", "a", (10, 4, 1)).unwrap();
        record(&home, HOUR + 9, "anthropic", "a", (20, 0, 2)).unwrap();
        record(&home, HOUR + 9, "gemini", "b", (1, 0, 1)).unwrap();
        record(&home, 3 * HOUR, "anthropic", "a", (5, 0, 5)).unwrap();
        std::fs::OpenOptions::new()
            .append(true)
            .open(temp.path().join("usage.jsonl"))
            .unwrap()
            .write_all(b"{\"at\":1,\"half")
            .unwrap();
        let found = hours(&home).unwrap();
        assert_eq!(found.len(), 3);
        assert_eq!(
            (
                found[0].at,
                found[0].input,
                found[0].output,
                found[0].requests
            ),
            (HOUR, 30, 3, 2)
        );
        assert_eq!(found[2].at, 3 * HOUR);
    }

    #[test]
    fn incremental_cache_tracks_appends_and_resets_on_truncation() {
        let temp = tempfile::tempdir().unwrap();
        let home = Home::new(temp.path());
        record(&home, HOUR + 1, "anthropic", "a", (10, 2, 5)).unwrap();
        let first = hours(&home).unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!((first[0].input, first[0].requests), (10, 1));

        // Unchanged file hits cache.
        assert_eq!(hours(&home).unwrap(), first);

        // Appending adds incrementally.
        record(&home, HOUR + 2, "anthropic", "a", (20, 4, 8)).unwrap();
        let second = hours(&home).unwrap();
        assert_eq!(second.len(), 1);
        assert_eq!(
            (
                second[0].input,
                second[0].cached,
                second[0].output,
                second[0].requests
            ),
            (30, 6, 13, 2)
        );

        // Truncating/replacing resets cleanly.
        fs::write(file(&home), "").unwrap();
        assert_eq!(hours(&home).unwrap(), Vec::new());
    }
}
