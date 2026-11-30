//! A goal the user set: Iris starts another round whenever one ends, until the
//! model says it is reached or blocked, or the user steps in.

use serde::{Deserialize, Serialize};

/// Rounds Iris starts on its own before it checks with the user.
pub const MAX_ROUNDS: u32 = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Active,
    Paused,
    Complete,
    Blocked,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Goal {
    pub text: String,
    pub status: Status,
    /// Why it paused or blocked, or how it was checked.
    #[serde(default)]
    pub note: String,
    /// Rounds started on their own since the user last set or resumed it.
    #[serde(default)]
    pub rounds: u32,
}

impl Goal {
    pub fn new(text: &str) -> Goal {
        Goal {
            text: text.to_string(),
            status: Status::Active,
            note: String::new(),
            rounds: 0,
        }
    }
}

const RULES: &str = "Keep working until the goal is fully reached. Before you say so, check it against the real state of things: run the checks and look at the results. Then call update_goal with status complete. Call it with status blocked only if you cannot go on without the user.";

pub fn start_message(goal: &str) -> String {
    format!("<goal>\n{goal}\n</goal>\n\n{RULES}")
}

pub fn continue_message(goal: &str) -> String {
    format!("The goal is not marked reached yet. Continue.\n\n<goal>\n{goal}\n</goal>\n\n{RULES}")
}

pub fn resume_message(goal: &str) -> String {
    format!("Resume working toward the goal.\n\n<goal>\n{goal}\n</goal>\n\n{RULES}")
}
