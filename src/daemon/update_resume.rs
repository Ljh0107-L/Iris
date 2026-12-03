//! Resume sessions after an app update restarts the daemon.
//!
//! When the user installs an update, the Electron main process asks the old
//! daemon to write a marker listing the sessions that are running at that
//! moment. The swapped-in app starts a new daemon (new `irisd` binary) with the
//! same data directory; on startup it consumes the marker and injects a
//! structured `<update_restart>` prompt into each listed session so the Agent
//! continues the interrupted task. A normal Cmd+Q never writes a marker, so
//! ordinary quits stay idle until the user sends a message.

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::time::sleep;

use crate::home::Home;
use crate::message::Outgoing;
use crate::util;

use super::hub::Hub;

const MARKER_FILE: &str = "update-resume.json";
const PRESERVED_TASKS_FILE: &str = "preserved-tasks.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResumeMarker {
    /// Daemon version that wrote the marker (the version being replaced).
    pub from_version: String,
    /// New app version reported by the updater.
    pub to_version: String,
    pub at_ms: u64,
    /// Session ids whose turns were running when the update was installed.
    pub sessions: Vec<String>,
    /// True for SSH-host update restarts where the new daemon must wait for
    /// `remote.configure` to push provider credentials before resuming turns.
    #[serde(default)]
    pub wait_for_configure: bool,
}

fn marker_path(home: &Home) -> std::path::PathBuf {
    home.root().join(MARKER_FILE)
}

fn preserved_tasks_path(home: &Home) -> std::path::PathBuf {
    home.run().join(PRESERVED_TASKS_FILE)
}

/// Whether an update-resume marker is present on disk (indicates an update restart).
pub fn marker_exists(home: &Home) -> bool {
    marker_path(home).is_file()
}

/// Persists running detachable background commands atomically so the replacement
/// `irisd` binary can re-adopt them on startup.
pub fn write_preserved_tasks(
    home: &Home,
    tasks: &[crate::tasks::PreservedTask],
) -> Result<(), String> {
    if tasks.is_empty() {
        return Ok(());
    }
    home.ensure().map_err(|e| e.to_string())?;
    let bytes = serde_json::to_vec_pretty(tasks).map_err(|e| e.to_string())?;
    let path = preserved_tasks_path(home);
    let draft = path.with_extension("json.tmp");
    std::fs::write(&draft, bytes).map_err(|e| e.to_string())?;
    std::fs::rename(&draft, &path).map_err(|e| e.to_string())?;
    Ok(())
}

/// Reads and removes the persisted background task list, if any.
pub fn take_preserved_tasks(home: &Home) -> Vec<crate::tasks::PreservedTask> {
    let path = preserved_tasks_path(home);
    let Ok(bytes) = std::fs::read(&path) else {
        return Vec::new();
    };
    let _ = std::fs::remove_file(&path);
    serde_json::from_slice(&bytes).unwrap_or_default()
}

/// Builds a `ResumeMarker` payload ready to persist locally or on an SSH host.
pub fn build_marker(
    from_version: &str,
    to_version: &str,
    sessions: Vec<String>,
    wait_for_configure: bool,
) -> ResumeMarker {
    ResumeMarker {
        from_version: from_version.trim().to_string(),
        to_version: to_version.trim().to_string(),
        at_ms: util::unix_millis(),
        sessions,
        wait_for_configure,
    }
}

/// Writes the resume marker atomically.
pub fn write_marker(
    home: &Home,
    to_version: &str,
    sessions: Vec<String>,
    wait_for_configure: bool,
) -> Result<ResumeMarker, String> {
    let marker = build_marker(
        crate::daemon::VERSION,
        to_version,
        sessions,
        wait_for_configure,
    );
    let bytes = serde_json::to_vec_pretty(&marker).map_err(|e| e.to_string())?;
    let path = marker_path(home);
    let draft = path.with_extension("json.tmp");
    std::fs::write(&draft, bytes).map_err(|e| e.to_string())?;
    std::fs::rename(&draft, &path).map_err(|e| e.to_string())?;
    Ok(marker)
}

/// Reads and removes the marker, if any.
pub fn take_marker(home: &Home) -> Option<ResumeMarker> {
    let path = marker_path(home);
    let bytes = std::fs::read(&path).ok()?;
    let marker: ResumeMarker = serde_json::from_slice(&bytes).ok()?;
    let _ = std::fs::remove_file(&path);
    Some(marker)
}

/// Builds the prompt injected into a resumed session.
pub fn resume_prompt(version: &str) -> String {
    format!(
        "<update_restart version=\"{version}\">\n\
         [Iris was updated to version {version} and its daemon restarted. The previous turn in this session was interrupted by the restart. Your built-in tool declarations are up to date with version {version}.]\n\
         Review the persisted conversation and continue the user's task from where it stopped. Any tool call left pending was closed by the restart and its result recorded; check that result before retrying the call. Do not repeat completed work. Do not explain this restart to the user unless the continuation needs their attention.\n\
         </update_restart>"
    )
}

/// Consumes the update-resume marker and any persisted background tasks at daemon
/// startup: re-adopts surviving commands (and reports any that finished during
/// the restart window), then resumes interrupted sessions.
pub fn spawn_resume(hub: Arc<Hub>) {
    let marker = take_marker(&hub.home);
    let preserved = take_preserved_tasks(&hub.home);
    if marker.is_none() && preserved.is_empty() {
        return;
    }
    if let Some(m) = &marker {
        hub.set_last_resume(m.clone());
    }
    tokio::spawn(async move {
        let wait_for_configure = marker.as_ref().is_some_and(|m| m.wait_for_configure)
            || (!preserved.is_empty()
                && hub.config().map(|c| c.providers.is_empty()).unwrap_or(true));
        if wait_for_configure {
            // Remote daemons may rely on in-memory credentials pushed via
            // `remote.configure`. Wait for that push (with a fallback timeout
            // in case the host has its own config.toml and the client drops).
            let _ = tokio::time::timeout(Duration::from_secs(15), hub.wait_configured()).await;
            sleep(Duration::from_millis(300)).await;
        } else if marker.is_some() {
            // Let the new daemon's listeners and the connecting interface settle.
            sleep(Duration::from_millis(1200)).await;
        } else {
            sleep(Duration::from_millis(100)).await;
        }

        // 1. Re-adopt preserved background commands first so resumed turns see them.
        if !preserved.is_empty() {
            let mut by_session: std::collections::BTreeMap<
                String,
                Vec<crate::tasks::PreservedTask>,
            > = std::collections::BTreeMap::new();
            for task in preserved {
                by_session
                    .entry(task.session_id.clone())
                    .or_default()
                    .push(task);
            }
            for (session_id, tasks) in by_session {
                let host = match hub.loaded(&session_id) {
                    Some(host) => host,
                    None => match hub.host(&session_id) {
                        Ok(host) => host,
                        Err(error) => {
                            eprintln!(
                                "irisd: cannot open {session_id} to re-adopt background tasks: {error}"
                            );
                            continue;
                        }
                    },
                };
                if let Err(error) = host.adopt_tasks(tasks).await {
                    eprintln!("irisd: cannot re-adopt background tasks for {session_id}: {error}");
                }
            }
        }

        // 2. Resume any sessions whose model turns were interrupted by the update.
        let Some(marker) = marker else {
            return;
        };
        for session_id in &marker.sessions {
            let host = match hub.loaded(session_id) {
                Some(host) => host,
                None => match hub.host(session_id) {
                    Ok(host) => host,
                    Err(error) => {
                        eprintln!("irisd: update resume cannot open {session_id}: {error}");
                        continue;
                    }
                },
            };
            let text = resume_prompt(&marker.to_version);
            if let Err(error) = host.send_internal(Outgoing::from(text), false).await {
                eprintln!("irisd: update resume failed for {session_id}: {error}");
            }
            sleep(Duration::from_millis(300)).await;
        }
        hub.broadcast(&json!({
            "event": "update-resume",
            "data": {"version": marker.to_version, "sessions": marker.sessions},
        }));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_roundtrips_and_is_consumed_once() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().to_path_buf());
        let marker = write_marker(&home, "9.9.9", vec!["s1".into(), "s2".into()], false).unwrap();
        assert_eq!(marker.to_version, "9.9.9");
        let taken = take_marker(&home).expect("marker present");
        assert_eq!(taken.sessions, vec!["s1", "s2"]);
        assert!(take_marker(&home).is_none());
    }

    #[test]
    fn resume_prompt_names_the_version_and_the_interruption() {
        let text = resume_prompt("1.2.1");
        assert!(text.starts_with("<update_restart version=\"1.2.1\""));
        assert!(text.contains("updated to version 1.2.1"));
        assert!(text.ends_with("</update_restart>"));
    }
}
