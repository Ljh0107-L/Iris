// Token use: totals, the last month and year of days, and which models it went to.
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { Icon } from '../Icons.jsx';
import { Spinner } from '../ui.jsx';
import { api } from '../store.js';
import { PROTOCOLS } from './model-settings.js';
import { cacheDetails, calendarWeeks, summarize, niceCeiling, recentDays } from './usage.js';
import { share } from '../panels/metrics.js';
import { formatTokens } from '../conversation/transcript.js';

const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
const WEEKS = 53;
const weekGrid = { gridTemplateColumns: `repeat(${WEEKS}, minmax(0, 1fr))` };
const dateLabel = ({ date }) => `${MONTHS[date.getMonth()]} ${date.getDate()}`;
const requests = n => `${n.toLocaleString('en-US')} ${n === 1 ? 'request' : 'requests'}`;

// A year of daily token counts, one column per week (Sunday on top), like a contribution graph.
function Heatmap({ byDay }) {
  const [hover, setHover] = useState(null);
  const box = useRef(null), tip = useRef(null);
  // The tip stays inside the graph: over a day at either end it moves in.
  useLayoutEffect(() => {
    if (!hover) return;
    const half = tip.current.offsetWidth / 2;
    tip.current.style.left = `${Math.max(half, Math.min(hover.x, box.current.clientWidth - half))}px`;
  }, [hover]);
  // Moving the tooltip shouldn't reconcile an entire year of cells.
  const { grid, months } = useMemo(() => {
    const { cells, months, max } = calendarWeeks(byDay, WEEKS);
    const level = t => !t || !max ? 0 : Math.ceil(4 * Math.sqrt(t / max));
    const grid = cells.map(cell => (
      <span key={cell.key} data-day={cell.key} className={`heat-cell ${cell.future ? 'future' : `l${level(cell.tokens)}`}`}
        onMouseEnter={e => {
          const el = e.currentTarget;
          setHover(cell.future ? null : { ...cell, x: el.offsetLeft + el.offsetWidth / 2, y: el.offsetTop });
        }} />
    ));
    return { grid, months };
  }, [byDay]);
  return (
    <div className="heatmap" ref={box} onMouseLeave={() => setHover(null)}>
      <div className="heatmap-grid" style={{ ...weekGrid, gridAutoFlow: 'column' }}>
        {grid}
      </div>
      <div className="heatmap-months" style={weekGrid}>
        {months.filter(m => m.column <= WEEKS - 3).map(m => <span key={m.column} style={{ gridColumn: m.column + 1 }}>{MONTHS[m.month]}</span>)}
      </div>
      {hover && <div className="heat-tip" role="tooltip" ref={tip} style={{ top: hover.y }}>
        <span>{dateLabel(hover)}</span>
        <b>{hover.tokens ? `${formatTokens(hover.tokens)} tokens` : 'No usage'}</b>
      </div>}
    </div>
  );
}

// The last month, a bar a day. Pointing at a day says what made it up.
function DailyChart({ days }) {
  const [at, setAt] = useState(null);
  const top = niceCeiling(Math.max(...days.map(d => d.tokens)));
  const left = i => `${(i + 0.5) * 100 / days.length}%`;
  const shown = days[at];
  // The tip leans inward at either end, so that it stays inside the card.
  const lean = at == null ? 0 : at < days.length * 0.2 ? 0 : at > days.length * 0.8 ? 100 : 50;
  return (
    <div className="daily" onMouseLeave={() => setAt(null)}>
      <div className="daily-scale" aria-hidden="true"><span>{formatTokens(top)}</span><span>{formatTokens(top / 2)}</span><span>0</span></div>
      <div className="daily-plot" role="img" aria-label={`Tokens a day for the last ${days.length} days`}>
        <i className="daily-line" style={{ top: 0 }} /><i className="daily-line" style={{ top: '50%' }} />
        {days.map((d, i) => (
          <span key={d.key} data-day={d.key} className={`daily-column ${i === at ? 'on' : ''}`} onMouseEnter={() => setAt(i)}>
            {d.tokens > 0 && <b style={{ height: `${Math.max(1.5, d.tokens * 100 / top)}%` }} />}
          </span>
        ))}
        {shown && <div className="daily-tip" role="tooltip" style={{ left: left(at), transform: `translateX(-${lean}%)` }}>
          <span>{dateLabel(shown)}</span>
          {shown.tokens ? <>
            <strong>{formatTokens(shown.tokens)} tokens</strong>
            <span>{formatTokens(shown.input)} in · {share(shown.cached, shown.cacheInput)} cached</span>
            <span>{formatTokens(shown.output)} out · {shown.requests} {shown.requests === 1 ? 'request' : 'requests'}</span>
          </> : <strong>No usage</strong>}
        </div>}
      </div>
      <div className="daily-dates" aria-hidden="true">{[0, 7, 14, 21, days.length - 1].map(i => <span key={i} style={{ left: left(i) }}>{dateLabel(days[i])}</span>)}</div>
    </div>
  );
}

function Panel({ title, aside, children }) {
  return <section className="usage-panel" aria-label={title}>
    <header><h2>{title}</h2>{aside && <span>{aside}</span>}</header>
    {children}
  </section>;
}

export function UsagePage() {
  const [summary, setSummary] = useState(null);
  const [error, setError] = useState(null);
  useEffect(() => { api('usage.get').then(data => setSummary(summarize(data.hours))).catch(e => setError(e.message)); }, []);
  if (error) return <div className="form-error" role="alert"><Icon name="alert" size={14} /> {error}</div>;
  if (!summary) return <div className="usage-loading"><Spinner size={14} /> Adding up…</div>;
  const { totals, byDay, models, today } = summary;
  if (!totals.requests) return <div className="grouped-empty">No usage yet. It appears here after your first reply.</div>;
  const recent = recentDays(byDay, 30);
  const month = recent.reduce((sum, d) => sum + d.tokens, 0);
  const active = Object.keys(byDay).length;
  const stats = [
    { label: 'Total tokens', value: formatTokens(totals.tokens), note: `${formatTokens(totals.input)} in · ${formatTokens(totals.output)} out` },
    { label: 'Today', value: formatTokens(today.tokens), note: requests(today.requests) },
    { label: 'Requests', value: totals.requests.toLocaleString('en-US'), note: `${active} active ${active === 1 ? 'day' : 'days'}` },
    { label: 'Cache hit', value: share(totals.cached, totals.cacheInput), note: totals.cacheInput
      ? `${formatTokens(totals.cached)} read from cache · ${formatTokens(totals.cacheInput)} input with cache data` : 'Cache reads unavailable' },
  ];
  return <div className="usage-page">
    <div className="usage-tiles">
      {stats.map(s => <div key={s.label} className="usage-tile" role="group" aria-label={s.label} title={s.note}><span className="usage-tile-label">{s.label}</span><span className="usage-tile-value">{s.value}</span></div>)}
    </div>
    <Panel title="Last 30 days" aside={`${formatTokens(month)} tokens`}><DailyChart days={recent} /></Panel>
    <Panel title="Past year"><Heatmap byDay={byDay} /></Panel>
    <Panel title="Models" aside="All time">
      <ol className="usage-models">
        {models.map(m => (
          <li className="usage-model-line" key={`${m.protocol}/${m.model}`} title={`${m.model} · ${PROTOCOLS[m.protocol] ?? m.protocol} · ${requests(m.requests)}\nInput ${formatTokens(m.input)} (${share(m.cached, m.cacheInput)} cached) · output ${formatTokens(m.output)}\n${cacheDetails(m)}`}>
            <span className="usage-model-name">{m.model}</span>
            <span className="usage-protocol">{PROTOCOLS[m.protocol] ?? m.protocol}</span>
            <span className="usage-model-bar"><span style={{ width: `${100 * m.tokens / (totals.tokens || 1)}%` }} /></span>
            <span className="usage-model-tokens">{formatTokens(m.tokens)}</span>
            <span className="usage-model-share">{share(m.tokens, totals.tokens)}</span>
          </li>
        ))}
      </ol>
    </Panel>
  </div>;
}
