// The documents must keep saying what is true of the code.
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '../..');
const read = path => readFileSync(join(root, path), 'utf8');

test('the shared Rust test binary includes every integration suite', () => {
  const entry = read('tests/rust/integration.rs');
  for (const file of readdirSync(join(root, 'tests/rust'))) {
    if (file.endsWith('.rs') && file !== 'integration.rs') {
      assert.ok(entry.includes(`mod ${file.slice(0, -3)};`), `register ${file} in tests/rust/integration.rs`);
    }
  }
});

test('every test named in FEATURES.md exists', () => {
  const references = [...read('docs/FEATURES.md').matchAll(/`((?:tests?|src)\/[\w./-]+)::([^`]+)`/g)];
  assert.ok(references.length > 60, `only ${references.length} references found`);
  const missing = references.filter(([, file, name]) => {
    const source = read(file);
    return file.endsWith('.rs') ? !new RegExp(`fn ${name}\\b`).test(source) : !source.includes(`test('${name}'`);
  }).map(([, file, name]) => `${file}::${name}`);
  assert.deepEqual(missing, []);
});

test('the guide covers every settings page', () => {
  const guide = read('docs/GUIDE.md');
  const found = (source, pattern) => [...source.matchAll(pattern)].map(m => m[1]);
  const pages = found(read('app/renderer/src/settings/Settings.jsx'), /\{ id: '[a-z]+', label: '([^']+)'/g);
  assert.ok(pages.length === 3, `${pages}`);
  assert.deepEqual(pages.filter(word => !guide.includes(word)), []);
});

test('nothing of the other agents is left in the app', () => {
  const folders = ['app/main', 'app/renderer/src'];
  const offending = folders.flatMap(folder => readdirSync(join(root, folder), { recursive: true })
    .filter(name => /\.(m?js|jsx|cjs|css)$/.test(name))
    .flatMap(name => read(`${folder}/${name}`).split('\n')
      .map((line, i) => /antigravity|cursor-agent|claude-code|codex-|\.engine\b|engine-|harness|\bPi\b/i.test(line) ? `${folder}/${name}:${i + 1}: ${line.trim().slice(0, 100)}` : null)
      .filter(Boolean)));
  assert.deepEqual(offending, []);
});

test('links to a heading lead to one', () => {
  const slug = heading => heading.toLowerCase().replace(/[^\p{L}\p{N}\s_-]/gu, '').trim().replace(/\s/g, '-');
  const files = ['README.md', ...readdirSync(join(root, 'docs')).map(name => `docs/${name}`)];
  const broken = files.flatMap(file => [...read(file).matchAll(/\]\(([^)\s]*\.md)?#([^)\s]+)\)/g)]
    .filter(([, target, anchor]) => {
      const text = read(target ? join(dirname(file), target) : file);
      return ![...text.matchAll(/^#{1,6} (.+)$/gm)].some(([, heading]) => slug(heading) === anchor);
    })
    .map(([link]) => `${file}: ${link}`));
  assert.deepEqual(broken, []);
});

test('the guide names no feature that was removed', () => {
  const guide = read('docs/GUIDE.md');
  assert.deepEqual(['Requests', 'All | Mine', 'Ultracode'].filter(name => guide.includes(name)), []);
});
