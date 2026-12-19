import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import { Daemon } from '../../app/main/daemon.mjs';
import { parseShellEnv, mergePath } from '../../app/main/shell-env.mjs';
import { openingBounds } from '../../app/main/window-state.mjs';

// A stand-in for `irisd attach` that answers, reports an event and can die.
const STUB = `
process.stdin.setEncoding('utf8');
let buffer = '';
process.stdin.on('data', chunk => {
  buffer += chunk;
  let at;
  while ((at = buffer.indexOf('\\n')) >= 0) {
    const { id, method } = JSON.parse(buffer.slice(0, at));
    buffer = buffer.slice(at + 1);
    if (method === 'die') process.exit(1);
    if (method === 'shutdown') { process.stdout.write(JSON.stringify({ id, result: null }) + '\\n'); process.exit(0); }
    if (method === 'fail') process.stdout.write(JSON.stringify({ id, error: { message: 'no' } }) + '\\n');
    else {
      process.stdout.write('not json\\n');
      process.stdout.write(JSON.stringify({ event: 'sessions', data: [] }) + '\\n');
      process.stdout.write(JSON.stringify({ id, result: { method } }) + '\\n');
    }
  }
});
`;

test('the daemon connection answers, reports errors and comes back after a drop', async t => {
  const dir = mkdtempSync(join(tmpdir(), 'iris-stub-'));
  const stub = join(dir, 'stub.cjs');
  writeFileSync(stub, STUB);
  const daemon = new Daemon({ command: process.execPath, args: [stub] });
  t.after(() => { daemon.disconnect(); rmSync(dir, { recursive: true, force: true }); });
  const events = [];
  daemon.on('event', e => events.push(e.event));
  assert.deepEqual(await daemon.request('ping'), { method: 'ping' });
  assert.ok(events.includes('sessions'));
  await assert.rejects(daemon.request('fail'), /no/);
  const dropped = new Promise(resolve => daemon.once('disconnected', resolve));
  const again = new Promise(resolve => daemon.once('reconnected', resolve));
  await assert.rejects(daemon.request('die'), /stopped/);
  await dropped;
  await again;
  assert.deepEqual(await daemon.request('after'), { method: 'after' });
  await daemon.shutdown();
  await assert.rejects(daemon.request('late'), /quitting/);
});

test('a request that reconnects before the retry timer still restores subscriptions once', async t => {
  const daemon = new Daemon({ command: process.execPath, args: ['-e', STUB] });
  t.after(() => daemon.disconnect());
  let restored = 0;
  daemon.on('reconnected', () => restored++);
  await assert.rejects(daemon.request('die'), /stopped/);
  await Promise.all([daemon.request('ping'), daemon.request('ping')]);
  assert.equal(restored, 1);
  await assert.rejects(daemon.request('invalid', { n: 1n }), /BigInt/);
  assert.equal(daemon.pending.size, 0);
});

test('a missing irisd is reported', async t => {
  const daemon = new Daemon({ command: '/no/such/irisd' });
  t.after(() => daemon.disconnect());
  await assert.rejects(daemon.request('x'), /Could not start irisd/);
});

test('the login shell PATH is read between markers and merged', () => {
  const parsed = parseShellEnv('noise__IRIS_SHELL_ENV__/a/bin:/usr/bin:relative__IRIS_SHELL_ENV__en_US.UTF-8__IRIS_SHELL_ENV__bye');
  assert.deepEqual(parsed, { path: ['/a/bin', '/usr/bin'], lang: 'en_US.UTF-8' });
  assert.equal(parseShellEnv('nothing'), null);
  assert.equal(mergePath(['/a', '/b'], '/b:/c'), '/a:/b:/c');
});

test('a remembered window is kept on a display that is still there', () => {
  const area = { x: 0, y: 0, width: 1920, height: 1080 };
  assert.deepEqual(openingBounds(null, [area]), { x: 320, y: 130, width: 1280, height: 820 });
  const back = openingBounds({ x: 3000, y: 100, width: 1000, height: 700 }, [area]);
  assert.ok(back.x >= 0 && back.x + back.width <= 1920);
  assert.deepEqual(openingBounds({ x: 10, y: 20, width: 1000, height: 700 }, [area]), { x: 10, y: 20, width: 1000, height: 700 });
});
