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
fn front_matter(text: &str) -> (BTreeMap<String, String>, &str) {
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

/// ASCII words (identifiers, English) and CJK bigrams from a message, used to
/// surface the few skills most likely to matter for the current turn.
fn keywords(text: &str) -> Vec<String> {
    let mut words: Vec<String> = text
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .filter(|word| word.len() >= 2)
        .map(str::to_ascii_lowercase)
        .collect();
    for run in text.split(|ch| !('\u{4e00}'..='\u{9fff}').contains(&ch)) {
        if run.is_empty() {
            continue;
        }
        let chars: Vec<_> = run.chars().collect();
        if chars.len() == 1 {
            words.push(run.to_string());
        } else {
            words.extend(chars.windows(2).map(|pair| pair.iter().collect::<String>()));
        }
    }
    words.sort();
    words.dedup();
    words
}

/// The `limit` skills whose name/description shares the most keywords with the
/// message. Name matches count extra. Returns nothing when there is no overlap.
pub fn relevant<'a>(skills: &'a [Skill], text: &str, limit: usize) -> Vec<&'a Skill> {
    let keywords = keywords(text);
    if keywords.is_empty() || skills.is_empty() {
        return Vec::new();
    }
    let mut scored: Vec<(&Skill, usize)> = skills
        .iter()
        .map(|skill| {
            let name = skill.name.to_lowercase();
            let description = skill.description.to_lowercase();
            let mut score = 0usize;
            for word in &keywords {
                if name.contains(word) {
                    score += 3;
                } else if description.contains(word) {
                    score += 1;
                }
            }
            (skill, score)
        })
        .filter(|(_, score)| *score > 0)
        .collect();
    scored.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.name.cmp(&b.0.name)));
    scored
        .into_iter()
        .take(limit)
        .map(|(skill, _)| skill)
        .collect()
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

#[cfg(test)]
mod tests {
    use super::*;

    fn skill(name: &str, description: &str) -> Skill {
        Skill {
            name: name.into(),
            description: description.into(),
            file: PathBuf::from("/tmp/SKILL.md"),
        }
    }

    #[test]
    fn english_keywords_rank_matching_skills() {
        let skills = vec![
            skill("haiku", "Write a haiku poem"),
            skill("review", "Review a git diff for bugs"),
            skill("deploy", "Deploy the app to production"),
        ];
        let hit = relevant(&skills, "please review this diff before we ship", 3);
        assert_eq!(hit.len(), 1);
        assert_eq!(hit[0].name, "review");
    }

    #[test]
    fn cjk_bigrams_match_chinese_descriptions() {
        let skills = vec![
            skill("code-review", "审查代码改动并给出意见"),
            skill("commit", "生成提交信息"),
        ];
        let hit = relevant(&skills, "帮我做一下代码审查", 3);
        assert_eq!(hit.len(), 1);
        assert_eq!(hit[0].name, "code-review");
    }

    #[test]
    fn mixed_keywords_keep_boundaries_single_cjk_and_overlapping_pairs() {
        assert_eq!(
            keywords("Ab代码审X-查9z_ab"),
            ["9z", "ab", "代码", "查", "码审"]
        );
    }

    #[test]
    fn no_overlap_returns_nothing() {
        let skills = vec![skill("haiku", "Write a haiku")];
        assert!(relevant(&skills, "deploy to the cluster", 3).is_empty());
    }
}
