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

test('a child session tree, Map view, quiet timeline, and a goal that carries on until it is reached', async t => {
  const w = await world();
  t.after(() => w.close());
  const page = await w.launch();
  const { provider } = w;
  await chooseProject(page);

  provider.push([call('spawn_session', { title: 'Count the files', prompt: 'Count the files here.' })]);
  provider.push([text('A child session is counting.')]);
  provider.pushFor('You are a child session', [exec('ls | wc -l')]);
  provider.pushFor('You are a child session', [text('There are **no** files.')], { pauseAt: 'start' });
  await send(page, 'how many files?');
  await provider.waitForPause(1);
  // The parent turn is over while the child works: quiet timeline row appears and sidebar shows root with tree count 2.
  await seen(page, 'A child session is counting.');
  await settled(page);
  const spawnRow = transcript(page).locator('.tl-item', { hasText: 'Count the files' });
  await spawnRow.getByText('Spawned').waitFor();
  // Sidebar lists only the root session with a subtree count badge of 2.
  const rows = page.locator('.sidebar-sessions .session-row');
  assert.equal(await rows.count(), 1);
  await rows.first().locator('.branch-count', { hasText: '2' }).waitFor();

  // Open the Session Map from the sidebar.
  await page.locator('.sidebar-nav').getByRole('button', { name: 'Map' }).click();
  const map = page.getByRole('region', { name: 'Session Map' });
  await map.waitFor();
  await map.locator('.map-node', { hasText: 'how many files?' }).waitFor();
  const childNode = map.locator('.map-node', { hasText: 'Count the files' });
  await childNode.waitFor();
  await shots(page, 'stage4-map');

  // Clicking the child node opens its first-class session with a breadcrumb header and full composer.
  await childNode.click();
  await seen(page, 'Count the files here.');
  await page.getByRole('navigation', { name: 'Session path' }).getByRole('button', { name: 'how many files?' }).waitFor();
  assert.equal(await composer(page).count(), 1);
  await shots(page, 'stage4-child-session');

  // Edit title via the header Edit button.
  await page.getByRole('button', { name: 'Edit session' }).click();
  const editDialog = page.getByRole('dialog', { name: 'Edit session' });
  await editDialog.getByRole('textbox', { name: 'Session title' }).fill('File Counter');
  await editDialog.getByRole('button', { name: /Save/ }).click();
  await editDialog.waitFor({ state: 'detached' });
  await page.locator('.title-button', { hasText: 'File Counter' }).waitFor();

  // Navigate back to root via breadcrumb.
  await page.getByRole('navigation', { name: 'Session path' }).getByRole('button', { name: 'how many files?' }).click();
  await seen(page, 'A child session is counting.');

  // Open Requests canvas from sidebar: kernel fallback auto-tracked the running child request.
  await page.locator('.sidebar-nav').getByRole('button', { name: 'Requests' }).click();
  const reqCanvas = page.getByRole('region', { name: 'Requests' });
  await reqCanvas.waitFor();
  const reqCard = reqCanvas.locator('.req-node', { hasText: 'how many files?' });
  await reqCard.waitFor();
  await shots(page, 'stage4-requests');
  await reqCard.click();
  const drawer = page.getByRole('dialog', { name: 'Request details' });
  await drawer.waitFor();
  await drawer.getByRole('button', { name: /Open in chat/ }).click();
  await drawer.waitFor({ state: 'detached' });
  await seen(page, 'A child session is counting.');

  // Open Side Chat: Ask aside (read-only) + Team human chat (0 token).
  provider.pushFor('Read-only side question', [text('Side answer without touching main.')]);
  await page.getByRole('button', { name: 'Side Chat' }).click();
  const sidePane = page.getByRole('complementary', { name: 'Side Chat' });
  await sidePane.waitFor();
  assert.equal(await sidePane.getByRole('button', { name: /Send to main/i }).count(), 0);
  await sidePane.getByLabel('Ask aside').fill('Quick side check?');
  await sidePane.getByLabel('Ask aside').press('Enter');
  await sidePane.getByText('Side answer without touching main.').waitFor();
  await shots(page, 'stage4-side-chat');
  await sidePane.getByRole('tab', { name: 'Team' }).click();
  await sidePane.getByLabel('Message team').fill('@Owner looks good');
  await sidePane.getByLabel('Message team').press('Enter');
  await sidePane.getByText('@Owner').waitFor();
  await sidePane.getByRole('button', { name: 'Close Side Chat' }).click();
  await sidePane.waitFor({ state: 'detached' });

  // Release the child: its report arrives as a quiet timeline row and wakes the parent.
  provider.push([text('The child session found none.')]);
  provider.release();
  await seen(page, 'The child session found none.');
  await settled(page);
  const reportRow = transcript(page).locator('.tl-item', { hasText: 'From' }).filter({ hasText: 'File Counter' });
  await reportRow.locator('.tl-row-main').click();
  await reportRow.locator('.tl-body').getByText('There are').waitFor();
  await shots(page, 'stage4-child-reported');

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

test('a running child session is stopped from the Map and notifies its parent', async t => {
  const w = await world();
  t.after(() => w.close());
  const page = await w.launch();
  const { provider } = w;
  await chooseProject(page);

  provider.push([call('spawn_session', { title: 'Long job', prompt: 'Do the long job.' })]);
  provider.push([text('Child session started.')]);
  // Stopping the child session wakes the parent with a stopped notice.
  provider.push([text('The child session was stopped.')]);
  provider.pushFor('You are a child session', [exec('sleep 30')]);
  await send(page, 'start a long job');
  await seen(page, 'Child session started.');
  await settled(page);

  await page.getByRole('button', { name: 'Open in Map' }).click();
  const map = page.getByRole('region', { name: 'Session Map' });
  const childNode = map.locator('.map-node:not(.is-root)', { hasText: 'Long job' });
  await childNode.waitFor();
  await childNode.hover();
  const stopBtn = childNode.getByRole('button', { name: 'Stop', exact: true });
  await stopBtn.waitFor();
  await shots(page, 'stage4-map-stop');
  // shots() clicks the appearance toggle, moving the pointer off the node; hover again before clicking Stop.
  await childNode.hover();
  await stopBtn.click();
  await childNode.getByRole('button', { name: 'Remove', exact: true }).waitFor({ state: 'attached' });

  // Click the root node to return to the parent session and see its reaction.
  await map.locator('.map-node.is-root', { hasText: 'start a long job' }).click();
  await seen(page, 'The child session was stopped.');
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
