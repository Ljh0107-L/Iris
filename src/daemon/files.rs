//! Browsing the files of a conversation's folder.

use std::io::Read;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::git;

const TEXT_PREVIEW_BYTES: usize = 1024 * 1024;
const IMAGE_PREVIEW_BYTES: u64 = 20 * 1024 * 1024;
const PDF_PREVIEW_BYTES: u64 = 32 * 1024 * 1024;
const DOWNLOAD_BYTES: u64 = 64 * 1024 * 1024;
const SEARCH_RESULTS: usize = 50;
const SEARCH_SCANNED: usize = 20_000;
/// Folders that are never worth offering by name.
const SKIPPED: [&str; 10] = [
    ".git",
    "node_modules",
    "target",
    "dist",
    "build",
    ".venv",
    "venv",
    "__pycache__",
    ".cache",
    ".next",
];

/// A path as the interface names it: absolute, `~/…`, or relative to `cwd`.
pub fn resolve(cwd: &Path, path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    if path.is_empty() {
        return cwd.to_path_buf();
    }
    cwd.join(path)
}

pub fn list(cwd: &Path, path: &str) -> Result<Value, String> {
    let dir = resolve(cwd, path);
    let read = std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut entries: Vec<(bool, String)> = read
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == ".DS_Store" {
                return None;
            }
            // Follows links, so a linked folder opens like a folder.
            Some((entry.path().is_dir(), name))
        })
        .collect();
    entries.sort_by_cached_key(|(dir, name)| (!*dir, name.to_lowercase()));
    Ok(json!({
        "path": dir,
        "entries": entries
            .into_iter()
            .map(|(dir, name)| json!({"name": name, "dir": dir}))
            .collect::<Vec<_>>(),
    }))
}

pub fn image_type(path: &Path) -> Option<&'static str> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "svg" => Some("image/svg+xml"),
        "bmp" => Some("image/bmp"),
        "ico" => Some("image/x-icon"),
        _ => None,
    }
}

fn regular_file(cwd: &Path, path: &str) -> Result<(PathBuf, u64), String> {
    let file = resolve(cwd, path);
    let metadata = std::fs::metadata(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    if !metadata.is_file() {
        return Err(format!("{} is not a regular file", file.display()));
    }
    Ok((file, metadata.len()))
}

pub fn read(cwd: &Path, path: &str) -> Result<Value, String> {
    let (file, size) = regular_file(cwd, path)?;
    let preview = |kind: &str, media: &str, limit: u64| {
        let mut result = json!({"path": file, "size": size, "kind": kind, "dataUrl": null});
        if size <= limit {
            let bytes = std::fs::read(&file).map_err(|e| e.to_string())?;
            result["dataUrl"] = Value::String(format!("data:{media};base64,{}", base64(&bytes)));
        }
        Ok(result)
    };
    if let Some(media) = image_type(&file) {
        return preview("image", media, IMAGE_PREVIEW_BYTES);
    }
    if file
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
    {
        return preview("pdf", "application/pdf", PDF_PREVIEW_BYTES);
    }
    let mut bytes = Vec::new();
    std::fs::File::open(&file)
        .map_err(|e| e.to_string())?
        .take(TEXT_PREVIEW_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.contains(&0) {
        return Ok(json!({"path": file, "size": size, "kind": "binary"}));
    }
    let truncated = bytes.len() > TEXT_PREVIEW_BYTES;
    bytes.truncate(TEXT_PREVIEW_BYTES);
    Ok(json!({
        "path": file,
        "size": size,
        "kind": "text",
        "content": String::from_utf8_lossy(&bytes),
        "truncated": truncated,
    }))
}

/// The whole file, to save somewhere else.
pub fn bytes(cwd: &Path, path: &str) -> Result<Value, String> {
    let (file, size) = regular_file(cwd, path)?;
    if size > DOWNLOAD_BYTES {
        return Err("files larger than 64 MB cannot be downloaded here".into());
    }
    let content = std::fs::read(&file).map_err(|e| e.to_string())?;
    let name = file.file_name().map(|n| n.to_string_lossy());
    Ok(json!({"name": name, "data": base64(&content)}))
}

/// Every file git knows or would add; outside a repository, a bounded walk.
fn all_files(root: &Path) -> Vec<String> {
    let args = [
        "ls-files",
        "-z",
        "--cached",
        "--others",
        "--exclude-standard",
    ];
    if let Some(output) = git::output(root, &args) {
        return output
            .split(|b| *b == 0)
            .filter(|p| !p.is_empty())
            .take(SEARCH_SCANNED)
            .map(|p| String::from_utf8_lossy(p).into_owned())
            .collect();
    }
    let mut found = Vec::new();
    let mut pending = std::collections::VecDeque::from([(root.to_path_buf(), 0)]);
    while let Some((dir, depth)) = pending.pop_front() {
        let Ok(read) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in read.filter_map(Result::ok) {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                if depth < 5 && !SKIPPED.contains(&name.as_str()) {
                    pending.push_back((entry.path(), depth + 1));
                }
            } else if name != ".DS_Store"
                && let Ok(relative) = entry.path().strip_prefix(root)
            {
                found.push(relative.to_string_lossy().into_owned());
                if found.len() >= SEARCH_SCANNED {
                    return found;
                }
            }
        }
    }
    found
}

/// Files and folders whose path matches `query`: names that start with it
/// first, then names that contain it, then paths that do.
pub fn search(root: &Path, query: &str) -> Value {
    ranked_matches(all_files(root), query)
}

fn ranked_matches(files: Vec<String>, query: &str) -> Value {
    let query = query.trim().trim_start_matches("./").to_lowercase();
    let mut folders = std::collections::BTreeSet::new();
    for file in &files {
        for dir in Path::new(file).ancestors().skip(1) {
            if dir.as_os_str().is_empty() || !folders.insert(format!("{}/", dir.display())) {
                break;
            }
        }
    }
    let mut ranked: Vec<(u8, usize, String)> = files
        .into_iter()
        .chain(folders)
        .filter_map(|path| {
            let lower = path.to_lowercase();
            let name = lower.trim_end_matches('/').rsplit('/').next()?;
            let rank = if name.starts_with(&query) {
                0
            } else if name.contains(&query) {
                1
            } else if lower.contains(&query) {
                2
            } else {
                return None;
            };
            let depth = path.trim_end_matches('/').matches('/').count();
            Some((rank, depth, path))
        })
        .collect();
    if ranked.len() > SEARCH_RESULTS {
        ranked.select_nth_unstable(SEARCH_RESULTS);
        ranked.truncate(SEARCH_RESULTS);
    }
    ranked.sort_unstable();
    Value::Array(
        ranked
            .into_iter()
            .map(|(_, _, path)| {
                let dir = path.ends_with('/');
                let name = path
                    .trim_end_matches('/')
                    .rsplit('/')
                    .next()
                    .unwrap_or(&path);
                json!({"path": path, "name": name, "dir": dir})
            })
            .collect(),
    )
}

pub use crate::util::{base64, decode_base64};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagrams_are_previewed_as_images_and_downloaded_unchanged() {
        let folder = tempfile::tempdir().unwrap();
        let name = "指标 plot.SVG";
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg"><text>指标</text></svg>"#;
        std::fs::write(folder.path().join(name), svg).unwrap();
        let preview = read(folder.path(), name).unwrap();
        assert_eq!(preview["kind"], "image");
        let saved = bytes(folder.path(), name).unwrap();
        assert_eq!(saved["name"], name);
        let encoded = base64(svg.as_bytes());
        assert_eq!(saved["data"], encoded);
        assert_eq!(
            preview["dataUrl"],
            format!("data:image/svg+xml;base64,{encoded}")
        );
    }

    #[test]
    fn search_limits_after_ranking_and_includes_each_folder_once() {
        let mut files: Vec<_> = (0..60).rev().map(|i| format!("src/xhit{i:02}")).collect();
        files.extend(["Hit/b".into(), "Hit/a".into(), "src/hit.rs".into()]);
        let results = ranked_matches(files, " ./HIT ");
        let hits = results.as_array().unwrap();
        assert_eq!(hits.len(), SEARCH_RESULTS);
        assert_eq!(hits[0], json!({"path": "Hit/", "name": "Hit", "dir": true}));
        assert_eq!(hits[1]["path"], "src/hit.rs");
        assert_eq!(hits[2]["path"], "src/xhit00");
        assert_eq!(hits.last().unwrap()["path"], "src/xhit47");
    }

    #[test]
    fn base64_round_trips() {
        for text in ["", "a", "ab", "abc", "abcd", "héllo wörld"] {
            let encoded = base64(text.as_bytes());
            assert_eq!(
                decode_base64(&encoded).unwrap(),
                text.as_bytes(),
                "{encoded}"
            );
        }
        assert_eq!(base64(b"hello"), "aGVsbG8=");
        assert!(decode_base64("!!").is_none());
    }
}
