//! The tools that talk to the user: the task list and questions.

use serde::Deserialize;
use serde_json::Value;

use crate::ask::{AskKind, Question, Reply};
use crate::message::ToolCall;

use super::{CallContext, NOT_RUN, ToolOutput};

const MAX_QUESTIONS: usize = 4;
pub(super) const PLAN_STATUSES: [&str; 3] = ["pending", "in_progress", "completed"];

pub fn update_plan(arguments: &Value) -> ToolOutput {
    let Some(steps) = arguments["plan"].as_array() else {
        return ToolOutput::error("missing required array argument `plan`");
    };
    if steps
        .iter()
        .filter(|step| step["status"] == "in_progress")
        .count()
        > 1
    {
        return ToolOutput::error("at most one plan step may be in_progress");
    }
    ToolOutput::ok(if steps.is_empty() {
        "Plan cleared."
    } else {
        "Plan updated."
    })
}

/// Waits for the user, giving up when the turn stops or a message arrives.
pub async fn ask_user(call: &ToolCall, arguments: &Value, context: &CallContext) -> ToolOutput {
    let questions = match Vec::<Question>::deserialize(&arguments["questions"]) {
        Ok(questions) => questions,
        Err(error) => return ToolOutput::error(format!("invalid `questions`: {error}")),
    };
    if questions.is_empty() || questions.len() > MAX_QUESTIONS {
        return ToolOutput::error(format!("ask between 1 and {MAX_QUESTIONS} questions"));
    }
    if context.control.has_steer() {
        return ToolOutput::error("Not asked: the user sent a new message. Read it first.");
    }
    let prompts: Vec<_> = questions.iter().map(|q| q.question.clone()).collect();
    let mut waiting = context
        .control
        .gate()
        .ask(&call.id, AskKind::Question { questions });
    let reply = tokio::select! {
        biased;
        _ = context.stop.cancelled() => return ToolOutput::error(NOT_RUN),
        reply = &mut waiting.answer => reply,
        _ = context.control.steered() => return ToolOutput::error(
            "No answer: the user sent a new message instead. Read it first.",
        ),
    };
    match reply {
        Ok(Reply::Answers { answers }) => {
            let text = prompts
                .iter()
                .enumerate()
                .map(|(index, question)| {
                    let answer = answers
                        .get(index)
                        .filter(|chosen| !chosen.is_empty())
                        .map_or_else(|| "(no answer)".to_string(), |chosen| chosen.join(", "));
                    format!("Q: {question}\nA: {answer}")
                })
                .collect::<Vec<_>>()
                .join("\n\n");
            ToolOutput::ok(text)
        }
        Ok(_) => ToolOutput::ok("The user chose not to answer."),
        Err(_) => ToolOutput::error(NOT_RUN),
    }
}
