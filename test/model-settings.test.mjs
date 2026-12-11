import test from 'node:test';
import assert from 'node:assert/strict';
import { chosenOn, fromRow, offeredOn, onPlan, toRow } from '../app/renderer/src/model-settings.js';

const settings = {
  default: 'mixed',
  providers: [
    { name: 'mixed', model: 'home', models: [{ id: 'home', local_only: true }, { id: 'away' }] },
    { name: 'private', model: 'secret', models: [{ id: 'secret', local_only: true }] },
  ],
};

test('a host is offered no model kept for this Mac', () => {
  assert.equal(offeredOn(settings, null), settings);
  const there = offeredOn(settings, 'box');
  assert.deepEqual(there.providers.map(p => [p.name, p.model, p.models.map(m => m.id)]), [['mixed', 'away', ['away']]]);
  assert.equal(chosenOn(settings, 'box', 'private', 'secret').id, 'away');
  assert.equal(chosenOn(settings, 'box').id, 'away');
  assert.equal(chosenOn(settings, null).id, 'home');
});

test('the Local only switch is kept when a model is saved', () => {
  assert.equal(fromRow(toRow({ id: 'home', local_only: true })).local_only, true);
  assert.equal(fromRow(toRow({ id: 'away' })).local_only, false);
});

test('the models of the ChatGPT plan are not offered on a host', () => {
  const withPlan = {
    default: 'ChatGPT',
    providers: [
      { name: 'ChatGPT', auth: 'chatgpt', model: 'gpt-plan', models: [{ id: 'gpt-plan', local_only: true }] },
      { name: 'relay', model: 'away', models: [{ id: 'away' }] },
    ],
  };
  assert.deepEqual(withPlan.providers.map(onPlan), [true, false]);
  assert.deepEqual(offeredOn(withPlan, 'box').providers.map(p => p.name), ['relay']);
  assert.equal(chosenOn(withPlan, 'box').id, 'away');
  assert.equal(chosenOn(withPlan, null).id, 'gpt-plan');
});
