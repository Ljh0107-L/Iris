import test from 'node:test';
import assert from 'node:assert/strict';

import { cacheDetails, dayKey, niceCeiling, recentDays, summarize } from '../../app/renderer/src/settings/usage.js';
import { formatTokens } from '../../app/renderer/src/conversation/transcript.js';

test('usage labels promote rounded millions to billions, including half ticks', () => {
  assert.deepEqual([64_800_000, 999_900_000, 999_999_999, 1e9, 12.5e9, 25e9, 54_159_200_000].map(formatTokens),
    ['64.8M', '999.9M', '1B', '1B', '12.5B', '25B', '54.16B']);
});

const hour = (at, model, input, output, requests = 1, cached = 0) => ({ at: at.getTime(), protocol: 'anthropic', model, input, cached, output, requests });

test('hours add up into local days and models', () => {
  const now = new Date(2026, 10, 29, 12);
  const late = new Date(2026, 10, 28, 23);
  const early = new Date(2026, 10, 29, 0);
  const result = summarize([hour(late, 'a', 100, 10, 1, 40), hour(early, 'a', 200, 20, 2), hour(early, 'b', 5000, 1)], now);
  assert.deepEqual(result.totals, { input: 5300, cached: 40, cacheInput: 5300, output: 31, tokens: 5331, requests: 4 });
  assert.equal(result.days[dayKey(late)], 110);
  assert.equal(result.today.tokens, 220 + 5001);
  const recent = recentDays(result.byDay, 3, now);
  assert.deepEqual(recent.map(d => [d.key, d.tokens]), [[dayKey(new Date(2026, 10, 27)), 0], [dayKey(late), 110], [dayKey(now), 5221]]);
  assert.deepEqual(result.models.map(m => [m.model, m.tokens, m.requests]), [['b', 5001, 1], ['a', 330, 3]]);
});

test('nothing used yet', () => {
  assert.deepEqual(summarize([]).totals, { input: 0, cached: 0, cacheInput: 0, output: 0, tokens: 0, requests: 0 });
});

test('cache details distinguish missing counters from explicit zeroes', () => {
  const base = hour(new Date(), 'a', 10, 1);
  const details = h => cacheDetails(summarize([h]).models[0]);
  assert.equal(details({ ...base, cache_read_input: 0 }), 'Cache details unavailable');
  assert.equal(details({ ...base, cached: 7 }), 'Cache: 7 read · — written · — uncached · 3 unknown');
  assert.equal(details({ ...base, cache_write: 0, uncached: 10 }), 'Cache: 0 read · 0 written · 10 uncached');
});

test('cache rates exclude unreported reads and model details only count reported misses', () => {
  const base = hour(new Date(), 'a', 100, 1, 3, 30);
  const { totals, models } = summarize([
    { ...base, cache_read_input: 50, cache_write: 10, uncached: 10, cache_misses: { other: 1, prefix_mismatch: 1 } },
    { ...base, cache_write: 20, uncached: 50, cache_misses: { prefix_mismatch: 2 } },
    { ...base, cached: undefined },
  ]);
  assert.equal(share(totals.cached, totals.cacheInput), '40%');
  assert.equal(cacheDetails(models[0]), 'Cache: 60 read · 30 written · 60 uncached · 150 unknown\nReported misses: prefix mismatch ×3 · other ×1');
});

test('a chart ends on a round number', () => {
  assert.deepEqual([0, 1, 7, 1800, 2400, 2_600_000].map(niceCeiling), [1, 1, 10, 2000, 2500, 5_000_000]);
});

import { share } from '../../app/renderer/src/panels/metrics.js';

test('cache percentages distinguish near-complete and complete hits', () => {
  assert.equal(share(643903, 646689), '99.57%');
  assert.equal(share(999999, 1000000), '>99.99%');
  assert.equal(share(2560, 5306), '48.25%');
  assert.equal(share(100, 100), '100%');
  assert.equal(share(0, 100), '0%');
  assert.equal(share(0, 0), '—');
});

import { calendarWeeks } from '../../app/renderer/src/settings/usage.js';

test('the calendar ends on Saturday and excludes future days from its scale', () => {
  const { cells, max } = calendarWeeks({
    '2026-12-31': { tokens: 7 }, '2027-01-02': { tokens: 50 },
  }, 53, new Date(2026, 11, 31, 12));
  assert.equal(cells.length, 53 * 7);
  assert.equal(cells[0].date.getDay(), 0);
  assert.deepEqual(cells.slice(-3).map(c => [c.key, c.future]), [
    ['2026-12-31', false], ['2027-01-01', true], ['2027-01-02', true],
  ]);
  assert.equal(max, 7);
});
