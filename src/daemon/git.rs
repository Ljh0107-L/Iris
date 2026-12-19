//! Read-only Git queries, including the branch a conversation's folder is on.

use std::path::Path;
use std::process::Command;

/// Keep NUL-separated paths intact and use the folder's own worktree and index.
pub(super) fn output(at: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let mut command = Command::new("git");
    command
        .arg("--no-pager")
        .args(args)
        .current_dir(at)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C");
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
    ] {
        command.env_remove(name);
    }
    let output = command.output().ok()?;
    output.status.success().then_some(output.stdout)
}

pub fn branch(cwd: &Path) -> Option<String> {
    // Require a worktree, but don't round-trip its path through UTF-8.
    output(cwd, &["rev-parse", "--show-toplevel"])?;
    let head = output(cwd, &["symbolic-ref", "--short", "-q", "HEAD"])
        .or_else(|| output(cwd, &["rev-parse", "--short=12", "HEAD"]))?;
    Some(String::from_utf8_lossy(&head).trim().to_string())
}
