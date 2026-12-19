//! Token use, kept in one file of its own so that deleting a conversation
//! does not lose what it cost.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use serde::{Deserialize, Serialize};

use crate::home::Home;
use crate::provider::{CacheMiss, Usage};
use crate::util::{json_line, lock};

#[derive(Debug, Serialize, Deserialize)]
struct Line {
    /// Unix milliseconds.
    at: u64,
    protocol: String,
    model: String,
    input: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    cached: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_write: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_miss: Option<CacheMiss>,
    output: u64,
}

/// One model's use within one hour. The interface adds hours into its own
/// local days.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Hour {
    /// Unix milliseconds at the start of the hour.
    pub at: u64,
    pub protocol: String,
    pub model: String,
    pub input: u64,
    pub cached: u64,
    /// Denominator for hit rate: only requests with a read counter.
    pub cache_read_input: u64,
    pub cache_write: Option<u64>,
    pub uncached: Option<u64>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub cache_misses: BTreeMap<CacheMiss, u64>,
    pub output: u64,
    pub requests: u64,
}

const HOUR: u64 = 3_600_000;

fn file(home: &Home) -> PathBuf {
    home.root().join("usage.jsonl")
}

pub fn record(home: &Home, at: u64, protocol: &str, model: &str, usage: Usage) -> io::Result<()> {
    let line = json_line(&Line {
        at,
        protocol: protocol.to_string(),
        model: model.to_string(),
        input: usage.input,
        cached: usage.cache_read_reported.then_some(usage.cached),
        cache_write: usage.cache_write,
        cache_miss: usage.cache_miss,
        output: usage.output,
    })?;
    append(&file(home), &line)
}

fn identity(meta: &fs::Metadata) -> (u64, u64) {
    (meta.dev(), meta.ino())
}

/// The file kept open between lines: with many conversations at work it is
/// written several times a second, and opening it each time cost more than
/// the write.
struct Open {
    file: File,
    identity: (u64, u64),
}

/// One write per line, so conversations writing at once do not mix.
fn append(path: &Path, line: &[u8]) -> io::Result<()> {
    static FILES: LazyLock<Mutex<HashMap<PathBuf, Open>>> = LazyLock::new(Default::default);
    let mut files = lock(&FILES);
    // A file deleted or replaced meanwhile is written afresh, not into what is gone.
    if let Some(open) = files.get_mut(path)
        && fs::metadata(path).is_ok_and(|meta| identity(&meta) == open.identity)
    {
        return open.file.write_all(line);
    }
    files.remove(path);
    if files.len() >= MAX_CACHED_PATHS {
        files.clear();
    }
    let file = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)?;
    let identity = identity(&file.metadata()?);
    let open = files
        .entry(path.to_path_buf())
        .or_insert(Open { file, identity });
    open.file.write_all(line)
}

#[derive(Default)]
struct CachedUsage {
    identity: (u64, u64),
    offset: u64,
    hours: Hours,
}

const MAX_CACHED_PATHS: usize = 32;

type Hours = BTreeMap<(u64, String, String), Hour>;

fn add(hours: &mut Hours, line: Line) {
    let at = line.at / HOUR * HOUR;
    let hour = hours
        .entry((at, line.protocol, line.model))
        .or_insert_with_key(|(_, protocol, model)| Hour {
            at,
            protocol: protocol.clone(),
            model: model.clone(),
            ..Hour::default()
        });
    hour.input += line.input;
    if let Some(read) = line.cached {
        hour.cached += read;
        hour.cache_read_input += line.input;
    }
    if let Some(write) = line.cache_write {
        *hour.cache_write.get_or_insert(0) += write;
        // Subtract per request: older lines may have reads but no write count.
        if let Some(read) = line.cached
            && let Some(rest) = line
                .input
                .checked_sub(read)
                .and_then(|n| n.checked_sub(write))
        {
            *hour.uncached.get_or_insert(0) += rest;
        }
    }
    if let Some(reason) = line.cache_miss {
        *hour.cache_misses.entry(reason).or_default() += 1;
    }
    hour.output += line.output;
    hour.requests += 1;
}

fn read(path: &Path) -> io::Result<Vec<Hour>> {
    static CACHE: LazyLock<Mutex<HashMap<PathBuf, CachedUsage>>> = LazyLock::new(Default::default);
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            lock(&CACHE).remove(path);
            return Ok(Vec::new());
        }
        Err(error) => return Err(error),
    };
    let identity = identity(&meta);
    let len = meta.len();

    let mut guard = lock(&CACHE);
    if !guard.contains_key(path) && guard.len() >= MAX_CACHED_PATHS {
        guard.clear();
    }
    let entry = guard.entry(path.to_path_buf()).or_default();
    let same_file = entry.identity == identity && len >= entry.offset;
    if same_file && len == entry.offset {
        return Ok(entry.hours.values().cloned().collect());
    }
    if !same_file {
        entry.identity = identity;
        entry.offset = 0;
        entry.hours.clear();
    }
    let mut file = File::open(path)?;
    if entry.offset > 0 {
        file.seek(SeekFrom::Start(entry.offset))?;
    }
    let mut tail = Vec::with_capacity((len.saturating_sub(entry.offset)) as usize);
    file.read_to_end(&mut tail)?;
    // Only cache newline-terminated records. A valid final line without a
    // newline counts in this result, but must be retried on the next read.
    let mut lines = tail.split(|byte| *byte == b'\n');
    let pending = lines.next_back().unwrap_or_default();
    for bytes in lines {
        if let Ok(line) = serde_json::from_slice(bytes) {
            add(&mut entry.hours, line);
        }
    }
    entry.offset += (tail.len() - pending.len()) as u64;
    if !pending.is_empty()
        && let Ok(line) = serde_json::from_slice(pending)
    {
        let mut hours = entry.hours.clone();
        add(&mut hours, line);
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

    fn counts(input: u64, cached: u64, output: u64) -> Usage {
        Usage {
            input,
            cached,
            cache_read_reported: true,
            output,
            ..Usage::default()
        }
    }

    #[test]
    fn only_reported_cache_counts_contribute_to_the_breakdown() {
        let temp = tempfile::tempdir().unwrap();
        let home = Home::new(temp.path());
        append(
            &file(&home),
            br#"{"at":1,"protocol":"p","model":"m","input":50,"output":1}
{"at":2,"protocol":"p","model":"m","input":30,"cached":10,"output":1}
"#,
        )
        .unwrap();
        let old = &hours(&home).unwrap()[0];
        assert_eq!((old.cache_write, old.uncached), (None, None));
        for write in [0, 7] {
            let usage = Usage {
                cache_write: Some(write),
                cache_miss: Some(CacheMiss::PrefixMismatch),
                ..counts(10, 2, 1)
            };
            record(&home, 3, "p", "m", usage).unwrap();
        }
        let hour = &hours(&home).unwrap()[0];
        assert_eq!(
            (hour.input, hour.cached, hour.cache_read_input),
            (100, 14, 50)
        );
        assert_eq!((hour.cache_write, hour.uncached), (Some(7), Some(9)));
        assert_eq!(hour.cache_misses[&CacheMiss::PrefixMismatch], 2);
    }

    #[test]
    fn use_is_added_up_by_hour_and_model() {
        let temp = tempfile::tempdir().unwrap();
        let home = Home::new(temp.path());
        assert_eq!(hours(&home).unwrap(), Vec::new());
        record(&home, HOUR + 5, "anthropic", "a", counts(10, 4, 1)).unwrap();
        record(&home, HOUR + 9, "anthropic", "a", counts(20, 0, 2)).unwrap();
        record(&home, HOUR + 9, "gemini", "b", counts(1, 0, 1)).unwrap();
        record(&home, 3 * HOUR, "anthropic", "a", counts(5, 0, 5)).unwrap();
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
    fn pending_line_is_counted_once_as_it_becomes_complete() {
        let temp = tempfile::tempdir().unwrap();
        let home = Home::new(temp.path());
        record(&home, 0, "p", "m", counts(1, 0, 1)).unwrap();
        let path = file(&home);
        append(&path, b"bad record\n{\"at\":1,").unwrap();
        assert_eq!(hours(&home).unwrap()[0].requests, 1);
        append(
            &path,
            br#""protocol":"p","model":"m","input":2,"output":3}"#,
        )
        .unwrap();
        let expected = hours(&home).unwrap();
        assert_eq!((expected[0].requests, expected[0].input), (2, 3));
        assert_eq!(hours(&home).unwrap(), expected);
        append(&path, b"\n").unwrap();
        assert_eq!(hours(&home).unwrap(), expected);
    }

    #[test]
    fn incremental_cache_tracks_appends_and_resets_on_truncation() {
        let temp = tempfile::tempdir().unwrap();
        let home = Home::new(temp.path());
        record(&home, HOUR + 1, "anthropic", "a", counts(10, 2, 5)).unwrap();
        let first = hours(&home).unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!((first[0].input, first[0].requests), (10, 1));

        // Unchanged file hits cache.
        assert_eq!(hours(&home).unwrap(), first);

        // Appending adds incrementally.
        record(&home, HOUR + 2, "anthropic", "a", counts(20, 4, 8)).unwrap();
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

        // Both caches must follow a replacement, even when its size is unchanged.
        record(&home, 0, "p", "a", counts(1, 0, 1)).unwrap();
        assert_eq!(hours(&home).unwrap()[0].model, "a");
        fs::rename(file(&home), temp.path().join("old.jsonl")).unwrap();
        record(&home, 0, "p", "b", counts(1, 0, 1)).unwrap();
        assert_eq!(hours(&home).unwrap()[0].model, "b");
    }
}
