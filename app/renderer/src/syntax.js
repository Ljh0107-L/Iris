import DOMPurify from 'dompurify';
import { PAGE_LINES, renderCache } from './code-pages.js';
import { HIGHLIGHT_MAX_CHARS } from './files/file-preview-view.js';
import { onVisible } from './viewport.js';

const cache = renderCache(4_000_000);
const pending = new Map(), jobs = new Map();
let worker, nextId = 0;

function syntax(text, language) {
  const key = `${language}\n${text}`;
  const cached = cache.get(key);
  if (cached) return Promise.resolve(cached);
  if (pending.has(key)) return pending.get(key);
  if (!worker) {
    worker = new Worker(new URL('./syntax.worker.js', import.meta.url), { type: 'module' });
    worker.onmessage = ({ data: { id, pages } }) => {
      const { key, resolve } = jobs.get(id);
      jobs.delete(id);
      pending.delete(key);
      cache.put(key, pages, pages.reduce((n, page) => n + page.length, 0));
      resolve(pages);
    };
    worker.onerror = () => {
      for (const job of jobs.values()) job.resolve([]);
      pending.clear();
      jobs.clear();
      worker.terminate();
      worker = null;
    };
  }
  const id = ++nextId;
  const promise = new Promise(resolve => jobs.set(id, { key, resolve }));
  pending.set(key, promise);
  worker.postMessage({ id, text, language });
  return promise;
}

// Preserve either selection direction, including selections spanning several
// pages. Only endpoints within the replaced node need new DOM coordinates.
function replaceContents(el, content) {
  const selection = window.getSelection();
  const offset = (node, index) => {
    if (!node || !el.contains(node)) return null;
    if (node === el.firstChild && node.nodeType === Node.TEXT_NODE) return index;
    const range = document.createRange();
    range.selectNodeContents(el);
    range.setEnd(node, index);
    return range.toString().length;
  };
  const { anchorNode, anchorOffset, focusNode, focusOffset } = selection;
  const a = offset(anchorNode, anchorOffset), b = offset(focusNode, focusOffset);
  el.replaceChildren(content);
  if (a === null && b === null) return;
  const point = (n, original, index) => {
    if (n === null) return [original, index];
    const walker = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
    while (walker.nextNode()) {
      if (n <= walker.currentNode.length) return [walker.currentNode, n];
      n -= walker.currentNode.length;
    }
    return [el, el.childNodes.length];
  };
  selection.setBaseAndExtent(...point(a, anchorNode, anchorOffset), ...point(b, focusNode, focusOffset));
}

function paint(el, html) {
  // Minified single lines can contain more tokens than an entire source file.
  if (html.length > 100_000) return;
  const fragment = DOMPurify.sanitize(html, { ALLOWED_TAGS: ['span'], ALLOWED_ATTR: ['class'], RETURN_DOM_FRAGMENT: true });
  if (fragment.textContent === el.textContent) replaceContents(el, fragment);
}

function colorPage(node, html, visible) {
  if (visible) paint(node, html);
  else if (node.childElementCount) replaceContents(node, node.textContent);
}

// Keep the source searchable and copyable even on pages where the thousands
// of coloured token nodes are not mounted. Plain and coloured pages have the
// same text metrics, including in wrapped file previews.
export function highlight(code, language) {
  if (!language || /^(?:text|txt|plaintext|plain)$/i.test(language)) return;
  const text = code.textContent;
  if (!text || text.length > HIGHLIGHT_MAX_CHARS) return;
  let started = false, visible = false, disposed = false, single;
  // Treat a short fence as one page too. Don't queue invisible fences
  // ahead of the code the reader can see.
  const cleanups = [];
  const stop = onVisible(code, async onScreen => {
    visible = onScreen;
    if (single) return colorPage(code, single, visible);
    if (!visible || started) return;
    started = true;
    const pages = await syntax(text, language);
    if (disposed || !code.isConnected || code.textContent !== text) return;
    if (pages.length === 1) {
      single = pages[0];
      return colorPage(code, single, visible);
    }
    stop();
    if (!pages.length || pages.length > 512) return;
    const fragment = document.createDocumentFragment(), lines = text.split('\n');
    for (let i = 0; i < pages.length; i++) {
      const chunk = document.createElement('span');
      chunk.dataset.page = i;
      chunk.textContent = lines.slice(i * PAGE_LINES, (i + 1) * PAGE_LINES).join('\n');
      if (i) fragment.append('\n');
      fragment.append(chunk);
      cleanups.push(onVisible(chunk, active => colorPage(chunk, pages[i], active)));
    }
    replaceContents(code, fragment);
  });
  return () => {
    disposed = true;
    stop();
    cleanups.forEach(dispose => dispose());
  };
}

export function highlightBlocks(nodes) {
  const cleanups = [];
  for (const node of nodes) {
    for (const code of node.querySelectorAll?.('pre > code.hljs[data-language]') ?? []) {
      const stop = highlight(code, code.dataset.language);
      if (stop) cleanups.push(stop);
    }
  }
  return () => cleanups.forEach(stop => stop());
}
