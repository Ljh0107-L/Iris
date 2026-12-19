import test from 'node:test';
import assert from 'node:assert/strict';

import { blockSearchText, displayBlocks, parseCronEvent } from '../../app/renderer/src/conversation/transcript.js';

const FIRE = `<cron_event id="cron-abc" name="Status report" schedule="0 */4 * * *" fired_at="2026-12-03 20:00">
[Scheduled wake-up] You created this schedule with the cron tools.
<task>
Call the notify CLI and send the summary.
</task>
</cron_event>`;

test('parseCronEvent extracts attributes and the task body', () => {
  const cron = parseCronEvent(FIRE);
  assert.equal(cron.id, 'cron-abc');
  assert.equal(cron.name, 'Status report');
  assert.equal(cron.schedule, '0 */4 * * *');
  assert.equal(cron.firedAt, '2026-12-03 20:00');
  assert.equal(cron.task, 'Call the notify CLI and send the summary.');
  assert.equal(parseCronEvent('just a normal message'), null);
});

test('a cron fire becomes a cron_fire block that search can find', () => {
  const blocks = displayBlocks({
    entries: [{ id: 7, at: 1000, entry: { role: 'user', kind: 'input', text: FIRE } }],
    tools: {},
    notes: [],
    running: false,
  });
  assert.equal(blocks.length, 1);
  assert.equal(blocks[0].kind, 'cron_fire');
  assert.equal(blocks[0].cron.name, 'Status report');
  assert.match(blockSearchText(blocks[0]), /notify CLI/);
});
