//! The small file beside each session record that lists need: title, model,
//! whether it is archived.

use std::fs;
use std::io;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::goal::Goal;
use crate::home::Home;
use crate::message::{Entry, UserKind};
use crate::store;

const TITLE_CHARS: usize = 60;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Info {
    pub id: String,
    /// Parent session id in the session tree; `None` for a root session.
    pub parent_id: Option<String>,
    pub title: String,
    /// Legacy field kept for backward-compatible deserialization of older `.info.json` files.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// A title the user chose is never replaced.
    pub renamed: bool,
    pub created: u64,
    pub updated: u64,
    pub cwd: PathBuf,
    pub no_folder: bool,
    /// The provider's name in `config.toml`.
    pub provider: String,
    pub model: String,
    pub thinking: String,
    /// `fast` or `ultrafast`; empty is the service's usual speed.
    pub speed: String,
    pub archived: bool,
    /// The session this one was forked from.
    pub forked_from: Option<String>,
    /// User who initiated/requested this child session (for async wake attribution).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requester: Option<String>,
    pub goal: Option<Goal>,
}

fn path(home: &Home, id: &str) -> PathBuf {
    home.sessions().join(format!("{id}.info.json"))
}

pub fn save(home: &Home, info: &Info) -> io::Result<()> {
    let target = path(home, &info.id);
    let draft = target.with_extension("tmp");
    fs::write(&draft, serde_json::to_vec_pretty(info)?)?;
    fs::rename(draft, target)
}

/// The first line of a message, short enough for a list.
pub fn title_from(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    let mut title: String = line.chars().take(TITLE_CHARS).collect();
    if title.len() < line.len() {
        title.push('…');
    }
    title
}

/// Reads a session's info, rebuilding it for sessions that have none (those
/// the command-line client made).
pub fn load(home: &Home, id: &str) -> io::Result<Info> {
    if let Ok(bytes) = fs::read(path(home, id))
        && let Ok(info) = serde_json::from_slice::<Info>(&bytes)
    {
        return Ok(info);
    }
    let (meta, history, ..) = store::read_history(home, id)?;
    let title = history
        .iter()
        .find_map(|stamped| match &stamped.entry {
            Entry::User {
                text,
                kind: UserKind::Input,
                ..
            } => Some(title_from(text)),
            _ => None,
        })
        .unwrap_or_default();
    Ok(Info {
        id: meta.id,
        title,
        created: meta.created * 1000,
        updated: history.last().map_or(meta.created * 1000, |s| s.at),
        cwd: meta.cwd,
        no_folder: meta.no_folder,
        ..Info::default()
    })
}

/// Every session, most recently used first.
pub fn list(home: &Home) -> Vec<Info> {
    let Ok(files) = fs::read_dir(home.sessions()) else {
        return Vec::new();
    };
    let mut all: Vec<Info> = files
        .filter_map(Result::ok)
        .filter_map(|file| {
            let path = file.path();
            if path.extension()? != "jsonl" {
                return None;
            }
            load(home, path.file_stem()?.to_str()?).ok()
        })
        .collect();
    all.sort_by(|a, b| b.updated.cmp(&a.updated).then_with(|| b.id.cmp(&a.id)));
    all
}
