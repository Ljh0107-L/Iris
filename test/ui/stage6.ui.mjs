// Stage 6: usage, the appearance, and what goes wrong being said in the app.
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

import { text } from './fake-provider.mjs';
import { composer, seen, send, setTheme, settled, shots, transcript, world } from './harness.mjs';

const settingsPage = async (page, name) => {
  await page.getByRole('button', { name: 'Settings' }).click();
  const settings = page.getByRole('dialog', { name: 'Settings' });
  await settings.getByRole('button', { name, exact: true }).click();
  return settings;
};

test('usage adds up what the replies reported and survives deleting the conversation', async t => {
  const w = await world();
  t.after(() => w.close());
  const page = await w.launch();
  const { provider } = w;
  let settings = await settingsPage(page, 'Usage');
  await settings.getByText('No usage yet.').waitFor();
  await shots(page, 'stage6-usage-empty');
  await settings.getByRole('button', { name: 'Back to app' }).click();

  provider.push([text('One.')], { inputTokens: 1500 });
  provider.push([text('Two.')], { inputTokens: 2500 });
  await send(page, 'count this');
  await seen(page, 'One.');
  await settled(page);
  await send(page, 'and this');
  await seen(page, 'Two.');
  await settled(page);
  await page.locator('.session-row').first().hover();
  await page.getByRole('button', { name: 'Conversation actions' }).first().click();
  await page.locator('.popover .menu-item', { hasText: 'Delete' }).click();
  await page.getByRole('dialog').getByRole('button', { name: 'Delete' }).click();
  await page.locator('.session-row').waitFor({ state: 'detached' });

  settings = await settingsPage(page, 'Usage');
  // 1500 + 2500 in, 40 out each.
  await settings.getByRole('group', { name: 'Total tokens' }).getByText('4.1K').waitFor();
  await settings.getByRole('group', { name: 'Requests' }).getByText('2', { exact: true }).waitFor();
  await settings.getByRole('group', { name: 'Cache hit' }).getByText('0%').waitFor();
  await settings.getByRole('region', { name: 'Models' }).locator('li', { hasText: 'fake-model' }).waitFor();
  const today = await page.evaluate(() => { const d = new Date(); return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')}`; });
  await settings.locator(`.heat-cell[data-day="${today}"]`).hover();
  await settings.getByRole('tooltip').getByText('4.1K tokens').waitFor();
  await settings.getByRole('region', { name: 'Last 30 days' }).locator(`.daily-column[data-day="${today}"]`).hover();
  await settings.getByRole('region', { name: 'Last 30 days' }).getByRole('tooltip').getByText('2 requests', { exact: false }).waitFor();
  await shots(page, 'stage6-usage');
  w.check();
});

test('the appearance is switched at the foot of the sidebar and kept', async t => {
  const w = await world();
  t.after(() => w.close());
  const page = await w.launch();
  await setTheme(page, 'light');
  await w.quit();
  const again = await w.launch();
  assert.equal(await again.evaluate(() => document.documentElement.dataset.theme), 'light');
  await setTheme(again, 'dark');
  w.check();
});

test('a broken settings file, a missing folder and a refused key are explained in the app', async t => {
  const w = await world();
  t.after(() => w.close());
  const page = await w.launch();
  const { provider } = w;
  const config = join(w.home, 'config.toml');
  const good = readFileSync(config, 'utf8');
  writeFileSync(config, `${good}\n[providers.broken\n`);
  await page.reload();
  await page.waitForSelector('.app:not(.loading)');
  const notice = page.getByRole('alert').filter({ hasText: 'cannot read its settings file' });
  await notice.waitFor();
  assert.ok(await composer(page).isDisabled());
  assert.equal(await page.getByText('Add a model to start').count(), 0);
  await shots(page, 'stage6-config-error');
  writeFileSync(config, good);
  await notice.getByRole('button', { name: 'Read it again' }).click();
  await notice.waitFor({ state: 'detached' });

  // A key the service refuses: what happened, and the way to fix it.
  provider.pushStatus(401, JSON.stringify({ type: 'error', error: { type: 'authentication_error', message: 'invalid x-api-key' } }), { 'content-type': 'application/json' });
  await send(page, 'hello');
  await transcript(page).getByText('The provider rejected the API key (401)').waitFor();
  await settled(page);
  await shots(page, 'stage6-key-error');
  await transcript(page).getByRole('button', { name: 'Open Settings' }).click();
  await page.getByRole('dialog', { name: 'Settings' }).getByRole('listitem', { name: 'fake' }).waitFor();
  await page.getByRole('button', { name: 'Back to app' }).click();

  // The No Folder workspace is removed behind the app's back.
  const info = await page.evaluate(() => window.iris.invoke('sessions.list'));
  rmSync(info[0].cwd, { recursive: true, force: true });
  await send(page, 'still there?');
  await page.locator('.toast.error', { hasText: 'is not there any more' }).waitFor();
  assert.equal(await composer(page).inputValue(), 'still there?', 'the message was lost');
  await shots(page, 'stage6-missing-folder');
  // The refused request is logged by the page as expected; nothing else is.
  assert.deepEqual(provider.violations, []);
  assert.deepEqual(w.errors, []);
});
