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
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    use security_framework::os::macos::keychain::{CreateOptions, SecKeychain};

    const SERVICE: &str = "dev.iris.provider-key";
    /// `errSecItemNotFound`.
    const NOT_FOUND: i32 = -25300;
    /// Apple's stable CLI: used to write items whose ACL allows every app, so
    /// an ad-hoc re-signed irisd (new CDHash every release) stops prompting.
    const SECURITY_CLI: &str = "/usr/bin/security";

    pub struct Keychain {
        keychain: SecKeychain,
        /// Keeps data directories apart: one account per directory and name.
        scope: String,
        /// `Some` for a test-only keychain file (Rust API, no ACL work);
        /// `None` for the user's login keychain (open-ACL CLI writes).
        file: Option<PathBuf>,
        /// Accounts already rewritten with the open ACL in this process.
        migrated: Mutex<HashSet<String>>,
    }

    impl Keychain {
        pub fn login(scope: String) -> Result<Keychain, String> {
            let keychain = SecKeychain::default().map_err(|e| e.to_string())?;
            Ok(Keychain {
                keychain,
                scope,
                file: None,
                migrated: Mutex::new(HashSet::new()),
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
                migrated: Mutex::new(HashSet::new()),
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

        /// Rewrite a legacy, per-binary ACL item once so future updates never
        /// trigger the keychain authorization dialog again.
        fn migrate_open_acl(&self, name: &str, password: &str) {
            let account = self.account(name);
            let mut migrated = self.migrated.lock().unwrap_or_else(|p| p.into_inner());
            if migrated.contains(&account) {
                return;
            }
            if self.write_open_acl(name, password).is_ok() {
                eprintln!("irisd: migrated keychain item {account} to an open ACL");
                migrated.insert(account);
            }
        }

        /// CLI read fallback for items the Rust API cannot see yet.
        fn read_cli(&self, name: &str) -> Option<String> {
            let output = std::process::Command::new(SECURITY_CLI)
                .args([
                    "find-generic-password",
                    "-s",
                    SERVICE,
                    "-a",
                    &self.account(name),
                    "-w",
                ])
                .output()
                .ok()?;
            if !output.status.success() {
                return None;
            }
            let password = String::from_utf8_lossy(&output.stdout)
                .trim_end_matches('\n')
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
            // Production login keychain: read, then migrate the item to an
            // open ACL so later ad-hoc re-signs do not prompt.
            if let Some(password) = self.read_api(name) {
                self.migrate_open_acl(name, &password);
                return Some(password);
            }
            let password = self.read_cli(name)?;
            self.migrate_open_acl(name, &password);
            Some(password)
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
