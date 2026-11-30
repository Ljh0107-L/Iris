//! Browsing the files of a conversation's folder.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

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
            let is_dir = std::fs::metadata(entry.path()).is_ok_and(|m| m.is_dir());
            Some((is_dir, name))
        })
        .collect();
    entries.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
    });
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
        _ => None,
    }
}

pub fn read(cwd: &Path, path: &str) -> Result<Value, String> {
    let file = resolve(cwd, path);
    let metadata = std::fs::metadata(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    if !metadata.is_file() {
        return Err(format!("{} is not a regular file", file.display()));
    }
    let size = metadata.len();
    let data_url = |media: &str, limit: u64| -> Result<Value, String> {
        if size > limit {
            return Ok(Value::Null);
        }
        let bytes = std::fs::read(&file).map_err(|e| e.to_string())?;
        Ok(json!(format!("data:{media};base64,{}", base64(&bytes))))
    };
    if let Some(media) = image_type(&file) {
        return Ok(json!({"path": file, "size": size, "kind": "image",
                         "dataUrl": data_url(media, IMAGE_PREVIEW_BYTES)?}));
    }
    if file
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
    {
        return Ok(json!({"path": file, "size": size, "kind": "pdf",
                         "dataUrl": data_url("application/pdf", PDF_PREVIEW_BYTES)?}));
    }
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(
        &mut std::io::Read::take(
            std::fs::File::open(&file).map_err(|e| e.to_string())?,
            TEXT_PREVIEW_BYTES as u64 + 1,
        ),
        &mut bytes,
    )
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
    let file = resolve(cwd, path);
    let metadata = std::fs::metadata(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    if !metadata.is_file() {
        return Err(format!("{} is not a regular file", file.display()));
    }
    if metadata.len() > DOWNLOAD_BYTES {
        return Err("files larger than 64 MB cannot be downloaded here".into());
    }
    let content = std::fs::read(&file).map_err(|e| e.to_string())?;
    let name = file.file_name().map(|n| n.to_string_lossy().into_owned());
    Ok(json!({"name": name, "data": base64(&content)}))
}

/// Every file git knows or would add; outside a repository, a bounded walk.
fn all_files(root: &Path) -> Vec<String> {
    let git = Command::new("git")
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .current_dir(root)
        .output();
    if let Ok(output) = git
        && output.status.success()
    {
        return output
            .stdout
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
    let query = query.trim().trim_start_matches("./").to_lowercase();
    let files = all_files(root);
    let mut folders = std::collections::BTreeSet::new();
    for file in &files {
        let mut parent = Path::new(file).parent();
        while let Some(dir) = parent.filter(|d| !d.as_os_str().is_empty()) {
            if !folders.insert(format!("{}/", dir.display())) {
                break;
            }
            parent = dir.parent();
        }
    }
    let mut ranked: Vec<(u8, usize, String)> = files
        .into_iter()
        .chain(folders)
        .filter_map(|path| {
            let lower = path.to_lowercase();
            let name = lower.trim_end_matches('/').rsplit('/').next()?.to_string();
            let rank = if query.is_empty() || name.starts_with(&query) {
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
    ranked.sort();
    json!(
        ranked
            .into_iter()
            .take(SEARCH_RESULTS)
            .map(|(_, _, path)| {
                let dir = path.ends_with('/');
                let name = path
                    .trim_end_matches('/')
                    .rsplit('/')
                    .next()
                    .unwrap_or(&path);
                json!({"path": path, "name": name, "dir": dir})
            })
            .collect::<Vec<_>>()
    )
}

pub fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let mut buffer = [0u8; 3];
        buffer[..chunk.len()].copy_from_slice(chunk);
        let value = u32::from_be_bytes([0, buffer[0], buffer[1], buffer[2]]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(TABLE[(value >> (18 - 6 * i)) as usize & 63] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

pub fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut buffer, mut bits) = (0u32, 0);
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\n' | b'\r' => continue,
            _ => return None,
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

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
