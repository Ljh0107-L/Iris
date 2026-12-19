import assert from 'node:assert/strict';
import { writeFileSync } from 'node:fs';
import { join } from 'node:path';
import test from 'node:test';
import { call, text } from './fake-provider.mjs';
import { chooseProject, seen, send, settled, transcript, world } from './harness.mjs';

test('Changes compares overwrites and repeated edits with their own rewind copies', async t => {
  const w = await world({ setup: ({ project }) => {
    writeFileSync(join(project, 'a.txt'), 'same\nold line\n');
    writeFileSync(join(project, 'b.txt'), 'old a\nold b\n');
  } });
  t.after(() => w.close());
  const page = await w.launch();
  await chooseProject(page);
  w.provider.push([call('read_file', { path: 'a.txt' })]);
  w.provider.push([
    call('write_file', { path: 'a.txt', mode: 'replace', content: 'same\nnew line\n' }),
    call('edit_file', { path: 'b.txt', old_string: 'old', new_string: '$&', replace_all: true }),
  ]);
  w.provider.push([text('Saved both files.')]);
  await send(page, 'Update both files');
  await seen(page, 'Saved both files.');
  await settled(page);
  const pill = transcript(page).locator('.changes-pill');
  await transcript(page).locator('.tool-group-head').last().click({ timeout: 5000 });
  await transcript(page).locator('.step-stats[title="View changes"]').first().click({ timeout: 5000 });
  const review = page.locator('.file-pane .changes');
  await review.locator('.diff-row.del', { hasText: 'old line' }).waitFor({ timeout: 5000 });
  await review.locator('.diff-row.add', { hasText: '$& b' }).waitFor({ timeout: 5000 });
  assert.equal(await pill.locator('.plus').innerText(), '+3');
  assert.equal(await pill.locator('.minus').innerText(), '−3');
  assert.equal(await review.locator('.diff-row.add').count(), 3);
  assert.equal(await review.locator('.diff-row.del').count(), 3);
  assert.doesNotMatch(await review.innerText(), /original contents unavailable|showing one match/);
  w.check();
});
