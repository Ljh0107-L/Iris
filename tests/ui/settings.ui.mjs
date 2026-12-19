// Usage, the appearance, and what goes wrong being said in the app.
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
  await page.locator('.session-row').first().click({ button: 'right' });
  await page.locator('.popover .menu-item', { hasText: 'Remove' }).click();
  await page.getByRole('dialog').getByRole('button', { name: 'Remove' }).click();
  await page.locator('.session-row').waitFor({ state: 'detached' });

  settings = await settingsPage(page, 'Usage');
  // 1500 + 2500 in, 40 out each.
  await settings.getByRole('group', { name: 'Total tokens' }).getByText('4.1K').waitFor();
  await settings.getByRole('group', { name: 'Requests' }).getByText('2', { exact: true }).waitFor();
  await settings.getByRole('group', { name: 'Cache hit' }).getByText('0%').waitFor();
  await settings.getByRole('region', { name: 'Models' }).locator('li', { hasText: 'fake-model' }).waitFor();
  assert.equal(await settings.locator('.usage-protocol').textContent(), 'Anthropic');
  const today = await page.evaluate(() => { const d = new Date(); return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')}`; });
  await settings.locator(`.heat-cell[data-day="${today}"]`).hover();
  assert.equal(await settings.locator('.heatmap').evaluate(el => {
    const fill = selector => getComputedStyle(el.querySelector(selector)).backgroundColor;
    return fill('.l4') !== fill('.l0');
  }), true);
  await settings.getByRole('tooltip').getByText('4.1K tokens').waitFor();
  await settings.getByRole('region', { name: 'Last 30 days' }).locator(`.daily-column[data-day="${today}"]`).hover();
  await settings.getByRole('region', { name: 'Last 30 days' }).getByRole('tooltip').getByText('2 requests', { exact: false }).waitFor();
  await settings.getByRole('heading', { name: 'Usage' }).hover();
  await shots(page, 'stage6-usage');
  w.check();
});

test('usage keeps billion-scale ticks, tooltips and model columns aligned', async t => {
  const w = await world({ setup({ home }) {
    const usage = [21e9, 13e9, 9e9, 6e9, 5e9, 159_200_000].map((input, i) => {
      const day = new Date();
      day.setDate(day.getDate() - i);
      return JSON.stringify({ at: day.getTime(), input, cached: input / 2, output: 0,
        model: i === 5 ? 'small' : 'example-long-model-identifier-2026-12-preview',
        protocol: i === 5 ? 'openai-chat' : 'openai-responses' });
    });
    writeFileSync(join(home, 'usage.jsonl'), usage.join('\n') + '\n');
  } });
  t.after(() => w.close());
  const page = await w.launch();
  const settings = await settingsPage(page, 'Usage');
  await settings.getByText('54.16B', { exact: true }).waitFor();
  assert.deepEqual(await settings.locator('.daily-scale span').allTextContents(), ['25B', '12.5B', '0']);
  assert.deepEqual(await settings.locator('.usage-model-tokens').allTextContents(), ['54B', '159.2M']);
  assert.deepEqual(await settings.locator('.usage-protocol').allTextContents(), ['OpenAI Responses', 'OpenAI Chat Completions']);
  await settings.locator('.daily-column').last().hover();
  await settings.getByRole('tooltip').getByText('21B tokens').waitFor();
  await settings.getByRole('heading', { name: 'Usage' }).hover();
  await shots(page, 'stage6-usage-billions');
  for (const width of [1360, 800]) {
    await w.app.evaluate(({ BrowserWindow }, width) => BrowserWindow.getAllWindows()[0].setSize(width, 860), width);
    const ends = await settings.locator('.usage-model-tokens').evaluateAll(nodes => nodes.map(n => n.getBoundingClientRect().right));
    assert.equal(ends[0], ends[1]);
    assert.ok(await settings.locator('.settings-content').evaluate(el => el.scrollWidth === el.clientWidth));
  }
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
