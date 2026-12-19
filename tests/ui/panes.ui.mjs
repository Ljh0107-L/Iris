// Files and terminals belong to a conversation; the details sidebar belongs to the window.
import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

import { text } from './fake-provider.mjs';
import { chooseProject, seen, send, settled, shots, world } from './harness.mjs';

const row = (page, title) => page.locator('.session-row', { hasText: title }).first();
const button = (page, name) => page.getByRole('button', { name, exact: true });

test('sidebar separates pinned projects, project folders and recent chats', async t => {
  const w = await world();
  t.after(() => w.close());
  const page = await w.launch({ width: 1280, height: 820 });
  const rail = page.locator('.sidebar');
  const section = name => rail.getByRole('region', { name, exact: true });
  assert.deepEqual(await rail.locator('.section-toggle').allTextContents(), ['Recents']);
  const folders = [
    ['Iris', 'Session tree layout', '上下文压缩与恢复'],
    ['GraphiteUI', 'Typography and spacing', '深色主题配色'],
    ['Workbench', 'Review the build scripts', 'Mac 客户端打包'],
    [null, 'Plan the next release', 'Compare model usage', '整理最近的设计反馈'],
  ];
  for (const [folder, ...titles] of folders) {
    const cwd = folder && join(w.project, folder);
    if (cwd) mkdirSync(cwd);
    await page.evaluate(async ({ cwd, titles }) => {
      for (const title of titles) {
        const { id } = await window.iris.invoke('sessions.create', { cwd });
        await window.iris.invoke('session.rename', { id, title });
      }
    }, { cwd, titles });
  }
  const project = button(rail, 'Iris');
  await section('Recents').getByText('Compare model usage').waitFor();
  await project.click({ button: 'right' });
  await button(page.locator('.popover'), 'Pin').click();
  await section('Pinned').getByText('Session tree layout').waitFor();
  await row(page, 'Plan the next release').click({ button: 'right' });
  await button(page.locator('.popover'), 'Pin').click();
  await page.reload();
  await section('Pinned').getByText('Plan the next release').waitFor();
  assert.equal(await rail.locator('.session-row').count(), 9);
  assert.equal(await section('Projects').locator('.group-head').count(), 2);
  assert.equal(await section('Recents').locator('.session-row').count(), 2);
  assert.equal((await rail.boundingBox()).width, 275);
  assert.equal((await project.boundingBox()).height, 30);
  assert.deepEqual(await rail.locator('.section-toggle').allTextContents(), ['Pinned', 'Projects', 'Recents']);
  const gaps = await rail.evaluate(el => {
    const [pinned, projects] = el.querySelectorAll('.sidebar-section');
    const [first, second] = projects.querySelectorAll('.session-group');
    const gap = (a, b) => b.getBoundingClientRect().top - a.getBoundingClientRect().bottom;
    return [gap(pinned, projects), gap(first, second), gap(first.firstElementChild, first.lastElementChild)];
  });
  assert.deepEqual(gaps, [16, 10, 2]);
  const child = row(page, 'Session tree layout');
  const label = child.locator('.session-title');
  const before = await label.boundingBox();
  assert.equal(before.x, (await project.locator('.group-name').boundingBox()).x);
  await child.hover();
  assert.deepEqual(await label.boundingBox(), before);
  assert.equal(await child.locator('.row-archive').evaluate(el => getComputedStyle(el).opacity), '1');
  await project.click();
  await section('Pinned').getByText('Session tree layout').waitFor({ state: 'detached' });
  await project.click();
  await page.mouse.move(740, 180);
  assert.equal(await child.locator('.row-archive').evaluate(el => getComputedStyle(el).opacity), '0');
  const box = page.locator('.composer-box');
  const frame = await box.boundingBox();
  assert.equal(await page.evaluate(() => innerHeight) - frame.y - frame.height, 16);
  const tray = await page.locator('.composer-tray-head').boundingBox();
  assert.ok(tray.x > frame.x && tray.y < frame.y && tray.y + tray.height >= frame.y);
  const controls = await box.locator('.composer-plus, .model-trigger, .send-button').evaluateAll(buttons =>
    buttons.map(el => {
      const { y, height } = el.getBoundingClientRect();
      return y + height / 2;
    }));
  assert.equal(controls.length, 3);
  assert.equal(new Set(controls).size, 1);
  await shots(page, 'sidebar-sections');
  await button(page, 'Choose Project').click();
  assert.equal(await page.getByText('No folder', { exact: true }).count(), 0);
  await button(page.locator('.popover'), 'GraphiteUI').click();
  await button(page.locator('.composer-tray-head'), 'GraphiteUI').click();
  await button(page.locator('.popover'), 'Clear selection').click();
  await button(page, 'Choose Project').waitFor();
  await project.click({ button: 'right' });
  await button(page.locator('.popover'), 'Unpin').click();
  await section('Projects').getByText('Session tree layout').waitFor();
  await child.click({ button: 'right' });
  await button(page.locator('.popover'), 'Rename').click();
  const rename = rail.locator('.rename-input');
  await rename.fill('Session tree layout — a long title that exceeds the visible width of the project');
  await rename.press('Enter');
  await label.filter({ hasText: 'a long title' }).waitFor();
  await page.mouse.move(740, 180);
  assert.ok(await label.evaluate(el => el.scrollWidth > el.clientWidth));
  const clipped = await label.boundingBox();
  await child.hover();
  assert.deepEqual(await label.boundingBox(), clipped);
  w.check();
});

/** Which panels are on screen, and which of their buttons are lit. */
const panels = async page => {
  const shown = [];
  for (const [name, selector] of [['files', '.file-pane'], ['details', '.right-panel'], ['terminal', '.terminal-panel']]) {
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

  mkdirSync(join(w.project, 'src'));
  writeFileSync(join(w.project, 'src', 'alpha.txt'), 'Alpha only');
  await chooseProject(page);
  provider.push([text('First answer.')]);
  await send(page, 'Alpha question');
  await seen(page, 'First answer.');
  await settled(page);
  assert.deepEqual(await panels(page), { shown: [], lit: [] });

  // In the first conversation: the files, as large as they go.
  await button(page, 'Files').click();
  await page.locator('.file-pane').waitFor();
  await button(page, 'src').click();
  await button(page, 'alpha.txt').click();
  await button(page, 'Toggle file tree').click();
  await button(page, 'Maximize files').click();
  await page.locator('.file-pane.maximized').waitFor();

  // A new conversation starts with everything closed.
  await button(page, 'New chat').click();
  await button(page, 'Choose Project').waitFor();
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
  await page.locator('.fp-tree-row.file', { hasText: 'alpha.txt' }).waitFor();
  assert.deepEqual(await panels(page), { shown: ['files'], lit: ['Files'] });
  await button(page, 'Maximize files').click();
  await shots(page, 'panes-first');
  await button(page, 'Close files').click();
  await page.locator('.right-panel').waitFor();
  assert.deepEqual(await panels(page), { shown: ['details'], lit: ['Conversation details'] });
  await button(page, 'Files').click();

  // The views that show no conversation have none of it, and take nothing away.
  await button(page, 'Map').click();
  await page.locator('.map-view').waitFor();
  assert.equal(await page.locator('.file-pane, .right-panel, .terminal-panel').count(), 0);
  await button(page, 'New chat').click();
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
  await button(page, 'Close files').click();
  assert.deepEqual(await panels(page), { shown: [], lit: [] });
  await button(page, 'Conversation details').click();
  await row(page, 'Beta question').click();
  await page.locator('.title-button', { hasText: 'Beta question' }).waitFor();
  assert.deepEqual(await panels(page), { shown: ['details'], lit: ['Conversation details'] });
  w.check();
});
