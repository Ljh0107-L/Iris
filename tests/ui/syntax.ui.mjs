import assert from 'node:assert/strict';
import { writeFileSync } from 'node:fs';
import { join } from 'node:path';
import test from 'node:test';
import { text } from './fake-provider.mjs';
import { chooseProject, seen, send, settled, world } from './harness.mjs';

const line = '    let next = data.iter().filter(|item| item.id > 42).count();\n';
const source = line.repeat(1200);

test('large code keeps one source, visible syntax pages and a warm cache on return', async t => {
  const w = await world({ setup: ({ project }) => {
    for (const name of ['source.rs', 'source.misc']) writeFileSync(join(project, name), source);
  } });
  t.after(() => w.close());
  const page = await w.launch();
  await chooseProject(page);
  await page.evaluate(() => {
    window.jobs = [];
    const send = Worker.prototype.postMessage;
    Worker.prototype.postMessage = function (data, ...rest) {
      window.jobs.push(data.language);
      return send.call(this, data, ...rest);
    };
  });
  w.provider.push([text('```rust\n' + source + '```\n\n[Code](source.rs#L600) [Unknown](source.misc)')], { chunk: 2048 });
  await send(page, 'Show a long code block');
  await seen(page, 'Unknown');
  await settled(page);
  const code = page.locator('.code-block pre code');
  const ready = async node => {
    await node.locator('.hljs-keyword').first().waitFor({ state: 'attached', timeout: 5000 });
    assert.ok(await node.locator('.hljs-keyword').count() < 400);
  };
  await ready(code);
  assert.equal(await code.textContent(), source.trimEnd());
  await page.locator('.nav-item.map').click();
  await page.locator('.map-node').first().waitFor();
  await page.locator('.session-row-main').first().click();
  await ready(code);
  await page.getByRole('link', { name: 'Code', exact: true }).click();
  const file = page.locator('.fp-source code');
  await ready(file);
  await file.locator('[data-page="14"] .hljs-keyword').first().waitFor({ state: 'attached' });
  assert.equal(await file.textContent(), source);
  await page.locator('.fp-content').evaluate(el => { el.scrollTop = 0; });
  await file.locator('[data-page="0"] .hljs-keyword').first().waitFor({ state: 'attached' });
  await file.locator('[data-page="14"] .hljs-keyword').first().waitFor({ state: 'detached' });
  await page.getByRole('link', { name: 'Unknown', exact: true }).click();
  await page.locator('.fp-crumb-path .last', { hasText: 'source.misc' }).waitFor();
  await file.waitFor();
  assert.equal(await file.textContent(), source);
  assert.equal(await file.locator('span').count(), 0);
  assert.deepEqual(await page.evaluate(() => window.jobs), ['rust', 'rust']);
  w.check();
});

test('a chain of single-page fences highlights only nearby code, including on a warm return', async t => {
  const w = await world();
  t.after(() => w.close());
  const page = await w.launch();
  const blocks = Array.from({ length: 30 }, (_, i) => `\`\`\`rust\n// block ${i}\n${line.repeat(39)}\`\`\``);
  w.provider.push([text(blocks.join('\n\n') + '\n\nAll examples.')], { chunk: 4096 });
  await send(page, 'Short examples');
  await seen(page, 'All examples.');
  await settled(page);
  const code = page.locator('.code-block code');
  const token = block => block.locator('.hljs-keyword').first();
  await token(code.last()).waitFor({ state: 'attached' });
  assert.equal(await code.count(), blocks.length);
  await code.first().evaluate(el => el.scrollIntoView({ block: 'start' }));
  await token(code.first()).waitFor({ state: 'attached' });
  await token(code.last()).waitFor({ state: 'detached' });
  assert.equal(await code.last().textContent(), `// block 29\n${line.repeat(39).trimEnd()}`);
  await page.locator('.nav-item.map').click();
  await page.locator('.map-node').first().waitFor();
  await page.locator('.session-row-main').first().click();
  await token(code.last()).waitFor({ state: 'attached' });
  assert.ok(await code.filter({ has: page.locator('.hljs-keyword') }).count() <= 4);
  w.check();
});
