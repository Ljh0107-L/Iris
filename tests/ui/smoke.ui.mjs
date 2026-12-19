// The whole thing, as a first user would: an empty data folder, a model added
// in the app, code read, a file changed and the tests run, and the conversation continued after a restart.
import test from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

import { call, text, thinking } from './fake-provider.mjs';
import { chooseProject, composer, packaged, seen, send, settled, shots, transcript, world } from './harness.mjs';

test('from an empty data folder: read code, fix it, run the tests, restart and go on', async t => {
  const w = await world({
    config: () => '',
    setup: ({ project }) => {
      writeFileSync(join(project, 'sum.sh'), 'echo $(( $1 - $2 ))\n');
      writeFileSync(join(project, 'test.sh'), '[ "$(sh sum.sh 2 3)" = 5 ] && echo PASS || { echo FAIL; exit 1; }\n');
    },
  });
  t.after(() => w.close());
  let page = await w.launch();
  const { provider } = w;
  t.diagnostic(`app under test: ${packaged}`);

  // First run: nothing is set up, and the app says what to do.
  await page.getByRole('button', { name: 'add a model', exact: true }).click();
  const settings = page.getByRole('dialog', { name: 'Settings' });
  await settings.getByRole('button', { name: 'Add model service' }).click();
  const form = settings.getByRole('form', { name: 'Add a model service' });
  await form.getByRole('textbox', { name: 'Name', exact: true }).fill('fake');
  await form.getByLabel('Base URL').fill(provider.url);
  await form.getByLabel('API key').fill('test-key');
  await form.getByRole('button', { name: 'Add model', exact: true }).click();
  await form.getByLabel('Model ID').fill('fake-model');
  await form.getByLabel('Model protocol').click();
  await page.getByRole('menuitemradio', { name: 'Anthropic', exact: true }).click();
  await form.getByRole('button', { name: 'Add service' }).click();
  await settings.getByRole('listitem', { name: 'fake' }).waitFor();
  await settings.getByRole('button', { name: 'Back to app' }).click();
  // The key is in the Keychain, not in the settings file.
  assert.doesNotMatch(readFileSync(join(w.home, 'config.toml'), 'utf8'), /test-key/);

  await chooseProject(page);

  provider.push([call('grep_files', { pattern: 'echo PASS', glob: '*.sh' }), call('glob_files', { pattern: '*.sh' })]);
  provider.push([thinking('Look first.'), text('Reading the code.'), call('read_file', { path: 'sum.sh' }), call('read_file', { path: 'test.sh' })]);
  provider.push([call('edit_file', { path: 'sum.sh', old_string: '$1 - $2', new_string: '$1 + $2' })]);
  provider.push([call('exec_command', { command: 'sh test.sh' })]);
  provider.push([text('Fixed: the sum subtracted. The test passes now.')]);
  await send(page, 'the test fails, fix it');
  await seen(page, 'The test passes now.');
  await settled(page);
  const search = provider.requests[1].body.messages.at(-1).content;
  assert.match(JSON.stringify(search[0]), /test\.sh:1:.*echo PASS/);
  assert.match(JSON.stringify(search[1]), /sum\.sh\\ntest\.sh/);
  assert.match(readFileSync(join(w.project, 'sum.sh'), 'utf8'), /\$1 \+ \$2/);
  assert.equal(execFileSync('/bin/sh', ['test.sh'], { cwd: w.project, encoding: 'utf8' }).trim(), 'PASS');
  const results = JSON.stringify(provider.requests.at(-1).body.messages.at(-1));
  assert.match(results, /PASS/);
  await shots(page, 'final-done');

  // Everything is inside the data folder given to the app.
  for (const inside of ['sessions', 'run', 'app', 'usage.jsonl']) assert.ok(existsSync(join(w.home, inside)), inside);

  await w.quit();
  page = await w.launch();
  await page.locator('.session-row-main', { hasText: 'the test fails, fix it' }).click();
  await seen(page, 'The test passes now.');
  provider.push([text('I changed minus to plus in sum.sh.')]);
  await send(page, 'what did you change?');
  await seen(page, 'I changed minus to plus');
  await settled(page);
  const history = JSON.stringify(provider.requests.at(-1).body.messages);
  for (const earlier of ['the test fails, fix it', 'Reading the code.', 'PASS', 'what did you change?']) assert.ok(history.includes(earlier), earlier);
  await shots(page, 'final-continued');
  w.check();
});
