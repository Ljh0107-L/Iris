import test from 'node:test';
import assert from 'node:assert/strict';
import { writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { text } from './fake-provider.mjs';
import { chooseProject, composer, seen, send, settled, world } from './harness.mjs';

test('model wait uses the last output, carries across Map, and clears on progress', async t => {
  const w = await world();
  t.after(() => w.close());
  const page = await w.launch();
  const first = 'Reading the project. Finished';
  w.provider.push([text(`${first} checking the output.`)], { pauseAt: 'text', chunk: first.length });
  await send(page, 'Check a project');
  await w.provider.waitForPause(1);
  // Advance the clock only after every pre-pause delta reached the renderer.
  await seen(page, first);
  const clock = await page.evaluate(() => Date.now());
  const advance = ms => page.clock.setFixedTime(new Date(clock + ms));
  await advance(20000);
  await seen(page, 'Waiting for the model');
  await page.locator('.nav-item.map').click();
  await page.locator('.map-node').first().waitFor();
  await advance(181000);
  await page.locator('.session-row-main').first().click();
  await seen(page, 'No output for 3m');
  assert.equal(await page.locator('.working.stalled').count(), 1);
  w.provider.release();
  await seen(page, 'Finished checking the output.');
  await settled(page);
  assert.equal(await page.locator('.working.stalled').count(), 0);
  w.check();
});

test('Escape dismisses the narrow sidebar without stopping the current turn', async t => {
  const w = await world();
  t.after(() => w.close());
  const page = await w.launch({ width: 900, height: 720 });
  await w.app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows()[0].webContents.setZoomFactor(1.2));
  await page.locator('.sidebar').waitFor({ state: 'detached' });
  w.provider.push([text('The answer will continue after dismissing the sidebar.')], { pauseAt: 'text' });
  await send(page, 'Keep writing');
  await w.provider.waitForPause(1);
  await seen(page, 'The answer');
  await composer(page).focus();
  await page.keyboard.press('Meta+\\');
  await page.locator('.sidebar.peek').waitFor();
  await page.keyboard.press('Escape');
  await page.locator('.sidebar.peek').waitFor({ state: 'detached' });
  w.provider.release();
  await seen(page, 'after dismissing the sidebar.');
  await settled(page);
  w.check();
});

test('a file tab keeps the reading position; a new line link takes precedence', async t => {
  const w = await world({ setup: ({ project }) => {
    writeFileSync(join(project, 'long.txt'), 'Reading position\n'.repeat(250));
    writeFileSync(join(project, 'notes.md'), '# Further reading');
  } });
  t.after(() => w.close());
  const page = await w.launch();
  await chooseProject(page);
  w.provider.push([text('[Report](long.txt) [Notes](notes.md) [Line 140](long.txt#L140)')]);
  await send(page, 'Show the files');
  await seen(page, 'Line 140');
  await settled(page);
  const link = name => page.getByRole('link', { name, exact: true }).click();
  const pane = page.locator('.file-pane');
  const scroll = () => pane.locator('.fp-content').evaluate(el => el.scrollTop);
  await link('Report');
  await pane.locator('.fp-source').waitFor();
  await pane.locator('.fp-content').evaluate(el => { el.scrollTop = 550; });
  await link('Notes');
  await pane.getByRole('heading', { name: 'Further reading' }).waitFor();
  await pane.getByRole('button', { name: 'long.txt', exact: true }).click();
  await pane.locator('.fp-source').waitFor();
  assert.ok(Math.abs(await scroll() - 550) < 1);
  await link('Line 140');
  await pane.locator('.fp-line-mark').waitFor();
  assert.ok(await scroll() > 1000);
  w.check();
});
