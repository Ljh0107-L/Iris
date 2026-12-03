// Scheduled (cron) tasks owned by this session, shown in the right details panel.
// Approved V2-A design: borderless time+timezone rows with pure title, icon
// pause/resume button, and click-to-expand prose prompt + TPS-style KV drawer.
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

function fallbackClock(nextAt) {
  if (!nextAt) return '--:--';
  const d = new Date(nextAt * 1000);
  return `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`;
}

function fallbackTz() {
  const offsetMin = -new Date().getTimezoneOffset();
  const sign = offsetMin >= 0 ? '+' : '-';
  const abs = Math.abs(offsetMin);
  return `GMT${sign}${Math.floor(abs / 60)}:${String(abs % 60).padStart(2, '0')}`;
}

function CronItem({ sessionId, job, open, onToggleOpen }) {
  const failed = job.last_status === 'error';
  const hhmm = job.next_time || fallbackClock(job.next_at);
  const tz = job.next_tz || fallbackTz();
  const cls = [
    'cron-item',
    !job.enabled && 'paused',
    failed && 'failed',
    open && 'open',
  ].filter(Boolean).join(' ');

  const onToggleEnabled = e => {
    e.stopPropagation();
    toggleCron(sessionId, job.id, !job.enabled).catch(error => notify(error.message, 'error'));
  };
  const onRun = e => {
    e.stopPropagation();
    runCronNow(sessionId, job.id).catch(error => notify(error.message, 'error'));
  };
  const onDelete = e => {
    e.stopPropagation();
    askConfirm({
      title: 'Delete scheduled task?',
      message: `${job.name} (${job.schedule}) will no longer wake this session.`,
      action: 'Delete',
      run: () => deleteCron(sessionId, job.id).catch(error => notify(error.message, 'error')),
    });
  };

  return (
    <div className={cls}>
      <div
        className="cron-row"
        role="button"
        tabIndex={0}
        aria-expanded={open}
        onClick={onToggleOpen}
        onKeyDown={e => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); onToggleOpen(); } }}
      >
        <div className="cron-clock">
          <span className="cron-hhmm">{hhmm}</span>
          <span className="cron-tz">{job.enabled ? tz : 'Paused'}</span>
        </div>
        <div className="cron-title" title={job.name}>{job.name}</div>
        <button
          type="button"
          className={`cron-state-btn ${!job.enabled ? 'is-paused' : ''}`}
          aria-label={`${job.enabled ? 'Pause' : 'Resume'} schedule ${job.name}`}
          title={job.enabled ? 'Pause schedule' : 'Resume schedule'}
          onClick={onToggleEnabled}
        >
          <Icon name={job.enabled ? 'pause' : 'play'} size={13} />
        </button>
      </div>

      {open && (
        <div className="cron-drawer">
          <div className="cron-drawer-sep" />
          <p className="cron-prompt">{job.prompt}</p>
          {failed && job.last_error && <div className="cron-error">{job.last_error}</div>}
          <dl className="cron-stats">
            <div className="cron-stat">
              <dt>Repeat</dt>
              <dd className="mono" title={job.schedule}>{job.schedule}</dd>
            </div>
            <div className="cron-stat">
              <dt>Next</dt>
              <dd>{job.enabled ? (job.next_local || `${hhmm} ${tz}`) : 'Paused'}</dd>
            </div>
            <div className="cron-stat">
              <dt>Runs</dt>
              <dd className={failed ? 'err' : undefined}>
                {job.run_count}{failed ? ' · Failed' : job.last_status === 'fired' ? ' · OK' : ''}
              </dd>
            </div>
          </dl>
          <div className="cron-actions">
            <button type="button" className="cron-act-btn primary grow" onClick={onRun}>
              <Icon name="play" size={12} /> Run now
            </button>
            <button type="button" className="cron-act-btn grow" onClick={onToggleEnabled}>
              <Icon name={job.enabled ? 'pause' : 'play'} size={12} /> {job.enabled ? 'Pause' : 'Resume'}
            </button>
            <button
              type="button"
              className="cron-act-btn trash"
              aria-label={`Delete schedule ${job.name}`}
              title="Delete schedule"
              onClick={onDelete}
            >
              <Icon name="trash" size={14} />
            </button>
          </div>
        </div>
      )}
    </div>
  );
}

export function CronSchedules({ session }) {
  const jobs = useStore(s => s.crons[session.id]);
  const [cardOpen, setCardOpen] = useState(true);
  const [openId, setOpenId] = useState(null);
  useEffect(() => { void loadCrons(session.id); }, [session.id]);
  if (!jobs || jobs.length === 0) return null;
  return (
    <section className="panel-card cron-card" aria-label="Scheduled tasks">
      <button
        type="button"
        className="panel-card-head"
        onClick={() => setCardOpen(o => !o)}
        aria-expanded={cardOpen}
      >
        <span>Schedules</span>
        <Icon name={cardOpen ? 'caretDown' : 'caretRight'} size={13} className="muted" />
      </button>
      {cardOpen && (
        <div className="panel-card-body cron-list">
          {jobs.map(job => (
            <CronItem
              key={job.id}
              sessionId={session.id}
              job={job}
              open={openId === job.id}
              onToggleOpen={() => setOpenId(cur => cur === job.id ? null : job.id)}
            />
          ))}
        </div>
      )}
    </section>
  );
}
