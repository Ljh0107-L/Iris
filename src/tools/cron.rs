//! Agent-facing scheduled wake-ups (cron).
//!
//! The Agent creates a schedule for its own session; the daemon's scheduler
//! (`crate::daemon::cron`) fires a structured message back into that session.
//! In standalone kernel use without a daemon, no service is installed and the
//! tools report that schedules need the running Iris daemon.

use std::fmt::Write;

pub use futures_util::future::BoxFuture;
use serde::Serialize;
use serde_json::Value;

use crate::cron::Schedule;

use super::{CallContext, Toolbox};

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
    pub last_error: Option<String>,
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

fn own_session(toolbox: &Toolbox) -> Result<&str, String> {
    if toolbox.session_id.is_empty() {
        return Err("this session cannot create scheduled tasks".into());
    }
    Ok(&toolbox.session_id)
}

/// `cron_create`: schedule recurring wake-ups of this session.
pub async fn create(arguments: &Value, context: &CallContext) -> Result<String, String> {
    let name = needed(arguments, "name")?;
    let schedule = needed(arguments, "schedule")?;
    // Validate before persisting so the model gets an immediate, actionable error.
    Schedule::parse(schedule)
        .map_err(|error| format!("cron_create only supports recurring schedules: {error}"))?;
    let prompt = needed(arguments, "prompt")?;

    let toolbox = &context.toolbox;
    let session_id = own_session(toolbox)?;
    let service = toolbox
        .cron_service()
        .ok_or("scheduled tasks are available in the running Iris app, not in standalone mode")?;
    let info = service
        .create(CronCreateRequest {
            session_id: session_id.to_string(),
            name: name.to_string(),
            schedule: schedule.to_string(),
            prompt: prompt.to_string(),
        })
        .await?;
    Ok(format!(
        "Scheduled recurring task \"{}\" ({}, `{}`). Next run (local time): {}. Use id `{}` with cron_list for details or cron_delete to cancel.",
        info.name, info.schedule_human, info.schedule, info.next_local, info.id
    ))
}

/// `cron_list`: summaries, or one complete schedule belonging to this session.
pub fn list(arguments: &Value, context: &CallContext) -> Result<String, String> {
    let id = arguments
        .get("id")
        .map(|_| text(arguments, "id").ok_or("`id` must be a non-empty string"))
        .transpose()?;
    let toolbox = &context.toolbox;
    let session_id = own_session(toolbox)?;
    let service = toolbox
        .cron_service()
        .ok_or("scheduled tasks are available in the running Iris app")?;
    let jobs = service.list(session_id);
    if let Some(id) = id {
        let job = jobs
            .iter()
            .find(|job| job.id == id)
            .ok_or_else(|| format!("this session has no schedule with id `{id}`"))?;
        return serde_json::to_string_pretty(job).map_err(|error| error.to_string());
    }
    if jobs.is_empty() {
        return Ok("This session has no scheduled tasks. Use cron_create for a recurring schedule (a 5-field cron expression or an interval like `4h`).".into());
    }
    let mut out = format!("{} scheduled task(s) for this session:\n", jobs.len());
    for job in jobs {
        let state = if job.enabled { "on" } else { "paused" };
        let _ = write!(
            out,
            "- {} [{state}] \"{}\" schedule `{}` ({}) next: {} runs: {}",
            job.id, job.name, job.schedule, job.schedule_human, job.next_local, job.run_count,
        );
        if let Some(last) = job.last_status {
            out.push_str(", last run: ");
            out.push_str(&last);
        }
        out.push('\n');
    }
    Ok(out)
}

/// `cron_delete`: remove one of this session's schedules.
pub async fn delete(arguments: &Value, context: &CallContext) -> Result<String, String> {
    let id = needed(arguments, "id")?;
    let toolbox = &context.toolbox;
    let session_id = own_session(toolbox)?;
    let service = toolbox
        .cron_service()
        .ok_or("scheduled tasks are available in the running Iris app")?;
    service.delete(session_id, id)?;
    Ok(format!("Deleted scheduled task `{id}`."))
}
