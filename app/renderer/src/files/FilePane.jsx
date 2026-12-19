// File preview: tabs of open files, a rendered or source preview, and the conversation's folder tree.
import { memo, useEffect, useEffectEvent, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { highlight as highlightCode } from '../syntax.js';
import { Icon } from '../Icons.jsx';
import { FileContextMenu, MenuItem, Markdown, Popover, Spinner, baseName, copyFilePath, pointAnchor, usePopover, useResizable } from '../ui.jsx';
import { ImagePreview } from './ImagePreview.jsx';
import { changeStats } from '../conversation/diffs.js';
import { DiffHunk } from '../conversation/DiffHunk.jsx';
import { liveReview, reviewChanges, reviewTurn } from '../conversation/transcript.js';
import { prepareCodePreview, readPreview, shouldAutoRefreshPreview } from './file-preview-view.js';
import { changedFiles, fileRefresh } from './file-refresh.js';
import { relativeSessionPath } from './file-paths.js';
import { api, closeFile, downloadFile, openFile, set as setStore, setFilePaneOpen, setFiles, useStore, useTranscript } from '../store.js';

const LANGS = { js: 'javascript', mjs: 'javascript', cjs: 'javascript', jsx: 'javascript', ts: 'typescript', tsx: 'typescript', py: 'python', sh: 'bash', zsh: 'bash', bash: 'bash',
  yml: 'yaml', yaml: 'yaml', toml: 'ini', ini: 'ini', cfg: 'ini', json: 'json', rs: 'rust', go: 'go', c: 'c', h: 'c', cc: 'cpp', cpp: 'cpp', hpp: 'cpp', cu: 'cpp',
  java: 'java', kt: 'kotlin', swift: 'swift', rb: 'ruby', php: 'php', css: 'css', scss: 'scss', less: 'less', html: 'xml', xml: 'xml', svg: 'xml', sql: 'sql',
  lua: 'lua', r: 'r', pl: 'perl', diff: 'diff', patch: 'diff', makefile: 'makefile', mk: 'makefile', md: 'markdown', markdown: 'markdown', graphql: 'graphql' };
const extOf = path => { const name = path.split('/').pop().toLowerCase(); return name === 'makefile' ? 'makefile' : name.includes('.') ? name.split('.').pop() : ''; };
export const iconFor = name => {
  const ext = extOf(name);
  if (['md', 'markdown', 'txt', 'rst', 'pdf'].includes(ext)) return 'fileText';
  if (['png', 'jpg', 'jpeg', 'gif', 'webp', 'svg', 'bmp', 'ico'].includes(ext)) return 'fileImage';
  if (LANGS[ext]) return 'fileCode';
  return 'fileAny';
};
export const sizeLabel = n => n < 1024 ? `${n} B` : n < 1 << 20 ? `${(n / 1024).toFixed(1)} KB` : `${(n / 1048576).toFixed(1)} MB`;
const textSize = text => sizeLabel(new TextEncoder().encode(text).length);
const absolute = (cwd, path) => !cwd || path.startsWith('/') ? path : `${cwd.replace(/\/$/, '')}/${path}`;

// Only mounted views listen. An unrelated change must not cancel a pending read.
function useRefresh(listeners, handler) {
  const refresh = useEffectEvent(handler);
  useEffect(() => {
    listeners.add(refresh);
    return () => { listeners.delete(refresh); };
  }, [listeners]);
}

// Folder listings per session, so reopening the tree shows cached entries while it refreshes.
const listings = new Map();
function useListing(sessionId, rel, listeners) {
  const key = `${sessionId}\n${rel}`;
  const [state, setState] = useState(() => listings.get(key) ?? null);
  const [version, setVersion] = useState(0);
  useRefresh(listeners, change => {
    if (change.directory(rel, state)) setVersion(v => v + 1);
  });
  useEffect(() => {
    let alive = true;
    api('files.list', { id: sessionId, path: rel }).then(r => {
      if (!alive) return;
      listings.delete(key);
      listings.set(key, r);
      if (listings.size > 64) listings.delete(listings.keys().next().value);
      setState(r);
    }, e => { if (alive) setState({ error: e.message }); });
    return () => { alive = false; };
  }, [key, version]);
  return state;
}

// Saves a copy of the file where the person chooses.
export function DownloadButton({ sessionId, path, className = 'tool-button', label }) {
  const [busy, setBusy] = useState(false);
  return <button className={className} disabled={busy} title="Download" aria-label={`Download ${path.split('/').pop()}`}
    onClick={async e => { e.stopPropagation(); setBusy(true); try { await downloadFile(sessionId, path); } finally { setBusy(false); } }}>
    {busy ? <Spinner size={13} /> : <Icon name="download" size={15} />}{label}
  </button>;
}

// Version-control internals and OS clutter stay out of the tree (as in editors' default excludes).
const HIDDEN_ENTRIES = new Set(['.git', '.hg', '.svn', 'CVS', '.DS_Store', 'Thumbs.db']);
const TreeDir = memo(function TreeDirectory({ sessionId, cwd, rel, depth, active, listeners }) {
  const listing = useListing(sessionId, rel, listeners);
  const expanded = useStore(s => s.files[sessionId]?.expanded);
  const [menu, setMenu] = useState(null); // { path, anchor } of a right-clicked file
  const paddingLeft = 8 + depth * 14;
  if (!listing || listing.error) return (
    <div className={`fp-tree-row ${listing ? 'error' : 'muted'}`} style={{ paddingLeft: paddingLeft + 4 }}>
      {listing ? listing.error : <Spinner size={11} />}
    </div>
  );
  const entries = listing.entries.filter(entry => !HIDDEN_ENTRIES.has(entry.name));
  if (!entries.length && depth === 0) return <div className="fp-tree-row muted" style={{ paddingLeft: 12 }}>Empty folder</div>;
  return <>{entries.map(entry => {
    const path = rel ? `${rel}/${entry.name}` : entry.name;
    if (entry.dir) {
      const open = expanded?.[path] === true;
      return (
        <div key={path}>
          <button className="fp-tree-row" style={{ paddingLeft }} aria-expanded={open} onClick={() => setFiles(sessionId, { expanded: { ...expanded, [path]: !open } })}>
            <Icon name={open ? 'chevronDown' : 'chevronRight'} size={14} className="fp-caret" /><span className="fp-name">{entry.name}</span>
          </button>
          {open && <TreeDir sessionId={sessionId} cwd={cwd} rel={path} depth={depth + 1} active={active} listeners={listeners} />}
        </div>
      );
    }
    return (
      <button key={path} className={`fp-tree-row file ${active === path ? 'active' : ''}`} style={{ paddingLeft: paddingLeft + 18 }} onClick={() => openFile(sessionId, path)} title={path}
        onContextMenu={e => { e.preventDefault(); setMenu({ path, anchor: pointAnchor(e.clientX, e.clientY) }); }}>
        <Icon name={iconFor(entry.name)} size={15} className="fp-file-icon" /><span className="fp-name">{entry.name}</span>
      </button>
    );
  })}
  {/* Copied as the pane's own menu copies one: the whole path. */}
  {menu && <FileContextMenu menu={menu} sessionId={sessionId} copyPath={absolute(cwd, menu.path)} onClose={() => setMenu(null)} />}</>;
});

// line: the line a link in the conversation pointed at. It is brought into view and marked.
function CodeView({ view, ext, line, lineAt }) {
  const { displayedText: text, lineCount, highlight, wrapped } = view;
  const box = useRef(null);
  const revealed = useRef(null);
  const [mark, setMark] = useState(null);
  useLayoutEffect(() => {
    const source = box.current?.querySelector('.fp-source');
    const height = source ? parseFloat(getComputedStyle(source).lineHeight) : 0;
    if (!line || wrapped || line > lineCount || !(height > 0)) { setMark(null); return; }
    const top = source.offsetTop + (line - 1) * height;
    setMark({ top, height });
    const scroller = box.current.closest('.fp-content');
    if (scroller && revealed.current !== lineAt) {
      revealed.current = lineAt;
      const offset = box.current.getBoundingClientRect().top - scroller.getBoundingClientRect().top + scroller.scrollTop;
      scroller.scrollTo({ top: Math.max(0, offset + top - scroller.clientHeight / 3) });
    }
  }, [line, lineAt, lineCount, wrapped, text]);
  useLayoutEffect(() => {
    if (highlight && Object.hasOwn(LANGS, ext)) return highlightCode(box.current.querySelector('.fp-source code'), LANGS[ext]);
  }, [text, ext, highlight]);
  const showGutter = !wrapped || lineCount <= 1;
  return (
    <div ref={box} className={`fp-code ${wrapped ? 'wrap' : ''}`}>
      {mark && <div className="fp-line-mark" style={mark} />}
      {showGutter && <pre className="fp-gutter" aria-hidden="true">{Array.from({ length: lineCount }, (_, i) => i + 1).join('\n')}</pre>}
      <pre className="fp-source"><code className="hljs">{text}</code></pre>
    </div>
  );
}

const previewBytes = dataUrl => Uint8Array.fromBase64(dataUrl.slice(dataUrl.indexOf(',') + 1));

function PdfPreview({ dataUrl, name }) {
  const [url, setUrl] = useState(null);
  useEffect(() => {
    const bytes = previewBytes(dataUrl);
    const objectUrl = URL.createObjectURL(new Blob([bytes], { type: 'application/pdf' }));
    setUrl(objectUrl);
    return () => URL.revokeObjectURL(objectUrl);
  }, [dataUrl]);
  return url ? <iframe className="fp-pdf" src={url} title={`PDF: ${name}`} /> : <div className="fp-empty"><Spinner /></div>;
}

function DirectoryPreview({ sessionId, listing }) {
  const [menu, setMenu] = useState(null);
  const entries = listing.entries ?? [];
  const base = listing.path.replace(/\/$/, '');
  return (
    <div className="fp-dir-view">
      <div className="fp-dir-head">
        <Icon name="folderOpen" size={15} />
        <span>{entries.length} {entries.length === 1 ? 'item' : 'items'}</span>
      </div>
      {!entries.length && <div className="fp-empty">Empty folder</div>}
      <div className="fp-dir-list">
        {entries.map(entry => {
          const full = `${base}/${entry.name}${entry.dir ? '/' : ''}`;
          return (
            <button key={entry.name} type="button" className="fp-dir-row" onClick={() => openFile(sessionId, full)}
              onContextMenu={e => { e.preventDefault(); setMenu({ path: full, dir: entry.dir, anchor: pointAnchor(e.clientX, e.clientY) }); }}>
              <Icon name={entry.dir ? 'folder' : iconFor(entry.name)} size={15} className="fp-file-icon" />
              <span className="fp-name">{entry.name}</span>
            </button>
          );
        })}
      </div>
      <FileContextMenu menu={menu} sessionId={sessionId} onClose={() => setMenu(null)} />
    </div>
  );
}

// Keyed by session and path: switching targets resets the view, refreshing keeps it.
const Preview = memo(function Preview({ sessionId, path, listeners, reveal, positions }) {
  const [{ file, dirListing, error }, setPreview] = useState({});
  const content = useRef(null);
  const ready = !!(file || dirListing);
  // Save the viewport on tab switches. Only an explicit line link may
  // override it; refreshing the current document never scrolls it back.
  useLayoutEffect(() => {
    if (!ready) return;
    const node = content.current;
    const position = positions.current.get(path);
    if (position && !reveal?.line) node.scrollTo(position);
    return () => { positions.current.set(path, { top: node.scrollTop, left: node.scrollLeft }); };
  }, [ready, path, positions]);
  const [source, setSource] = useState(!!reveal?.line);
  useLayoutEffect(() => { setSource(!!reveal?.line); }, [reveal]);
  const [expanded, setExpanded] = useState(false);
  const [wrapOverride, setWrapOverride] = useState(null);
  const ext = extOf(path);
  const filePath = file?.path ?? path;
  const markdown = file?.kind === 'text' && (ext === 'md' || ext === 'markdown');
  const [version, setVersion] = useState(0);
  const [refreshKey, setRefreshKey] = useState(0);
  useRefresh(listeners, change => {
    if (shouldAutoRefreshPreview(file, change.manual) &&
        (change.file(filePath) || (!file && change.directory(path, dirListing)))) setVersion(v => v + 1);
    if (markdown && !source && change.images(content.current)) setRefreshKey(v => v + 1);
  });
  useEffect(() => {
    let alive = true;
    if (error) setPreview({});
    readPreview(api, sessionId, path, !!dirListing).then(next => { if (alive) setPreview(next); });
    return () => { alive = false; };
  }, [sessionId, path, version]);
  const cleanPath = path.length > 1 && path.endsWith('/') ? path.slice(0, -1) : path;
  const parts = cleanPath.split('/');
  const crumbs = parts.length > 4 ? [parts[0], '…', ...parts.slice(-3)] : parts;
  const svg = file?.kind === 'image' && ext === 'svg' && !!file.dataUrl;
  // Keep SVG in an image context, never insert its markup into the renderer.
  const code = useMemo(() => {
    if (svg && source) return new TextDecoder().decode(previewBytes(file.dataUrl));
    if (file?.kind === 'text' && (!markdown || source)) return file.content;
    return null;
  }, [file, markdown, svg, source]);
  const codeView = useMemo(() => code == null ? null : prepareCodePreview(code, { expanded, wrapOverride }),
    [code, expanded, wrapOverride]);
  return (
    <div className="fp-preview">
      <div className="fp-crumbs">
        <span className="fp-crumb-path">{crumbs.map((c, i) => <span key={i} className={i === crumbs.length - 1 ? 'last' : ''}>{c}</span>)}</span>
        {(markdown || svg) && <button className={`tool-button ${source ? 'on' : ''}`} onClick={() => setSource(s => !s)} title={source ? 'Show preview' : 'Show source'} aria-label="Toggle source" aria-pressed={source}><Icon name="code" size={16} /></button>}
        {codeView && <button className={`tool-button ${codeView.wrapped ? 'on' : ''}`} disabled={codeView.maxLineLength > 50000 && expanded} onClick={() => setWrapOverride(!codeView.wrapped)} title={codeView.wrapped ? 'Disable line wrap' : 'Wrap lines'} aria-label="Toggle line wrap" aria-pressed={codeView.wrapped}><Icon name="wrap" size={15} /></button>}
        {file && <DownloadButton sessionId={sessionId} path={filePath} />}
      </div>
      {codeView && (codeView.previewLimited || codeView.longLines) && (
        <div className="fp-notice">
          <span className="fp-notice-text">
            {`${codeView.longLines ? 'Long single-line file' : 'Large file'} (${sizeLabel(file.size)})`}
            {codeView.previewLimited
              ? ` · showing first ${textSize(codeView.displayedText)}${codeView.wrapped ? ' wrapped' : ''}`
              : !codeView.highlight ? ' · syntax highlighting paused for speed' : ''}
          </span>
          <span className="fp-notice-actions">
            {codeView.previewLimited && (
              <button type="button" className="fp-notice-btn" onClick={() => setExpanded(true)}>
                Show {file.truncated ? `${textSize(file.content)} preview` : 'full file'}
              </button>
            )}
            <button type="button" className="fp-notice-btn primary" onClick={() => downloadFile(sessionId, filePath)}>
              Download
            </button>
          </span>
        </div>
      )}
      <div className="fp-content" ref={content}>
        {error && <div className="fp-empty error"><Icon name="alert" size={15} /> {error}</div>}
        {!error && !file && !dirListing && <div className="fp-empty"><Spinner /></div>}
        {dirListing && <DirectoryPreview sessionId={sessionId} listing={dirListing} />}
        {file?.kind === 'image' && !codeView && (file.dataUrl ? <div className="fp-image"><ImagePreview src={file.dataUrl} alt={parts.at(-1)} /></div> : <div className="fp-empty">Image too large to preview · {sizeLabel(file.size)}</div>)}
        {file?.kind === 'pdf' && (file.dataUrl ? <PdfPreview dataUrl={file.dataUrl} name={parts.at(-1)} /> : <div className="fp-empty">PDF too large to preview · {sizeLabel(file.size)} (32 MB limit)</div>)}
        {file?.kind === 'binary' && <div className="fp-empty"><Icon name="fileAny" size={16} /> Binary file · {sizeLabel(file.size)}</div>}
        {markdown && !source && <div className="fp-markdown"><Markdown text={file.content} sessionId={sessionId} documentPath={filePath} refreshKey={refreshKey} /></div>}
        {codeView && <CodeView view={codeView} ext={ext} line={reveal?.line} lineAt={reveal?.at} />}
        {file?.truncated && file.kind === 'text' && <div className="fp-truncated">First {textSize(file.content)} of {sizeLabel(file.size)}</div>}
      </div>
    </div>
  );
});

// The change review: every file one turn changed, as diffs.
function ChangesView({ sessionId, turnKey, entries, cwd }) {
  const turn = useMemo(() => reviewTurn(entries, turnKey), [entries, turnKey]);
  const live = useTranscript(sessionId, t => liveReview(t, turn));
  const changes = useMemo(() => reviewChanges(turn, live), [turn, live]);
  return (
    <div className="fp-preview">
      <div className="fp-content changes">
        {!changes.length && <div className="diff-gap">No changes applied.</div>}
        {changes.map((change, index) => {
          const { added, removed, written } = changeStats(change);
          const pending = change.hunks.every(h => h.streaming || h.preview);
          return (
            <section key={change.path} className="change-file">
              <button className="change-head" disabled={pending} onClick={() => openFile(sessionId, change.path)} title={pending ? 'Preview' : 'Open file'}>
                <Icon name={iconFor(change.path)} size={15} /><span className="change-path" title={change.path}>{relativeSessionPath(cwd, change.path) ?? change.path}</span>
                {written > 0 && <span>{written} {written === 1 ? 'line' : 'lines'} written</span>}
                {(!written || added > 0 || removed > 0) && <><span className="plus">+{added}</span><span className="minus">−{removed}</span></>}
              </button>
              <div className="change-body">
                {change.hunks.map((h, i) => <DiffHunk key={i} hunk={h} first={!index && !i} />)}
              </div>
            </section>
          );
        })}
      </div>
    </div>
  );
}

export function FilePane({ session }) {
  const { id, cwd } = session;
  const { tabs, active, changes, reveal, tree = false } = useStore(s => s.files[id]) ?? { tabs: [] };
  const positions = useRef(new Map());
  useEffect(() => {
    for (const path of positions.current.keys()) if (!tabs.includes(path)) positions.current.delete(path);
  }, [tabs]);
  const hasFile = !!(active || changes);
  const maximized = useStore(s => s.filePaneMax);
  // The pane and its file tree are both draggable (double-click a handle to reset).
  const [paneWidth, paneHandle] = useResizable('file-pane', 760, 420, 1400, 'left');
  const [treeWidth, treeHandle] = useResizable('file-tree', 280, 180, 520, 'left');
  const menu = usePopover();
  const home = useStore(s => s.userHome);
  const listeners = useMemo(() => new Set(), []);
  const { entries } = useTranscript(id, t => ({ entries: t?.entries }));
  const previous = useRef();
  const refresh = (paths, manual = false) => {
    const change = fileRefresh(paths, cwd, home, manual);
    for (const listener of listeners) listener(change);
  };
  useEffect(() => {
    const paths = changedFiles(previous.current, entries, cwd);
    previous.current = entries;
    if (!paths || paths.size) refresh(paths);
  }, [entries, cwd]);
  const target = active ? absolute(cwd, active) : cwd;
  const fileTree = <div className="fp-tree"><TreeDir sessionId={id} cwd={cwd} rel="" depth={0} active={active} listeners={listeners} /></div>;
  return (
    <aside className={`file-pane ${hasFile ? 'has-file' : ''} ${maximized ? 'maximized' : ''}`} style={maximized ? undefined : { width: paneWidth }}>
      {!maximized && paneHandle}
      <div className="fp-bar">
        <div className="fp-tabs">
          {tabs.map(path => (
            <div key={path} className={`fp-tab ${path === active ? 'active' : ''}`} title={path}>
              <button className="fp-tab-name" onClick={() => openFile(id, path)}>{baseName(path)}</button>
              <button className="fp-tab-close" onClick={() => closeFile(id, path)} aria-label="Close"><Icon name="x" size={13} /></button>
            </div>
          ))}
          {changes && <div className={`fp-tab ${!active ? 'active' : ''}`}>
            <button className="fp-tab-name" onClick={() => setFiles(id, { active: null })}>Changes</button>
            <button className="fp-tab-close" onClick={() => setFiles(id, { changes: null })} aria-label="Close"><Icon name="x" size={13} /></button>
          </div>}
          {!tabs.length && !changes && <span className="fp-title">Files</span>}
        </div>
        <div className="fp-actions">
          {hasFile && <button className={`tool-button ${tree ? 'on' : ''}`} onClick={() => setFiles(id, { tree: !tree })} title={tree ? 'Hide file tree' : 'Show file tree'} aria-label="Toggle file tree"><Icon name="listTree" size={16} /></button>}
          <button ref={menu.anchor} className="tool-button" onClick={menu.toggle} title="More" aria-label="More file actions"><Icon name="more" size={16} /></button>
          <Popover anchor={menu.anchor} open={menu.open} onClose={menu.close} width={220} placement="bottom-end">
            <MenuItem icon="refresh" label="Refresh" onClick={() => { menu.close(); refresh(null, true); }} />
            {active && <MenuItem icon="download" label="Download" onClick={() => { menu.close(); downloadFile(id, active); }} />}
            <MenuItem icon="copy" label={active ? 'Copy file path' : 'Copy folder path'} onClick={() => { menu.close(); copyFilePath(target); }} />
            <MenuItem icon="externalLink" label="Reveal in Finder" onClick={() => { menu.close(); api('shell.showInFolder', { path: target }); }} />
            {tabs.length > 0 && <MenuItem icon="x" label="Close all tabs" onClick={() => { menu.close(); tabs.forEach(t => closeFile(id, t)); }} />}
          </Popover>
          <button className="tool-button" onClick={() => setStore({ filePaneMax: !maximized })} title={maximized ? 'Restore' : 'Maximize'} aria-label="Maximize files"><Icon name={maximized ? 'minimize' : 'maximize'} size={15} /></button>
          <button className="tool-button" onClick={() => setFilePaneOpen(false)} title="Close" aria-label="Close files"><Icon name="x" size={16} /></button>
        </div>
      </div>
      <div className="fp-body">
        {active
          ? <Preview key={`${id}\n${active}`} sessionId={id} path={active} listeners={listeners}
              positions={positions} reveal={reveal?.path === active ? reveal : null} />
          : changes ? <ChangesView key={changes} sessionId={id} turnKey={changes} entries={entries} cwd={cwd} />
          : <div className="fp-preview fp-placeholder"><Icon name="folder" size={26} /><span>Open files appear here</span></div>}
        {!hasFile ? fileTree : tree && <div className="fp-tree-wrap" style={{ width: treeWidth }}>{treeHandle}{fileTree}</div>}
      </div>
    </aside>
  );
}
