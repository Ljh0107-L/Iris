//! Test support: a fake provider that streams scripted replies and rejects
//! requests that break the rules the official documents state, plus a harness
//! that drives the real agent against it.
//!
//! Passing against this fake says nothing certain about the real services.

#![allow(dead_code)]

pub mod daemon;
pub mod harness;
pub mod rules;
pub mod script;
pub mod server;

/// Copies a built program somewhere nothing else writes to. Cargo replaces
/// `target/debug/*` on every run, and on macOS a program started while its
/// file is being replaced can hang in the loader before `main`, or be killed.
pub fn private_copy(built: &std::path::Path, dir: &std::path::Path) -> std::path::PathBuf {
    let name = built
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("program");
    for attempt in 0..100 {
        // A new path each time: macOS remembers what it saw at an old one.
        let copy = dir.join(format!("{name}-{attempt}"));
        let whole = std::fs::copy(built, &copy).is_ok()
            && matches!(
                (std::fs::read(built), std::fs::read(&copy)),
                (Ok(a), Ok(b)) if a == b
            );
        if whole {
            return copy;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("could not copy {}", built.display());
}
