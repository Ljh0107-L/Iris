import test from 'node:test';
import assert from 'node:assert/strict';

import { Marked } from 'marked';
import { applyBatch, applyEvent, emptyTranscript, fromSnapshot, modelQuietMs } from '../../app/renderer/src/conversation/live.js';
import {
  commandOf, committedBlocks, displayBlocks, findBlocks, finishDisplayBlocks, finishedTools, listsAtTurnEnd,
  partialArguments, providerFailure, questionAnswers, streamBlocks, toolStates, toolSummary,
} from '../../app/renderer/src/conversation/transcript.js';
import { isWideTable, markdownBlocks, tildeCodeFixExtension } from '../../app/renderer/src/markdown-blocks.js';
import { changeStats, hunkLines, liveCallStats } from '../../app/renderer/src/conversation/diffs.js';

const entry = (id, value) => ({ type: 'entry', entry: { id, at: id * 1000, entry: value } });
const user = (text, kind = 'input') => ({ role: 'user', text, kind, batch: 0 });
const assistant = blocks => ({ role: 'assistant', protocol: 'anthropic', model: 'm', stop: 'tool_use', blocks });
const result = (call_id, output, is_error = false) => ({ role: 'tool_result', call_id, name: 'x', output, is_error, batch: 1 });
const run = (events, state = emptyTranscript()) => events.reduce((s, e) => applyEvent(s, e, 5), state);
const kinds = t => displayBlocks({ ...t, loaded: true }).map(b => b.kind);

test('model silence follows the current request across navigation, never the age of a turn', () => {
  let t = fromSnapshot({ seq: 10, live: { running: true, turn_started_at: 1, model_activity_at: 400000 } });
  assert.equal(modelQuietMs(t, 400500), 500);
  assert.equal(modelQuietMs(t, 1), 0);
  for (const event of [{ type: 'tasks', tasks: [] }, { type: 'queue', steers: [], followups: ['hi'] }, { type: 'text_delta', text: '' }]) {
    t = applyEvent(t, event, 590000);
    assert.equal(modelQuietMs(t, 590000), 190000);
  }
  for (const patch of [{ asks: [{}] }, { compacting: true }, { retry: {} }, { tools: { a: {} } }, { running: false }]) {
    assert.equal(modelQuietMs({ ...t, ...patch }, 590000), 0);
  }
  for (const event of [{ type: 'request' }, { type: 'thinking_delta', text: 'h' }, { type: 'text_delta', text: 'a' },
    { type: 'tool_args_delta', index: 0, name: 'read_file', delta: '{' }]) {
    assert.equal(modelQuietMs(applyEvent(t, event, 590000), 590050), 50);
  }
  assert.equal(modelQuietMs(applyEvent(t, entry(3, assistant([]))), 590000), 0);
});

test('batching preserves interleaved calls, chunk order, duplicate guards and gap detection', () => {
  const events = [{ type: 'request' }, ...['a', 'b'].map(text => ({ type: 'text_delta', text })),
    ...[0, 0, 1, 0].map(index => ({ type: 'tool_args_delta', index, name: 'call', delta: String(index) })),
    ...['a', 'b'].map(id => ({ type: 'tool_start', id })), ...['a', 'a', 'b'].map(id => ({ type: 'command_output', id, chunk: id }))];
  const messages = events.map((data, i) => ({ data: Object.freeze(data), seq: i + 1 }));
  const start = emptyTranscript();
  assert.deepEqual(applyBatch(start, [messages[0], ...messages], 5), { ...run(events), seq: events.length });
  assert.equal(applyBatch(start, [messages[0], messages[2]]), null);
});

test('streaming reconciles just the tail and keeps the plan in front of the footer', () => {
  const t = run([entry(1, user('original')), entry(2, assistant([
    { type: 'tool_call', id: 'plan', name: 'update_plan', arguments: '{"plan":[{"step":"check","status":"pending"}]}' },
    { type: 'tool_call', id: 'read', name: 'read_file', arguments: '{"path":"a"}' },
  ])), entry(3, result('read', 'ok')), entry(4, user('continue')), { type: 'turn_start' }]);
  const tools = finishedTools(t.entries);
  const base = committedBlocks(t.entries, t.notes, tools);
  let state = t, previous;
  for (const event of [{ type: 'thinking_delta', text: 'plan' }, { type: 'text_delta', text: 'a' }, { type: 'text_delta', text: 'b' }]) {
    state = applyEvent(state, event, 5);
    const view = streamBlocks(base, state, tools, previous);
    assert.deepEqual(view.blocks, listsAtTurnEnd(displayBlocks(state)));
    if (previous) assert.equal(view.prefix, previous.prefix);
    previous = view;
  }
});

test('scheduled and delegated turns stay visible with distinct history sources', () => {
  const cron = '<cron_event id="c1" name="Build">\n<task>\nRun checks\n</task>\n</cron_event>';
  const blocks = displayBlocks(run([entry(1, user('Check logs', 'delegated')), entry(2, user(cron, 'cron'))]));
  assert.equal(blocks[0].text, 'Check logs');
  assert.equal(blocks[1].kind, 'cron_fire');
  assert.equal(blocks[1].cron.task, 'Run checks');
});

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
  assert.ok(!kinds(t).includes('changes'), 'no footer while the turn runs');

  t = run([entry(3, result('a', 'Exit code: 0\n\none\n')), { type: 'turn_end' }], t);
  assert.equal(toolStates(t).a.status, 'done');
  assert.deepEqual(t.tools, {});
  assert.deepEqual(kinds(t), ['user', 'text', 'work'], 'no empty footer after a read-only turn');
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
  assert.equal(providerFailure('HTTP 400: prompt is too long').kind, 'context');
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

test('ask_user replays every question, including multi-line questions and answers', () => {
  const questions = [{ question: 'Which?' }, { question: 'Why?\nExplain.' }];
  const t = run([
    entry(1, assistant([{ type: 'tool_call', id: 'ask', name: 'ask_user', arguments: JSON.stringify({ questions }) }])),
    entry(2, result('ask', 'Q: Which?\nA: A, B\n\nQ: Why?\nExplain.\nA: One\n\nTwo')),
  ]);
  const { call } = displayBlocks(t)[0];
  assert.deepEqual(questionAnswers(call, toolStates(t).ask), [['Which?', 'A, B'], ['Why?\nExplain.', 'One\n\nTwo']]);
  assert.deepEqual(questionAnswers(call, { status: 'done' }), questions.map(q => [q.question, 'Not answered']));
  assert.deepEqual(questionAnswers(call, { status: 'cancelled' }), questions.map(q => [q.question, 'Cancelled']));
});

test('rejected plan and question arguments cannot break the rest of history', () => {
  const t = run([entry(1, assistant([
    { type: 'tool_call', id: 'plan', name: 'update_plan', arguments: '{"plan":"wrong type"}' },
    { type: 'tool_call', id: 'ask', name: 'ask_user', arguments: '{"questions":[null]}' },
  ])), entry(2, result('plan', 'invalid plan', true)), entry(3, result('ask', 'invalid questions', true)),
  entry(4, assistant([{ type: 'text', text: 'Recovered' }]))]);
  const [plan, ask, text] = displayBlocks(t);
  assert.deepEqual(plan.call.arguments.todos, []);
  assert.deepEqual(questionAnswers(ask.call, toolStates(t).ask), []);
  assert.equal(text.text, 'Recovered');
});

test('a live Codex command joins the preceding group without mutating the cached calls', () => {
  const t = run([
    entry(1, assistant([{ type: 'tool_call', id: 'a', name: 'read_file', arguments: '{"path":"file"}' }])),
    entry(2, result('a', 'ok')), { type: 'turn_start' },
    { type: 'tool_args_delta', index: 0, name: 'exec_command', delta: '{"cmd":"echo he' },
  ]);
  const finished = finishedTools(t.entries);
  const base = committedBlocks(t.entries, t.notes, finished);
  const render = state => finishDisplayBlocks(base, state.reply, state.tools, state.running, toolStates(state, finished));
  const group = render(t)[0];
  assert.equal(group.key, 'work:a');
  assert.equal(commandOf(group.items[0].calls[1].arguments), 'echo he');
  const next = run([{ type: 'tool_args_delta', index: 0, name: 'exec_command', delta: 'llo"}' }], t);
  assert.equal(commandOf(render(next)[0].items[0].calls[1].arguments), 'echo hello');
  assert.equal(base.pendingGroup.calls.length, 1);
  const running = run([entry(3, assistant([{ type: 'tool_call', id: 'b', name: 'exec_command', arguments: '{"cmd":"echo hello"}' }])),
    { type: 'tool_start', id: 'b', name: 'exec_command' }, { type: 'command_output', id: 'b', chunk: 'hello' }], next);
  const args = displayBlocks(running)[0].items[0].calls[1].arguments;
  assert.deepEqual(args, { cmd: 'echo hello' });
  assert.equal(commandOf(args), 'echo hello');
  assert.equal(toolStates(running, finished).a, finished.a);
  assert.equal(finished.b, undefined);
});

test('plans follow the latest turn before its footer, steering does not split a turn', () => {
  const plan = status => ({ kind: 'todos', call: { arguments: { todos: [{ status }] } } });
  const first = { kind: 'user' }, next = { kind: 'user' }, steer = { kind: 'user', steer: true };
  const footer = { kind: 'changes' }, pending = plan('pending'), latest = plan('in_progress');
  const blocks = [first, pending, steer, latest, footer, next, footer];
  assert.deepEqual(listsAtTurnEnd(blocks), [first, steer, footer, next, latest, footer]);
  assert.deepEqual(listsAtTurnEnd([...blocks, plan('completed')]), [first, steer, latest, footer, next, footer]);
});

test('an interrupted plan stays in the stopped turn until the agent writes one again', () => {
  const plan = (...states) => ({ kind: 'todos', call: { arguments: { todos: states.map(status => ({ status })) } } });
  const first = { kind: 'user' }, next = { kind: 'user' }, last = { kind: 'user' };
  const work = { kind: 'work' }, footer = { kind: 'changes' }, stop = { kind: 'notice', interrupted: true };
  const left = plan('completed', 'in_progress'), again = plan('in_progress');
  // Written in the stopped turn, or carried into it from an earlier one.
  assert.deepEqual(listsAtTurnEnd([first, left, work, stop, footer]), [first, work, left, stop, footer]);
  assert.deepEqual(listsAtTurnEnd([first, left, work, stop, footer, next, work, last]), [first, work, left, stop, footer, next, work, last]);
  assert.deepEqual(listsAtTurnEnd([first, left, next, work, stop, last]), [first, next, work, left, stop, last]);
  assert.deepEqual(listsAtTurnEnd([first, left, stop, next, again, work, last]), [first, left, stop, next, work, last, again]);
  // An empty plan clears the list, also one left by an earlier turn.
  assert.deepEqual(listsAtTurnEnd([first, left, work, plan(), next]), [first, work, next]);

  const t = run([entry(1, user('go')), entry(2, assistant([
    { type: 'tool_call', id: 'plan', name: 'update_plan', arguments: '{"plan":[{"step":"check","status":"in_progress"}]}' },
  ])), entry(3, result('plan', 'Plan updated.')), entry(4, user('[The user interrupted the previous turn.]', 'interrupted'))]);
  const view = state => { const tools = finishedTools(state.entries); return streamBlocks(committedBlocks(state.entries, state.notes, tools), state, tools); };
  assert.deepEqual(view(t).blocks.map(b => b.kind), ['user', 'todos', 'notice']);
  // Nothing says the stopped plan is being carried out while the next message is answered.
  const asked = run([{ type: 'turn_start' }, entry(5, user('never mind')), { type: 'text_delta', text: 'Fine.' }], t);
  assert.deepEqual(view(asked).blocks.map(b => b.kind), ['user', 'todos', 'notice', 'user', 'text']);
  assert.equal(view(asked).plan, null);
});

test('folded diff counts match expanded lines for writes, blank lines and final newline edits', () => {
  const hunks = [
    { oldText: null, newText: 'file\n\n' },
    { oldText: 'a\r\nb\r\n', newText: 'a\r\nc\r\n' },
    { oldText: 'last', newText: 'last\n' },
    { oldText: 'same', newText: 'same' },
  ];
  const lines = hunks.flatMap(h => hunkLines(h));
  assert.deepEqual(changeStats({ hunks }), {
    added: lines.filter(line => line.type === 'add').length,
    removed: lines.filter(line => line.type === 'del').length,
  });
});
