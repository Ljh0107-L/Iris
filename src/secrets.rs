//! Where API keys saved from the app are kept.
//!
//! On this Mac they live in the Keychain. On an SSH host they stay in memory:
//! the app sends them when it connects and they are never written there.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Environment variable that picks another store, for tests:
/// `memory`, or the path of a keychain file to create and use.
const OVERRIDE: &str = "IRIS_KEYCHAIN";

pub trait Store: Send + Sync {
    fn get(&self, name: &str) -> Option<String>;
    fn set(&self, name: &str, value: &str) -> Result<(), String>;
    fn delete(&self, name: &str) -> Result<(), String>;
}

#[derive(Default)]
pub struct Memory {
    values: Mutex<HashMap<String, String>>,
}

impl Store for Memory {
    fn get(&self, name: &str) -> Option<String> {
        self.values
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(name)
            .cloned()
    }

    fn set(&self, name: &str, value: &str) -> Result<(), String> {
        self.values
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(name.into(), value.into());
        Ok(())
    }

    fn delete(&self, name: &str) -> Result<(), String> {
        self.values
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(name);
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod keychain {
    use std::collections::HashMap;
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::Mutex;

    use security_framework::os::macos::keychain::{CreateOptions, SecKeychain};

    const SERVICE: &str = "dev.iris.provider-key";
    /// `errSecItemNotFound` (Security.framework C API).
    const NOT_FOUND: i32 = -25300;
    /// `/usr/bin/security` exit status for `errSecItemNotFound`.
    const CLI_NOT_FOUND: i32 = 44;
    /// Apple's stable CLI: used for production keychain access so the ACL
    /// trusts a binary whose signature never changes with Iris releases.
    const SECURITY_CLI: &str = "/usr/bin/security";
    /// `security -i` reads no longer lines than this.
    const MAX_STDIN_LINE: usize = 4096;

    /// `args` as one command for `security -i`, or `None` if they cannot be
    /// given that way.
    pub(super) fn stdin_line(args: &[&str]) -> Option<String> {
        if args.iter().any(|arg| arg.contains(['\n', '\r', '\0'])) {
            return None;
        }
        let quoted: Vec<String> = args
            .iter()
            .map(|arg| format!("\"{}\"", arg.replace('\\', "\\\\").replace('"', "\\\"")))
            .collect();
        let line = format!("{}\n", quoted.join(" "));
        (line.len() < MAX_STDIN_LINE).then_some(line)
    }

    /// Runs `security` with arguments that hold a key. They go to its standard
    /// input, so the key does not show in the list of processes; only one too
    /// long for that is passed as an argument. What it prints is dropped: it
    /// may repeat the key.
    pub(super) fn run_with_secret(args: &[&str]) -> Result<(), String> {
        let line = stdin_line(args);
        let mut command = Command::new(SECURITY_CLI);
        if line.is_some() {
            command.arg("-i").stdin(Stdio::piped());
        } else {
            command.args(args).stdin(Stdio::null());
        }
        let failed = |error: std::io::Error| format!("could not run {SECURITY_CLI}: {error}");
        let mut child = command
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(failed)?;
        if let (Some(line), Some(mut input)) = (line, child.stdin.take()) {
            input.write_all(line.as_bytes()).map_err(failed)?;
        }
        let status = child.wait().map_err(failed)?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("{SECURITY_CLI} could not save the key ({status})"))
        }
    }

    enum CliRead {
        Found(String),
        NotFound,
        Error,
    }

    pub struct Keychain {
        /// Opened upfront only for test keychain files. Production login
        /// keychain operations go through `/usr/bin/security`.
        keychain: Option<SecKeychain>,
        /// Keeps data directories apart: one account per directory and name.
        scope: String,
        /// `Some` for a test-only keychain file (Rust API, no ACL work);
        /// `None` for the user's login keychain (stable CLI + open ACL).
        file: Option<PathBuf>,
        /// Process-lifetime cache for production login keychain lookups so
        /// saving providers, listing settings, and starting turns do not
        /// repeatedly shell out or prompt the Keychain.
        cache: Mutex<HashMap<String, Option<String>>>,
    }

    impl Keychain {
        pub fn login(scope: String) -> Result<Keychain, String> {
            Ok(Keychain {
                keychain: None,
                scope,
                file: None,
                cache: Mutex::default(),
            })
        }

        /// A keychain file of its own, so tests never touch the user's.
        pub fn file(path: &Path, scope: String) -> Result<Keychain, String> {
            const PASSWORD: &str = "iris-test-keychain";
            let keychain = if path.exists() {
                let mut keychain = SecKeychain::open(path).map_err(|e| e.to_string())?;
                keychain.unlock(Some(PASSWORD)).map_err(|e| e.to_string())?;
                keychain
            } else {
                CreateOptions::new()
                    .password(PASSWORD)
                    .create(path)
                    .map_err(|e| e.to_string())?
            };
            Ok(Keychain {
                keychain: Some(keychain),
                scope,
                file: Some(path.to_path_buf()),
                cache: Mutex::default(),
            })
        }

        fn account(&self, name: &str) -> String {
            format!("{}:{name}", self.scope)
        }

        /// Read through the in-process Security framework API.
        fn read_api(&self, name: &str) -> Option<String> {
            let owned;
            let keychain = match &self.keychain {
                Some(keychain) => keychain,
                None => {
                    owned = SecKeychain::default().ok()?;
                    &owned
                }
            };
            let (password, _) = keychain
                .find_generic_password(SERVICE, &self.account(name))
                .ok()?;
            String::from_utf8(password.as_ref().to_vec()).ok()
        }

        fn run_security(&self, args: &[&str]) -> Option<std::process::Output> {
            std::process::Command::new(SECURITY_CLI)
                .args(args)
                .output()
                .ok()
        }

        /// Marker file for the one-time open-ACL migration of an account.
        fn acl_marker(&self, account: &str) -> PathBuf {
            let mut hasher = DefaultHasher::new();
            account.hash(&mut hasher);
            Path::new(&self.scope)
                .join("run")
                .join(format!(".keychain-acl-{:016x}", hasher.finish()))
        }

        fn write_marker(&self, account: &str) {
            let marker = self.acl_marker(account);
            if let Some(parent) = marker.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(&marker, b"v1\n");
        }

        fn remove_marker(&self, account: &str) {
            let _ = std::fs::remove_file(self.acl_marker(account));
        }

        /// Create (or replace) the item with a genuinely open ACL (`-A`).
        /// An in-place `-U -A` keeps any older restrictive ACL, so any existing
        /// item is deleted first before adding fresh with `-A`, and the marker
        /// is written immediately so subsequent reads never recreate it again.
        fn write_open_acl(&self, name: &str, value: &str) -> Result<(), String> {
            let account = self.account(name);
            let _ = self.run_security(&["delete-generic-password", "-s", SERVICE, "-a", &account]);
            run_with_secret(&[
                "add-generic-password",
                "-s",
                SERVICE,
                "-a",
                &account,
                "-w",
                value,
                "-A",
            ])?;
            self.write_marker(&account);
            Ok(())
        }

        /// Delete through the stable system CLI so renaming or removing a
        /// provider never calls `SecKeychain::find_generic_password` as irisd.
        fn delete_cli(&self, name: &str) -> Result<(), String> {
            let account = self.account(name);
            let output = std::process::Command::new(SECURITY_CLI)
                .args(["delete-generic-password", "-s", SERVICE, "-a", &account])
                .output()
                .map_err(|error| format!("could not run {SECURITY_CLI}: {error}"))?;
            if output.status.success() || output.status.code() == Some(CLI_NOT_FOUND) {
                self.remove_marker(&account);
                return Ok(());
            }
            Err(format!(
                "security delete-generic-password failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ))
        }

        /// Recreate a legacy item with a genuinely open ACL, once per account.
        fn migrate_open_acl(&self, name: &str, password: &str) {
            if self.file.is_some() {
                return;
            }
            let account = self.account(name);
            if self.acl_marker(&account).exists() {
                return;
            }
            if self.write_open_acl(name, password).is_ok() {
                eprintln!("irisd: recreated keychain item {account} with an open ACL");
            }
        }

        /// CLI read through Apple's stable, code-signed `security` binary. Its
        /// ACL trust survives Iris updates (unlike the ad-hoc irisd CDHash).
        fn read_cli(&self, name: &str) -> CliRead {
            let Some(output) = self.run_security(&[
                "find-generic-password",
                "-s",
                SERVICE,
                "-a",
                &self.account(name),
                "-w",
            ]) else {
                return CliRead::Error;
            };
            if output.status.success() {
                let password = String::from_utf8_lossy(&output.stdout)
                    .trim_end_matches(['\n', '\r'])
                    .to_string();
                return if password.is_empty() {
                    CliRead::NotFound
                } else {
                    CliRead::Found(password)
                };
            }
            if output.status.code() == Some(CLI_NOT_FOUND) {
                CliRead::NotFound
            } else {
                CliRead::Error
            }
        }

        fn cached(&self, name: &str) -> Option<Option<String>> {
            self.cache
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(name)
                .cloned()
        }

        fn remember(&self, name: &str, value: Option<String>) {
            self.cache
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(name.to_string(), value);
        }
    }

    impl super::Store for Keychain {
        fn get(&self, name: &str) -> Option<String> {
            // Test keychain files keep the in-process API and its ACL behavior.
            if self.file.is_some() {
                return self.read_api(name);
            }
            if let Some(hit) = self.cached(name) {
                return hit;
            }
            // Production login keychain: go through the stable system CLI so
            // the keychain trusts a binary that never changes with Iris builds.
            let found = match self.read_cli(name) {
                CliRead::Found(password) => {
                    self.migrate_open_acl(name, &password);
                    Some(password)
                }
                CliRead::NotFound => None,
                CliRead::Error => {
                    // One-time fallback for a pre-migration legacy item whose
                    // ACL only trusts irisd; never called again once migrated.
                    let account = self.account(name);
                    if !self.acl_marker(&account).exists()
                        && let Some(password) = self.read_api(name)
                    {
                        self.migrate_open_acl(name, &password);
                        Some(password)
                    } else {
                        None
                    }
                }
            };
            self.remember(name, found.clone());
            found
        }

        fn set(&self, name: &str, value: &str) -> Result<(), String> {
            if let Some(keychain) = &self.keychain {
                return keychain
                    .set_generic_password(SERVICE, &self.account(name), value.as_bytes())
                    .map_err(|e| format!("the Keychain refused to save the key: {e}"));
            }
            self.write_open_acl(name, value)?;
            self.remember(name, Some(value.to_string()));
            Ok(())
        }

        fn delete(&self, name: &str) -> Result<(), String> {
            if let Some(keychain) = &self.keychain {
                return match keychain.find_generic_password(SERVICE, &self.account(name)) {
                    Ok((_, item)) => {
                        item.delete();
                        Ok(())
                    }
                    Err(error) if error.code() == NOT_FOUND => Ok(()),
                    Err(error) => Err(error.to_string()),
                };
            }
            self.delete_cli(name)?;
            self.remember(name, None);
            Ok(())
        }
    }
}

/// The store for the data directory at `scope`.
pub fn open(scope: &std::path::Path) -> Arc<dyn Store> {
    let wanted = std::env::var(OVERRIDE).unwrap_or_default();
    if wanted == "memory" {
        return Arc::new(Memory::default());
    }
    #[cfg(target_os = "macos")]
    {
        let scope = scope.display().to_string();
        let opened = if wanted.is_empty() {
            keychain::Keychain::login(scope)
        } else {
            keychain::Keychain::file(std::path::Path::new(&wanted), scope)
        };
        match opened {
            Ok(store) => return Arc::new(store),
            Err(error) => {
                eprintln!("irisd: cannot use the Keychain ({error}); keys stay in memory")
            }
        }
    }
    let _ = scope;
    Arc::new(Memory::default())
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::keychain::{Keychain, run_with_secret, stdin_line};
    use super::*;

    #[test]
    fn keychain_file_roundtrips_and_deletes() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("test.keychain");
        let store = Keychain::file(&file, dir.path().display().to_string()).unwrap();
        assert_eq!(store.get("svc"), None);
        store.set("svc", "sk-secret").unwrap();
        assert_eq!(store.get("svc").as_deref(), Some("sk-secret"));
        store.delete("svc").unwrap();
        assert_eq!(store.get("svc"), None);
        // Deleting a missing item is a no-op.
        store.delete("svc").unwrap();
    }

    #[test]
    fn a_key_goes_to_security_through_its_input_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("test.keychain");
        let store = Keychain::file(&file, "scope".into()).unwrap();
        let key = r#"sk a"b\c$d'e;f|g&h#i"#;
        let args = [
            "add-generic-password",
            "-s",
            "dev.iris.provider-key",
            "-a",
            "scope:svc",
            "-w",
            key,
            "-A",
            file.to_str().unwrap(),
        ];
        assert!(stdin_line(&args).is_some());
        run_with_secret(&args).unwrap();
        assert_eq!(store.get("svc").as_deref(), Some(key));

        assert_eq!(stdin_line(&["-w", "two\nlines"]), None);
        assert_eq!(stdin_line(&["-w", &"k".repeat(5000)]), None);
        let error = run_with_secret(&["add-generic-password", "-w", "sk-not-shown"]).unwrap_err();
        assert!(!error.contains("sk-not-shown"), "{error}");
    }
}
