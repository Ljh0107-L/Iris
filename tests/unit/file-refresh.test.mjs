import test from 'node:test';
import assert from 'node:assert/strict';
import { changedFiles, fileRefresh } from '../../app/renderer/src/files/file-refresh.js';
import { readPreview, shouldAutoRefreshPreview } from '../../app/renderer/src/files/file-preview-view.js';

const cwd = '/project';
const call = (id, name, args) => ({ type: 'tool_call', id, name, arguments: JSON.stringify(args) });
const reply = (...blocks) => ({ id: 1, entry: { role: 'assistant', blocks } });
const result = (id, name, is_error = false) => ({ id: id + 1, entry: { role: 'tool_result', name, call_id: id, is_error } });
const listing = (...names) => ({ entries: names.map(name => ({ dir: true, name })) });

test('read-only results do not invalidate previews or listings, or inspect old history', () => {
  const old = { id: 0, get entry() { throw new Error('read historical content'); } };
  let entries = [old];
  for (const name of [...Array(8).fill('read_file'), 'view_image', 'grep_files', 'glob_files', 'web_search', 'web_fetch', 'list_tasks']) {
    const next = [...entries, result(entries.length, name)];
    assert.equal(changedFiles(entries, next, cwd).size, 0);
    entries = next;
  }
});

test('correlates committed results across batches and targets the file and affected parents', () => {
  const pending = [reply(call(1, 'read_file', {}), call(2, 'write_file', { path: './src/new/../lib/a.js' }),
    call(3, 'edit_file', { path: '/project/docs/info.md' }), call(4, 'edit_file', { path: 'failed.js' }))];
  assert.equal(changedFiles([], pending, cwd).size, 0);
  const before = [...pending, result(1, 'read_file')];
  const after = [...before, result(2, 'write_file'), result(3, 'edit_file'), result(4, 'edit_file', true)];
  const paths = changedFiles(before, after, cwd);
  assert.deepEqual(paths, new Set(['/project/src/lib/a.js', '/project/docs/info.md']));
  const change = fileRefresh(paths, cwd);
  assert.ok(change.file('src/lib/a.js'));
  assert.ok(change.file('/project/docs/info.md'));
  assert.ok(!change.file('unrelated.txt'));
  assert.ok(change.directory('src/lib', listing()));
  assert.ok(change.directory('src', listing()), 'new child folder');
  assert.ok(!change.directory('src', listing('lib')));
  assert.ok(!change.directory('', listing('src', 'docs')));
  assert.ok(!change.directory('doc', listing()));
  assert.equal(changedFiles(after, after.map(row => ({ ...row })), cwd).size, 0);
});

test('patches include both sides of a move, without mistaking added text for a header', () => {
  const input = `*** Begin Patch
*** Update File: old.txt
*** Move to: dir/new.txt
*** Delete File: gone.txt
*** Add File: added.txt
+*** Add File: not-a-path
*** End Patch`;
  const rows = [reply(call(1, 'apply_patch', { input })), result(1, 'apply_patch')];
  assert.deepEqual(changedFiles([], rows, cwd), new Set(['/project/old.txt', '/project/dir/new.txt', '/project/gone.txt', '/project/added.txt']));
});

test('linked Markdown images refresh independently of their document, including missing images', () => {
  const root = { querySelectorAll: selector => {
    assert.equal(selector, 'img[data-preview-path]');
    return [{ hidden: true, dataset: { previewPath: '/project/docs/plot 1.svg' } }, { dataset: { previewPath: '~/chart.png' } }];
  } };
  const change = fileRefresh(new Set(['/project/docs/plot 1.svg']), cwd);
  assert.ok(!change.file('docs/report.md'));
  assert.ok(change.images(root));
  assert.ok(!fileRefresh(new Set(['/project/plot 1.svg']), cwd).images(root));
  assert.ok(fileRefresh(new Set(['/home/chart.png']), cwd, '/home').images(root));
});

test('shell, unknown or unparseable writes, and both forms of rewind invalidate conservatively', () => {
  for (const row of [result(1, 'exec_command', true), result(1, 'mcp__custom'), result(1, 'write_file'),
    { entry: { role: 'user', kind: 'shell' } }, { entry: { role: 'user', kind: 'task' } },
    { entry: { role: 'user', kind: 'notice', text: '[The user put these files back to an earlier state. Read them again before relying on their contents.]' } }]) {
    assert.equal(changedFiles([], [row], cwd), null);
  }
  assert.equal(changedFiles([], [reply(call(1, 'apply_patch', {})), result(1, 'apply_patch')], cwd), null);
  assert.equal(changedFiles([reply()], [], cwd), null);
  assert.equal(changedFiles([reply()], [result(2, 'read_file')], cwd), null);
  const manual = fileRefresh(null, cwd, '', true);
  assert.ok(manual.directory('src') && manual.file('large.txt') && manual.images());
  assert.ok(shouldAutoRefreshPreview({ kind: 'text', truncated: true }, manual.manual));
});

test('refreshing an open directory lists it directly and handles replacement by a file', async () => {
  const calls = [];
  const api = async method => {
    calls.push(method);
    if (calls.length === 2) throw new Error('not a directory');
    return method === 'files.list' ? listing('src') : { kind: 'text' };
  };
  assert.deepEqual(await readPreview(api, 1, 'dir', true), { dirListing: listing('src') });
  assert.deepEqual(await readPreview(api, 1, 'dir', true), { file: { kind: 'text' } });
  assert.deepEqual(calls, ['files.list', 'files.list', 'files.read']);
});
