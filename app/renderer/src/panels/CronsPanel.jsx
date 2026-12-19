// Scheduled (cron) tasks owned by this session, shown in the right details panel.
// Approved V2-A design: borderless time+timezone rows with pure title, icon
// pause/resume button, and click-to-expand prose prompt + TPS-style KV drawer.
import { useEffect, useState } from 'react';
import { Icon } from '../Icons.jsx';
import {
  askConfirm,
  deleteCron,
  loadCrons,
  notify,
  runCronNow,
  toggleCron,
  useStore,
} from '../store.js';

function fallbackTz() {
  const offsetMin = -new Date().getTimezoneOffset();
  const sign = offsetMin >= 0 ? '+' : '-';
  const abs = Math.abs(offsetMin);
  return `GMT${sign}${Math.floor(abs / 60)}:${String(abs % 60).padStart(2, '0')}`;
}

const report = error => notify(error.message, 'error');

function CronStat({ label, children, ...props }) {
  return <div className="cron-stat">
    <dt>{label}</dt>
    <dd {...props}>{children}</dd>
  </div>;
}

function CronItem({ sessionId, job, open, onToggleOpen }) {
  const failed = job.last_status === 'error';
  const hhmm = job.next_time || (job.next_at ? new Date(job.next_at * 1000).toTimeString().slice(0, 5) : '--:--');
  const tz = job.next_tz || fallbackTz();
  const action = job.enabled ? 'Pause' : 'Resume';
  const icon = job.enabled ? 'pause' : 'play';
  const cls = [
    'cron-item',
    !job.enabled && 'paused',
    failed && 'failed',
    open && 'open',
  ].filter(Boolean).join(' ');

  const handle = run => e => {
    e.stopPropagation();
    run();
  };
  const onToggleEnabled = handle(() => toggleCron(sessionId, job.id, !job.enabled).catch(report));
  const onRun = handle(() => runCronNow(sessionId, job.id).catch(report));
  const onDelete = handle(() => askConfirm({
    title: 'Delete scheduled task?',
    message: `${job.name} (${job.schedule}) will no longer wake this session.`,
    action: 'Delete',
    run: () => deleteCron(sessionId, job.id).catch(report),
  }));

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
          aria-label={`${action} schedule ${job.name}`}
          title={`${action} schedule`}
          onClick={onToggleEnabled}
        >
          <Icon name={icon} size={13} />
        </button>
      </div>

      {open && (
        <div className="cron-drawer">
          <div className="cron-drawer-sep" />
          <p className="cron-prompt">{job.prompt}</p>
          {failed && job.last_error && <div className="cron-error">{job.last_error}</div>}
          <dl className="cron-stats">
            <CronStat label="Repeat" className="mono" title={job.schedule}>{job.schedule}</CronStat>
            <CronStat label="Next">{job.enabled ? (job.next_local || `${hhmm} ${tz}`) : 'Paused'}</CronStat>
            <CronStat label="Runs" className={failed ? 'err' : undefined}>
              {job.run_count}{failed ? ' · Failed' : job.last_status === 'fired' ? ' · OK' : ''}
            </CronStat>
          </dl>
          <div className="cron-actions">
            <button type="button" className="cron-act-btn primary grow" onClick={onRun}>
              <Icon name="play" size={12} /> Run now
            </button>
            <button type="button" className="cron-act-btn grow" onClick={onToggleEnabled}>
              <Icon name={icon} size={12} /> {action}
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
  if (!jobs?.length) return null;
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
