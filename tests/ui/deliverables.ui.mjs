// A model produces real files, then points the user to them from its streamed reply.
import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';

import { call, text } from './fake-provider.mjs';
import { chooseProject, seen, send, settled, transcript, world } from './harness.mjs';

const chart = `<svg xmlns="http://www.w3.org/2000/svg" width="320" height="96">
  <rect width="240" height="24" y="8" fill="teal"/>
  <rect width="160" height="24" y="40" fill="orange"/>
  <text x="8" y="88">耗时 (ms)</text>
</svg>`;

async function expectChart(image) {
  await image.and(image.page().locator('img[src^="data:image/svg+xml;base64,"]')).waitFor();
  assert.equal(await image.evaluate(async img => { await img.decode(); return img.naturalWidth; }), 320);
}

test('deliver a report with a local visualization, inspect its source and save both originals', async t => {
  const w = await world({ setup: ({ project, temp }) => {
    mkdirSync(join(project, 'docs'));
    mkdirSync(join(temp, 'downloads'));
    writeFileSync(join(project, 'docs/results.csv'), 'version,ms\nbefore,240\nafter,160\n');
  } });
  t.after(() => w.close());
  const page = await w.launch();
  await chooseProject(page);
  const report = '# 性能报告\n\n![Comparison](run%20times.svg)\n\nData: `results.csv:3`\n';
  const imageURL = pathToFileURL(join(w.project, 'docs/run times.svg')).href;
  w.provider.push([
    call('write_file', { mode: 'create', path: 'docs/run times.svg', content: chart }),
    call('write_file', { mode: 'create', path: 'docs/Final Report.markdown', content: report }),
  ]);
  w.provider.push([text(`![Timings](${imageURL})\n\n[Read report](docs/Final%20Report.markdown) · [Source](docs/Final%20Report.markdown#L3)`)]);
  await send(page, 'Compare the two runs and give me a report to read.');
  await seen(page, 'Read report');
  await settled(page);

  const chat = transcript(page), pane = page.locator('.file-pane');
  const image = chat.locator('img[alt="Timings"]');
  await expectChart(image);
  await image.click({ button: 'right' });
  await page.locator('.popover').getByRole('button', { name: 'Download', exact: true }).click();
  await page.getByText('Downloaded run times.svg', { exact: true }).waitFor();
  assert.equal(readFileSync(join(w.temp, 'downloads/run times.svg'), 'utf8'), chart);

  const reportLink = chat.getByRole('link', { name: 'Read report' });
  await reportLink.click();
  await pane.getByRole('heading', { name: '性能报告' }).waitFor();
  const plot = pane.locator('.fp-markdown img[alt="Comparison"]');
  await expectChart(plot);
  await pane.getByRole('button', { name: 'Download Final Report.markdown' }).click();
  await page.getByText('Downloaded Final Report.markdown', { exact: true }).waitFor();
  assert.equal(readFileSync(join(w.temp, 'downloads/Final Report.markdown'), 'utf8'), report);

  await plot.click();
  await expectChart(pane.locator('.fp-image img'));
  const toggle = pane.getByRole('button', { name: 'Toggle source' });
  await toggle.click();
  assert.equal(await pane.locator('.fp-source').textContent(), chart);
  await toggle.click();
  await expectChart(pane.locator('.fp-image img'));
  await reportLink.click();
  await pane.locator('.file-ref', { hasText: 'results.csv:3' }).click();
  await pane.locator('.fp-source', { hasText: 'after,160' }).waitFor();
  await pane.locator('.fp-line-mark').waitFor();
  await reportLink.click();
  await pane.getByRole('heading', { name: '性能报告' }).waitFor();
  await chat.getByRole('link', { name: 'Source', exact: true }).click();
  await pane.locator('.fp-line-mark').waitFor();
  assert.equal(await pane.locator('.fp-source').textContent(), report);
  assert.equal(await pane.locator('.fp-tab', { hasText: 'Final Report.markdown' }).count(), 1);
  w.check();
});

test('a missing chart recovers on refresh and line links work from a nested document', async t => {
  const w = await world({ setup: ({ project }) => {
    mkdirSync(join(project, 'docs'));
    writeFileSync(join(project, 'docs/README.md'), '![Timeline](later.svg)\n\n[See data](data.txt:80)');
    writeFileSync(join(project, 'docs/data.txt'), 'sample\n'.repeat(160));
  } });
  t.after(() => w.close());
  const page = await w.launch();
  await chooseProject(page);
  w.provider.push([text('[Open notes](docs/README.md)')]);
  await send(page, 'Show me the notes.');
  await seen(page, 'Open notes');
  await settled(page);
  await transcript(page).getByRole('link', { name: 'Open notes' }).click();
  const pane = page.locator('.file-pane');
  await pane.getByText('Could not load image: Timeline').waitFor();
  const timeline = pane.locator('img[alt="Timeline"]');
  assert.equal(await timeline.isVisible(), false);
  writeFileSync(join(w.project, 'docs/later.svg'), chart);
  await pane.getByRole('button', { name: 'More file actions' }).click();
  await page.locator('.popover').getByRole('button', { name: 'Refresh' }).click();
  await expectChart(timeline);
  assert.equal(await pane.locator('.markdown-image-error').count(), 0);
  await pane.getByRole('link', { name: 'See data' }).click();
  assert.ok(await pane.locator('.fp-line-mark').evaluate(mark => {
    const box = mark.closest('.fp-content').getBoundingClientRect();
    return Math.abs(mark.getBoundingClientRect().top - box.top - box.height / 3) < 2;
  }));
  w.check();
});
