//! Content search runs a private ripgrep process. File lookup uses ripgrep's
//! walker and glob dialect without spawning a process or indexing the tree.

use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use globset::{GlobBuilder, GlobMatcher};
use ignore::WalkBuilder;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use super::{CallContext, ToolOutput};

const SKIP: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "__pycache__",
    ".venv",
    "venv",
];
const INTERRUPTED: &str = "Interrupted by the user during file search.";
const TIMEOUT: Duration = Duration::from_secs(30);
static WORKERS: Semaphore = Semaphore::const_new(4);

pub(super) async fn run(args: Value, context: &CallContext, contents: bool) -> ToolOutput {
    let cwd = context.toolbox.cwd.clone();
    let max_chars = context.toolbox.max_output_chars;
    bounded(&context.stop, TIMEOUT, |stop| async move {
        search(args, cwd, contents, max_chars, stop).await
    })
    .await
}

// Dropping the future kills rg. A blocking walk may still be inside a syscall;
// signal it separately and release the turn without waiting for that syscall.
async fn bounded<F: Future<Output = Result<String, String>>>(
    stop: &CancellationToken,
    timeout: Duration,
    start: impl FnOnce(CancellationToken) -> F,
) -> ToolOutput {
    let worker = stop.child_token();
    let _cancel = worker.clone().drop_guard();
    tokio::select! {
        biased;
        _ = stop.cancelled() => ToolOutput::error(INTERRUPTED),
        _ = tokio::time::sleep(timeout) => ToolOutput::error(format!(
            "Search timed out after {} seconds. Narrow the path or glob.", timeout.as_secs()
        )),
        result = start(worker) => result.into(),
    }
}

struct Query {
    cwd: PathBuf,
    root: PathBuf,
    hidden: bool,
    glob: Option<GlobMatcher>,
    limit: usize,
}

impl Query {
    // Keep session-relative paths for the UI even for a search in a subdirectory.
    fn matched_path(&self, file: &Path) -> Option<String> {
        let rel = file.strip_prefix(&self.cwd).unwrap_or(file);
        if let Some(glob) = &self.glob
            && !glob.is_match(rel)
            && !glob.is_match(rel.file_name().unwrap_or_default())
        {
            return None;
        }
        Some(rel.display().to_string())
    }

    fn files(&self, stop: &CancellationToken) -> Result<Vec<String>, String> {
        if stop.is_cancelled() {
            return Err(INTERRUPTED.into());
        }
        let walker = WalkBuilder::new(&self.root)
            .hidden(!self.hidden)
            .require_git(true)
            .follow_links(false)
            .sort_by_file_name(|a, b| a.cmp(b))
            .filter_entry(|entry| {
                entry.depth() == 0 || !SKIP.contains(&entry.file_name().to_string_lossy().as_ref())
            })
            .build();
        let mut found = Vec::new();
        for entry in walker {
            if stop.is_cancelled() {
                return Err(INTERRUPTED.into());
            }
            let Ok(entry) = entry else { continue };
            if entry.file_type().is_some_and(|ty| ty.is_file())
                && let Some(path) = self.matched_path(entry.path())
            {
                found.push(path);
                if found.len() == self.limit {
                    break;
                }
            }
        }
        found.sort();
        Ok(found)
    }
}

async fn search(
    args: Value,
    cwd: PathBuf,
    contents: bool,
    max_chars: usize,
    stop: CancellationToken,
) -> Result<String, String> {
    let permit = WORKERS
        .acquire()
        .await
        .expect("search semaphore stays open");
    let pattern = args["pattern"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("`pattern` must not be empty")?;
    let root = cwd.join(args["path"].as_str().unwrap_or(""));
    if !tokio::fs::metadata(&root).await.is_ok_and(|m| m.is_dir()) {
        return Err(format!(
            "search path is not a directory: {}",
            root.display()
        ));
    }
    let glob = if contents {
        args["glob"].as_str().filter(|s| !s.is_empty())
    } else {
        Some(pattern)
    };
    let matcher = glob
        .map(|g| {
            GlobBuilder::new(g)
                .literal_separator(true)
                .build()
                .map(|g| g.compile_matcher())
                .map_err(|e| format!("invalid glob: {e}"))
        })
        .transpose()?;
    let (default, cap, unit) = if contents {
        (200, 1000, "matches")
    } else {
        (500, 2000, "files")
    };
    let limit = args["max_results"]
        .as_u64()
        .unwrap_or(default)
        .clamp(1, cap) as usize;
    let query = Query {
        cwd,
        root,
        hidden: args["hidden"] == true,
        glob: matcher,
        limit,
    };
    let location = query.root.display().to_string();
    let lines = if contents {
        let command = rg_command(&query, pattern, args["ignore_case"] == true, glob);
        grep(command, &query).await?
    } else {
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            query.files(&stop)
        })
        .await
        .map_err(|e| format!("File search failed: {e}"))??
    };
    if lines.is_empty() {
        return Ok(format!(
            "No {} `{pattern}` under {location}.",
            if contents {
                "matches for"
            } else {
                "files match"
            }
        ));
    }
    let mut text = lines.join("\n");
    if lines.len() >= limit {
        text.push_str(&format!(
            "\n[limit: {limit} {unit} reached; narrow the pattern or set max_results higher]"
        ));
    }
    Ok(crate::util::truncate_middle(&text, max_chars).unwrap_or(text))
}

fn rg_path() -> PathBuf {
    if let Ok(exe) = std::env::current_exe()
        && let Some(resources) = exe.parent()
        && resources.ends_with("Resources")
    {
        return resources.join("ripgrep/rg");
    }
    #[cfg(any(debug_assertions, test))]
    {
        let local = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/rg-dist/bin/rg");
        if local.is_file() {
            return local;
        }
    }
    "rg".into()
}

fn rg_command(query: &Query, pattern: &str, insensitive: bool, glob: Option<&str>) -> Command {
    let mut cmd = Command::new(rg_path());
    cmd.args([
        "--no-config",
        "--no-heading",
        "--color=never",
        "--null",
        "--line-number",
        "--with-filename",
        "--line-buffered",
        "--threads=2",
        "--no-mmap",
        "--max-filesize=2000000",
    ]);
    if insensitive {
        cmd.arg("--ignore-case");
    }
    if query.hidden {
        cmd.arg("--hidden");
    }
    // A positive --glob overrides .gitignore and hidden-file rules. A file
    // type narrows the walk without opting ignored files back in.
    if let Some(g) = glob.map(|g| g.strip_prefix("**/").unwrap_or(g))
        && !g.contains(['/', ':'])
    {
        cmd.arg("--type-add")
            .arg(format!("iris:{g}"))
            .args(["--type", "iris"]);
    }
    for name in SKIP {
        cmd.arg("--glob").arg(format!("!{name}"));
    }
    cmd.arg("--regexp").arg(pattern).arg("--").arg(&query.root);
    cmd
}

async fn grep(mut command: Command, query: &Query) -> Result<Vec<String>, String> {
    let mut child = command
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Cannot start ripgrep: {e}"))?;
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let stderr = child.stderr.take().unwrap();
    // Drain diagnostics concurrently, including after the diagnostic cap.
    let diagnostics = async {
        let mut bytes = Vec::new();
        let mut prefix = stderr.take(8192);
        prefix.read_to_end(&mut bytes).await?;
        tokio::io::copy(&mut prefix.into_inner(), &mut tokio::io::sink()).await?;
        Ok::<_, io::Error>(String::from_utf8_lossy(&bytes).trim().to_owned())
    };
    let collect = async {
        let mut hits = Vec::new();
        let mut path = Vec::new();
        let mut line = Vec::new();
        loop {
            path.clear();
            if stdout.read_until(0, &mut path).await? == 0 {
                break;
            }
            // --null separates the path from line_number:text even for names
            // containing colons or newlines. Never parse a path as a shell word.
            path.pop();
            line.clear();
            stdout.read_until(b'\n', &mut line).await?;
            let file = Path::new(std::ffi::OsStr::from_bytes(&path));
            let Some(rel) = query.matched_path(file) else {
                continue;
            };
            let record = String::from_utf8_lossy(&line);
            let Some((number, text)) = record.split_once(':') else {
                continue;
            };
            let text = text.trim_end_matches(['\r', '\n']);
            let mut shown: String = text.chars().take(500).collect();
            if shown.len() < text.len() {
                shown.push('…');
            }
            hits.push((rel, number.parse::<usize>().unwrap_or_default(), shown));
            if hits.len() == query.limit {
                child.start_kill()?;
                break;
            }
        }
        Ok::<_, io::Error>((hits, child.wait().await?))
    };
    let ((mut hits, status), error) = tokio::try_join!(collect, diagnostics)
        .map_err(|e| format!("Cannot read ripgrep results: {e}"))?;
    if hits.len() < query.limit && !matches!(status.code(), Some(0 | 1)) {
        return Err(format!("ripgrep failed ({status}): {error}"));
    }
    hits.sort_unstable();
    Ok(hits
        .into_iter()
        .map(|(file, number, text)| format!("{file}:{number}:{text}"))
        .collect())
}

#[cfg(test)]
mod tests;
