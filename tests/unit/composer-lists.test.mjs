// The composer's list typing aids are plain JS with no React, so they are
// tested directly. A missing INDENT constant used to throw on every "1. "
// keystroke and break numbered lists in the input.
import test from 'node:test';
import assert from 'node:assert/strict';

import { autoIndent, continueList, nestItem } from '../../app/renderer/src/composer/composer-lists.js';

test('typing the space after "1." auto-indents the item', () => {
  const prev = '1.';
  const next = '1. ';
  const result = autoIndent(prev, next, next.length);
  assert.ok(result, 'autoIndent should apply');
  assert.equal(result.text, '  1. ');
  assert.equal(result.caret, result.text.length);
});

test('Shift+Enter on a numbered item continues with the next number', () => {
  const text = '1. buy milk';
  const caret = text.length;
  const result = continueList(text, caret);
  assert.ok(result);
  assert.equal(result.text, '1. buy milk\n2. ');
  assert.equal(result.caret, result.text.length);
});

test('Shift+Enter on an empty top-level item leaves the list', () => {
  const text = '1. ';
  const result = continueList(text, text.length);
  assert.ok(result);
  assert.equal(result.text, '');
  assert.equal(result.caret, 0);
});

test('Shift+Enter preserves the indent of a nested numbered list', () => {
  const text = '  1. nested';
  const result = continueList(text, text.length);
  assert.ok(result);
  assert.equal(result.text, '  1. nested\n  2. ');
});

test('Tab indents a bullet item one level', () => {
  const text = '- item';
  const result = nestItem(text, text.length, 1);
  assert.ok(result);
  assert.equal(result.text, '  - item');
});

test('Shift+Tab on a top-level item does nothing', () => {
  assert.equal(nestItem('- item', '- item'.length, -1), null);
});

test('unrelated lines are not treated as list items', () => {
  assert.equal(continueList('just a sentence', 'just a sentence'.length), null);
  assert.equal(autoIndent('abc', 'abc ', 4), null);
});

test('Shift+Tab resumes parent numbering across nested siblings and keeps the caret', () => {
  const text = '9) parent\n  1) child\n  2) next';
  const result = nestItem(text, text.indexOf('next'), -1);
  assert.equal(result.text, '9) parent\n  1) child\n10) next');
  assert.equal(result.caret, result.text.indexOf('next'));
  assert.deepEqual(nestItem(' 1. a', 5, -1), { text: '1. a', caret: 4 });
});
