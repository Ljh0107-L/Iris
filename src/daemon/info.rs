//! The small file beside each session record that lists need: title, model,
//! whether it is archived.

use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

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
    /// Original provider and cache scope. Never used as the transport session ID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_group: Option<(String, String)>,
}

impl Info {
    pub(super) fn cache_group(&self) -> (String, String) {
        self.cache_group
            .clone()
            .filter(|(name, _)| name == &self.provider)
            .unwrap_or_else(|| (self.provider.clone(), self.id.clone()))
    }

    pub(super) fn display_title(&self) -> &str {
        if self.title.is_empty() {
            "Untitled"
        } else {
            &self.title
        }
    }
}

fn path(home: &Home, id: &str) -> PathBuf {
    home.sessions().join(format!("{id}.info.json"))
}

fn draft(home: &Home, info: &Info) -> io::Result<tempfile::NamedTempFile> {
    let mut file = tempfile::NamedTempFile::new_in(home.sessions())?;
    file.write_all(&serde_json::to_vec_pretty(info)?)?;
    Ok(file)
}

pub fn save(home: &Home, info: &Info) -> io::Result<()> {
    draft(home, info)?.persist(path(home, &info.id))?;
    Ok(())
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
    if let Some(info) = saved(home, id) {
        return Ok(info);
    }
    let (meta, history, ..) = store::read_history(home, id)?;
    Ok(rebuild(home, meta, &history))
}

pub(super) fn saved(home: &Home, id: &str) -> Option<Info> {
    serde_json::from_slice(&fs::read(path(home, id)).ok()?).ok()
}

pub(super) fn rebuild(home: &Home, meta: store::Meta, history: &[store::Stamped]) -> Info {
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
    let info = Info {
        id: meta.id,
        title,
        created: meta.created * 1000,
        updated: history.last().map_or(meta.created * 1000, |s| s.at),
        cwd: meta.cwd,
        no_folder: meta.no_folder,
        ..Info::default()
    };
    // A scan can see a new record before its parent, title and model are
    // registered. A reconstructed index must never replace that registration.
    if let Ok(file) = draft(home, &info)
        && file.persist_noclobber(path(home, &info.id)).is_err()
        && let Some(registered) = saved(home, &info.id)
    {
        return registered;
    }
    info
}

#[test]
fn delayed_scan_preserves_child_registration() {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(dir.path());
    fs::create_dir_all(home.sessions()).unwrap();
    let registered = Info {
        id: "child".into(),
        parent_id: Some("parent".into()),
        title: "Worker".into(),
        ..Info::default()
    };
    let meta = store::Meta {
        id: registered.id.clone(),
        version: 1,
        created: 0,
        cwd: dir.path().into(),
        no_folder: false,
        system: String::new(),
        tools: vec![],
        instructions: String::new(),
    };
    save(&home, &registered).unwrap();
    assert_eq!(rebuild(&home, meta, &[]), registered);
    assert_eq!(saved(&home, "child"), Some(registered));
}

/// Every session, most recently used first.
pub fn list(home: &Home) -> Vec<Info> {
    let mut all = scan(home);
    sort_recent(&mut all);
    all
}

pub(super) fn sort_recent(all: &mut [Info]) {
    all.sort_by(|a, b| b.updated.cmp(&a.updated).then_with(|| b.id.cmp(&a.id)));
}

pub(super) fn scan(home: &Home) -> Vec<Info> {
    let Ok(files) = fs::read_dir(home.sessions()) else {
        return Vec::new();
    };
    files
        .filter_map(Result::ok)
        .filter_map(|file| {
            let path = file.path();
            if path.extension()? != "jsonl" {
                return None;
            }
            load(home, path.file_stem()?.to_str()?).ok()
        })
        .collect()
}
