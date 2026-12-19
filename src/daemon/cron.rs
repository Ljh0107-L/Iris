//! Persistent scheduled wake-ups ("cron") owned by sessions.
//!
//! An Agent creates a schedule with the `cron_create` tool; when it fires the
//! owning session receives a structured `<cron_event>` message and runs the
//! task itself. Schedules live in `~/.iris/crons.json` and are driven by the
//! `irisd` process: quitting the app stops this daemon and therefore the
//! schedules.

use std::collections::HashSet;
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
use crate::tools::cron::{BoxFuture, CronCreateRequest, CronJobInfo, CronService};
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
    fn schedule_human(&self) -> String {
        Schedule::parse(&self.schedule)
            .map(|s| s.human())
            .unwrap_or_else(|_| self.schedule.clone())
    }

    fn next_after(&self, now: i64) -> Result<i64, String> {
        let schedule = Schedule::parse(&self.schedule)?;
        match schedule.next_after(now) {
            Some(next) if !format_local_time(next).is_empty() => Ok(next),
            None if matches!(schedule, Schedule::Cron(_)) => {
                Err("no next local run found for this cron expression".into())
            }
            _ => Err("schedule interval exceeds the local timestamp range".into()),
        }
    }

    /// A stale or invalid saved schedule must not turn into an hourly job.
    fn reschedule(&mut self, now: i64) -> bool {
        match self.next_after(now) {
            Ok(next) => {
                self.next_at = next;
                true
            }
            Err(error) => {
                self.enabled = false;
                self.last_status = Some("error".into());
                self.last_error = Some(error);
                false
            }
        }
    }

    fn due(&self, now: i64) -> bool {
        self.enabled && self.next_at <= now
    }

    /// JSON the interface and the cron tools read.
    pub fn view(&self) -> Value {
        json!({
            "id": self.id,
            "session_id": self.session_id,
            "name": self.name,
            "schedule": self.schedule,
            "schedule_human": self.schedule_human(),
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

/// The on-disk schedule table, guarded by a mutex and atomically rewritten.
pub struct CronStore {
    path: PathBuf,
    jobs: Mutex<Vec<CronJob>>,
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
            jobs: Mutex::new(jobs),
        })
    }

    fn save_locked(&self, jobs: &[CronJob]) -> std::io::Result<()> {
        let target = &self.path;
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let draft = target.with_extension("json.tmp");
        let bytes = serde_json::to_vec_pretty(jobs)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        std::fs::write(&draft, bytes)?;
        std::fs::rename(&draft, target)
    }

    pub fn list_for(&self, session_id: &str) -> Vec<CronJob> {
        lock(&self.jobs)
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

    pub fn get(&self, id: &str) -> Option<CronJob> {
        lock(&self.jobs).iter().find(|j| j.id == id).cloned()
    }

    /// Adds a job with its first `next_at` computed from `now_secs`.
    pub fn add(&self, mut job: CronJob) -> Result<CronJob, String> {
        job.next_at = job.next_after(util::unix_seconds() as i64)?;
        let mut jobs = lock(&self.jobs);
        let count = jobs
            .iter()
            .filter(|j| j.session_id == job.session_id)
            .count();
        if count >= MAX_PER_SESSION {
            return Err(format!(
                "this session already has {MAX_PER_SESSION} scheduled tasks; delete one first"
            ));
        }
        jobs.push(job.clone());
        self.save_locked(&jobs).map_err(|e| e.to_string())?;
        Ok(job)
    }

    pub fn remove(&self, id: &str) -> Option<CronJob> {
        self.remove_checked(id, None).ok()
    }

    /// Removes a schedule only if it belongs to `session_id`.
    pub fn remove_owned(&self, session_id: &str, id: &str) -> Result<CronJob, String> {
        self.remove_checked(id, Some(session_id))
    }

    fn remove_checked(&self, id: &str, owner: Option<&str>) -> Result<CronJob, String> {
        let mut jobs = lock(&self.jobs);
        let Some(pos) = jobs.iter().position(|j| j.id == id) else {
            return Err(format!("there is no schedule with id `{id}`"));
        };
        if owner.is_some_and(|session_id| jobs[pos].session_id != session_id) {
            return Err(format!("schedule `{id}` belongs to another session"));
        }
        let job = jobs.remove(pos);
        let _ = self.save_locked(&jobs);
        Ok(job)
    }

    /// Removes every schedule owned by one of the given sessions (session deletion).
    pub fn remove_for_sessions(&self, session_ids: &[String]) {
        let mut jobs = lock(&self.jobs);
        let before = jobs.len();
        jobs.retain(|j| !session_ids.contains(&j.session_id));
        if jobs.len() != before {
            let _ = self.save_locked(&jobs);
        }
    }

    pub fn set_enabled(&self, id: &str, enabled: bool) -> Option<CronJob> {
        let mut jobs = lock(&self.jobs);
        let job = jobs.iter_mut().find(|j| j.id == id)?;
        job.enabled = enabled;
        if enabled {
            job.reschedule(util::unix_seconds() as i64);
        }
        let updated = job.clone();
        let _ = self.save_locked(&jobs);
        Some(updated)
    }

    /// Claims every due job: advances `next_at` and bumps the run counter under
    /// the lock so a tick never fires the same job twice.
    /// Jobs of the sessions `resting` names wait for another time.
    pub fn claim_due(&self, now_secs: i64, resting: impl Fn(&str) -> bool) -> Vec<CronJob> {
        let mut jobs = lock(&self.jobs);
        let mut due = Vec::new();
        let mut changed = false;
        for job in jobs.iter_mut() {
            if !job.due(now_secs) || resting(&job.session_id) {
                continue;
            }
            changed = true;
            if !job.reschedule(now_secs) {
                continue;
            }
            job.run_count += 1;
            job.last_at_ms = Some(util::unix_millis());
            job.last_status = Some("fired".into());
            job.last_error = None;
            due.push(job.clone());
        }
        if changed {
            let _ = self.save_locked(&jobs);
        }
        due
    }

    pub fn mark_result(&self, id: &str, error: Option<String>) {
        let mut jobs = lock(&self.jobs);
        if let Some(job) = jobs.iter_mut().find(|j| j.id == id) {
            job.last_status = Some(if error.is_some() { "error" } else { "fired" }.into());
            job.last_error = error;
            let _ = self.save_locked(&jobs);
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
         [Scheduled wake-up] Run the task below once in this session's working directory. Keep interrupted work paused. Finish the turn when this run is complete. Iris schedules the next run automatically.\n\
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
    if let Err(error) = host.send(Outgoing::cron(text), true).await {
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
            // Look up only due owners, outside the schedule lock. In particular,
            // a stale session-list snapshot must not count a run after archive.
            let mut ready: HashSet<_> = lock(&hub.crons.jobs)
                .iter()
                .filter(|job| job.due(now))
                .map(|job| job.session_id.clone())
                .collect();
            if ready.is_empty() {
                continue;
            }
            ready.retain(|id| {
                hub.loaded(id)
                    .map(|host| host.info())
                    .or_else(|| super::info::saved(&hub.home, id))
                    .is_none_or(|info| !info.archived)
            });
            let due = hub.crons.claim_due(now, |id| !ready.contains(id));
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

impl CronService for HubCron {
    fn create(&self, req: CronCreateRequest) -> BoxFuture<'_, Result<CronJobInfo, String>> {
        Box::pin(async move {
            let saved = self.0.crons.add(CronJob {
                id: format!("cron-{}", util::new_id()),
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
            })?;
            self.0.broadcast_crons(&saved.session_id);
            Ok(CronJobInfo::from(&saved))
        })
    }

    fn list(&self, session_id: &str) -> Vec<CronJobInfo> {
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

impl From<&CronJob> for CronJobInfo {
    fn from(job: &CronJob) -> Self {
        CronJobInfo {
            id: job.id.clone(),
            name: job.name.clone(),
            schedule: job.schedule.clone(),
            schedule_human: job.schedule_human(),
            prompt: job.prompt.clone(),
            enabled: job.enabled,
            next_at: job.next_at,
            next_local: format!(
                "{}:{:02} {}",
                format_local(job.next_at),
                job.next_at.rem_euclid(60),
                local_tz_offset(job.next_at)
            ),
            run_count: job.run_count,
            last_status: job.last_status.clone(),
            last_error: job.last_error.clone(),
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
        assert!(store.add(job("overflow", "18446744073709551615s")).is_err());
        let saved = store.add(job("cron-1", "2s")).unwrap();
        assert!(saved.next_at > util::unix_seconds() as i64);
        assert_eq!(store.list_for("s1").len(), 1);
        assert_eq!(store.list_for("other").len(), 0);

        // A fresh store reads the same file.
        let reloaded = CronStore::load(&home);
        assert_eq!(reloaded.list_for("s1").len(), 1);

        let now = util::unix_seconds() as i64;
        assert!(reloaded.claim_due(now, |_| false).is_empty());
        assert!(reloaded.claim_due(saved.next_at, |_| true).is_empty());
        let due = reloaded.claim_due(saved.next_at + 1, |_| false);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].next_at, saved.next_at + 3);
        assert!(reloaded.claim_due(saved.next_at + 1, |_| false).is_empty());
        assert_eq!(due[0].run_count, 1);
        assert_eq!(reloaded.list_for("s1")[0].run_count, 1);

        // Disabled jobs are never claimed.
        assert!(reloaded.set_enabled("cron-1", false).is_some());
        assert!(reloaded.claim_due(now + 10_000, |_| false).is_empty());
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
    fn invalid_saved_schedules_are_paused_instead_of_firing_on_a_fallback_interval() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().to_path_buf());
        let store = CronStore::load(&home);
        lock(&store.jobs).push(job("invalid", "@once"));
        assert!(store.claim_due(1, |_| false).is_empty());
        let saved = CronStore::load(&home).get("invalid").unwrap();
        assert!(!saved.enabled);
        assert_eq!(saved.run_count, 0);
        assert!(saved.last_error.is_some());
        assert!(!store.set_enabled("invalid", true).unwrap().enabled);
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
