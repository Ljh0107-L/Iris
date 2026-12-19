import assert from 'node:assert/strict';
import test from 'node:test';
import { marked } from 'marked';
import { markdownBlocks, unchangedBlocks } from '../../app/renderer/src/markdown-blocks.js';

const stream = (source, previous) => markdownBlocks(marked, source, previous, true);
const tail = parsed => parsed.blocks.at(-1).tokens[0];

test('only open standalone fences defer highlighting, up to the complete closing marker', () => {
  const start = 'Intro\r\n\r\n  ````rust\r\n  fn f() { "<x>&"; }\r\n';
  const open = stream(start);
  assert.equal(tail(open).text, 'fn f() { "<x>&"; }');
  for (const suffix of ['', '```', '~~~~', '    ````', '```` not a close']) {
    assert.equal(tail(stream(start + suffix, open)).streaming, true, suffix);
  }
  for (const suffix of ['````', '   `````  \r\n', '````\n\n']) {
    const closed = stream(start + suffix, open);
    assert.equal(tail(closed).text, tail(open).text);
    assert.ok(!tail(closed).streaming);
    assert.equal(unchangedBlocks(open, closed), 1);
  }
  for (const source of ['    ```rust\n    indented', '> ```rust\n> quote', '<div>\n\n```rust\nraw']) {
    assert.ok(!tail(stream(source)).streaming);
  }
});

test('a closed fence survives trailing whitespace and prose; unclosed code finalizes without new text', () => {
  const code = '~~~rust\nfn main() {}\n~~~';
  const first = stream(code);
  const newline = stream(code + '\n', first);
  const prose = stream(code + '\n\n**next**\n\n~~~js\nlet n = 1;', newline);
  assert.equal(unchangedBlocks(first, newline), 1);
  assert.equal(unchangedBlocks(newline, prose), 1);
  assert.equal(prose.blocks[1].tokens[0].type, 'paragraph');
  assert.equal(tail(prose).streaming, true);
  const done = markdownBlocks(marked, prose.source, prose, false);
  assert.equal(unchangedBlocks(prose, done), 2);
  assert.ok(!tail(done).streaming);
  assert.equal(unchangedBlocks(done, stream('~~~go\nfn main() {}\n~~~', done)), 0);
});
