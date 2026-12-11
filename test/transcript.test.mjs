import test from 'node:test';
import assert from 'node:assert/strict';

import { Marked } from 'marked';
import { applyEvent, emptyTranscript, fromSnapshot } from '../app/renderer/src/live.js';
import { committedBlocks, displayBlocks, findBlocks, finishDisplayBlocks, partialArguments, providerFailure, toolStates, toolSummary } from '../app/renderer/src/transcript.js';
import { isWideTable, markdownBlocks, tildeCodeFixExtension } from '../app/renderer/src/markdown-blocks.js';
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
  // The ChatGPT plan: its limit and a sign-in that is over each name the one thing that helps.
  const limit = providerFailure('HTTP 429: {"error":{"code":"subscription_sharing_usage_limit_exceeded","message":"limit"}}');
  assert.deepEqual([limit.kind, limit.fix], ['planLimit', 'usage']);
  assert.equal(providerFailure('subscription_sharing_usage_limit_exceeded: limit').kind, 'planLimit');
  assert.equal(providerFailure('You are signed out of ChatGPT. Sign in again in Settings → Models.').fix, 'settings');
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

test('tilde before backtick does not invert subsequent inline codespans or bold', () => {
  const m = new Marked();
  m.setOptions({ gfm: true, breaks: false });
  m.use(tildeCodeFixExtension);

  const sample = '（从原 ~`42 ms` 加速 **`2.0x`**，单样本最大 `28 ms`）；';
  const expected = '<p>（从原 ~<code>42 ms</code> 加速 <strong><code>2.0x</code></strong>，单样本最大 <code>28 ms</code>）；</p>';
  assert.equal(m.parse(sample).trim(), expected);

  // Streaming incremental blocks share the same tokenizer fix.
  const streamed = markdownBlocks(m, sample, null);
  assert.equal(m.Parser.parse(streamed.blocks[0].tokens, m.defaults).trim(), expected);

  // Edge cases: multiple ~`…`, valid GFM strikethrough, code-internal tilde, double backticks, unmatched backtick before del.
  assert.equal(m.parse('从原 ~`42 ms` 到 ~`21 ms`（约 ~`2.0x`）').trim(), '<p>从原 ~<code>42 ms</code> 到 ~<code>21 ms</code>（约 ~<code>2.0x</code>）</p>');
  assert.equal(m.parse('~~`42 ms`~~ and ~a~').trim(), '<p><del><code>42 ms</code></del> and <del>a</del></p>');
  assert.equal(m.parse('`~42 ms` and ``~42``').trim(), '<p><code>~42 ms</code> and <code>~42</code></p>');
  assert.equal(m.parse('`~~del~~').trim(), '<p>`<del>del</del></p>');
});

test('committedBlocks preserves stable block identity while streaming deltas append', () => {
  let t = run([
    entry(1, user('hi')),
    entry(2, assistant([{ type: 'text', text: 'First answer.' }])),
    entry(3, user('next')),
    { type: 'turn_start' },
    { type: 'text_delta', text: 'Hel' },
  ]);
  const tools = toolStates(t);
  const base = committedBlocks(t.entries, t.notes, tools);
  const b1 = finishDisplayBlocks(base, t.reply, t.tools, t.running, tools);
  t = run([{ type: 'text_delta', text: 'lo' }], t);
  const b2 = finishDisplayBlocks(base, t.reply, t.tools, t.running, tools);
  assert.equal(b1[0], b2[0], 'committed user block keeps object identity');
  assert.equal(b1[1], b2[1], 'committed assistant block keeps object identity');
  assert.equal(b2.at(-1).text, 'Hello');
  assert.deepEqual(b2, displayBlocks(t, tools));
});

test('isWideTable marks dense or wide multi-column tables while keeping compact tables narrow', () => {
  const m = new Marked({ gfm: true });
  const tableToken = md => m.lexer(md).find(t => t.type === 'table');
  assert.equal(isWideTable(tableToken('| Key | Value |\n|---|---|\n| a | 1 |')), false);
  assert.equal(isWideTable(tableToken('| 参数 | 类型 | 默认值 |\n|---|---|---|\n| timeout | number | 30000 |')), false);
  assert.equal(isWideTable(tableToken('| A | B | C | D |\n|---|---|---|---|\n| 1 | 2 | 3 | 4 |')), false);
  // Markdown link URLs should not inflate visible cell width.
  assert.equal(isWideTable(tableToken('| A | B | C |\n|---|---|---|\n| [doc](https://example.com/very/long/path/that/is/not/shown/in/cell) | ok | 1 |')), false);
  // Dense 3-column command/result tables break out wider when rows exceed prose width.
  assert.equal(isWideTable(tableToken(
    '| Layer | Command | Result |\n'
    + '|---|---|---|\n'
    + '| Core runtime (with two table layout fixes) | `pytest tests/test_tables.py tests/test_versions.py` | 42 passed (0 failed) |',
  )), true);
  // Wide rows past row 6 are still inspected.
  const rows = Array.from({ length: 8 }, (_, i) => i < 7
    ? '| a | b | c |'
    : '| Core runtime (with two table layout fixes) | `pytest tests/test_tables.py tests/test_versions.py` | 42 passed (0 failed) |');
  assert.equal(isWideTable(tableToken(`| Layer | Command | Result |\n|---|---|---|\n${rows.join('\n')}`)), true);
  assert.equal(isWideTable(tableToken(
    '| Batch | Total Latency | Stage A | Stage B | Stage C | Memory I/O | Queue | Bottleneck |\n'
    + '|---|---|---|---|---|---|---|---|\n'
    + '| `B = 16` | `~120 ms` | `42.5 ms` | `18.2 ms` | `24.0 ms` | `31.4 ms` | `~64 ms` | Sort |',
  )), true);
});

test('toolStates preserves tool result images and toolSummary describes single and multi-image reads', () => {
  const t = run([
    entry(1, user('check the screenshots')),
    entry(2, assistant([
      { type: 'tool_call', id: 'c1', name: 'view_image', arguments: JSON.stringify({ paths: ['shots/a.png', 'shots/b.png'] }) },
      { type: 'tool_call', id: 'c2', name: 'read_file', arguments: JSON.stringify({ path: 'src/app.js' }) },
    ])),
    entry(3, {
      role: 'tool_result',
      call_id: 'c1',
      name: 'view_image',
      output: 'Image: shots/a.png (image/png, 800×600, 12 KB)\nImage: shots/b.png (image/png, 800×600, 14 KB)',
      is_error: false,
      batch: 1,
      images: [
        { media_type: 'image/png', data: 'AAAA', label: 'shots/a.png' },
        { media_type: 'image/png', data: 'BBBB', label: 'shots/b.png' },
      ],
    }),
    entry(4, { role: 'tool_result', call_id: 'c2', name: 'read_file', output: '1\tconst x = 1;', is_error: false, batch: 1 }),
  ]);
  const tools = toolStates(t);
  assert.equal(tools.c1.status, 'done');
  assert.deepEqual(tools.c1.result.images, [
    { data: 'AAAA', mimeType: 'image/png', label: 'shots/a.png' },
    { data: 'BBBB', mimeType: 'image/png', label: 'shots/b.png' },
  ]);
  assert.equal(tools.c2.result.images, undefined);

  assert.equal(toolSummary([{ name: 'view_image', arguments: { path: 'charts/loss.png' } }]), 'Viewed loss.png');
  assert.equal(toolSummary([{ name: 'read', arguments: { path: 'charts/loss.png' } }]), 'Viewed loss.png');
  assert.equal(toolSummary([{ name: 'view_image', arguments: { paths: ['a.png', 'b.png', 'c.png'] } }]), 'Viewed 3 images');
  assert.equal(toolSummary([
    { name: 'read', arguments: { path: 'src/app.js' } },
    { name: 'view_image', arguments: { paths: ['a.png', 'b.png'] } },
  ]), 'Read app.js, viewed 2 images');

  // Completed reads classify by actual returned images (not file extension), and partial view_image uses loaded count.
  assert.equal(toolSummary(
    [{ id: 'r1', name: 'read', arguments: { path: 'screenshot' } }],
    { r1: { status: 'done', result: { content: [], images: [{ data: 'AA', mimeType: 'image/png', label: 'screenshot' }] } } },
  ), 'Viewed screenshot');
  assert.equal(toolSummary(
    [{ id: 'r2', name: 'read', arguments: { path: 'notes.png' } }],
    { r2: { status: 'done', result: { content: [{ type: 'text', text: '1\thello' }] } } },
  ), 'Read notes.png');
  assert.equal(toolSummary(
    [{ id: 'v1', name: 'view_image', arguments: { paths: ['missing.png', 'ok.png'] } }],
    { v1: { status: 'done', result: { content: [], images: [{ data: 'AA', mimeType: 'image/png', label: 'ok.png' }] } } },
  ), 'Viewed ok.png');
});
