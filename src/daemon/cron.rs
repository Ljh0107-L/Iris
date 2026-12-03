//! Persistent scheduled wake-ups ("cron") owned by sessions.
//!
//! An Agent creates a schedule with the `cron_create` tool; when it fires the
//! owning session receives a structured `<cron_event>` message and runs the
//! task itself. Schedules live in `~/.iris/crons.json` and are driven by the
//! local `irisd` process: quitting the Mac app stops this daemon and therefore
//! the schedules, while SSH-host daemons keep their own schedules running.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::{interval, sleep};
use tokio_util::sync::CancellationToken;

use crate::cron::{Schedule, format_local, format_local_time, local_tz_offset};
use crate::home::Home;
use crate::message::Outgoing;
use crate::util;

use super::host::lock;
use super::hub::Hub;

/// How often the scheduler checks for due jobs. Intervals as short as a second
/// are supported for tests and quick reminders.
const TICK: Duration = Duration::from_secs(1);
/// Maximum schedules one session may own.
pub const MAX_PER_SESSION: usize = 20;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CronJob {
    pub id: String,
    /// The session this schedule wakes.
    pub session_id: String,
    pub name: String,
    /// The raw schedule string the Agent gave (cron expression or interval).
    pub schedule: String,
    /// The task prompt delivered at every fire.
    pub prompt: String,
    pub enabled: bool,
    pub created_at_ms: u64,
    /// Next fire, as unix seconds (local schedule evaluation).
    pub next_at: i64,
    pub last_at_ms: Option<u64>,
    /// `"fired"` or a short error.
    pub last_status: Option<String>,
    pub last_error: Option<String>,
    pub run_count: u64,
}

impl CronJob {
    /// JSON the interface and the cron tools read.
    pub fn view(&self) -> Value {
        let human = Schedule::parse(&self.schedule)
            .map(|s| s.human())
            .unwrap_or_else(|_| self.schedule.clone());
        json!({
            "id": self.id,
            "session_id": self.session_id,
            "name": self.name,
            "schedule": self.schedule,
            "schedule_human": human,
            "prompt": self.prompt,
            "enabled": self.enabled,
            "created_at": self.created_at_ms,
            "next_at": self.next_at,
            "next_local": format_local(self.next_at),
            "next_time": format_local_time(self.next_at),
            "next_tz": local_tz_offset(self.next_at),
            "last_at": self.last_at_ms,
            "last_status": self.last_status,
            "last_error": self.last_error,
            "run_count": self.run_count,
        })
    }
}

#[derive(Default)]
struct Inner {
    jobs: Vec<CronJob>,
}

/// The on-disk schedule table, guarded by a mutex and atomically rewritten.
pub struct CronStore {
    path: PathBuf,
    inner: Mutex<Inner>,
}

impl CronStore {
    pub fn load(home: &Home) -> Arc<CronStore> {
        let path = home.root().join("crons.json");
        let jobs = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Vec<CronJob>>(&bytes).ok())
            .unwrap_or_default();
        Arc::new(CronStore {
            path,
            inner: Mutex::new(Inner { jobs }),
        })
    }

    fn save_locked(&self, inner: &Inner) -> std::io::Result<()> {
        let target = &self.path;
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let draft = target.with_extension("json.tmp");
        let bytes = serde_json::to_vec_pretty(&inner.jobs)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        std::fs::write(&draft, bytes)?;
        std::fs::rename(&draft, target)
    }

    pub fn list_for(&self, session_id: &str) -> Vec<CronJob> {
        lock(&self.inner)
            .jobs
            .iter()
            .filter(|j| j.session_id == session_id)
            .cloned()
            .collect()
    }

    pub fn list_json(&self, session_id: &str) -> Value {
        Value::Array(
            self.list_for(session_id)
                .iter()
                .map(CronJob::view)
                .collect(),
        )
    }

    pub fn all_json(&self) -> Value {
        let jobs = lock(&self.inner).jobs.clone();
        Value::Array(jobs.iter().map(CronJob::view).collect())
    }

    pub fn get(&self, id: &str) -> Option<CronJob> {
        lock(&self.inner).jobs.iter().find(|j| j.id == id).cloned()
    }

    /// Adds a job with its first `next_at` computed from `now_secs`.
    pub fn add(&self, mut job: CronJob) -> Result<CronJob, String> {
        let schedule = Schedule::parse(&job.schedule)?;
        let now = util::unix_seconds() as i64;
        job.next_at = schedule.next_after(now).unwrap_or(now + 60);
        let mut inner = lock(&self.inner);
        let count = inner
            .jobs
            .iter()
            .filter(|j| j.session_id == job.session_id)
            .count();
        if count >= MAX_PER_SESSION {
            return Err(format!(
                "this session already has {MAX_PER_SESSION} scheduled tasks; delete one first"
            ));
        }
        inner.jobs.push(job.clone());
        self.save_locked(&inner).map_err(|e| e.to_string())?;
        Ok(job)
    }

    pub fn remove(&self, id: &str) -> Option<CronJob> {
        let mut inner = lock(&self.inner);
        let pos = inner.jobs.iter().position(|j| j.id == id)?;
        let job = inner.jobs.remove(pos);
        let _ = self.save_locked(&inner);
        Some(job)
    }

    /// Removes a schedule only if it belongs to `session_id`.
    pub fn remove_owned(&self, session_id: &str, id: &str) -> Result<CronJob, String> {
        let mut inner = lock(&self.inner);
        let Some(pos) = inner.jobs.iter().position(|j| j.id == id) else {
            return Err(format!("there is no schedule with id `{id}`"));
        };
        if inner.jobs[pos].session_id != session_id {
            return Err(format!("schedule `{id}` belongs to another session"));
        }
        let job = inner.jobs.remove(pos);
        let _ = self.save_locked(&inner);
        Ok(job)
    }

    /// Removes every schedule owned by one of the given sessions (session deletion).
    pub fn remove_for_sessions(&self, session_ids: &[String]) {
        let mut inner = lock(&self.inner);
        let before = inner.jobs.len();
        inner.jobs.retain(|j| !session_ids.contains(&j.session_id));
        if inner.jobs.len() != before {
            let _ = self.save_locked(&inner);
        }
    }

    pub fn set_enabled(&self, id: &str, enabled: bool) -> Option<CronJob> {
        let mut inner = lock(&self.inner);
        let job = inner.jobs.iter_mut().find(|j| j.id == id)?;
        job.enabled = enabled;
        if enabled {
            let now = util::unix_seconds() as i64;
            if let Ok(schedule) = Schedule::parse(&job.schedule) {
                job.next_at = schedule.next_after(now).unwrap_or(now + 60);
            }
        }
        let updated = job.clone();
        let _ = self.save_locked(&inner);
        Some(updated)
    }

    /// Claims every due job: advances `next_at` and bumps the run counter under
    /// the lock so a tick never fires the same job twice.
    pub fn claim_due(&self, now_secs: i64) -> Vec<CronJob> {
        let mut inner = lock(&self.inner);
        let mut due = Vec::new();
        for job in inner.jobs.iter_mut() {
            if !job.enabled || job.next_at > now_secs {
                continue;
            }
            let schedule = Schedule::parse(&job.schedule)
                .unwrap_or(Schedule::Interval(Duration::from_secs(3600)));
            // For intervals, schedule from the claimed time so ticks do not drift.
            job.next_at = match &schedule {
                Schedule::Interval(d) => now_secs + d.as_secs() as i64,
                Schedule::Cron(_) => schedule.next_after(now_secs).unwrap_or(now_secs + 60),
            };
            job.run_count += 1;
            job.last_at_ms = Some(util::unix_millis());
            job.last_status = Some("fired".into());
            job.last_error = None;
            due.push(job.clone());
        }
        if !due.is_empty() {
            let _ = self.save_locked(&inner);
        }
        due
    }

    pub fn mark_result(&self, id: &str, error: Option<String>) {
        let mut inner = lock(&self.inner);
        if let Some(job) = inner.jobs.iter_mut().find(|j| j.id == id) {
            job.last_error = error.clone();
            job.last_status = Some(if error.is_some() { "error" } else { "fired" }.into());
            let _ = self.save_locked(&inner);
        }
    }
}

/// Builds the structured message delivered to the owning session at fire time.
pub fn fire_message(job: &CronJob) -> String {
    let fired = format_local(util::unix_seconds() as i64);
    let name = job.name.replace(['"', '\n', '\r'], " ");
    let schedule = job.schedule.replace(['"', '\n', '\r'], " ");
    let prompt = job.prompt.replace("</cron_event>", "< /cron_event>");
    format!(
        "<cron_event id=\"{}\" name=\"{name}\" schedule=\"{schedule}\" fired_at=\"{fired}\">\n\
         [Scheduled wake-up] You created this schedule with the cron tools. The time has come to carry out the task below in this session, with the same working directory and tools. Do it now (for example call the required CLI or service). If this is a recurring schedule and the task is complete, end your turn normally; do not create a duplicate schedule unless the user asks.\n\
         <task>\n{prompt}\n</task>\n\
         </cron_event>",
        job.id
    )
}

/// Runs one claimed job against its owning Host. Missing sessions drop the schedule.
pub async fn fire_job(hub: &Arc<Hub>, job: CronJob) {
    let host = match hub.host(&job.session_id) {
        Ok(host) => host,
        Err(_) => {
            hub.crons.remove(&job.id);
            hub.broadcast_crons(&job.session_id);
            return;
        }
    };
    let text = fire_message(&job);
    // Queue rather than steer so an active turn finishes its current step
    // cleanly; an idle session starts immediately either way.
    if let Err(error) = host.send_internal(Outgoing::from(text), true).await {
        hub.crons.mark_result(&job.id, Some(error.clone()));
        eprintln!(
            "irisd: cron {} failed to wake {}: {error}",
            job.id, job.session_id
        );
    }
    hub.broadcast_crons(&job.session_id);
}

/// Spawns the global scheduler loop until the daemon shuts down.
pub fn start_scheduler(hub: Arc<Hub>, shutdown: CancellationToken) {
    tokio::spawn(async move {
        let mut ticker = interval(TICK);
        // The first tick is immediate; schedules are evaluated from the second on.
        ticker.tick().await;
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = ticker.tick() => {}
            }
            let now = util::unix_seconds() as i64;
            let due = hub.crons.claim_due(now);
            for job in due {
                let hub = hub.clone();
                tokio::spawn(async move {
                    // Stagger fires a little so several schedules at once do not
                    // hammer the same model endpoint in the same millisecond.
                    sleep(Duration::from_millis(150)).await;
                    fire_job(&hub, job).await;
                });
            }
        }
    });
}

impl Hub {
    /// Pushes the current schedule list of one session to every connected client.
    pub fn broadcast_crons(&self, session_id: &str) {
        let data = self.crons.list_json(session_id);
        self.broadcast(&json!({"event": "crons", "session": session_id, "data": data}));
    }
}

/// The tool-facing service implemented by `Hub`.
pub struct HubCron(pub Arc<Hub>);

impl crate::tools::cron::CronService for HubCron {
    fn create(
        &self,
        req: crate::tools::cron::CronCreateRequest,
    ) -> crate::tools::cron::BoxFuture<'_, Result<crate::tools::cron::CronJobInfo, String>> {
        let hub = self.0.clone();
        Box::pin(async move {
            let id = format!("cron-{}", util::new_id());
            let job = CronJob {
                id,
                session_id: req.session_id,
                name: req.name,
                schedule: req.schedule,
                prompt: req.prompt,
                enabled: true,
                created_at_ms: util::unix_millis(),
                next_at: 0,
                last_at_ms: None,
                last_status: None,
                last_error: None,
                run_count: 0,
            };
            let saved = hub.crons.add(job)?;
            hub.broadcast_crons(&saved.session_id);
            Ok(CronJobInfo::from(&saved))
        })
    }

    fn list(&self, session_id: &str) -> Vec<crate::tools::cron::CronJobInfo> {
        self.0
            .crons
            .list_for(session_id)
            .iter()
            .map(CronJobInfo::from)
            .collect()
    }

    fn delete(&self, session_id: &str, id: &str) -> Result<(), String> {
        let job = self.0.crons.remove_owned(session_id, id)?;
        self.0.broadcast_crons(&job.session_id);
        Ok(())
    }
}

use crate::tools::cron::CronJobInfo;

impl From<&CronJob> for CronJobInfo {
    fn from(job: &CronJob) -> Self {
        CronJobInfo {
            id: job.id.clone(),
            name: job.name.clone(),
            schedule: job.schedule.clone(),
            schedule_human: Schedule::parse(&job.schedule)
                .map(|s| s.human())
                .unwrap_or_else(|_| job.schedule.clone()),
            prompt: job.prompt.clone(),
            enabled: job.enabled,
            next_at: job.next_at,
            next_local: format_local(job.next_at),
            run_count: job.run_count,
            last_status: job.last_status.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::Home;

    fn job(id: &str, schedule: &str) -> CronJob {
        CronJob {
            id: id.into(),
            session_id: "s1".into(),
            name: "tick".into(),
            schedule: schedule.into(),
            prompt: "do the thing".into(),
            enabled: true,
            created_at_ms: 0,
            next_at: 0,
            last_at_ms: None,
            last_status: None,
            last_error: None,
            run_count: 0,
        }
    }

    #[test]
    fn store_persists_lists_toggles_and_claims_due_jobs() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().to_path_buf());
        let store = CronStore::load(&home);
        let saved = store.add(job("cron-1", "2s")).unwrap();
        assert!(saved.next_at > util::unix_seconds() as i64);
        assert_eq!(store.list_for("s1").len(), 1);
        assert_eq!(store.list_for("other").len(), 0);

        // A fresh store reads the same file.
        let reloaded = CronStore::load(&home);
        assert_eq!(reloaded.list_for("s1").len(), 1);

        let now = util::unix_seconds() as i64;
        assert!(reloaded.claim_due(now).is_empty());
        let due = reloaded.claim_due(saved.next_at + 1);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].run_count, 1);
        assert_eq!(reloaded.list_for("s1")[0].run_count, 1);

        // Disabled jobs are never claimed.
        assert!(reloaded.set_enabled("cron-1", false).is_some());
        assert!(reloaded.claim_due(now + 10_000).is_empty());
        assert!(reloaded.set_enabled("cron-1", true).is_some());

        assert!(
            reloaded.remove_owned("other", "cron-1").is_err(),
            "another session must not delete cron-1"
        );
        assert!(reloaded.remove_owned("s1", "cron-1").is_ok());
        assert_eq!(reloaded.list_for("s1").len(), 0);
        assert!(reloaded.remove("cron-1").is_none());
    }

    #[test]
    fn fire_message_wraps_the_prompt_in_a_structured_block() {
        let mut job = job("cron-9", "0 */4 * * *");
        job.name = "Status report".into();
        job.prompt = "Call the notify CLI and send hi".into();
        let text = fire_message(&job);
        assert!(text.starts_with("<cron_event id=\"cron-9\""));
        assert!(text.contains("name=\"Status report\""));
        assert!(text.contains("schedule=\"0 */4 * * *\""));
        assert!(text.contains("Call the notify CLI and send hi"));
        assert!(text.ends_with("</cron_event>"));
    }
}
