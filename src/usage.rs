//! Token use, kept in one file of its own so that deleting a conversation
//! does not lose what it cost.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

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

fn read(path: &Path) -> io::Result<Vec<Hour>> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut hours: BTreeMap<(u64, String, String), Hour> = BTreeMap::new();
    for line in text.lines() {
        // A line cut off by a crash is skipped.
        let Ok(line) = serde_json::from_str::<Line>(line) else {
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
    Ok(hours.into_values().collect())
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
}
