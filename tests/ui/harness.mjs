// Drives the packaged Iris.app with an isolated data directory, keychain and
// project, against a local fake model service. Animations stay on.
import { _electron as electron } from 'playwright-core';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, realpathSync, rmSync, writeFileSync } from 'node:fs';
import { connect } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

import { FakeProvider } from './fake-provider.mjs';

export const root = resolve(dirname(fileURLToPath(import.meta.url)), '../..');
/** The packaged app under test. It has a directory of its own, so that a test run never rewrites the app in
    `release/`, which may be in use. IRIS_TEST_APP names another copy, such as the one in the disk image. */
export const packaged = join(process.env.IRIS_TEST_APP || join(root, 'target/ui-app/mac-arm64/Iris.app'), 'Contents/MacOS/Iris');
export const screenshots = join(root, 'target/ui-screenshots');

/** Ends the daemon of one test's data directory, which outlives an app that was killed. */
const stopDaemon = home => new Promise(resolve => {
  const socket = connect(join(home, 'run/irisd.sock'));
  const done = () => { socket.destroy(); resolve(); };
  socket.on('error', done);
  socket.on('close', done);
  socket.on('connect', () => {
    for (const [id, method, params] of [[1, 'hello', { protocol: 1 }], [2, 'shutdown', {}]]) socket.write(`${JSON.stringify({ id, method, params })}\n`);
    setTimeout(done, 1500);
  });
});

export async function world({ config, setup } = {}) {
  assert.ok(existsSync(packaged), 'Package the app first: npm run pack:test');
  // Short, and canonical: Unix socket paths are limited, and the daemon reports real paths.
  const temp = realpathSync(mkdtempSync('/tmp/iris-ui-'));
  const home = join(temp, 'data');
  const project = join(temp, 'project');
  for (const dir of [home, project, join(temp, 'user-home')]) mkdirSync(dir, { recursive: true });
  const provider = await new FakeProvider().start();
  const settings = config ? config(provider) : `default = "fake"
[providers.fake]
protocol = "anthropic"
base_url = "${provider.url}/v1"
model = "fake-model"
api_key = "test-key"

[limits]
retry_base_ms = 20
`;
  writeFileSync(join(home, 'config.toml'), settings);
  setup?.({ temp, home, project });
  const state = { temp, home, project, provider, app: null, page: null, errors: [] };
  const { ELECTRON_RUN_AS_NODE, ...parent } = process.env;
  const environment = {
    ...parent, IRIS_HOME: home, IRIS_TEST: '1', IRIS_KEYCHAIN: join(temp, 'test.keychain'),
    IRIS_TEST_FOLDER: project, IRIS_TEST_DOWNLOADS: join(temp, 'downloads'), SHELL: '/bin/sh',
  };
  state.launch = async ({ width = 1360, height = 860 } = {}) => {
    state.app = await electron.launch({ executablePath: packaged, args: [], env: environment });
    state.page = await state.app.firstWindow();
    state.page.on('pageerror', error => state.errors.push(error.message));
    state.page.on('console', message => { if (message.type() === 'error') state.errors.push(message.text()); });
    await state.app.evaluate(({ BrowserWindow }, size) => { const w = BrowserWindow.getAllWindows()[0]; w.setSize(size.width, size.height); w.center(); }, { width, height });
    await state.page.waitForSelector('.app:not(.loading)', { timeout: 20000 });
    return state.page;
  };
  state.quit = async () => {
    if (!state.app) return;
    const app = state.app;
    state.app = null;
    const closed = app.waitForEvent('close', { timeout: 15000 }).catch(() => {});
    await app.evaluate(({ app }) => { setTimeout(() => app.quit(), 10); }).catch(() => {});
    await closed;
  };
  state.close = async () => {
    // The app this test started, which a failed test may leave refusing to quit.
    const child = state.app?.process();
    await state.quit();
    if (child && child.exitCode === null && child.signalCode === null) child.kill('SIGKILL');
    await stopDaemon(home);
    provider.close();
    // Nothing the test started may stay behind.
    try { execFileSync('pkill', ['-9', '-f', temp]); } catch { /* nothing matched */ }
    rmSync(temp, { recursive: true, force: true });
  };
  state.check = () => {
    assert.deepEqual(provider.violations, []);
    assert.deepEqual(state.errors, []);
  };
  return state;
}

export const composer = page => page.locator('textarea[aria-label="Message"]').last();

/** In a fresh profile the picker opens directly; the shell returns the test project. */
export async function chooseProject(page) {
  await page.getByRole('button', { name: 'Choose Project', exact: true }).click();
  await page.locator('.folder-trigger', { hasText: /^project$/ }).waitFor();
}

export async function send(page, message, key = 'Enter') {
  await composer(page).fill(message);
  await composer(page).press(key);
}

export const transcript = page => page.locator('.transcript-inner');

export async function seen(page, textValue, options = {}) {
  await transcript(page).getByText(textValue, { exact: false }).first().waitFor({ timeout: 15000, ...options });
}

/** No turn is running: the working line and the stop button are gone. */
export async function settled(page) {
  await page.waitForFunction(() => !document.querySelector('.transcript .working') && !document.querySelector('.send-button.stop'), null, { timeout: 20000 });
}

export async function setTheme(page, theme) {
  const current = await page.evaluate(() => document.documentElement.dataset.theme);
  if (current !== theme) await page.locator('.appearance-toggle').click();
  await page.waitForFunction(t => document.documentElement.dataset.theme === t, theme);
}

/** Screenshots of the current view in both themes. */
export async function shots(page, name) {
  mkdirSync(screenshots, { recursive: true });
  const before = await page.evaluate(() => document.documentElement.dataset.theme);
  for (const theme of ['dark', 'light']) {
    await page.evaluate(t => { document.documentElement.dataset.theme = t; }, theme);
    await page.waitForTimeout(350);
    await page.screenshot({ path: join(screenshots, `${name}-${theme}.png`) });
  }
  await page.evaluate(t => { document.documentElement.dataset.theme = t; }, before);
  await layoutProblems(page, name);
  await smallText(page, name);
  await crampedHighlights(page, name);
}

/** Where a box lights up behind a control (hovered or chosen), what is in it keeps clear of its sides. One of
    each kind of control is hovered. */
const MIN_INSET = 6;
export async function crampedHighlights(page, name) {
  const kinds = await page.evaluate(() => {
    const top = document.querySelector('.popover:last-of-type') ?? document.querySelector('.modal, .settings-page-root') ?? document.querySelector('.app');
    const seen = new Map();
    let n = 0;
    for (const el of top.querySelectorAll('button, [role="button"], [role="tab"]')) {
      const box = el.getBoundingClientRect();
      // A square button holding one icon is centred by its own shape.
      if (box.width < 2 || box.height < 2 || (box.width <= 36 && box.height <= 36) || el.disabled) continue;
      const at = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2);
      if (!at || !(el === at || el.contains(at))) continue;
      const kind = `${el.className} ${el.parentElement?.className ?? ''}`;
      if (!seen.has(kind)) { el.dataset.probe = String(++n); seen.set(kind, n); }
    }
    return [...seen.values()];
  });
  const found = [];
  for (const probe of kinds) {
    const target = page.locator(`[data-probe="${probe}"]`);
    const box = await target.boundingBox().catch(() => null);
    if (!box) continue;
    await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
    await page.waitForTimeout(170);
    const result = await target.evaluate((el, min) => {
      const painted = node => {
        const style = getComputedStyle(node);
        const alpha = /rgba?\(([^)]+)\)|\/ ([\d.]+)\)/.exec(style.backgroundColor);
        const parts = alpha?.[1]?.split(',').map(Number);
        const filled = style.backgroundColor !== 'transparent' && !(parts && parts.length === 4 && parts[3] === 0);
        return filled || (parseFloat(style.borderLeftWidth) > 0 && style.borderLeftStyle !== 'none' && !/rgba\(0, 0, 0, 0\)|transparent/.test(style.borderLeftColor));
      };
      if (!painted(el)) return null;
      const frame = el.getBoundingClientRect();
      let left = Infinity, right = -Infinity;
      const take = (rect, from) => {
        let a = rect.left, b = rect.right;
        // Text cut off with an ellipsis ends where its holder does.
        for (let node = from; node && node !== el.parentElement; node = node.parentElement) {
          if (getComputedStyle(node).overflowX !== 'visible') { const clip = node.getBoundingClientRect(); a = Math.max(a, clip.left); b = Math.min(b, clip.right); }
        }
        if (b - a > 1 && rect.height > 1) { left = Math.min(left, a); right = Math.max(right, b); }
      };
      const walker = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
      for (let node = walker.nextNode(); node; node = walker.nextNode()) {
        if (!node.textContent.trim() || getComputedStyle(node.parentElement).visibility === 'hidden') continue;
        const range = document.createRange();
        range.selectNodeContents(node);
        for (const rect of range.getClientRects()) take(rect, node.parentElement);
      }
      for (const icon of el.querySelectorAll('svg')) if (getComputedStyle(icon).opacity !== '0') take(icon.getBoundingClientRect(), icon.parentElement);
      if (left === Infinity) return null;
      const inset = [Math.round(left - frame.left), Math.round(frame.right - right)];
      return Math.min(...inset) < min ? `${el.tagName.toLowerCase()}.${String(el.className).trim().split(/\s+/).join('.')} in .${String(el.parentElement.className).split(' ')[0]}: ${inset[0]}px left, ${inset[1]}px right “${el.textContent.trim().slice(0, 24)}”` : null;
    }, MIN_INSET);
    if (result) found.push(result);
  }
  await page.mouse.move(1, 1);
  await page.evaluate(() => document.querySelectorAll('[data-probe]').forEach(el => delete el.dataset.probe));
  if (process.env.IRIS_LIST_CRAMPED) { for (const line of found) console.log(`CRAMPED ${name} | ${line}`); return; }
  assert.deepEqual(found, [], `${name}: a highlight crowds what is in it`);
}

/** No text smaller than 14px anywhere on screen: the person using Iris finds small print ugly. */
export async function smallText(page, name) {
  const found = await page.evaluate(() => {
    const small = new Map();
    const note = (el, text) => {
      const style = getComputedStyle(el);
      const size = parseFloat(style.fontSize);
      if (size >= 13.95 || !text.trim()) return;
      const box = el.getBoundingClientRect();
      // Text kept for screen readers alone takes no room on screen.
      if (box.width <= 1 || box.height <= 1 || style.visibility === 'hidden') return;
      if (el.closest('.katex, .xterm-helpers, .xterm-char-measure-element, sup, sub')) return;
      const key = `${el.tagName.toLowerCase()}.${String(el.className).split(' ')[0]} ${size}px`;
      if (!small.has(key)) small.set(key, text.trim().slice(0, 30));
    };
    const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
    for (let node = walker.nextNode(); node; node = walker.nextNode()) if (node.parentElement) note(node.parentElement, node.textContent);
    for (const el of document.querySelectorAll('input, textarea, select')) note(el, el.value || el.placeholder || '');
    return [...small].map(([key, text]) => `${key}: ${text}`);
  });
  assert.deepEqual(found, [], `${name}: text smaller than 14px`);
}

/** Controls must not overlap one another. */
export async function layoutProblems(page, name) {
  const overlaps = await page.evaluate(() => {
    const top = document.querySelector('.modal, .settings-page-root') ?? document.querySelector('.app');
    const controls = [...top.querySelectorAll('button, input, textarea, select, [role="button"]')].filter(el => {
      const box = el.getBoundingClientRect();
      const style = getComputedStyle(el);
      if (box.width < 2 || box.height < 2 || style.visibility === 'hidden' || Number(style.opacity) === 0 || style.pointerEvents === 'none') return false;
      // Only what is really on screen, not covered or scrolled out of its container.
      const at = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2);
      return !!at && (el === at || el.contains(at) || at.contains(el));
    });
    const found = [];
    for (let i = 0; i < controls.length; i++) {
      for (let j = i + 1; j < controls.length; j++) {
        const a = controls[i], b = controls[j];
        if (a.contains(b) || b.contains(a)) continue;
        const x = a.getBoundingClientRect(), y = b.getBoundingClientRect();
        const width = Math.min(x.right, y.right) - Math.max(x.left, y.left);
        const height = Math.min(x.bottom, y.bottom) - Math.max(x.top, y.top);
        if (width > 3 && height > 3) found.push(`${a.getAttribute('aria-label') || a.className || a.tagName} over ${b.getAttribute('aria-label') || b.className || b.tagName}`);
      }
    }
    return found;
  });
  assert.deepEqual(overlaps, [], `${name}: controls overlap`);
}
