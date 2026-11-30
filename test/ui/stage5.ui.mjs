// Stage 5: conversations on an SSH host, through the packaged app, against a
// temporary SSH server on this computer.
import test from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

import { call, text } from './fake-provider.mjs';
import { composer, seen, send, settled, shots, transcript, world } from './harness.mjs';
import { sshHost } from './sshd.mjs';

const exec = command => call('exec_command', { command });
const until = async (check, what) => {
  for (let i = 0; i < 300; i++) {
    if (check()) return;
    await new Promise(resolve => setTimeout(resolve, 100));
  }
  throw new Error(`timed out: ${what}`);
};

// The temporary host signs in as this user, so it must be given a data folder of its own: the dialog has
// no field for one, and the default would be this user's real ~/.iris.
async function addHost(page, ssh, route) {
  await page.evaluate(params => window.iris.invoke('hosts.add', params), { name: 'testbox', directory: ssh.data, route });
  await page.getByRole('button', { name: 'Settings' }).click();
  const settings = page.getByRole('dialog', { name: 'Settings' });
  await settings.getByRole('button', { name: 'SSH hosts' }).click();
  const row = settings.getByRole('listitem', { name: 'testbox' });
  await row.getByRole('status').filter({ hasText: /^Ready/ }).waitFor({ timeout: 60000 });
  return { settings, row };
}

test('connections are added from the SSH configuration or by hand, switched off and removed', async t => {
  const ssh = await sshHost();
  const w = await world({ env: { IRIS_SSH_CONFIG: ssh.config } });
  t.after(async () => { await w.close(); ssh.close(); });
  const page = await w.launch();
  await page.getByRole('button', { name: 'Settings' }).click();
  const settings = page.getByRole('dialog', { name: 'Settings' });
  await settings.getByRole('button', { name: 'SSH hosts' }).click();
  await shots(page, 'stage5-no-hosts');
  await settings.getByRole('button', { name: 'Add an SSH connection' }).click();
  const dialog = page.getByRole('dialog', { name: 'Add SSH connection' });
  await dialog.getByText('testbox').waitFor();
  await dialog.getByLabel('Search hosts').fill('dead');
  assert.equal(await dialog.getByText('testbox').count(), 0);
  await shots(page, 'stage5-add-from-config');
  // Only the host nothing answers on is connected from here: see addHost.
  await dialog.getByText('deadbox').click();
  await dialog.getByRole('button', { name: 'Add', exact: true }).click();
  await dialog.waitFor({ state: 'detached' });
  const dead = settings.getByRole('listitem', { name: 'deadbox' });
  await dead.getByRole('button', { name: 'Retry' }).waitFor({ timeout: 30000 });
  assert.match(await dead.getByRole('status').innerText(), /refused|connect/i);

  await settings.getByRole('button', { name: 'Add an SSH connection' }).click();
  await dialog.getByRole('button', { name: 'Add manually' }).click();
  await dialog.getByLabel('SSH host').fill('bad host;rm');
  await dialog.getByRole('button', { name: 'Add', exact: true }).click();
  await dialog.getByRole('alert').getByText('Enter a host like user@example.com').waitFor();
  await dialog.getByLabel('SSH host').fill('nobody@127.0.0.1');
  assert.equal(await dialog.getByRole('alert').count(), 0);
  await dialog.getByLabel('Name').fill('by hand');
  await dialog.getByLabel('Port').fill('1');
  await dialog.getByLabel('SSH key').fill('/tmp/no-such-key');
  await shots(page, 'stage5-add-manually');
  await dialog.getByRole('button', { name: 'Add', exact: true }).click();
  await dialog.waitFor({ state: 'detached' });
  const manual = settings.getByRole('listitem', { name: 'by-hand' });
  await manual.getByRole('button', { name: 'Retry' }).waitFor({ timeout: 30000 });
  const saved = JSON.parse(readFileSync(join(w.home, 'hosts.json'), 'utf8')).find(h => h.name === 'by-hand');
  assert.deepEqual([saved.address, saved.port, saved.identity_file], ['nobody@127.0.0.1', 1, '/tmp/no-such-key']);
  await shots(page, 'stage5-failed-hosts');
  for (const name of ['by-hand', 'deadbox']) {
    await settings.getByRole('button', { name: `More for ${name}` }).click();
    await page.locator('.popover .menu-item', { hasText: 'Remove' }).click();
    await page.getByRole('dialog', { name: `Remove ${name}?` }).getByRole('button', { name: 'Remove' }).click();
    await settings.getByRole('listitem', { name }).waitFor({ state: 'detached' });
  }
  w.errors.splice(0);
});

async function openRemoteFolder(page, path) {
  await page.getByRole('button', { name: 'Machine' }).click();
  await page.locator('.popover .menu-item', { hasText: 'testbox' }).click();
  await page.getByRole('button', { name: 'Folder' }).click();
  await page.getByText('Open folder…').click();
  const dialog = page.getByRole('dialog', { name: 'Open a folder on testbox' });
  await dialog.getByLabel('Folder path').fill(path);
  await dialog.getByRole('button', { name: 'Go' }).click();
  await dialog.getByRole('listitem').filter({ hasText: 'reports' }).waitFor();
  return dialog;
}

test('a conversation on a host: connect, pick a folder, work, attach a file and lose the line', async t => {
  const ssh = await sshHost();
  const w = await world({ env: { IRIS_SSH_CONFIG: ssh.config } });
  t.after(async () => { await w.close(); ssh.close(); });
  const page = await w.launch();
  const { provider } = w;

  const { settings, row } = await addHost(page, ssh, 'auto');
  await row.getByRole('status').filter({ hasText: 'models via this Mac' }).waitFor();
  // Switched off and on again from its card.
  await row.getByRole('switch', { name: 'Use testbox' }).click();
  await row.getByText('Turned off').waitFor();
  await row.getByRole('switch', { name: 'Use testbox' }).click();
  await row.getByRole('status').filter({ hasText: /^Ready/ }).waitFor({ timeout: 60000 });
  assert.ok(existsSync(join(ssh.data, 'bin/irisd')));
  await shots(page, 'stage5-hosts');
  await settings.getByRole('button', { name: 'Back to app' }).click();

  const dialog = await openRemoteFolder(page, ssh.project);
  await shots(page, 'stage5-folder');
  await dialog.getByRole('button', { name: 'Open this folder' }).click();
  assert.match(await page.getByRole('button', { name: 'Folder' }).innerText(), /project/);
  assert.match(await page.getByRole('button', { name: 'Machine' }).innerText(), /testbox/);

  provider.push([exec('pwd > where.txt; echo on the host')]);
  provider.push([text('I looked around the host.')]);
  await send(page, 'look around');
  await seen(page, 'I looked around the host.');
  await settled(page);
  assert.equal(readFileSync(join(ssh.project, 'where.txt'), 'utf8').trim(), ssh.project);
  await page.locator('.group-env', { hasText: 'testbox' }).waitFor();
  // The files shown are the host's.
  await page.getByRole('button', { name: 'Files', exact: true }).click();
  await page.locator('.fp-tree-row', { hasText: 'where.txt' }).waitFor();
  await shots(page, 'stage5-conversation');
  await page.getByRole('button', { name: 'Files', exact: true }).click();

  // A file from this computer is copied to the host.
  const local = join(w.project, 'brief.txt');
  writeFileSync(local, 'from the Mac\n');
  await page.locator('input[aria-label="Attach files"]').setInputFiles(local);
  await page.locator('.attachment.file').waitFor();
  provider.push([text('Got the file.')]);
  await send(page, 'read this');
  await seen(page, 'Got the file.');
  await settled(page);
  const sent = JSON.stringify(provider.requests.at(-1).body.messages.at(-1));
  const there = /- (\/[^"\\]*brief\.txt)/.exec(sent)?.[1];
  assert.ok(there?.startsWith(ssh.data), sent);
  assert.equal(readFileSync(there, 'utf8'), 'from the Mac\n');

  // The network goes away during a command, and comes back.
  provider.push([exec('sleep 4; echo survived > survived.txt')]);
  provider.push([text('The command came through.')]);
  await send(page, 'something slow');
  await seen(page, 'sleep 4');
  ssh.cut();
  const banner = page.locator('.conn-banner', { hasText: 'testbox' });
  await banner.getByText('Reconnecting to testbox').waitFor();
  assert.ok(await composer(page).isDisabled());
  await page.locator('.session-row.offline').waitFor();
  await shots(page, 'stage5-reconnecting');
  await ssh.start();
  await banner.waitFor({ state: 'detached', timeout: 40000 });
  await seen(page, 'The command came through.', { timeout: 40000 });
  await settled(page);
  assert.ok(existsSync(join(ssh.project, 'survived.txt')));
  // The key never reached the host's disk.
  const found = (() => { try { return execFileSync('grep', ['-rl', '--exclude-dir=bin', 'test-key', ssh.data], { encoding: 'utf8' }); } catch { return ''; } })();
  assert.equal(found, '');
  w.check();
});

test('work on a host goes on after the app quits, and is there on return', async t => {
  const ssh = await sshHost();
  const w = await world({ env: { IRIS_SSH_CONFIG: ssh.config } });
  t.after(async () => { await w.close(); ssh.close(); });
  let page = await w.launch();
  const { provider } = w;
  const { settings, row } = await addHost(page, ssh, 'direct');
  assert.equal((await row.getByRole('status').innerText()).trim(), 'Ready');
  await settings.getByRole('button', { name: 'Back to app' }).click();
  const dialog = await openRemoteFolder(page, ssh.project);
  await dialog.getByRole('button', { name: 'Open this folder' }).click();

  provider.push([exec('sleep 3; echo done > done.txt')]);
  provider.push([text('Finished while you were away.')]);
  await send(page, 'a long job');
  await seen(page, 'sleep 3');
  await w.quit();
  // Quitting asked nothing: only work on this Mac would stop.
  assert.ok(!existsSync(join(ssh.project, 'done.txt')));
  await until(() => existsSync(join(ssh.project, 'done.txt')) && provider.script.length === 0, 'the host to finish');

  page = await w.launch();
  await page.locator('.session-row-main', { hasText: 'a long job' }).click({ timeout: 40000 });
  await seen(page, 'Finished while you were away.', { timeout: 40000 });
  await settled(page);
  await page.locator('.conn-banner').waitFor({ state: 'detached' });
  w.check();
});
