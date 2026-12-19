//! Dedicated search tools so the model does not have to shell out to
//! grep/find: the machine may lack ripgrep, and a structured tool gives
//! capped, deterministic, path-relative results.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use regex::RegexBuilder;
use serde_json::Value;

use crate::tools::ToolOutput;

const DEFAULT_MAX_MATCHES: usize = 200;
const MAX_MAX_MATCHES: usize = 1000;
const DEFAULT_MAX_FILES: usize = 500;
const MAX_MAX_FILES: usize = 2000;
/// Long lines are trimmed so one minified file cannot eat the whole result.
const MAX_LINE_CHARS: usize = 500;
/// Files larger than this are skipped (searching build artifacts is noise).
const MAX_FILE_BYTES: u64 = 2_000_000;

/// Dependency and VCS directories never walked, like a conservative ignore.
const SKIP_DIRS: [&str; 6] = [
    ".git",
    "node_modules",
    "target",
    "__pycache__",
    ".venv",
    "venv",
];

/// Recursively collect files. Directory order does not matter: callers sort.
fn walk_files(root: &Path, hidden: bool) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<_> = entries.filter_map(|entry| entry.ok()).collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') && !hidden {
                continue;
            }
            if SKIP_DIRS.contains(&name.as_ref()) {
                continue;
            }
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if file_type.is_dir() {
                stack.push(path);
            } else if file_type.is_file() {
                files.push(path);
            }
        }
    }
    files
}

/// Translate the small glob dialect (`*`, `?`, `**`) into an anchored regex.
fn glob_regex(pattern: &str) -> Result<regex::Regex, String> {
    let mut re = String::from("^");
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '*' => {
                if chars.peek() == Some(&'*') {
                    chars.next();
                    if chars.peek() == Some(&'/') {
                        chars.next();
                        // `**/` matches zero or more leading directories.
                        re.push_str("(?:.*/)?");
                    } else {
                        re.push_str(".*");
                    }
                } else {
                    re.push_str("[^/]*");
                }
            }
            '?' => re.push_str("[^/]"),
            // Escape regex metacharacters that are literal in a glob.
            '.' | '+' | '(' | ')' | '|' | '^' | '$' | '{' | '}' | '[' | ']' | '\\' => {
                re.push('\\');
                re.push(c);
            }
            _ => re.push(c),
        }
    }
    re.push('$');
    regex::Regex::new(&re).map_err(|error| format!("invalid glob `{pattern}`: {error}"))
}

/// Match both session-relative paths and bare filenames. Filter before
/// opening files and before applying either tool's result limit.
fn matching_files<'a>(
    root: &Path,
    cwd: &'a Path,
    hidden: bool,
    glob: Option<regex::Regex>,
) -> impl Iterator<Item = (PathBuf, String)> + 'a {
    walk_files(root, hidden)
        .into_iter()
        .filter_map(move |file| {
            let rel = file
                .strip_prefix(cwd)
                .unwrap_or(&file)
                .display()
                .to_string();
            if let Some(re) = &glob
                && !re.is_match(&rel)
                && !re.is_match(&file.file_name().unwrap_or_default().to_string_lossy())
            {
                return None;
            }
            Some((file, rel))
        })
}

fn finish(lines: &[String], limit: usize, unit: &str, max_chars: usize) -> String {
    let mut out = lines.join("\n");
    if lines.len() >= limit {
        out.push_str(&format!(
            "\n[limit: {limit} {unit} reached; narrow the pattern or set max_results higher]"
        ));
    }
    crate::util::truncate_middle(&out, max_chars).unwrap_or(out)
}

/// `grep_files`: search file contents with a regular expression.
pub fn grep_files(arguments: &Value, cwd: &Path, max_output_chars: usize) -> ToolOutput {
    search(arguments, cwd, max_output_chars, true).into()
}

/// `glob_files`: find paths matching a glob (`**/*.rs`, `*.toml`, `src/**`).
pub fn glob_files(arguments: &Value, cwd: &Path, max_output_chars: usize) -> ToolOutput {
    search(arguments, cwd, max_output_chars, false).into()
}

fn search(
    arguments: &Value,
    cwd: &Path,
    max_chars: usize,
    contents: bool,
) -> Result<String, String> {
    let pattern = arguments["pattern"]
        .as_str()
        .ok_or("missing required string `pattern`")?;
    if pattern.is_empty() {
        return Err("`pattern` must not be empty".into());
    }
    let (regex, glob, default, cap) = if contents {
        let regex = RegexBuilder::new(pattern)
            .case_insensitive(arguments["ignore_case"].as_bool().unwrap_or(false))
            .multi_line(true)
            .build()
            .map_err(|error| format!("invalid regex `{pattern}`: {error}"))?;
        let glob = arguments["glob"].as_str().filter(|s| !s.is_empty());
        (Some(regex), glob, DEFAULT_MAX_MATCHES, MAX_MAX_MATCHES)
    } else {
        (None, Some(pattern), DEFAULT_MAX_FILES, MAX_MAX_FILES)
    };
    let hidden = arguments["hidden"].as_bool().unwrap_or(false);
    let limit = arguments["max_results"]
        .as_u64()
        .map_or(default, |n| (n as usize).clamp(1, cap));
    let matcher = glob.map(glob_regex).transpose()?;
    let root = match arguments["path"].as_str().filter(|p| !p.is_empty()) {
        Some(p) => cwd.join(p),
        None => cwd.to_path_buf(),
    };
    if !root.is_dir() {
        return Err(format!(
            "search path is not a directory: {}",
            root.display()
        ));
    }
    let files = matching_files(&root, cwd, hidden, matcher);
    let Some(regex) = regex else {
        let mut found: Vec<_> = files.take(limit).map(|(_, rel)| rel).collect();
        if found.is_empty() {
            return Ok(format!(
                "No files match `{pattern}` under {}.",
                root.display()
            ));
        }
        found.sort();
        return Ok(finish(&found, limit, "files", max_chars));
    };

    // (relative path, line number, trimmed line)
    let mut hits: Vec<(String, usize, String)> = Vec::new();
    let mut files_searched = 0usize;
    let mut bytes = Vec::new();
    'walk: for (file, rel) in files {
        let Ok(file) = fs::File::open(file) else {
            continue;
        };
        bytes.clear();
        if file
            .take(MAX_FILE_BYTES + 1)
            .read_to_end(&mut bytes)
            .is_err()
            || bytes.len() as u64 > MAX_FILE_BYTES
        {
            continue;
        }
        // A NUL in the first block means binary; skip it.
        if bytes[..bytes.len().min(8192)].contains(&0) {
            continue;
        }
        files_searched += 1;
        let text = String::from_utf8_lossy(&bytes);
        for (index, line) in text.split('\n').enumerate() {
            if !regex.is_match(line) {
                continue;
            }
            let line = line.trim_end_matches('\r');
            let mut shown: String = line.chars().take(MAX_LINE_CHARS).collect();
            if shown.len() < line.len() {
                shown.push('…');
            }
            hits.push((rel.clone(), index + 1, shown));
            if hits.len() >= limit {
                break 'walk;
            }
        }
    }

    if hits.is_empty() {
        return Ok(format!(
            "No matches for `{pattern}` in {files_searched} text files under {}.",
            root.display()
        ));
    }
    hits.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    let lines = hits
        .into_iter()
        .map(|(path, line, text)| format!("{path}:{line}:{text}"))
        .collect::<Vec<_>>();
    Ok(finish(&lines, limit, "matches", max_chars))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn dir_with(files: &[(&str, &str)]) -> TempDir {
        let dir = TempDir::new().unwrap();
        for (relative, contents) in files {
            let path = dir.path().join(relative);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(path, contents).unwrap();
        }
        dir
    }

    fn args(value: serde_json::Value) -> Value {
        value
    }

    #[test]
    fn regex_errors_precede_path_errors_and_globs_cap_after_filtering() {
        let dir = dir_with(&[("a.txt", ""), ("b.rs", ""), ("c.rs", "")]);
        let invalid = serde_json::json!({"pattern": "[", "path": "absent"});
        let grep = grep_files(&invalid, dir.path(), 1000);
        assert!(grep.is_error && grep.output.contains("invalid regex"));
        let glob = glob_files(&invalid, dir.path(), 1000);
        assert!(glob.is_error && glob.output.contains("not a directory"));
        let query = serde_json::json!({"pattern":"*.rs", "max_results":0});
        let found = glob_files(&query, dir.path(), 1000);
        assert!(found.output.starts_with("b.rs\n[limit: 1 files reached"));
    }

    #[test]
    fn grep_finds_literal_and_regex_with_line_numbers() {
        let dir = dir_with(&[
            ("src/a.rs", "fn alpha() {\n    let marker = 1;\n}\n"),
            ("src/b.rs", "fn beta() {\n    // marker here\n}\n"),
            ("notes.txt", "nothing relevant\n"),
        ]);
        let out = grep_files(
            &args(serde_json::json!({"pattern": "marker"})),
            dir.path(),
            100_000,
        );
        assert!(!out.is_error, "{}", out.output);
        assert!(out.output.contains("src/a.rs:2:"), "{}", out.output);
        assert!(out.output.contains("src/b.rs:2:"), "{}", out.output);
        assert!(!out.output.contains("notes.txt"));

        let regex = grep_files(
            &args(serde_json::json!({"pattern": "fn (alpha|beta)"})),
            dir.path(),
            100_000,
        );
        assert!(
            regex.output.contains("src/a.rs:1:fn alpha()"),
            "{}",
            regex.output
        );
        assert!(
            regex.output.contains("src/b.rs:1:fn beta()"),
            "{}",
            regex.output
        );
    }

    #[test]
    fn grep_case_insensitive_and_glob_filter() {
        let dir = dir_with(&[("a.rs", "Marker\n"), ("b.txt", "MARKER\n")]);
        let out = grep_files(
            &args(serde_json::json!({"pattern": "marker", "ignore_case": true, "glob": "*.rs"})),
            dir.path(),
            100_000,
        );
        assert!(out.output.contains("a.rs:1:Marker"), "{}", out.output);
        assert!(!out.output.contains("b.txt"), "{}", out.output);
    }

    #[test]
    fn grep_bad_regex_is_an_error_not_a_panic() {
        let dir = dir_with(&[("a.rs", "x\n")]);
        let out = grep_files(
            &args(serde_json::json!({"pattern": "("})),
            dir.path(),
            100_000,
        );
        assert!(out.is_error);
        assert!(out.output.contains("invalid regex"));
    }

    #[test]
    fn grep_skips_hidden_and_dependency_dirs() {
        let dir = dir_with(&[
            (".hidden/x.rs", "marker\n"),
            ("node_modules/dep/x.rs", "marker\n"),
            ("src/x.rs", "marker\n"),
        ]);
        let out = grep_files(
            &args(serde_json::json!({"pattern": "marker"})),
            dir.path(),
            100_000,
        );
        assert!(out.output.contains("src/x.rs"), "{}", out.output);
        assert!(!out.output.contains(".hidden"), "{}", out.output);
        assert!(!out.output.contains("node_modules"), "{}", out.output);

        let with_hidden = grep_files(
            &args(serde_json::json!({"pattern": "marker", "hidden": true})),
            dir.path(),
            100_000,
        );
        assert!(
            with_hidden.output.contains(".hidden/x.rs"),
            "{}",
            with_hidden.output
        );
    }

    #[test]
    fn glob_matches_recursive_and_basename_patterns() {
        let dir = dir_with(&[
            ("src/main.rs", "x"),
            ("src/deep/lib.rs", "x"),
            ("Cargo.toml", "x"),
            ("README.md", "x"),
        ]);
        let recursive = glob_files(
            &args(serde_json::json!({"pattern": "**/*.rs"})),
            dir.path(),
            100_000,
        );
        assert!(
            recursive.output.contains("src/main.rs"),
            "{}",
            recursive.output
        );
        assert!(
            recursive.output.contains("src/deep/lib.rs"),
            "{}",
            recursive.output
        );
        assert!(!recursive.output.contains("Cargo.toml"));

        let basename = glob_files(
            &args(serde_json::json!({"pattern": "*.toml"})),
            dir.path(),
            100_000,
        );
        assert_eq!(basename.output.trim(), "Cargo.toml", "{}", basename.output);

        let none = glob_files(
            &args(serde_json::json!({"pattern": "**/*.py"})),
            dir.path(),
            100_000,
        );
        assert!(!none.is_error);
        assert!(none.output.contains("No files match"));
    }

    #[test]
    fn results_are_capped() {
        let dir = TempDir::new().unwrap();
        for i in 0..30 {
            fs::write(dir.path().join(format!("f{i}.rs")), "marker\n").unwrap();
        }
        let out = grep_files(
            &args(serde_json::json!({"pattern": "marker", "max_results": 5})),
            dir.path(),
            100_000,
        );
        assert_eq!(
            out.output
                .lines()
                .filter(|line| line.contains(":1:marker"))
                .count(),
            5
        );
        assert!(out.output.contains("5 matches reached"));
    }
}
