// Updates: the manifest of the latest release, the download checked against it, and the swap of the app
// once Iris has gone. A local server stands in for GitHub; nothing is opened.
import test from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync, spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import { releaseManifest } from '../../build/release-manifest.mjs';
import { releaseNotes } from '../../build/release-notes.mjs';
import { newer, parseManifest, zipName } from '../../app/main/update-manifest.mjs';
import { Updater } from '../../app/main/updater.mjs';

const sha = data => createHash('sha512').update(data).digest('base64');
const manifest = (version, files) => `version: ${version}\nfiles:\n${files.map(f => `  - url: ${f.url}\n    sha512: ${f.sha512}\n    size: ${f.size}`).join('\n')}\nreleaseDate: 2026-12-01T00:00:00.000Z\n`;

test('versions compare by number, and only the zip for this Mac is taken', () => {
  assert.ok(newer('1.0.10', '1.0.9') && newer('v2.0.0', '1.9.9') && !newer('1.0.0', '1.0.0') && !newer('0.9.0', '1.0.0'));
  const sum = sha(Buffer.from('x'));
  const good = manifest('1.2.3', [{ url: zipName('1.2.3', 'arm64'), sha512: sum, size: 10 }, { url: 'Iris-1.2.3-x64-mac.zip', sha512: sum, size: 10 }]);
  const latest = parseManifest(good, 'arm64');
  assert.equal(latest.url, 'https://github.com/Ljh0107-L/Iris/releases/download/v1.2.3/Iris-1.2.3-arm64-mac.zip');
  assert.equal(latest.size, 10);
  assert.throws(() => parseManifest(good, 'x64'), /no update for x64/);
  assert.throws(() => parseManifest(manifest('1.2', [{ url: 'a', sha512: sum, size: 1 }])), /no valid version/);
  assert.throws(() => parseManifest(manifest('1.2.3', [{ url: '../../evil.zip', sha512: sum, size: 1 }])), /must list/);
  assert.throws(() => parseManifest(manifest('1.2.3', [{ url: zipName('1.2.3', 'arm64'), sha512: 'abc', size: 1 }])), /checksum/);
  assert.throws(() => parseManifest(manifest('1.2.3', [{ url: zipName('1.2.3', 'arm64'), sha512: sum, size: 0 }])), /size/);
});

test('the manifest the release writes is the one the app reads', t => {
  const dir = mkdtempSync(join(tmpdir(), 'iris-release-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const zip = Buffer.from('a zip of the app');
  writeFileSync(join(dir, zipName('1.0.0', 'arm64')), zip);
  writeFileSync(join(dir, 'Iris-1.0.0-arm64.dmg'), 'not listed');
  const latest = parseManifest(releaseManifest(dir, '1.0.0'), 'arm64');
  assert.deepEqual([latest.version, latest.size, latest.sha512], ['1.0.0', zip.length, sha(zip)]);
  assert.throws(() => releaseManifest(mkdtempSync(join(tmpdir(), 'iris-empty-')), '1.0.0'), /No zip/);
});

async function release(t, { version, zip, sizeDelta = 0, failFirst = 0 }) {
  let failures = failFirst;
  const server = createServer((request, response) => {
    if (failures > 0) { failures--; response.writeHead(504).end(); return; }
    if (request.url === '/latest-mac.yml') {
      response.end(manifest(version, [{ url: zipName(version, 'arm64'), sha512: sha(zip), size: zip.length + sizeDelta }]));
    } else if (request.url === `/download/v${version}/${zipName(version, 'arm64')}`) response.end(zip);
    else response.writeHead(404).end();
  });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  t.after(() => server.close());
  const base = `http://127.0.0.1:${server.address().port}`;
  // Downloads go where the manifest says, which is GitHub: the test sends them here instead.
  return (url, options) => fetch(url.replace('https://github.com/Ljh0107-L/Iris/releases', base).replace(/^https?:\/\/127\.0\.0\.1:\d+\/latest\//, `${base}/`), options);
}

function fixture(t) {
  const dir = mkdtempSync(join(tmpdir(), 'iris-update-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const app = version => {
    const bundle = join(dir, `build-${version}`, 'Iris.app');
    mkdirSync(join(bundle, 'Contents'), { recursive: true });
    writeFileSync(join(bundle, 'Contents', 'version'), version);
    return bundle;
  };
  const installed = app('1.0.0');
  const target = join(dir, 'Applications', 'Iris.app');
  mkdirSync(join(dir, 'Applications'));
  execFileSync('/bin/mv', [installed, target]);
  const next = app('1.1.0');
  execFileSync('/usr/bin/ditto', ['-c', '-k', '--keepParent', next, join(dir, 'next.zip')]);
  return { dir, target, zip: readFileSync(join(dir, 'next.zip')) };
}

const updater = (f, fetchFn, extra = {}) => new Updater({
  fetch: fetchFn, version: '1.0.0', bundle: f.target, cacheDir: join(f.dir, 'updates'), arch: 'arm64',
  manifestUrl: 'http://127.0.0.1:1/latest/latest-mac.yml', socket: join(f.dir, 'irisd.sock'), open: 'true', retryMs: 5, ...extra,
});

test('a newer release is downloaded, checked, and swapped in once Iris has gone', async t => {
  const f = fixture(t);
  const seen = [];
  const u = updater(f, await release(t, { version: '1.1.0', zip: f.zip, failFirst: 1 }), { send: status => seen.push(status.state) });
  const status = await u.check({ manual: true });
  assert.equal(status.state, 'ready', status.message);
  assert.equal(status.version, '1.1.0');
  assert.deepEqual([...new Set(seen)], ['checking', 'downloading', 'ready']);

  // The swap waits for the process it was given: a stand-in for Iris.
  const iris = spawn('/bin/sleep', ['1']);
  const began = Date.now();
  await u.install({ pid: iris.pid });
  assert.equal(readFileSync(join(f.target, 'Contents', 'version'), 'utf8'), '1.0.0', 'swapped while Iris still ran');
  // The new app is in place before the old one is removed: wait for both.
  const version = () => { try { return readFileSync(join(f.target, 'Contents', 'version'), 'utf8'); } catch { return null; } };
  for (let i = 0; i < 100 && (version() !== '1.1.0' || existsSync(`${f.target}.old`)); i++) await new Promise(r => setTimeout(r, 50));
  assert.equal(readFileSync(join(f.target, 'Contents', 'version'), 'utf8'), '1.1.0');
  assert.ok(Date.now() - began >= 900);
  assert.ok(!existsSync(`${f.target}.old`));
});

test('the same version is current, and a download that does not match is refused', async t => {
  const f = fixture(t);
  const current = updater(f, await release(t, { version: '1.0.0', zip: f.zip }));
  assert.equal((await current.check({ manual: true })).state, 'current');

  const wrong = updater(f, await release(t, { version: '1.1.0', zip: f.zip, sizeDelta: 3 }));
  const refused = await wrong.check({ manual: true });
  assert.equal(refused.state, 'error');
  assert.match(refused.message, /not the size/);
  // A check nobody asked for keeps quiet about it.
  const quiet = updater(f, await release(t, { version: '1.1.0', zip: f.zip, sizeDelta: 3 }));
  assert.equal((await quiet.check()).state, 'idle');

  const missing = updater(f, async () => new Response('', { status: 404 }));
  assert.match((await missing.check({ manual: true })).message, /HTTP 404/);
  await assert.rejects(missing.install(), /no update ready/);
});

test('stopping periodic updates cancels the initial check too', t => {
  t.mock.timers.enable({ apis: ['setTimeout', 'setInterval'] });
  const dir = mkdtempSync(join(tmpdir(), 'iris-timers-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  let calls = 0;
  const u = updater({ dir }, async () => { calls++; return new Response('', {status: 404}); });
  u.start();
  u.stop();
  t.mock.timers.tick(7 * 60 * 60 * 1000);
  assert.equal(calls, 0);
});

test('a release carries the notes of its version, and there are notes for this one', () => {
  const changelog = readFileSync(new URL('../../CHANGELOG.md', import.meta.url), 'utf8');
  const { version } = JSON.parse(readFileSync(new URL('../../package.json', import.meta.url), 'utf8'));
  assert.match(releaseNotes(changelog, version), /^\S/);
  assert.throws(() => releaseNotes(changelog, '0.0.1'), /no section for 0\.0\.1/);
  assert.equal(releaseNotes('# C\n\n## 2.0.0\n\n- b\n\n## 1.0.0\n\n- a\n', '1.0.0'), '- a\n');
});
