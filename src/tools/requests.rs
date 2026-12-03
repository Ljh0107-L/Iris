//! Built-in tools for tracking and resolving long-running async Requests in
//! collaborative sessions (`track_request` and `resolve_request`).

use serde_json::{Value, json};

use crate::provider::ToolSpec;

use super::CallContext;

#[derive(Debug, Clone, Default)]
pub struct TrackRequestArgs {
    pub id: Option<String>,
    pub title: Option<String>,
    pub progress: Option<String>,
    pub linked_session_id: Option<String>,
    pub linked_task_ids: Option<Vec<String>>,
    pub status: Option<String>,
    pub pause_reason: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ResolveRequestArgs {
    pub id: Option<String>,
    pub status: String,
    pub summary: String,
}

#[derive(Debug, Clone)]
pub struct ResolvedRequestInfo {
    pub id: String,
    pub requester: String,
    pub status: String,
    pub summary: String,
}

#[derive(Debug, Clone)]
pub struct OpenRequestSummary {
    pub id: String,
    pub requester: String,
    pub status: String,
    pub title: String,
    pub pause_reason: String,
}

pub trait RequestService: Send + Sync {
    fn track(
        &self,
        caller_id: &str,
        requester: Option<String>,
        args: TrackRequestArgs,
    ) -> Result<String, String>;

    fn resolve(
        &self,
        caller_id: &str,
        args: ResolveRequestArgs,
    ) -> Result<ResolvedRequestInfo, String>;

    fn open_for_session(&self, session_id: &str) -> Vec<OpenRequestSummary>;
}

pub fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "track_request".into(),
            description: "Create (root/orchestrator only) or update a tracked async Request for a genuine human-initiated goal so teammates can monitor it on the Requests board. Never use for internal parent-to-child check-ins, cron wakes, or quick Q&A. Write `title` like a concise Map card (plain text, no markdown, no pasted prompts, e.g. \"API v2 · Ready\"). Requester and prompt entry id are filled automatically by Iris.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "id": {"type": "string", "description": "Existing request id to update/rebind; omit to create a new request (root only) or update the open request linked to this child session."},
                    "title": {"type": "string", "description": "Concise Map-card-style plain-text title (no markdown, ~3–8 words, max 48 chars)."},
                    "progress": {"type": "string", "description": "One concise plain-text progress sentence (no raw log dumps)."},
                    "linked_session_id": {"type": "string", "description": "Child session id handling this request, or empty string to clear."},
                    "linked_task_ids": {"type": "array", "items": {"type": "string"}, "description": "Background command ids linked to this request."},
                    "status": {"type": "string", "enum": ["running", "paused"], "description": "Optional status update."},
                    "pause_reason": {"type": "string", "description": "Why the request is paused, when status is paused."}
                },
                "required": [],
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "resolve_request".into(),
            description: "Mark a tracked async Request as done (with a clean human-readable final summary) or cancelled (removes obsolete requests cleanly from the board).".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "id": {"type": "string", "description": "Request id to resolve; omit to resolve the open request linked to this session."},
                    "status": {"type": "string", "enum": ["done", "cancelled"], "description": "Final status. Defaults to done."},
                    "summary": {"type": "string", "description": "Concise final conclusion or cancellation reason."}
                },
                "required": ["summary"],
                "additionalProperties": false
            }),
        },
    ]
}

fn opt_str(arguments: &Value, key: &str) -> Option<String> {
    arguments[key]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub fn track(arguments: &Value, context: &CallContext) -> Result<String, String> {
    let Some(service) = context.toolbox.request_service() else {
        return Err("request tracking is managed by the Iris daemon".into());
    };
    let caller_id = context
        .toolbox
        .parent
        .as_ref()
        .map(|p| p.session_id.as_str())
        .unwrap_or_default();
    let linked_session_id = arguments
        .get("linked_session_id")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string());
    let linked_task_ids = arguments
        .get("linked_task_ids")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| {
                    v.as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .or_else(|| v.as_u64().map(|n| n.to_string()))
                })
                .collect::<Vec<_>>()
        });
    let args = TrackRequestArgs {
        id: opt_str(arguments, "id"),
        title: opt_str(arguments, "title"),
        progress: opt_str(arguments, "progress"),
        linked_session_id,
        linked_task_ids,
        status: opt_str(arguments, "status"),
        pause_reason: opt_str(arguments, "pause_reason"),
    };
    service.track(caller_id, context.requester.clone(), args)
}

pub fn resolve(arguments: &Value, context: &CallContext) -> Result<String, String> {
    let Some(service) = context.toolbox.request_service() else {
        return Err("request tracking is managed by the Iris daemon".into());
    };
    let caller_id = context
        .toolbox
        .parent
        .as_ref()
        .map(|p| p.session_id.as_str())
        .unwrap_or_default();
    let summary = opt_str(arguments, "summary")
        .ok_or_else(|| "missing required string argument `summary`".to_string())?;
    let status = opt_str(arguments, "status").unwrap_or_else(|| "done".into());
    if status != "done" && status != "cancelled" {
        return Err("`status` must be `done` or `cancelled`".into());
    }
    let info = service.resolve(
        caller_id,
        ResolveRequestArgs {
            id: opt_str(arguments, "id"),
            status,
            summary,
        },
    )?;
    // Tag the enclosing turn's assistant reply with the request's requester so
    // the `Mine` personal view always includes the resolution reply.
    context.toolbox.record_resolved_for(&info.requester);
    Ok(format!(
        "Resolved request `{}` ({}, for {}): {}",
        info.id, info.status, info.requester, info.summary
    ))
}
