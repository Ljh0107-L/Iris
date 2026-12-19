// Adds irisd's hourly counts into this computer's local days and into models.
import { formatTokens } from '../conversation/transcript.js';

export const dayKey = d => `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')}`;

const zero = () => ({ input: 0, cached: 0, cacheInput: 0, output: 0, tokens: 0, requests: 0 });
function add(sum, hour) {
  sum.input += hour.input;
  sum.cached += hour.cached ?? 0;
  sum.cacheInput += hour.cache_read_input ?? (hour.cached == null ? 0 : hour.input);
  sum.output += hour.output;
  sum.tokens += hour.input + hour.output;
  sum.requests += hour.requests;
}

export function summarize(hours, now = new Date()) {
  const totals = zero();
  const byDay = {};
  const models = new Map();
  for (const hour of hours) {
    add(totals, hour);
    add(byDay[dayKey(new Date(hour.at))] ??= zero(), hour);
    const key = `${hour.protocol}\n${hour.model}`;
    if (!models.has(key)) models.set(key, { protocol: hour.protocol, model: hour.model, ...zero(), cacheWrite: null, uncached: null, misses: {} });
    const model = models.get(key);
    add(model, hour);
    if (hour.cache_write != null) model.cacheWrite = (model.cacheWrite ?? 0) + hour.cache_write;
    if (hour.uncached != null) model.uncached = (model.uncached ?? 0) + hour.uncached;
    for (const [reason, count] of Object.entries(hour.cache_misses ?? {})) {
      model.misses[reason] = (model.misses[reason] ?? 0) + count;
    }
  }
  const days = Object.fromEntries(Object.entries(byDay).map(([day, sum]) => [day, sum.tokens]));
  return { totals, byDay, days, today: byDay[dayKey(now)] ?? zero(), models: [...models.values()].sort((a, b) => b.tokens - a.tokens) };
}

export function cacheDetails({ input, cached, cacheInput, cacheWrite, uncached, misses }) {
  const unknown = input - cached - (cacheWrite ?? 0) - (uncached ?? 0);
  let text = !cacheInput && cacheWrite == null ? 'Cache details unavailable'
    : `Cache: ${formatTokens(cacheInput ? cached : null)} read · ${formatTokens(cacheWrite)} written · ${formatTokens(uncached)} uncached`
      + (unknown > 0 ? ` · ${formatTokens(unknown)} unknown` : '');
  const reasons = Object.entries(misses).sort((a, b) => b[1] - a[1]).slice(0, 3);
  if (reasons.length) text += '\nReported misses: ' + reasons.map(([r, n]) => `${r.replaceAll('_', ' ')} ×${n}`).join(' · ');
  return text;
}

/** The last `count` days up to today, oldest first, those without use included. */
export function recentDays(byDay, count, now = new Date()) {
  return Array.from({ length: count }, (_, i) => {
    const date = new Date(now.getFullYear(), now.getMonth(), now.getDate() - (count - 1 - i));
    const key = dayKey(date);
    return { date, key, ...(byDay[key] ?? zero()) };
  });
}

/** Heatmap columns run Sunday to Saturday, including the rest of this week. */
export function calendarWeeks(byDay, weeks, today = new Date()) {
  const end = new Date(today);
  end.setDate(today.getDate() + 6 - today.getDay());
  const cells = recentDays(byDay, weeks * 7, end);
  for (const cell of cells) cell.future = cell.date > today;
  const max = Math.max(...cells.map(d => d.future ? 0 : d.tokens));
  const months = [];
  for (let column = 0; column < weeks; column++) {
    const month = cells[column * 7].date.getMonth();
    if (month !== months.at(-1)?.month) months.push({ column, month });
  }
  return { cells, max, months: months.filter((m, i) => !months[i + 1] || months[i + 1].column - m.column >= 3) };
}

/** A round number at or above `max`, for the top of a chart. */
export function niceCeiling(max) {
  if (max <= 0) return 1;
  const unit = 10 ** Math.floor(Math.log10(max));
  return [1, 2, 2.5, 5, 10].map(step => step * unit).find(top => top >= max);
}
