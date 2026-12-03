import test from 'node:test';
import assert from 'node:assert/strict';

import { applyEvent, emptyTranscript, fromSnapshot } from '../app/renderer/src/live.js';
import { displayBlocks, findBlocks, partialArguments, providerFailure, toolStates, toolSummary } from '../app/renderer/src/transcript.js';
import { liveCallStats } from '../app/renderer/src/diffs.js';

const entry = (id, value) => ({ type: 'entry', entry: { id, at: id * 1000, entry: value } });
const user = (text, kind = 'input') => ({ role: 'user', text, kind, batch: 0 });
const assistant = blocks => ({ role: 'assistant', protocol: 'anthropic', model: 'm', stop: 'tool_use', blocks });
const result = (call_id, output, is_error = false) => ({ role: 'tool_result', call_id, name: 'x', output, is_error, batch: 1 });
const run = (events, state = emptyTranscript()) => events.reduce((s, e) => applyEvent(s, e, 5), state);
const kinds = t => displayBlocks({ ...t, loaded: true }).map(b => b.kind);

test('a turn streams, runs a tool and finishes', () => {
  let t = run([{ type: 'turn_start' }, entry(1, user('go')), { type: 'request', number: 1 },
    { type: 'thinking_delta', text: 'hm' }, { type: 'text_delta', text: 'Look' }, { type: 'text_delta', text: 'ing.' },
    { type: 'tool_args_delta', index: 2, name: 'read_file', delta: '{"path": "src/ma' }]);
  assert.equal(t.reply.blocks.length, 3);
  let blocks = displayBlocks(t);
  assert.deepEqual(blocks.map(b => b.kind), ['user', 'thinking', 'text', 'work']);
  assert.equal(blocks[2].text, 'Looking.');
  assert.equal(blocks[3].items[0].calls[0].arguments.path, 'src/ma', 'the file shows while its call is written');
  assert.equal(blocks[3].items[0].calls[0].name, 'read');

  t = run([entry(2, assistant([{ type: 'text', text: 'Looking.' }, { type: 'tool_call', id: 'a', name: 'exec_command', arguments: '{"command":"ls"}' }])),
    { type: 'tool_start', id: 'a', name: 'exec_command', summary: 'ls' }, { type: 'command_output', id: 'a', chunk: 'one\n' }], t);
  assert.equal(t.reply, null);
  assert.equal(toolStates(t).a.status, 'running');
  assert.equal(toolStates(t).a.result.content[0].text, 'one\n');
  assert.ok(!kinds(t).includes('usage'), 'no footer while the turn runs');

  t = run([entry(3, result('a', 'Exit code: 0\n\none\n')), { type: 'turn_end' }], t);
  assert.equal(toolStates(t).a.status, 'done');
  assert.deepEqual(t.tools, {});
  assert.deepEqual(kinds(t), ['user', 'text', 'work', 'usage']);
});

test('stopped and failed steps, notes and cards', () => {
  const t = run([
    entry(1, user('go')),
    entry(2, assistant([
      { type: 'tool_call', id: 'a', name: 'exec_command', arguments: '{"command":"sleep 9"}' },
      { type: 'tool_call', id: 'b', name: 'edit_file', arguments: '{"path":"f","old_string":"a","new_string":"b"}' },
      { type: 'tool_call', id: 'c', name: 'update_plan', arguments: '{"plan":[{"step":"one","status":"in_progress"}]}' },
    ])),
    entry(3, result('a', 'Interrupted by the user; the command was stopped', true)),
    entry(4, result('b', 'old_string was not found', true)),
    entry(5, user('[stopped]', 'interrupted')),
    { type: 'error', text: 'HTTP 401: {"error":{"message":"invalid x-api-key"}}' },
  ]);
  const tools = toolStates(t);
  assert.equal(tools.a.status, 'cancelled');
  assert.equal(tools.b.status, 'error');
  const blocks = displayBlocks(t);
  assert.ok(blocks.some(b => b.kind === 'todos' && b.call.arguments.todos[0].content === 'one'));
  assert.ok(blocks.some(b => b.kind === 'notice' && b.text === 'Interrupted'));
  const failure = blocks.find(b => b.kind === 'error').failure;
  assert.equal(failure.kind, 'auth');
  assert.equal(failure.fix, 'settings');
});

test('a retry drops what was streamed, history replaces everything', () => {
  let t = run([entry(1, user('go')), { type: 'text_delta', text: 'half' }, { type: 'retry', reason: 'x', attempt: 1, max: 3, delay_ms: 5 }]);
  assert.equal(t.reply, null);
  assert.equal(t.retry.attempt, 1);
  t = run([{ type: 'history', entries: [{ id: 9, at: 1, entry: { role: 'user', kind: 'summary', text: 'SUMMARY', batch: 3 } }] }], t);
  assert.deepEqual(kinds(t), ['compaction']);
});

test('a snapshot carries on where it left off', () => {
  const t = fromSnapshot({ seq: 7, live: { entries: [{ id: 1, at: 1, entry: user('hi') }], reply: { started_at: 1, blocks: [{ type: 'text', text: 'par' }] }, tools: {}, queue: { steers: [], followups: ['later'] }, running: true, notes: [] } });
  assert.equal(t.seq, 7);
  assert.equal(run([{ type: 'text_delta', text: 'tial' }], t).reply.blocks[0].text, 'partial');
});

test('helpers', () => {
  assert.deepEqual(partialArguments('{"command": "echo \\"a'), { command: 'echo "a' });
  assert.deepEqual(partialArguments('{"pa'), {});
  assert.equal(providerFailure('HTTP 429: rate_limit_error').kind, 'rate');
  assert.equal(providerFailure('HTTP 400: prompt is too long').fix, 'compact');
  assert.equal(toolSummary([{ name: 'bash', arguments: {} }, { name: 'bash', arguments: {} }, { name: 'read', arguments: { path: 'a/b.rs' } }]), 'Ran 2 commands, read b.rs');
  const t = run([entry(1, user('find the needle'))]);
  assert.deepEqual(findBlocks(displayBlocks(t), {}, 'NEEDLE'), ['u1']);
});

test('streaming write, edit and patch line counts update dynamically', () => {
  const partialWrite = { name: 'write', writing: true, arguments: { path: 'a.rs' }, rawArgs: '{"path":"a.rs","content":"line1\\nline2\\nline3' };
  assert.deepEqual(liveCallStats(partialWrite), { added: 3, removed: 0 });
  const partialEdit = { name: 'edit', writing: true, arguments: { path: 'a.rs' }, rawArgs: '{"path":"a.rs","old_string":"a\\nb\\n","new_string":"a\\nx\\ny\\n' };
  assert.deepEqual(liveCallStats(partialEdit), { added: 2, removed: 1 });
  const patch = { name: 'apply_patch', writing: true, arguments: {}, rawArgs: '{"input":"*** Begin Patch\\n*** Update File: a.rs\\n@@\\n-old1\\n-old2\\n+new1\\n+new2\\n+new3\\n' };
  assert.deepEqual(liveCallStats(patch), { added: 3, removed: 2 });
});
