import test from 'node:test';
import assert from 'node:assert/strict';
import { CLOSED, detailsShown, paneOwner, prunePanes, switchPanes } from '../../app/renderer/src/panes.js';

// The store as far as panels go, and going somewhere as the store does it.
const start = { view: 'session', activeId: 'a', panes: {}, ...CLOSED };
const go = (state, next) => ({ ...state, ...switchPanes(state, next), ...next });
const open = state => Object.keys(CLOSED).filter(key => state[key] === true);

test('panels opened in one conversation stay closed in the others and come back with it', () => {
  let state = { ...start, filePaneOpen: true, filePaneMax: true };
  state = go(state, { view: 'session', activeId: 'b' });
  assert.deepEqual(open(state), []);
  state = { ...state, terminalOpen: true, terminalHeight: 380, rightPanel: true };
  state = go(state, { view: 'session', activeId: 'a' });
  assert.deepEqual(open(state), ['filePaneOpen', 'filePaneMax']);
  assert.equal(state.terminalHeight, 280);
  assert.equal(state.rightPanel, true);
  assert.equal(detailsShown(state), false);
  state = go(state, { view: 'session', activeId: 'b' });
  assert.deepEqual(open(state), ['terminalOpen']);
  assert.equal(state.terminalHeight, 380);
  assert.equal(detailsShown(state), true);
});

test('activity selections are local even when two conversations have identical entry ids', () => {
  const a = { ...start, rightPanel: true, activityKey: 'news4-0' };
  assert.equal(detailsShown(a), false);
  const b = go(a, { activeId: 'b' });
  assert.equal(detailsShown(b), true);
  assert.equal(b.activityKey, null);
  assert.equal(go(b, { activeId: 'a' }).activityKey, a.activityKey);
});

test('the views without a conversation have panels of their own', () => {
  let state = { ...start, rightPanel: true };
  // The map keeps the conversation it came from, but shows none.
  state = go(state, { view: 'map' });
  assert.equal(paneOwner(state), '');
  assert.deepEqual(open(state), []);
  state = { ...state, terminalOpen: true };
  // From the map to a new conversation nothing changes hands.
  assert.deepEqual(switchPanes(state, { view: 'new', activeId: null }), {});
  state = go(state, { view: 'new', activeId: null });
  assert.deepEqual(open(state), ['terminalOpen']);
  state = go(state, { view: 'session', activeId: 'a' });
  assert.deepEqual(open(state), []);
  assert.equal(detailsShown(state), true);
  // New conversations inherit only the global details preference.
  state = go(state, { view: 'session', activeId: 'new-one' });
  assert.deepEqual(open(state), []);
  assert.equal(detailsShown(state), true);
});

test('staying where one is changes nothing, and conversations that are gone are forgotten', () => {
  const state = { ...start, terminalOpen: true };
  assert.deepEqual(switchPanes(state, { view: 'session', activeId: 'a' }), {});
  const panes = { '': CLOSED, a: CLOSED, gone: CLOSED };
  assert.deepEqual(Object.keys(prunePanes(panes, [{ id: 'a' }, { id: 'b' }])), ['', 'a']);
  const kept = { '': CLOSED, a: CLOSED };
  assert.equal(prunePanes(kept, [{ id: 'a' }]), kept);
});

// Control the order of IPC replies and events without a window or a daemon.
async function sessionStore(t) {
  const opens = [];
  let receive;
  const iris = {
    subscribe(listener) { receive = listener; },
    invoke(method, params) {
      if (method === 'session.open') {
        return new Promise(resolve => { opens.push({ params, resolve }); });
      }
      if (method === 'sessions.list') return [{ id: 'a' }];
      return {};
    },
  };
  globalThis.window = { iris, addEventListener() {} };
  t.after(() => { delete globalThis.window; });
  const store = await import(`../../app/renderer/src/store.js?${encodeURIComponent(t.name)}`);
  const delta = (seq, text) => receive({
    channel: 'daemon-batch', payload: [{ session: 'a', seq, data: { type: 'text_delta', text } }],
  });
  return { ...store, opens, receive, delta };
}

const settled = () => new Promise(resolve => setImmediate(resolve));

test('leaving during gap recovery and returning opens a fresh watch, ignoring the cancelled reply', async t => {
  const store = await sessionStore(t);
  const { opens } = store;
  store.openSession('a');
  opens[0].resolve({ seq: 1, live: {} });
  await settled();
  store.delta(3, 'gap');
  store.flushEvents();
  assert.deepEqual(opens[1].params, { id: 'a' });
  store.newSession();
  store.openSession('a');
  assert.deepEqual(opens[2]?.params, { id: 'a', since_seq: 1 });
  store.delta(4, 'after');
  opens[1].resolve({ seq: 3, unchanged: true });
  opens[2].resolve({ seq: 3, live: { running: true } });
  await settled();
  store.flushEvents();
  const current = store.getState().transcripts.a;
  assert.equal(current.running, true);
  assert.equal(current.reply.blocks[0].text, 'after');
});

test('reconnecting drops unflushed events from the old sequence before reopening', async t => {
  const store = await sessionStore(t);
  store.openSession('a');
  store.opens[0].resolve({ seq: 1, live: {} });
  await settled();
  store.delta(2, 'old');
  store.receive({ channel: 'connection', payload: { connected: true } });
  await settled();
  assert.deepEqual(store.opens[1].params, { id: 'a' });
  store.delta(2, 'new');
  store.opens[1].resolve({ seq: 1, live: {} });
  await settled();
  store.flushEvents();
  assert.equal(store.getState().transcripts.a.reply.blocks[0].text, 'new');
});

test('late opens cannot restore deleted conversations or grow the inactive cache without bound', async t => {
  const store = await sessionStore(t);
  store.openSession('gone');
  await store.deleteSession('gone');
  for (let i = 0; i < 9; i++) store.openSession(`s${i}`);
  store.newSession();
  for (const open of store.opens.slice(1)) open.resolve({ seq: 1, live: {} });
  store.opens[0].resolve({ seq: 1, live: {} });
  await settled();
  const { transcripts } = store.getState();
  assert.equal(transcripts.gone, undefined);
  assert.deepEqual(Object.keys(transcripts), ['s3', 's4', 's5', 's6', 's7', 's8']);
});

test('a conversation removed while disconnected is not reopened or kept in the pane history', async t => {
  const store = await sessionStore(t);
  store.set({ sessions: [{ id: 'gone' }, { id: 'a' }] });
  store.openSession('gone');
  store.opens[0].resolve({ seq: 1, live: {} });
  await settled();
  store.set({ terminalOpen: true });
  store.receive({ channel: 'connection', payload: { connected: true } });
  await settled();
  const state = store.getState();
  assert.equal(state.view, 'new');
  assert.equal(state.activeId, null);
  assert.equal(state.panes.gone, undefined);
  assert.deepEqual(open(state), []);
  assert.equal(store.opens.length, 1);
});
