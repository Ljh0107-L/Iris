// The documents must keep saying what is true of the code.
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const read = path => readFileSync(join(root, path), 'utf8');

test('every test named in FEATURES.md exists', () => {
  const references = [...read('docs/FEATURES.md').matchAll(/`((?:tests?|src)\/[\w./-]+)::([^`]+)`/g)];
  assert.ok(references.length > 60, `only ${references.length} references found`);
  const missing = references.filter(([, file, name]) => {
    const source = read(file);
    return file.endsWith('.rs') ? !new RegExp(`fn ${name}\\b`).test(source) : !source.includes(`test('${name}'`);
  }).map(([, file, name]) => `${file}::${name}`);
  assert.deepEqual(missing, []);
});

test('the guide covers every settings page and built-in command', () => {
  const guide = read('docs/GUIDE.md');
  const found = (source, pattern) => [...source.matchAll(pattern)].map(m => m[1]);
  const pages = found(read('app/renderer/src/Settings.jsx'), /\{ id: '[a-z]+', label: '([^']+)'/g);
  const commands = found(read('app/renderer/src/composer-menus.js'), /\{ name: '([a-z]+)'/g).map(name => `/${name}`);
  assert.ok(pages.length === 3, `${pages}`);
  // The app's built-in slash commands are deliberately just these two; every
  // other action has a button or a settings page.
  assert.deepEqual(commands, ['/compact', '/goal']);
  assert.deepEqual([...pages, ...commands].filter(word => !guide.includes(word)), []);
});

test('nothing of the other agents is left in the app', () => {
  const folders = ['app/main', 'app/renderer/src'];
  const offending = folders.flatMap(folder => readdirSync(join(root, folder))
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
