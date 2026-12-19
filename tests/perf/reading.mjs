// Local before/after comparisons on a packaged build, outside CI. Use
// IRIS_TEST_APP to point at a second bundle. No real profiles or providers.
import { call, text } from '../ui/fake-provider.mjs';
import { chooseProject, seen, send, settled, world } from '../ui/harness.mjs';

const w = await world();
try {
  const page = await w.launch();
  page.setDefaultTimeout(10000);
  await page.evaluate(() => {
    const m = window.timing = { start: Infinity };
    new PerformanceObserver(list => {
      for (const task of list.getEntries()) if (task.startTime >= m.start) m.long++;
    }).observe({ type: 'longtask' });
    new MutationObserver(records => {
      if (!m.rows) return;
      for (const rec of records) for (const el of rec.removedNodes) {
        if (el.nodeType === 1) m.removed += el.querySelectorAll('tr,li').length;
      }
    }).observe(document.body, { childList: true, subtree: true });
    let last;
    requestAnimationFrame(function tick() {
      const now = performance.now();
      if (last >= m.start) m.frames.push(Math.round(now - last));
      last = now;
      requestAnimationFrame(tick);
    });
  });
  const frames = () => page.evaluate(() => new Promise(done => {
    requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(() => done(null))));
  }));
  async function measure(label, action, rows = false) {
    await frames();
    await page.evaluate(rows => Object.assign(window.timing, { start: performance.now(), frames: [], long: 0, rows, removed: 0 }), rows);
    await frames();
    await action();
    await frames();
    console.log(label, await page.evaluate(() => {
      const m = window.timing;
      m.start = Infinity;
      m.frames.sort((a, b) => a - b);
      return {
        worst: m.frames.at(-1), p95: m.frames[Math.floor(m.frames.length * .95)], long: m.long,
        ...(m.rows ? { removed: m.removed } : document.querySelector('.changes')
          ? { elements: document.querySelectorAll('.changes *').length }
          : { tokens: document.querySelectorAll('.code-block code span[class]').length }),
      };
    }));
  }
  const newChat = () => page.getByRole('button', { name: 'New chat', exact: true }).click();
  const line = 'let next = data.iter().filter(|item| item.id > 42).count();\n';
  for (const n of [40, 41]) {
    const title = `Examples ${n}`;
    const body = Array.from({ length: 30 }, (_, i) => `### Step ${i}\n\n\`\`\`rust\n${line.repeat(n)}\`\`\`\n\n`).join('');
    w.provider.push([text(body + 'Finished')], { chunk: 2400, delay: 6 });
    await send(page, title);
    await seen(page, 'Finished');
    await settled(page);
    const painted = () => page.locator('.code-block').last().locator('.hljs-keyword').first().waitFor({ state: 'attached' });
    await painted();
    for (let i = 0; i < 3; i++) {
      await page.locator('.nav-item.map').click();
      await page.locator('.map-node').first().waitFor();
      await measure(`30 × ${n} lines`, async () => {
        await page.locator('.session-row-main', { hasText: title }).first().click();
        await seen(page, 'Finished');
        await painted();
      });
    }
    await newChat();
  }
  await chooseProject(page);
  w.provider.push(Array.from({ length: 6 }, (_, i) => call('write_file', { path: `example-${i}.txt`, content: 'x\n'.repeat(800) })), { delay: 0 });
  w.provider.push([text('Saved the files.')]);
  await send(page, 'Create six files');
  await seen(page, 'Saved the files.');
  await settled(page);
  for (let i = 0; i < 3; i++) {
    await measure('4,800-line review', async () => {
      await page.locator('.changes-pill').click();
      await page.locator('.file-pane .diff-row').first().waitFor();
    });
    await page.getByRole('button', { name: 'Close files', exact: true }).click();
    await page.locator('.file-pane').waitFor({ state: 'detached' });
  }
  const table = '| Name | Rate | Time | OK |\n|---|---|---|---|\n' + '| alpha | 128 | 0.75 | true |\n'.repeat(600);
  for (const [i, body] of ['- alpha **128** 0.75 `true`\n'.repeat(300), table].entries()) {
    await newChat();
    w.provider.push([text(body + '\n\nFinished')], { delay: 9, chunk: 96, pauseAt: 'start' });
    await send(page, 'Stream the report');
    await w.provider.waitForPause(i + 1);
    await measure(i ? '600-row table' : '300 items', async () => {
      w.provider.release();
      await seen(page, 'Finished');
      await settled(page);
    }, true);
  }
  w.check();
} finally {
  await w.close();
}
