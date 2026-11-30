//! Reading, writing and editing files. A change the user made after the model
//! read a file is never silently overwritten.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const DEFAULT_LINES: usize = 2000;
const MAX_LINE_CHARS: usize = 2000;
const MAX_FILE_BYTES: u64 = 20 * 1024 * 1024;

/// What the model has seen of each file in this process.
#[derive(Default)]
pub struct Seen {
    /// Hash of the content, for files the model saw completely or wrote.
    complete: Mutex<HashMap<PathBuf, u64>>,
}

impl Seen {
    fn get(&self, path: &Path) -> Option<u64> {
        self.complete
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(path)
            .copied()
    }

    fn set(&self, path: &Path, content: &str) {
        self.complete
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(path.to_path_buf(), hash(content));
    }
}

fn hash(content: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    content.hash(&mut hasher);
    hasher.finish()
}

fn load(path: &Path) -> Result<String, String> {
    let metadata =
        std::fs::metadata(path).map_err(|error| format!("{}: {error}", path.display()))?;
    if metadata.is_dir() {
        return Err(format!(
            "{} is a directory: list it with a shell command",
            path.display()
        ));
    }
    if !metadata.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if metadata.len() > MAX_FILE_BYTES {
        return Err(format!(
            "{} is too large ({} bytes): use shell commands to read parts of it",
            path.display(),
            metadata.len()
        ));
    }
    let bytes = std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
    if bytes.contains(&0) {
        return Err(format!("{} is a binary file", path.display()));
    }
    String::from_utf8(bytes).map_err(|_| format!("{} is not valid UTF-8", path.display()))
}

pub fn read(
    seen: &Seen,
    path: &Path,
    offset: Option<usize>,
    limit: Option<usize>,
    max_chars: usize,
) -> Result<String, String> {
    let content = load(path)?;
    if content.is_empty() {
        seen.set(path, &content);
        return Ok("(the file is empty)".into());
    }
    let total = content.lines().count();
    let first = offset.unwrap_or(1).max(1);
    if first > total {
        return Err(format!("offset {first} is past the end: {total} lines"));
    }
    let limit = limit.unwrap_or(DEFAULT_LINES).max(1);
    let mut out = String::new();
    let mut used = 0;
    let mut shown = 0;
    let mut cut_lines = false;
    for (index, line) in content.lines().enumerate().skip(first - 1).take(limit) {
        let mut text: String = line.chars().take(MAX_LINE_CHARS).collect();
        if text.len() < line.len() {
            text.push_str(" [line cut]");
            cut_lines = true;
        }
        let numbered = format!("{:>6}\t{text}\n", index + 1);
        let length = numbered.chars().count();
        if used + length > max_chars && shown > 0 {
            break;
        }
        used += length;
        shown += 1;
        out.push_str(&numbered);
    }
    let last = first + shown - 1;
    if first == 1 && last == total && !cut_lines {
        seen.set(path, &content);
    }
    if last < total {
        out.push_str(&format!(
            "[showing lines {first}-{last} of {total}; continue with offset={}]\n",
            last + 1
        ));
    }
    Ok(out)
}

pub fn write(seen: &Seen, path: &Path, content: &str) -> Result<String, String> {
    let existed = path.exists();
    if existed {
        let current = load(path)?;
        match seen.get(path) {
            Some(known) if known == hash(&current) => {}
            Some(_) => {
                return Err(format!(
                    "{} changed after you read it: read it again before overwriting it",
                    path.display()
                ));
            }
            None => {
                return Err(format!(
                    "{} already exists: read all of it first, or change it with edit_file",
                    path.display()
                ));
            }
        }
    } else if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    std::fs::write(path, content).map_err(|error| format!("{}: {error}", path.display()))?;
    seen.set(path, content);
    let verb = if existed { "Overwrote" } else { "Created" };
    Ok(format!(
        "{verb} {} ({} lines).",
        path.display(),
        content.lines().count()
    ))
}

pub fn edit(
    seen: &Seen,
    path: &Path,
    old: &str,
    new: &str,
    replace_all: bool,
) -> Result<String, String> {
    if old.is_empty() {
        return Err("old_string is empty: use write_file to create a file".into());
    }
    if old == new {
        return Err("old_string and new_string are the same".into());
    }
    let current = load(path)?;
    let count = current.matches(old).count();
    if count == 0 {
        let squash = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
        let hint = if squash(&current).contains(&squash(old)) {
            " The text is there with different whitespace or indentation: copy it exactly."
        } else {
            " Read the file again and copy the text exactly."
        };
        return Err(format!(
            "old_string was not found in {}.{hint}",
            path.display()
        ));
    }
    if count > 1 && !replace_all {
        return Err(format!(
            "old_string appears {count} times in {}: add surrounding lines to make it unique, or set replace_all",
            path.display()
        ));
    }
    let changed = if replace_all {
        current.replace(old, new)
    } else {
        current.replacen(old, new, 1)
    };
    std::fs::write(path, &changed).map_err(|error| format!("{}: {error}", path.display()))?;
    let mut message = format!(
        "Edited {} ({count} replacement{}).",
        path.display(),
        if count == 1 { "" } else { "s" }
    );
    match seen.get(path) {
        Some(known) if known == hash(&current) => seen.set(path, &changed),
        // The model has not seen the rest, so it still may not overwrite it.
        Some(_) => message.push_str(
            " Note: the file had other changes since you read it; read it again before relying on its contents.",
        ),
        None => {}
    }
    Ok(message)
}
