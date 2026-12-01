// Stage 4: what the agent can do and how you steer it, through the packaged app.
import test from 'node:test';
import assert from 'node:assert/strict';
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

import { call, text } from './fake-provider.mjs';
import { composer, seen, send, settled, shots, transcript, world } from './harness.mjs';

const exec = command => call('exec_command', { command });
const card = (page, name) => page.getByRole('group', { name });

async function chooseProject(page) {
  await page.getByRole('button', { name: 'Folder' }).click();
  await page.getByText('Open folder…').click();
}

test('a question and the task list, with nothing to allow first', async t => {
  const w = await world();
  t.after(() => w.close());
  const page = await w.launch();
  const { provider } = w;
  await chooseProject(page);
  assert.equal(await page.getByRole('button', { name: 'Permission mode' }).count(), 0);

  provider.push([
    call('update_plan', { plan: [{ step: 'Choose a name', status: 'in_progress' }, { step: 'Write the file', status: 'pending' }] }),
    call('ask_user', { questions: [{ header: 'Name', question: 'What should the heading say?', options: [{ label: 'Notes', description: 'Plain' }, { label: 'Journal' }] }] }),
  ]);
  provider.push([call('write_file', { path: 'notes.txt', content: 'Journal\n' }), exec('echo ran > ran.txt')]);
  provider.push([text('Written.')], { pauseAt: 'start' });
  await send(page, 'add a notes file');
  const question = card(page, 'Question from Iris');
  await question.getByText('What should the heading say?').waitFor();
  await shots(page, 'stage4-question');
  await question.getByRole('button', { name: /Journal/ }).click();
  await provider.waitForPause(1);
  // The edit and the command ran at once.
  assert.equal(readFileSync(join(w.project, 'notes.txt'), 'utf8'), 'Journal\n');
  assert.equal(readFileSync(join(w.project, 'ran.txt'), 'utf8'), 'ran\n');
  await transcript(page).getByRole('region', { name: 'Task checklist' }).getByText('Choose a name').waitFor();
  await transcript(page).locator('.ask-block').getByText('Journal').waitFor();
  await shots(page, 'stage4-tasks');
  provider.release();
  await seen(page, 'Written.');
  await settled(page);
  assert.match(JSON.stringify(provider.requests.at(-1).body.messages), /Q: What should the heading say\?\\nA: Journal/);
  w.check();
});

test('going back restores the conversation and the files', async t => {
  const w = await world({ setup: ({ project }) => writeFileSync(join(project, 'a.txt'), 'before\n') });
  t.after(() => w.close());
  const page = await w.launch();
  const { provider } = w;
  await chooseProject(page);
  const read = name => readFileSync(join(w.project, name), 'utf8');

  provider.push([text('Hello.')]);
  await send(page, 'hello');
  await seen(page, 'Hello.');
  await settled(page);
  provider.push([call('read_file', { path: 'a.txt' }), call('edit_file', { path: 'a.txt', old_string: 'before', new_string: 'after' }), call('write_file', { path: 'b.txt', content: 'new\n' })]);
  provider.push([text('Changed both.')]);
  await send(page, 'change the files');
  await seen(page, 'Changed both.');
  await settled(page);
  writeFileSync(join(w.project, 'b.txt'), 'edited by hand\n');

  const message = transcript(page).locator('.user-row', { hasText: 'change the files' });
  await message.hover();
  await message.getByRole('button', { name: 'Go back to here' }).click();
  const dialog = page.getByRole('dialog', { name: 'Go back to before this message' });
  await dialog.getByRole('list', { name: 'Files that would change' }).getByText('a.txt').waitFor();
  await dialog.getByText('Changed since by someone else').waitFor();
  await shots(page, 'stage4-rewind');
  // Cancelling changes nothing.
  await dialog.getByRole('button', { name: 'Cancel' }).click();
  assert.equal(read('a.txt'), 'after\n');
  await message.hover();
  await message.getByRole('button', { name: 'Go back to here' }).click();
  await dialog.getByRole('button', { name: 'Conversation and files' }).click();
  await dialog.waitFor({ state: 'detached' });
  await message.waitFor({ state: 'detached' });
  assert.equal(read('a.txt'), 'before\n');
  assert.ok(!existsSync(join(w.project, 'b.txt')));
  assert.equal(await composer(page).inputValue(), 'change the files');
  await transcript(page).getByText('Hello.').waitFor();
  provider.push([text('Fresh answer.')]);
  await composer(page).press('Enter');
  await seen(page, 'Fresh answer.');
  await settled(page);
  assert.doesNotMatch(JSON.stringify(provider.requests.at(-1).body.messages), /Changed both/);
  w.check();
});

test('a subagent, and a goal that carries on until it is reached', async t => {
  const w = await world();
  t.after(() => w.close());
  const page = await w.launch();
  const { provider } = w;
  await chooseProject(page);

  provider.push([call('spawn_agent', { description: 'Count the files', prompt: 'Count the files here.' })]);
  provider.push([text('A subagent is counting.')]);
  provider.pushFor('You are a subagent', [exec('ls | wc -l')]);
  provider.pushFor('You are a subagent', [text('There are **no** files.')], { pauseAt: 'start' });
  await send(page, 'how many files?');
  await provider.waitForPause(1);
  // The turn is over while the subagent works: it is in the title bar and on its card.
  await seen(page, 'A subagent is counting.');
  await settled(page);
  const agent = transcript(page).getByRole('region', { name: 'Subagent: Count the files' });
  await agent.getByText('Running ls | wc -l').waitFor();
  // A tab for it beside the conversation's own, as a terminal has for its shells.
  const tabs = page.getByRole('tablist', { name: 'Conversation and subagents' });
  const own = tabs.getByRole('tab', { name: /^Count the files/ });
  const main = tabs.getByRole('tab', { name: /^how many files/ });
  assert.equal(await tabs.getByRole('tab').count(), 2);
  // A running agent tab carries its own stop button; the close X appears only after it ends.
  const tabStop = tabs.getByRole('button', { name: 'Stop subagent Count the files' });
  await tabStop.waitFor();
  assert.equal(await tabs.getByRole('button', { name: 'Close tab Count the files' }).count(), 0);
  await shots(page, 'stage4-tabs');
  await own.click();
  await seen(page, 'Count the files here.');
  await transcript(page).locator('.tool-group-head').first().waitFor();
  await page.getByRole('status').getByText('general subagent · Working').waitFor();
  assert.equal(await composer(page).count(), 0);
  await shots(page, 'stage4-subagent');
  // Escape goes back to the conversation.
  await page.keyboard.press('Escape');
  await seen(page, 'A subagent is counting.');
  assert.equal(await main.getAttribute('aria-selected'), 'true');

  // Its report starts a turn without anything from the user.
  provider.push([text('The subagent found none.')]);
  provider.release();
  await seen(page, 'The subagent found none.');
  await settled(page);
  const news = transcript(page).getByRole('button', { name: /Subagent reported/ });
  await news.waitFor();
  // Its card opens the same tab, where the whole of its conversation is.
  await agent.getByRole('button').first().click();
  await seen(page, 'There are');
  await page.getByRole('status').getByText('general subagent · Reported').waitFor();
  assert.equal(await own.getAttribute('aria-selected'), 'true');
  await shots(page, 'stage4-subagent-reported');
  // A finished one's tab can be closed; with none left the title is back, and the card reopens it.
  await own.hover();
  await tabs.getByRole('button', { name: 'Close tab Count the files' }).click();
  await tabs.waitFor({ state: 'detached' });
  await seen(page, 'The subagent found none.');
  await agent.getByRole('button').first().click();
  await tabs.getByRole('tab', { name: /^Count the files/ }).waitFor();
  await main.click();
  await seen(page, 'The subagent found none.');

  // Round one, an automatic round two held mid-reply, then pause and resume.
  provider.push([exec('echo one >> work')]);
  provider.push([text('Half way.')]);
  provider.push([text('Thinking about the rest of it now.')], { pauseAt: 'text' });
  await send(page, '/goal two lines in work');
  await provider.waitForPause(2);
  const bar = page.getByRole('status', { name: 'Goal' });
  await bar.getByText('Working · round 2').waitFor();
  await shots(page, 'stage4-goal');
  await composer(page).press('Escape');
  await settled(page);
  await bar.getByText('Paused').waitFor();
  assert.match(await bar.locator('.goal-state').getAttribute('title'), /You stopped the turn/);

  provider.push([exec('echo two >> work'), call('update_goal', { status: 'complete', summary: 'work has two lines' })]);
  provider.push([text('Both lines are there.')]);
  await bar.getByRole('button', { name: 'Resume' }).click();
  await seen(page, 'Both lines are there.');
  await settled(page);
  await bar.getByText('Reached').waitFor();
  assert.equal(readFileSync(join(w.project, 'work'), 'utf8'), 'one\ntwo\n');
  await bar.getByRole('button', { name: 'Clear goal' }).click();
  await bar.waitFor({ state: 'detached' });
  w.check();
});

test('a running subagent is stopped from its tab', async t => {
  const w = await world();
  t.after(() => w.close());
  const page = await w.launch();
  const { provider } = w;
  await chooseProject(page);

  provider.push([call('spawn_agent', { description: 'Long job', prompt: 'Do the long job.' })]);
  provider.push([text('Subagent started.')]);
  // Stopping the agent tells the parent and starts a turn of its own.
  provider.push([text('The subagent was stopped.')]);
  provider.pushFor('You are a subagent', [exec('sleep 30')]);
  await send(page, 'start a long job');

  const tabs = page.getByRole('tablist', { name: 'Conversation and subagents' });
  const stop = tabs.getByRole('button', { name: 'Stop subagent Long job' });
  await stop.waitFor();
  await shots(page, 'stage4-tab-stop');
  await stop.click();
  // The tab leaves Running: the stop button is replaced by the close X (it is
  // opacity 0 until the tab is hovered, so wait for it in the DOM).
  await tabs.getByRole('button', { name: 'Close tab Long job' }).waitFor({ state: 'attached' });
  await stop.waitFor({ state: 'detached' });
  await seen(page, 'The subagent was stopped.');
  await settled(page);
  w.check();
});

const MCP = `#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\\([0-9]*\\).*/\\1/p')
  case "$line" in
    *'"method":"initialize"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-06-18","capabilities":{}}}\\n' "$id" ;;
    *'"method":"tools/list"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"lookup","inputSchema":{"type":"object"}}]}}\\n' "$id" ;;
    *'"method":"tools/call"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"found it"}]}}\\n' "$id" ;;
  esac
done
`;

test('a skill is offered after a slash, and the agent can load one itself', async t => {
  const w = await world({
    setup: ({ project }) => {
      mkdirSync(join(project, '.agents/skills/haiku'), { recursive: true });
      writeFileSync(join(project, '.agents/skills/haiku/SKILL.md'), '---\nname: haiku\ndescription: Write a haiku\n---\nUse five, seven, five.\n');
    },
  });
  t.after(() => w.close());
  const page = await w.launch();
  const { provider } = w;
  await chooseProject(page);
  await composer(page).pressSequentially('/hai');
  await page.getByRole('listbox', { name: 'Commands' }).getByText('Write a haiku').waitFor();
  await composer(page).press('Tab');
  await composer(page).pressSequentially('about rain');
  provider.push([call('skill', { name: 'haiku' })]);
  provider.push([text('Rain on the window.')]);
  await composer(page).press('Enter');
  await seen(page, 'Rain on the window.');
  await settled(page);
  assert.match(JSON.stringify(provider.requests[0].body.messages), /Use five, seven, five/);
  await transcript(page).locator('.user-bubble', { hasText: '/haiku about rain' }).waitFor();
  await transcript(page).getByText('Used skill haiku').waitFor();
  w.check();
});
