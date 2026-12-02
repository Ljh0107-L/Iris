import test from 'node:test';
import assert from 'node:assert/strict';

import { buildTreeIndex, computeMapLayout } from '../app/renderer/src/session-tree.js';
import { blockSearchText, displayBlocks, newsLabel, parseNews } from '../app/renderer/src/transcript.js';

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
