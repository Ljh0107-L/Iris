// Test runs must not put anything on the user's screen.
import test from 'node:test';
import assert from 'node:assert/strict';

import { composer, seen, send, settled, shots, world } from './harness.mjs';
import { text } from './fake-provider.mjs';

test('under test the app shows no window and no Dock icon, and still draws', async t => {
  const w = await world();
  t.after(() => w.close());
  const page = await w.launch();
  const state = () => w.app.evaluate(({ app, BrowserWindow }) => ({
    visible: BrowserWindow.getAllWindows().map(window => window.isVisible()),
    focused: BrowserWindow.getFocusedWindow() != null,
    dock: app.dock?.isVisible() ?? false,
  }));
  assert.deepEqual(await state(), { visible: [false], focused: false, dock: false });
  // Hidden, it still lays out, animates and answers input.
  w.provider.push([text('Drawn while hidden.')]);
  await composer(page).waitFor();
  await send(page, 'hello');
  await seen(page, 'Drawn while hidden.');
  await settled(page);
  assert.equal(await page.evaluate(() => document.visibilityState), 'visible');
  const frames = await page.evaluate(() => new Promise(resolve => {
    let count = 0;
    const began = performance.now();
    const step = () => { count += 1; if (performance.now() - began < 500) requestAnimationFrame(step); else resolve(count); };
    requestAnimationFrame(step);
  }));
  assert.ok(frames > 15, `only ${frames} frames in half a second`);
  await shots(page, 'hidden');
  // Neither a second launch nor a menu command brings it up.
  await w.app.evaluate(({ app }) => { app.emit('activate'); });
  assert.deepEqual(await state(), { visible: [false], focused: false, dock: false });
  w.check();
});
