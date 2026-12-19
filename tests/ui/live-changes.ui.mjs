import assert from 'node:assert/strict';
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import test from 'node:test';

import { call, text } from './fake-provider.mjs';
import { chooseProject, seen, send, settled, transcript, world } from './harness.mjs';

test('open Changes mid-argument, follow edits and writes, and discard a failed preview', async t => {
  const w = await world();
  t.after(() => w.close());
  const { provider, project } = w;
  const original = join(project, 'old.txt');
  writeFileSync(original, 'before\n');
  const page = await w.launch();
  await chooseProject(page);
  // Each pause splits the JSON string inside the new text, before the tool can execute.
  const edit = `after\n${'a'.repeat(150)}\nedit tail\n`;
  const write = `brand new\n${'b'.repeat(130)}\nwrite tail\n`;
  provider.push([call('edit_file', { path: 'old.txt', old_string: 'before\n', new_string: edit })], { pauseAt: 'args' });
  provider.push([text('One more file.'), call('write_file', { path: 'new.txt', content: write })], { pauseAt: 'args' });
  provider.push([text('Both saved.')]);
  await send(page, 'Edit and write');
  await provider.waitForPause(1);
  const group = transcript(page).locator('.tool-group.work').last();
  const changes = page.locator('.file-pane .changes');
  await group.locator('.group-diff-stats .plus', { hasText: '+2' }).waitFor();
  assert.equal(await group.locator('.minus').innerText(), '−1');
  await group.locator('.group-summary').click();
  await group.locator('.diff-line.del', { hasText: 'before' }).waitFor();
  await group.locator('.diff-line.add', { hasText: 'after' }).waitFor();
  await group.locator('.group-diff-stats').click();
  await changes.locator('.diff-row.add', { hasText: 'after' }).waitFor();
  assert.equal(await changes.locator('.change-head').isDisabled(), true);
  assert.equal(readFileSync(original, 'utf8'), 'before\n');
  assert.doesNotMatch(await changes.innerText(), /edit tail/);

  provider.release();
  await provider.waitForPause(2);
  await changes.locator('.diff-row.add', { hasText: 'edit tail' }).waitFor();
  await changes.locator('.diff-row.add', { hasText: 'brand new' }).waitFor();
  assert.equal(await changes.locator('.change-file').count(), 2);
  assert.equal(await group.locator('.group-diff-stats .plus').innerText(), '+2');
  await group.locator('.group-summary').click();
  await group.locator('.diff-line.add', { hasText: 'brand new' }).waitFor();
  assert.ok(!existsSync(join(project, 'new.txt')));
  provider.release();
  await seen(page, 'Both saved.');
  await settled(page);
  await changes.locator('.diff-row.add', { hasText: 'write tail' }).waitFor();
  assert.equal(await changes.locator('.change-head:disabled').count(), 0);
  assert.equal(await transcript(page).locator('.changes-pill .plus').innerText(), '+6');
  assert.equal(readFileSync(original, 'utf8'), edit);

  provider.push([call('edit_file', { path: 'old.txt', old_string: 'not found', new_string: `failed preview ${'z'.repeat(180)}` })], { pauseAt: 'args' });
  provider.push([text('Could not edit.')]);
  await send(page, 'Try a missing match');
  await provider.waitForPause(3);
  await group.locator('.group-diff-stats .minus').waitFor();
  assert.doesNotMatch(await changes.innerText(), /failed preview/);
  await group.locator('.work-quick-open[aria-label="View changes"]').click();
  await changes.locator('.diff-row.add', { hasText: 'failed preview' }).waitFor();
  provider.release();
  await seen(page, 'Could not edit.');
  await settled(page);
  await changes.getByText('No changes applied.').waitFor();
  assert.equal(await group.locator('.group-diff-stats').count(), 0);
  assert.equal(await transcript(page).locator('.changes-pill').count(), 1);
  assert.equal(readFileSync(original, 'utf8'), edit);
  w.check();
});

test('large reviews retain wrapped height and selections while paging to the last file', async t => {
  const w = await world();
  t.after(() => w.close());
  const page = await w.launch();
  await chooseProject(page);
  const body = `${'wrapped '.repeat(19)}\n\n${'row\n'.repeat(46)}`.repeat(5);
  w.provider.push(['first', 'second', 'third'].map(path => call('write_file', {
    path: `${path}.txt`, content: `${path} begin\n${body}${path} end\n`,
  })), { delay: 0 });
  w.provider.push([text('Saved all three.')]);
  await send(page, 'Write a long review');
  await seen(page, 'Saved all three.');
  await settled(page);
  await transcript(page).locator('.changes-pill').click();
  const pane = page.locator('.file-pane .changes');
  const first = pane.locator('.diff-text', { hasText: 'first begin' });
  const last = pane.locator('.diff-text', { hasText: 'third end' });
  await first.waitFor();
  const height = await pane.evaluate(el => el.scrollHeight);
  assert.ok(await pane.locator('.diff-row').count() < 250);
  assert.match(await pane.textContent(), /third end/);
  await first.evaluate(el => window.getSelection().selectAllChildren(el));
  await pane.evaluate(el => { el.scrollTop = el.scrollHeight; });
  await last.waitFor({ timeout: 5000 });
  assert.equal(await page.evaluate(() => String(getSelection())), 'first begin');
  await page.evaluate(() => getSelection().removeAllRanges());
  await first.waitFor({ state: 'detached', timeout: 5000 });
  assert.ok(Math.abs(await pane.evaluate(el => el.scrollHeight) - height) <= 1);
  await pane.evaluate(el => { el.scrollTop = 0; });
  await first.waitFor({ timeout: 5000 });
  await last.waitFor({ state: 'detached', timeout: 5000 });
  w.check();
});
