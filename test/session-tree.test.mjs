import test from 'node:test';
import assert from 'node:assert/strict';

import { buildTreeIndex, computeMapLayout } from '../app/renderer/src/session-tree.js';
import { blockSearchText, displayBlocks, newsLabel, parseNews, partitionTurnsForUser } from '../app/renderer/src/transcript.js';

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
});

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

test('partitionTurnsForUser keeps own prompts, async wake turns, and resolved replies while collapsing others', () => {
  const blocks = [
    { kind: 'user', key: 'u1', entryId: 1, sender: 'Alice', text: 'Run profiling', forUsers: ['Alice'] },
    { kind: 'text', key: 't2', entryId: 2, text: 'Started profiling.' },
    { kind: 'user', key: 'u3', entryId: 3, sender: 'Bob', text: 'Check NCCL overlap', forUsers: ['Bob'] },
    { kind: 'text', key: 't4', entryId: 4, text: 'Running NCCL check.' },
    { kind: 'user', key: 'u5', entryId: 5, sender: 'Charlie', text: 'Check bf16 diff', forUsers: ['Charlie'] },
    { kind: 'text', key: 't6', entryId: 6, text: 'Running bf16 check.' },
    { kind: 'news', key: 'news7', entryId: 7, opens: true, forUsers: ['Alice'], news: { kind: 'command', state: 'done', title: 'prof', body: 'ok' } },
    { kind: 'text', key: 't8', entryId: 8, text: 'Profiling done for Alice.' },
    { kind: 'news', key: 'news9', entryId: 9, opens: true, forUsers: ['Bob', 'Alice'], news: { kind: 'command', state: 'done', title: 'mix', body: 'ok' } },
    { kind: 'text', key: 't10', entryId: 10, text: 'Both finished.' },
  ];

  const aliceView = partitionTurnsForUser(blocks, 'Alice');
  // Alice sees her own prompt turn (u1,t2), one collapsed bar for Bob+Charlie (2 turns), her async wake (news7,t8), and the merged wake (news9,t10).
  const collapsed = aliceView.filter(b => b.kind === 'collapsed_turns');
  assert.equal(collapsed.length, 1);
  assert.equal(collapsed[0].turnCount, 2);
  assert.deepEqual(collapsed[0].senders, ['Bob', 'Charlie']);
  assert.ok(aliceView.some(b => b.key === 'u1'));
  assert.ok(aliceView.some(b => b.key === 'news7'));
  assert.ok(aliceView.some(b => b.key === 'news9'));
  assert.ok(!aliceView.some(b => b.key === 'u3'));

  // Expanding that collapsed bar restores Bob and Charlie's turns in place.
  const expanded = partitionTurnsForUser(blocks, 'Alice', [], new Set([collapsed[0].key]));
  assert.equal(expanded.filter(b => b.kind === 'collapsed_turns').length, 0);
  assert.ok(expanded.some(b => b.key === 'u3'));
  assert.ok(expanded.some(b => b.key === 'u5'));
});
