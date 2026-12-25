// What the agent can do and how you steer it, through the packaged app.
import test from 'node:test';
import assert from 'node:assert/strict';
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

import { call, text } from './fake-provider.mjs';
import { chooseProject, composer, seen, send, settled, shots, transcript, world } from './harness.mjs';

const exec = command => call('exec_command', { command });
// What only a child session's requests carry.
const CHILD = 'You are a child session';
const card = (page, name) => page.getByRole('group', { name });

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

test('an interrupted task list stays behind, and an empty one is taken down', async t => {
  const w = await world();
  t.after(() => w.close());
  const page = await w.launch();
  const { provider } = w;
  const list = transcript(page).getByRole('region', { name: 'Task checklist' });
  const plan = (...steps) => call('update_plan', { plan: steps.map(([step, status]) => ({ step, status })) });
  const kinds = () => transcript(page).locator('.history-virtual-row').evaluateAll(rows => rows.map(row => row.dataset.blockKind));
  // Nothing to compact before a conversation starts: no session is made for it.
  await send(page, '/compact');
  await page.locator('.toast.error', { hasText: 'nothing to compact' }).waitFor();
  assert.equal(await composer(page).inputValue(), '/compact');

  provider.push([plan(['Dig the hole', 'in_progress'], ['Fill it', 'pending'])]);
  provider.push([text('Digging now.')], { pauseAt: 'text' });
  await send(page, 'plant a tree');
  await provider.waitForPause(1);
  await list.getByText('Dig the hole').waitFor();
  await composer(page).press('Escape');
  await transcript(page).getByText('Interrupted', { exact: true }).waitFor();
  await settled(page);
  provider.push([text('I will leave it to you.')], { pauseAt: 'text' });
  await send(page, 'no need, I will do it');
  await provider.waitForPause(2);
  await seen(page, 'I will leave');
  assert.equal(await list.locator('.todo-ring').count(), 0, 'a stopped step does not look under way');
  provider.release();
  await seen(page, 'leave it to you.');
  await settled(page);
  assert.deepEqual((await kinds()).slice(-4), ['todos', 'notice', 'user', 'text']);
  await shots(page, 'stage4-tasks-interrupted');

  // A message into a turn with a list: the agent takes the list down.
  provider.push([plan(['Water the lawn', 'in_progress'])]);
  provider.push([text('Watering.')], { pauseAt: 'text' });
  await send(page, 'water the lawn');
  await provider.waitForPause(3);
  await list.getByText('Water the lawn').waitFor();
  provider.push([plan()]);
  provider.push([text('Left the lawn alone.')]);
  await send(page, 'it rains, drop that');
  await seen(page, 'Left the lawn alone.');
  await settled(page);
  assert.equal(await list.getByText('Water the lawn').count(), 0);
  assert.match(JSON.stringify(provider.requests.at(-2).body.messages), /it rains, drop that.*task list still has unfinished steps/s);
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

test('a child session tree, Map view and quiet timeline', async t => {
  const w = await world();
  t.after(() => w.close());
  const page = await w.launch();
  const { provider } = w;
  await chooseProject(page);
  const menuItems = () => page.locator('.popover .menu-item .menu-label').allTextContents();

  provider.push([call('spawn_session', { title: 'Count the files', prompt: 'Count the files here.' })]);
  provider.push([text('A child session is counting.')]);
  provider.pushFor(CHILD, [exec('ls | wc -l')]);
  provider.pushFor(CHILD, [call('send_message', { to: 'parent', message: 'There are **no** files.' })], { pauseAt: 'start' });
  provider.pushFor(CHILD, [text('Reported.')]);
  await send(page, 'how many files?');
  await provider.waitForPause(1);
  // The parent turn is over while the child works: quiet timeline row appears and sidebar shows root with tree count 2.
  await seen(page, 'A child session is counting.');
  await settled(page);
  const spawnRow = transcript(page).getByRole('button', { name: 'Started Count the files' });
  await spawnRow.getByText('Running').waitFor();
  const background = row => row.evaluate(el => getComputedStyle(el).backgroundColor);
  const clear = 'rgba(0, 0, 0, 0)';
  await spawnRow.hover();
  assert.equal(await background(spawnRow), clear);
  await page.mouse.down();
  assert.notEqual(await background(spawnRow), clear);
  await page.mouse.up();
  const childPanel = page.getByRole('complementary', { name: 'Child session' });
  await childPanel.getByText('Count the files here.').waitFor();
  await childPanel.getByRole('button', { name: 'Count the files' }).waitFor();
  await spawnRow.hover();
  assert.equal(await background(spawnRow), clear, 'resting the pointer must not keep the row filled');
  await childPanel.hover();
  assert.equal(await background(spawnRow), clear, 'an open panel is not a held press');
  await shots(page, 'stage4-child-activity');
  await spawnRow.click();
  await childPanel.waitFor({ state: 'detached' });
  // Only the child is working; the root carries its activity without a counter.
  const rows = page.locator('.sidebar-sessions .session-row');
  assert.equal(await rows.count(), 1);
  assert.equal(await page.locator('.sidebar-sessions .branch-count, .sidebar-nav .nav-pill').count(), 0);
  await rows.first().locator('.session-row-main[aria-busy=true]').waitFor();
  await rows.first().locator('.running-rim').waitFor();
  assert.equal(await rows.first().locator('.row-archive').evaluate(el => getComputedStyle(el).transitionDuration), '0s');

  // Open the Session Map from the sidebar.
  await page.locator('.sidebar-nav').getByRole('button', { name: 'Map' }).click();
  const map = page.getByRole('region', { name: 'Session Map' });
  await map.waitFor();
  await map.locator('.map-node', { hasText: 'how many files?' }).waitFor();
  const childNode = map.locator('.map-node', { hasText: 'Count the files' });
  await childNode.waitFor();
  const rim = childNode.locator('.running-rim');
  await rim.waitFor();
  assert.equal(await rim.evaluate(el => getComputedStyle(el, '::before').animationName), 'rim-sweep');
  assert.equal(await map.locator('.map-edge-base').getAttribute('class'), 'map-edge-base');
  await page.emulateMedia({ reducedMotion: 'reduce' });
  assert.equal(await rim.evaluate(el => getComputedStyle(el, '::before').display), 'none');
  await page.emulateMedia({ reducedMotion: 'no-preference' });
  const bounds = await map.boundingBox();
  await page.mouse.move(bounds.x + 40, bounds.y + 120);
  await page.mouse.down();
  await page.mouse.move(bounds.x + 52, bounds.y + 126);
  await page.mouse.up();
  await page.locator('.map-view.panning').waitFor({ state: 'detached' });
  // A node has three things to do with it, and no more.
  await childNode.hover();
  assert.deepEqual(await childNode.locator('.map-node-actions button').allTextContents(), ['Rename', 'Archive', 'Remove']);
  await shots(page, 'stage4-map');

  // Escape should dismiss the top layer without also exiting Map.
  await page.getByRole('button', { name: 'Settings', exact: true }).click();
  await page.keyboard.press('Escape');
  await page.locator('.settings-page-root').waitFor({ state: 'detached' });
  assert.ok(await map.isVisible());
  await childNode.hover();
  await childNode.getByRole('button', { name: 'Rename', exact: true }).click();
  const renaming = page.getByRole('dialog', { name: 'Rename' });
  await renaming.waitFor();
  await page.keyboard.press('Escape');
  await renaming.waitFor({ state: 'detached' });
  assert.ok(await map.isVisible());
  await childNode.hover();
  await childNode.getByRole('button', { name: 'Rename', exact: true }).click();
  await renaming.getByRole('textbox', { name: 'Title' }).fill('File Counter');
  await shots(page, 'stage4-map-rename');
  await renaming.getByRole('button', { name: /Rename/ }).click();
  await renaming.waitFor({ state: 'detached' });
  const renamed = map.locator('.map-node', { hasText: 'File Counter' });
  await renamed.waitFor();

  // Clicking the child node opens its first-class session with a breadcrumb header and full composer.
  await renamed.click();
  await seen(page, 'Count the files here.');
  const path = page.getByRole('navigation', { name: 'Session path' });
  await path.getByRole('button', { name: 'how many files?' }).waitFor();
  assert.equal(await composer(page).count(), 1);
  for (const gone of ['Edit session', 'Side Chat', 'Share']) assert.equal(await page.getByRole('button', { name: gone }).count(), 0, gone);
  await shots(page, 'stage4-child-session');

  // A fork stands beside what it was made from: under the same parent.
  await page.locator('.title-button').click();
  assert.deepEqual(await menuItems(), ['Rename', 'Fork', 'Remove']);
  await page.locator('.popover').getByText('Fork', { exact: true }).click();
  await page.locator('.title-button', { hasText: 'File Counter (fork)' }).waitFor();
  await path.getByRole('button', { name: 'how many files?' }).waitFor();
  assert.equal(await path.getByRole('button', { name: 'File Counter', exact: true }).count(), 0);
  assert.equal(await rows.count(), 1);
  // Removed, it leaves the conversation it was under on screen.
  await page.locator('.title-button').click();
  await page.locator('.popover').getByText('Remove', { exact: true }).click();
  await page.locator('.modal').getByRole('button', { name: 'Remove' }).click();
  await page.locator('.title-button', { hasText: 'how many files?' }).waitFor();
  await seen(page, 'A child session is counting.');
  // Nothing has come from the child: it has sent nothing yet.
  assert.equal(await transcript(page).getByRole('button', { name: /Received a message/ }).count(), 0);

  // Release the child: it sends its parent a message, which starts a turn there.
  provider.push([text('The child session found none.')]);
  provider.release();
  await seen(page, 'The child session found none.');
  await settled(page);
  const received = transcript(page).getByRole('button', { name: 'Received a message from File Counter' });
  const panel = page.getByRole('complementary', { name: 'Message' });
  await transcript(page).getByRole('button', { name: 'Started File Counter' }).click();
  await childPanel.waitFor();
  await received.click();
  await childPanel.waitFor({ state: 'detached' });
  await panel.locator('.markdown strong', { hasText: 'no' }).waitFor();
  assert.equal(await received.getAttribute('aria-pressed'), 'true');
  assert.equal(await background(received), clear);
  assert.equal(await transcript(page).locator('.markdown strong', { hasText: 'no' }).count(), 0);
  assert.equal(await panel.getByRole('button', { name: 'Copy message' }).count(), 0);
  assert.equal(await transcript(page).getByRole('button', { name: 'Copy reply' }).count(), 0);
  await panel.getByRole('button', { name: 'Close message' }).click();
  await panel.waitFor({ state: 'detached' });
  await received.click();
  await shots(page, 'stage4-message-received');
  // From there to the session that sent it, where the same message is a line of its own.
  await panel.getByRole('button', { name: 'File Counter' }).click();
  await page.locator('.title-button', { hasText: 'File Counter' }).waitFor();
  await panel.waitFor({ state: 'detached' });
  const sent = transcript(page).getByRole('button', { name: 'Sent a message to how many files?' });
  await sent.click();
  await panel.getByText('There are').waitFor();
  await seen(page, 'Reported.');
  await rows.first().locator('.session-row-main[aria-busy=false]').waitFor();
  assert.equal(await rows.first().locator('.running-rim').count(), 0);
  await shots(page, 'stage4-message-sent');
  await path.getByRole('button', { name: 'how many files?' }).click();
  await seen(page, 'The child session found none.');
  await panel.getByText('Received a message from').waitFor();
  await composer(page).press('Escape');
  await panel.waitFor({ state: 'detached' });
  w.check();
});

test('a child that says nothing leaves its parent at rest, and Map nodes are archived and removed', async t => {
  const w = await world();
  t.after(() => w.close());
  const page = await w.launch();
  const { provider } = w;
  await chooseProject(page);

  provider.push([call('spawn_session', { title: 'Silent worker', prompt: 'Do it and tell nobody.' })]);
  provider.push([text('Child session started.')]);
  provider.pushFor(CHILD, [text('Done, and told nobody.')]);
  await send(page, 'start a quiet job');
  await seen(page, 'Child session started.');
  // The child ends its turn without a message: nothing comes to its parent, and no turn starts there.
  await page.waitForFunction(() => !document.querySelector('.sidebar-sessions :is(.row-dot, .running-rim)'));
  await settled(page);
  assert.equal(provider.requests.length, 3);
  await page.waitForTimeout(1500);
  assert.equal(provider.requests.length, 3);
  assert.deepEqual(await transcript(page).locator('.activity-row').evaluateAll(rows => rows.map(row => row.ariaLabel)), ['Started Silent worker']);

  provider.push([call('spawn_session', { title: 'Long job', prompt: 'Do the long job.' })]);
  provider.push([text('Second child started.')]);
  provider.pushFor(CHILD, [exec('sleep 30')]);
  await send(page, 'start a long job');
  await seen(page, 'Second child started.');
  await settled(page);

  assert.equal(await page.locator('.main-head').getByRole('button', { name: /Map/ }).count(), 0);
  await page.keyboard.press('Meta+Shift+m');
  const map = page.getByRole('region', { name: 'Session Map' });
  const node = title => map.locator('.map-node', { hasText: title });
  const act = async (title, name) => { await node(title).hover(); await node(title).getByRole('button', { name, exact: true }).click(); };
  await node('Long job').waitFor();
  assert.equal(await map.locator('.map-node').count(), 3);

  // Archiving one that is working asks first, then takes it off the Map without a word to its parent.
  await act('Long job', 'Archive');
  const asked = page.locator('.modal', { hasText: 'Archive and stop?' });
  await asked.waitFor();
  await shots(page, 'stage4-map-archive');
  await asked.getByRole('button', { name: 'Archive' }).click();
  await node('Long job').waitFor({ state: 'detached' });
  const requests = provider.requests.length;
  await page.getByRole('button', { name: 'Settings', exact: true }).click();
  const settings = page.getByRole('dialog', { name: 'Settings' });
  await settings.locator('.settings-sidebar .nav-item', { hasText: 'Archived chats' }).click();
  await settings.getByRole('listitem', { name: 'Long job' }).waitFor();
  await page.keyboard.press('Escape');
  await settings.waitFor({ state: 'detached' });

  // Remove asks, and takes the node away.
  await act('Silent worker', 'Remove');
  await page.locator('.modal').getByRole('button', { name: 'Remove' }).click();
  await node('Silent worker').waitFor({ state: 'detached' });
  assert.equal(await map.locator('.map-node').count(), 1);
  assert.equal(await page.locator('.sidebar-sessions .branch-count').count(), 0);
  assert.equal(provider.requests.length, requests, 'archiving or removing a child started a turn');

  // Removing the root takes what was archived under it as well.
  await act('start a quiet job', 'Remove');
  await page.locator('.modal').getByText('session under it').waitFor();
  await page.locator('.modal').getByRole('button', { name: 'Remove' }).click();
  await map.getByText('No sessions yet').waitFor();
  await page.getByRole('button', { name: 'Settings', exact: true }).click();
  await settings.locator('.settings-sidebar .nav-item', { hasText: 'Archived chats' }).click();
  await settings.getByText('No archived chats').waitFor();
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

test('the agent can load a skill on demand', async t => {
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
  await composer(page).fill('Write a haiku about rain');
  provider.push([call('skill', { name: 'haiku' })]);
  provider.push([text('Rain on the window.')]);
  await composer(page).press('Enter');
  await seen(page, 'Rain on the window.');
  await settled(page);
  assert.doesNotMatch(JSON.stringify(provider.requests[0].body.messages), /Use five, seven, five/);
  assert.match(JSON.stringify(provider.requests[1].body.messages), /Use five, seven, five/);
  await transcript(page).locator('.user-bubble', { hasText: 'Write a haiku about rain' }).waitFor();
  await transcript(page).getByText('Used skill haiku').waitFor();
  w.check();
});
