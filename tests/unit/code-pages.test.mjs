import test from 'node:test';
import assert from 'node:assert/strict';
import hljs from 'highlight.js/lib/common';
import { codePages, PAGE_LINES, renderCache } from '../../app/renderer/src/code-pages.js';

test('a multiline token keeps its style, escaped text and trailing newline over page boundaries', () => {
  const text = '/* hello\n' + '  <span> & "🦀"\n'.repeat(PAGE_LINES * 2) + '*/\nlet result = 1;\n';
  const html = hljs.highlight(text, { language: 'rust' }).value;
  const pages = codePages(html);
  assert.equal(pages.length, 3);
  for (const page of pages) {
    assert.match(page, /^<span class="hljs-comment">/);
    assert.equal(page.match(/<span /g).length, page.match(/<\/span>/g).length);
  }
  const strip = str => str.replace(/<\/?span\b[^>]*>/g, '');
  assert.equal(strip(pages.join('\n')), strip(html));
  assert.equal(codePages('a\n'.repeat(PAGE_LINES)).at(-1), '');
});

test('render caches evict by size as well as count and keep recently reused entries', () => {
  const cache = renderCache(10, 2);
  cache.put('a', 'one');
  cache.put('b', 'two');
  assert.equal(cache.get('a'), 'one');
  cache.put('c', 'x');
  assert.equal(cache.get('b'), undefined);
  cache.put('d', '12345678');
  assert.equal(cache.get('c'), undefined);
  cache.put('e', 'too large to store');
  assert.equal(cache.get('d'), '12345678');
  assert.equal(cache.get('e'), undefined);
});
