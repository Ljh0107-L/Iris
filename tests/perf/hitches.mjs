// Run after npm run pack:test. Capture the worst frame, including the last
// delta, asynchronous colour pass and repeated opens. Keep timing out of CI.
import { writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { text } from '../ui/fake-provider.mjs';
import { chooseProject, seen, send, settled, world } from '../ui/harness.mjs';

const source = '    let next = data.iter().filter(|item| item.id > 42).count();\n'.repeat(1200);
const w = await world({ setup: ({ project }) => {
  for (const name of ['source.rs', 'source.misc', 'source.txt']) writeFileSync(join(project, name), source);
} });
try {
  const page = await w.launch();
  await chooseProject(page);
  await page.evaluate(() => {
    const log = window.framesLog = { start: Infinity };
    new PerformanceObserver(list => {
      for (const task of list.getEntries()) if (task.startTime >= log.start) log.long.push(task.duration);
    }).observe({ type: 'longtask' });
    let previous = performance.now();
    requestAnimationFrame(function tick() {
      const now = performance.now();
      if (previous >= log.start) log.worst = Math.max(log.worst, now - previous);
      previous = now;
      requestAnimationFrame(tick);
    });
  });
  const frames = () => page.evaluate(() => new Promise(done => {
    requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(() => done(null))));
  }));
  async function measure(label, action) {
    await frames();
    await page.evaluate(() => Object.assign(window.framesLog, { start: performance.now(), worst: 0, long: [] }));
    await frames();
    await action();
    await frames();
    console.log(label, await page.evaluate(() => ({
      worstFrameMs: Math.round(window.framesLog.worst), longTasksMs: window.framesLog.long,
      tokens: document.querySelectorAll('code.hljs span[class]').length,
    })));
  }
  const painted = selector => page.locator(`${selector} .hljs-keyword`).first().waitFor({ state: 'attached', timeout: 5000 });
  w.provider.push([text('```rust\n' + source + '```\n\nFinished')], { pauseAt: 'text', chunk: 2048, delay: 5 });
  await send(page, 'Code fixture');
  await w.provider.waitForPause(1);
  await page.locator('.code-block code').waitFor();
  await measure('Finish streaming', async () => {
    w.provider.release();
    await seen(page, 'Finished');
    await settled(page);
    await painted('.code-block');
  });
  for (let i = 1; i <= 2; i++) {
    await page.locator('.nav-item.map').click();
    await page.locator('.map-node').first().waitFor();
    await measure(`Return ${i}`, async () => {
      await page.locator('.session-row-main').first().click();
      await seen(page, 'Finished');
      await painted('.code-block');
    });
  }
  w.provider.push([text('[Plain](source.txt) [Rust](source.rs) [Unknown](source.misc)')]);
  await send(page, 'Files');
  await seen(page, 'Unknown');
  await settled(page);
  for (const name of ['Plain', 'Rust', 'Unknown', 'Rust']) {
    await measure(name, async () => {
      await page.getByRole('link', { name, exact: true }).click();
      await page.locator('.fp-crumb-path .last', { hasText: { Plain: 'source.txt', Rust: 'source.rs', Unknown: 'source.misc' }[name] }).waitFor({ timeout: 5000 });
      await page.locator('.fp-source').waitFor({ timeout: 5000 });
      if (name === 'Rust') await painted('.fp-source');
    });
  }
  w.check();
} finally {
  await w.close();
}
