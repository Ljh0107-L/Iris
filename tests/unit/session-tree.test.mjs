import test from 'node:test';
import assert from 'node:assert/strict';

import { archivedRoots, buildTreeIndex, computeMapLayout, dayLabel, sameSessions } from '../../app/renderer/src/sessions/session-tree.js';
import { sidebarSections } from '../../app/renderer/src/sessions/session-groups.js';
import { blockSearchText, displayBlocks, newsLabel, parseNews } from '../../app/renderer/src/conversation/transcript.js';

test('sidebar pins and projects keep each session once, including same-name folders', () => {
  const roots = [
    { id: 'a', cwd: '/a/work', updated: 2 },
    { id: 'b', cwd: '/b/work', updated: 9 },
    { id: 'c', cwd: '/a/work', updated: 11 },
    { id: 'd', cwd: '/tmp/auto', no_folder: true, updated: 5 },
  ];
  const [pinned, projects, recents] = sidebarSections(roots, ['chat:c', 'folder:/a/work', 'chat:deleted']);
  const ids = section => section.groups.map(group => group.items.map(row => row.id));
  assert.deepEqual(ids(pinned), [['c'], ['a']]);
  assert.deepEqual(ids(projects), [['b']]);
  assert.deepEqual(ids(recents), [['d']]);
  assert.deepEqual(ids(sidebarSections(roots, [])[1]), [['c', 'a'], ['b']]);
});

test('session tree index builds roots, paths, and aggregated subtree stats', () => {
  const sessions = [
    { id: 'r1', parent_id: null, title: 'Root 1', created: 1, updated: 10, running: false, waiting: false, failed: false },
    { id: 'c1', parent_id: 'r1', title: 'Child 1', created: 2, updated: 20, running: true, waiting: false, failed: false },
    { id: 'g1', parent_id: 'c1', title: 'Grandchild 1', created: 3, updated: 30, running: false, waiting: false, failed: true },
    { id: 'r2', parent_id: null, title: 'Root 2', created: 4, updated: 15, running: false, waiting: false, failed: false },
    { id: 'orphan', parent_id: 'missing', title: 'Orphan', created: 5, updated: 5, running: false, waiting: false, failed: false },
  ];
  const index = buildTreeIndex(sessions);
  assert.deepEqual(index.roots.map(r => r.id), ['r1', 'r2', 'orphan']);
  assert.equal(index.rootOf('g1')?.id, 'r1');
  assert.deepEqual(index.pathTo('g1').map(s => s.id), ['r1', 'c1', 'g1']);

  const stats = index.subtreeStats('r1');
  assert.equal(stats.count, 3);
  assert.equal(stats.running, 1);
  assert.equal(stats.failed, 1);
  assert.equal(stats.latestUpdated, 30);

  const allLayout = computeMapLayout(sessions, 'all', 'g1');
  assert.equal(allLayout.nodes.length, 5);
  assert.equal(allLayout.edges.length, 2);
  assert.equal(allLayout.currentRootId, 'r1');

  const curLayout = computeMapLayout(sessions, 'current', 'g1');
  assert.deepEqual(curLayout.nodes.map(n => n.session.id), ['g1', 'c1', 'r1']);
  assert.equal(curLayout.edges.length, 2);
  const stopped = sessions.map(s => ({ ...s, running: false, failed: false }));
  assert.deepEqual(computeMapLayout(stopped, 'current', 'g1').edges, curLayout.edges);
});

// What earlier versions wrote when a child session reported by itself: still read from old conversations.
test('parseNews parses structured session_event blocks with full message and user intervention', () => {
  const raw = `[Iris: news of background tasks. This is automatic, not a message from the user.]

<session_event id="child-1" title="Auth Worker" kind="report" by="user" model="acme/model-pro">
The user stepped into child session "Auth Worker" (child-1).
<user_message>
Check token expiry too.
</user_message>
<message>
Verified token expiry and fixed the race in auth.ts.
</message>
</session_event>`;

  const parsed = parseNews(raw);
  assert.equal(parsed.length, 1);
  assert.equal(parsed[0].kind, 'session_event');
  assert.equal(parsed[0].id, 'child-1');
  assert.equal(parsed[0].title, 'Auth Worker');
  assert.equal(parsed[0].by, 'user');
  assert.equal(parsed[0].userMessage, 'Check token expiry too.');
  assert.equal(parsed[0].message, 'Verified token expiry and fixed the race in auth.ts.');
  assert.equal(newsLabel(parsed[0]), 'From');

  const blocks = displayBlocks({
    entries: [{ id: 1, at: 1000, entry: { role: 'user', kind: 'task', text: raw } }],
    tools: {},
    notes: [],
    running: false,
  });
  assert.equal(blocks.length, 1);
  assert.equal(blocks[0].kind, 'news');
  assert.match(blockSearchText(blocks[0]), /Check token expiry too/);
  assert.match(blockSearchText(blocks[0]), /fixed the race in auth\.ts/);
});

test('a message from another session is a row that names who sent it', () => {
  const raw = `<task id="3" kind="command" state="done" title="make check">
exit 0
</task>

<session_message from="child-1" title="Auth Worker">
Done: the race in \`auth.ts\` is fixed.

Tests pass.
</session_message>

<session_message from="root-9" title="">
Stop and report.
</session_message>`;
  const parsed = parseNews(raw);
  assert.deepEqual(parsed.map(n => [n.kind, n.id, n.title]), [['command', '3', 'make check'], ['session_message', 'child-1', 'Auth Worker'], ['session_message', 'root-9', '']]);
  assert.equal(parsed[1].message, 'Done: the race in `auth.ts` is fixed.\n\nTests pass.');
  assert.equal(newsLabel(parsed[1]), 'Received a message from');

  const blocks = displayBlocks({ entries: [{ id: 4, at: 1000, entry: { role: 'user', kind: 'task', text: raw } }], tools: {}, notes: [], running: false });
  assert.deepEqual(blocks.map(b => [b.kind, b.news.kind]), [['news', 'command'], ['news', 'session_message'], ['news', 'session_message']]);
  assert.match(blockSearchText(blocks[1]), /Received a message from\nAuth Worker\nDone: the race/);
  assert.equal(blocks[1].at, 1000);
});

test('a message sent to another session is a row of its own, and so found by its text', () => {
  const entries = [
    { id: 1, at: 1000, entry: { role: 'user', kind: 'input', text: 'tell the parent' } },
    { id: 2, at: 1001, entry: { role: 'assistant', model: 'm', stop_reason: 'tool_use', blocks: [{ type: 'tool_call', id: 'c1', name: 'send_message', arguments: JSON.stringify({ to: 'parent', message: 'All three checks pass.' }) }] } },
    { id: 3, at: 1002, entry: { role: 'tool_result', call_id: 'c1', name: 'send_message', output: 'Sent to root-9 ("Release"). It was idle and starts a turn for it.', is_error: false } },
  ];
  const blocks = displayBlocks({ entries, tools: {}, notes: [], running: false });
  const sent = blocks.find(b => b.kind === 'session_send');
  assert.ok(sent, JSON.stringify(blocks.map(b => b.kind)));
  assert.equal(sent.call.arguments.to, 'parent');
  assert.equal(sent.at, 1001);
  assert.match(blockSearchText(sent, { c1: { result: { content: [{ type: 'text', text: 'Sent to root-9' }] } } }), /All three checks pass/);
});

test('archived chats are listed once per archived tree, newest first', () => {
  const sessions = [
    { id: 'live', parent_id: null, updated: 90, archived: false },
    { id: 'kept-child', parent_id: 'live', updated: 80, archived: true },
    { id: 'old', parent_id: null, updated: 10, archived: true },
    { id: 'old-child', parent_id: 'old', updated: 70, archived: true },
    { id: 'old-grandchild', parent_id: 'old-child', updated: 20, archived: true },
    { id: 'alone', parent_id: null, updated: 75, archived: true },
  ];
  assert.deepEqual(archivedRoots(sessions).map(row => [row.session.id, row.count, row.updated]), [['kept-child', 1, 80], ['alone', 1, 75], ['old', 3, 70]]);
  assert.deepEqual(archivedRoots(sessions.filter(s => !s.archived)), []);
});

test('a day is said as a list says it', () => {
  const now = new Date(2026, 11, 18, 9).getTime();
  assert.equal(dayLabel(new Date(2026, 11, 18, 0, 5).getTime(), now), 'Today');
  assert.equal(dayLabel(new Date(2026, 11, 17, 23, 55).getTime(), now), 'Yesterday');
  assert.equal(dayLabel(new Date(2026, 11, 2, 12).getTime(), now), 'Dec 2');
  assert.equal(dayLabel(new Date(2025, 5, 30, 12).getTime(), now), 'Jun 30, 2025');
  assert.equal(dayLabel(0, now), '');
});

test('a list of conversations that arrives unchanged is the list there was', () => {
  const before = [{ id: 'a', title: 'A', running: true, metadata: { text: 'g' } }, { id: 'b', title: 'B', running: false }];
  const copy = () => JSON.parse(JSON.stringify(before));
  assert.equal(sameSessions(before, copy()), before);
  // One that changed is new; the others stay the objects they were.
  const renamed = copy();
  renamed[1].title = 'B2';
  const next = sameSessions(before, renamed);
  assert.notEqual(next, before);
  assert.equal(next[0], before[0]);
  assert.equal(next[1].title, 'B2');
  // Another order, one more or one fewer is another list.
  assert.notEqual(sameSessions(before, copy().reverse()), before);
  assert.notEqual(sameSessions(before, [...copy(), { id: 'c' }]), before);
  assert.notEqual(sameSessions(before, copy().slice(0, 1)), before);
});

test('tree traversal preserves sibling order, stops at cycles and handles deep chains', () => {
  const index = buildTreeIndex([
    { id: 'a', parent_id: 'b' },
    { id: 'b', parent_id: 'a' },
    { id: 'late', parent_id: 'a', created: 3 },
    { id: 'early', parent_id: 'a', created: 1 },
  ]);
  assert.deepEqual(index.pathTo('a').map(s => s.id), ['b', 'a']);
  assert.deepEqual(index.subtreeIds('a'), ['a', 'b', 'early', 'late']);
  assert.equal(index.subtreeStats('a').count, 4);
  assert.deepEqual(index.subtreeIds('missing'), []);

  const chain = Array.from({ length: 12000 }, (_, i) => ({ id: `${i}`, parent_id: `${i - 1}` }));
  const deep = buildTreeIndex(chain);
  assert.equal(deep.subtreeStats('0').count, chain.length);
  assert.equal(deep.rootOf(chain.at(-1).id), chain[0]);
  assert.deepEqual(deep.pathTo(chain.at(-1).id), chain);
});

test('map clusters keep the same padding around all levels of each tree', () => {
  const { nodes, clusters } = computeMapLayout([
    { id: 'root' }, { id: 'a', parent_id: 'root' }, { id: 'b', parent_id: 'root' },
    { id: 'child', parent_id: 'b' }, { id: 'alone' },
  ], 'all', 'child');
  assert.deepEqual(nodes.map(n => [n.session.id, n.x, n.y]), [
    ['a', 362, 0], ['child', 724, 132], ['b', 362, 132], ['root', 0, 66], ['alone', 0, 312],
  ]);
  assert.deepEqual(clusters, [
    { rootId: 'root', x: -22, y: -22, w: 1044, h: 284 },
    { rootId: 'alone', x: -22, y: 290, w: 320, h: 152 },
  ]);
});

test('moving unchanged sessions keeps their identities even across insertions and nested updates', () => {
  const previous = [{ id: 'a' }, { id: 'b', metadata: { text: 'old' } }, { id: 'c' }];
  const next = sameSessions(previous, [
    { id: 'new' }, { id: 'c' }, { id: 'b', metadata: { text: 'updated' } }, { id: 'a' },
  ]);
  assert.equal(next[1], previous[2]);
  assert.equal(next[2].metadata.text, 'updated');
  assert.equal(next[3], previous[0]);
});
