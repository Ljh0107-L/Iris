// Scheduled (cron) tasks owned by this session, shown in the right details panel.
// The Agent creates them through cron_create; this panel only shows state and
// offers pause/resume, run-now and delete.
import { useEffect, useState } from 'react';
import { Icon } from './Icons.jsx';
import {
  askConfirm,
  deleteCron,
  loadCrons,
  notify,
  runCronNow,
  toggleCron,
  useStore,
} from './store.js';

function nextLabel(nextAt) {
  if (!nextAt) return '';
  const diff = nextAt * 1000 - Date.now();
  if (diff <= 0) return 'due';
  const sec = Math.round(diff / 1000);
  if (sec < 60) return `in ${sec}s`;
  if (sec < 3600) return `in ${Math.round(sec / 60)}m`;
  if (sec < 86400) return `in ${Math.round(sec / 3600)}h`;
  return `in ${Math.round(sec / 86400)}d`;
}

function CronItem({ sessionId, job }) {
  const [, tick] = useState(0);
  useEffect(() => {
    const timer = setInterval(() => tick(n => n + 1), 30_000);
    return () => clearInterval(timer);
  }, []);
  const failed = job.last_status === 'error';
  return (
    <div className={`cron-item ${job.enabled ? '' : 'paused'}`}>
      <div className="cron-row">
        <span className={`tree-dot ${job.enabled ? 'running' : 'stopped'}`} />
        <div className="cron-main" title={job.prompt}>
          <div className="cron-name">{job.name}</div>
          <div className="cron-sched" title={job.schedule}>
            {job.schedule_human || job.schedule} · {job.enabled ? `next ${nextLabel(job.next_at)}` : 'paused'}
          </div>
        </div>
        <button
          type="button"
          className="cron-switch-button"
          role="switch"
          aria-checked={job.enabled}
          aria-label={`${job.enabled ? 'Pause' : 'Resume'} schedule ${job.name}`}
          title={job.enabled ? 'Pause schedule' : 'Resume schedule'}
          onClick={() => toggleCron(sessionId, job.id, !job.enabled).catch(error => notify(error.message, 'error'))}
        >
          <span className={`cron-switch ${job.enabled ? 'on' : ''}`} />
        </button>
      </div>
      <div className="cron-foot">
        <button
          type="button"
          className="cron-text-action"
          onClick={() => runCronNow(sessionId, job.id).catch(error => notify(error.message, 'error'))}
        >
          <Icon name="refresh" size={12} /> Run now
        </button>
        <span className={`cron-meta ${failed ? 'failed' : ''}`} title={job.last_error || undefined}>
          {job.run_count} runs{failed ? ' · last failed' : job.last_status === 'fired' ? ' · last ran ok' : ''}
        </span>
        <button
          type="button"
          className="cron-delete"
          aria-label={`Delete schedule ${job.name}`}
          title="Delete schedule"
          onClick={() => askConfirm({
            title: 'Delete scheduled task?',
            message: `${job.name} (${job.schedule_human || job.schedule}) will no longer wake this session.`,
            action: 'Delete',
            run: () => deleteCron(sessionId, job.id).catch(error => notify(error.message, 'error')),
          })}
        >
          <Icon name="trash" size={13} />
        </button>
      </div>
    </div>
  );
}

export function CronSchedules({ session }) {
  const jobs = useStore(s => s.crons[session.id]);
  useEffect(() => { void loadCrons(session.id); }, [session.id]);
  if (!jobs || jobs.length === 0) return null;
  return (
    <section className="panel-card cron-card" aria-label="Scheduled tasks">
      <div className="panel-card-head">
        <span>Schedules</span>
        <span className="panel-card-aside">{jobs.length}</span>
      </div>
      <div className="panel-card-body cron-list">
        {jobs.map(job => <CronItem key={job.id} sessionId={session.id} job={job} />)}
      </div>
    </section>
  );
}
