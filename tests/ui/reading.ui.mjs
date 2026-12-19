// Exercise real pointer, keyboard and scroll events while the fake provider is still writing.
import assert from 'node:assert/strict';
import test from 'node:test';

import { call, text, thinking } from './fake-provider.mjs';
import { seen, send, settled, transcript, world } from './harness.mjs';

const paragraphs = (n, label) => Array.from({ length: n }, (_, i) => `${label} ${i}: details worth reading.`).join('\n\n');
const atEnd = page => page.waitForFunction(() => {
  const el = document.querySelector('.transcript');
  return el && el.scrollHeight - el.scrollTop - el.clientHeight <= 1;
});
async function scrollToEnd(page) {
  assert.equal(await page.getByRole('button', { name: 'Jump to latest' }).count(), 0);
  await page.locator('.transcript').evaluate(el => el.scrollTo(0, el.scrollHeight));
  await atEnd(page);
}
const top = locator => locator.evaluate(el => el.getBoundingClientRect().top);
async function stillAt(locator, before) {
  const after = await top(locator);
  assert.ok(Math.abs(after - before) <= 1, `reading position moved from ${before} to ${after}`);
}

test('inspecting a live step survives its commit and the next reply, even when everything initially fits', async t => {
  const w = await world();
  t.after(() => w.close());
  const page = await w.launch();
  const { provider } = w;
  provider.push([
    thinking('Check both results.'),
    call('exec_command', { command: 'echo first', description: 'Print first' }),
    call('exec_command', { command: 'echo second; sleep 1; i=0; while [ "$i" -lt 40 ]; do echo "line $i"; i=$((i+1)); done', description: 'Print second' }),
  ], { pauseAt: 'end' });
  provider.push([text(paragraphs(45, 'Result'))], { pauseAt: 'start', chunk: 40 });
  await send(page, 'Check both commands');
  await provider.waitForPause(1);
  const head = transcript(page).locator('.tool-group-head');
  await head.click();
  const step = transcript(page).locator('.tool-call-head', { hasText: 'Print second' });
  await step.press('Enter');
  await transcript(page).locator('.tool-command', { hasText: 'echo second' }).waitFor();
  const before = await top(step);
  await atEnd(page);
  provider.release();
  const output = transcript(page).locator('.tool-output', { hasText: 'second' });
  await output.waitFor({ timeout: 5000 });
  await stillAt(step, before);
  // Slow command output and a pause between requests aren't consent to resume following.
  await provider.waitForPause(2);
  await output.filter({ hasText: 'line 39' }).waitFor();
  await stillAt(step, before);
  provider.release();
  await seen(page, 'Result 44:');
  await settled(page);
  await stillAt(step, before);
  await output.hover();
  await page.mouse.wheel(0, 120);
  await page.waitForFunction(() => document.querySelector('.tool-output').scrollTop > 0);
  await stillAt(step, before);
  await scrollToEnd(page);
  w.check();
});

test('select and scroll up within a growing answer, scroll back to live output and send from history', async t => {
  const w = await world();
  t.after(() => w.close());
  const page = await w.launch();
  const { provider } = w;
  provider.push([text(paragraphs(80, 'Paragraph'))], { pauseAt: 'text', chunk: 26, delay: 30 });
  await send(page, 'Write a long explanation');
  await provider.waitForPause(1);
  await seen(page, 'Paragraph 38:');
  await atEnd(page);
  const line = transcript(page).getByText('Paragraph 35:', { exact: false });
  const { x, y, height } = await line.boundingBox();
  await page.mouse.move(x + 3, y + height / 2);
  await page.mouse.down();
  await page.mouse.move(x + 130, y + height / 2, { steps: 6 });
  await page.mouse.up();
  const selected = () => page.evaluate(() => getSelection().toString());
  assert.match(await selected(), /aragraph/);
  provider.release();
  await seen(page, 'Paragraph 47:');
  await stillAt(line, y);
  assert.match(await selected(), /aragraph/);
  await scrollToEnd(page);
  await seen(page, 'Paragraph 55:');
  await atEnd(page);
  await page.mouse.move(x + 50, y);
  await page.mouse.wheel(0, -240);
  await page.waitForFunction(() => {
    const el = document.querySelector('.transcript');
    return el.scrollHeight - el.scrollTop - el.clientHeight > 100;
  });
  const scrollTop = () => page.locator('.transcript').evaluate(el => el.scrollTop);
  const scrolled = await scrollTop();
  await seen(page, 'Paragraph 79:');
  await settled(page);
  assert.ok(Math.abs(await scrollTop() - scrolled) <= 1, 'growth below the viewport moved the reader');
  provider.push([text('Here is the follow-up.')]);
  await send(page, 'Continue');
  await seen(page, 'Here is the follow-up.');
  await settled(page);
  await atEnd(page);
  w.check();
});

test('a backwards code selection survives streaming, highlighting and the final commit', async t => {
  const w = await world();
  t.after(() => w.close());
  const page = await w.launch();
  const source = 'fn inspect() {\n' + '    println!("<report> & data");\n'.repeat(50) + '}';
  w.provider.push([text('```rust\n' + source + '\n```\n\nDone.')], { pauseAt: 'text', chunk: 36 });
  await send(page, 'Show code');
  await w.provider.waitForPause(1);
  const code = transcript(page).locator('.code-block code');
  await code.filter({ hasText: 'fn inspect' }).waitFor();
  assert.equal(await code.locator('span').count(), 0);
  await code.evaluate(el => getSelection().setBaseAndExtent(el.firstChild, 10, el.firstChild, 0));
  w.provider.release();
  await seen(page, 'Done.');
  await settled(page);
  assert.equal(await code.textContent(), source);
  await code.locator('.hljs-keyword').first().waitFor({ state: 'attached', timeout: 5000 });
  assert.equal(await page.evaluate(() => getSelection().toString()), 'fn inspect');
  w.check();
});

test('Find, expand and revisit virtual history during a turn, then switch conversations', async t => {
  const w = await world();
  t.after(() => w.close());
  const page = await w.launch();
  const { provider } = w;
  const history = Array.from({ length: 26 }, (_, i) => [thinking(`Inspection ${i}.`), text(paragraphs(i % 6 + 2, `Section ${i}`))]).flat();
  provider.push(history, { chunk: 500, delay: 1 });
  await send(page, 'Long history');
  await seen(page, 'Section 25');
  await settled(page);
  await atEnd(page);
  const rows = transcript(page).locator('.history-virtual-row');
  assert.ok(await rows.count() > 40);
  await transcript(page).locator('[data-mounted="false"]').first().waitFor({ state: 'attached' });
  provider.push([text(paragraphs(60, 'Appendix'))], { pauseAt: 'text', chunk: 60 });
  await send(page, 'Append more');
  await provider.waitForPause(1);
  await seen(page, 'Appendix 28:');
  const find = async () => {
    await page.keyboard.press('Meta+f');
    const input = page.getByPlaceholder('Find in conversation…');
    await input.fill('Inspection 7.');
    await transcript(page).locator('.find-active-block .thinking-head').waitFor();
    await input.press('Escape');
  };
  await find();
  const head = transcript(page).locator('.thinking-head', { hasText: 'Inspection 7.' });
  const before = await top(head);
  await head.click();
  const detail = transcript(page).locator('.thinking-body', { hasText: 'Inspection 7.' });
  await detail.waitFor();
  await stillAt(transcript(page).locator('.thinking-head[aria-expanded="true"]'), before);
  const reading = await top(detail);
  provider.release();
  await settled(page);
  await stillAt(detail, reading);
  await scrollToEnd(page);
  await detail.waitFor({ state: 'detached' });
  await find();
  await detail.waitFor();
  await page.getByRole('button', { name: 'New chat' }).click();
  provider.push([text('New conversation.')]);
  await send(page, 'Other chat');
  await seen(page, 'New conversation.');
  await settled(page);
  await atEnd(page);
  await page.locator('.session-row-main', { hasText: 'Long history' }).click();
  await seen(page, 'Appendix 59:');
  await atEnd(page);
  w.check();
});

test('deep history pages support Find, scrolling away and returning to the latest row', async t => {
  const w = await world();
  t.after(() => w.close());
  const page = await w.launch();
  const history = Array.from({ length: 140 }, (_, i) => [thinking(`Note ${i}.`), text(`Message ${i}.`)]).flat();
  w.provider.push(history, { delay: 0, chunk: 100 });
  await send(page, 'Many rows');
  await seen(page, 'Message 139.');
  await settled(page);
  await atEnd(page);
  assert.ok(await transcript(page).locator('.history-virtual-row').count() < 180);
  await page.keyboard.press('Meta+f');
  const input = page.getByPlaceholder('Find in conversation…');
  for (const i of [7, 101, 55]) {
    await input.fill(`Message ${i}.`);
    const target = transcript(page).locator('.find-active-block', { hasText: `Message ${i}.` });
    await target.waitFor({ timeout: 5000 });
    await page.waitForFunction(() => {
      const target = document.querySelector('.find-active-block')?.getBoundingClientRect();
      const panel = document.querySelector('.transcript').getBoundingClientRect();
      return target && target.top >= panel.top && target.bottom <= panel.bottom;
    }, null, { timeout: 5000 });
  }
  await input.press('Escape');
  await page.locator('.transcript').evaluate(el => { el.scrollTop = 0; });
  await seen(page, 'Message 0.');
  await scrollToEnd(page);
  await seen(page, 'Message 139.');
  await atEnd(page);
  w.check();
});
