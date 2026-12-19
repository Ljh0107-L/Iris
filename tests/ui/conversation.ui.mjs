// The smallest full loop through the packaged app.
import test from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

import { call, text, thinking } from './fake-provider.mjs';
import { chooseProject, composer, seen, send, settled, shots, transcript, world } from './harness.mjs';

const body = request => JSON.stringify(request.body);

test('a conversation streams, steers, queues, takes back and stops', async t => {
  const w = await world();
  t.after(() => w.close());
  const page = await w.launch();
  const { provider } = w;
  await page.getByText('What can we build today?').waitFor();
  await shots(page, 'stage1-new');

  provider.push([thinking('Let me think about it.'), text('The first answer is being written slowly.')], { pauseAt: 'text' });
  await send(page, 'First question');
  await provider.waitForPause(1);
  await seen(page, 'The first answer');
  await page.locator('.send-button.stop').waitFor();
  await page.locator('.transcript .working').waitFor();
  const thought = transcript(page).locator('.thinking-head').first();
  assert.equal(await thought.evaluate(el => getComputedStyle(el).cursor), 'default');
  await thought.click();
  assert.equal(await thought.getAttribute('aria-expanded'), 'true');
  assert.doesNotMatch(await thought.innerText(), /Let me think about it/);
  await transcript(page).locator('.thinking-body').getByText('Let me think about it.').waitFor();
  await thought.click();
  await page.getByRole('button', { name: 'Settings', exact: true }).click();
  await page.keyboard.press('Escape');
  await page.locator('.settings-page-root').waitFor({ state: 'detached' });
  assert.equal(await page.locator('.send-button.stop').count(), 1, 'Escape closed Settings without stopping the turn');

  // Tab queues; ↑ takes it back for editing; Tab queues it again.
  await send(page, 'queued message', 'Tab');
  await page.getByLabel('Queued message').getByText('queued message').waitFor();
  assert.equal(await composer(page).inputValue(), '');
  await composer(page).press('ArrowUp');
  await page.waitForFunction(() => document.querySelector('textarea[aria-label="Message"]').value === 'queued message');
  // The row goes with the next frame of events, a moment after the text arrives.
  await page.getByLabel('Queued message').waitFor({ state: 'detached' });
  await composer(page).press('End');
  await composer(page).type(' edited');
  await composer(page).press('Tab');
  await page.getByLabel('Queued message').getByText('queued message edited').waitFor();
  assert.equal(provider.requests.length, 1, 'Tab must not interrupt');
  await shots(page, 'stage1-streaming-queued');

  // Enter steers: the reply is cut off and the new message goes out at once.
  provider.push([text('Turning as you asked.')], { pauseAt: 'text' });
  await send(page, 'turn left instead');
  await provider.waitForPause(2);
  await seen(page, 'turn left instead');
  assert.match(body(provider.requests[1]), /turn left instead/);
  assert.match(body(provider.requests[1]), /The first answer/, 'the written text is kept');
  await seen(page, 'The first answer');

  // When the turn ends the queued message goes out by itself.
  provider.push([text('Answer to the queued one.')]);
  provider.release();
  await seen(page, 'Answer to the queued one.');
  await settled(page);
  assert.match(body(provider.requests[2]), /queued message edited/);

  // Escape stops, wherever the focus is.
  provider.push([text('This reply will be stopped half way through.')], { pauseAt: 'text' });
  await send(page, 'Something long');
  await provider.waitForPause(3);
  await seen(page, 'This reply will');
  await page.locator('.transcript').click({ position: { x: 5, y: 5 } });
  await page.keyboard.press('Escape');
  await transcript(page).getByText('Interrupted').waitFor();
  await settled(page);
  assert.equal(await transcript(page).getByText('half way through').count(), 0);
  // A second Escape does nothing, and the next message is accepted at once.
  await page.keyboard.press('Escape');
  provider.push([text('Accepted after the stop.')]);
  await send(page, 'next one');
  await seen(page, 'Accepted after the stop.');
  await settled(page);
  assert.match(body(provider.requests.at(-1)), /interrupted the previous turn/);
  await shots(page, 'stage1-conversation');
  w.check();
});

test('tools show as they run, and stopping leaves a command in the background', async t => {
  const w = await world();
  t.after(() => w.close());
  const page = await w.launch();
  const { provider, project } = w;
  writeFileSync(join(project, 'notes.txt'), 'hello from the project\n');
  await chooseProject(page);

  provider.push([text('Reading first.'), call('read_file', { path: 'notes.txt' }), call('exec_command', { command: 'echo working-on-it; sleep 1; echo done-now' })]);
  provider.push([call('write_file', { path: 'made.txt', content: 'created\n' })]);
  provider.push([text('All three steps are done.')]);
  await send(page, 'Do three things');
  await page.locator('.transcript .working').waitFor();
  await seen(page, 'All three steps are done.');
  await settled(page);
  assert.equal(readFileSync(join(project, 'made.txt'), 'utf8'), 'created\n');
  // Steps fold into one line; opening it shows each, and a command's output.
  const group = transcript(page).locator('.tool-group-head').first();
  assert.equal(await group.evaluate(el => getComputedStyle(el).cursor), 'default');
  await group.click();
  await transcript(page).getByText('notes.txt').first().waitFor();
  assert.equal(await transcript(page).locator('.step-head').first().evaluate(el => getComputedStyle(el).cursor), 'default');
  await transcript(page).locator('.step-head', { hasText: 'echo working-on-it' }).click();
  await transcript(page).locator('.tool-output', { hasText: 'done-now' }).waitFor();
  await shots(page, 'stage1-steps');

  // While the model is still writing a call, the file it is writing shows.
  provider.push([call('write_file', { path: 'half-written.txt', content: 'x'.repeat(300) })], { pauseAt: 'args' });
  await send(page, 'Write a big file');
  await provider.waitForPause(1);
  await transcript(page).getByText('half-written.txt').first().waitFor();
  await composer(page).press('Escape');
  await transcript(page).getByText('Interrupted').waitFor();
  await settled(page);
  assert.ok(!existsSync(join(project, 'half-written.txt')));

  // Stop while a command runs: the turn ends, the command carries on, and no spinner is left.
  provider.push([call('exec_command', { command: 'echo $$ > pid; echo started; sleep 60' })]);
  await send(page, 'Run a long command');
  await page.waitForFunction(() => document.querySelector('.transcript .working') !== null);
  for (let i = 0; i < 200 && !existsSync(join(project, 'pid')); i++) await page.waitForTimeout(25);
  await page.waitForTimeout(300);
  await composer(page).press('Escape');
  await settled(page);
  const pid = Number(readFileSync(join(project, 'pid'), 'utf8'));
  await page.waitForTimeout(700);
  assert.doesNotThrow(() => process.kill(pid, 0), 'Esc ended the command');
  assert.equal(await transcript(page).locator('.shimmer').count(), 0);
  // It is stopped from the list, and that starts no turn after Esc.
  await page.getByRole('button', { name: '1 running' }).click();
  await page.getByRole('region', { name: 'Background tasks' }).getByRole('button', { name: /^Stop / }).click();
  await page.getByRole('region', { name: 'Background tasks' }).getByRole('button', { name: /1 finished/ }).waitFor();
  assert.throws(() => process.kill(pid, 0), 'the command is still running');
  await page.getByRole('button', { name: 'Conversation details' }).click();

  // Stop while waiting to retry.
  provider.pushStatus(529, 'overloaded_error', { 'retry-after': '30' });
  await send(page, 'This will be retried');
  await page.getByText('Retrying · attempt 1').waitFor();
  await shots(page, 'stage1-retry');
  await composer(page).press('Escape');
  await settled(page);
  w.check();
});

test('the picture is complete after the interface reconnects', async t => {
  const w = await world();
  t.after(() => w.close());
  const page = await w.launch();
  const { provider } = w;
  provider.push([text('Part one of a reply, then part two of the reply.'), call('exec_command', { command: 'echo after-reconnect' })], { pauseAt: 'text' });
  provider.push([text('Finished after reconnecting.')]);
  await send(page, 'Start something');
  await provider.waitForPause(1);
  await seen(page, 'Part one');

  // The window reloads: a new interface attaches to the running turn.
  await page.reload();
  await page.waitForSelector('.app:not(.loading)');
  await page.locator('.session-row-main', { hasText: 'Start something' }).click();
  await seen(page, 'Part one');
  await seen(page, 'Start something');
  await page.locator('.send-button.stop').waitFor();

  // The connection to irisd drops: the app says so and attaches again.
  await send(page, 'kept in the queue', 'Tab');
  await page.getByLabel('Queued message').waitFor();
  // Only the bridge this test's app started: another copy of Iris may be in use on this computer.
  execFileSync('pkill', ['-P', String(w.app.process().pid), '-f', 'irisd attach']);
  await page.waitForTimeout(1500);
  await page.waitForFunction(() => !document.querySelector('.conn-banner'), null, { timeout: 15000 });
  await seen(page, 'Part one');
  await page.getByLabel('Queued message').getByText('kept in the queue').waitFor();

  provider.push([text('And the queued one is answered.')]);
  provider.release();
  await seen(page, 'part two of the reply.');
  await seen(page, 'Finished after reconnecting.');
  await seen(page, 'And the queued one is answered.');
  await settled(page);
  // Nothing doubled by the two reconnections.
  assert.equal(await transcript(page).getByText('Start something', { exact: true }).count(), 1);
  assert.equal(await transcript(page).getByText('Part one', { exact: false }).count(), 1);
  w.check();
});
