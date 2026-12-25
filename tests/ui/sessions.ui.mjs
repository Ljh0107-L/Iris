// Everyday conversations through the packaged app.
import test from 'node:test';
import assert from 'node:assert/strict';
import { existsSync, readFileSync, readdirSync } from 'node:fs';
import { join } from 'node:path';

import { call, text } from './fake-provider.mjs';
import { chooseProject, composer, seen, send, settled, shots, transcript, world } from './harness.mjs';

const row = (page, title) => page.locator('.session-row', { hasText: title });
const rowMenu = async (page, title, item) => {
  await row(page, title).first().click({ button: 'right' });
  await page.locator('.popover').getByText(item, { exact: true }).click();
};
const menuItems = page => page.locator('.popover .menu-item .menu-label').allTextContents();
/** Archive is a button of its own on the row, shown when the pointer is over it. */
const archive = async (page, title) => {
  await row(page, title).first().hover();
  await row(page, title).first().getByRole('button', { name: 'Archive' }).click();
};
const archivedChats = async page => {
  await page.getByRole('button', { name: 'Settings', exact: true }).click();
  const settings = page.getByRole('dialog', { name: 'Settings' });
  await settings.locator('.settings-sidebar .nav-item', { hasText: 'Archived chats' }).click();
  return settings;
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

  // Archive is the only trailing action. Other actions are on the title or a right click.
  const sessionRow = row(page, 'Australia facts');
  const titleWidth = await sessionRow.locator('.session-title').evaluate(el => el.clientWidth);
  await sessionRow.hover();
  assert.equal(await sessionRow.locator('.session-title').evaluate(el => el.clientWidth), titleWidth);
  const mainBox = await sessionRow.locator('.session-row-main').boundingBox();
  const archiveBox = await sessionRow.getByRole('button', { name: 'Archive' }).boundingBox();
  assert.ok(mainBox.x + mainBox.width <= archiveBox.x);
  assert.deepEqual(await sessionRow.locator('button:not(.session-row-main)').evaluateAll(buttons => buttons.map(b => b.ariaLabel)), ['Archive']);
  await page.locator('.title-button').click();
  assert.deepEqual(await menuItems(page), ['Rename', 'Fork', 'Remove']);
  await page.keyboard.press('Escape');
  await row(page, 'Australia facts').click({ button: 'right' });
  assert.deepEqual(await menuItems(page), ['Rename', 'Fork', 'Pin', 'Remove']);
  const menu = page.locator('.popover[data-context-menu]');
  await page.keyboard.press('ArrowUp');
  assert.equal(await menu.locator('button:focus').innerText(), 'Remove');
  await page.keyboard.press('ArrowDown');
  assert.equal(await menu.locator('button:focus').innerText(), 'Rename');
  assert.ok(await menu.locator('.menu-item').evaluateAll(items => items.every(el => getComputedStyle(el).cursor === 'default')));
  assert.ok(await menu.locator('.menu-label').evaluateAll(labels => labels.every(el => el.scrollWidth <= el.clientWidth)));
  await row(page, 'Australia facts').hover();
  await shots(page, 'stage2-row-menu');
  await menu.getByText('Pin', { exact: true }).click();
  const rail = name => page.locator('.sidebar').getByRole('region', { name });
  await rail('Pinned').getByText('Australia facts').waitFor();
  assert.equal(await rail('Recents').locator('.session-row').count(), 0);
  await rowMenu(page, 'Australia facts', 'Unpin');
  await rail('Recents').getByText('Australia facts').waitFor();

  // Fork: a copy that goes its own way, beside the original.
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

  assert.equal(await page.locator('.session-row').count(), 2);
  // New chat and Map are the only navigation actions above the conversations.
  assert.deepEqual(
    await page.locator('.sidebar-nav .nav-item').evaluateAll(list => list.map(el => el.getAttribute('aria-label'))),
    ['New chat', 'Map'],
  );
  assert.equal(await page.locator('.sidebar-toggle').getAttribute('aria-label'), 'Hide sidebar');
  await page.keyboard.press('Meta+k');
  assert.equal(await page.getByRole('dialog').count(), 0);

  // Archive takes it out of the sidebar. Settings has it, to bring back or to delete.
  let settings = await archivedChats(page);
  await settings.getByText('No archived chats').waitFor();
  await shots(page, 'stage2-archived-empty');
  await page.keyboard.press('Escape');
  await archive(page, 'Australia facts (fork)');
  await row(page, '(fork)').waitFor({ state: 'detached' });
  assert.equal(await page.locator('.group-head', { hasText: 'Archived' }).count(), 0);
  settings = await archivedChats(page);
  const archived = settings.getByRole('listitem', { name: 'Australia facts (fork)' });
  await archived.waitFor();
  assert.deepEqual(await archived.getByRole('button').allTextContents(), ['Unarchive', 'Delete']);
  await shots(page, 'stage2-archived');
  await archived.getByRole('button', { name: 'Unarchive' }).click();
  await settings.getByText('No archived chats').waitFor();
  await page.keyboard.press('Escape');
  await row(page, '(fork)').waitFor();
  // Brought back, it goes on as before.
  await row(page, '(fork)').click();
  await seen(page, 'Only in the fork.');
  await archive(page, 'Australia facts (fork)');
  await row(page, '(fork)').waitFor({ state: 'detached' });
  await page.getByText('What can we build today?').waitFor();
  settings = await archivedChats(page);
  await settings.getByRole('listitem', { name: 'Australia facts (fork)' }).getByRole('button', { name: 'Delete' }).click();
  await shots(page, 'stage2-delete-confirm');
  await page.locator('.modal').getByRole('button', { name: 'Delete' }).click();
  await settings.getByText('No archived chats').waitFor();
  await page.keyboard.press('Escape');
  assert.equal(await page.locator('.session-row').count(), 1);
  await rowMenu(page, 'Australia facts', 'Remove');
  await shots(page, 'stage2-remove-confirm');
  await page.locator('.modal').getByRole('button', { name: 'Remove' }).click();
  await page.waitForFunction(() => document.querySelectorAll('.session-row').length === 0);
  await page.getByText('What can we build today?').waitFor();
  w.check();
});

test('archiving a conversation that is working asks first, and the hidden sidebar keeps clear of the traffic lights', async t => {
  const w = await world();
  t.after(() => w.close());
  const page = await w.launch();
  const { provider } = w;
  provider.push([text('A long answer that is still being written.')], { pauseAt: 'text' });
  await send(page, 'Write at length');
  await provider.waitForPause(1);
  await archive(page, 'Write at length');
  const asked = page.locator('.modal', { hasText: 'Archive and stop?' });
  await asked.waitFor();
  await shots(page, 'stage2-archive-working');
  // Cancelled, it works on.
  await asked.getByRole('button', { name: 'Cancel' }).click();
  await row(page, 'Write at length').waitFor();
  await page.locator('.send-button.stop').waitFor();
  await archive(page, 'Write at length');
  await asked.getByRole('button', { name: 'Archive' }).click();
  await row(page, 'Write at length').waitFor({ state: 'detached' });
  await page.getByText('What can we build today?').waitFor();
  provider.release();
  const settings = await archivedChats(page);
  await settings.getByRole('listitem', { name: 'Write at length' }).waitFor();
  await page.keyboard.press('Escape');

  // Both the click target and the painted glyph stay put, including over Map and the narrow overlay.
  const toggle = page.locator('.sidebar-toggle');
  const geometry = async () => {
    // Playwright clicks bypass the native window drag handler. Check the drag regions themselves.
    const clear = await toggle.evaluate(button => {
      const box = button.getBoundingClientRect();
      return [...document.querySelectorAll('.drag')].every(el =>
        getComputedStyle(el).getPropertyValue('-webkit-app-region') !== 'drag' || el.getBoundingClientRect().left >= box.right);
    });
    assert.ok(clear, 'a native drag region covers the sidebar toggle');
    return [await toggle.boundingBox(), await toggle.locator('svg').boundingBox()];
  };
  const shown = await geometry();
  assert.equal(shown[0].x, 92);
  await toggle.click();
  await page.locator('.main-head.no-sidebar').waitFor();
  assert.deepEqual(await geometry(), shown);
  await shots(page, 'stage2-sidebar-hidden');
  await w.app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows()[0].webContents.setZoomFactor(0.67));
  await page.waitForFunction(() => innerWidth / outerWidth > 1.4);
  await page.waitForFunction(() => Math.abs(document.querySelector('.sidebar-toggle').getBoundingClientRect().left * outerWidth / innerWidth - 92) < 1.5);
  const zoomed = await geometry();
  assert.ok(Math.abs(zoomed[0].width * .67 - 28) < .1);
  assert.ok(Math.abs((zoomed[0].y + zoomed[0].height / 2) * .67 - 21) < .1);
  await page.keyboard.press('Meta+Shift+m');
  await page.locator('.map-view').waitFor();
  assert.deepEqual(await geometry(), zoomed);
  await toggle.click();
  await page.locator('.sidebar').waitFor();
  assert.deepEqual(await geometry(), zoomed);
  await w.app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows()[0].webContents.setZoomFactor(1));
  await page.waitForFunction(() => Math.abs(document.querySelector('.sidebar-toggle').getBoundingClientRect().left - 92) < 1);
  assert.deepEqual(await geometry(), shown);
  await w.app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows()[0].setSize(900, 720));
  await w.app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows()[0].webContents.setZoomFactor(1.2));
  await page.locator('.sidebar').waitFor({ state: 'detached' });
  const narrow = await geometry();
  await toggle.click();
  await page.locator('.sidebar.peek').waitFor();
  assert.deepEqual(await geometry(), narrow);
  await toggle.click();
  await page.locator('.sidebar.peek').waitFor({ state: 'detached' });
  assert.deepEqual(await geometry(), narrow);
  w.errors.splice(0);
  assert.deepEqual(provider.violations, []);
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
  assert.deepEqual((await settings.locator('.settings-sidebar .nav-item').allInnerTexts()).map(x => x.trim()), ['Models', 'Usage', 'Archived chats']);
  await settings.getByRole('button', { name: 'Add model service' }).click();
  const form = page.getByRole('form', { name: 'Add a model service' });
  await form.getByRole('textbox', { name: 'Name', exact: true }).fill('local');
  assert.equal(await form.locator('select').count(), 0);
  // A pasted request address works as well as the base.
  await form.getByLabel('Base URL').fill(`${provider.url}/v1/messages`);
  const secret = 'sk-ui-test-key-never-written-0001';
  await form.getByLabel('API key').fill(secret);
  await form.getByRole('button', { name: 'Fetch available models' }).click();
  await page.getByRole('menuitemradio', { name: 'Anthropic', exact: true }).click();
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
  await large.getByRole('switch', { name: 'Ultrafast', exact: true }).click();
  assert.equal(await large.getByRole('switch', { name: 'Local only' }).count(), 0);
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
  assert.ok(existsSync(join(w.temp, 'test.keychain')));
  // Editing shows what was saved, and a second model typed by hand is kept.
  await added.getByRole('button', { name: 'Edit' }).click();
  const editing = page.getByRole('form', { name: 'Edit local' });
  assert.equal(await editing.getByLabel('Base URL').inputValue(), `${provider.url}/v1`);
  await editing.getByRole('button', { name: 'Add model' }).click();
  await editing.getByLabel('Model ID').last().fill('typed-model');
  const modelProtocol = editing.getByLabel('Model protocol').last();
  assert.equal(await modelProtocol.textContent(), 'Anthropic');
  await modelProtocol.click();
  const menu = page.getByRole('menu', { name: 'Model protocol' });
  await menu.getByRole('menuitemradio', { name: 'Anthropic', checked: true }).waitFor();
  assert.deepEqual(await menu.getByRole('menuitemradio').allTextContents(),
    ['OpenAI Chat Completions', 'OpenAI Responses', 'Anthropic', 'Gemini']);
  await shots(page, 'stage2-protocol-menu');
  await page.keyboard.press('Escape');
  await menu.waitFor({ state: 'detached' });
  await modelProtocol.press('ArrowDown');
  await menu.waitFor();
  await page.keyboard.press('End');
  await page.keyboard.press('Enter');
  await modelProtocol.getByText('Gemini', { exact: true }).waitFor();
  assert.equal(await editing.getByRole('switch', { name: 'Fast', exact: true }).count(), 0);
  await modelProtocol.click();
  await menu.getByRole('menuitemradio', { name: 'OpenAI Responses' }).click();
  await editing.getByRole('switch', { name: 'Fast', exact: true }).waitFor();
  await editing.getByRole('button', { name: 'Save' }).click();
  await added.locator('.row-identity[title*="typed-model"]').waitFor();
  await added.getByText('OpenAI Responses', { exact: true }).waitFor();
  assert.equal(await added.getByText('Anthropic', { exact: true }).count(), 2);
  await shots(page, 'stage2-mixed-service');
  await added.getByRole('button', { name: 'Edit' }).click();
  assert.equal(await modelProtocol.textContent(), 'OpenAI Responses');
  assert.equal(await editing.getByLabel('Model protocol').first().textContent(), 'Anthropic');
  await editing.getByRole('button', { name: 'Cancel' }).click();
  await page.keyboard.press('Escape');
  // fake-large sorts first and is the default; start with the other one.
  await page.getByRole('button', { name: 'Model', exact: true }).click();
  const changeModel = page.getByRole('button', { name: 'Change model' });
  await changeModel.click();
  assert.equal(await page.locator('.model-menu').getByText(/Manage models/).count(), 0);
  await page.locator('.model-back').click();
  await changeModel.click();
  await page.locator('.model-menu').getByText('fake-model').click();

  provider.push([text('Hello from the first model.')], { inputTokens: 90000 });
  await send(page, 'hi');
  await seen(page, 'Hello from the first model.');
  await settled(page);
  assert.equal(provider.requests.at(-1).headers['x-api-key'], secret);
  await page.locator('.context-pill', { hasText: '45%' }).waitFor();

  await page.getByRole('button', { name: 'Model', exact: true }).click();
  assert.equal(await page.getByRole('group', { name: 'Speed', exact: true }).count(), 0);
  await changeModel.click();
  await page.locator('.model-menu').getByText('fake-large').click();
  await page.locator('.model-trigger', { hasText: 'fake-large' }).waitFor();
  // The composer bar has only the Model trigger (no Ultracode switch).
  const bar = page.locator('.composer-bar');
  assert.equal(await bar.getByRole('switch', { name: 'Ultracode' }).count(), 0);
  assert.equal(await bar.getByRole('button', { name: 'Model', exact: true }).count(), 1);
  await page.getByRole('button', { name: 'Model', exact: true }).click();
  const slider = page.getByRole('slider', { name: 'Thinking effort' });
  await slider.evaluate(el => Promise.all(el.closest('.popover').getAnimations().map(animation => animation.finished)));
  assert.equal(await slider.getAttribute('max'), '3'); // Low was disabled.
  assert.equal(await slider.getAttribute('aria-valuetext'), 'Medium');
  assert.equal(await page.locator('.model-picker-list').count(), 0);
  const checkAlignment = async () => {
    const menu = await page.locator('.model-menu').boundingBox();
    const trigger = await bar.locator('.model-trigger').boundingBox();
    assert.equal(menu.width, 260);
    assert.ok(trigger.width <= menu.width);
    assert.ok(Math.abs(menu.x + menu.width - trigger.x - trigger.width) < 1);
    for (const item of ['.effort-value', '.model-choice-label', '.effort-slider']) {
      const box = await page.locator(item).boundingBox();
      assert.ok(Math.abs(box.x + box.width / 2 - menu.x - menu.width / 2) < 1, `${item} is not centered`);
    }
  };
  await checkAlignment();
  const modelX = async () => (await bar.locator('.bar-model').boundingBox()).x;
  const beforeEffort = await modelX();
  const heading = await page.locator('.effort-value').elementHandle();
  const bounds = await slider.boundingBox();
  const moveTo = step => page.mouse.move(bounds.x + 14 + (bounds.width - 28) * step / 3, bounds.y + bounds.height / 2);
  await moveTo(.12); // Grab off-centre: the thumb must not jump under the pointer.
  await page.mouse.down();
  assert.equal(Number(await slider.inputValue()), 0);
  await moveTo(1.37);
  assert.ok(Math.abs(Number(await slider.inputValue()) - 1.25) < .03);
  await moveTo(3.12);
  assert.equal(await slider.getAttribute('aria-valuetext'), 'Max');
  assert.equal(await bar.locator('.bar-effort').innerText(), 'Medium');
  // A single frame of the old level on release makes the thumb reverse direction.
  await slider.evaluate(el => {
    el.changes = [];
    el.observer = new MutationObserver(() => el.changes.push(el.getAttribute('aria-valuetext')));
    el.observer.observe(el, { attributes: true, attributeFilter: ['aria-valuetext'] });
  });
  await page.mouse.up();
  await bar.getByText('Max', { exact: true }).waitFor();
  assert.deepEqual(await slider.evaluate(el => {
    el.observer.disconnect();
    return el.changes.filter(value => value !== 'Max');
  }), []);
  assert.equal(await heading.evaluate(el => el.isConnected && el.textContent), 'Max');
  assert.ok(Math.abs(await modelX() - beforeEffort) < 1);
  await moveTo(1.35);
  await page.mouse.down();
  assert.equal(Number(await slider.inputValue()), 1);
  assert.equal(await bar.locator('.bar-effort').innerText(), 'Max');
  await page.mouse.up();
  await bar.getByText('High', { exact: true }).waitFor();
  assert.equal(await page.getByRole('button', { name: 'Reset effort and speed' }).count(), 0);
  await slider.press('Home');
  await bar.getByText('Medium', { exact: true }).waitFor();
  await slider.press('End');
  await bar.getByText('Max', { exact: true }).waitFor();
  await slider.press('ArrowLeft');
  await bar.getByText('Extra', { exact: true }).waitFor();
  const speed = page.getByRole('group', { name: 'Speed', exact: true });
  assert.equal(await speed.getByRole('button').count(), 2);
  const ultra = speed.getByRole('button', { name: 'Ultrafast', exact: true });
  await ultra.click();
  await speed.getByRole('button', { name: 'Ultrafast', pressed: true }).waitFor();
  await ultra.click();
  await bar.locator('.speed-icon').waitFor({ state: 'detached' });
  await speed.getByRole('button', { name: 'Fast', exact: true }).click();
  await speed.getByRole('button', { name: 'Fast', exact: true, pressed: true }).waitFor();
  assert.equal(await bar.locator('.speed-icon').count(), 1);
  await checkAlignment();
  await page.mouse.move(500, 200);
  await shots(page, 'stage2-model-menu');
  await page.keyboard.press('Escape');
  await page.locator('.model-menu').waitFor({ state: 'detached' });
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

  // /compact in the message box. Stopping it leaves the conversation as it was.
  const rows = await transcript(page).locator('.history-virtual-row').count();
  provider.push([text('Half a summary')], { pauseAt: 'text' });
  await send(page, '/compact');
  await provider.waitForPause(1);
  await page.getByText('Compacting conversation').waitFor();
  assert.equal(await composer(page).inputValue(), '');
  await page.getByRole('button', { name: 'Stop', exact: true }).click();
  await settled(page);
  assert.equal(await transcript(page).locator('.history-virtual-row').count(), rows);
  provider.push([text('SUMMARY: said hello twice.')], { pauseAt: 'text' });
  await send(page, '/compact');
  await provider.waitForPause(2);
  await page.getByText('Compacting conversation').waitFor();
  // Not twice at once: the command comes back to the box, with the reason.
  await send(page, '/compact');
  await page.locator('.toast.error', { hasText: 'wait for the current turn to finish' }).waitFor();
  assert.equal(await composer(page).inputValue(), '/compact');
  await composer(page).fill('');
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
  await chooseProject(page);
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
