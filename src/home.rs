//! Where Iris keeps its data: `$IRIS_HOME`, or `~/.iris`.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Resolves the data directory without touching the file system.
pub fn resolve(iris_home: Option<OsString>, user_home: Option<OsString>) -> io::Result<PathBuf> {
    if let Some(path) = iris_home.filter(|value| !value.is_empty()) {
        return std::path::absolute(PathBuf::from(path));
    }
    match user_home.filter(|value| !value.is_empty()) {
        Some(home) => Ok(PathBuf::from(home).join(".iris")),
        None => Err(io::Error::new(
            io::ErrorKind::NotFound,
            "neither IRIS_HOME nor HOME is set",
        )),
    }
}

#[derive(Debug, Clone)]
pub struct Home {
    root: PathBuf,
}

impl Home {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Home { root: root.into() }
    }

    pub fn from_env() -> io::Result<Self> {
        resolve(std::env::var_os("IRIS_HOME"), std::env::var_os("HOME")).map(Home::new)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn config_file(&self) -> PathBuf {
        self.root.join("config.toml")
    }

    pub fn sessions(&self) -> PathBuf {
        self.root.join("sessions")
    }

    pub fn workspaces(&self) -> PathBuf {
        self.root.join("workspaces")
    }

    pub fn run(&self) -> PathBuf {
        self.root.join("run")
    }

    /// Creates the layout. The directories are private to the user.
    pub fn ensure(&self) -> io::Result<()> {
        for dir in [
            self.root.clone(),
            self.sessions(),
            self.workspaces(),
            self.run(),
        ] {
            create_private_dir(&dir)?;
        }
        Ok(())
    }
}

pub fn create_private_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_dot_iris_in_the_user_home() {
        let path = resolve(None, Some("/Users/someone".into())).unwrap();
        assert_eq!(path, PathBuf::from("/Users/someone/.iris"));
        let path = resolve(Some("".into()), Some("/Users/someone".into())).unwrap();
        assert_eq!(path, PathBuf::from("/Users/someone/.iris"));
    }

    #[test]
    fn iris_home_wins() {
        let path = resolve(Some("/tmp/elsewhere".into()), Some("/Users/someone".into())).unwrap();
        assert_eq!(path, PathBuf::from("/tmp/elsewhere"));
    }
}
