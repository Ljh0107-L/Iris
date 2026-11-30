//! `apply_patch`: the patch format Codex's models are trained on.
//!
//! ```text
//! *** Begin Patch
//! *** Add File: path
//! +line
//! *** Delete File: path
//! *** Update File: path
//! *** Move to: new path
//! @@ a line before the change
//!  unchanged
//! -old
//! +new
//! *** End Patch
//! ```

use std::fs;
use std::path::{Path, PathBuf};

use crate::journal::Journal;

#[derive(Debug, PartialEq)]
pub struct Chunk {
    /// Lines to find, in order, before looking for the change.
    context: Vec<String>,
    old: Vec<String>,
    new: Vec<String>,
    /// The change is at the end of the file.
    at_end: bool,
}

#[derive(Debug, PartialEq)]
pub enum Op {
    Add {
        path: String,
        content: String,
    },
    Delete {
        path: String,
    },
    Update {
        path: String,
        move_to: Option<String>,
        chunks: Vec<Chunk>,
    },
}

const ADD: &str = "*** Add File: ";
const DELETE: &str = "*** Delete File: ";
const UPDATE: &str = "*** Update File: ";
const MOVE: &str = "*** Move to: ";
const END_OF_FILE: &str = "*** End of File";

fn is_header(line: &str) -> bool {
    [ADD, DELETE, UPDATE]
        .iter()
        .any(|prefix| line.starts_with(prefix))
}

pub fn parse(input: &str) -> Result<Vec<Op>, String> {
    let lines: Vec<&str> = input.trim().lines().collect();
    if lines.first().map(|line| line.trim_end()) != Some("*** Begin Patch") {
        return Err("a patch starts with the line `*** Begin Patch`".into());
    }
    if lines.len() < 2 || lines.last().map(|line| line.trim_end()) != Some("*** End Patch") {
        return Err("a patch ends with the line `*** End Patch`".into());
    }
    let body = &lines[1..lines.len() - 1];
    let mut ops = Vec::new();
    let mut at = 0;
    while at < body.len() {
        let line = body[at].trim_end();
        at += 1;
        if let Some(path) = line.strip_prefix(ADD) {
            let mut content = String::new();
            while at < body.len() && !is_header(body[at]) {
                let Some(text) = body[at].strip_prefix('+') else {
                    return Err(format!(
                        "every line of an added file starts with `+`: {}",
                        body[at]
                    ));
                };
                content.push_str(text);
                content.push('\n');
                at += 1;
            }
            ops.push(Op::Add {
                path: path.trim().into(),
                content,
            });
        } else if let Some(path) = line.strip_prefix(DELETE) {
            ops.push(Op::Delete {
                path: path.trim().into(),
            });
        } else if let Some(path) = line.strip_prefix(UPDATE) {
            let mut move_to = None;
            if let Some(target) = body.get(at).and_then(|line| line.strip_prefix(MOVE)) {
                move_to = Some(target.trim().to_string());
                at += 1;
            }
            let mut chunks: Vec<Chunk> = Vec::new();
            let mut open = false;
            while at < body.len() && !is_header(body[at]) {
                let line = body[at];
                at += 1;
                if line.trim_end() == END_OF_FILE {
                    if let Some(chunk) = chunks.last_mut() {
                        chunk.at_end = true;
                    }
                    open = false;
                    continue;
                }
                let marker = line.strip_prefix("@@");
                // A chunk ends where the next `@@` follows changed lines.
                let has_body = chunks
                    .last()
                    .is_some_and(|chunk| !chunk.old.is_empty() || !chunk.new.is_empty());
                if !open || (marker.is_some() && has_body) {
                    chunks.push(Chunk {
                        context: Vec::new(),
                        old: Vec::new(),
                        new: Vec::new(),
                        at_end: false,
                    });
                    open = true;
                }
                let Some(chunk) = chunks.last_mut() else {
                    continue;
                };
                if let Some(header) = marker {
                    let header = header.strip_prefix(' ').unwrap_or(header);
                    if !header.trim().is_empty() {
                        chunk.context.push(header.to_string());
                    }
                } else if let Some(text) = line.strip_prefix('+') {
                    chunk.new.push(text.into());
                } else if let Some(text) = line.strip_prefix('-') {
                    chunk.old.push(text.into());
                } else if let Some(text) = line.strip_prefix(' ') {
                    chunk.old.push(text.into());
                    chunk.new.push(text.into());
                } else if line.is_empty() {
                    chunk.old.push(String::new());
                    chunk.new.push(String::new());
                } else {
                    return Err(format!(
                        "a line in an update starts with a space, `+`, `-` or `@@`: {line}"
                    ));
                }
            }
            if chunks.is_empty() && move_to.is_none() {
                return Err(format!("the update of {} changes nothing", path.trim()));
            }
            ops.push(Op::Update {
                path: path.trim().into(),
                move_to,
                chunks,
            });
        } else if !line.is_empty() {
            return Err(format!("unexpected line in the patch: {line}"));
        }
    }
    if ops.is_empty() {
        return Err("the patch is empty".into());
    }
    Ok(ops)
}

/// Every path the patch would change.
pub fn paths(input: &str) -> Result<Vec<String>, String> {
    Ok(parse(input)?
        .into_iter()
        .flat_map(|op| match op {
            Op::Add { path, .. } | Op::Delete { path } => vec![path],
            Op::Update { path, move_to, .. } => std::iter::once(path).chain(move_to).collect(),
        })
        .collect())
}

/// Typographic characters a model may have written as their plain forms.
fn plain(line: &str) -> String {
    line.trim()
        .chars()
        .map(|c| match c {
            '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
            '\u{2018}'..='\u{201B}' => '\'',
            '\u{201C}'..='\u{201F}' => '"',
            '\u{00A0}' | '\u{2002}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}' => ' ',
            other => other,
        })
        .collect()
}

/// Where `wanted` appears in `lines` at or after `from`, allowing less and
/// less exact matches.
fn seek(lines: &[String], wanted: &[String], from: usize, at_end: bool) -> Option<usize> {
    let last = lines.len().checked_sub(wanted.len())?;
    let exact: fn(&str) -> String = |line| line.to_string();
    let ends: fn(&str) -> String = |line| line.trim_end().to_string();
    let trimmed: fn(&str) -> String = |line| line.trim().to_string();
    for normal in [exact, ends, trimmed, plain as fn(&str) -> String] {
        let wanted: Vec<String> = wanted.iter().map(|line| normal(line)).collect();
        let fits = |start: usize| {
            wanted
                .iter()
                .enumerate()
                .all(|(offset, line)| normal(&lines[start + offset]) == *line)
        };
        if at_end && last >= from && fits(last) {
            return Some(last);
        }
        if let Some(found) = (from..=last).find(|start| fits(*start)) {
            return Some(found);
        }
    }
    None
}

fn update(path: &str, content: &str, chunks: &[Chunk]) -> Result<String, String> {
    let windows = content.contains("\r\n");
    let mut lines: Vec<String> = content
        .split('\n')
        .map(|line| {
            if windows {
                line.strip_suffix('\r').unwrap_or(line).to_string()
            } else {
                line.to_string()
            }
        })
        .collect();
    if lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    // `(start, lines replaced, replacement)`, in file order.
    let mut edits: Vec<(usize, usize, &[String])> = Vec::new();
    let mut from = 0;
    for chunk in chunks {
        for context in &chunk.context {
            let found = seek(&lines, std::slice::from_ref(context), from, false)
                .ok_or_else(|| format!("{path}: the line `{context}` after `@@` was not found"))?;
            from = found + 1;
        }
        if chunk.old.is_empty() {
            let at = if chunk.context.is_empty() {
                lines.len()
            } else {
                from
            };
            edits.push((at, 0, &chunk.new));
            continue;
        }
        let found = seek(&lines, &chunk.old, from, chunk.at_end).ok_or_else(|| {
            format!(
                "{path}: these lines were not found, read the file again:\n{}",
                chunk.old.join("\n")
            )
        })?;
        edits.push((found, chunk.old.len(), &chunk.new));
        from = found + chunk.old.len();
    }
    for (start, count, new) in edits.into_iter().rev() {
        lines.splice(start..start + count, new.iter().cloned());
    }
    let ending = if windows { "\r\n" } else { "\n" };
    let mut result = lines.join(ending);
    if !result.is_empty() {
        result.push_str(ending);
    }
    Ok(result)
}

fn read(path: &Path, name: &str) -> Result<String, String> {
    fs::read_to_string(path).map_err(|error| format!("{name}: {error}"))
}

/// Applies the whole patch, or nothing if any part of it does not fit.
pub fn apply(cwd: &Path, input: &str, journal: &Journal) -> Result<String, String> {
    let ops = parse(input)?;
    // `(path, new content or None to remove)`, worked out before writing.
    let mut writes: Vec<(PathBuf, Option<String>)> = Vec::new();
    let mut report = Vec::new();
    for op in &ops {
        let resolve = |path: &str| super::resolve(cwd, path);
        match op {
            Op::Add { path, content } => {
                let target = resolve(path);
                if target.exists() {
                    return Err(format!("{path} already exists: use `*** Update File`"));
                }
                writes.push((target, Some(content.clone())));
                report.push(format!("A {path}"));
            }
            Op::Delete { path } => {
                let target = resolve(path);
                if !target.is_file() {
                    return Err(format!("{path} is not a file that can be deleted"));
                }
                writes.push((target, None));
                report.push(format!("D {path}"));
            }
            Op::Update {
                path,
                move_to,
                chunks,
            } => {
                let source = resolve(path);
                let result = update(path, &read(&source, path)?, chunks)?;
                match move_to {
                    Some(new_path) => {
                        let target = resolve(new_path);
                        if target.exists() {
                            return Err(format!("{new_path} already exists"));
                        }
                        writes.push((target, Some(result)));
                        writes.push((source, None));
                        report.push(format!("M {path} -> {new_path}"));
                    }
                    None => {
                        writes.push((source, Some(result)));
                        report.push(format!("M {path}"));
                    }
                }
            }
        }
    }
    let mut seen = std::collections::HashSet::new();
    if !writes.iter().all(|(path, _)| seen.insert(path.clone())) {
        return Err("the patch names the same file twice: put its changes together".into());
    }
    let touched: Vec<PathBuf> = writes.iter().map(|(path, _)| path.clone()).collect();
    journal.track(&touched, || {
        for (path, content) in &writes {
            let result = match content {
                Some(content) => path
                    .parent()
                    .map_or(Ok(()), fs::create_dir_all)
                    .and_then(|()| fs::write(path, content)),
                None => fs::remove_file(path),
            };
            result.map_err(|error| format!("{}: {error}", path.display()))?;
        }
        Ok::<(), String>(())
    })?;
    Ok(format!(
        "Success. Updated the following files:\n{}",
        report.join("\n")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(files: &[(&str, &str)], patch: &str) -> (tempfile::TempDir, Result<String, String>) {
        let temp = tempfile::tempdir().unwrap();
        for (name, content) in files {
            fs::write(temp.path().join(name), content).unwrap();
        }
        let journal = Journal::new(temp.path().join(".journal"));
        let result = apply(temp.path(), patch, &journal);
        (temp, result)
    }

    fn text(temp: &tempfile::TempDir, name: &str) -> String {
        fs::read_to_string(temp.path().join(name)).unwrap()
    }

    #[test]
    fn adds_updates_moves_and_deletes() {
        let (temp, result) = run(
            &[
                ("a.rs", "fn a() {\n    one();\n}\nfn b() {\n    one();\n}\n"),
                ("old", "x\n"),
            ],
            "*** Begin Patch\n*** Add File: new/n.txt\n+hello\n+world\n*** Update File: a.rs\n*** Move to: b.rs\n@@ fn b() {\n-    one();\n+    two();\n*** Delete File: old\n*** End Patch",
        );
        assert_eq!(
            result.unwrap(),
            "Success. Updated the following files:\nA new/n.txt\nM a.rs -> b.rs\nD old"
        );
        assert_eq!(text(&temp, "new/n.txt"), "hello\nworld\n");
        assert_eq!(
            text(&temp, "b.rs"),
            "fn a() {\n    one();\n}\nfn b() {\n    two();\n}\n"
        );
        assert!(!temp.path().join("a.rs").exists());
        assert!(!temp.path().join("old").exists());
    }

    #[test]
    fn matching_forgives_whitespace_and_typography() {
        let (temp, result) = run(
            &[("f", "  let s = “hi”;  \nnext\n")],
            "*** Begin Patch\n*** Update File: f\n@@\n-let s = \"hi\";\n+let s = \"yo\";\n next\n*** End Patch",
        );
        result.unwrap();
        assert_eq!(text(&temp, "f"), "let s = \"yo\";\nnext\n");
    }

    #[test]
    fn several_chunks_end_of_file_and_windows_line_endings() {
        let (temp, result) = run(
            &[("f", "a\r\nb\r\nc\r\nb\r\n")],
            "*** Begin Patch\n*** Update File: f\n@@\n-a\n+A\n@@\n-b\n+B\n*** End of File\n*** End Patch",
        );
        result.unwrap();
        assert_eq!(text(&temp, "f"), "A\r\nb\r\nc\r\nB\r\n");
    }

    #[test]
    fn a_patch_that_does_not_fit_changes_nothing() {
        let (temp, result) = run(
            &[("a", "one\n"), ("b", "two\n")],
            "*** Begin Patch\n*** Update File: a\n@@\n-one\n+1\n*** Update File: b\n@@\n-three\n+3\n*** End Patch",
        );
        assert!(result.unwrap_err().contains("not found"));
        assert_eq!(text(&temp, "a"), "one\n");
        for broken in [
            "*** Update File: a",
            "*** Begin Patch\n*** End Patch",
            "*** Begin Patch\n*** Add File: x\nno plus\n*** End Patch",
            "*** Begin Patch\n*** Add File: a\n+again\n*** End Patch",
        ] {
            assert!(run(&[("a", "one\n")], broken).1.is_err(), "{broken}");
        }
    }

    #[test]
    fn lists_every_path() {
        let paths = paths(
            "*** Begin Patch\n*** Update File: a\n*** Move to: ../b\n*** Delete File: c\n*** End Patch",
        )
        .unwrap();
        assert_eq!(paths, ["a", "../b", "c"]);
    }
}
