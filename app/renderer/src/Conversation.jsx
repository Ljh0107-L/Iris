import { Fragment, createContext, memo, useCallback, useContext, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { Icon } from './Icons.jsx';
import { FileContextMenu, Markdown, Spinner, fileBadgeKind, looksLikePath, pointAnchor } from './ui.jsx';
import { changesOf, commandNews, committedBlocks, estimateTokens, failureTitle, finishDisplayBlocks, formatTokens, listsAtTurnEnd, newsLabel, reportOf, retainWorkKeys, toolStates, toolSummary } from './transcript.js';
import { sessionStateOf } from './session-tree.js';
import { api, compactSession, editMessage, lastActivityAt, notify, onFollowRequest, openChanges, openSession, openSettings, stopSession, useStore } from './store.js';
import { VirtualHistory } from './VirtualHistory.jsx';
import { ImagePreview, ImageStrip } from './ImagePreview.jsx';
import { changeStats, hunkLines, liveCallStats } from './diffs.js';
import { Composer } from './Composer.jsx';
import { AskCard } from './Asks.jsx';
import { RewindDialog } from './Rewind.jsx';
import { copyText } from './web-bridge.js';

// Disclosure state belongs to the transcript, not a transient grouped row. A streamed thought can
// become a work group, and groups can split when text arrives. Preserve the user's choices by step ID.
const DisclosureContext = createContext(null);
function useDisclosure(ids) {
  const { expanded, setExpanded, pauseFollowing } = useContext(DisclosureContext);
  const keys = Array.isArray(ids) ? ids : [ids];
  const open = keys.some(id => expanded[id]);
  const setOpen = action => {
    pauseFollowing();
    setExpanded(previous => {
      const next = typeof action === 'function' ? action(keys.some(id => previous[id])) : action;
      return { ...previous, ...Object.fromEntries(keys.map(id => [id, next])) };
    });
  };
  return [open, setOpen];
}
const groupIds = items => items.flatMap(item => item.kind === 'tools'
  ? item.calls.map(call => `group:tool:${call.id}`) : [`group:${item.key}`]);

const textOf = result => (result?.content ?? []).map(c => c.text ?? '').join('').replace(/\s+$/, '');

const baseOf = path => String(path ?? '').split('/').filter(Boolean).pop() ?? '';
// A command without a description, as a readable line: no leading "cd …;" / exports, no heredoc bodies.
const shortCommand = command => {
  const full = String(command ?? '').trim();
  const parts = full.split(/<<-?\s*['"]?\w+['"]?/);
  let c = parts[0].replace(/\s+/g, ' ').trim();
  if (parts.length > 1) c = c.replace(/\s+-$/, '') + ' script'; // "python3 - <<'EOF' …" reads "python3 script"
  c = c.replace(/^(?:(?:cd\s+(?:"[^"]*"|'[^']*'|\S+)|export\s+[^;&]+|set\s+-\w+)\s*(?:&&|;)\s*)+/, '');
  // "OMP_NUM_THREADS=4 PYTHONPATH=… /home/me/env/bin/python -m pytest" reads "python -m pytest": the settings
  // before a command, and the folder of the program, are in the full command (its tooltip).
  c = c.replace(/^(?:[A-Za-z_][A-Za-z0-9_]*=(?:"[^"]*"|'[^']*'|\S*)\s+)+/, '');
  c = c.replace(/^(?:env\s+)?\/(?:[^\s/]+\/)+([^\s/]+)/, '$1');
  return c || full;
};
// Text that fades out at the right edge when it does not fit (as in Claude), instead of an ellipsis.
// One shared ResizeObserver serves every mounted FadeText across the conversation.
const fadeListeners = new WeakMap();
let sharedFadeObserver = null;
function fadeObserver() {
  if (!sharedFadeObserver && typeof ResizeObserver !== 'undefined') {
    sharedFadeObserver = new ResizeObserver(entries => {
      for (const entry of entries) fadeListeners.get(entry.target)?.();
    });
  }
  return sharedFadeObserver;
}
function FadeText({ className = '', children, title }) {
  const ref = useRef(null);
  const [clipped, setClipped] = useState(false);
  const check = useCallback(() => {
    const el = ref.current;
    if (el) setClipped(el.scrollWidth > el.clientWidth + 1);
  }, []);
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    let frame = 0;
    const schedule = () => { if (!frame) frame = requestAnimationFrame(() => { frame = 0; check(); }); };
    fadeListeners.set(el, schedule);
    fadeObserver()?.observe(el);
    return () => { fadeObserver()?.unobserve(el); fadeListeners.delete(el); cancelAnimationFrame(frame); };
  }, [check]);
  useLayoutEffect(check, [children, check]);
  return <span ref={ref} className={`fade-text ${clipped ? 'clipped' : ''} ${className}`} title={title}>{children}</span>;
}

const urlLabel = url => {
  try {
    const u = new URL(url);
    const tail = u.pathname && u.pathname !== '/' ? u.pathname : '';
    return (u.hostname + tail).slice(0, 96);
  } catch { return String(url ?? '').slice(0, 96); }
};

// What the last thing in the conversation is doing, if it is a block of steps under way: 'thinking' (a thought
// being written in it) or 'step' (a step running). (Blocks that show nothing may follow it; a paragraph, a thought
// or a message after it means it is not under way.) The step names itself on its own line; the line under the
// turn, which stays put the whole turn, then just says the turn is working.
const stepUnderWay = (blocks, tools, live) => {
  const block = blocks.findLast(candidate => ['work', 'tools', 'text', 'thinking', 'user', 'error'].includes(candidate.kind));
  const running = calls => calls.some(call => tools[call.id]?.status === 'running' || (!tools[call.id] && live));
  if (block?.kind === 'tools') return running(block.calls) ? 'step' : null;
  if (block?.kind !== 'work') return null;
  const latest = block.items.at(-1);
  if (latest?.kind === 'thinking' && latest.streaming) return 'thinking';
  return block.items.some(item => item.streaming || (item.kind === 'tools' && running(item.calls))) ? 'step' : null;
};
// How long the step under way has been going, counted where it is shown.
function Elapsed({ since }) {
  const [, tick] = useState(0);
  useEffect(() => { const timer = setInterval(() => tick(n => n + 1), 1000); return () => clearInterval(timer); }, []);
  const ms = Date.now() - since;
  return ms >= 1000 ? <span className="step-duration">{seconds(ms)}</span> : null;
}
const isImagePath = path => /\.(?:png|jpe?g|gif|webp)$/i.test(String(path ?? ''));
const viewImagePaths = args => {
  const list = [];
  if (typeof args?.path === 'string' && args.path.trim()) list.push(args.path.trim());
  if (Array.isArray(args?.paths)) for (const p of args.paths) if (typeof p === 'string' && p.trim()) list.push(p.trim());
  return list;
};
const callImages = (call, tool) => {
  const imgs = tool?.result?.images;
  if (!imgs?.length) return [];
  const argPaths = call.name === 'view_image' ? viewImagePaths(call.arguments)
    : call.name === 'read' && call.arguments?.path ? [call.arguments.path] : [];
  return imgs.map((img, i) => {
    const label = img.label || argPaths[i] || `Image ${i + 1}`;
    const path = (call.name === 'view_image' || call.name === 'read') ? (img.label || argPaths[i] || null) : null;
    return { src: `data:${img.mimeType};base64,${img.data}`, alt: baseOf(label) || label, label, path };
  });
};

// A step under way has no moving mark of its own: its words shimmer, and the turn's one mark is on the line under it.
// How a step reads in a row: an icon, a short sentence, and (for files) the folder in grey.
// A step while it runs, as the line under the turn says it: what is being done now ("Editing notes.md").
const NOW = { read: 'Reading', view_image: 'Viewing', write: 'Writing', edit: 'Editing', web_search: 'Searching the web for', web_fetch: 'Fetching' };
export function runningLabel(call) {
  if (call.summary && !Object.keys(call.arguments ?? {}).length) {
    const key = { exec_command: 'command', bash: 'command', web_fetch: 'url', web_search: 'query', skill: 'name', spawn_session: 'title', spawn_agent: 'description', cron_create: 'name' }[call.name] ?? 'path';
    call = { ...call, arguments: { [key]: call.summary } };
  }
  if (call.name === 'spawn_session' || call.name === 'spawn_agent') return 'Starting child session';
  if (call.name === 'cron_create') return 'Scheduling a task';
  if (call.name === 'update_plan') return 'Updating the task list';
  if (call.name === 'grep_files') return `Searching ${call.arguments?.pattern ?? ''}`.trim();
  if (call.name === 'glob_files') return `Finding files ${call.arguments?.pattern ?? ''}`.trim();
  const name = { read_file: 'read', write_file: 'write', edit_file: 'edit', exec_command: 'bash' }[call.name] ?? call.name;
  const d = describeCall({ ...call, name });
  // A command that says what it does is read as that; a bare one is said to be running.
  if (name === 'bash') return d.raw ? `Running ${d.subject}` : d.subject;
  if (name === 'read' && isImagePath(call.arguments?.path ?? call.arguments?.file_path)) return ['Viewing', d.subject].filter(Boolean).join(' ');
  if (NOW[name]) return [NOW[name], d.subject].filter(Boolean).join(' ');
  return d.verb ? [d.verb, d.subject].filter(Boolean).join(' ') : `Running ${d.subject}`;
}
export function describeCall(call, tool = null) {
  const a = call.arguments ?? {};
  const path = a.path ?? a.file_path ?? '';
  const firstWords = value => String(value ?? '').split('\n')[0].slice(0, 120);
  if (call.name?.startsWith('mcp__')) {
    const [, server, method] = /^mcp__([^_]+(?:_[^_]+)*?)__(.+)$/.exec(call.name) ?? [null, 'MCP', call.name.slice(5)];
    const hint = Object.values(a).find(v => typeof v === 'string' && v.trim());
    return { verb: `MCP · ${server}`, subject: method, detail: hint ? firstWords(hint).slice(0, 64) : '', title: `${server} / ${method}` };
  }
  switch (call.name) {
    case 'bash': return a.description?.trim() ? { subject: a.description.trim(), title: a.command }
      : a.command ? { subject: shortCommand(a.command), title: a.command, raw: true } : { subject: 'a command', raw: true };
    case 'read': {
      const asImage = tool?.status === 'done' ? (tool.result?.images?.length ?? 0) > 0 : isImagePath(path);
      return { verb: asImage ? 'Viewed' : 'Read', subject: baseOf(path), title: path };
    }
    case 'view_image': {
      const loaded = tool?.status === 'done' ? (tool.result?.images ?? []) : null;
      const paths = loaded?.length ? loaded.map(i => i.label).filter(Boolean) : viewImagePaths(a);
      const count = loaded?.length ?? paths.length;
      if (count > 1) return { verb: 'Viewed', subject: `${count} images`, detail: paths.map(baseOf).join(', '), title: paths.join('\n') };
      if (count === 1 && paths.length === 1) return { verb: 'Viewed', subject: baseOf(paths[0]), title: paths[0] };
      return { verb: 'Viewed', subject: 'images' };
    }
    case 'write': return { verb: 'Wrote', subject: baseOf(path), title: path };
    case 'edit': return { verb: 'Edited', subject: baseOf(path), title: path };
    case 'apply_patch': return { verb: 'Patched', subject: [...String(a.input ?? a.patch ?? '').matchAll(/^\*\*\* (?:Add|Update|Delete) File: (.+)$/gm)].map(m => baseOf(m[1])).join(', ') || 'files' };
    case 'write_command': return a.input ? { verb: 'Sent input to', subject: `command ${a.id ?? a.session_id ?? ''}` } : { verb: 'Read output of', subject: `command ${a.id ?? a.session_id ?? ''}` };
    case 'write_stdin': return a.chars ? { verb: 'Sent input to', subject: `command ${a.session_id ?? ''}` } : { verb: 'Read output of', subject: `command ${a.session_id ?? ''}` };
    case 'stop_command': return { verb: 'Stopped', subject: `command ${a.id ?? ''}` };
    case 'web_search': return { verb: 'Searched the web', subject: a.query ?? '' };
    case 'web_fetch': return { verb: 'Fetched', subject: urlLabel(a.url), title: a.url };
    case 'grep_files': return { verb: 'Searched', subject: a.pattern ?? '', title: a.path || undefined };
    case 'glob_files': return { verb: 'Found files', subject: a.pattern ?? '', title: a.path || undefined };
    case 'spawn_session': return { verb: a.fork ? 'Forked' : 'Spawned', subject: firstWords(a.title) };
    case 'send_session': return { verb: 'Messaged session', subject: `${a.id ?? ''}`, title: a.message };
    case 'stop_session': return { verb: 'Stopped session', subject: `${a.id ?? ''}` };
    case 'list_sessions': return { verb: 'Checked', subject: 'session tree' };
    case 'update_session_meta': return { verb: 'Renamed', subject: firstWords(a.title || a.id) || 'session' };
    case 'delete_session': return { verb: 'Deleted session', subject: `${a.id ?? ''}` };
    case 'reparent_session': return { verb: 'Moved session', subject: `${a.id ?? ''}` };
    case 'cron_create': return { verb: 'Scheduled', subject: firstWords(a.name || a.schedule) };
    case 'cron_list': return { verb: 'Checked', subject: 'schedules' };
    case 'cron_delete': return { verb: 'Deleted', subject: `schedule ${a.id ?? ''}` };
    case 'share_status': return { verb: 'Checked', subject: 'Web Share' };
    case 'share_start': return { verb: 'Started', subject: 'Web Share' };
    case 'share_manage': return { verb: 'Updated', subject: `Web Share (${a.action ?? 'manage'})` };
    case 'track_request': return { verb: a.id ? 'Updated request' : 'Tracked request', subject: firstWords(a.title || a.id) || 'async task' };
    case 'resolve_request': return { verb: a.status === 'cancelled' ? 'Cancelled request' : 'Resolved request', subject: firstWords(a.id || a.summary) };
    case 'spawn_agent': return { verb: 'Spawned', subject: firstWords(a.description) };
    case 'update_plan': return { verb: 'Updated', subject: 'the task list' };
    case 'skill': return { verb: 'Used skill', subject: a.name ?? 'skill' };
    case 'list_tasks': return { verb: 'Checked', subject: 'background tasks' };
    case 'send_agent': return { verb: 'Messaged session', subject: `${a.id ?? ''}`, title: a.message };
    case 'stop_agent': return { verb: 'Stopped session', subject: `${a.id ?? ''}` };
    case 'get_goal': return { verb: 'Read the goal', subject: '' };
    case 'update_goal': return { verb: { complete: 'Marked the goal achieved', blocked: 'Marked the goal blocked' }[a.status] ?? 'Updated the goal', subject: '' };
    default: {
      // A tool this page has no words for: its name, and the one thing it was given that reads as words.
      const hint = path ? baseOf(path) : Object.values(a).find(v => typeof v === 'string' && v.trim() && v.length <= 200);
      return hint ? { verb: call.name, subject: firstWords(hint), title: path || undefined } : { subject: call.name };
    }
  }
}

const editHunks = args => args?.edits ?? (args?.oldText !== undefined || args?.old_string !== undefined ? [{ oldText: args.oldText ?? args.old_string, newText: args.newText ?? args.new_string }] : []);
function EditDiff({ hunks }) {
  if (!hunks.length) return null;
  return (
    <div className="diff">
      {hunks.slice(0, 8).map((h, i) => (
        <div key={i} className="diff-hunk">
          {hunkLines(h).map((l, j) => l.type === 'gap' ? <div key={j} className="diff-line gap">⋯</div>
            : <div key={j} className={`diff-line ${l.type}`}><span className="diff-sign">{l.type === 'add' ? '+' : l.type === 'del' ? '−' : ' '}</span>{l.text}</div>)}
        </div>
      ))}
    </div>
  );
}

// Inline disclosure triangle, right after a row's text (as in Claude).
const Caret = ({ open }) => <Icon name={open ? 'caretDown' : 'caretRight'} size={14} className="step-caret" />;
const outputText = text => text.length > 8000 ? text.slice(0, 8000) + '\n…' : text;

// bare: the step is the only one in its group, whose line already says what it is. Opening the group then
// shows what the step did, not the same line once more with another arrow to press.
function ToolCall({ call, tool, bare = false }) {
  const [opened, setOpen] = useDisclosure(`tool:${call.id}`);
  const open = bare || opened;
  const { onOpenFile, onFileContextMenu, sessionId, setExpanded, pauseFollowing } = useContext(DisclosureContext);
  // Shown open as the only step, it stays open when the group gains another: what someone is reading must
  // not fold away under them.
  useEffect(() => { if (bare) setExpanded(previous => previous[`tool:${call.id}`] ? previous : { ...previous, [`tool:${call.id}`]: true }); }, [bare, call.id, setExpanded]);
  const { verb, subject, detail, mono, title } = describeCall(call, tool);
  const status = tool?.status ?? 'pending';
  const failed = ['error', 'cancelled'].includes(status);
  const output = textOf(tool?.result);
  const partialErrors = call.name === 'view_image' && !failed ? output.split('\n').filter(l => l.startsWith('Error (')).length : 0;
  const shownOutput = outputText(output);
  const images = useMemo(() => callImages(call, tool), [call, tool]);
  const a = call.arguments ?? {};
  const singleViewPath = call.name === 'view_image' && viewImagePaths(a).length === 1 ? viewImagePaths(a)[0] : null;
  const filePath = !failed ? (['read', 'edit', 'write'].includes(call.name) ? a.path : singleViewPath) : null;
  const hunks = call.writing ? [] : call.name === 'edit' ? editHunks(a) : call.name === 'write' && typeof a.content === 'string' ? [{ oldText: null, newText: a.content }] : [];
  const stats = status !== 'error' ? (hunks.length ? changeStats({ hunks }) : liveCallStats(call)) : null;
  const openTarget = path => onOpenFile ? onOpenFile(path) : window.dispatchEvent(new CustomEvent('iris:open-file', { detail: path }));
  return (
    <div className={`step tool-call ${status} ${open ? 'open' : ''}`} data-tool-id={call.id}>
      {!bare && <div className="step-head tool-call-head" role="button" tabIndex={0} aria-expanded={open}
        onClick={e => { if ((e.metaKey || e.ctrlKey) && filePath) { openTarget(filePath); return; } setOpen(o => !o); }}
        onKeyDown={e => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); setOpen(o => !o); } }}>
        <FadeText className={`step-text ${status === 'running' || call.writing ? 'shimmer' : ''}`} title={title ?? filePath ?? undefined}>
          {verb && <span className="step-verb">{verb}</span>}
          {filePath ? (
            <span className="step-subject file-ref-inline" data-kind={fileBadgeKind(filePath)} onContextMenu={e => onFileContextMenu?.(e, filePath)}>{subject}</span>
          ) : (
            <span className={`step-subject ${mono ? 'mono' : ''}`}>{subject}</span>
          )}
          {detail && <span className="step-dir">{detail}</span>}
        </FadeText>
        {stats && <span className="step-stats">{stats.added > 0 && <span className="plus">+{stats.added}</span>}{stats.removed > 0 && <span className="minus">−{stats.removed}</span>}</span>}
        {call.name === 'web_search' && status === 'running' && tool.startedAt > 0 && <Elapsed since={tool.startedAt} />}
        {failed && <span className="step-failed">{status === 'cancelled' ? 'Cancelled' : 'Failed'}</span>}
        {!failed && partialErrors > 0 && <span className="step-failed">{partialErrors} failed</span>}
        <Caret open={open} />
      </div>}
      {open && (
        <div className="step-detail tool-detail">
          {call.name === 'bash'
            ? <div className={`tool-console ${status === 'error' ? 'error' : ''}`}>
                <pre className="tool-command"><span className="prompt">$</span> {a.command}</pre>
                {output && <pre className="tool-output">{shownOutput}</pre>}
                {!output && status === 'running' && <div className="tool-running">Running…</div>}
              </div>
            : call.name === 'web_fetch' || call.name === 'web_search'
            ? <div className="cc-web-detail">
                {a.url && <button type="button" className="cc-web-link" onClick={() => api('shell.openExternal', { url: a.url })} title={a.url}><Icon name="globe" size={13} /><span>{a.url}</span><Icon name="externalLink" size={12} /></button>}
                {a.query && <div className="cc-meta-line"><span className="agent-task-key">Query</span><span>{a.query}</span></div>}
                {output && (status === 'error' ? <pre className="tool-output boxed error">{shownOutput}</pre> : <div className="step-markdown"><Markdown text={shownOutput} sessionId={sessionId} documentPath="" /></div>)}
                {!output && status === 'running' && <div className="tool-running">{call.name === 'web_search' ? 'Searching the web…' : 'Fetching…'}</div>}
              </div>
            : call.name === 'apply_patch'
            ? <><pre className="tool-command">{a.input ?? a.patch}</pre>{output && <pre className={`tool-output boxed ${status === 'error' ? 'error' : ''}`}>{shownOutput}</pre>}</>
            : call.name?.startsWith('mcp__') || call.name === 'skill'
            ? <div className="cc-structured-detail">
                {Object.keys(a).length > 0 && <pre className="tool-command">{JSON.stringify(a, null, 2)}</pre>}
                {images.length > 0 && <ImageStrip images={images} maxVisible={8} onOpenFile={sessionId ? openTarget : null} onOpenPreview={pauseFollowing} />}
                {output && <pre className={`tool-output boxed ${status === 'error' ? 'error' : ''}`}>{shownOutput}</pre>}
                {!output && !images.length && status === 'running' && <div className="tool-running">Running…</div>}
              </div>
            : <>
                {hunks.length > 0 && <EditDiff hunks={hunks} />}
                {images.length > 0 && <ImageStrip images={images} maxVisible={8} onOpenFile={sessionId ? openTarget : null} onOpenPreview={pauseFollowing} />}
                {output && call.name !== 'write' && (call.name !== 'edit' || status === 'error') && <pre className={`tool-output boxed ${status === 'error' ? 'error' : ''}`}>{shownOutput}</pre>}
                {!output && !images.length && status === 'running' && <div className="tool-running">Running…</div>}
              </>}
          {filePath && <button className="step-open" onClick={() => openTarget(filePath)} onContextMenu={e => onFileContextMenu?.(e, filePath)}>Open {baseOf(filePath)}</button>}
        </div>
      )}
    </div>
  );
}

function ToolGroup({ calls, tools, live, behind = false }) {
  const running = calls.some(c => tools[c.id]?.status === 'running' || (!tools[c.id] && live));
  const background = behind && calls.some(c => tools[c.id]?.status === 'running');
  const failed = calls.filter(c => tools[c.id]?.status === 'error').length;
  const [open, setOpen] = useDisclosure(calls.map(c => `group:tool:${c.id}`));
  const { onOpenFile, sessionId, pauseFollowing } = useContext(DisclosureContext);
  const groupImages = useMemo(() => calls.flatMap(c => callImages(c, tools[c.id])), [calls, tools]);
  const openTarget = path => onOpenFile ? onOpenFile(path) : window.dispatchEvent(new CustomEvent('iris:open-file', { detail: path }));
  return (
    <div className="tool-group">
      <button className="tool-group-head" onClick={() => setOpen(o => !o)}>
        <span className={running && !background ? 'shimmer' : undefined}>{toolSummary(calls, tools)}{background && <span className="group-still">, still running</span>}</span>
        {failed > 0 && <span className="tool-failed">{failed} failed</span>}
        <Icon name={open ? 'caretDown' : 'caretRight'} size={14} />
      </button>
      {!open && groupImages.length > 0 && <ImageStrip images={groupImages} onOpenFile={sessionId ? openTarget : null} onOpenPreview={pauseFollowing} />}
      {open && <div className="tool-group-body">{calls.map(call => <ToolCall key={call.id} call={call} tool={tools[call.id]} />)}</div>}
    </div>
  );
}


// One reasoning step inside a folded group: its first line, opening to the full text.
const firstLine = text => String(text ?? '').split('\n').map(l => l.replace(/[*_`#>]/g, '').trim()).find(Boolean) ?? '';
const thoughtLabel = ms => ms > 800 ? `Thought for ${seconds(ms)}` : 'Thought';
const ReasoningTokens = ({ tokens }) => tokens > 0 ? <span className="reasoning-tokens" title="Reasoning tokens reported by the provider">{formatTokens(tokens)} tokens</span> : null;
function WorkNote({ item }) {
  const [open, setOpen] = useDisclosure(`note:${item.key}`);
  const { sessionId } = useContext(DisclosureContext) ?? {};
  if (item.hidden || item.redacted || !item.text) return <div className="step static"><div className="step-head"><span className="step-text">{thoughtLabel(item.durationMs)}</span><ReasoningTokens tokens={item.tokens} /></div></div>;
  return (
    <div className={`step thought ${open ? 'open' : ''}`}>
      <div className="step-head" role="button" tabIndex={0} aria-expanded={open} onClick={() => setOpen(o => !o)} onKeyDown={e => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); setOpen(o => !o); } }}>
        <FadeText className={`step-text ${item.streaming ? 'shimmer' : ''}`}>{open ? thoughtLabel(item.durationMs) : firstLine(item.text) || 'Thought'}</FadeText>
        <ReasoningTokens tokens={item.tokens} />
        <Caret open={open} />
      </div>
      {open && <div className="step-detail step-markdown"><ThoughtText text={item.text} sessionId={sessionId} historyRef={item.historyRef} id={item.key} /></div>}
    </div>
  );
}

// The steps of an open group. A long run (A model can do sixty things without a word between
// them) opens to its last steps, where the work ended up, with the earlier ones one press away: opening a group
// should not push the rest of the conversation a screen and a half down.
const STEPS_SHOWN = 8;
function WorkSteps({ items, calls, tools }) {
  const steps = items.flatMap(item => item.kind === 'tools'
    ? item.calls.map(call => ({ key: call.id, running: tools[call.id]?.status === 'running', render: () => <ToolCall key={call.id} call={call} tool={tools[call.id]} bare={items.length === 1 && calls.length === 1} /> }))
    : [{ key: item.key, render: () => <WorkNote key={item.key} item={item} /> }]);
  // What is still running is at the end, where the latest step is read: a long command begun earlier would
  // otherwise sit at the top, above steps that have long finished, or among the hidden earlier ones.
  const rows = [...steps.filter(row => !row.running), ...steps.filter(row => row.running)];
  const [all, setAll] = useDisclosure(`steps:${rows[0]?.key}`);
  // A step that is open (opened by hand earlier, or by Find in conversation to show a match) is never among the
  // hidden ones: then the whole run shows.
  const { expanded } = useContext(DisclosureContext);
  const early = rows.length <= STEPS_SHOWN + 2 ? [] : rows.slice(0, rows.length - STEPS_SHOWN);
  const hidden = all || early.some(row => expanded[`tool:${row.key}`] || expanded[`note:${row.key}`]) ? 0 : early.length;
  return <div className="work-body">
    {hidden > 0 && <div className="step earlier"><div className="step-head" role="button" tabIndex={0} onClick={() => setAll(true)} onKeyDown={e => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); setAll(true); } }}>
      <span className="step-text">{hidden} earlier steps</span><Icon name="caretRight" size={14} className="step-caret" /></div></div>}
    {rows.slice(hidden).map(row => row.render())}
  </div>;
}

// A thought, opened. A long one shows its first part, and the rest when asked: a page of the model talking to
// itself should not bury the answer under it.
function ThoughtText({ text, sessionId, historyRef, id }) {
  const [full, setFull] = useDisclosure(`thought:${id}`);
  const box = useRef(null);
  const [long, setLong] = useState(false);
  useLayoutEffect(() => { const el = box.current; if (el && !full) setLong(el.scrollHeight > el.clientHeight + 4); }, [text, full]);
  return <>
    <div ref={box} className={`thought-text ${full ? 'full' : ''} ${long && !full ? 'cut' : ''}`}><Markdown text={text} sessionId={sessionId} documentPath="" /></div>
    {long && !full && <button type="button" className="thought-more" onClick={() => setFull(true)}>Show all of it</button>}
  </>;
}

// Consecutive steps folded into one line ("Ran 2 commands, edited plan.md (1 failed) +12"), opening to a card
// with one row per step.
// behind: something came after it in the conversation (the agent wrote on while a step of it runs). Its running
// step is then not what is happening now: it says it is still running, and the line under the turn names it.
const WorkGroup = memo(function WorkGroup({ items, tools, live, behind = false }) {
  const [open, setOpen] = useDisclosure(groupIds(items));
  const { onOpenFile, onFileContextMenu, sessionId, pauseFollowing } = useContext(DisclosureContext);
  const calls = useMemo(() => items.flatMap(i => i.kind === 'tools' ? i.calls : []), [items]);
  const running = items.some(i => i.streaming) || calls.some(c => tools[c.id]?.status === 'running' || (!tools[c.id] && live));
  const failed = calls.reduce((n, c) => {
    const t = tools[c.id];
    if (t?.status === 'error') return n + 1;
    if (c.name === 'view_image' && t?.status === 'done') return n + textOf(t.result).split('\n').filter(l => l.startsWith('Error (')).length;
    return n;
  }, 0);
  const thinkMs = items.reduce((n, i) => n + (i.kind === 'thinking' ? i.durationMs ?? 0 : 0), 0);
  const groupChanges = useMemo(() => changesOf([{ role: 'assistant', content: calls }], tools), [calls, tools]);
  const edits = useMemo(() => calls.reduce((t, c) => {
    if (tools[c.id]?.status === 'error') return t;
    const s = liveCallStats(c);
    return s ? { added: t.added + s.added, removed: t.removed + s.removed } : t;
  }, { added: 0, removed: 0 }), [calls, tools]);
  const onlyCall = calls.length === 1 ? calls[0] : null;
  const only = onlyCall ? describeCall(onlyCall, tools[onlyCall.id]) : null;
  const onlyViewPath = onlyCall?.name === 'view_image' && viewImagePaths(onlyCall.arguments).length === 1 ? viewImagePaths(onlyCall.arguments)[0] : null;
  const onlyFile = onlyCall && tools[onlyCall.id]?.status !== 'error'
    ? (['read', 'edit', 'write'].includes(onlyCall.name) ? onlyCall.arguments?.path : onlyViewPath) : null;
  const groupImages = useMemo(() => calls.flatMap(c => callImages(c, tools[c.id])), [calls, tools]);
  const summary = (only && !only.mono && !only.raw ? [only.verb, only.subject].filter(Boolean).join(' ') : toolSummary(calls, tools)) || (running ? '' : thoughtLabel(thinkMs));
  const latest = items.at(-1);
  const thinkingNow = running && latest?.kind === 'thinking' && latest.streaming;
  // While a step runs, the line names it ("Running make check"): a long command otherwise reads as the agent
  // having stopped. The step most recently begun of those still running.
  const runningCall = running && !thinkingNow ? calls.findLast(c => tools[c.id]?.status === 'running') : null;
  const now = runningCall ? describeCall(runningCall) : null;
  const nowText = now ? runningLabel(runningCall) : null;
  const othersRunning = runningCall ? calls.filter(c => c !== runningCall && tools[c.id]?.status === 'running').length : 0;
  const background = behind && !!runningCall;
  const stillRunning = background ? calls.filter(c => tools[c.id]?.status === 'running').length : 0;
  // When the step now under way began (the earliest of those still running).
  const started = Math.min(...calls.filter(c => tools[c.id]?.status === 'running' && tools[c.id].startedAt).map(c => tools[c.id].startedAt), Infinity);
  const openTarget = path => onOpenFile ? onOpenFile(path) : window.dispatchEvent(new CustomEvent('iris:open-file', { detail: path }));
  return (
    <div className={`tool-group work ${open ? 'open' : ''}`}>
      <div className="tool-group-head" role="button" tabIndex={0} aria-expanded={open}
        onClick={e => { if ((e.metaKey || e.ctrlKey) && onlyFile) { openTarget(onlyFile); return; } setOpen(o => !o); }}
        onKeyDown={e => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); setOpen(o => !o); } }}>
        {/* (No moving mark here: the one mark of the turn is on the line under it, which stays where it is. A
            step's line coming and going there made the end of the conversation jump with every short command.) */}
        <FadeText className={`group-summary ${running && !background ? 'shimmer' : ''}`}>
          {thinkingNow ? (firstLine(latest.text) || 'Thinking')
            : background ? <>{only ? [only.verb, only.subject].filter(Boolean).join(' ') : toolSummary(calls, tools)}<span className="group-still">{only ? ', still running' : `, ${stillRunning} still running`}</span></>
            : nowText ? <>{nowText}{othersRunning > 0 && <span className="group-also"> · {othersRunning} more running</span>}</>
            : onlyFile && only?.verb ? <>
                <span>{only.verb} </span>
                <span className="file-ref-inline" data-kind={fileBadgeKind(onlyFile)} onContextMenu={e => onFileContextMenu?.(e, onlyFile)}>{only.subject}</span>
              </>
            : (summary || 'Working')}
        </FadeText>
        {failed > 0 && <span className="group-failed">({failed} failed)</span>}
        {running && Number.isFinite(started) && <Elapsed since={started} />}
        {(edits.added > 0 || edits.removed > 0) && (
          <span className="group-diff-stats">
            {edits.added > 0 && <span className="plus">+{edits.added}</span>}
            {edits.removed > 0 && <span className="minus">−{edits.removed}</span>}
          </span>
        )}
        <Caret open={open} />
      </div>
      {onlyFile && sessionId && (
        <button type="button" className="work-quick-open" onClick={() => openTarget(onlyFile)} onContextMenu={e => onFileContextMenu?.(e, onlyFile)}
          title={`Open ${onlyFile}`} aria-label={`Open ${only?.subject ?? onlyFile}`}>
          <Icon name="arrowUpRight" size={12} />
        </button>
      )}
      {!onlyFile && sessionId && groupChanges.length > 0 && (
        <button type="button" className="work-quick-open" onClick={() => openChanges(sessionId, groupChanges)}
          title="View changes" aria-label="View changes">
          <Icon name="fileDiff" size={12} />
        </button>
      )}
      {!open && groupImages.length > 0 && <ImageStrip images={groupImages} onOpenFile={sessionId ? openTarget : null} onOpenPreview={pauseFollowing} />}
      {open && <WorkSteps items={items} calls={calls} tools={tools} />}
    </div>
  );
});

const seconds = ms => ms < 60000 ? `${Math.max(1, Math.round(ms / 1000))}s` : `${Math.floor(ms / 60000)}m ${Math.round(ms % 60000 / 1000)}s`;

// Reasoning comes in four shapes: streamed in full, summarized by the provider, redacted, or hidden
// entirely (billed but never sent). Only the first two have text to open.
function Thinking({ text, streaming, redacted, hidden, durationMs, blockKey, tokens, historyRef }) {
  const [open, setOpen] = useDisclosure([`group:${blockKey}`, `note:${blockKey}`]);
  const { sessionId } = useContext(DisclosureContext) ?? {};
  const label = durationMs > 800 ? `Thought for ${seconds(durationMs)}` : 'Thought';
  if (hidden || redacted || !text) {
    return <div className="thinking"><div className="tool-group-head static">{streaming ? <span className="shimmer">Thinking</span> : <span>{label}</span>}<ReasoningTokens tokens={tokens} /></div></div>;
  }
  const latest = streaming ? text.trim().split('\n').filter(l => l.trim()).at(-1)?.replace(/[*_`#>]/g, '').trim() : null;
  // A thought that is over is one quiet line: how it began (opening to all of it), its length in the tooltip.
  const gist = !streaming ? firstLine(text) : null;
  return (
    <div className="thinking">
      <button className="tool-group-head thinking-head" onClick={() => setOpen(o => !o)} title={[label, tokens > 0 ? `${formatTokens(tokens)} reasoning tokens` : null].filter(Boolean).join(' · ')}>
        {streaming ? <span className="shimmer thinking-latest">{latest || 'Thinking'}</span> : <FadeText className="thinking-gist">{gist || label}</FadeText>}
        <Icon name={open ? 'caretDown' : 'caretRight'} size={14} />
      </button>
      {open && <div className="thinking-body"><ThoughtText text={text} sessionId={sessionId} historyRef={historyRef} id={blockKey} /></div>}
    </div>
  );
}


// The agent's task list. `live`: it is the plan being carried out, so its current step turns.
function TodoCard({ call, live }) {
  const todos = Array.isArray(call.arguments?.todos) ? call.arguments.todos.filter(Boolean) : [];
  if (!todos.length) return null;
  const doneCount = todos.filter(t => t.status === 'completed').length;
  return (
    <section className="todo-card" data-tool-id={call.id} aria-label="Task checklist">
      {/* While it is being carried out the list says enough by itself; one left unfinished says what it is. */}
      {!live && <div className="todo-head">
        <span className="todo-title">Tasks</span>
        <span className="todo-count">{doneCount}/{todos.length}</span>
      </div>}
      <ul className="todo-list">
        {todos.map((item, i) => {
          const state = item.status === 'completed' ? 'completed' : item.status === 'in_progress' ? 'in_progress' : 'pending';
          return (
            <li key={i} className={`todo-item ${state}`}>
              <span className="todo-mark" aria-hidden="true">
                {state === 'completed'
                  ? <span className="todo-check"><Icon name="check" size={10} stroke={3.2} /></span>
                  : state === 'in_progress'
                    ? (live ? <span className="todo-ring" /> : <Icon name="working" size={15} className="todo-now" />)
                    : <span className="todo-dot" />}
              </span>
              <span className="todo-text">{item.content}</span>
            </li>
          );
        })}
      </ul>
    </section>
  );
}

// Under each finished reply: copy and the files this turn changed (opens the change review).
const TurnFooter = memo(function TurnFooter({ text, changes, sessionId, last }) {
  const [copied, setCopied] = useState(false);
  const totals = useMemo(() => (changes ?? []).map(changeStats).reduce((t, c) => ({ added: t.added + c.added, removed: t.removed + c.removed }), { added: 0, removed: 0 }), [changes]);
  if (!text && !changes?.length) return null;
  return (
    <div className={`turn-foot ${last ? 'last' : ''}`}>
      {text && <button type="button" className="turn-action" aria-label="Copy reply" title={copied ? 'Copied' : 'Copy'} onClick={() => { void copyText(text); setCopied(true); setTimeout(() => setCopied(false), 1200); }}>
        <Icon name={copied ? 'check' : 'copy'} size={14} /></button>}
      {changes?.length > 0 && <button type="button" className="changes-pill" onClick={() => openChanges(sessionId, changes)}>
        <Icon name="fileDiff" size={14} />{changes.length === 1 ? changes[0].path.split('/').pop() : `${changes.length} files changed`}
        <span className="plus">+{totals.added}</span><span className="minus">−{totals.removed}</span>
      </button>}
    </div>
  );
});

// Where /goal set an objective.
function GoalMarker({ block }) {
  const [open, setOpen] = useDisclosure(block.key);
  return <div>
    <button type="button" className="goal-marker" aria-expanded={open} aria-label={open ? 'Collapse goal' : 'Show full goal'} onClick={() => setOpen(o => !o)}>
      <Icon name="target" size={15} /><span className="goal-marker-label">{block.label}</span><span className="goal-marker-text">{block.objective}</span><Caret open={open} />
    </button>
    {open && <div className="goal-marker-body">{block.objective}</div>}
  </div>;
}

// Your text as typed, with list items ("1. …", "- …") given a hanging indent and @file mentions clickable.
const LIST_ITEM = /^(\s*)(\d+[.)]|[-*\u2022])\s+(.*)$/;
const MENTION_TOKEN = /(^|\s)@([\p{L}\p{N}_./-]+(?:\/[\p{L}\p{N}_./-]*)?)/gu;
function renderInlineMentions(str, onFileContextMenu) {
  if (!str || !str.includes('@')) return str;
  const parts = [];
  let last = 0, match;
  MENTION_TOKEN.lastIndex = 0;
  while ((match = MENTION_TOKEN.exec(str)) !== null) {
    const [, lead, candidate] = match;
    const tokenStart = match.index + lead.length;
    if (looksLikePath(candidate)) {
      if (tokenStart > last) parts.push(str.slice(last, tokenStart));
      const partsOfPath = candidate.split('/').filter(Boolean);
      const shortLabel = partsOfPath.length >= 2 && !candidate.endsWith('/') ? partsOfPath.at(-1) : candidate;
      parts.push(
        <span key={tokenStart} className="user-mention" data-kind={fileBadgeKind(candidate)} title={`Open ${candidate}`}
          onClick={() => window.dispatchEvent(new CustomEvent('iris:open-file', { detail: candidate }))}
          onContextMenu={e => onFileContextMenu?.(e, candidate)}>@{shortLabel}</span>
      );
      last = tokenStart + 1 + candidate.length;
    }
  }
  if (!parts.length) return str;
  if (last < str.length) parts.push(str.slice(last));
  return parts;
}
// A user's message is shown as typed, with the three things people do type as Markdown made readable: lists,
// fenced code and `inline code`.
const USER_FENCE = /(?:^|\n)```[^\n]*\n([\s\S]*?)\n```[ \t]*(?=\n|$)/g;
function UserText({ text }) {
  if (!text.includes('```')) return <UserLines text={text} />;
  const parts = [];
  let at = 0;
  for (const m of text.matchAll(USER_FENCE)) {
    if (m.index > at) parts.push(<UserLines key={at} text={text.slice(at, m.index)} />);
    parts.push(<pre key={`c${m.index}`} className="ub-code">{m[1]}</pre>);
    at = m.index + m[0].length;
  }
  if (at < text.length) parts.push(<UserLines key={at} text={text.slice(at).replace(/^\n/, '')} />);
  return parts;
}
function userInline(text, onFileContextMenu) {
  if (!text.includes('`')) return renderInlineMentions(text, onFileContextMenu);
  return text.split(/(`[^`\n]+`)/).map((part, i) => part.length > 2 && part.startsWith('`') && part.endsWith('`')
    ? <code key={i} className="ub-inline-code">{part.slice(1, -1)}</code> : <Fragment key={i}>{renderInlineMentions(part, onFileContextMenu)}</Fragment>);
}
function UserLines({ text }) {
  const { onFileContextMenu } = useContext(DisclosureContext) ?? {};
  const lines = text.split('\n');
  const width = m => m[1].replace(/\t/g, '   ').length;
  const items = lines.map(l => LIST_ITEM.exec(l));
  if (!items.some(Boolean)) return userInline(text, onFileContextMenu);
  const base = Math.min(...items.filter(Boolean).map(width)); // the shallowest item is the top level
  return lines.map((line, i) => {
    const m = items[i];
    if (!m) return <div key={i} className="ub-line">{line ? userInline(line, onFileContextMenu) : '\u00a0'}</div>;
    const depth = Math.floor((width(m) - base) / 3);
    return <div key={i} className="ub-li" style={{ '--depth': depth }}><span className="ub-marker">{/\d/.test(m[2]) ? m[2] : '•'}</span>{userInline(m[3], onFileContextMenu)}</div>;
  });
}

// A message you sent: images and files it carried, and (on hover) copy and edit.
const UserMessage = memo(function UserMessage({ block, sessionId, editable }) {
  const [editing, setEditing] = useState(false);
  const [rewinding, setRewinding] = useState(false);
  const [copied, setCopied] = useState(false);
  const canEdit = editable;
  const { onFileContextMenu } = useContext(DisclosureContext) ?? {};
  if (editing) {
    return (
      <div className="user-row editing">
        <Composer autoFocus compact initialText={block.text} placeholder="Edit message" onCancel={() => setEditing(false)}
          onSubmit={async text => {
            setEditing(false);
            await editMessage(sessionId, block, text);
          }} />
      </div>
    );
  }
  return (
    <div className="user-row">
      <div className="user-stack">
        {block.sender && <div className="user-sender">{block.sender}</div>}
        {block.images?.length > 0 && <div className="user-images">{block.images.map((img, i) => <ImagePreview key={i} src={`data:${img.mimeType};base64,${img.data}`} alt={`Attached image ${i + 1}`} />)}</div>}
        {block.files?.length > 0 && <div className="user-files">{block.files.map(path => <button key={path} className="attachment file" title={path} onClick={() => window.dispatchEvent(new CustomEvent('iris:open-file', { detail: path }))} onContextMenu={e => onFileContextMenu?.(e, path)}><Icon name="fileAny" size={15} /><span>{path.split('/').pop()}</span></button>)}</div>}
        {block.text && <div className="user-bubble"><UserText text={block.text} /></div>}
        <div className="user-actions">
          <button type="button" className="turn-action" aria-label="Copy message" title={copied ? 'Copied' : 'Copy'} onClick={() => { void copyText(block.text); setCopied(true); setTimeout(() => setCopied(false), 1200); }}><Icon name={copied ? 'check' : 'copy'} size={14} /></button>
          {canEdit && <button type="button" className="turn-action" aria-label="Edit message" title="Edit" onClick={() => setEditing(true)}><Icon name="edit" size={14} /></button>}
          {canEdit && <button type="button" className="turn-action" aria-label="Go back to here" title="Go back to before this message" onClick={() => setRewinding(true)}><Icon name="rewind" size={14} /></button>}
        </div>
      </div>
      {rewinding && <RewindDialog sessionId={sessionId} block={block} onClose={() => setRewinding(false)} />}
    </div>
  );
});

// Where the conversation was summarized (when it grew too long, or by hand).
function CompactionMarker({ summary, tokensBefore, blockKey, historyRef }) {
  const [open, setOpen] = useDisclosure(`compaction:${blockKey}`);
  const { sessionId } = useContext(DisclosureContext) ?? {};
  return (
    <div className="compaction">
      <button className="compaction-line" onClick={() => setOpen(o => !o)}>
        <span className="compaction-rule" />
        <span className="compaction-label"><Icon name="compact" size={14} /> Conversation compacted{tokensBefore ? ` · ${formatTokens(tokensBefore)} → summary` : ''}<Icon name={open ? 'caretDown' : 'caretRight'} size={13} /></span>
        <span className="compaction-rule" />
      </button>
      {open && <div className="compaction-body"><Markdown text={summary ?? ''} sessionId={sessionId} documentPath="" /></div>}
    </div>
  );
}

// What was asked and what you answered, once it is over.
function AskBlock({ call, tool }) {
  const output = textOf(tool?.result);
  const answered = [...output.matchAll(/^Q: (.*)\nA: ([\s\S]*?)(?=\n\nQ: |$)/g)];
  const questions = answered.length ? answered.map(m => [m[1], m[2]])
    : (call.arguments?.questions ?? []).map(q => [q.question, tool?.status === 'done' ? 'Not answered' : 'Cancelled']);
  return questions.map(([question, answer], i) => (
    <div key={i} className="ask-block">
      <div className="ask-q"><Icon name="question" size={15} /> {question}</div>
      <div className="ask-a">{answer}</div>
    </div>
  ));
}

// Quiet, borderless Iris-style timeline row for spawning/forking a child session.
function SessionSpawnRow({ call, tool }) {
  const [open, setOpen] = useDisclosure(`spawn:${call.id}`);
  const { sessionId } = useContext(DisclosureContext);
  const output = textOf(tool?.result);
  const childId = /^Started (?:child session|subagent) ([A-Za-z0-9_-]+)/.exec(output)?.[1] ?? null;
  const child = useStore(s => childId ? s.sessions.find(x => x.id === childId) ?? null : null);
  const a = call.arguments ?? {};
  const failedToStart = tool && !childId && tool.status !== 'running';
  const dotState = failedToStart ? 'failed'
    : child ? sessionStateOf(child)
    : !tool || tool.status === 'running' ? 'running'
    : 'idle';
  const title = child?.title || a.title || 'Child session';
  const preview = firstLine(a.prompt);
  return (
    <div className={`tl-item ${open ? 'open' : ''} ${failedToStart ? 'failed' : ''}`} data-tool-id={call.id}>
      <div className="tl-row">
        <button type="button" className="tl-row-main" aria-expanded={open} onClick={() => setOpen(o => !o)}>
          <span className={`tree-dot ${dotState}`} />
          <span className="tl-verb">{a.fork ? 'Forked' : 'Spawned'}</span>
          <span className="tl-name">{title}</span>
          {preview && <FadeText className="tl-preview" title={preview}>{preview}</FadeText>}
          <Caret open={open} />
        </button>
        {child && (
          <button type="button" className="tl-jump" title={`Open ${title}`} onClick={() => openSession(child.id)}>
            Open ↗
          </button>
        )}
      </div>
      {open && (
        <div className="tl-body">
          {a.prompt && <Markdown text={a.prompt} sessionId={sessionId} documentPath="" />}
          {failedToStart && <div className="tl-error">{output}</div>}
          {!a.prompt && !failedToStart && output && <div className="tl-note">{output}</div>}
        </div>
      )}
    </div>
  );
}

// Quiet, borderless Iris-style timeline row for inter-session reports, stops, removals, and human interventions.
function SessionEventRow({ news, blockKey }) {
  const [open, setOpen] = useDisclosure(blockKey);
  const { sessionId } = useContext(DisclosureContext);
  const target = useStore(s => news.id ? s.sessions.find(x => x.id === news.id) ?? null : null);
  const dotState = news.eventKind === 'failed' ? 'failed'
    : news.eventKind === 'stopped' || news.eventKind === 'removed' ? 'stopped'
    : target ? sessionStateOf(target)
    : news.state === 'running' ? 'running'
    : 'done';
  const title = target?.title || news.title || 'Child session';
  const preview = firstLine(news.message || news.userMessage || news.summary);
  return (
    <div className={`tl-item ${open ? 'open' : ''} ${news.eventKind === 'failed' ? 'failed' : ''}`}>
      <div className="tl-row">
        <button type="button" className="tl-row-main" aria-expanded={open} onClick={() => setOpen(o => !o)}>
          <span className={`tree-dot ${dotState}`} />
          <span className="tl-verb">{newsLabel(news)}</span>
          <span className="tl-name">{title}</span>
          {preview && <FadeText className="tl-preview" title={preview}>{preview}</FadeText>}
          <Caret open={open} />
        </button>
        {target && (
          <button type="button" className="tl-jump" title={`Open ${title}`} onClick={() => openSession(target.id)}>
            Open ↗
          </button>
        )}
      </div>
      {open && (
        <div className="tl-body">
          {news.userMessage && (
            <div className="tl-section">
              <div className="tl-subhead">You sent</div>
              <Markdown text={news.userMessage} sessionId={sessionId} documentPath="" />
            </div>
          )}
          {news.message && (
            <div className="tl-section">
              {news.userMessage && <div className="tl-subhead">Reply</div>}
              <Markdown text={news.message} sessionId={sessionId} documentPath="" />
            </div>
          )}
          {!news.message && !news.userMessage && news.summary && (
            <div className="tl-note">{news.summary}</div>
          )}
        </div>
      )}
    </div>
  );
}

// An update restart resumed an interrupted session: a quiet timeline row.
function UpdateRestartRow({ block }) {
  const [open, setOpen] = useDisclosure(block.key);
  const { sessionId } = useContext(DisclosureContext) ?? {};
  const restart = block.restart;
  return (
    <div className={`tl-item update-restart ${open ? 'open' : ''}`}>
      <div className="tl-row">
        <button type="button" className="tl-row-main" aria-expanded={open} onClick={() => setOpen(o => !o)}>
          <Icon name="refresh" size={14} className="tl-clock" />
          <span className="tl-verb">Updated</span>
          <span className="tl-name">Iris {restart.version || 'new version'}</span>
          <span className="tl-preview">Restarted and resumed the interrupted session</span>
          <Caret open={open} />
        </button>
      </div>
      {open && (
        <div className="tl-body">
          <Markdown text={restart.text} sessionId={sessionId} documentPath="" />
        </div>
      )}
    </div>
  );
}

// A cron schedule firing into this session: a quiet timeline row that expands to the task.
function CronFireRow({ block }) {
  const [open, setOpen] = useDisclosure(block.key);
  const { sessionId } = useContext(DisclosureContext) ?? {};
  const cron = block.cron;
  const preview = firstLine(cron.task);
  return (
    <div className={`tl-item cron-fire ${open ? 'open' : ''}`}>
      <div className="tl-row">
        <button type="button" className="tl-row-main" aria-expanded={open} onClick={() => setOpen(o => !o)}>
          <Icon name="clock" size={14} className="tl-clock" />
          <span className="tl-verb">Scheduled</span>
          <span className="tl-name" title={cron.name}>{cron.name}</span>
          {preview && <FadeText className="tl-preview" title={preview}>{preview}</FadeText>}
          <Caret open={open} />
        </button>
      </div>
      {open && (
        <div className="tl-body">
          {cron.schedule && <div className="tl-subhead">{cron.schedule}{cron.firedAt ? ` · fired ${cron.firedAt}` : ''}</div>}
          <Markdown text={cron.task} sessionId={sessionId} documentPath="" />
        </div>
      )}
    </div>
  );
}

// News of a background task or child session event.
function NewsRow({ news, blockKey }) {
  if (news.kind === 'session_event') return <SessionEventRow news={news} blockKey={blockKey} />;
  const [open, setOpen] = useDisclosure(blockKey);
  const { sessionId } = useContext(DisclosureContext);
  return (
    <div className={`news-row ${news.state}`}>
      <button type="button" className="news-head" aria-expanded={open} onClick={() => setOpen(o => !o)}>
        <span className="news-label">{newsLabel(news)}</span>
        <FadeText className="news-title" title={news.title}>{news.title}</FadeText>
        <Caret open={open} />
      </button>
      {open && (news.kind === 'subagent' && news.state !== 'running'
        ? <div className="news-body"><Markdown text={reportOf(news)} sessionId={sessionId} documentPath="" /></div>
        : <pre className="news-body">{news.kind === 'command' ? commandNews(news) : news.body.trim()}</pre>)}
    </div>
  );
}

// While the agent works: what it is doing, for how long, and what it has written.
const QUIET_MS = 15000, STALL_MS = 180000, HAND_MS = 400;
/** How long a line just opened or closed is held where it is, while what it holds is laid out. */
const HOLD_MS = 400;
// A turn that has said nothing for minutes, with no step running: say so, and offer what helps.
function StallRow({ session, quiet }) {
  return (
    <div className="working stalled" role="status">
      <Icon name="alert" size={14} />
      <span className="stalled-text">No output for {seconds(quiet)}. The model may be stuck.</span>
      <button type="button" className="button small" onClick={() => stopSession(session.id)}>Stop</button>
    </div>
  );
}
function WorkingRow({ session, transcript, tools, sending = false, step = null, readOnly = false }) {
  const [, tick] = useState(0);
  useEffect(() => { const t = setInterval(() => tick(n => n + 1), 1000); return () => clearInterval(t); }, []);
  if (sending && !transcript.running) return <div className="working"><Spinner size={14} spectrum /><span className="shimmer">Thinking</span></div>;
  const startedAt = transcript.turn_started_at;
  const last = transcript.reply?.blocks.at(-1);
  const running = Object.entries(transcript.tools).at(-1);
  const search = Object.values(transcript.tools).findLast(tool => tool.name === 'web_search');
  const stepLabel = running ? runningLabel({ name: running[1].name, arguments: {}, summary: running[1].summary }) : null;
  const state = transcript.compacting ? 'Compacting conversation'
    : transcript.retry ? `Retrying · attempt ${transcript.retry.attempt} of ${transcript.retry.max}`
    : step === 'thinking' ? 'Thinking' : step === 'step' ? 'Working'
    : !last || last.type === 'thinking' ? (stepLabel ?? 'Thinking')
    : last.type === 'tool_call' ? (stepLabel ?? 'Working')
    : 'Writing';
  const elapsed = startedAt ? Math.max(0, Date.now() - startedAt) : 0;
  const heard = lastActivityAt(session.id);
  const quiet = heard && startedAt && heard >= startedAt ? Date.now() - heard : elapsed;
  const waiting = state === 'Thinking' || state === 'Writing' ? 'Waiting for the model' : state;
  if (!readOnly && !running && step !== 'step' && !transcript.retry && !transcript.compacting && quiet >= STALL_MS) return <StallRow session={session} quiet={quiet} />;
  // Output so far, estimated from what has been streamed.
  const tokens = Math.round((transcript.reply?.blocks ?? []).reduce((n, b) => n + estimateTokens(b.text ?? b.arguments ?? ''), 0));
  return (
    <div className="working" title={transcript.retry?.reason}>
      <Spinner size={14} spectrum kind={state === 'Writing' ? 'orbit' : step === 'step' || (stepLabel && state === stepLabel) ? 'swap' : 'tumble'} />
      {(state !== 'Writing' || quiet >= QUIET_MS) && <span className="shimmer">{quiet >= QUIET_MS && !running ? waiting : state}</span>}
      {search?.started_at > 0
        ? <span className="working-meta">Web search · {seconds(Math.max(0, Date.now() - search.started_at))}</span>
        : elapsed >= 1000 && <span className="working-meta">{seconds(elapsed)}</span>}
      {tokens > 0 && <span className="working-meta">{formatTokens(tokens)} tokens</span>}
    </div>
  );
}

const NO_QUESTIONS = [];
// What each open conversation currently shows, for Find in conversation: its blocks with the keys their
// rows carry, and the tool results.
export const transcriptBlocks = new Map(); // session id -> { blocks, tools }

// A failed model request: what went wrong in a few words, the provider's own sentence under it, and the
// one thing that helps (the key or account in Settings, or compacting a conversation that grew too long).
function ErrorBlock({ block, sessionId }) {
  const failure = block.failure;
  if (!failure) return <div className="block-error"><Icon name="alert" size={15} /> {block.text}</div>;
  const fix = failure.fix === 'settings' ? { label: 'Open Settings', run: () => openSettings(true, 'providers') }
    : failure.fix === 'compact' && sessionId ? { label: 'Compact', run: () => compactSession(sessionId) } : null;
  return (
    <div className="block-error described" title={block.text}>
      <Icon name="alert" size={15} />
      <div className="block-error-body">
        <div className="block-error-title">{failureTitle(failure)}</div>
        {failure.detail && <div className="block-error-detail">{failure.detail}</div>}
      </div>
      {fix && <button type="button" className="block-error-action" onClick={fix.run}>{fix.label}</button>}
    </div>
  );
}

// A command you ran with !, and what it printed.
function ShellBlock({ block }) {
  return (
    <div className="shell-block" aria-label="Your command">
      <div className="shell-head"><pre className="tool-command"><span className="prompt">$</span> {block.command}</pre>{block.running && <Spinner size={12} />}<span className="spacer" /><span className="shell-who">You ran this</span></div>
      {block.output && <pre className="tool-output">{block.output}</pre>}
    </div>
  );
}

// Messages the model has not received yet.
function Pending({ queue }) {
  const rows = [...queue.steers.map(text => ['Sending', text]), ...queue.followups.map(text => ['Queued', text])];
  return rows.map(([label, text], i) => (
    <div key={`${label}${i}`} className="user-row queued" aria-label={`${label} message`}>
      <div className="user-stack"><div className="user-bubble"><UserText text={text} /></div><div className="queued-note">{label}{i === rows.length - 1 ? ' · ↑ to edit' : ''}</div></div>
    </div>
  ));
}

export function Transcript({ session, transcript, readOnly = false, onOpenFile }) {
  const scroller = useRef(null);
  const stick = useRef(true);
  const previousTop = useRef(0);
  const programmaticTop = useRef(null);
  const [following, setFollowing] = useState(true);
  const [expanded, setExpanded] = useState({});
  const [fileMenu, setFileMenu] = useState(null);
  // "Latest" appears only when there is unseen content below — not merely because you opened a step.
  const updateLatest = useCallback(() => {
    const el = scroller.current;
    if (el) setFollowing(stick.current || el.scrollHeight - el.scrollTop - el.clientHeight < 40);
  }, []);
  const setScrollTop = useCallback(top => {
    const el = scroller.current;
    if (!el) return;
    const clamped = Math.max(0, Math.min(top, Math.max(0, el.scrollHeight - el.clientHeight)));
    if (Math.abs(el.scrollTop - clamped) < 0.5) return;
    el.scrollTop = clamped;
    const actual = el.scrollTop;
    previousTop.current = actual;
    programmaticTop.current = actual;
  }, []);
  const pauseFollowing = useCallback(() => {
    stick.current = false;
    updateLatest();
  }, [updateLatest]);
  // Opening or closing a line keeps that line where it is on screen: what it holds appears below it,
  // even at the end of a conversation that is being followed.
  const held = useRef(null);
  const holdInPlace = e => {
    const node = e.target.closest?.('[aria-expanded], .tool-group-head, .step-head');
    if (!node || !scroller.current?.contains(node)) return;
    held.current = { node, top: node.getBoundingClientRect().top, until: performance.now() + HOLD_MS };
    stick.current = false;
  };
  const keepHeld = useCallback(() => {
    const hold = held.current, el = scroller.current;
    if (!hold || !el) return false;
    if (performance.now() > hold.until || !hold.node.isConnected) { held.current = null; return false; }
    const delta = hold.node.getBoundingClientRect().top - hold.top;
    if (Math.abs(delta) > 0.25) setScrollTop(el.scrollTop + delta);
    return true;
  }, [setScrollTop]);
  const followLatest = useCallback(() => {
    held.current = null;
    stick.current = true;
    setFollowing(true);
    const el = scroller.current;
    if (el) setScrollTop(el.scrollHeight);
  }, [setScrollTop]);
  const committed = useRef({ sessionId: session?.id, blocks: [] });
  const tools = useMemo(() => toolStates(transcript), [transcript.entries, transcript.tools]);
  // Committed history entries are parsed once; streaming deltas only rebuild the small live tail.
  const baseBlocks = useMemo(
    () => committedBlocks(transcript.entries, transcript.notes, tools),
    [transcript.entries, transcript.notes, tools],
  );
  const blocks = useMemo(() => {
    const raw = finishDisplayBlocks(baseBlocks, transcript.reply, transcript.tools, transcript.running, tools);
    return retainWorkKeys(
      committed.current.sessionId === session?.id ? committed.current.blocks : [],
      listsAtTurnEnd(raw),
    );
  }, [baseBlocks, transcript.reply, transcript.tools, transcript.running, tools, session?.id]);
  useLayoutEffect(() => { committed.current = { sessionId: session?.id, blocks }; }, [blocks, session?.id]);

  useLayoutEffect(() => {
    if (readOnly || !session?.id) return;
    const entry = { blocks, tools };
    transcriptBlocks.set(session.id, entry);
    return () => { if (transcriptBlocks.get(session.id) === entry) transcriptBlocks.delete(session.id); };
  }, [blocks, tools, session?.id, readOnly]);
  const lastUsage = blocks.findLast(b => b.kind === 'usage');
  const lastOpen = blocks.findLastIndex(b => (b.kind === 'user' && !b.steer) || b.kind === 'goal' || b.opens);
  const currentList = blocks.findLast((b, i) => b.kind === 'todos' && i > lastOpen);
  // Groups of steps that the agent wrote on after: a step of theirs still running is not what is
  // happening now (see WorkGroup's `behind`).
  const behind = useMemo(() => {
    const keys = new Set();
    let later = false;
    for (let i = blocks.length - 1; i >= 0; i--) {
      const b = blocks[i];
      if (b.kind === 'user') later = false;
      else if ((b.kind === 'work' || b.kind === 'tools') && later) keys.add(b.key);
      else if (['text', 'session_spawn', 'ask'].includes(b.kind)) later = true;
    }
    return keys;
  }, [blocks]);
  const onScroll = e => {
    // Output panes also scroll. Their events must not re-enable transcript auto-follow.
    if (e.target !== scroller.current) return;
    const el = scroller.current;
    const top = el.scrollTop;
    if (programmaticTop.current !== null && Math.abs(top - programmaticTop.current) <= 2) {
      programmaticTop.current = null;
      previousTop.current = top;
      updateLatest();
      return;
    }
    programmaticTop.current = null;
    const prev = previousTop.current;
    previousTop.current = top;
    const distFromBottom = el.scrollHeight - top - el.clientHeight;
    if (top < prev - 1) {
      // Any upward scroll immediately leaves auto-follow, even within 24px of bottom.
      stick.current = false;
    } else if (top > prev + 1 && distFromBottom < 24) {
      // Only explicit downward scrolling to the bottom re-engages auto-follow.
      stick.current = true;
    }
    updateLatest();
  };
  // Bottom streaming growth never touches scrollTop when `!stick`: only `keepHeld` (disclosure click)
  // or `stick` (following the bottom) adjusts scrollTop here.
  const retainPosition = useCallback(() => {
    if (keepHeld()) { /* what was just opened stays put */ }
    else if (stick.current && scroller.current) setScrollTop(scroller.current.scrollHeight);
    updateLatest();
  }, [keepHeld, setScrollTop, updateLatest]);
  // Compensate only rows strictly above the viewport top when VirtualHistory expands an unmeasured
  // placeholder into real content while the user is reading history.
  const onRowResize = useCallback((delta, rowTop) => {
    const el = scroller.current;
    if (!el) return;
    if (keepHeld()) { updateLatest(); return; }
    if (stick.current) { setScrollTop(el.scrollHeight); updateLatest(); return; }
    if (delta && rowTop < el.scrollTop - 1) setScrollTop(el.scrollTop + delta);
    updateLatest();
  }, [keepHeld, setScrollTop, updateLatest]);
  const retainRef = useRef(retainPosition); retainRef.current = retainPosition;
  useEffect(() => {
    const el = scroller.current;
    if (!el) return;
    const observer = new ResizeObserver(() => { if (el.clientHeight) retainRef.current(); });
    observer.observe(el);
    return () => observer.disconnect();
  }, []);
  useLayoutEffect(retainPosition, [blocks, transcript.queue, transcript.asks, expanded, retainPosition]);
  // Following resumes by itself if, with the line opened or closed, the end is still in view.
  useEffect(() => {
    const timer = setTimeout(() => {
      const el = scroller.current;
      if (!held.current || !el) return;
      held.current = null;
      stick.current = el.scrollHeight - el.scrollTop - el.clientHeight < 24;
      updateLatest();
    }, HOLD_MS);
    return () => clearTimeout(timer);
  }, [expanded, updateLatest]);
  useEffect(() => { setExpanded({}); followLatest(); }, [session?.id, followLatest]);
  // Your own message is always shown: sending follows the conversation again even after you scrolled up.
  useEffect(() => onFollowRequest(id => { if (id === session?.id) followLatest(); }), [session?.id, followLatest]);
  const onFileContextMenu = useCallback((e, path) => {
    if (!path) return;
    e.preventDefault();
    e.stopPropagation();
    setFileMenu({ path, dir: String(path).endsWith('/'), anchor: pointAnchor(e.clientX, e.clientY) });
  }, []);
  const disclosure = useMemo(() => ({ expanded, setExpanded, pauseFollowing, onOpenFile, onFileContextMenu, sessionId: session?.id }), [expanded, pauseFollowing, onOpenFile, onFileContextMenu, session?.id]);
  const sending = useStore(s => !readOnly && !!s.sending[session?.id]);
  const busy = transcript.running || transcript.compacting || sending;
  // Between one turn ending and a queued one starting, the line stays rather than going and coming back.
  const busySince = useRef(0);
  if (busy) busySince.current = Date.now();
  const queued = transcript.queue.followups.length > 0;
  const handing = !busy && queued && Date.now() - busySince.current < HAND_MS;
  const [, recheck] = useState(0);
  useEffect(() => { if (!handing) return; const timer = setTimeout(() => recheck(n => n + 1), HAND_MS); return () => clearTimeout(timer); }, [handing]);
  const working = busy || handing;
  const loading = !transcript.error && !transcript.loaded;
  const live = !!transcript.reply;
  return (
    <DisclosureContext.Provider value={disclosure}>
    <div className="transcript-shell">
    <div className="transcript" ref={scroller} onScroll={onScroll}
      onClickCapture={holdInPlace}
      onKeyDownCapture={e => { if (e.key === 'Enter' || e.key === ' ') holdInPlace(e); }}
      onWheelCapture={e => {
        held.current = null;
        if (e.target.closest('.tool-output, .tool-command, .diff')) { pauseFollowing(); return; }
        if (e.deltaY < 0) pauseFollowing();
      }}>
      <div className="transcript-inner">
        {transcript.error && <div className="block-error"><Icon name="alert" size={15} /> {transcript.error}</div>}
        <VirtualHistory items={blocks} scroller={scroller} onRowResize={onRowResize} renderItem={block => {
          switch (block.kind) {
            case 'user': return <UserMessage key={block.key} block={block} sessionId={session?.id} editable={!readOnly && !!session && !transcript.running && !block.steer && !block.text.startsWith('/')} />;
            case 'cron_fire': return <CronFireRow key={block.key} block={block} />;
            case 'update_restart': return <UpdateRestartRow key={block.key} block={block} />;
            case 'goal': return <GoalMarker key={block.key} block={block} />;
            case 'shell': return <ShellBlock key={block.key} block={block} />;
            case 'text': return <Markdown key={block.key} text={block.text} streaming={block.streaming} sessionId={session?.id} documentPath="" />;
            case 'usage': return <TurnFooter key={block.key} text={block.text} changes={readOnly ? [] : block.changes} sessionId={session?.id} last={block === lastUsage} />;
            case 'compaction': return <CompactionMarker key={block.key} {...block} blockKey={block.key} />;
            case 'thinking': return <Thinking key={block.key} {...block} blockKey={block.key} />;
            case 'work': return <WorkGroup key={block.key} items={block.items} tools={tools} live={live} behind={behind.has(block.key)} />;
            case 'tools': return <ToolGroup key={block.key} calls={block.calls} tools={tools} live={live} behind={behind.has(block.key)} />;
            case 'todos': return <TodoCard key={block.key} call={block.call} live={working && block.key === currentList?.key} />;
            // While it waits for you, the card at the end of the conversation shows it.
            case 'ask': return tools[block.call.id] && tools[block.call.id].status !== 'running' ? <AskBlock key={block.key} call={block.call} tool={tools[block.call.id]} /> : null;
            case 'session_spawn': return <SessionSpawnRow key={block.key} call={block.call} tool={tools[block.call.id]} />;
            case 'news': return <NewsRow key={block.key} blockKey={block.key} news={block.news} />;
            case 'error': return <ErrorBlock key={block.key} block={block} sessionId={readOnly ? null : session?.id} />;
            case 'notice': return <div key={block.key} className="block-notice" title={block.text}><FadeText>{block.text}</FadeText></div>;
            default: return null;
          }
        }} />
        {!readOnly && transcript.asks.length > 0 && <AskCard key={transcript.asks[0].id} sessionId={session?.id} ask={transcript.asks[0]} waiting={transcript.asks.length} />}
        <Pending queue={transcript.queue} />
        {working && !loading && !transcript.asks.length && <WorkingRow session={session} transcript={transcript} tools={tools} sending={sending} readOnly={readOnly} step={stepUnderWay(blocks, tools, live)} />}
        <div className="transcript-end" />
      </div>
    </div>
    {!following && <button className="transcript-follow" aria-label="Jump to latest" onClick={followLatest}><Icon name="arrowDown" size={15} /> Latest</button>}
    {loading && <div className="transcript-loading" role="status" aria-label="Loading conversation"><Spinner size={26} /></div>}
    </div>
    <FileContextMenu menu={fileMenu} sessionId={readOnly ? null : session?.id} onOpen={onOpenFile} onClose={() => setFileMenu(null)} />
    </DisclosureContext.Provider>
  );
}
