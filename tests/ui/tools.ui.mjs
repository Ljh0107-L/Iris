// The folded line of tool steps.
import test from 'node:test';
import assert from 'node:assert/strict';

import { call, text } from './fake-provider.mjs';
import { composer, seen, send, settled, shots, transcript, world } from './harness.mjs';

test('opening a group keeps its line where it is', async t => {
  const w = await world();
  t.after(() => w.close());
  const page = await w.launch();
  const { provider } = w;
  const long = Array.from({ length: 30 }, (_, i) => `Paragraph ${i} of an answer long enough to scroll.`).join('\n\n');
  provider.push([text(long), ...[1, 2, 3, 4, 5].map(n => call('exec_command', { command: `echo step-${n}`, description: `Print step ${n}` }))]);
  provider.push([text('All printed.')]);
  await send(page, 'print five things');
  await transcript(page).getByText('All printed.').waitFor();
  await settled(page);

  const head = transcript(page).locator('.tool-group-head').last();
  const atEnd = () => page.evaluate(() => { const el = document.querySelector('.transcript'); return el.scrollHeight - el.scrollTop - el.clientHeight < 2; });
  assert.ok(await atEnd());
  const top = async () => (await head.boundingBox()).y;
  const before = await top();
  await head.click();
  await transcript(page).getByText('Print step 3').waitFor();
  // Every frame while what it holds is laid out, and after.
  const seen = await head.evaluate(el => new Promise(resolve => {
    const places = [], began = performance.now();
    const look = () => { places.push(el.getBoundingClientRect().top); if (performance.now() - began < 700) requestAnimationFrame(look); else resolve(places); };
    requestAnimationFrame(look);
  }));
  assert.ok(seen.every(y => Math.abs(y - before) <= 1), `the line moved: ${before} to ${Math.min(...seen)}–${Math.max(...seen)}`);
  // A row opens the same way, to the whole command and what it printed.
  const row = transcript(page).locator('.tool-call-head', { hasText: 'Print step 3' });
  // In the middle of the view, clear of what floats over its foot.
  await row.evaluate(el => el.scrollIntoView({ block: 'center' }));
  await page.waitForTimeout(500);
  const rowBefore = (await row.boundingBox()).y;
  await row.click();
  await transcript(page).locator('.tool-console', { hasText: 'echo step-3' }).waitFor();
  await page.waitForTimeout(500);
  assert.ok(Math.abs((await row.boundingBox()).y - rowBefore) <= 1);
  // Rows below the view are reached again with one press, and following goes on.
  await page.getByRole('button', { name: 'Jump to latest' }).click();
  await page.waitForFunction(() => !document.querySelector('.transcript-follow'));
  await page.waitForTimeout(300);
  assert.ok(await atEnd());
  await shots(page, 'tools-open');
  w.check();
});

test('background commands are listed beside the conversation, and their news starts a turn', async t => {
  const w = await world();
  t.after(() => w.close());
  const page = await w.launch();
  const { provider } = w;
  const background = (command, description) => call('exec_command', { command, description, wait_ms: 250 });
  provider.push([background('echo serving; sleep 600', 'Wait for the long job'), background('sleep 1; echo broke; exit 2', 'Run the broken check')]);
  provider.push([text('Both are running.')]);
  provider.push([text('The check failed.')]);
  await send(page, 'start both');
  await seen(page, 'The check failed.');
  await settled(page);
  await transcript(page).getByRole('button', { name: /Command failed Run the broken check/ }).click();
  await transcript(page).locator('.news-body', { hasText: 'broke' }).waitFor();

  // The details panel starts closed: the title bar says something still runs, and opens it.
  const pill = page.getByRole('button', { name: '1 running' });
  await pill.waitFor();
  await shots(page, 'tools-background-closed');
  await pill.click();
  const tasks = page.getByRole('region', { name: 'Background tasks' });
  const running = tasks.getByRole('button', { name: /^Wait for the long job/ });
  await running.click();
  await tasks.locator('.task-command', { hasText: 'echo serving; sleep 600' }).waitFor();
  await tasks.locator('.task-output', { hasText: 'serving' }).waitFor();
  const finished = tasks.getByRole('button', { name: /1 finished.*1 failed/ });
  await finished.click();
  await tasks.getByRole('button', { name: /^Run the broken check/ }).click();
  await tasks.getByText('exit 2', { exact: true }).waitFor();
  await shots(page, 'tools-background');

  provider.push([text('You stopped it.')]);
  await tasks.getByRole('button', { name: 'Stop Wait for the long job' }).click();
  await seen(page, 'You stopped it.');
  await settled(page);
  await tasks.getByRole('button', { name: /2 finished/ }).waitFor();
  w.check();
});

test('Esc leaves the command running, and nothing starts until you say something', async t => {
  const w = await world();
  t.after(() => w.close());
  const page = await w.launch();
  const { provider } = w;
  provider.push([call('exec_command', { command: 'echo begun; sleep 2; echo done > survived', description: 'Take a while' })]);
  await send(page, 'take your time');
  await transcript(page).getByText('Take a while').first().waitFor();
  await page.waitForTimeout(600);
  await composer(page).press('Escape');
  await transcript(page).getByText('Interrupted', { exact: true }).waitFor();
  await settled(page);
  await page.getByRole('button', { name: 'Conversation details' }).click();
  const tasks = page.getByRole('region', { name: 'Background tasks' });
  await tasks.getByRole('button', { name: /1 finished/ }).waitFor();
  await page.waitForTimeout(1000);
  assert.equal(provider.requests.length, 1, 'a turn started by itself after Esc');

  provider.push([text('It had finished.')]);
  await send(page, 'and now?');
  await seen(page, 'It had finished.');
  await settled(page);
  const sent = JSON.stringify(provider.requests[1].body.messages);
  assert.match(sent, /runs in the background with (?:session ID|id) \d+/);
  assert.match(sent, /news of background tasks/);
  w.check();
});

test('web search counts time while waiting and cache details show exact reads', async t => {
  const w = await world();
  t.after(() => w.close());
  const page = await w.launch();
  const { provider } = w;
  provider.push([call('web_search', { query: 'iris flowers' })]);
  provider.push([], {
    status: 200, pauseAt: 'start', headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ content: [{ type: 'text', text: 'Garden iris' }], usage: { input_tokens: 10 } }),
  });
  provider.push([text('Garden iris found.')], { inputTokens: 43, cachedTokens: 9957 });
  await send(page, 'search');
  await provider.waitForPause(1);
  const elapsed = page.locator('.working-meta', { hasText: 'Web search' });
  await elapsed.waitFor({ timeout: 5000 });
  const first = await elapsed.innerText();
  await page.waitForFunction(before => [...document.querySelectorAll('.working-meta')]
    .some(el => el.innerText.startsWith('Web search') && el.innerText !== before), first, { timeout: 5000 });
  provider.release();
  await seen(page, 'Garden iris found.');
  await settled(page);
  assert.equal(await elapsed.count(), 0);
  await page.getByLabel('Conversation details').click();
  const row = page.locator('.tps-stats > div', { hasText: 'Cache hit' });
  await row.getByText('99.57%', { exact: true }).waitFor({ timeout: 5000 });
  assert.match((await row.getAttribute('title')).replace(/[^0-9]/g, ''), /^995710000/);
});
