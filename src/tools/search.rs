//! Dedicated search tools so the model does not have to shell out to
//! grep/find: the machine may lack ripgrep, and a structured tool gives
//! capped, deterministic, path-relative results.

use std::fs;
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

fn missing(name: &str) -> ToolOutput {
    ToolOutput::error(format!("missing required string `{name}`"))
}

fn resolve_root(cwd: &Path, arguments: &Value) -> PathBuf {
    match arguments["path"].as_str().filter(|p| !p.is_empty()) {
        Some(p) => {
            let path = Path::new(p);
            if path.is_absolute() {
                path.to_path_buf()
            } else {
                cwd.join(path)
            }
        }
        None => cwd.to_path_buf(),
    }
}

/// Paths reported to the model are relative to the session cwd when possible,
/// so they can be handed straight to read_file/edit_file.
fn display_path(path: &Path, cwd: &Path) -> String {
    match path.strip_prefix(cwd) {
        Ok(rel) => rel.display().to_string(),
        Err(_) => path.display().to_string(),
    }
}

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
fn glob_regex(pattern: &str) -> regex::Regex {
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
    regex::Regex::new(&re).expect("the translation only escapes glob literals")
}

fn glob_matches(re: &regex::Regex, rel: &str, file_name: &str) -> bool {
    re.is_match(rel) || re.is_match(file_name)
}

/// `grep_files`: search file contents with a regular expression.
pub fn grep_files(arguments: &Value, cwd: &Path, max_output_chars: usize) -> ToolOutput {
    let Some(pattern) = arguments["pattern"].as_str() else {
        return missing("pattern");
    };
    if pattern.is_empty() {
        return ToolOutput::error("`pattern` must not be empty");
    }
    let ignore_case = arguments["ignore_case"].as_bool().unwrap_or(false);
    let glob = arguments["glob"].as_str().filter(|s| !s.is_empty());
    let hidden = arguments["hidden"].as_bool().unwrap_or(false);
    let max_matches = arguments["max_results"]
        .as_u64()
        .map(|n| (n as usize).clamp(1, MAX_MAX_MATCHES))
        .unwrap_or(DEFAULT_MAX_MATCHES);

    let regex = match RegexBuilder::new(pattern)
        .case_insensitive(ignore_case)
        .multi_line(true)
        .build()
    {
        Ok(regex) => regex,
        Err(error) => return ToolOutput::error(format!("invalid regex `{pattern}`: {error}")),
    };
    let glob_re = glob.map(glob_regex);
    let root = resolve_root(cwd, arguments);
    if !root.is_dir() {
        return ToolOutput::error(format!(
            "search path is not a directory: {}",
            root.display()
        ));
    }

    // (relative path, line number, trimmed line)
    let mut hits: Vec<(String, usize, String)> = Vec::new();
    let mut files_searched = 0usize;
    'walk: for file in walk_files(&root, hidden) {
        let rel = display_path(&file, cwd);
        let file_name = file
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        if let Some(glob_re) = &glob_re
            && !glob_matches(glob_re, &rel, &file_name)
        {
            continue;
        }
        let Ok(bytes) = fs::read(&file) else { continue };
        if bytes.len() as u64 > MAX_FILE_BYTES {
            continue;
        }
        // A NUL in the first block means binary; skip it.
        if bytes.iter().take(8192).any(|byte| *byte == 0) {
            continue;
        }
        files_searched += 1;
        let text = String::from_utf8_lossy(&bytes);
        for (index, line) in text.split('\n').enumerate() {
            if !regex.is_match(line) {
                continue;
            }
            let line = line.trim_end_matches('\r');
            let shown = if line.chars().count() > MAX_LINE_CHARS {
                let head: String = line.chars().take(MAX_LINE_CHARS).collect();
                format!("{head}…")
            } else {
                line.to_string()
            };
            hits.push((rel.clone(), index + 1, shown));
            if hits.len() >= max_matches {
                break 'walk;
            }
        }
    }

    if hits.is_empty() {
        return ToolOutput::ok(format!(
            "No matches for `{pattern}` in {files_searched} text files under {}.",
            root.display()
        ));
    }
    hits.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    let capped_hits = hits.len() >= max_matches;
    let mut out = hits
        .iter()
        .map(|(path, line, text)| format!("{path}:{line}:{text}"))
        .collect::<Vec<_>>()
        .join("\n");
    if capped_hits {
        out.push_str(&format!(
            "\n[limit: {max_matches} matches reached; narrow the pattern or set max_results higher]"
        ));
    }
    if let Some(cut) = crate::util::truncate_middle(&out, max_output_chars) {
        out = cut;
    }
    ToolOutput::ok(out)
}

/// `glob_files`: find paths matching a glob (`**/*.rs`, `*.toml`, `src/**`).
pub fn glob_files(arguments: &Value, cwd: &Path, max_output_chars: usize) -> ToolOutput {
    let Some(pattern) = arguments["pattern"].as_str() else {
        return missing("pattern");
    };
    if pattern.is_empty() {
        return ToolOutput::error("`pattern` must not be empty");
    }
    let hidden = arguments["hidden"].as_bool().unwrap_or(false);
    let max_files = arguments["max_results"]
        .as_u64()
        .map(|n| (n as usize).clamp(1, MAX_MAX_FILES))
        .unwrap_or(DEFAULT_MAX_FILES);

    let matcher = glob_regex(pattern);
    let root = resolve_root(cwd, arguments);
    if !root.is_dir() {
        return ToolOutput::error(format!(
            "search path is not a directory: {}",
            root.display()
        ));
    }

    let mut found: Vec<String> = Vec::new();
    for file in walk_files(&root, hidden) {
        let rel = display_path(&file, cwd);
        let file_name = file
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        if glob_matches(&matcher, &rel, &file_name) {
            found.push(rel);
            if found.len() >= max_files {
                break;
            }
        }
    }
    found.sort();

    if found.is_empty() {
        return ToolOutput::ok(format!(
            "No files match `{pattern}` under {}.",
            root.display()
        ));
    }
    let capped = found.len() >= max_files;
    let mut out = found.join("\n");
    if capped {
        out.push_str(&format!(
            "\n[limit: {max_files} files reached; narrow the pattern or set max_results higher]"
        ));
    }
    if let Some(cut) = crate::util::truncate_middle(&out, max_output_chars) {
        out = cut;
    }
    ToolOutput::ok(out)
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
