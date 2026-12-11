import test from 'node:test';
import assert from 'node:assert/strict';

import { dayKey, niceCeiling, recentDays, summarize } from '../app/renderer/src/usage.js';

const hour = (at, model, input, output, requests = 1, cached = 0) => ({ at: at.getTime(), protocol: 'anthropic', model, input, cached, output, requests });

test('hours add up into local days and models, hosts included', () => {
  const now = new Date(2026, 10, 29, 12);
  const late = new Date(2026, 10, 28, 23);
  const early = new Date(2026, 10, 29, 0);
  const result = summarize([hour(late, 'a', 100, 10, 1, 40), hour(early, 'a', 200, 20, 2), { ...hour(early, 'b', 5000, 1), host: 'box' }], now);
  assert.deepEqual(result.totals, { input: 5300, cached: 40, output: 31, tokens: 5331, requests: 4 });
  assert.equal(result.days[dayKey(late)], 110);
  assert.equal(result.today.tokens, 220 + 5001);
  const recent = recentDays(result.byDay, 3, now);
  assert.deepEqual(recent.map(d => [d.key, d.tokens]), [[dayKey(new Date(2026, 10, 27)), 0], [dayKey(late), 110], [dayKey(now), 5221]]);
  assert.deepEqual(result.models.map(m => [m.model, m.tokens, m.requests]), [['b', 5001, 1], ['a', 330, 3]]);
});

test('nothing used yet', () => {
  assert.deepEqual(summarize([]).totals, { input: 0, cached: 0, output: 0, tokens: 0, requests: 0 });
});

test('a chart ends on a round number', () => {
  assert.deepEqual([0, 1, 7, 1800, 2400, 2_600_000].map(niceCeiling), [1, 1, 10, 2000, 2500, 5_000_000]);
});

import { share } from '../app/renderer/src/metrics.js';

test('cache percentages distinguish near-complete and complete hits', () => {
  assert.equal(share(643903, 646689), '99.57%');
  assert.equal(share(999999, 1000000), '>99.99%');
  assert.equal(share(2560, 5306), '48.25%');
  assert.equal(share(100, 100), '100%');
  assert.equal(share(0, 100), '0%');
  assert.equal(share(0, 0), '—');
});
