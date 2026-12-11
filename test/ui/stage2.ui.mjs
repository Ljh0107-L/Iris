// Stage 2: everyday conversations through the packaged app.
import test from 'node:test';
import assert from 'node:assert/strict';
import { existsSync, readFileSync, readdirSync } from 'node:fs';
import { join } from 'node:path';

import { call, text } from './fake-provider.mjs';
import { composer, seen, send, settled, shots, transcript, world } from './harness.mjs';

const row = (page, title) => page.locator('.session-row', { hasText: title });
const rowMenu = async (page, title, item) => {
  await row(page, title).first().click({ button: 'right' });
  await page.locator('.popover').getByText(item, { exact: true }).click();
};
const main = (w, expression) => w.app.evaluate(expression);

test('rename, fork, edit, archive and delete', async t => {
  const w = await world();
  t.after(() => w.close());
  const page = await w.launch();
  const { provider, home } = w;
  provider.push([text('The capital is Canberra.')]);
  await send(page, 'What is the capital of Australia?');
  await seen(page, 'Canberra');
  await settled(page);
  provider.push([text('About 460 thousand people.')]);
  await send(page, 'How many live there?');
  await seen(page, '460 thousand');
  await settled(page);
  // No folder: a workspace under the data directory.
  assert.equal(readdirSync(join(home, 'workspaces')).length, 1);

  await rowMenu(page, 'What is the capital', 'Rename');
  await page.locator('.rename-input').fill('Australia facts');
  await page.locator('.rename-input').press('Enter');
  await row(page, 'Australia facts').waitFor();
  await page.locator('.title-button', { hasText: 'Australia facts' }).waitFor();

  // Edit the second message: what followed it is replaced.
  const second = transcript(page).locator('.user-row', { hasText: 'How many live there?' });
  await second.hover();
  await second.getByLabel('Edit message').click();
  const editor = transcript(page).locator('textarea[aria-label="Message"]');
  await editor.fill('How old is the city?');
  provider.push([text('It was founded in 1913.')]);
  await editor.press('Enter');
  await seen(page, 'founded in 1913');
  await settled(page);
  assert.equal(await transcript(page).getByText('460 thousand').count(), 0);
  assert.ok(!JSON.stringify(provider.requests.at(-1).body).includes('460 thousand'));

  // Fork: a copy that goes its own way.
  await rowMenu(page, 'Australia facts', 'Fork');
  await page.locator('.title-button', { hasText: 'Australia facts (fork)' }).waitFor();
  await seen(page, 'founded in 1913');
  provider.push([text('Only in the fork.')]);
  await send(page, 'continue in the fork');
  await seen(page, 'Only in the fork.');
  await settled(page);
  await row(page, 'Australia facts').filter({ hasNotText: '(fork)' }).first().click();
  await seen(page, 'founded in 1913');
  assert.equal(await transcript(page).getByText('Only in the fork.').count(), 0);

  // Sidebar nav holds New, Map, and Share (Search, Projects, and Requests are gone).
  assert.deepEqual(
    await page.locator('.sidebar-nav .nav-item').evaluateAll(list => list.map(el => el.getAttribute('aria-label'))),
    ['New', 'Map', 'Share'],
  );
  assert.deepEqual(await page.locator('.sidebar-top button').evaluateAll(list => list.map(el => el.getAttribute('aria-label'))), ['Hide sidebar']);
  await page.keyboard.press('Meta+k');
  assert.equal(await page.getByRole('dialog').count(), 0);

  // Archive moves it to a folded group at the end of the list, where it can be opened and brought back.
  await rowMenu(page, 'Australia facts (fork)', 'Archive');
  await page.waitForFunction(() => ![...document.querySelectorAll('.session-row')].some(el => el.textContent.includes('(fork)')));
  await page.locator('.group-head', { hasText: 'Archived' }).click();
  await row(page, '(fork)').waitFor();
  await shots(page, 'stage2-archived');
  await rowMenu(page, '(fork)', 'Unarchive');
  await page.locator('.group-head', { hasText: 'Archived' }).waitFor({ state: 'detached' });
  await rowMenu(page, '(fork)', 'Delete');
  await page.locator('.modal').getByRole('button', { name: 'Delete' }).click();
  await page.waitForFunction(() => document.querySelectorAll('.session-row').length === 1);
  await rowMenu(page, 'Australia facts', 'Delete');
  await shots(page, 'stage2-delete-confirm');
  await page.locator('.modal').getByRole('button', { name: 'Delete' }).click();
  await page.waitForFunction(() => document.querySelectorAll('.session-row').length === 0);
  await page.getByText('What can we build today?').waitFor();
  w.check();
});

test('model services, the Keychain, switching models, context and compaction', async t => {
  const w = await world({ config: () => '' });
  t.after(() => w.close());
  const page = await w.launch();
  const { provider, home } = w;
  await page.getByRole('button', { name: 'add a model', exact: true }).waitFor();
  assert.ok(await composer(page).isDisabled());
  await shots(page, 'stage2-no-model');
  await page.getByRole('button', { name: 'add a model', exact: true }).click();
  const settings = page.getByRole('dialog', { name: 'Settings' });
  assert.deepEqual((await settings.locator('.settings-sidebar .nav-item').allInnerTexts()).map(x => x.trim()), ['Models', 'SSH hosts', 'Usage']);
  await settings.getByRole('button', { name: 'Add model service' }).click();
  const form = page.getByRole('form', { name: 'Add a model service' });
  await form.getByRole('textbox', { name: 'Name', exact: true }).fill('local');
  await form.getByLabel('API protocol').selectOption({ label: 'Anthropic Messages compatible' });
  // A pasted request address works as well as the base.
  await form.getByLabel('Base URL').fill(`${provider.url}/v1/messages`);
  const secret = 'sk-ui-test-key-never-written-0001';
  await form.getByLabel('API key').fill(secret);
  await form.getByRole('button', { name: 'Fetch available models' }).click();
  const picker = page.getByRole('dialog', { name: 'Choose models' });
  await picker.getByLabel('Search models').fill('large');
  await picker.getByText('fake-large').click();
  await picker.getByLabel('Search models').fill('');
  await picker.getByText('fake-model').click();
  await shots(page, 'stage2-choose-models');
  await picker.getByRole('button', { name: 'Done' }).click();
  assert.equal(await form.locator('.model-entry').count(), 2);
  // Each model has settings of its own: what it offers in the menu under the message box.
  const large = form.locator('.model-entry').nth(0);
  await large.getByRole('button', { name: 'Parameters' }).click();
  const on = name => large.getByRole('switch', { name, exact: true }).getAttribute('aria-checked');
  assert.deepEqual([await on('Images'), await on('Fast'), await on('Ultrafast')], ['true', 'false', 'false']);
  assert.equal(await large.getByRole('switch', { name: 'Reasoning' }).count(), 0);
  await large.getByRole('switch', { name: 'Fast', exact: true }).click();
  // Kept for this Mac: a conversation here goes on using it.
  assert.equal(await on('Local only'), 'false');
  await large.getByRole('switch', { name: 'Local only', exact: true }).click();
  // Every effort level is offered until it is taken away.
  const levels = large.getByRole('group', { name: 'Effort levels' }).getByRole('button');
  assert.deepEqual(await levels.allTextContents(), ['Low', 'Medium', 'High', 'Extra', 'Max']);
  assert.deepEqual(await levels.evaluateAll(all => all.map(b => b.getAttribute('aria-pressed'))), Array(5).fill('true'));
  await levels.filter({ hasText: 'Low' }).click();
  await shots(page, 'stage2-settings-editing');
  await form.getByRole('button', { name: 'Add service' }).click();
  const added = settings.getByRole('listitem', { name: 'local' });
  await added.locator('.row-identity[title*="fake-large"][title*="fake-model"]').waitFor();
  await shots(page, 'stage2-settings');
  const config = readFileSync(join(home, 'config.toml'), 'utf8');
  assert.ok(config.includes('[[providers.local.models]]') && !config.includes(secret));
  assert.ok(config.includes('local_only = true'), config);
  assert.ok(existsSync(join(w.temp, 'test.keychain')));
  // Editing shows what was saved, and a second model typed by hand is kept.
  await added.getByRole('button', { name: 'Edit' }).click();
  const editing = page.getByRole('form', { name: 'Edit local' });
  assert.equal(await editing.getByLabel('Base URL').inputValue(), `${provider.url}/v1`);
  await editing.getByRole('button', { name: 'Add model' }).click();
  await editing.getByLabel('Model ID').last().fill('typed-model');
  await editing.getByRole('button', { name: 'Save' }).click();
  await added.locator('.row-identity[title*="typed-model"]').waitFor();
  await page.keyboard.press('Escape');
  // fake-large sorts first and is the default; start with the other one.
  await page.getByRole('button', { name: 'Model', exact: true }).click();
  await page.locator('.model-menu').getByText('fake-model').click();

  provider.push([text('Hello from the first model.')], { inputTokens: 90000 });
  await send(page, 'hi');
  await seen(page, 'Hello from the first model.');
  await settled(page);
  assert.equal(provider.requests.at(-1).headers['x-api-key'], secret);
  await page.locator('.context-pill', { hasText: '45%' }).waitFor();

  await page.getByRole('button', { name: 'Model', exact: true }).click();
  await page.locator('.model-menu').getByText('fake-large').click();
  await page.locator('.model-trigger', { hasText: 'fake-large' }).waitFor();
  // The composer bar has only the Model trigger (no Ultracode switch).
  const bar = page.locator('.composer-bar');
  assert.equal(await bar.getByRole('switch', { name: 'Ultracode' }).count(), 0);
  assert.equal(await bar.getByRole('button', { name: 'Model', exact: true }).count(), 1);
  await page.getByRole('button', { name: 'Model', exact: true }).click();
  await page.locator('.model-menu').getByRole('button', { name: /^Effort/ }).click();
  const effort = page.locator('.effort-menu');
  assert.equal(await effort.getByRole('switch').count(), 0);
  assert.deepEqual(await effort.locator('.menu-item .menu-label').allTextContents(), ['Medium', 'High', 'Extra', 'Max']);
  // It opens to the right of the menu, its foot level with the row it came from.
  // Both menus animate on entry. Compare their final coordinates, not a
  // transformed parent row against an already settled submenu.
  await effort.evaluate(el => Promise.all([...el.ownerDocument.querySelectorAll('.popover')]
    .flatMap(menu => menu.getAnimations().map(animation => animation.finished))));
  const menuBox = await page.locator('.popover', { has: page.locator('.model-menu') }).boundingBox();
  const settledBox = await page.locator('.popover.effort-menu').boundingBox();
  const rowBox = await page.locator('.model-menu').getByRole('button', { name: /^Effort/ }).boundingBox();
  assert.ok(settledBox.x >= menuBox.x + menuBox.width - 6, `the list opened over or left of the menu: ${settledBox.x} and ${menuBox.x + menuBox.width}`);
  assert.ok(Math.abs(settledBox.y + settledBox.height - (rowBox.y + rowBox.height + 6)) <= 2, `the list is not level with its row: ${JSON.stringify({ settledBox, rowBox, menuBox, window: await page.evaluate(() => [innerWidth, innerHeight]) })}`);
  await shots(page, 'stage2-model-menu');
  await effort.getByText('Extra', { exact: true }).click();
  // Picking a level applies it and closes the whole menu (the submenu goes with it).
  await page.locator('.model-menu').waitFor({ state: 'detached' });
  await page.locator('.model-trigger .bar-effort', { hasText: 'Extra' }).waitFor();
  // Speed is chosen from the same menu, and closes it too.
  await page.getByRole('button', { name: 'Model', exact: true }).click();
  await page.locator('.model-menu').getByRole('button', { name: /^Speed/ }).click();
  const speed = page.locator('.popover.submenu', { hasText: 'Standard' });
  assert.deepEqual(await speed.locator('.menu-label').allTextContents(), ['Standard', 'Fast']);
  await speed.getByText('Fast', { exact: true }).click();
  await page.locator('.model-menu').waitFor({ state: 'detached' });
  await page.locator('.model-trigger .bar-effort', { hasText: 'Extra · Fast' }).waitFor();
  provider.push([text('Now the second model.')]);
  await send(page, 'and now?');
  await seen(page, 'Now the second model.');
  await settled(page);
  const request = provider.requests.at(-1).body;
  assert.equal(request.model, 'fake-large');
  assert.equal(request.output_config.effort, 'xhigh');
  assert.equal(request.speed, 'fast');

  // The context button's popover holds all it shows inside itself.
  await page.locator('.context-pill').click();
  const popover = page.locator('.popover', { has: page.locator('.telemetry-popover') });
  await popover.getByText('tok/s').waitFor();
  const outside = await popover.evaluate(el => {
    const frame = el.getBoundingClientRect();
    return [...el.querySelectorAll('*')].filter(child => {
      const box = child.getBoundingClientRect();
      return box.width && (box.right > frame.right + 0.5 || box.left < frame.left - 0.5);
    }).map(child => child.className);
  });
  assert.deepEqual(outside, []);
  await shots(page, 'stage2-context-popover');
  await page.keyboard.press('Escape');

  // The details panel: where it runs, the context and the speed.
  await page.getByLabel('Conversation details').click();
  const panel = page.getByRole('complementary', { name: 'Conversation details' });
  await panel.getByRole('region', { name: 'TPS' }).getByText('tok/s').waitFor();
  const stats = panel.getByRole('region', { name: 'TPS' }).locator('.tps-stats > div');
  assert.deepEqual(await stats.locator('dt').allTextContents(), ['TTFT', 'Cache hit', 'Total tokens']);
  const values = await stats.locator('dd').allTextContents();
  assert.match(values[0], /^[\d.]+m?s$/);
  assert.match(values[1], /^\d+%$/);
  assert.match(values[2], /^[\d.]+K?$/);
  // One to a line, label on the left and figure on the right.
  const lines = await stats.evaluateAll(all => all.map(row => [row.getBoundingClientRect().top, row.querySelector('dt').getBoundingClientRect().height, row.getBoundingClientRect().width]));
  assert.ok(lines[0][0] < lines[1][0] && lines[1][0] < lines[2][0] && lines.every(([, height, width]) => height < 26 && width > 200), JSON.stringify(lines));
  await panel.getByRole('meter', { name: 'Context window used' }).waitFor();
  assert.deepEqual(await panel.getByRole('region').evaluateAll(list => list.map(el => el.getAttribute('aria-label'))), ['Context', 'TPS']);

  provider.push([text('SUMMARY: said hello twice.')], { pauseAt: 'text' });
  await send(page, '/compact');
  await provider.waitForPause(1);
  await page.getByText('Compacting conversation').waitFor();
  provider.release();
  await transcript(page).getByText('Conversation compacted').waitFor();
  await settled(page);
  await transcript(page).getByText('Conversation compacted').click();
  await seen(page, 'SUMMARY: said hello twice.');
  await shots(page, 'stage2-compacted-details');

  // The update download progress card sits level with the message input row.
  await w.app.evaluate(({ BrowserWindow }) => {
    BrowserWindow.getAllWindows()[0].webContents.send('iris:event', {
      channel: 'update',
      payload: { state: 'downloading', version: '1.1.3', progress: 0.42 },
    });
  });
  const progress = page.locator('.update-progress');
  await progress.waitFor();
  assert.match(await progress.textContent(), /Downloading Iris 1\.1\.3/);
  assert.match(await progress.textContent(), /42%/);
  await page.waitForTimeout(200);
  const progBox = await progress.boundingBox();
  const inputBox = await page.locator('.composer-box').boundingBox();
  assert.ok(
    Math.abs((progBox.y + progBox.height) - (inputBox.y + inputBox.height)) <= 3,
    `update progress bottom is not level with composer-box: ${JSON.stringify({ progBox, inputBox })}`,
  );
  await shots(page, 'stage2-update-progress');
  await w.app.evaluate(({ BrowserWindow }) => {
    BrowserWindow.getAllWindows()[0].webContents.send('iris:event', {
      channel: 'update',
      payload: { state: 'idle' },
    });
  });
  await progress.waitFor({ state: 'detached' });

  // A rejected key says what to do about it.
  provider.pushStatus(401, '{"error":{"type":"authentication_error","message":"invalid x-api-key"}}');
  await send(page, 'one more');
  await transcript(page).getByText('The provider rejected the API key').waitFor();
  await settled(page);
  await shots(page, 'stage2-error');
  await transcript(page).getByRole('button', { name: 'Open Settings' }).click();
  await page.getByRole('dialog', { name: 'Settings' }).waitFor();
  w.errors.splice(0);
  assert.deepEqual(provider.violations, []);
});

test('notifications, and quitting with work under way', async t => {
  const w = await world();
  t.after(() => w.close());
  let page = await w.launch();
  const { provider, project } = w;
  await page.getByRole('button', { name: 'Folder' }).click();
  await page.getByText('Open folder…').click();
  // The test window never has the focus: a finished reply is announced.
  await w.app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows()[0].blur());
  provider.push([text('Finished while you were away.')]);
  await send(page, 'tell me when done');
  await seen(page, 'Finished while you were away.');
  await settled(page);
  await page.waitForTimeout(300);
  const notified = await main(w, () => globalThis.irisTest.notifications);
  assert.equal(notified.length, 1);
  assert.equal(notified[0].title, 'tell me when done');

  provider.push([call('exec_command', { command: 'echo $$ > pid; sleep 60' })]);
  await send(page, 'run something long');
  for (let i = 0; i < 400 && !existsSync(join(project, 'pid')); i++) await page.waitForTimeout(25);
  await page.waitForTimeout(300);
  const pid = Number(readFileSync(join(project, 'pid'), 'utf8'));

  // Cancel at the one question: everything keeps running.
  await main(w, () => { globalThis.irisTest.quitAnswer = 'cancel'; });
  await main(w, ({ app }) => { setTimeout(() => app.quit(), 10); });
  await page.waitForTimeout(1200);
  const questions = await main(w, () => globalThis.irisTest.quitQuestions);
  assert.equal(questions.length, 1);
  assert.match(questions[0], /a conversation is still working/);
  assert.match(questions[0], /command is still running/);
  assert.doesNotThrow(() => process.kill(pid, 0));
  await page.locator('.send-button.stop').waitFor();

  // Quit anyway: at once, and nothing local stays.
  await main(w, () => { globalThis.irisTest.quitAnswer = 'quit'; });
  const began = Date.now();
  await w.quit();
  assert.ok(Date.now() - began < 6000, 'quitting was slow');
  await new Promise(resolve => setTimeout(resolve, 800));
  assert.throws(() => process.kill(pid, 0), 'the command outlived the app');
  assert.ok(!existsSync(join(w.home, 'run/irisd.sock')), 'irisd is still there');

  // The conversation is there after a restart, closed properly.
  page = await w.launch();
  await page.locator('.session-row-main', { hasText: 'tell me when done' }).click();
  await seen(page, 'run something long');
  assert.equal(await transcript(page).locator('.shimmer').count(), 0);
  provider.push([text('Back again.')]);
  await send(page, 'are you back?');
  await seen(page, 'Back again.');
  await settled(page);
  // With nothing running, quitting asks nothing.
  await main(w, () => { globalThis.irisTest.quitQuestions.length = 0; globalThis.irisTest.quitAnswer = 'cancel'; });
  await w.quit();
  assert.deepEqual(provider.violations, []);
  w.errors.splice(0);
});
