// Checks the disk image: what is in it, and a first run of the app inside it.
// The image is mounted without opening a Finder window. Run: npm run test:dmg
import test from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, rmdirSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import pkg from '../../package.json' with { type: 'json' };

const root = resolve(dirname(fileURLToPath(import.meta.url)), '../..');

test('the disk image holds a signed arm64 app that works from an empty data folder', () => {
  const image = join(root, 'target/dmg-test', `Iris-${pkg.version}-arm64-mac.dmg`);
  const mount = mkdtempSync(join(tmpdir(), 'iris-dmg-'));
  execFileSync('hdiutil', ['attach', '-nobrowse', '-readonly', '-mountpoint', mount, image], { stdio: 'ignore' });
  try {
    const app = join(mount, 'Iris.app');
    execFileSync('codesign', ['--verify', '--deep', '--strict', app]);
    for (const binary of ['Contents/MacOS/Iris', 'Contents/Resources/irisd']) {
      assert.match(execFileSync('file', [join(app, binary)], { encoding: 'utf8' }), /Mach-O 64-bit executable arm64/, binary);
    }
    // Inheriting NODE_TEST_CONTEXT makes Node skip the nested suite and still exit 0.
    const { NODE_TEST_CONTEXT, ...env } = process.env;
    execFileSync(process.execPath, ['--test', '--test-timeout=150000', join(root, 'tests/ui/smoke.ui.mjs')], {
      env: { ...env, IRIS_TEST_APP: app }, stdio: 'inherit',
    });
  } finally {
    execFileSync('hdiutil', ['detach', mount], { stdio: 'ignore' });
    rmdirSync(mount);
  }
});
