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
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    use std::path::{Path, PathBuf};

    use security_framework::os::macos::keychain::{CreateOptions, SecKeychain};

    const SERVICE: &str = "dev.iris.provider-key";
    /// `errSecItemNotFound`.
    const NOT_FOUND: i32 = -25300;
    /// Apple's stable CLI: used for production keychain access so the ACL
    /// trusts a binary whose signature never changes with Iris releases.
    const SECURITY_CLI: &str = "/usr/bin/security";

    pub struct Keychain {
        keychain: SecKeychain,
        /// Keeps data directories apart: one account per directory and name.
        scope: String,
        /// `Some` for a test-only keychain file (Rust API, no ACL work);
        /// `None` for the user's login keychain (stable CLI + open ACL).
        file: Option<PathBuf>,
    }

    impl Keychain {
        pub fn login(scope: String) -> Result<Keychain, String> {
            let keychain = SecKeychain::default().map_err(|e| e.to_string())?;
            Ok(Keychain {
                keychain,
                scope,
                file: None,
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
                keychain,
                scope,
                file: Some(path.to_path_buf()),
            })
        }

        fn account(&self, name: &str) -> String {
            format!("{}:{name}", self.scope)
        }

        /// Read through the in-process Security framework API.
        fn read_api(&self, name: &str) -> Option<String> {
            let (password, _) = self
                .keychain
                .find_generic_password(SERVICE, &self.account(name))
                .ok()?;
            String::from_utf8(password.as_ref().to_vec()).ok()
        }

        /// Write the item with an ACL that allows any application (`-A`),
        /// updating it in place (`-U`). The secret is passed as an argv value
        /// to the system `security` tool (no shell); the process is short-lived.
        fn write_open_acl(&self, name: &str, value: &str) -> Result<(), String> {
            let account = self.account(name);
            let output = std::process::Command::new(SECURITY_CLI)
                .args([
                    "add-generic-password",
                    "-s",
                    SERVICE,
                    "-a",
                    &account,
                    "-w",
                    value,
                    "-U",
                    "-A",
                ])
                .output()
                .map_err(|error| format!("could not run {SECURITY_CLI}: {error}"))?;
            if !output.status.success() {
                return Err(format!(
                    "security add-generic-password failed: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                ));
            }
            Ok(())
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

        /// Recreate a legacy item with a genuinely open ACL, once per account.
        /// An in-place `-U -A` update keeps the old ACL, so the item is deleted
        /// and added fresh with `-A`. A marker file makes this happen once.
        fn migrate_open_acl(&self, name: &str, password: &str) {
            if self.file.is_some() {
                return;
            }
            let account = self.account(name);
            let marker = self.acl_marker(&account);
            if marker.exists() {
                return;
            }
            let _ = self.run_security(&["delete-generic-password", "-s", SERVICE, "-a", &account]);
            if self.write_open_acl(name, password).is_ok() {
                if let Some(parent) = marker.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let _ = std::fs::write(&marker, b"v1\n");
                eprintln!("irisd: recreated keychain item {account} with an open ACL");
            }
        }

        /// CLI read through Apple's stable, code-signed `security` binary. Its
        /// ACL trust survives Iris updates (unlike the ad-hoc irisd CDHash).
        fn read_cli(&self, name: &str) -> Option<String> {
            let output = self.run_security(&[
                "find-generic-password",
                "-s",
                SERVICE,
                "-a",
                &self.account(name),
                "-w",
            ])?;
            if !output.status.success() {
                return None;
            }
            let password = String::from_utf8_lossy(&output.stdout)
                .trim_end_matches(['\n', '\r'])
                .to_string();
            (!password.is_empty()).then_some(password)
        }
    }

    impl super::Store for Keychain {
        fn get(&self, name: &str) -> Option<String> {
            // Test keychain files keep the in-process API and its ACL behavior.
            if self.file.is_some() {
                return self.read_api(name);
            }
            // Production login keychain: go through the stable system CLI so
            // the keychain trusts a binary that never changes with Iris builds.
            if let Some(password) = self.read_cli(name) {
                self.migrate_open_acl(name, &password);
                return Some(password);
            }
            // Fallback to the in-process API (may surface the ACL dialog for irisd).
            if let Some(password) = self.read_api(name) {
                self.migrate_open_acl(name, &password);
                return Some(password);
            }
            None
        }

        fn set(&self, name: &str, value: &str) -> Result<(), String> {
            if self.file.is_some() {
                return self
                    .keychain
                    .set_generic_password(SERVICE, &self.account(name), value.as_bytes())
                    .map_err(|e| format!("the Keychain refused to save the key: {e}"));
            }
            self.write_open_acl(name, value)
        }

        fn delete(&self, name: &str) -> Result<(), String> {
            match self
                .keychain
                .find_generic_password(SERVICE, &self.account(name))
            {
                Ok((_, item)) => {
                    item.delete();
                    Ok(())
                }
                Err(error) if error.code() == NOT_FOUND => Ok(()),
                Err(error) => Err(error.to_string()),
            }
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
