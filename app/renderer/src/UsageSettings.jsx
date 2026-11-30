// Token use: totals, the last month and year of days, and which models it went to.
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { Icon } from './Icons.jsx';
import { Spinner } from './ui.jsx';
import { api } from './store.js';
import { summarize, dayKey, niceCeiling, recentDays } from './usage.js';
import { share } from './metrics.js';
import { formatTokens } from './transcript.js';

const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
const WEEKS = 53;
const PROTOCOLS = { anthropic: 'Anthropic Messages', 'openai-responses': 'OpenAI Responses', 'openai-chat': 'OpenAI Chat Completions', gemini: 'Google Gemini' };

// A year of daily token counts, one column per week (Sunday on top), like a contribution graph.
function Heatmap({ days }) {
  const [hover, setHover] = useState(null);
  const [shift, setShift] = useState(0);
  const box = useRef(null), tip = useRef(null);
  // The tip stays inside the graph: over a day at either end it moves in.
  useLayoutEffect(() => {
    if (!hover || !tip.current || !box.current) return;
    const width = tip.current.offsetWidth, room = box.current.clientWidth, left = hover.x - width / 2;
    setShift(Math.max(0, -left) + Math.min(0, room - (left + width)));
  }, [hover]);
  const { columns, months, max } = useMemo(() => {
    const today = new Date(); today.setHours(0, 0, 0, 0);
    const start = new Date(today); start.setDate(start.getDate() - start.getDay() - (WEEKS - 1) * 7);
    const columns = [], months = [];
    let max = 0;
    for (let w = 0; w < WEEKS; w++) {
      const cells = [];
      for (let d = 0; d < 7; d++) {
        const date = new Date(start); date.setDate(start.getDate() + w * 7 + d);
        const key = dayKey(date), tokens = days[key] ?? 0;
        if (date <= today) max = Math.max(max, tokens);
        cells.push({ key, date, tokens, future: date > today });
      }
      if (w === 0 || cells[0].date.getMonth() !== columns[w - 1][0].date.getMonth()) months.push({ column: w, label: MONTHS[cells[0].date.getMonth()] });
      columns.push(cells);
    }
    return { columns, months: months.filter((m, i) => i === months.length - 1 || months[i + 1].column - m.column >= 3), max };
  }, [days]);
  const level = t => !t || !max ? 0 : Math.max(1, Math.ceil(4 * Math.log1p(t) / Math.log1p(max)));
  const show = (e, cell) => {
    const r = box.current.getBoundingClientRect(), c = e.currentTarget.getBoundingClientRect();
    setHover({ ...cell, x: c.left - r.left + c.width / 2, y: c.top - r.top });
  };
  return (
    <div className="heatmap" ref={box} onMouseLeave={() => setHover(null)}>
      <div className="heatmap-grid" style={{ gridTemplateColumns: `repeat(${WEEKS}, 1fr)` }}>
        {columns.map((cells, w) => cells.map((cell, d) => (
          <span key={cell.key} data-day={cell.key} className={`heat-cell l${level(cell.tokens)} ${cell.future ? 'future' : ''}`} style={{ gridColumn: w + 1, gridRow: d + 1 }}
            onMouseEnter={cell.future ? undefined : e => show(e, cell)} />
        )))}
      </div>
      <div className="heatmap-months" style={{ gridTemplateColumns: `repeat(${WEEKS}, 1fr)` }}>
        {months.map(m => <span key={m.column} style={{ gridColumn: `${m.column + 1} / span 3` }}>{m.label}</span>)}
      </div>
      {hover && <div className="heat-tip" role="tooltip" ref={tip} style={{ left: hover.x + shift, top: hover.y }}>
        <span>{MONTHS[hover.date.getMonth()]} {hover.date.getDate()}</span>
        <b>{hover.tokens ? `${formatTokens(hover.tokens)} tokens` : 'No usage'}</b>
      </div>}
    </div>
  );
}

// The last month, a bar a day. Pointing at a day says what made it up.
function DailyChart({ days }) {
  const [at, setAt] = useState(null);
  const top = niceCeiling(Math.max(...days.map(d => d.tokens)));
  const label = d => `${MONTHS[d.date.getMonth()]} ${d.date.getDate()}`;
  const shown = at == null ? null : days[at];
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
        {shown && <div className="daily-tip" role="tooltip" style={{ left: `${(at + 0.5) * 100 / days.length}%`, transform: `translateX(-${lean}%)` }}>
          <span>{label(shown)}</span>
          {shown.tokens ? <>
            <strong>{formatTokens(shown.tokens)} tokens</strong>
            <span>{formatTokens(shown.input)} in · {share(shown.cached, shown.input)} cached</span>
            <span>{formatTokens(shown.output)} out · {shown.requests} {shown.requests === 1 ? 'request' : 'requests'}</span>
          </> : <strong>No usage</strong>}
        </div>}
      </div>
      <div className="daily-dates" aria-hidden="true">{[0, 7, 14, 21, days.length - 1].map(i => <span key={i} style={{ left: `${(i + 0.5) * 100 / days.length}%` }}>{label(days[i])}</span>)}</div>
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
  const [data, setData] = useState(null);
  const [error, setError] = useState(null);
  useEffect(() => { api('usage.get').then(setData, e => setError(e.message)); }, []);
  const summary = useMemo(() => data && summarize(data.hours), [data]);
  if (error) return <div className="form-error" role="alert"><Icon name="alert" size={14} /> {error}</div>;
  if (!summary) return <div className="usage-loading"><Spinner size={14} /> Adding up…</div>;
  const { totals, byDay, days, models, today } = summary;
  if (!totals.requests) return <div className="grouped-empty">No usage yet. It appears here after your first reply.</div>;
  const recent = recentDays(byDay, 30);
  const month = recent.reduce((sum, d) => sum + d.tokens, 0);
  const active = Object.keys(days).length;
  const top = models[0]?.tokens || 1;
  const stats = [
    { label: 'Total tokens', value: formatTokens(totals.tokens), note: `${formatTokens(totals.input)} in · ${formatTokens(totals.output)} out` },
    { label: 'Today', value: formatTokens(today.tokens), note: `${today.requests.toLocaleString('en-US')} ${today.requests === 1 ? 'request' : 'requests'}` },
    { label: 'Requests', value: totals.requests.toLocaleString('en-US'), note: `${active} active ${active === 1 ? 'day' : 'days'}` },
    { label: 'Cache hit', value: share(totals.cached, totals.input), note: `${formatTokens(totals.cached)} read from cache` },
  ];
  return <div className="usage-page">
    <div className="usage-tiles">
      {stats.map(s => <div key={s.label} className="usage-tile" role="group" aria-label={s.label} title={s.note}><span className="usage-tile-label">{s.label}</span><span className="usage-tile-value">{s.value}</span></div>)}
    </div>
    {data.missing_hosts > 0 && <div className="row-meta" role="status">{data.missing_hosts === 1 ? 'One host did' : `${data.missing_hosts} hosts did`} not answer: its use is not counted here.</div>}
    <Panel title="Last 30 days" aside={`${formatTokens(month)} tokens`}><DailyChart days={recent} /></Panel>
    <Panel title="Past year"><Heatmap days={days} /></Panel>
    <Panel title="Models">
      <ol className="usage-models">
        {models.map(m => (
          <li key={`${m.protocol}/${m.model}`} title={`${PROTOCOLS[m.protocol] ?? m.protocol} · ${m.requests.toLocaleString('en-US')} ${m.requests === 1 ? 'request' : 'requests'}\nInput ${formatTokens(m.input)} (${share(m.cached, m.input)} cached) · output ${formatTokens(m.output)}`}>
            <div className="usage-model-line">
              <span className="usage-model-name">{m.model}</span>
              <span className="usage-model-tokens">{formatTokens(m.tokens)}</span>
              <span className="usage-model-share">{share(m.tokens, totals.tokens)}</span>
            </div>
            <span className="usage-model-bar"><span style={{ width: `${Math.max(1, 100 * m.tokens / top)}%` }} /></span>
          </li>
        ))}
      </ol>
    </Panel>
  </div>;
}
