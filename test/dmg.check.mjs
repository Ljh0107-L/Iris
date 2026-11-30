// Checks the disk image: what is in it, and a first run of the app inside it.
// The image is mounted without opening a Finder window. Run: npm run test:dmg
import test from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { existsSync, mkdtempSync, readdirSync, rmdirSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');

test('the disk image holds a signed arm64 app that works from an empty data folder', () => {
  const image = readdirSync(join(root, 'release')).find(name => name.endsWith('-arm64-mac.dmg'));
  assert.ok(image, 'Build it first: npm run dist');
  const mount = mkdtempSync(join(tmpdir(), 'iris-dmg-'));
  execFileSync('hdiutil', ['attach', '-nobrowse', '-readonly', '-mountpoint', mount, join(root, 'release', image)], { stdio: 'ignore' });
  try {
    const app = join(mount, 'Iris.app');
    execFileSync('codesign', ['--verify', '--deep', '--strict', app]);
    for (const binary of ['Contents/MacOS/Iris', 'Contents/Resources/irisd']) {
      assert.match(execFileSync('file', [join(app, binary)], { encoding: 'utf8' }), /Mach-O 64-bit executable arm64/, binary);
    }
    for (const arch of ['x86_64', 'aarch64']) {
      const build = join(app, `Contents/Resources/remote/irisd-linux-${arch}`);
      if (existsSync(build)) assert.match(execFileSync('file', [build], { encoding: 'utf8' }), /ELF 64-bit.*statically linked/);
      else console.warn(`this image has no irisd for Linux ${arch}`);
    }
    const run = spawnSync(process.execPath, ['--test', '--test-timeout=150000', join(root, 'test/ui/final.ui.mjs')], { env: { ...process.env, IRIS_TEST_APP: app }, stdio: 'inherit' });
    assert.equal(run.status, 0, 'the first run failed in the app from the image');
  } finally {
    execFileSync('hdiutil', ['detach', mount], { stdio: 'ignore' });
    rmdirSync(mount);
  }
});
