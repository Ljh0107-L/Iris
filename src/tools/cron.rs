//! Agent-facing scheduled wake-ups (cron).
//!
//! The Agent creates a schedule for its own session; the daemon's scheduler
//! (`crate::daemon::cron`) fires a structured message back into that session.
//! In standalone kernel use without a daemon, no service is installed and the
//! tools report that schedules need the running Iris daemon.

use std::future::Future;
use std::pin::Pin;

use serde::Serialize;
use serde_json::Value;

use crate::cron::Schedule;

use super::{CallContext, Toolbox};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Parameters for creating a schedule, resolved by the tool layer.
#[derive(Debug, Clone)]
pub struct CronCreateRequest {
    pub session_id: String,
    pub name: String,
    pub schedule: String,
    pub prompt: String,
}

/// A schedule as the model and the interface read it.
#[derive(Debug, Clone, Serialize)]
pub struct CronJobInfo {
    pub id: String,
    pub name: String,
    pub schedule: String,
    pub schedule_human: String,
    pub prompt: String,
    pub enabled: bool,
    pub next_at: i64,
    pub next_local: String,
    pub run_count: u64,
    pub last_status: Option<String>,
}

/// Daemon-backed schedule operations.
pub trait CronService: Send + Sync {
    fn create(&self, req: CronCreateRequest) -> BoxFuture<'_, Result<CronJobInfo, String>>;
    fn list(&self, session_id: &str) -> Vec<CronJobInfo>;
    fn delete(&self, session_id: &str, id: &str) -> Result<(), String>;
}

fn text<'a>(arguments: &'a Value, key: &str) -> Option<&'a str> {
    arguments[key]
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

fn needed<'a>(arguments: &'a Value, key: &str) -> Result<&'a str, String> {
    text(arguments, key).ok_or_else(|| format!("missing required string argument `{key}`"))
}

fn own_session(toolbox: &Toolbox) -> Result<String, String> {
    toolbox
        .parent
        .as_ref()
        .map(|parent| parent.session_id.clone())
        .ok_or_else(|| "this session cannot create scheduled tasks".into())
}

/// `cron_create`: schedule a recurring or interval wake-up of this session.
pub async fn create(arguments: &Value, context: &CallContext) -> Result<String, String> {
    let name = text(arguments, "name")
        .or_else(|| text(arguments, "title"))
        .ok_or("missing required string argument `name` (a short label for the schedule)")?;
    let schedule = needed(arguments, "schedule")?;
    // Validate before persisting so the model gets an immediate, actionable error.
    Schedule::parse(schedule)?;
    let prompt = needed(arguments, "prompt")?;

    let toolbox = &context.toolbox;
    let session_id = own_session(toolbox)?;
    let service = toolbox
        .cron_service()
        .ok_or("scheduled tasks are available in the running Iris app, not in standalone mode")?;
    let info = service
        .create(CronCreateRequest {
            session_id,
            name: name.to_string(),
            schedule: schedule.to_string(),
            prompt: prompt.to_string(),
        })
        .await?;
    Ok(format!(
        "Scheduled \"{}\" ({}, `{}`). The next wake-up is at {} (local time). When it fires, this session receives the task prompt and runs it; the schedule repeats until you call cron_delete or the user removes it in the right panel. Use cron_list to check schedules.",
        info.name, info.schedule_human, info.schedule, info.next_local
    ))
}

/// `cron_list`: the schedules owned by this session.
pub fn list(context: &CallContext) -> String {
    let toolbox = &context.toolbox;
    let Ok(session_id) = own_session(toolbox) else {
        return "This session has no scheduled tasks.".into();
    };
    let Some(service) = toolbox.cron_service() else {
        return "Scheduled tasks are available in the running Iris app.".into();
    };
    let jobs = service.list(&session_id);
    if jobs.is_empty() {
        return "This session has no scheduled tasks. Use cron_create to add one (a 5-field cron expression or an interval like `4h`).".into();
    }
    let mut out = format!("{} scheduled task(s) for this session:\n", jobs.len());
    for job in jobs {
        let state = if !job.enabled { "paused" } else { "on" };
        let last = job
            .last_status
            .as_deref()
            .map(|s| format!(", last run: {s}"))
            .unwrap_or_default();
        out.push_str(&format!(
            "- {} [{}] \"{}\" schedule `{}` ({}) next: {} runs: {}{}\n",
            job.id,
            state,
            job.name,
            job.schedule,
            job.schedule_human,
            job.next_local,
            job.run_count,
            last
        ));
    }
    out
}

/// `cron_delete`: remove one of this session's schedules.
pub async fn delete(arguments: &Value, context: &CallContext) -> Result<String, String> {
    let id = needed(arguments, "id")?;
    let toolbox = &context.toolbox;
    let session_id = own_session(toolbox)?;
    let service = toolbox
        .cron_service()
        .ok_or("scheduled tasks are available in the running Iris app")?;
    service.delete(&session_id, id)?;
    Ok(format!("Deleted scheduled task `{id}`."))
}
