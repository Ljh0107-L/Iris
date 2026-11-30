//! Interactive shells for the terminal panel, each on its own pseudo-terminal.

use std::collections::{BTreeMap, VecDeque};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, Weak};

use serde_json::{Value, json};

use super::files::base64;
use super::host::lock;
use super::hub::Hub;

/// Output kept to redraw a terminal an interface attaches to later.
const SCROLLBACK: usize = 200 * 1024;
const MAX_TERMINALS: usize = 16;

pub struct Terminal {
    pub id: u32,
    pub session: String,
    group: i32,
    master: OwnedFd,
    writer: Mutex<std::fs::File>,
    scrollback: Mutex<VecDeque<u8>>,
    exited: Mutex<bool>,
}

impl Terminal {
    fn snapshot(&self) -> Value {
        let buffer: Vec<u8> = lock(&self.scrollback).iter().copied().collect();
        json!({"term": self.id, "data": base64(&buffer), "exited": *lock(&self.exited)})
    }

    pub fn write(&self, data: &[u8]) -> Result<(), String> {
        lock(&self.writer)
            .write_all(data)
            .map_err(|e| format!("the terminal is gone: {e}"))
    }

    pub fn resize(&self, columns: u16, rows: u16) {
        let size = window(columns, rows);
        unsafe {
            libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ, &size);
        }
    }

    fn kill(&self) {
        if !*lock(&self.exited) {
            unsafe {
                libc::killpg(self.group, libc::SIGHUP);
                libc::killpg(self.group, libc::SIGKILL);
            }
        }
    }
}

fn window(columns: u16, rows: u16) -> libc::winsize {
    libc::winsize {
        ws_col: columns.clamp(2, 1000),
        ws_row: rows.clamp(1, 1000),
        ws_xpixel: 0,
        ws_ypixel: 0,
    }
}

#[derive(Default)]
pub struct Terminals {
    all: Mutex<BTreeMap<u32, Arc<Terminal>>>,
    last: AtomicU32,
}

impl Terminals {
    pub fn get(&self, id: u32) -> Result<Arc<Terminal>, String> {
        lock(&self.all)
            .get(&id)
            .cloned()
            .ok_or_else(|| "that terminal has been closed".into())
    }

    /// The terminals of a conversation, with what they have shown.
    pub fn list(&self, session: &str) -> Value {
        json!(
            lock(&self.all)
                .values()
                .filter(|t| t.session == session)
                .map(|t| t.snapshot())
                .collect::<Vec<_>>()
        )
    }

    pub fn open(
        &self,
        hub: Weak<Hub>,
        session: &str,
        cwd: &Path,
        columns: u16,
        rows: u16,
        hidden_env: &[String],
    ) -> Result<u32, String> {
        if lock(&self.all).len() >= MAX_TERMINALS {
            return Err("too many terminals are open".into());
        }
        let (mut master, mut slave) = (0, 0);
        let mut size = window(columns, rows);
        let opened = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut size,
            )
        };
        if opened != 0 {
            return Err(format!(
                "could not open a terminal: {}",
                std::io::Error::last_os_error()
            ));
        }
        let master = unsafe { OwnedFd::from_raw_fd(master) };
        let slave = unsafe { OwnedFd::from_raw_fd(slave) };
        // Other children must not inherit this terminal.
        unsafe {
            libc::fcntl(master.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
        }
        let shell = std::env::var("SHELL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "/bin/sh".into());
        let clone = || slave.try_clone().map_err(|e| e.to_string());
        let mut command = Command::new(&shell);
        command
            .arg("-l")
            .current_dir(cwd)
            .env("TERM", "xterm-256color")
            .stdin(Stdio::from(clone()?))
            .stdout(Stdio::from(clone()?))
            .stderr(Stdio::from(clone()?));
        for name in hidden_env {
            command.env_remove(name);
        }
        unsafe {
            command.pre_exec(|| {
                libc::setsid();
                libc::ioctl(0, libc::TIOCSCTTY as _, 0);
                Ok(())
            });
        }
        let mut child = command
            .spawn()
            .map_err(|e| format!("could not start {shell}: {e}"))?;
        drop(command);
        drop(slave);
        let reading = master.try_clone().map_err(|e| e.to_string())?;
        let writing = master.try_clone().map_err(|e| e.to_string())?;
        let id = self.last.fetch_add(1, Ordering::Relaxed) + 1;
        let terminal = Arc::new(Terminal {
            id,
            session: session.to_string(),
            group: i32::try_from(child.id()).map_err(|e| e.to_string())?,
            master,
            writer: Mutex::new(std::fs::File::from(writing)),
            scrollback: Mutex::default(),
            exited: Mutex::new(false),
        });
        lock(&self.all).insert(id, terminal.clone());
        std::thread::spawn(move || {
            let mut reader = std::fs::File::from(reading);
            let mut buffer = [0u8; 8192];
            while let Ok(length) = reader.read(&mut buffer) {
                if length == 0 {
                    break;
                }
                let Some(hub) = hub.upgrade() else { break };
                // Appended and sent together, so a snapshot taken meanwhile
                // neither misses nor repeats output.
                let mut scrollback = lock(&terminal.scrollback);
                scrollback.extend(&buffer[..length]);
                let excess = scrollback.len().saturating_sub(SCROLLBACK);
                scrollback.drain(..excess);
                hub.send_to_watchers(
                    &terminal.session,
                    &json!({"event": "terminal", "session": terminal.session,
                            "term": terminal.id, "data": base64(&buffer[..length])}),
                );
                drop(scrollback);
            }
            let _ = child.wait();
            *lock(&terminal.exited) = true;
            if let Some(hub) = hub.upgrade() {
                hub.send_to_watchers(
                    &terminal.session,
                    &json!({"event": "terminal_exit", "session": terminal.session, "term": terminal.id}),
                );
            }
        });
        Ok(id)
    }

    pub fn close(&self, id: u32) {
        if let Some(terminal) = lock(&self.all).remove(&id) {
            terminal.kill();
        }
    }

    /// Closes a conversation's terminals.
    pub fn close_session(&self, session: &str) {
        let ids: Vec<u32> = lock(&self.all)
            .values()
            .filter(|t| t.session == session)
            .map(|t| t.id)
            .collect();
        for id in ids {
            self.close(id);
        }
    }

    pub fn close_all(&self) {
        for terminal in lock(&self.all).values() {
            terminal.kill();
        }
    }
}
