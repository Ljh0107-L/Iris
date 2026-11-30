//! The branch a conversation's folder is on.

use std::path::{Path, PathBuf};
use std::process::Command;

fn git(at: &Path, args: &[&str]) -> Option<String> {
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
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

pub fn branch(cwd: &Path) -> Option<String> {
    let root = PathBuf::from(git(cwd, &["rev-parse", "--show-toplevel"])?);
    git(&root, &["symbolic-ref", "--short", "-q", "HEAD"])
        .or_else(|| git(&root, &["rev-parse", "--short=12", "HEAD"]))
}
