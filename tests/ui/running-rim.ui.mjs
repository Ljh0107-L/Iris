import test from 'node:test';
import assert from 'node:assert/strict';
import { text } from './fake-provider.mjs';
import { chooseProject, send, world } from './harness.mjs';

test('running rims share step boundaries, pause outside Map and resume on Fit', async t => {
  const w = await world();
  t.after(() => w.close());
  const page = await w.launch();
  await page.emulateMedia({ reducedMotion: 'no-preference' });
  await chooseProject(page);
  w.provider.push([text('Done.')], { pauseAt: 'start' });
  await send(page, 'Working');
  await w.provider.waitForPause(1);
  await page.locator('.nav-item.map').click();
  await page.locator('.map-node .running-rim').waitFor();
  const activate = () => page.evaluate(() => window.dispatchEvent(new Event('focus')));
  await activate();

  const waitForSweeps = count => page.waitForFunction(expected => {
    const sweeps = document.getAnimations().filter(a => a.animationName === 'rim-sweep' && a.playState === 'running');
    if (sweeps.length !== expected) return false;
    return sweeps.every(a => {
      const steps = (a.startTime - sweeps[0].startTime) * 60 / 2000;
      return a.startTime !== null && Math.abs(steps - Math.round(steps)) < 0.001;
    });
  }, count);
  await waitForSweeps(2);
  const map = page.locator('.map-view');
  const box = await map.boundingBox();
  await page.mouse.move(box.x + 20, box.y + 100);
  await page.mouse.down();
  await page.mouse.move(box.x + box.width - 20, box.y + 100);
  await page.mouse.up();
  await waitForSweeps(1);
  assert.equal(await map.locator('.running-rim').evaluate(el => getComputedStyle(el, '::before').animationPlayState), 'paused');
  await page.evaluate(() => document.body.classList.add('window-inactive'));
  await waitForSweeps(0);
  await map.getByRole('button', { name: 'Fit' }).click();
  await map.locator('.running-rim:not(.offscreen)').waitFor();
  await waitForSweeps(0);
  await activate();
  await waitForSweeps(2);
  w.provider.release();
  await page.locator('.running-rim').first().waitFor({ state: 'detached' });
  w.check();
});
