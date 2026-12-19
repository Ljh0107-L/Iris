//! Test support: a fake provider that streams scripted replies and rejects
//! requests that break the rules the official documents state, plus a harness
//! that drives the real agent against it.
//!
//! Passing against this fake says nothing certain about the real services.

pub mod daemon;
pub mod harness;
pub mod rules;
pub mod script;
pub mod server;

use iris::message::Protocol;

/// Both the CLI and irisd start with the same local service and empty project.
pub fn test_home(protocol: Protocol, url: &str, extra: &str, limits: &str) -> tempfile::TempDir {
    // Keep the Unix socket path short.
    let temp = tempfile::Builder::new()
        .prefix("iris")
        .tempdir_in("/tmp")
        .unwrap();
    for dir in ["user-home", "project", "data"] {
        std::fs::create_dir(temp.path().join(dir)).unwrap();
    }
    let version = if protocol == Protocol::Gemini {
        "v1beta"
    } else {
        "v1"
    };
    let config = format!(
        "default = \"fake\"\n[providers.fake]\nprotocol = \"{}\"\nbase_url = \"{url}/{version}\"\nmodel = \"fake-model\"\napi_key = \"test-key\"\n{extra}\n[limits]\nretry_base_ms = 5\n{limits}\n",
        protocol.name(),
    );
    std::fs::write(temp.path().join("data/config.toml"), config).unwrap();
    temp
}

/// Copies a built program somewhere nothing else writes to. Cargo replaces
/// `target/debug/*` on every run, and on macOS a program started while its
/// file is being replaced can hang in the loader before `main`, or be killed.
pub fn private_copy(built: &std::path::Path, dir: &std::path::Path) -> std::path::PathBuf {
    // The CI test job owns its target directory; no other build can replace the binary.
    if std::env::var_os("IRIS_TEST_ISOLATED_BUILD").is_some() {
        return built.to_owned();
    }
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
