import test from 'node:test';
import assert from 'node:assert/strict';
import { CLOSED, paneOwner, prunePanes, switchPanes } from '../app/renderer/src/panes.js';

// The store as far as panels go, and going somewhere as the store does it.
const start = { view: 'session', activeId: 'a', panes: {}, ...CLOSED };
const go = (state, next) => ({ ...state, ...switchPanes(state, next), ...next });
const open = state => Object.keys(CLOSED).filter(key => state[key] === true);

test('panels opened in one conversation stay closed in the others and come back with it', () => {
  let state = { ...start, filePaneOpen: true, filePaneMax: true };
  state = go(state, { view: 'session', activeId: 'b' });
  assert.deepEqual(open(state), []);
  state = { ...state, terminalOpen: true, sideChatOpen: true, sideChatTab: 'team' };
  state = go(state, { view: 'session', activeId: 'a' });
  assert.deepEqual(open(state), ['filePaneOpen', 'filePaneMax']);
  assert.equal(state.sideChatTab, 'ask');
  state = go(state, { view: 'session', activeId: 'b' });
  assert.deepEqual(open(state), ['sideChatOpen', 'terminalOpen']);
  assert.equal(state.sideChatTab, 'team');
});

test('the views without a conversation have panels of their own', () => {
  let state = { ...start, rightPanel: true };
  // The map keeps the conversation it came from, but shows none.
  state = go(state, { view: 'map' });
  assert.equal(paneOwner(state), '');
  assert.deepEqual(open(state), []);
  state = { ...state, sideChatOpen: true, sideChatTab: 'team' };
  // From the map to a new conversation nothing changes hands.
  assert.deepEqual(switchPanes(state, { view: 'new', activeId: null }), {});
  state = go(state, { view: 'new', activeId: null });
  assert.deepEqual(open(state), ['sideChatOpen']);
  state = go(state, { view: 'session', activeId: 'a' });
  assert.deepEqual(open(state), ['rightPanel']);
  // A conversation never shown before starts with everything closed.
  state = go(state, { view: 'session', activeId: 'new-one' });
  assert.deepEqual(open(state), []);
});

test('staying where one is changes nothing, and conversations that are gone are forgotten', () => {
  const state = { ...start, terminalOpen: true };
  assert.deepEqual(switchPanes(state, { view: 'session', activeId: 'a' }), {});
  const panes = { '': CLOSED, a: CLOSED, gone: CLOSED };
  assert.deepEqual(Object.keys(prunePanes(panes, [{ id: 'a' }, { id: 'b' }])), ['', 'a']);
  const kept = { '': CLOSED, a: CLOSED };
  assert.equal(prunePanes(kept, [{ id: 'a' }]), kept);
});
