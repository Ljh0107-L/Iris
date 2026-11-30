// Adds irisd's hourly counts into this computer's local days and into models.
export const dayKey = d => `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')}`;

const zero = () => ({ input: 0, cached: 0, output: 0, tokens: 0, requests: 0 });
function add(sum, hour) {
  sum.input += hour.input;
  sum.cached += hour.cached ?? 0;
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
    if (!models.has(key)) models.set(key, { protocol: hour.protocol, model: hour.model, ...zero() });
    add(models.get(key), hour);
  }
  const days = Object.fromEntries(Object.entries(byDay).map(([day, sum]) => [day, sum.tokens]));
  return { totals, byDay, days, today: byDay[dayKey(now)] ?? zero(), models: [...models.values()].sort((a, b) => b.tokens - a.tokens) };
}

/** The last `count` days up to today, oldest first, those without use included. */
export function recentDays(byDay, count, now = new Date()) {
  return Array.from({ length: count }, (_, i) => {
    const date = new Date(now.getFullYear(), now.getMonth(), now.getDate() - (count - 1 - i));
    return { date, key: dayKey(date), ...(byDay[dayKey(date)] ?? zero()) };
  });
}

/** A round number at or above `max`, for the top of a chart. */
export function niceCeiling(max) {
  if (max <= 0) return 1;
  const unit = 10 ** Math.floor(Math.log10(max));
  return [1, 2, 2.5, 5, 10].map(step => step * unit).find(top => top >= max);
}
