// Beside the conversation: how full its context is, how fast the model writes, and what runs in the background.
import { useState } from 'react';
import { Icon } from '../Icons.jsx';
import { useTranscript } from '../store.js';
import { formatTokens } from '../conversation/transcript.js';
import { requestsOf, share, speedSummary, waitLabel } from './metrics.js';
import { BackgroundTasks } from './TasksUI.jsx';
import { CronSchedules } from './CronsPanel.jsx';

function Card({ title, children, aside }) {
  const [open, setOpen] = useState(true);
  return (
    <section className="panel-card" aria-label={title}>
      <button className="panel-card-head" onClick={children ? () => setOpen(o => !o) : undefined} aria-expanded={children ? open : undefined} disabled={!children}>
        <span>{title}</span>
        {children && <Icon name={open ? 'caretDown' : 'caretRight'} size={13} className="muted" />}
        {aside && <span className="panel-card-aside">{aside}</span>}
      </button>
      {open && children && <div className="panel-card-body">{children}</div>}
    </section>
  );
}

/** The speed of the last request with a trend of recent ones, and under it the wait for its first token, how
    much of it came from the cache, and the tokens of the whole conversation. */
export function Speed({ entries, spent, requests = requestsOf(entries) }) {
  const speed = speedSummary(requests);
  const total = spent ? spent.input + spent.output : 0;
  if (!speed && !total) return null;
  const peak = Math.max(...speed?.recent ?? [], 1);
  const last = requests.at(-1);
  const waited = requests.findLast(request => request.wait_ms != null)?.wait_ms;
  // After compaction no reply is left to time; the count of tokens stays.
  const stats = [
    ...(last ? [
      ['TTFT', waited == null ? '—' : waitLabel(waited), 'The wait from sending the last request to its first token.'],
      ['Cache hit', share(last.cached, last.input), `Last request: ${last.cached?.toLocaleString() ?? '—'} of ${last.input.toLocaleString()} input tokens read from cache.${spent ? ` Whole conversation: ${share(spent.cached, spent.input)}.` : ''}`],
    ] : []),
    ...(total ? [['Total tokens', formatTokens(total), `Every request of this conversation: ${formatTokens(spent.input)} in (${formatTokens(spent.cached)} from the cache), ${formatTokens(spent.output)} out.`]] : []),
  ];
  return (
    <div className="usage">
      {speed && <div className="usage-speed">
        {/* What the figure measures, and how old it is, are said on hovering it. */}
        <div className="usage-speed-metric" title={[speed.label, speed.behind > 0 && (speed.behind === 1 ? '1 request ago' : `${speed.behind} requests ago`), speed.title].filter(Boolean).join('\n')}>
          <div className="usage-speed-value"><b>{speed.value}</b><span>tok/s</span></div>
        </div>
        {speed.recent.length > 1 && <div className="spark" aria-hidden="true">{speed.recent.map((v, i) => <span key={i} style={{ height: `${Math.max(8, v / peak * 100)}%` }} />)}</div>}
      </div>}
      <dl className="tps-stats">
        {stats.map(([label, value, title]) => <div key={label} title={title}><dt>{label}</dt><dd>{value}</dd></div>)}
      </dl>
    </div>
  );
}

export function contextOf(context) {
  if (!context) return null;
  const used = context.input + context.output;
  return { used, window: context.window, percent: used * 100 / Math.max(1, context.window), label: `${formatTokens(used)} / ${formatTokens(context.window)}` };
}

export function useTelemetry(id) {
  const { context, entries, spent } = useTranscript(id, t => ({ context: t?.context, entries: t?.entries, spent: t?.spent }));
  return { context: contextOf(context), entries: entries ?? [], spent };
}

export function ContextBar({ percent }) {
  const value = Math.round(Math.min(100, percent));
  return (
    <div className={`context-bar ${percent > 100 ? 'over' : percent >= 80 ? 'high' : ''}`} role="meter" aria-valuemin={0} aria-valuemax={100} aria-valuenow={value} aria-label="Context window used">
      <span style={{ width: `${Math.max(1, value)}%` }} />
    </div>
  );
}

export function RightPanel({ session }) {
  const { context, entries, spent } = useTelemetry(session.id);
  const requests = requestsOf(entries);
  const timed = requests.length > 0 || spent?.input > 0;
  return (
    <aside className="right-panel" aria-label="Conversation details">
      <Card title="Context" aside={<span title="Context used by the last request">{context ? `${context.label} · ${Math.round(context.percent)}%` : 'After the first reply'}</span>} />
      {context && <ContextBar percent={context.percent} />}
      {timed && <Card title="TPS"><Speed requests={requests} spent={spent} /></Card>}
      <BackgroundTasks key={session.id} session={session} />
      <CronSchedules key={`cron-${session.id}`} session={session} />
    </aside>
  );
}
