//! Skills: folders holding a `SKILL.md` that the model reads when a task calls
//! for it. Only names and descriptions go into the system prompt.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::home::Home;

const MAX_SKILL_BYTES: u64 = 100 * 1024;
const MAX_SKILLS: usize = 100;
const MAX_DESCRIPTION_CHARS: usize = 500;

/// Where a project may keep skills, relative to its folder.
const PROJECT_DIRS: [&str; 3] = [".iris/skills", ".agents/skills", ".claude/skills"];

#[derive(Debug, Clone, PartialEq)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub file: PathBuf,
}

/// The `key: value` lines between `---` fences, and the rest.
pub fn front_matter(text: &str) -> (BTreeMap<String, String>, &str) {
    let mut fields = BTreeMap::new();
    let Some(rest) = text.strip_prefix("---\n") else {
        return (fields, text);
    };
    let Some(end) = rest.find("\n---") else {
        return (fields, text);
    };
    for line in rest[..end].lines() {
        if let Some((key, value)) = line.split_once(':')
            && !key.starts_with([' ', '\t', '-'])
        {
            fields.insert(
                key.trim().to_string(),
                value.trim().trim_matches(['"', '\'']).to_string(),
            );
        }
    }
    let body = rest[end + 4..]
        .trim_start_matches(['-'])
        .trim_start_matches('\n');
    (fields, body)
}

fn read_dir(dir: &Path, out: &mut BTreeMap<String, Skill>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let file = entry.path().join("SKILL.md");
        let Ok(metadata) = std::fs::metadata(&file) else {
            continue;
        };
        if metadata.len() > MAX_SKILL_BYTES {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        let (fields, _) = front_matter(&text);
        let folder = entry.file_name().to_string_lossy().into_owned();
        let name = fields.get("name").cloned().unwrap_or(folder);
        if name.is_empty() || name.contains(char::is_whitespace) {
            continue;
        }
        let description = fields
            .get("description")
            .map(|text| text.chars().take(MAX_DESCRIPTION_CHARS).collect())
            .unwrap_or_default();
        out.insert(
            name.clone(),
            Skill {
                name,
                description,
                file,
            },
        );
    }
}

/// The user's skills, then the project's, which win over the user's.
pub fn list(home: &Home, cwd: &Path) -> Vec<Skill> {
    let mut found = BTreeMap::new();
    read_dir(&home.root().join("skills"), &mut found);
    for dir in PROJECT_DIRS {
        read_dir(&cwd.join(dir), &mut found);
    }
    found.into_values().take(MAX_SKILLS).collect()
}

/// The part of the system prompt that names them.
pub fn prompt_section(skills: &[Skill]) -> String {
    if skills.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "\n# Skills\n\nWhen a task matches one of these, load it with the skill tool and follow it.\n\n",
    );
    for skill in skills {
        out.push_str(&format!("- {}: {}\n", skill.name, skill.description));
    }
    out
}

/// A skill's instructions and where its other files are.
pub fn load(skills: &[Skill], name: &str) -> Result<String, String> {
    let skill = skills
        .iter()
        .find(|skill| skill.name == name)
        .ok_or_else(|| format!("there is no skill named `{name}`"))?;
    let text = std::fs::read_to_string(&skill.file)
        .map_err(|error| format!("{}: {error}", skill.file.display()))?;
    let folder = skill.file.parent().unwrap_or(Path::new("/"));
    Ok(format!(
        "Skill folder: {} (paths in the instructions are relative to it)\n\n{}",
        folder.display(),
        front_matter(&text).1.trim()
    ))
}
