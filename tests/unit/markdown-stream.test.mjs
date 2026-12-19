import assert from 'node:assert/strict';
import test from 'node:test';
import { Marked } from 'marked';
import { markdownBlocks, streamRows, tildeCodeFixExtension, unchangedBlocks, unchangedRows } from '../../app/renderer/src/markdown-blocks.js';
import { mathExtension } from '../../app/renderer/src/markdown-math.js';

const marked = new Marked(tildeCodeFixExtension, mathExtension);
const parse = (text, previous) => markdownBlocks(marked, text, previous, true);
const token = parsed => parsed.blocks.at(-1).tokens[0];

test('streamed tables and lists reuse completed tokens and render like a full parse', () => {
  for (const [header, row] of [
    ['Results\n\n| Item | Price |\n| :--- | ---: |\n', i => `| item ${i} | ${i} units |\n`],
    ['Results\n\n', i => `${i + 4}. item ${i} costs ${i} units\n`],
  ]) {
    const source = header + Array.from({ length: 600 }, (_, i) => row(i)).join('');
    let previous = parse(source.slice(0, 96));
    for (let end = 192; end < source.length + 96; end += 96) {
      const current = parse(source.slice(0, end), previous);
      const old = token(previous), kept = unchangedRows(old, token(current));
      if (end === 192) assert.equal(streamRows(token(current))[0], streamRows(old)[0]);
      assert.ok(kept >= streamRows(old).length - 1);
      previous = current;
    }
    assert.equal(streamRows(token(previous)).length, 600);
    assert.deepEqual(previous, parse(source));
  }
});

test('splitting inline markup and block boundaries anywhere preserves marked tokens', () => {
  for (const source of [
    'A | B\r\n:--|--:\r\n1 | two\r\n3 | four\r\n5\\|six | `$7` and $x^2$\r\n **8** | [link](a.md)  \r\n\r\nAfter',
    '| A | B |\n|-|-|\n| 1 | 2 |\n| 3 | 4 |\n | [doc][id] | ![img](logo.png) |\n\n[id]: guide.md',
    '- first  \n- [x] check\n- [ ] **todo** $x$  \n  next line\n- [link](test)\n\n- loose\n  - nested',
    '9) first\n10) next\n11) [ref][doc]\n12) foo  \n\n[doc]: test.md',
    'A|B\n-|-\n1|2\n3|4\n5|6\n\n<div>\n\nraw\n\n</div>',
    '$$\nA|B\n-|-\n1|2\n3|4\n$$',
    '[label\nA|B\n-|-\n1|2\n3|4]: guide.md',
  ]) {
    let previous;
    for (let end = 1; end <= source.length; end++) {
      const text = source.slice(0, end);
      previous = parse(text, previous);
      assert.deepEqual(previous, parse(text), JSON.stringify(text));
    }
  }
});

test('only independent rows with unchanged structure are patched', () => {
  const first = text => token(parse(text));
  const table = 'A|B\n-|-\n1|2\n3|';
  assert.equal(unchangedRows(first(table), first(table + '4\n5|6')), 1);
  assert.equal(unchangedRows(first(table), first(table.replace('-|-', '-|-:'))), null);
  assert.equal(unchangedRows(first(table), first(table + '<em>raw')), null);
  assert.equal(unchangedRows(first(table), first(table + '![img](pic.png)')), null);
  assert.equal(unchangedRows(first('- a'), first('- a\n\n- b')), null);
  assert.equal(unchangedRows(first('- a'), first('- a\n  - b')), null);
  assert.equal(unchangedRows(first('- a'), first('- a\n- b')), 1);
  assert.equal(unchangedBlocks(parse('- a\n- [x]'), parse('- a\n- [x]  ')), 0);
});
