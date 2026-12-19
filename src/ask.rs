//! Questions a running turn puts to the user.

use std::sync::{Arc, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};
use tokio::sync::{oneshot, watch};

use crate::util;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Choice {
    pub label: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Question {
    pub question: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub header: String,
    #[serde(default)]
    pub options: Vec<Choice>,
    #[serde(default)]
    pub multi_select: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AskKind {
    Question { questions: Vec<Question> },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Ask {
    pub id: String,
    pub call_id: String,
    #[serde(flatten)]
    pub kind: AskKind,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Reply {
    /// The user chose not to answer.
    Skip,
    /// One list of chosen or typed answers per question.
    Answers { answers: Vec<Vec<String>> },
}

struct Pending {
    ask: Ask,
    answer: oneshot::Sender<Reply>,
}

#[derive(Default)]
struct Shared {
    pending: Mutex<Vec<Pending>>,
    changed: watch::Sender<u64>,
}

#[derive(Clone, Default)]
pub struct Gate {
    shared: Arc<Shared>,
}

/// Withdraws a question nobody is waiting on any more.
pub struct Waiting {
    gate: Gate,
    id: String,
    pub answer: oneshot::Receiver<Reply>,
}

impl Drop for Waiting {
    fn drop(&mut self) {
        if self.gate.take(&self.id).is_some() {
            self.gate.publish();
        }
    }
}

impl Gate {
    fn waiting(&self) -> MutexGuard<'_, Vec<Pending>> {
        self.shared
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn publish(&self) {
        self.shared.changed.send_modify(|version| *version += 1);
    }

    fn take(&self, id: &str) -> Option<Pending> {
        let mut waiting = self.waiting();
        let index = waiting.iter().position(|pending| pending.ask.id == id)?;
        Some(waiting.remove(index))
    }

    pub fn watch(&self) -> watch::Receiver<u64> {
        self.shared.changed.subscribe()
    }

    pub fn pending(&self) -> Vec<Ask> {
        self.waiting()
            .iter()
            .map(|pending| pending.ask.clone())
            .collect()
    }

    pub fn ask(&self, call_id: &str, kind: AskKind) -> Waiting {
        let (sender, receiver) = oneshot::channel();
        let ask = Ask {
            id: util::new_id(),
            call_id: call_id.to_string(),
            kind,
        };
        let id = ask.id.clone();
        self.waiting().push(Pending {
            ask,
            answer: sender,
        });
        self.publish();
        Waiting {
            gate: self.clone(),
            id,
            answer: receiver,
        }
    }

    /// The user's answer. False if the question is no longer waiting.
    pub fn reply(&self, id: &str, reply: Reply) -> bool {
        let Some(pending) = self.take(id) else {
            return false;
        };
        let _ = pending.answer.send(reply);
        self.publish();
        true
    }
}
