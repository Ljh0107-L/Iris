// How fast the model writes, for the right panel and the context button; and a share as a percentage. Each
// reply in the history carries what its request took (see Metrics in src/message.rs).

const WINDOW_MS = 20; // a shorter window measures the timer and the network, not the model

/** The requests of a conversation, oldest first. */
export const requestsOf = entries => entries.flatMap(({ entry }) => entry.role === 'assistant' && entry.metrics
  ? [{ ...entry.metrics, model: entry.model, protocol: entry.protocol }] : []);

/** Output tokens per second: from the first output to the end where that was seen, else of the whole request. */
export function speedOf(r) {
  // Reasoning that was not streamed was written before the first output: it is left out with its time.
  const out = r.output - (r.thought ? 0 : r.reasoning ?? 0);
  const ms = r.wait_ms == null ? null : r.total_ms - r.wait_ms;
  if (ms >= WINDOW_MS && out >= 1) return { tps: out * 1000 / ms, basis: 'decode' };
  return r.total_ms > 0 && r.output > 0 ? { tps: r.output * 1000 / r.total_ms, basis: 'request' } : null;
}

/** The latest request whose speed is worth showing: timed from its first output if one of its model was. */
export function speedSummary(requests) {
  const last = requests.at(-1);
  if (!last) return null;
  const same = r => r.model === last.model && r.protocol === last.protocol;
  const decoded = requests.findLastIndex(r => same(r) && speedOf(r)?.basis === 'decode');
  const index = decoded >= 0 ? decoded : requests.findLastIndex(r => same(r) && speedOf(r));
  if (index < 0) return { value: '—', label: 'Speed unavailable', recent: [], behind: 0 };
  const speed = speedOf(requests[index]);
  return {
    value: `~${speed.tps >= 100 ? Math.round(speed.tps) : speed.tps.toFixed(1)}`,
    label: speed.basis === 'decode' ? 'Output TPS' : 'Request TPS',
    title: speed.basis === 'decode'
      ? 'Output tokens ÷ the time from the first token to the last. The wait for the first token is not counted, nor the time tools take.'
      : 'Output tokens ÷ the whole request: there was no first token to measure from.',
    recent: requests.slice(-14).filter(same).map(speedOf).filter(s => s?.basis === speed.basis).map(s => s.tps),
    behind: requests.length - 1 - index,
  };
}

/** A wait as it is read: milliseconds, or seconds. */
export const waitLabel = ms => ms < 1000 ? `${Math.round(ms)}ms` : `${(ms / 1000).toFixed(ms < 10000 ? 2 : 1)}s`;

export function share(part, whole) {
  if (!whole || !Number.isFinite(part) || part < 0 || part > whole) return '—';
  if (part === 0 || part === whole) return part ? '100%' : '0%';
  const percent = (100 * part / whole).toFixed(2);
  if (percent === '100.00') return '>99.99%';
  if (percent === '0.00') return '<0.01%';
  return `${Number(percent)}%`;
}
