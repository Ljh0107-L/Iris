//! Messages from other sessions that a conversation has not read yet, kept
//! beside its record so that quitting does not lose them.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::control::TaskNotice;
use crate::util::lock;

/// One at a time: a message arriving must not be lost to one being taken out.
static WRITING: Mutex<()> = Mutex::new(());

fn file(dir: &Path) -> PathBuf {
    dir.join("inbox.jsonl")
}

/// The messages waiting in the conversation whose folder is `dir`.
pub fn waiting(dir: &Path) -> Vec<TaskNotice> {
    fs::read_to_string(file(dir))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

pub fn keep(dir: &Path, message: &TaskNotice) -> io::Result<()> {
    let _writing = lock(&WRITING);
    fs::create_dir_all(dir)?;
    let mut line = serde_json::to_vec(message)?;
    line.push(b'\n');
    fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(file(dir))?
        .write_all(&line)
}

/// The model has been given `read`: they wait no longer.
pub fn forget(dir: &Path, read: &[TaskNotice]) {
    let _writing = lock(&WRITING);
    let lines: String = waiting(dir)
        .into_iter()
        .filter(|kept| read.iter().all(|notice| notice.task != kept.task))
        .filter_map(|notice| serde_json::to_string(&notice).ok())
        .map(|line| line + "\n")
        .collect();
    let _ = if lines.is_empty() {
        fs::remove_file(file(dir))
    } else {
        fs::write(file(dir), lines)
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_wait_on_disk_until_they_are_read() {
        let temp = tempfile::tempdir().unwrap();
        let message = |task: &str| TaskNotice {
            task: task.into(),
            text: format!("text of {task}"),
            wake: true,
        };
        assert!(waiting(temp.path()).is_empty());
        keep(temp.path(), &message("message:a")).unwrap();
        keep(temp.path(), &message("message:b")).unwrap();
        assert_eq!(waiting(temp.path()).len(), 2);
        forget(temp.path(), &[message("message:a"), message("7")]);
        let left = waiting(temp.path());
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].text, "text of message:b");
        forget(temp.path(), &left);
        assert!(!file(temp.path()).exists());
    }
}
