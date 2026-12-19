import assert from 'node:assert/strict';
import test from 'node:test';
import { applyEvent, emptyTranscript } from '../../app/renderer/src/conversation/live.js';
import { displayBlocks, liveReview, reviewChanges, reviewTurn, toolStates } from '../../app/renderer/src/conversation/transcript.js';
import { callHunks, changeStats, hunkLabel, hunkLines, liveCallStats } from '../../app/renderer/src/conversation/diffs.js';

const send = (t, ...events) => events.reduce((s, e) => applyEvent(s, e, 10), t);
const entry = (id, entry) => ({ type: 'entry', entry: { id, at: id, entry } });
const user = (id, kind = 'input') => entry(id, { role: 'user', text: 'go', kind });
const start = () => send(emptyTranscript(), { type: 'turn_start' }, user(1));
const delta = (name, delta, index = 0) => ({ type: 'tool_args_delta', name, delta, index });
const commit = (id, name, args) => entry(id, { role: 'assistant', blocks: [
  { type: 'tool_call', id: `c${id}`, name, arguments: JSON.stringify(args) },
] });
const result = (id, output, is_error = false) => entry(id + 1, { role: 'tool_result', call_id: `c${id}`, output, is_error });
function review(t, key = 'changes:1') {
  const turn = reviewTurn(t.entries, key);
  return reviewChanges(turn, liveReview(t, turn));
}
const lastCall = t => displayBlocks(t).findLast(b => b.kind === 'work').items.at(-1).calls.at(-1);

test('partial JSON handles escaped strings, split unicode, reversed argument order and interleaved writes', () => {
  let t = send(start(), delta('edit_file', '{"path":"a","new_string":"\\"yes\\"\\n\\u4'),
    delta('write_file', '{"path":"b","content":"text\\nmore\\', 1));
  assert.deepEqual(review(t).map(changeStats), [{ added: 1, removed: 0 }, { added: 2, removed: 0 }]);
  assert.equal(review(t)[0].hunks[0].newText, '"yes"\n');
  t = send(t, delta('edit_file', 'e2d","old_string":"no'));
  const [edit, write] = review(t);
  assert.deepEqual(hunkLines(edit.hunks[0]), [
    { type: 'del', text: 'no' }, { type: 'add', text: '"yes"' }, { type: 'add', text: '中' },
  ]);
  assert.equal(write.hunks[0], callHunks(lastCall(t))[0], 'pane and inline preview share a hunk');
  assert.ok(!displayBlocks(t).some(b => b.kind === 'changes'));
});

test('a review follows one turn through commit, execution, steering and history replacement', () => {
  const args = { path: 'a', old_string: 'keep\nold\n', new_string: 'keep\nnew\nextra\n' };
  let t = send(start(), delta('edit_file', JSON.stringify(args).slice(0, -6)));
  const key = lastCall(t).turnKey;
  assert.equal(key, 'changes:1');
  assert.equal(review(t, key)[0].hunks[0].streaming, true);
  t = send(t, commit(2, 'edit_file', args));
  assert.equal(review(t, key)[0].hunks[0].preview, true);
  t = send(t, result(2, 'Edited a (1 replacement).'), user(4, 'steer'),
    delta('write_file', '{"path":"b","content":"temporary'));
  assert.deepEqual(review(t, key).map(c => c.path), ['a', 'b']);
  t = send(t, { type: 'retry' });
  assert.deepEqual(review(t, key).map(c => c.path), ['a']);
  t = send(t, { type: 'turn_end' });
  const footer = displayBlocks(t).at(-1);
  assert.equal(footer.key, key);
  assert.deepEqual(footer.changes, review(t, key));
  assert.deepEqual(changeStats(footer.changes[0]), { added: 2, removed: 1 });
  t = send(t, user(5), { type: 'turn_start' }, delta('write_file', '{"path":"c","content":"different'));
  assert.deepEqual(review(t, key), footer.changes);
  assert.deepEqual(review(send(t, { type: 'history', entries: [] }), key), []);
});

test('failed, cancelled and interrupted writes cannot hide successful edits or leave stale hunks', () => {
  const saved = send(start(), commit(2, 'edit_file', { path: 'a', old_string: 'old', new_string: 'new' }), result(2, 'Edited.'));
  const writing = send(saved, delta('write_file', '{"path":"a","content":"draft'));
  assert.equal(review(writing)[0].hunks.length, 2);
  assert.deepEqual(review(send(writing, { type: 'turn_end' })), review(saved));
  for (const error of ['already exists', 'Not run: stopped']) {
    const t = send(writing, commit(4, 'write_file', { path: 'a', content: 'draft' }), result(4, error, true), { type: 'turn_end' });
    const call = lastCall(t), tool = toolStates(t)[call.id];
    assert.equal(liveCallStats(call, tool), null);
    assert.deepEqual(callHunks(call, tool), []);
    assert.deepEqual(review(t), review(saved));
  }
});

test('overwrite shows written content, replace_all shows one example with the actual match count', () => {
  const t = send(start(), commit(2, 'write_file', { path: 'f', content: 'abc\nxyz' }), result(2, 'Overwrote f (2 lines).'),
    commit(4, 'edit_file', { path: 'g', old_string: 'a', new_string: 'b', replace_all: true }),
    result(4, 'Edited g (3 replacements). Note: the file had other changes.'), { type: 'turn_end' });
  const [overwrite, repeated] = review(t);
  assert.deepEqual(changeStats(overwrite), { added: 0, removed: 0, written: 2 });
  assert.deepEqual(hunkLines(overwrite.hunks[0]).map(l => l.type), ['ctx', 'ctx']);
  assert.match(hunkLabel(repeated.hunks[0]), /3 replacements.*one match/);
  assert.deepEqual(changeStats(repeated), { added: 1, removed: 1 });
});

test('large live previews are bounded, and completion counts every line without mounting every row', () => {
  const args = { path: 'a', content: 'more\n'.repeat(30000) };
  const t = send(start(), delta('write_file', JSON.stringify(args).slice(0, -2)));
  const hunk = review(t)[0].hunks[0];
  assert.ok(hunk.truncated && hunk.newText.length < args.content.length);
  assert.ok(hunkLines(hunk).length <= 161);
  const done = send(t, commit(2, 'write_file', args), result(2, 'Created a (30000 lines).'));
  const [change] = review(done);
  assert.equal(changeStats(change).added, 30000);
  assert.equal(hunkLines(change.hunks[0]).at(-1).text, 'Preview truncated');
});

test('large overwrites keep sparse changes exact across duplicate lines, CRLF and final newlines', () => {
  const middle = 'same\r\n'.repeat(600);
  const stats = (oldText, newText) => changeStats({ hunks: [{ oldText, newText }] });
  assert.deepEqual(stats(`old\n${middle}end`, `new\n${middle}end\n`), { added: 2, removed: 2 });
  assert.deepEqual(stats(`x\n${middle}`, `${middle}x\n`), { added: 1, removed: 1 });
  assert.deepEqual(stats(`${middle}a\n`, `${middle}b\n`.repeat(2)), { added: 602, removed: 1 });
  assert.deepEqual(stats('a\n'.repeat(800), 'b\n'.repeat(800)), { added: 800, removed: 800 });
});
