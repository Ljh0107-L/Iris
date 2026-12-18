// The panels of a conversation (files, details, side chat, terminal) belong to it: what is opened in one
// conversation stays closed in the others, and is open again on coming back.
import test from 'node:test';
import assert from 'node:assert/strict';

import { text } from './fake-provider.mjs';
import { seen, send, settled, shots, world } from './harness.mjs';

const row = (page, title) => page.locator('.session-row', { hasText: title }).first();
const button = (page, name) => page.getByRole('button', { name, exact: true });
/** Which panels are on screen, and which of their buttons are lit. */
const panels = async page => {
  const shown = [];
  for (const [name, selector] of [['files', '.file-pane'], ['details', '.right-panel'], ['side chat', '.side-pane'], ['terminal', '.terminal-panel']]) {
    if (await page.locator(selector).count()) shown.push(name);
  }
  const lit = [];
  for (const name of ['Terminal', 'Files', 'Conversation details']) {
    if (await button(page, name).getAttribute('aria-pressed') === 'true') lit.push(name);
  }
  return { shown, lit };
};

test('panels are remembered per conversation', async t => {
  const w = await world();
  t.after(() => w.close());
  const page = await w.launch();
  const { provider } = w;

  provider.push([text('First answer.')]);
  await send(page, 'Alpha question');
  await seen(page, 'First answer.');
  await settled(page);
  assert.deepEqual(await panels(page), { shown: [], lit: [] });

  // In the first conversation: the files, as large as they go.
  await button(page, 'Files').click();
  await page.locator('.file-pane').waitFor();
  await button(page, 'Maximize files').click();
  await page.locator('.file-pane.maximized').waitFor();

  // A new conversation starts with everything closed.
  await button(page, 'New').click();
  provider.push([text('Second answer.')]);
  await send(page, 'Beta question');
  await seen(page, 'Second answer.');
  await settled(page);
  assert.deepEqual(await panels(page), { shown: [], lit: [] });

  // In the second one: the terminal and the details.
  await button(page, 'Terminal').click();
  await page.locator('.terminal-panel').waitFor();
  await button(page, 'Conversation details').click();
  await page.locator('.right-panel').waitFor();
  assert.deepEqual(await panels(page), { shown: ['details', 'terminal'], lit: ['Terminal', 'Conversation details'] });
  await shots(page, 'panes-second');

  // Back in the first, its files are there as they were left, and nothing of the second.
  await row(page, 'Alpha question').click();
  await page.locator('.file-pane.maximized').waitFor();
  assert.deepEqual(await panels(page), { shown: ['files'], lit: ['Files'] });
  await button(page, 'Maximize files').click();
  await shots(page, 'panes-first');

  // The views that show no conversation have none of it, and take nothing away.
  await button(page, 'Map').click();
  await page.locator('.map-view').waitFor();
  assert.equal(await page.locator('.file-pane, .right-panel, .terminal-panel').count(), 0);
  await button(page, 'New').click();
  assert.equal(await page.locator('.file-pane, .right-panel, .terminal-panel').count(), 0);

  await row(page, 'Beta question').click();
  await page.locator('.right-panel').waitFor();
  assert.deepEqual(await panels(page), { shown: ['details', 'terminal'], lit: ['Terminal', 'Conversation details'] });
  // Closing here leaves the other conversation as it is.
  await button(page, 'Terminal').click();
  await button(page, 'Conversation details').click();
  assert.deepEqual(await panels(page), { shown: [], lit: [] });
  await row(page, 'Alpha question').click();
  await page.locator('.file-pane').waitFor();
  assert.deepEqual(await panels(page), { shown: ['files'], lit: ['Files'] });
  w.check();
});
