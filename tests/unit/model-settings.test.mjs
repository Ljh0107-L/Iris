import test from 'node:test';
import assert from 'node:assert/strict';
import { chosenModel, fromRow, toRow } from '../../app/renderer/src/settings/model-settings.js';

const settings = {
  default: 'mixed',
  providers: [
    { name: 'mixed', model: 'one', models: [{ id: 'one', name: 'One' }, { id: 'two' }] },
    { name: 'other', model: 'solo', models: [{ id: 'solo' }] },
  ],
};

test('a conversation talks to the model asked for, or to the default one', () => {
  assert.equal(chosenModel(settings).id, 'one');
  assert.equal(chosenModel(settings, 'mixed', 'two').model.id, 'two');
  assert.equal(chosenModel(settings, 'other').id, 'solo');
  assert.deepEqual(chosenModel(settings, 'gone'), { service: null, id: null, model: null });
});

test('a model is saved as it was edited', () => {
  const saved = fromRow(toRow({ id: 'one', name: 'One', fast: true, context_window: 1000000, thinking: { max: '' } }));
  assert.deepEqual(saved, { id: 'one', name: 'One', context_window: 1000000, max_output_tokens: 32768, images: true, fast: true, ultrafast: false, thinking: { max: '' } });
});

test('protocol overrides survive reselection and can go back to inheriting', () => {
  const row = toRow({ id: 'a', protocol: 'openai-responses' });
  const [retained] = pickedRows([row], [{ id: 'a' }], new Set(['a']));
  assert.equal(fromRow(retained).protocol, 'openai-responses');
  assert.ok(!('protocol' in fromRow({ ...retained, protocol: '' })));
});

import { pickedRows } from '../../app/renderer/src/settings/model-settings.js';

test('choosing models preserves edits and manual entries, using the service order first', () => {
  const edited = { ...toRow({ id: 'a' }), name: 'Mine', open: true };
  const manual = toRow({ id: 'local' });
  const rows = pickedRows([manual, edited, toRow({ id: 'drop' })],
    [{ id: 'b', context_window: null }, { id: 'a', name: 'Theirs' }], new Set(['a', 'b', 'local']));
  assert.deepEqual(rows, [toRow({ id: 'b' }), edited, manual]);
});
