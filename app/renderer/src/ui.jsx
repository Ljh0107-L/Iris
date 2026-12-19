import { memo, useCallback, useEffect, useEffectEvent, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { marked } from 'marked';
import DOMPurify from 'dompurify';
import { renderCache } from './code-pages.js';
import { highlight, highlightBlocks } from './syntax.js';
import 'katex/dist/katex.min.css';
import { mathExtension, withMath } from './markdown-math.js';
import { Icon } from './Icons.jsx';
import { api, downloadFile, notify, openFile } from './store.js';
import { loadImageBatch, loadMarkdownImages, markdownTarget, prepareFileFragment, prepareFileMarkdown, scrollMarkdownAnchor } from './files/markdown-files.js';
import { escapeHtml, isWideTable, markdownBlocks, streamRows, tildeCodeFixExtension, unchangedBlocks, unchangedRows } from './markdown-blocks.js';

export function useWindowKey(handler, enabled = true) {
  const onKey = useEffectEvent(handler);
  useEffect(() => {
    if (!enabled) return;
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [enabled]);
}

// ---------------------------------------------------------------- popover menu
export function usePopover() {
  const anchor = useRef(null);
  const [open, setOpen] = useState(false);
  const close = useCallback(() => setOpen(false), []);
  return { anchor, open, close, toggle: () => setOpen(o => !o) };
}

export function Popover({ anchor, open, onClose, children, placement = 'top-start', width, className = '' }) {
  const ref = useRef(null);
  const [pos, setPos] = useState(null);
  useLayoutEffect(() => {
    if (!open || !anchor.current) return;
    const place = () => {
      const a = anchor.current.getBoundingClientRect();
      const el = ref.current;
      const w = el?.offsetWidth ?? width ?? 280, h = el?.offsetHeight ?? 0;
      let left, top;
      if (anchor.atPointer) {
        // Context menus touch the pointer; unlike a trigger, it needs no gap.
        left = Math.max(8, a.left + w > window.innerWidth - 8 ? a.left - w : a.left);
        top = Math.max(8, Math.min(a.top, window.innerHeight - h - 8));
      } else {
        left = placement.endsWith('end') ? a.right - w : a.left;
        left = Math.max(8, Math.min(left, window.innerWidth - w - 8));
        top = placement.startsWith('top') ? a.top - h - 6 : a.bottom + 6;
        if (top < 8) top = a.bottom + 6;
        if (top + h > window.innerHeight - 8) top = Math.max(8, a.top - h - 6);
      }
      setPos(prev => prev && prev.left === left && prev.top === top ? prev : { left, top });
    };
    place();
    // Re-place when the popover's own content changes size (search filtering, async items).
    const observer = new ResizeObserver(place);
    if (ref.current) observer.observe(ref.current);
    window.addEventListener('resize', place);
    return () => { observer.disconnect(); window.removeEventListener('resize', place); };
  }, [open, anchor, placement, width]);
  useEffect(() => {
    if (!open) return;
    const onDown = e => {
      if (ref.current?.contains(e.target) || anchor.current?.contains(e.target)) return;
      onClose();
    };
    const onKey = e => {
      if (e.isComposing || e.defaultPrevented || !ref.current) return;
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        onClose();
        anchor.current?.focus?.({ preventScroll: true });
        return;
      }
      if (!['ArrowUp', 'ArrowDown', 'Home', 'End'].includes(e.key)) return;
      if (e.target.matches?.('input[type="range"]')) return;
      if (e.target.matches?.('input') && (e.key === 'Home' || e.key === 'End')) return;
      const rows = [...ref.current.querySelectorAll('.menu-item:enabled')];
      if (!rows.length) return;
      e.preventDefault();
      e.stopPropagation();
      const at = rows.indexOf(document.activeElement);
      const next = e.key === 'Home' ? 0 : e.key === 'End' ? -1
        : e.key === 'ArrowUp' ? (at <= 0 ? -1 : at - 1) : (at + 1) % rows.length;
      rows.at(next).focus();
    };
    document.addEventListener('mousedown', onDown);
    document.addEventListener('keydown', onKey, true);
    return () => { document.removeEventListener('mousedown', onDown); document.removeEventListener('keydown', onKey, true); };
  }, [open, onClose, anchor]);
  if (!open) return null;
  return createPortal(
    <div ref={ref} className={`popover ${className}`} data-context-menu={anchor.atPointer || undefined} style={{ left: pos?.left ?? -9999, top: pos?.top ?? -9999, width }}>{children}</div>,
    document.body,
  );
}

export function MenuItem({ icon, label, checked, onClick, trailing, disabled, title, className = '' }) {
  return (
    <button type="button" className={`menu-item ${className}`} onClick={onClick} disabled={disabled} title={title}>
      {icon && <span className="menu-icon">{typeof icon === 'string' ? <Icon name={icon} size={17} /> : icon}</span>}
      <span className="menu-text"><span className="menu-label">{label}</span></span>
      {trailing}
      {checked && <Icon name="check" size={17} className="menu-check" />}
    </button>
  );
}

export const MenuSection = ({ title, children }) => (
  <div className="menu-section">{title && <div className="menu-section-title">{title}</div>}{children}</div>
);

// A text-style trigger that opens a popover.
export function Trigger({ children, menu, width = 300, placement = 'top-end', className = '', title, label, disabled, menuClassName }) {
  const { anchor, open, close, toggle } = usePopover();
  const visible = open && !disabled;
  return <>
    <button ref={anchor} type="button" className={`trigger ${open ? 'active' : ''} ${className}`} onClick={toggle} title={title} aria-label={label} aria-expanded={visible} disabled={disabled}>{children}</button>
    <Popover anchor={anchor} open={visible} onClose={close} placement={placement} width={width} className={menuClassName}>{visible && menu(close)}</Popover>
  </>;
}

// ---------------------------------------------------------------- markdown
export const pointAnchor = (x, y) => ({
  atPointer: true,
  current: { getBoundingClientRect: () => ({ left: x, right: x, top: y, bottom: y, width: 0, height: 0 }), contains: () => false },
});

export function copyFilePath(path) {
  navigator.clipboard.writeText(path);
  notify('Path copied');
}

export function FileContextMenu({ menu, sessionId, onOpen, onClose, copyPath }) {
  if (!menu) return null;
  const { path, dir, anchor } = menu;
  const open = onOpen || (sessionId ? path => openFile(sessionId, path) : null);
  return (
    <Popover anchor={anchor} open onClose={onClose} placement="bottom-start">
      {open && <MenuItem icon={dir ? 'folder' : 'fileText'} label="Open" onClick={() => { onClose(); open(path); }} />}
      {!!sessionId && !dir && <MenuItem icon="download" label="Download" onClick={() => { onClose(); downloadFile(sessionId, path); }} />}
      <MenuItem icon="copy" label="Copy path" onClick={() => { onClose(); copyFilePath(copyPath ?? path); }} />
    </Popover>
  );
}

const renderer = new marked.Renderer();
const codeLanguage = lang => (lang ?? '').split(/\s/)[0].toLowerCase();
renderer.code = ({ text, lang, streaming }) => {
  const language = escapeHtml(codeLanguage(lang) || 'text');
  return `<div class="code-block"><div class="code-head"><span>${language}</span><button type="button" class="code-copy" data-copy="1">Copy</button></div><pre><code class="hljs" data-language="${language}">${streaming ? '' : escapeHtml(text)}</code></pre></div>`;
};
// Inline code that looks like a file path (`src/app.ts`, `README.md`) opens in the file preview, with a subtle file-type glyph.
const FILE_EXT = /\.(md|markdown|mdx|txt|rst|py|js|mjs|cjs|jsx|ts|tsx|json|ya?ml|toml|ini|cfg|sh|bash|zsh|c|h|cc|cpp|hpp|cu|cuh|rs|go|java|kt|swift|rb|php|css|scss|html|xml|sql|lua|r|pl|diff|patch|cmake|f90|f|png|jpe?g|gif|svg|webp|bmp|ico|csv|tsv|pdf|log|lock|env)$/i;
const KNOWN_FILES = /^(Makefile|Dockerfile|LICENSE|CMakeLists\.txt|Gemfile|Procfile|Justfile)$/i;
const GIT_REF_PREFIX = /^(origin|upstream|refs)\//i;
export function fileBadgeKind(path = '') {
  const clean = String(path);
  if (clean.endsWith('/')) return 'folder';
  const ext = clean.split('/').pop().split('.').pop().toLowerCase();
  if (['jsx', 'tsx'].includes(ext)) return 'jsx';
  if (['css', 'scss', 'less', 'json', 'yaml', 'yml', 'toml'].includes(ext)) return 'braces';
  if (['md', 'markdown', 'mdx', 'txt', 'rst', 'pdf'].includes(ext)) return 'doc';
  if (['png', 'jpg', 'jpeg', 'gif', 'svg', 'webp', 'bmp', 'ico'].includes(ext)) return 'image';
  return 'code';
}
export function looksLikePath(text) {
  if (!text || text.length >= 240 || /\s/.test(text) || /^[a-z]+:\/\//i.test(text) || text.startsWith('-')) return false;
  if (!/^(~|\.{1,2})?\/?[\p{L}\p{N}_.@+-]+(\/[\p{L}\p{N}_.@+-]+)*\/?$/u.test(text)) return false;
  if (GIT_REF_PREFIX.test(text)) return false;
  if (text.endsWith('/')) return text.length > 1;
  const last = text.split('/').pop();
  return FILE_EXT.test(last) || KNOWN_FILES.test(last) || /^\.[a-z][a-z0-9._-]*$/i.test(last);
}
renderer.codespan = ({ text }) => {
  const escaped = escapeHtml(text);
  const path = text.replace(/:\d+(?::\d+)?$/, '');
  if (!looksLikePath(path)) return `<code>${escaped}</code>`;
  const parts = text.split('/').filter(Boolean);
  const label = parts.length >= 3 && !text.endsWith('/') ? escapeHtml(parts.at(-1)) : escaped;
  return `<code class="file-ref" data-kind="${fileBadgeKind(path)}" data-path="${escaped}" title="${escaped}">${label}</code>`;
};
const defaultTable = renderer.table;
renderer.table = function (token) {
  const cls = isWideTable(token) ? 'table-wrap wide' : 'table-wrap';
  return `<div class="${cls}">${defaultTable.call(this, token)}</div>`;
};
marked.setOptions({ gfm: true, breaks: false, renderer });
marked.use(tildeCodeFixExtension);
marked.use(mathExtension);
// Make local file URLs and root-level "file.ts:12" links ordinary paths before
// sanitization. Both get the same checks as relative paths, including for images.
DOMPurify.addHook('uponSanitizeAttribute', (node, data) => {
  const link = node.tagName === 'A' && data.attrName === 'href';
  if (!link && !(node.tagName === 'IMG' && data.attrName === 'src')) return;
  data.attrValue = data.attrValue.replace(/^file:\/\/(?:localhost)?\/+/i, '/');
  if (link && /^[\w.+-]+:\d+(?::\d+)?(?:#.*)?$/.test(data.attrValue) && looksLikePath(data.attrValue.split(':')[0])) {
    data.attrValue = `./${data.attrValue}`;
  }
});
DOMPurify.addHook('afterSanitizeAttributes', node => { if (node.tagName === 'A') { node.setAttribute('target', '_blank'); node.setAttribute('rel', 'noreferrer'); } });

const sanitizeMarkdown = html => DOMPurify.sanitize(html, { USE_PROFILES: { html: true }, FORBID_ATTR: ['srcset'] });

// A reply that is still being written: render the blocks that changed and leave the rest of it alone
// (markdown-blocks.js).
// The words a reply has just written fade in, as they come: the text a redrawn block adds to what it said
// before (a block whose earlier text changed is redrawn as it is, with nothing fading).
function fadeInTail(nodes, count) {
  const texts = [];
  for (const node of nodes) {
    if (node.nodeType === 1) { const walker = document.createTreeWalker(node, NodeFilter.SHOW_TEXT); while (walker.nextNode()) texts.push(walker.currentNode); }
  }
  for (let i = texts.length - 1; i >= 0 && count > 0; i--) {
    const node = texts[i], length = node.data.length;
    if (!node.data.trim() || node.parentElement?.closest('.katex, svg, .code-block')) { count -= length; continue; }
    const take = Math.min(length, count), span = document.createElement('span');
    span.className = 'md-fresh'; span.textContent = node.data.slice(length - take);
    node.data = node.data.slice(0, length - take); node.after(span);
    count -= take;
  }
}

function markdownFragment(tokens, documentPath, ids) {
  const clean = withMath(() => marked.Parser.parse(tokens, marked.defaults), sanitizeMarkdown);
  if (documentPath !== undefined) return prepareFileFragment(clean, documentPath, ids);
  const template = document.createElement('template');
  template.innerHTML = clean;
  return template.content;
}

// Keep an unfinished row too. Only its changing cells need new contents, and
// extending a plain text node in place preserves a selection inside that cell.
function updateCell(cell, fresh) {
  if (cell.isEqualNode(fresh)) return;
  const text = cell.firstChild, next = fresh.firstChild;
  if (text?.nodeType === Node.TEXT_NODE && !text.nextSibling && next?.nodeType === Node.TEXT_NODE && !next.nextSibling && next.data.startsWith(text.data)) {
    text.appendData(next.data.slice(text.length));
  } else {
    cell.replaceChildren(...fresh.childNodes);
  }
}

function updateRows(block, before, after, documentPath) {
  const kept = unchangedRows(before, after);
  if (kept === null) return false;
  const table = after.type === 'table', key = table ? 'rows' : 'items';
  const oldCount = before[key].length, rows = after[key];
  if (oldCount > kept + 1 || rows.length < oldCount) return false;
  if (rows.length === kept) return true;

  // Parse and sanitize a complete, valid table/list, but with just the changed
  // suffix. Keep marked's whitespace between children and its trailing newline.
  const fragment = markdownFragment([{ ...after, [key]: rows.slice(kept) }], documentPath);
  const wrapper = block.nodes[0];
  const body = table ? wrapper.querySelector('tbody') : wrapper;
  const fresh = table ? fragment.querySelector('tbody') : fragment.firstElementChild;
  if (table) wrapper.classList.toggle('wide', isWideTable(after));
  if (!body) { wrapper.querySelector('table').append(fresh); return true; }
  if (!table) fresh.firstElementChild.previousSibling?.remove(); // leading newline inside ul/ol
  if (oldCount > kept) {
    const row = body.lastElementChild, first = fresh.firstElementChild;
    if (table) {
      for (let i = 0; i < row.cells.length; i++) updateCell(row.cells[i], first.cells[i]);
    } else updateCell(row, first);
    first.nextSibling?.remove();
    first.remove();
  }
  while (fresh.firstChild) body.appendChild(fresh.firstChild);
  return true;
}

function updateMarkdownBlocks(root, shown, text, streaming, documentPath, readFile) {
  const next = markdownBlocks(marked, text, shown.parsed, streaming);
  const { drawn, ids } = shown;
  let kept = unchangedBlocks(shown.parsed, next);
  const previous = shown.parsed.blocks[kept]?.tokens[0], token = next.blocks[kept]?.tokens[0];
  if (drawn[kept]?.pending && next.context === shown.parsed.context && token?.type === 'code' && token.lang === previous.lang) {
    const block = drawn[kept], node = block.pending;
    if (token.text.startsWith(previous.text)) node.appendData(token.text.slice(previous.text.length));
    else if (previous.text.startsWith(token.text)) node.deleteData(token.text.length, previous.text.length - token.text.length);
    else node.data = token.text;
    if (!token.streaming) {
      block.stopSyntax = highlight(node.parentNode, codeLanguage(token.lang));
      block.pending = null;
    }
    kept++;
  } else if (next.context !== 'whole' && next.context === shown.parsed.context && next.source.startsWith(shown.parsed.source)
    && updateRows(drawn[kept], previous, token, documentPath)) {
    kept++;
  }
  shown.parsed = next;
  if (kept === drawn.length && kept === next.blocks.length) return;
  let said = '';
  const added = [];
  for (const block of drawn.splice(kept)) {
    block.dispose?.();
    block.stopSyntax?.();
    for (const id of block.ids) ids.delete(id);
    for (const node of block.nodes) { said += node.textContent; node.remove(); }
  }
  for (const { tokens } of next.blocks.slice(kept)) {
    const before = ids.size;
    const fragment = markdownFragment(tokens, documentPath, ids);
    const pending = tokens[0].streaming ? fragment.querySelector('code').appendChild(document.createTextNode(tokens[0].text)) : null;
    const nodes = [...fragment.childNodes];
    // Per-cell fade wrappers would split text nodes and animate the entire table.
    if (!streamRows(tokens[0])) added.push(...nodes);
    // Images load once they are on the page; only this block's are looked at.
    const images = readFile && fragment.querySelectorAll('img');
    if (readFile) for (const old of fragment.querySelectorAll('.markdown-image-error')) old.remove();
    root.append(fragment);
    drawn.push({ nodes, pending, ids: ids.size === before ? [] : [...ids].slice(before),
      stopSyntax: pending ? null : highlightBlocks(nodes), dispose: images?.length ? loadImageBatch(images, readFile) : null });
  }
  const now = added.map(node => node.textContent).join('');
  const saidTrimmed = said.trimEnd(), nowTrimmed = now.trimEnd();
  if (nowTrimmed.length > saidTrimmed.length && nowTrimmed.startsWith(saidTrimmed)) fadeInTail(added, now.length - said.length);
}

// Store only inert HTML. File reads, images, selection and worker jobs belong
// to a particular mount and must never be shared between sessions.
const markdownCache = renderCache(2_000_000);
export const Markdown = memo(function Markdown({ text, streaming, sessionId, documentPath, refreshKey }) {
  const root = useRef(null);
  const [menu, setMenu] = useState(null);
  // Decided when the reply appears and kept for as long as it is on screen, so that nothing is rebuilt at
  // the moment it finishes either.
  const incremental = useRef(!!streaming).current;
  const shown = useRef(null);
  const readFile = useMemo(() => sessionId && documentPath !== undefined
    ? path => api('files.read', { id: sessionId, path }) : null, [sessionId, documentPath]);
  const html = useMemo(() => {
    if (incremental) return null;
    const key = `${JSON.stringify(documentPath)}\n${text ?? ''}`;
    const cached = markdownCache.get(key);
    if (cached !== undefined) return cached;
    const clean = withMath(() => marked.parse(text ?? ''), sanitizeMarkdown);
    const result = documentPath !== undefined ? prepareFileMarkdown(clean, documentPath) : clean;
    markdownCache.put(key, result);
    return result;
  }, [incremental, text, documentPath]);
  useLayoutEffect(() => {
    if (!incremental && root.current) return highlightBlocks([root.current]);
  }, [incremental, html]);
  useEffect(() => {
    if (!incremental && readFile && root.current) return loadMarkdownImages(root.current, readFile);
  }, [incremental, html, readFile, refreshKey]);
  useLayoutEffect(() => {
    if (!incremental || !root.current) return;
    shown.current ??= { parsed: { context: null, blocks: [] }, drawn: [], ids: new Set() }; // what the reply said, and the nodes of each block
    updateMarkdownBlocks(root.current, shown.current, text, streaming, documentPath, readFile);
  }, [incremental, text, streaming, readFile, documentPath]);
  useLayoutEffect(() => () => {
    for (const block of shown.current?.drawn ?? []) { block.dispose?.(); block.stopSyntax?.(); }
    shown.current = null;
  }, []);
  const onClick = e => {
    const copy = e.target.closest('[data-copy]');
    if (copy) {
      navigator.clipboard.writeText(copy.closest('.code-block').querySelector('code').textContent);
      copy.textContent = 'Copied'; setTimeout(() => { copy.textContent = 'Copy'; }, 1400);
      return;
    }
    const target = markdownTarget(e.target, documentPath);
    if (!target) return;
    if (target.link) e.preventDefault();
    if (target.kind === 'external') api('shell.openExternal', { url: target.url });
    else if (target.kind === 'anchor') scrollMarkdownAnchor(root.current, target.fragment);
    else if (target.kind === 'file') {
      if (sessionId) openFile(sessionId, target.path, target.line);
      else if (!target.preview) window.dispatchEvent(new CustomEvent('iris:open-file', { detail: target.path }));
    }
  };
  const onContextMenu = e => {
    const target = markdownTarget(e.target, documentPath);
    if (target?.kind !== 'file') return;
    e.preventDefault();
    e.stopPropagation();
    const { path, dir = path.endsWith('/') } = target;
    setMenu({ path, dir, anchor: pointAnchor(e.clientX, e.clientY) });
  };
  return <>
    <div ref={root} className={`markdown ${streaming ? 'streaming' : ''}`} onClick={onClick} onContextMenu={onContextMenu}
      dangerouslySetInnerHTML={incremental ? undefined : { __html: html }} />
    <FileContextMenu menu={menu} sessionId={sessionId} onClose={() => setMenu(null)} />
  </>;
});

// Something in progress, as dots in motion (the motion is in workspace.css). kind says what is going on:
// 'swap' (four dots changing places: a step is under way), 'tumble' (three dots turning in space: thinking) or
// 'orbit' (three dots circling in a row: writing). spectrum: in the conversation the dots are coloured.
export function Spinner({ size = 14, spectrum = false, kind = 'tumble' }) {
  return <span className={`spinner ${kind} ${spectrum ? 'spectrum' : ''}`} data-kind={kind} style={{ width: size, height: size }} aria-hidden="true"><i /><i /><i />{kind === 'swap' && <i />}</span>;
}

export function Modal({ title, onClose, children, width = 640, footer }) {
  useEffect(() => {
    const onKey = e => {
      if (e.key !== 'Escape' || e.defaultPrevented || e.isComposing) return;
      e.preventDefault();
      onClose();
    };
    document.addEventListener('keydown', onKey);
    return () => document.removeEventListener('keydown', onKey);
  }, [onClose]);
  return createPortal(
    <div className="modal-backdrop" onMouseDown={e => { if (e.target === e.currentTarget) onClose(); }}>
      <div className="modal" style={{ width }} role="dialog" aria-modal="true" aria-label={title}>
        <div className="modal-head"><h2>{title}</h2><button type="button" className="icon-button" onClick={onClose} aria-label="Close"><Icon name="x" size={18} /></button></div>
        <div className="modal-body">{children}</div>
        {footer && <div className="modal-foot">{footer}</div>}
      </div>
    </div>,
    document.body,
  );
}

export const shortPath = (path, home) => home && path?.startsWith(home) ? '~' + path.slice(home.length) : path;
export const baseName = path => path?.split('/').filter(Boolean).pop() ?? path ?? '';

// A width the user can drag (sidebar, file pane, file tree), remembered across launches.
// `edge`: which side of the element the handle sits on; dragging away from the element widens it.
export function useResizable(key, initial, min, max, edge = 'right') {
  const storageKey = `iris.width.${key}`;
  const clamp = w => Math.round(Math.min(max, Math.max(min, w)));
  const [width, setWidth] = useState(() => { const saved = Number(localStorage.getItem(storageKey)); return saved ? clamp(saved) : initial; });
  const onPointerDown = e => {
    e.preventDefault();
    const startX = e.clientX, startW = width;
    let last = startW;
    document.body.classList.add('resizing');
    const move = ev => { last = clamp(startW + (edge === 'right' ? ev.clientX - startX : startX - ev.clientX)); setWidth(last); };
    const up = () => {
      window.removeEventListener('pointermove', move); window.removeEventListener('pointerup', up);
      document.body.classList.remove('resizing');
      localStorage.setItem(storageKey, String(last));
    };
    window.addEventListener('pointermove', move); window.addEventListener('pointerup', up);
  };
  const reset = () => { setWidth(initial); localStorage.removeItem(storageKey); };
  const handle = <div className={`resize-handle ${edge}`} role="separator" aria-orientation="vertical" onPointerDown={onPointerDown} onDoubleClick={reset} />;
  return [width, handle];
}
