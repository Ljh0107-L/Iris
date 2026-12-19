import test from 'node:test';
import assert from 'node:assert/strict';
import { readPreview, shouldAutoRefreshPreview } from '../../app/renderer/src/files/file-preview-view.js';
import { loadMarkdownImages, markdownTarget } from '../../app/renderer/src/files/markdown-files.js';

test('preview falls back to a directory only when indicated, preserving the read error', async () => {
  const calls = [];
  const api = async (method, { path }) => {
    calls.push(method);
    if (path === 'file') return { kind: 'text' };
    if (path === 'dir') {
      if (method === 'files.list') return { entries: [] };
      throw new Error('Not a regular file');
    }
    throw new Error(method === 'files.read' ? "Error invoking remote method 'read': Error: denied" : 'list failed');
  };
  assert.deepEqual(await readPreview(api, 1, 'file'), { file: { kind: 'text' } });
  assert.deepEqual(await readPreview(api, 1, 'dir'), { dirListing: { entries: [] } });
  assert.deepEqual(await readPreview(api, 1, 'missing'), { error: 'denied' });
  assert.deepEqual(await readPreview(api, 1, 'missing/'), { error: 'denied' });
  assert.deepEqual(calls, ['files.read', 'files.read', 'files.list', 'files.read', 'files.read', 'files.list']);
  for (const kind of ['text', 'binary', 'image']) {
    assert.equal(shouldAutoRefreshPreview({ kind, truncated: true }, false), kind === 'image');
    assert.equal(shouldAutoRefreshPreview({ kind, truncated: true }, true), true);
  }
});

test('Markdown links take precedence over nested badges and images, including blocked links', () => {
  const nodes = { 'img[data-preview-path]': { dataset: { previewPath: 'image.png' } } };
  const resolve = () => markdownTarget({ closest: selector => nodes[selector] }, '/project/docs/readme.md');
  assert.equal(resolve().preview, true);
  nodes['[data-path]'] = { dataset: { path: 'src', kind: 'folder' } };
  assert.equal(resolve().dir, true);
  for (const href of ['../one%20file.ts:2#L7', 'file:///project/one%20file.ts:2#L7']) {
    nodes.a = { getAttribute: () => href };
    assert.deepEqual(resolve(), { kind: 'file', path: '/project/one file.ts', line: 7, fragment: 'L7', link: true });
  }
  nodes.a = { getAttribute: () => 'file://remote/path' };
  assert.deepEqual(resolve(), { kind: 'blocked', link: true });
});

test('Markdown images share a read per batch and ignore results after cleanup', async () => {
  const images = [new EventTarget(), new EventTarget()];
  for (const img of images) img.dataset = { previewPath: 'same.png' };
  const root = { querySelectorAll: selector => selector === 'img' ? images : [] };
  let reads = 0;
  const read = async () => ({ kind: 'image', dataUrl: `image-${++reads}` });
  const dispose = loadMarkdownImages(root, read);
  await new Promise(setImmediate);
  assert.deepEqual(images.map(img => img.src), ['image-1', 'image-1']);
  dispose();
  loadMarkdownImages(root, read)();
  await new Promise(setImmediate);
  assert.deepEqual(images.map(img => img.src), ['image-1', 'image-1']);
});
