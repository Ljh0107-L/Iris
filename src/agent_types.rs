//! The kinds of subagent: the three built in, and those a project or the user
//! describes in Markdown files.

use std::collections::BTreeMap;
use std::path::Path;

use crate::home::Home;

const MAX_FILE_BYTES: u64 = 100 * 1024;
const MAX_TYPES: usize = 50;
const MAX_DESCRIPTION_CHARS: usize = 500;

/// Where a project may keep them, relative to its folder. Later ones win.
const PROJECT_DIRS: [&str; 2] = [".claude/agents", ".iris/agents"];

pub const GENERAL: &str = "general";
pub const EXPLORE: &str = "explore";
/// A copy of the agent that starts it, with the whole conversation.
pub const FORK: &str = "fork";
/// An independent read-only reviewer that returns a VERDICT.
pub const REVIEW: &str = "review";

/// Replies a subagent may make before it has to report.
const GENERAL_REPLIES: u32 = 100;
const EXPLORE_REPLIES: u32 = 50;
const REVIEW_REPLIES: u32 = 60;

const EXPLORE_ROLE: &str = "You search and read, and change nothing: do not create, edit or delete files, and run only commands that leave everything as it was. Report what you found and where, with paths and line numbers.";

const REVIEW_ROLE: &str = "You are an independent reviewer. You did not write the change and you do not trust the implementer's claim that it works. Review the actual diff and the files it touches, run the project's checks yourself when useful, and look for correctness bugs, missing tests, security issues and deviations from what was asked. Change nothing: do not create, edit or delete files. Your final report must be concise and must end with exactly one verdict line, either `VERDICT: PASS` (only if the change is correct and you checked the load-bearing claims) or `VERDICT: FAIL` followed by the concrete problems that must be fixed, each with path:line.";

/// Tools that change files, which read-only types go without.
const EDITING: [&str; 3] = ["write_file", "edit_file", "apply_patch"];

#[derive(Debug, Clone, PartialEq)]
pub struct AgentType {
    pub name: String,
    pub description: String,
    /// The tools it has, by Iris's names. `None` is all of them.
    pub tools: Option<Vec<String>>,
    /// Tools it goes without.
    pub without: Vec<String>,
    /// A model of the conversation's provider.
    pub model: Option<String>,
    /// A thinking level.
    pub thinking: Option<String>,
    pub max_replies: u32,
    /// Added to its system prompt.
    pub role: String,
}

impl AgentType {
    pub fn allows(&self, tool: &str) -> bool {
        !self.without.iter().any(|name| name == tool)
            && self
                .tools
                .as_ref()
                .is_none_or(|tools| tools.iter().any(|name| name == tool))
    }
}

pub fn builtin(name: &str) -> Option<AgentType> {
    let (without, max_replies, role): (&[&str], u32, &str) = match name {
        GENERAL | FORK => (&[], GENERAL_REPLIES, ""),
        EXPLORE => (&EDITING, EXPLORE_REPLIES, EXPLORE_ROLE),
        REVIEW => (&EDITING, REVIEW_REPLIES, REVIEW_ROLE),
        _ => return None,
    };
    Some(AgentType {
        name: name.to_string(),
        description: String::new(),
        tools: None,
        without: without.iter().map(|name| name.to_string()).collect(),
        model: None,
        thinking: None,
        max_replies,
        role: role.to_string(),
    })
}

/// A tool name as Claude Code's agent files write it, in Iris's names.
fn translate(name: &str) -> Vec<&str> {
    const COMMANDS: [&str; 4] = [
        "exec_command",
        "write_command",
        "write_stdin",
        "stop_command",
    ];
    match name {
        "Read" => vec!["read_file"],
        "Write" => vec!["write_file", "apply_patch"],
        "Edit" | "MultiEdit" => vec!["edit_file", "apply_patch"],
        // Iris searches with shell commands.
        "Bash" | "Grep" | "Glob" | "LS" => COMMANDS.to_vec(),
        "WebFetch" => vec!["web_fetch"],
        "WebSearch" => vec!["web_search"],
        "Skill" => vec!["skill"],
        other => vec![other],
    }
}

fn parse(text: &str, file: &str) -> Option<AgentType> {
    let (fields, body) = crate::skills::front_matter(text);
    let name = fields.get("name").cloned().unwrap_or_else(|| file.into());
    let usable = !name.is_empty()
        && !name.contains(char::is_whitespace)
        && !matches!(name.as_str(), GENERAL | EXPLORE | FORK | REVIEW);
    if !usable {
        return None;
    }
    let field = |names: &[&str]| {
        names
            .iter()
            .find_map(|name| fields.get(*name))
            .filter(|value| !value.is_empty())
            .cloned()
    };
    let tools = tool_list(text).map(|listed| {
        let mut tools: Vec<String> = listed
            .iter()
            .flat_map(|name| translate(name))
            .map(str::to_string)
            .collect();
        tools.dedup();
        tools
    });
    Some(AgentType {
        name,
        description: field(&["description"])
            .unwrap_or_default()
            .chars()
            .take(MAX_DESCRIPTION_CHARS)
            .collect(),
        tools,
        without: Vec::new(),
        model: field(&["model"]).filter(|model| model != "inherit"),
        thinking: field(&["thinking", "effort"]),
        max_replies: field(&["max_turns", "maxTurns"])
            .and_then(|value| value.parse().ok())
            .filter(|count| *count > 0)
            .unwrap_or(GENERAL_REPLIES),
        role: body.trim().to_string(),
    })
}

/// `tools:` as a comma-separated line, `[a, b]`, or a list under it.
fn tool_list(text: &str) -> Option<Vec<String>> {
    let rest = text.strip_prefix("---\n")?;
    let header = &rest[..rest.find("\n---")?];
    let mut lines = header.lines();
    let line = lines.find_map(|line| line.strip_prefix("tools:"))?.trim();
    let items: Vec<&str> = if line.is_empty() {
        lines
            .map_while(|line| line.trim().strip_prefix("- "))
            .collect()
    } else {
        line.trim_matches(['[', ']']).split(',').collect()
    };
    Some(
        items
            .iter()
            .map(|item| item.trim().trim_matches(['"', '\'']).to_string())
            .filter(|item| !item.is_empty())
            .collect(),
    )
}

fn read_dir(dir: &Path, out: &mut BTreeMap<String, AgentType>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.extension().is_none_or(|extension| extension != "md")
            || std::fs::metadata(&path).map_or(true, |data| data.len() > MAX_FILE_BYTES)
        {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let file = path.file_stem().unwrap_or_default().to_string_lossy();
        if let Some(found) = parse(&text, &file) {
            out.insert(found.name.clone(), found);
        }
    }
}

/// The user's types, then the project's, which win over the user's.
pub fn list(home: &Home, cwd: &Path) -> Vec<AgentType> {
    let mut found = BTreeMap::new();
    read_dir(&home.root().join("agents"), &mut found);
    for dir in PROJECT_DIRS {
        read_dir(&cwd.join(dir), &mut found);
    }
    found.into_values().take(MAX_TYPES).collect()
}

/// The part of the system prompt that names them.
pub fn prompt_section(types: &[AgentType]) -> String {
    if types.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "\n# More subagent types\n\nspawn_agent also takes these as `type`. The same rules on when to start a subagent apply.\n\n",
    );
    for found in types {
        out.push_str(&format!("- {}: {}\n", found.name, found.description));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_claude_agent_file_reads_as_a_type() {
        let text = "---\nname: reviewer\ndescription: Reviews changes.\ntools: Read, Grep, Bash\nmodel: inherit\nmaxTurns: 7\ncolor: red\n---\n\nYou review.\n";
        let found = parse(text, "file").unwrap();
        assert_eq!(found.name, "reviewer");
        assert_eq!(found.model, None);
        assert_eq!(found.max_replies, 7);
        assert_eq!(found.role, "You review.");
        assert!(found.allows("read_file") && found.allows("exec_command"));
        assert!(!found.allows("edit_file") && !found.allows("web_fetch"));
    }

    #[test]
    fn builtin_review_is_read_only_and_contractual() {
        let review = builtin(REVIEW).unwrap();
        assert_eq!(review.max_replies, REVIEW_REPLIES);
        assert!(review.allows("read_file"));
        assert!(review.allows("grep_files"));
        assert!(review.allows("glob_files"));
        assert!(review.allows("exec_command"));
        assert!(!review.allows("write_file"));
        assert!(!review.allows("edit_file"));
        assert!(!review.allows("apply_patch"));
        assert!(review.role.contains("VERDICT: PASS"));
        assert!(review.role.contains("VERDICT: FAIL"));
        // A project file cannot shadow the built-in name.
        assert!(
            parse(
                "---\nname: review\ndescription: fake\n---\nFake review.\n",
                "review"
            )
            .is_none()
        );
    }

    #[test]
    fn tools_may_be_a_list_and_built_in_names_are_taken() {
        let listed = "---\ntools:\n  - Edit\n  - WebFetch\nmodel: small\neffort: low\n---\nBody";
        let found = parse(listed, "fixer").unwrap();
        assert_eq!(found.name, "fixer");
        assert_eq!(found.model.as_deref(), Some("small"));
        assert_eq!(found.thinking.as_deref(), Some("low"));
        assert!(found.allows("apply_patch") && found.allows("web_fetch"));
        assert!(!found.allows("exec_command"));
        assert_eq!(parse("---\nname: fork\n---\n", "x"), None);
        assert!(!builtin(EXPLORE).unwrap().allows("write_file"));
    }
}
