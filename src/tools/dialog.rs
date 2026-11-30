//! The tools that talk to the user: the task list and questions.

use serde_json::Value;

use crate::ask::{AskKind, Question, Reply};
use crate::message::ToolCall;

use super::{CallContext, NOT_RUN, ToolOutput};

const MAX_QUESTIONS: usize = 4;

pub fn update_plan(arguments: &Value) -> ToolOutput {
    let Some(steps) = arguments["plan"].as_array() else {
        return ToolOutput::error("missing required array argument `plan`");
    };
    for step in steps {
        let named = step["step"].as_str().is_some_and(|text| !text.is_empty());
        let status = matches!(
            step["status"].as_str(),
            Some("pending" | "in_progress" | "completed")
        );
        if !named || !status {
            return ToolOutput::error(
                "every item needs `step` text and a `status` of pending, in_progress or completed",
            );
        }
    }
    ToolOutput::ok("Plan updated.")
}

/// Waits for the user, giving up when the turn stops or a message arrives.
async fn wait(call: &ToolCall, kind: AskKind, context: &CallContext) -> Result<Reply, ToolOutput> {
    if context.control.has_steer() {
        return Err(ToolOutput::error(
            "Not asked: the user sent a new message. Read it first.",
        ));
    }
    let mut waiting = context
        .control
        .gate()
        .ask(&call.id, context.from.clone(), kind);
    tokio::select! {
        biased;
        _ = context.stop.cancelled() => Err(ToolOutput::error(NOT_RUN)),
        reply = &mut waiting.answer => reply.map_err(|_| ToolOutput::error(NOT_RUN)),
        _ = context.control.steered() => Err(ToolOutput::error(
            "No answer: the user sent a new message instead. Read it first.",
        )),
    }
}

pub async fn ask_user(call: &ToolCall, arguments: &Value, context: &CallContext) -> ToolOutput {
    let questions: Vec<Question> = match serde_json::from_value(arguments["questions"].clone()) {
        Ok(questions) => questions,
        Err(error) => return ToolOutput::error(format!("invalid `questions`: {error}")),
    };
    if questions.is_empty() || questions.len() > MAX_QUESTIONS {
        return ToolOutput::error(format!("ask between 1 and {MAX_QUESTIONS} questions"));
    }
    let kind = AskKind::Question {
        questions: questions.clone(),
    };
    match wait(call, kind, context).await {
        Ok(Reply::Answers { answers }) => {
            let text = questions
                .iter()
                .enumerate()
                .map(|(index, question)| {
                    let answer = answers
                        .get(index)
                        .filter(|chosen| !chosen.is_empty())
                        .map_or_else(|| "(no answer)".to_string(), |chosen| chosen.join(", "));
                    format!("Q: {}\nA: {answer}", question.question)
                })
                .collect::<Vec<_>>()
                .join("\n\n");
            ToolOutput::ok(text)
        }
        Ok(_) => ToolOutput::ok("The user chose not to answer."),
        Err(output) => output,
    }
}
