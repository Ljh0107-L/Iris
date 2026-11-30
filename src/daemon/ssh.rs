//! The `ssh` program: which hosts the user's configuration names, how it is
//! called, and what is run on the other side.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use serde::Serialize;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

/// Another configuration file than `~/.ssh/config`, for tests.
const CONFIG_ENV: &str = "IRIS_SSH_CONFIG";
const MAX_INCLUDE_DEPTH: u8 = 4;

fn override_file() -> Option<PathBuf> {
    std::env::var_os(CONFIG_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// A name written in the user's SSH configuration, and what it stands for.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Alias {
    pub name: String,
    pub host_name: Option<String>,
    pub user: Option<String>,
    pub port: Option<String>,
}

impl Alias {
    /// `user@host:port` as `ssh` will connect, for a list to show.
    pub fn detail(&self) -> String {
        let host = self.host_name.as_deref().unwrap_or(&self.name);
        let user = self
            .user
            .as_deref()
            .map(|user| format!("{user}@"))
            .unwrap_or_default();
        match self.port.as_deref().filter(|port| *port != "22") {
            Some(port) => format!("{user}{host}:{port}"),
            None => format!("{user}{host}"),
        }
    }
}

fn read_config(path: &Path, base: &Path, depth: u8, out: &mut Vec<Alias>) {
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    // The entries the lines that follow belong to.
    let mut current: Vec<usize> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        let (keyword, rest) = line
            .split_once(|c: char| c.is_whitespace() || c == '=')
            .unwrap_or((line, ""));
        let rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '=');
        let values = rest.split_whitespace().map(|value| value.trim_matches('"'));
        let keyword = keyword.to_ascii_lowercase();
        match keyword.as_str() {
            "host" => {
                current.clear();
                for name in values {
                    // Patterns say how to connect, not where.
                    if name.contains(['*', '?', '!']) || !valid_target(name) {
                        continue;
                    }
                    let known = out.iter().position(|alias| alias.name == name);
                    current.push(known.unwrap_or_else(|| {
                        out.push(Alias {
                            name: name.to_string(),
                            ..Alias::default()
                        });
                        out.len() - 1
                    }));
                }
            }
            "match" => current.clear(),
            "include" if depth < MAX_INCLUDE_DEPTH => {
                for pattern in values {
                    for file in expand(pattern, base) {
                        read_config(&file, base, depth + 1, out);
                    }
                }
            }
            "hostname" | "user" | "port" => {
                let value = rest.trim_matches('"').to_string();
                for &index in &current {
                    let alias = &mut out[index];
                    let field = match keyword.as_str() {
                        "hostname" => &mut alias.host_name,
                        "user" => &mut alias.user,
                        _ => &mut alias.port,
                    };
                    // As in OpenSSH, the first value given wins.
                    field.get_or_insert_with(|| value.clone());
                }
            }
            _ => {}
        }
    }
}

/// The files an `Include` names. Only the last part may use `*`.
fn expand(pattern: &str, base: &Path) -> Vec<PathBuf> {
    let path = match pattern.strip_prefix("~/") {
        Some(rest) => match std::env::var_os("HOME") {
            Some(home) => PathBuf::from(home).join(rest),
            None => return Vec::new(),
        },
        None => base.join(pattern),
    };
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let Some((start, end)) = name.split_once('*') else {
        return vec![path];
    };
    let Some(Ok(entries)) = path.parent().map(std::fs::read_dir) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter(|entry| {
            let file = entry.file_name().to_string_lossy().into_owned();
            !file.starts_with('.') && file.starts_with(start) && file.ends_with(end)
        })
        .map(|entry| entry.path())
        .collect();
    found.sort();
    found
}

/// The hosts written in the user's SSH configuration.
pub fn configured_hosts() -> Vec<Alias> {
    let file = override_file()
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".ssh/config")));
    let mut out = Vec::new();
    if let Some(file) = file {
        let base = file.parent().map(Path::to_path_buf).unwrap_or_default();
        read_config(&file, &base, 0, &mut out);
    }
    out
}

/// Where `ssh` is to go: a destination, and what was said about it by hand.
#[derive(Debug, Clone)]
pub struct Destination {
    /// A name from the SSH configuration, or `user@host`.
    pub address: String,
    pub port: Option<u16>,
    pub identity_file: Option<String>,
}

impl Destination {
    /// `ssh` set up to reach this destination; the caller adds the rest and
    /// then the address.
    pub fn command(&self) -> Command {
        let mut command = command();
        if let Some(port) = self.port {
            command.arg("-p").arg(port.to_string());
        }
        if let Some(file) = &self.identity_file {
            command.arg("-i").arg(match file.strip_prefix("~/") {
                Some(rest) => {
                    PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(rest)
                }
                None => PathBuf::from(file),
            });
        }
        command
    }
}

/// A name that `ssh` will take as a destination and nothing else: it must not
/// look like an option or carry anything a shell would split.
pub fn valid_target(target: &str) -> bool {
    !target.is_empty()
        && target.len() <= 200
        && !target.starts_with('-')
        && target.chars().all(|c| {
            c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | '@' | ':' | '[' | ']' | '%' | '+')
        })
}

/// `ssh` with what every call needs. Nothing may stop to ask a question.
fn command() -> Command {
    let mut command = Command::new("ssh");
    if let Some(file) = override_file() {
        command.arg("-F").arg(file);
    }
    for option in [
        "BatchMode=yes",
        "ConnectTimeout=15",
        "ServerAliveInterval=10",
        "ServerAliveCountMax=3",
    ] {
        command.arg("-o").arg(option);
    }
    command.kill_on_drop(true);
    command
}

/// `text` as one word for a POSIX shell.
pub fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// Runs `script` with `sh` on the host and returns what it printed.
pub async fn run(host: &Destination, script: &str, input: Option<&[u8]>) -> Result<String, String> {
    let mut child = host
        .command()
        .arg("-T")
        .arg(&host.address)
        .arg(format!("sh -c {}", quote(script)))
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("could not run ssh: {error}"))?;
    if let Some(input) = input {
        let mut pipe = child.stdin.take().ok_or("ssh has no input")?;
        pipe.write_all(input)
            .await
            .map_err(|error| format!("could not send to the host: {error}"))?;
        pipe.shutdown().await.map_err(|error| error.to_string())?;
    }
    let output = child
        .wait_with_output()
        .await
        .map_err(|error| format!("ssh failed: {error}"))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    Err(explain(&String::from_utf8_lossy(&output.stderr)))
}

/// What `ssh` printed, without the noise, with advice where it helps.
pub fn explain(stderr: &str) -> String {
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("Warning: Permanently added"))
        .collect();
    let text = lines[lines.len().saturating_sub(4)..].join("\n");
    if text.contains("Permission denied") {
        return format!(
            "{text}\nThe host did not accept a key. Add yours to ssh-agent, or name it with IdentityFile in your SSH configuration. Iris does not ask for passwords."
        );
    }
    if text.contains("Host key verification failed") {
        return format!(
            "{text}\nCheck the host's key: connect once with ssh and answer its question."
        );
    }
    if text.is_empty() {
        "ssh ended without saying why".into()
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_come_from_the_configuration_and_its_includes() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir(temp.path().join("conf.d")).unwrap();
        std::fs::write(
            temp.path().join("config"),
            "Include conf.d/*.conf\nHost one two\n  HostName x\n  HostName later\n  User me\n  Port 2200\nHost *.corp !bad\n  User corp\nhost=three\nHost -oProxyCommand=x\n",
        )
        .unwrap();
        std::fs::write(temp.path().join("conf.d/a.conf"), "Host included\n").unwrap();
        std::fs::write(temp.path().join("conf.d/a.bak"), "Host not-this\n").unwrap();
        let mut found = Vec::new();
        read_config(&temp.path().join("config"), temp.path(), 0, &mut found);
        let names: Vec<&str> = found.iter().map(|alias| alias.name.as_str()).collect();
        assert_eq!(names, ["included", "one", "two", "three"]);
        assert_eq!(found[1].detail(), "me@x:2200");
        assert_eq!(found[3].detail(), "three");
    }

    #[test]
    fn a_target_cannot_be_an_option_or_two_words() {
        for good in ["box", "user@host.example", "a-b_c", "u@[::1]"] {
            assert!(valid_target(good), "{good}");
        }
        for bad in [
            "",
            "-oProxyCommand=x",
            "a b",
            "a;b",
            "a$(x)",
            "a'b",
            "a~b",
            "a/b",
        ] {
            assert!(!valid_target(bad), "{bad}");
        }
    }

    #[test]
    fn quoting_survives_quotes() {
        assert_eq!(quote("a'b c"), r"'a'\''b c'");
    }
}
