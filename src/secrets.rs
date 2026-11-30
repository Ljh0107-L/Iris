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
    use std::path::Path;

    use security_framework::os::macos::keychain::{CreateOptions, SecKeychain};

    const SERVICE: &str = "dev.iris.provider-key";
    /// `errSecItemNotFound`.
    const NOT_FOUND: i32 = -25300;

    pub struct Keychain {
        keychain: SecKeychain,
        /// Keeps data directories apart: one account per directory and name.
        scope: String,
    }

    impl Keychain {
        pub fn login(scope: String) -> Result<Keychain, String> {
            let keychain = SecKeychain::default().map_err(|e| e.to_string())?;
            Ok(Keychain { keychain, scope })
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
            Ok(Keychain { keychain, scope })
        }

        fn account(&self, name: &str) -> String {
            format!("{}:{name}", self.scope)
        }
    }

    impl super::Store for Keychain {
        fn get(&self, name: &str) -> Option<String> {
            let (password, _) = self
                .keychain
                .find_generic_password(SERVICE, &self.account(name))
                .ok()?;
            String::from_utf8(password.as_ref().to_vec()).ok()
        }

        fn set(&self, name: &str, value: &str) -> Result<(), String> {
            self.keychain
                .set_generic_password(SERVICE, &self.account(name), value.as_bytes())
                .map_err(|e| format!("the Keychain refused to save the key: {e}"))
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
