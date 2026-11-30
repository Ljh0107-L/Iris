// Stage 3: the workspace around a conversation, through the packaged app.
import test from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

import { text } from './fake-provider.mjs';
import { composer, seen, send, settled, shots, transcript, world } from './harness.mjs';

const PNG = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==';
const git = (cwd, ...args) => execFileSync('git', ['-c', 'user.name=t', '-c', 'user.email=t@t.test', ...args], { cwd, encoding: 'utf8' });

function project(dir) {
  mkdirSync(join(dir, 'src'), { recursive: true });
  mkdirSync(join(dir, '.claude/commands'), { recursive: true });
  writeFileSync(join(dir, 'src/helpers.js'), 'export const answer = 42;\n');
  writeFileSync(join(dir, 'README.md'), '# Sample project\n\nSome words.\n');
  writeFileSync(join(dir, '.claude/commands/review.md'), '---\ndescription: Review one file\nargument-hint: <file>\n---\nReview $ARGUMENTS carefully.\n');
  git(dir, 'init', '-q', '-b', 'main');
  git(dir, 'config', 'user.name', 't');
  git(dir, 'config', 'user.email', 't@t.test');
  git(dir, 'add', '.');
  git(dir, 'commit', '-q', '-m', 'start');
}

async function chooseProject(page) {
  await page.getByRole('button', { name: 'Folder' }).click();
  await page.getByText('Open folder…').click();
}

test('mentions, attachments, commands of yours and slash commands', async t => {
  const w = await world({ setup: ({ project: dir }) => project(dir) });
  t.after(() => w.close());
  const page = await w.launch();
  const { provider } = w;
  await chooseProject(page);

  // @ offers files of the chosen folder before there is a conversation.
  await composer(page).pressSequentially('look at @help');
  await page.getByRole('listbox', { name: 'Files' }).getByText('src/helpers.js').waitFor();
  await shots(page, 'stage3-mention');
  await composer(page).press('Enter');
  assert.equal(await composer(page).inputValue(), 'look at @src/helpers.js ');
  // A picture pasted into the box. The event carries it, so the Mac's clipboard is not touched.
  await composer(page).evaluate((box, data) => {
    const clipboardData = new DataTransfer();
    clipboardData.items.add(new File([Uint8Array.from(atob(data), c => c.charCodeAt(0))], 'pasted.png', { type: 'image/png' }));
    box.dispatchEvent(new ClipboardEvent('paste', { clipboardData, bubbles: true, cancelable: true }));
  }, PNG);
  await page.locator('.attachment.image').waitFor();
  await page.getByRole('button', { name: 'Remove pasted.png' }).click();
  await page.locator('.attachment.image').waitFor({ state: 'detached' });
  // A picture and a file from disk.
  await page.locator('input[aria-label="Attach files"]').setInputFiles([{ name: 'dot.png', mimeType: 'image/png', buffer: Buffer.from(PNG, 'base64') }]);
  await page.locator('.attachment.image').waitFor();
  await page.locator('input[aria-label="Attach files"]').setInputFiles(join(w.project, 'README.md'));
  await page.locator('.attachment.file').waitFor();
  await shots(page, 'stage3-attachments');
  provider.push([text('I see the picture and the file.')]);
  await composer(page).press('Enter');
  await seen(page, 'I see the picture');
  await settled(page);
  const first = provider.requests[0].body.messages[0].content;
  assert.ok(first.some(b => b.type === 'image' && b.source.media_type === 'image/png'));
  assert.match(first.find(b => b.type === 'text').text, /@src\/helpers\.js[\s\S]*Attached files:[\s\S]*README\.md/);
  await transcript(page).locator('.user-images img').waitFor();
  await transcript(page).locator('.user-files').getByText('README.md').waitFor();

  // / lists your commands with the app's; yours is shown as you typed it.
  await composer(page).pressSequentially('/');
  const commands = page.getByRole('listbox', { name: 'Commands' });
  await commands.getByText('/review').waitFor();
  await commands.getByText('/compact').waitFor();
  await shots(page, 'stage3-slash');
  await composer(page).pressSequentially('rev');
  await composer(page).press('Enter');
  assert.equal(await composer(page).inputValue(), '/review ');
  await composer(page).pressSequentially('src/helpers.js');
  provider.push([text('Reviewed.')]);
  await composer(page).press('Enter');
  await seen(page, 'Reviewed.');
  await settled(page);
  await transcript(page).locator('.user-bubble', { hasText: '/review src/helpers.js' }).waitFor();
  assert.match(JSON.stringify(provider.requests.at(-1).body.messages.at(-1)), /Review src\/helpers\.js carefully/);

  // ! runs a command of your own: no request, and the model sees it next time.
  const before = provider.requests.length;
  await composer(page).fill('!echo from-bang; sleep 1; echo and-done');
  await page.getByText('Runs on your machine, without asking.', { exact: false }).waitFor();
  await composer(page).press('Enter');
  await page.getByLabel('Your command').getByText('from-bang').first().waitFor();
  await page.getByLabel('Your command').locator('.tool-output', { hasText: 'and-done' }).waitFor();
  await settled(page);
  assert.equal(provider.requests.length, before);
  await shots(page, 'stage3-bang');
  // Escape stops waiting for a long one, which carries on in the background.
  await send(page, '!echo $$ > bang.pid; sleep 60');
  for (let i = 0; i < 300 && !existsSync(join(w.project, 'bang.pid')); i++) await page.waitForTimeout(25);
  await composer(page).press('Escape');
  await settled(page);
  await page.getByLabel('Your command').last().getByText('Still running in the background').waitFor();
  assert.doesNotThrow(() => process.kill(Number(readFileSync(join(w.project, 'bang.pid'), 'utf8')), 0));
  provider.push([text('Your command printed from-bang.')]);
  await send(page, 'what did my command print?');
  await seen(page, 'Your command printed');
  await settled(page);
  assert.match(JSON.stringify(provider.requests.at(-1).body), /from-bang/);
  w.check();
});

test('the file pane, downloads and the terminal', async t => {
  const w = await world({ setup: ({ project: dir, temp }) => { project(dir); mkdirSync(join(temp, 'downloads')); } });
  t.after(() => w.close());
  const page = await w.launch();
  const { provider, project: dir } = w;
  await chooseProject(page);
  provider.push([{ type: 'call', name: 'edit_file', args: { path: 'src/helpers.js', old_string: '42', new_string: '43' } }]);
  provider.push([text('Changed the answer in [helpers](src/helpers.js).')]);
  await send(page, 'change the answer');
  await seen(page, 'Changed the answer');
  await settled(page);

  // The turn's changes open as a diff; a link opens the file.
  await transcript(page).locator('.changes-pill').click();
  await page.locator('.file-pane .change-file').waitFor();
  await page.locator('.file-pane .change-head').click();
  await page.locator('.file-pane .fp-source', { hasText: 'answer = 43' }).waitFor();
  await transcript(page).getByRole('link', { name: 'helpers' }).click();
  await page.locator('.fp-tab.active', { hasText: 'helpers.js' }).waitFor();
  await page.locator('.file-pane').getByRole('button', { name: 'Toggle file tree' }).click();
  await page.locator('.fp-tree-row', { hasText: 'README.md' }).click();
  await page.locator('.fp-markdown h1', { hasText: 'Sample project' }).waitFor();
  await shots(page, 'stage3-files');
  await page.locator('.file-pane').getByRole('button', { name: 'Download README.md' }).click();
  await page.getByText('Downloaded README.md').waitFor();
  assert.equal(readFileSync(join(w.temp, 'downloads/README.md'), 'utf8'), readFileSync(join(dir, 'README.md'), 'utf8'));

  // The terminal: a real shell in the folder that survives hiding and reloading.
  await page.getByRole('button', { name: 'Terminal', exact: true }).click();
  const shown = () => page.evaluate(() => document.querySelector('.terminal-host')?.irisText() ?? '');
  const expect = async wanted => {
    for (let i = 0; i < 400; i++) { if ((await shown()).includes(wanted)) return; await page.waitForTimeout(25); }
    assert.fail(`the terminal never showed ${wanted}:\n${await shown()}`);
  };
  await page.locator('.terminal-host .xterm-helper-textarea').waitFor({ state: 'attached' });
  await page.waitForTimeout(400);
  await page.keyboard.type('echo term-$((6*7)); pwd\n');
  await expect('term-42');
  await expect('/project');
  await shots(page, 'stage3-terminal');
  await page.getByRole('button', { name: 'Close terminal' }).click();
  await page.getByRole('button', { name: 'Terminal', exact: true }).click();
  await expect('term-42');
  // Escape typed in the terminal goes to the shell, not to the running turn.
  provider.push([text('Still writing this answer.')], { pauseAt: 'text' });
  await send(page, 'keep going');
  await provider.waitForPause(1);
  await page.locator('.terminal-host').click();
  await page.keyboard.press('Escape');
  await page.waitForTimeout(400);
  await page.locator('.send-button.stop').waitFor();
  provider.release();
  await seen(page, 'Still writing this answer.');
  await settled(page);

  await page.reload();
  await page.waitForSelector('.app:not(.loading)');
  await page.locator('.session-row-main', { hasText: 'change the answer' }).click();
  await page.getByRole('button', { name: 'Terminal', exact: true }).click();
  await expect('term-42');
  w.check();
});
