//! Slash commands the user wrote: a Markdown file whose body is sent as the
//! message. `$ARGUMENTS` and `$1` … `$9` are filled from what follows the name.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::home::Home;
use crate::skills::{self, front_matter};

#[derive(Debug, Clone)]
pub struct Custom {
    pub description: String,
    pub argument_hint: String,
    pub body: String,
    pub source: &'static str,
}

fn read_dir(dir: &Path, prefix: &str, source: &'static str, out: &mut BTreeMap<String, Custom>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        let Some(name) = path.file_stem().and_then(|n| n.to_str()) else {
            continue;
        };
        if path.is_dir() {
            if prefix.is_empty() {
                read_dir(&path, &format!("{name}:"), source, out);
            }
        } else if path.extension().is_some_and(|e| e == "md")
            && let Ok(text) = std::fs::read_to_string(&path)
        {
            let (fields, body) = front_matter(&text);
            let first_line = body
                .lines()
                .find(|l| !l.trim().is_empty())
                .unwrap_or_default();
            let command = Custom {
                description: fields.get("description").cloned().unwrap_or_else(|| {
                    first_line
                        .trim_start_matches(['#', ' '])
                        .chars()
                        .take(80)
                        .collect()
                }),
                argument_hint: fields.get("argument-hint").cloned().unwrap_or_default(),
                body: body.trim().to_string(),
                source,
            };
            out.insert(format!("{prefix}{name}"), command);
        }
    }
}

/// The user's commands, then the project's, which win.
pub fn load(home: &Home, cwd: &Path) -> BTreeMap<String, Custom> {
    let mut out = BTreeMap::new();
    read_dir(&home.root().join("commands"), "", "user", &mut out);
    let root: PathBuf = cwd
        .ancestors()
        .find(|dir| dir.join(".git").exists())
        .unwrap_or(cwd)
        .to_path_buf();
    for folder in [".claude/commands", ".iris/commands"] {
        read_dir(&root.join(folder), "", "project", &mut out);
    }
    out
}

pub fn list(home: &Home, cwd: &Path) -> Value {
    let commands = load(home, cwd);
    let skills = skills::list(home, cwd)
        .into_iter()
        .filter(|skill| !commands.contains_key(&skill.name))
        .map(|skill| {
            json!({"name": skill.name, "description": skill.description,
                   "argumentHint": "", "source": "skill"})
        })
        .collect::<Vec<_>>();
    let mut all: Vec<Value> = commands
        .into_iter()
        .map(|(name, c)| {
            json!({"name": name, "description": c.description,
                   "argumentHint": c.argument_hint, "source": c.source})
        })
        .collect();
    all.extend(skills);
    json!(all)
}

/// The marker that lets an interface show what the user typed.
pub fn marker(typed: &str) -> String {
    format!("<command>{}</command>\n", typed.replace('\n', " "))
}

/// `/name arguments` expanded, when `name` is one of the user's commands.
pub fn expand(home: &Home, cwd: &Path, text: &str) -> Option<String> {
    let rest = text.strip_prefix('/')?;
    let (name, arguments) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let arguments = arguments.trim();
    let Some(command) = load(home, cwd).remove(name) else {
        // A skill named the same way: its instructions go with the request.
        let loaded = skills::load(&skills::list(home, cwd), name).ok()?;
        return Some(format!(
            "{}Use the {name} skill for this request.\n\n{loaded}\n\n{arguments}",
            marker(text)
        ));
    };
    let mut body = command.body.clone();
    let uses_arguments =
        body.contains("$ARGUMENTS") || (1..=9).any(|n| body.contains(&format!("${n}")));
    body = body.replace("$ARGUMENTS", arguments);
    let words: Vec<&str> = arguments.split_whitespace().collect();
    for n in 1..=9 {
        body = body.replace(
            &format!("${n}"),
            words.get(n - 1).copied().unwrap_or_default(),
        );
    }
    if !uses_arguments && !arguments.is_empty() {
        body.push_str(&format!("\n\n{arguments}"));
    }
    Some(format!("{}{body}", marker(text)))
}
