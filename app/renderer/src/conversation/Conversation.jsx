import { createContext, memo, useCallback, useContext, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { Icon } from '../Icons.jsx';
import { FileContextMenu, Markdown, Spinner, fileBadgeKind, pointAnchor } from '../ui.jsx';
import {
  commandNews, commandOf, estimateTokens, failureTitle, streamBlocks,
  formatTokens, newsLabel, questionAnswers, readIsImage, reportOf,
  shownToolName, toolStates, toolSummary, viewImagePaths,
} from './transcript.js';
import { sessionStateOf } from '../sessions/session-tree.js';
import { api, editMessage, getState, onFollowRequest, openChanges, openSession, openSettings, showActivity, stopSession, useStore } from '../store.js';
import { modelQuietMs } from './live.js';
import { VirtualHistory } from './VirtualHistory.jsx';
import { ImagePreview, ImageStrip } from '../files/ImagePreview.jsx';
import { callHunks, changeStats, liveCallStats } from './diffs.js';
import { DiffHunk } from './DiffHunk.jsx';
import { Composer } from '../composer/Composer.jsx';
import { AskCard } from './Asks.jsx';
import { RewindDialog } from './Rewind.jsx';

// Disclosure state belongs to the transcript, not a transient grouped row. A streamed thought can
// become a work group, and groups can split when text arrives. Preserve the user's choices by step ID.
const DisclosureContext = createContext(null);
const NO_BACKGROUND_STEPS = new Set();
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
const groupIds = (items, keyOf) => items.flatMap(item => item.kind === 'tools'
  ? item.calls.map(call => `group:tool:${keyOf(call.id)}`) : [`group:${keyOf(item.key)}`]);

// The daemon assigns entry and tool IDs only at commit. Keep the live UI identities for the
// corresponding blocks: replacing a DOM node loses focus, selections and virtual height as well
// as disclosure state. The actual IDs still drive tool lookup and Find.
function useReadingKeys({ entries, reply }) {
  const previous = useRef(null);
  const aliases = useMemo(() => {
    const last = previous.current;
    if (!last || entries.length < last.count) return new Map();
    if (!last.reply) return last.aliases;
    const added = entries.slice(last.count).find(row => row.entry.role === 'assistant');
    if (!added) return last.aliases;
    const next = new Map(last.aliases);
    const blocks = added.entry.blocks;
    let cursor = 0;
    last.reply.blocks.forEach((part, i) => {
      // A provider can insert extra thinking blocks or coalesce adjacent text.
      const index = blocks.findIndex((block, j) => j >= cursor && block.type === part.type &&
        (part.type === 'tool_call' ? part.name === block.name : block.text.startsWith(part.text)));
      if (index < 0) return;
      cursor = index + 1;
      const live = `live-${last.reply.started_at}-${i}`;
      if (part.type === 'tool_call') {
        const id = blocks[index].id;
        next.set(id, live);
        next.set(`work:${id}`, `work:${live}`);
      } else next.set(`${part.type === 'thinking' ? 'k' : 't'}${added.id}-${index}`, live);
    });
    return next;
  }, [entries]);
  useLayoutEffect(() => { previous.current = { count: entries.length, reply, aliases }; }, [entries, reply, aliases]);
  return useCallback(id => aliases.get(id) ?? id, [aliases]);
}

const textOf = result => (result?.content ?? []).map(c => c.text ?? '').join('').trimEnd();
function CopyButton({ text, label }) {
  const [copied, setCopied] = useState(false);
  const copy = () => {
    void navigator.clipboard.writeText(String(text ?? '')).catch(() => {});
    setCopied(true);
    setTimeout(() => setCopied(false), 1200);
  };
  return <button type="button" className="turn-action" aria-label={label} title={copied ? 'Copied' : 'Copy'} onClick={copy}>
    <Icon name={copied ? 'check' : 'copy'} size={14} />
  </button>;
}
// A session as a row names it: its title, or what it was called by when it is no longer listed.
const sessionLabel = id => (id && getState().sessions.find(s => s.id === id)?.title) || (id === 'parent' ? 'parent session' : String(id ?? ''));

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
function callFile(call) {
  if (['read', 'edit', 'write'].includes(call.name)) {
    const path = call.arguments?.path ?? call.arguments?.file_path;
    return typeof path === 'string' ? path : null;
  }
  if (call.name !== 'view_image') return null;
  const paths = viewImagePaths(call.arguments);
  return paths.length === 1 ? paths[0] : null;
}
const imageErrors = output => output.split('\n').filter(line => line.startsWith('Error (')).length;
const openFile = path => window.dispatchEvent(new CustomEvent('iris:open-file', { detail: path }));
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
  if (call.name === 'send_message') return 'Sending a message';
  if (call.name === 'view_chat') return 'Reading a chat';
  if (call.name === 'cron_create') return 'Scheduling a task';
  if (call.name === 'update_plan') return 'Updating the task list';
  if (call.name === 'grep_files') return `Searching ${call.arguments?.pattern ?? ''}`.trim();
  if (call.name === 'glob_files') return `Finding files ${call.arguments?.pattern ?? ''}`.trim();
  const name = shownToolName(call.name);
  const d = describeCall({ ...call, name });
  // A command that says what it does is read as that; a bare one is said to be running.
  if (name === 'bash') return d.raw ? `Running ${d.subject}` : d.subject;
  if (name === 'read' && d.verb === 'Viewed') return ['Viewing', d.subject].filter(Boolean).join(' ');
  if (NOW[name]) return [NOW[name], d.subject].filter(Boolean).join(' ');
  return d.verb ? [d.verb, d.subject].filter(Boolean).join(' ') : `Running ${d.subject}`;
}
export function describeCall(call, tool = null) {
  const a = call.arguments ?? {};
  const path = a.path ?? a.file_path ?? '';
  const firstWords = value => String(value ?? '').slice(0, 120).split('\n', 1)[0];
  if (call.name?.startsWith('mcp__')) {
    const [, server, method] = /^mcp__([^_]+(?:_[^_]+)*?)__(.+)$/.exec(call.name) ?? [null, 'MCP', call.name.slice(5)];
    const hint = Object.values(a).find(v => typeof v === 'string' && v.trim());
    return { verb: `MCP · ${server}`, subject: method, detail: hint ? firstWords(hint).slice(0, 64) : '', title: `${server} / ${method}` };
  }
  switch (call.name) {
    case 'bash': {
      const command = commandOf(a);
      if (a.description?.trim()) return { subject: a.description.trim(), title: command };
      return command ? { subject: shortCommand(command), title: command, raw: true } : { subject: 'a command', raw: true };
    }
    case 'read': {
      const asImage = readIsImage(path, tool);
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
    case 'write': return { verb: tool?.status === 'done' ? 'Wrote' : call.writing || tool?.status === 'running' ? 'Writing' : 'Write', subject: baseOf(path), title: path };
    case 'edit': return { verb: tool?.status === 'done' ? 'Edited' : call.writing || tool?.status === 'running' ? 'Editing' : 'Edit', subject: baseOf(path), title: path };
    case 'apply_patch': return { verb: 'Patched', subject: [...String(a.input ?? a.patch ?? '').matchAll(/^\*\*\* (?:Add|Update|Delete) File: (.+)$/gm)].map(m => baseOf(m[1])).join(', ') || 'files' };
    case 'write_command': return a.input ? { verb: 'Sent input to', subject: `command ${a.id ?? a.session_id ?? ''}` } : { verb: 'Read output of', subject: `command ${a.id ?? a.session_id ?? ''}` };
    case 'write_stdin': return a.chars ? { verb: 'Sent input to', subject: `command ${a.session_id ?? ''}` } : { verb: 'Read output of', subject: `command ${a.session_id ?? ''}` };
    case 'stop_command': return { verb: 'Stopped', subject: `command ${a.id ?? ''}` };
    case 'web_search': return { verb: 'Searched the web', subject: a.query ?? '' };
    case 'web_fetch': return { verb: 'Fetched', subject: urlLabel(a.url), title: a.url };
    case 'grep_files': return { verb: 'Searched', subject: a.pattern ?? '', title: a.path || undefined };
    case 'glob_files': return { verb: 'Found files', subject: a.pattern ?? '', title: a.path || undefined };
    case 'spawn_session': case 'spawn_agent': return { verb: a.fork ? 'Forked' : 'Started', subject: firstWords(a.title || a.description) };
    case 'send_message': return { verb: 'Sent a message to', subject: sessionLabel(a.to), title: a.message };
    case 'view_chat': return { verb: 'Viewed chat', subject: sessionLabel(a.id) };
    case 'send_agent': case 'send_session': return { verb: 'Messaged session', subject: `${a.id ?? ''}`, title: a.message };
    case 'stop_agent': case 'stop_session': return { verb: 'Interrupted session', subject: `${a.id ?? ''}` };
    case 'list_sessions': return { verb: 'Listed', subject: a.scope === 'all' || a.all ? 'all sessions' : 'sessions' };
    case 'update_session_meta': return { verb: 'Renamed', subject: firstWords(a.title || a.id) || 'session' };
    case 'delete_session': return { verb: 'Deleted session', subject: `${a.id ?? ''}` };
    case 'reparent_session': return { verb: 'Moved session', subject: `${a.id ?? ''}` };
    case 'cron_create': return { verb: 'Scheduled', subject: firstWords(a.name || a.schedule) };
    case 'cron_list': return { verb: 'Checked', subject: 'schedules' };
    case 'cron_delete': return { verb: 'Deleted', subject: `schedule ${a.id ?? ''}` };
    case 'track_request': return { verb: a.id ? 'Updated request' : 'Tracked request', subject: firstWords(a.title || a.id) || 'async task' };
    case 'resolve_request': return { verb: a.status === 'cancelled' ? 'Cancelled request' : 'Resolved request', subject: firstWords(a.id || a.summary) };
    case 'update_plan': return { verb: 'Updated', subject: 'the task list' };
    case 'skill': return { verb: 'Used skill', subject: a.name ?? 'skill' };
    case 'list_tasks': return { verb: 'Checked', subject: 'background tasks' };
    default: {
      // A tool this page has no words for: its name, and the one thing it was given that reads as words.
      const hint = path ? baseOf(path) : Object.values(a).find(v => typeof v === 'string' && v.trim() && v.length <= 200);
      return hint ? { verb: call.name, subject: firstWords(hint), title: path || undefined } : { subject: call.name };
    }
  }
}

const EditDiff = memo(function EditDiff({ hunks }) {
  if (!hunks.length) return null;
  return (
    <div className="diff">
      {hunks.slice(0, 8).map((h, i) => <DiffHunk key={i} hunk={h} inline first={i === 0} />)}
    </div>
  );
});

const sumStats = (total, stats) => stats ? {
  added: total.added + stats.added, removed: total.removed + stats.removed,
  written: total.written + (stats.written ?? 0),
} : total;
const noStats = { added: 0, removed: 0, written: 0 };
function DiffStats({ stats, showZero = false }) {
  return <>
    {(stats.added > 0 || (showZero && !stats.written)) && <span className="plus">+{stats.added}</span>}
    {(stats.removed > 0 || (showZero && !stats.written)) && <span className="minus">−{stats.removed}</span>}
    {stats.written > 0 && <span>{stats.written} {stats.written === 1 ? 'line' : 'lines'} written</span>}
  </>;
}

// Inline disclosure triangle, right after a row's text (as in Claude).
const Caret = ({ open }) => <Icon name={open ? 'caretDown' : 'caretRight'} size={14} className="step-caret" />;
const outputText = text => text.length > 8000 ? text.slice(0, 8000) + '\n…' : text;

// bare: the step is the only one in its group, whose line already says what it is. Opening the group then
// shows what the step did, not the same line once more with another arrow to press.
const ToolCall = memo(function ToolCall({ call, tool, stepKey, bare = false }) {
  const [opened, setOpen] = useDisclosure(`tool:${stepKey}`);
  const open = bare || opened;
  const { onOpenFile, onFileContextMenu, sessionId, setExpanded, pauseFollowing } = useContext(DisclosureContext);
  // Shown open as the only step, it stays open when the group gains another: what someone is reading must
  // not fold away under them.
  useEffect(() => { if (bare) setExpanded(previous => previous[`tool:${stepKey}`] ? previous : { ...previous, [`tool:${stepKey}`]: true }); }, [bare, stepKey, setExpanded]);
  const { verb, subject, detail, mono, title } = describeCall(call, tool);
  const status = tool?.status ?? 'pending';
  const failed = ['error', 'cancelled'].includes(status);
  const output = open || call.name === 'view_image' ? textOf(tool?.result) : '';
  const partialErrors = call.name === 'view_image' && !failed ? imageErrors(output) : 0;
  const shownOutput = outputText(output);
  const images = useMemo(() => callImages(call, tool), [call, tool]);
  const a = call.arguments ?? {};
  const filePath = failed ? null : callFile(call);
  const hunks = callHunks(call, tool);
  const stats = liveCallStats(call, tool);
  const openTarget = onOpenFile || openFile;
  const structured = call.name?.startsWith('mcp__') || call.name === 'skill';
  const boxedOutput = open && output && <pre className={`tool-output boxed ${status === 'error' ? 'error' : ''}`}>{shownOutput}</pre>;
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
        {stats && <span className="step-stats" title={filePath && hunks.length ? 'View changes' : undefined}
          onClick={filePath && hunks.length && sessionId ? e => { e.stopPropagation(); openChanges(sessionId, call.turnKey); } : undefined}>
          <DiffStats stats={stats} />
        </span>}
        {call.name === 'web_search' && status === 'running' && tool.startedAt > 0 && <Elapsed since={tool.startedAt} />}
        {failed && <span className="step-failed">{status === 'cancelled' ? 'Cancelled' : 'Failed'}</span>}
        {!failed && partialErrors > 0 && <span className="step-failed">{partialErrors} failed</span>}
        <Caret open={open} />
      </div>}
      {open && (
        <div className="step-detail tool-detail">
          {call.name === 'bash'
            ? <div className={`tool-console ${status === 'error' ? 'error' : ''}`}>
                <pre className="tool-command"><span className="prompt">$</span> {commandOf(a)}</pre>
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
            ? <><pre className="tool-command">{a.input ?? a.patch}</pre>{boxedOutput}</>
            : <ToolDetail structured={structured}>
                {structured && Object.keys(a).length > 0 && <pre className="tool-command">{JSON.stringify(a, null, 2)}</pre>}
                {hunks.length > 0 && <EditDiff hunks={hunks} />}
                {images.length > 0 && <ImageStrip images={images} maxVisible={8} onOpenFile={sessionId ? openTarget : null} onOpenPreview={pauseFollowing} />}
                {(failed || (call.name !== 'write' && call.name !== 'edit')) && boxedOutput}
                {!output && !images.length && status === 'running' && <div className="tool-running">Running…</div>}
              </ToolDetail>}
          {!bare && filePath && hunks.length > 0 && sessionId && <button className="step-open" onClick={() => openChanges(sessionId, call.turnKey)}>View changes</button>}
          {filePath && (!hunks.length || status === 'done') && <button className="step-open" onClick={() => openTarget(filePath)} onContextMenu={e => onFileContextMenu?.(e, filePath)}>Open {baseOf(filePath)}</button>}
        </div>
      )}
    </div>
  );
});

function ToolDetail({ structured, children }) {
  return structured ? <div className="cc-structured-detail">{children}</div> : children;
}

// One reasoning step inside a folded group: its first line, opening to the full text.
const firstLine = text => String(text ?? '').split('\n').map(l => l.replace(/[*_`#>]/g, '').trim()).find(Boolean) ?? '';
const thoughtLabel = ms => ms > 800 ? `Thought for ${seconds(ms)}` : 'Thought';
const ReasoningTokens = ({ tokens }) => tokens > 0 ? <span className="reasoning-tokens" title="Reasoning tokens reported by the provider">{formatTokens(tokens)} tokens</span> : null;
function WorkNote({ item, stepKey }) {
  const [open, setOpen] = useDisclosure(`note:${stepKey}`);
  const { sessionId } = useContext(DisclosureContext) ?? {};
  if (item.hidden || item.redacted || !item.text) return <div className="step static"><div className="step-head"><span className="step-text">{thoughtLabel(item.durationMs)}</span><ReasoningTokens tokens={item.tokens} /></div></div>;
  return (
    <div className={`step thought ${open ? 'open' : ''}`}>
      <div className="step-head" role="button" tabIndex={0} aria-expanded={open} onClick={() => setOpen(o => !o)} onKeyDown={e => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); setOpen(o => !o); } }}>
        <FadeText className={`step-text ${item.streaming ? 'shimmer' : ''}`}>{open ? thoughtLabel(item.durationMs) : firstLine(item.text) || 'Thought'}</FadeText>
        <ReasoningTokens tokens={item.tokens} />
        <Caret open={open} />
      </div>
      {open && <div className="step-detail step-markdown"><ThoughtText text={item.text} sessionId={sessionId} historyRef={item.historyRef} id={stepKey} /></div>}
    </div>
  );
}

// The steps of an open group. A long run (A model can do sixty things without a word between
// them) opens to its last steps, where the work ended up, with the earlier ones one press away: opening a group
// should not push the rest of the conversation a screen and a half down.
const STEPS_SHOWN = 8;
function WorkSteps({ items, calls, tools }) {
  const { expanded, keyOf } = useContext(DisclosureContext);
  const steps = items.flatMap(item => item.kind === 'tools'
    ? item.calls.map(call => ({ key: keyOf(call.id), running: tools[call.id]?.status === 'running', call }))
    : [{ key: keyOf(item.key), item }]);
  // What is still running is at the end, where the latest step is read: a long command begun earlier would
  // otherwise sit at the top, above steps that have long finished, or among the hidden earlier ones.
  const rows = [...steps.filter(row => !row.running), ...steps.filter(row => row.running)];
  const [all, setAll] = useDisclosure(`steps:${steps[0]?.key}`);
  // A step that is open (opened by hand earlier, or by Find in conversation to show a match) is never among the
  // hidden ones: then the whole run shows.
  const early = rows.length <= STEPS_SHOWN + 2 ? [] : rows.slice(0, rows.length - STEPS_SHOWN);
  const hidden = all || early.some(row => expanded[`tool:${row.key}`] || expanded[`note:${row.key}`]) ? 0 : early.length;
  return <div className="work-body">
    {hidden > 0 && <div className="step earlier"><div className="step-head" role="button" tabIndex={0} onClick={() => setAll(true)} onKeyDown={e => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); setAll(true); } }}>
      <span className="step-text">{hidden} earlier steps</span><Icon name="caretRight" size={14} className="step-caret" /></div></div>}
    {rows.slice(hidden).map(({ key, call, item }) => call
      ? <ToolCall key={key} stepKey={key} call={call} tool={tools[call.id]} bare={items.length === 1 && calls.length === 1} />
      : <WorkNote key={key} stepKey={key} item={item} />)}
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
  const { onOpenFile, onFileContextMenu, sessionId, pauseFollowing, keyOf } = useContext(DisclosureContext);
  const [open, setOpen] = useDisclosure(groupIds(items, keyOf));
  const calls = useMemo(() => items.flatMap(i => i.kind === 'tools' ? i.calls : []), [items]);
  const active = calls.filter(c => tools[c.id]?.status === 'running');
  const running = active.length > 0 || items.some(i => i.streaming) || (live && calls.some(c => !tools[c.id]));
  const failed = calls.reduce((n, c) => {
    const t = tools[c.id];
    if (t?.status === 'error') return n + 1;
    if (c.name === 'view_image' && t?.status === 'done') return n + imageErrors(textOf(t.result));
    return n;
  }, 0);
  const cancelled = calls.filter(c => tools[c.id]?.status === 'cancelled').length;
  const thinkMs = items.reduce((n, i) => n + (i.kind === 'thinking' ? i.durationMs ?? 0 : 0), 0);
  const changeKey = calls.find(c => callFile(c) && callHunks(c, tools[c.id]).length)?.turnKey;
  const edits = useMemo(() => calls.reduce((t, c) => sumStats(t, liveCallStats(c, tools[c.id])), noStats), [calls, tools]);
  const onlyCall = calls.length === 1 ? calls[0] : null;
  const only = onlyCall ? describeCall(onlyCall, tools[onlyCall.id]) : null;
  const onlyFile = onlyCall && !['error', 'cancelled'].includes(tools[onlyCall.id]?.status) ? callFile(onlyCall) : null;
  const groupImages = useMemo(() => calls.flatMap(c => callImages(c, tools[c.id])), [calls, tools]);
  const latest = items.at(-1);
  const thinkingNow = running && latest?.kind === 'thinking' && latest.streaming;
  // While a step runs, the line names it ("Running make check"): a long command otherwise reads as the agent
  // having stopped. The step most recently begun of those still running.
  const runningCall = thinkingNow ? null : active.at(-1) ?? calls.findLast(c => c.writing && (c.name === 'write' || c.name === 'edit'));
  const background = behind && !!runningCall && !runningCall.writing;
  const nowText = runningCall && !background ? runningLabel(runningCall) : null;
  const summary = () => only && (background || (!only.mono && !only.raw))
    ? [only.verb, only.subject].filter(Boolean).join(' ') : toolSummary(calls, tools);
  // When the step now under way began (the earliest of those still running).
  const started = active.reduce((ms, c) => Math.min(ms, tools[c.id].startedAt || Infinity), Infinity);
  const openTarget = onOpenFile || openFile;
  return (
    <div className={`tool-group work ${open ? 'open' : ''}`}>
      <div className="tool-group-head" role="button" tabIndex={0} aria-expanded={open}
        onClick={e => { if ((e.metaKey || e.ctrlKey) && onlyFile) { openTarget(onlyFile); return; } setOpen(o => !o); }}
        onKeyDown={e => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); setOpen(o => !o); } }}>
        {/* (No moving mark here: the one mark of the turn is on the line under it, which stays where it is. A
            step's line coming and going there made the end of the conversation jump with every short command.) */}
        <FadeText className={`group-summary ${running && !background ? 'shimmer' : ''}`}>
          {thinkingNow ? (firstLine(latest.text) || 'Thinking')
            : background ? <>{summary()}<span className="group-still">{only ? ', still running' : `, ${active.length} still running`}</span></>
            : nowText ? <>{nowText}{active.length > 1 && <span className="group-also"> · {active.length - 1} more running</span>}</>
            : onlyFile && only?.verb ? <>
                <span>{only.verb} </span>
                <span className="file-ref-inline" data-kind={fileBadgeKind(onlyFile)} onContextMenu={e => onFileContextMenu?.(e, onlyFile)}>{only.subject}</span>
              </>
            : (summary() || (running ? 'Working' : thoughtLabel(thinkMs)))}
        </FadeText>
        {failed > 0 && <span className="group-failed">({failed} failed)</span>}
        {cancelled > 0 && <span className="group-failed">({cancelled} cancelled)</span>}
        {running && Number.isFinite(started) && <Elapsed since={started} />}
        {(edits.added > 0 || edits.removed > 0 || edits.written > 0) && (
          <span className="group-diff-stats" title={changeKey ? 'View changes' : undefined}
            onClick={changeKey && sessionId ? e => { e.stopPropagation(); openChanges(sessionId, changeKey); } : undefined}>
            <DiffStats stats={edits} />
          </span>
        )}
        <Caret open={open} />
      </div>
      {onlyFile && !changeKey && sessionId && (
        <button type="button" className="work-quick-open" onClick={() => openTarget(onlyFile)} onContextMenu={e => onFileContextMenu?.(e, onlyFile)}
          title={`Open ${onlyFile}`} aria-label={`Open ${only?.subject ?? onlyFile}`}>
          <Icon name="arrowUpRight" size={12} />
        </button>
      )}
      {changeKey && sessionId && (
        <button type="button" className="work-quick-open" onClick={() => openChanges(sessionId, changeKey)}
          title="View changes" aria-label="View changes">
          <Icon name="fileDiff" size={12} />
        </button>
      )}
      {!open && groupImages.length > 0 && <ImageStrip images={groupImages} onOpenFile={sessionId ? openTarget : null} onOpenPreview={pauseFollowing} />}
      {open && <WorkSteps items={items} calls={calls} tools={tools} />}
    </div>
  );
}, (a, b) => a.items === b.items && a.live === b.live && a.behind === b.behind &&
  // A running command changes the global tools map, not the earlier groups.
  (a.tools === b.tools || a.items.every(item => item.kind !== 'tools' ||
    item.calls.every(call => a.tools[call.id] === b.tools[call.id]))));

const seconds = ms => ms < 60000 ? `${Math.max(1, Math.floor(ms / 1000))}s` : `${Math.floor(ms / 60000)}m ${Math.floor(ms % 60000 / 1000)}s`;

// Reasoning comes in four shapes: streamed in full, summarized by the provider, redacted, or hidden
// entirely (billed but never sent). Only the first two have text to open.
function Thinking({ text, streaming, redacted, hidden, durationMs, blockKey, tokens, historyRef }) {
  const [open, setOpen] = useDisclosure([`group:${blockKey}`, `note:${blockKey}`]);
  const { sessionId } = useContext(DisclosureContext) ?? {};
  const label = thoughtLabel(durationMs);
  if (hidden || redacted || !text) {
    return <div className="thinking"><div className="tool-group-head static">{streaming ? <span className="shimmer">Thinking</span> : <span>{label}</span>}<ReasoningTokens tokens={tokens} /></div></div>;
  }
  // Only preview text when collapsed. The expanded body already contains the whole thought.
  const trimmed = streaming && !open ? text.trimEnd() : '';
  const latest = trimmed.slice(trimmed.lastIndexOf('\n') + 1).replace(/[*_`#>]/g, '').trim();
  return (
    <div className="thinking">
      <button className="tool-group-head thinking-head" aria-expanded={open} onClick={() => setOpen(o => !o)} title={[label, tokens > 0 ? `${formatTokens(tokens)} reasoning tokens` : null].filter(Boolean).join(' · ')}>
        {streaming ? <span className="shimmer thinking-latest">{latest || 'Thinking'}</span> : <FadeText className="thinking-gist">{open ? label : firstLine(text) || label}</FadeText>}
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

const TurnChanges = memo(function TurnChanges({ changes, sessionId, turnKey }) {
  const totals = changes.map(changeStats).reduce(sumStats, noStats);
  return (
    <button type="button" className="changes-pill" onClick={() => openChanges(sessionId, turnKey)}>
      <Icon name="fileDiff" size={14} />{changes.length === 1 ? changes[0].path.split('/').pop() : `${changes.length} files changed`}
      <DiffStats stats={totals} showZero />
    </button>
  );
});

const LIST_ITEM = /^(\s*)(\d+[.)]|[-*\u2022])\s+(.*)$/;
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
function userInline(text) {
  if (!text.includes('`')) return text;
  return text.split(/(`[^`\n]+`)/).map((part, i) => part.length > 2 && part.startsWith('`') && part.endsWith('`')
    ? <code key={i} className="ub-inline-code">{part.slice(1, -1)}</code> : part);
}
function UserLines({ text }) {
  const lines = text.split('\n');
  const width = m => m[1].replace(/\t/g, '   ').length;
  const items = lines.map(l => LIST_ITEM.exec(l));
  if (!items.some(Boolean)) return userInline(text);
  const base = Math.min(...items.filter(Boolean).map(width)); // the shallowest item is the top level
  return lines.map((line, i) => {
    const m = items[i];
    if (!m) return <div key={i} className="ub-line">{line ? userInline(line) : '\u00a0'}</div>;
    const depth = Math.floor((width(m) - base) / 3);
    return <div key={i} className="ub-li" style={{ '--depth': depth }}><span className="ub-marker">{/\d/.test(m[2]) ? m[2] : '•'}</span>{userInline(m[3])}</div>;
  });
}

// A message you sent: images and files it carried, and (on hover) copy and edit.
const UserMessage = memo(function UserMessage({ block, sessionId, editable }) {
  const [editing, setEditing] = useState(false);
  const [rewinding, setRewinding] = useState(false);
  const { onFileContextMenu } = useContext(DisclosureContext) ?? {};
  if (editing) {
    return (
      <div className="user-row editing">
        <Composer autoFocus initialText={block.text} placeholder="Edit message" onCancel={() => setEditing(false)}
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
        {block.images?.length > 0 && <div className="user-images">{block.images.map((img, i) => <ImagePreview key={i} src={`data:${img.mimeType};base64,${img.data}`} alt={`Attached image ${i + 1}`} />)}</div>}
        {block.files?.length > 0 && <div className="user-files">{block.files.map(path => <button key={path} className="attachment file" title={path} onClick={() => openFile(path)} onContextMenu={e => onFileContextMenu?.(e, path)}><Icon name="fileAny" size={15} /><span>{path.split('/').pop()}</span></button>)}</div>}
        {block.text && <div className="user-bubble"><UserText text={block.text} /></div>}
        <div className="user-actions">
          <CopyButton text={block.text} label="Copy message" />
          {editable && <button type="button" className="turn-action" aria-label="Edit message" title="Edit" onClick={() => setEditing(true)}><Icon name="edit" size={14} /></button>}
          {editable && <button type="button" className="turn-action" aria-label="Go back to here" title="Go back to before this message" onClick={() => setRewinding(true)}><Icon name="rewind" size={14} /></button>}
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
  return questionAnswers(call, tool).map(([question, answer], i) => (
    <div key={i} className="ask-block">
      <div className="ask-q"><Icon name="question" size={15} /> {question}</div>
      <div className="ask-a">{answer}</div>
    </div>
  ));
}

// Quiet, borderless Iris-style timeline row shared by session activity and scheduled wake-ups.
function TimelineRow({ blockKey, toolId, target, className = '', heading, children }) {
  const [open, setOpen] = useDisclosure(blockKey);
  return (
    <div className={`tl-item ${className} ${open ? 'open' : ''}`} data-tool-id={toolId}>
      <div className="tl-row">
        <button type="button" className="tl-row-main" aria-expanded={open} onClick={() => setOpen(o => !o)}>
          {heading}
          <Caret open={open} />
        </button>
        {target && (
          <button type="button" className="tl-jump" title={`Open ${target.title}`} onClick={() => openSession(target.id)}>
            Open ↗
          </button>
        )}
      </div>
      {open && <div className="tl-body">{children}</div>}
    </div>
  );
}

function SessionRow({ blockKey, toolId, target, title, verb, text, dotState, failed, children }) {
  const preview = firstLine(text);
  const heading = <>
    <span className={`tree-dot ${dotState}`} />
    <span className="tl-verb">{verb}</span>
    <span className="tl-name">{title}</span>
    {preview && <FadeText className="tl-preview" title={preview}>{preview}</FadeText>}
  </>;
  return <TimelineRow blockKey={blockKey} toolId={toolId} className={failed ? 'failed' : ''}
    target={target && { id: target.id, title }} heading={heading}>{children}</TimelineRow>;
}

function useActivity({ block, tool, session }) {
  const { news, call, at } = block;
  const spawn = block.kind === 'session_spawn';
  const args = call?.arguments ?? {};
  const output = textOf(tool?.result);
  const resultId = (spawn ? /^Started (?:child session|subagent) ([A-Za-z0-9_-]+)/ : /^Sent to ([A-Za-z0-9_-]+)/).exec(output)?.[1];
  const id = news?.id || resultId || (args.to === 'parent' ? session.parent_id : args.to);
  const target = useStore(s => id && s.sessions.find(x => x.id === id));
  const failed = !news && tool && tool.status !== 'running' && !resultId;
  const date = at ? new Date(at) : null;
  if (spawn) {
    const label = failed ? 'Failed to start' : !resultId ? 'Starting' : args.fork ? 'Forked' : 'Started';
    return {
      target, date, label, verb: label, icon: 'fork', panel: 'Child session',
      title: target?.title || args.title || args.description || 'Child session',
      text: String(args.prompt || (!failed && output) || ''), error: failed ? output || label : '',
      preview: { running: 'Running', waiting: 'Waiting for input', failed: 'Failed' }[sessionStateOf(target)],
    };
  }
  const text = String(news?.message ?? args.message ?? '');
  return {
    target, date, text, icon: 'chat', panel: 'Message',
    title: target?.title || news?.title || (args.to === 'parent' ? 'parent session' : id) || 'Session',
    label: news ? newsLabel(news) : failed ? 'Failed to send to' : resultId ? 'Sent a message to' : 'Sending to',
    verb: failed ? 'Failed to send to' : news ? 'From' : 'To',
    preview: firstLine(text.slice(0, 160)), error: failed ? output || 'Message not sent' : '',
  };
}

const ActivityRow = memo(function ActivityRow(props) {
  const { block } = props;
  const { label, title, date, error, verb, icon, preview } = useActivity(props);
  const selected = useStore(s => s.activityKey === block.key);
  return <button className={`activity-row${error ? ' failed' : ''}`} data-tool-id={block.call?.id}
    aria-label={`${label} ${title}`} aria-pressed={selected} onClick={() => showActivity(selected ? null : block.key)}>
    <Icon name={icon} size={16} />
    <span>{verb}</span>
    <strong>{title}</strong>
    <span className="activity-preview">{preview}</span>
    {date && <time>{date.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })}</time>}
    <Icon name="chevronRight" size={15} />
  </button>;
});

export function ActivityPanel(props) {
  const { target, title, label, date, text, error, panel } = useActivity(props);
  return <aside className="right-panel activity-panel" aria-label={panel}>
    <header>
      <strong>{panel}</strong>
      <button className="icon-button" aria-label={`Close ${panel.toLowerCase()}`} onClick={() => showActivity(null)}><Icon name="x" size={16} /></button>
    </header>
    <div className="message-content">
      <div className="message-meta">
        <span>{label}</span>
        {target ? <button title="Open session" onClick={() => openSession(target.id)}>{title} <Icon name="arrowUpRight" size={15} /></button> : <strong>{title}</strong>}
        {date && <time>{date.toLocaleString([], { dateStyle: 'medium', timeStyle: 'short' })}</time>}
      </div>
      {text && <Markdown text={text} sessionId={props.session.id} documentPath="" />}
      {error && <div className="tl-error">{error}</div>}
    </div>
  </aside>;
}

// Reports, stops and removals in older histories are events, not direct messages.
function SessionEventRow({ news, blockKey }) {
  const { sessionId } = useContext(DisclosureContext);
  const target = useStore(s => news.id ? s.sessions.find(x => x.id === news.id) ?? null : null);
  const dotState = news.eventKind === 'failed' ? 'failed'
    : news.eventKind === 'stopped' || news.eventKind === 'removed' ? 'stopped'
    : target ? sessionStateOf(target)
    : news.state === 'running' ? 'running'
    : 'done';
  const title = target?.title || news.title || 'Session';
  return <SessionRow blockKey={blockKey} target={target} title={title} verb={newsLabel(news)}
    text={news.message || news.userMessage || news.summary} dotState={dotState} failed={news.eventKind === 'failed'}>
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
    {!news.message && !news.userMessage && news.summary && <div className="tl-note">{news.summary}</div>}
  </SessionRow>;
}

// An update restart resumed an interrupted session: a quiet timeline row.
function UpdateRestartRow({ block }) {
  const { sessionId } = useContext(DisclosureContext) ?? {};
  const restart = block.restart;
  const heading = <>
    <Icon name="refresh" size={14} className="tl-clock" />
    <span className="tl-verb">Updated</span>
    <span className="tl-name">Iris {restart.version || 'new version'}</span>
    <span className="tl-preview">Restarted and resumed the interrupted session</span>
  </>;
  return <TimelineRow blockKey={block.key} className="update-restart" heading={heading}>
    <Markdown text={restart.text} sessionId={sessionId} documentPath="" />
  </TimelineRow>;
}

// A cron schedule firing into this session: a quiet timeline row that expands to the task.
function CronFireRow({ block }) {
  const { sessionId } = useContext(DisclosureContext) ?? {};
  const cron = block.cron;
  const preview = firstLine(cron.task);
  const heading = <>
    <Icon name="clock" size={14} className="tl-clock" />
    <span className="tl-verb">Scheduled</span>
    <span className="tl-name" title={cron.name}>{cron.name}</span>
    {preview && <FadeText className="tl-preview" title={preview}>{preview}</FadeText>}
  </>;
  return <TimelineRow blockKey={block.key} className="cron-fire" heading={heading}>
    {cron.schedule && <div className="tl-subhead">{cron.schedule}{cron.firedAt ? ` · fired ${cron.firedAt}` : ''}</div>}
    <Markdown text={cron.task} sessionId={sessionId} documentPath="" />
  </TimelineRow>;
}

// News of a background task, or a message from another session.
function NewsRow({ news, blockKey }) {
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
// A turn that has said nothing for minutes, with no step running: say so, and offer what helps.
function StallRow({ session, quiet }) {
  return (
    <div className="working stalled" role="status">
      <Icon name="alert" size={14} />
      <span className="stalled-text">No output for {seconds(quiet)}</span>
      <button type="button" className="button small" onClick={() => stopSession(session.id)}>Stop</button>
    </div>
  );
}
function WorkingRow({ session, transcript, sending = false, step = null, readOnly = false }) {
  const [, tick] = useState(0);
  useEffect(() => { const t = setInterval(() => tick(n => n + 1), 1000); return () => clearInterval(t); }, []);
  const connected = useStore(s => s.connection.connected);
  const now = Date.now();
  // Sample the estimate four times a second, independently of the stream rate.
  const tokens = useMemo(() => Math.round((transcript.reply?.blocks ?? []).reduce(
    (n, b) => n + estimateTokens(b.text ?? b.arguments ?? ''), 0,
  )), [session.id, transcript.reply?.started_at, Math.floor(now / 250)]);
  if (sending && !transcript.running) return <div className="working"><Spinner size={14} spectrum /><span className="shimmer">Thinking</span></div>;
  const startedAt = transcript.turn_started_at;
  const last = transcript.reply?.blocks.at(-1);
  const tools = Object.values(transcript.tools);
  const running = tools.at(-1);
  const search = tools.findLast(tool => tool.name === 'web_search');
  const stepLabel = running ? runningLabel(running) : null;
  const state = transcript.compacting ? 'Compacting conversation'
    : transcript.retry ? `Retrying · attempt ${transcript.retry.attempt} of ${transcript.retry.max}`
    : step === 'thinking' ? 'Thinking' : step === 'step' ? 'Working'
    : !last || last.type === 'thinking' ? (stepLabel ?? 'Thinking')
    : last.type === 'tool_call' ? (stepLabel ?? 'Working')
    : 'Writing';
  const elapsed = startedAt ? Math.max(0, now - startedAt) : 0;
  const quiet = connected ? modelQuietMs(transcript, now) : 0;
  if (!readOnly && quiet >= STALL_MS) return <StallRow session={session} quiet={quiet} />;
  return (
    <div className="working" title={transcript.retry?.reason}>
      <Spinner size={14} spectrum kind={state === 'Writing' ? 'orbit' : step === 'step' || (stepLabel && state === stepLabel) ? 'swap' : 'tumble'} />
      {(state !== 'Writing' || quiet >= QUIET_MS) && <span className="shimmer">{quiet >= QUIET_MS ? 'Waiting for the model' : state}</span>}
      {search?.started_at > 0
        ? <span className="working-meta">Web search · {seconds(Math.max(0, Date.now() - search.started_at))}</span>
        : elapsed >= 1000 && <span className="working-meta">{seconds(elapsed)}</span>}
      {tokens > 0 && <span className="working-meta">{formatTokens(tokens)} tokens</span>}
    </div>
  );
}

// What each open conversation currently shows, for Find in conversation: its blocks with the keys their
// rows carry, and the tool results.
export const transcriptBlocks = new Map(); // session id -> { blocks, tools }

// Surface the provider's error and a link to settings when applicable.
function ErrorBlock({ block }) {
  const failure = block.failure;
  if (!failure) return <div className="block-error"><Icon name="alert" size={15} /> {block.text}</div>;
  return (
    <div className="block-error described" title={block.text}>
      <Icon name="alert" size={15} />
      <div className="block-error-body">
        <div className="block-error-title">{failureTitle(failure)}</div>
        {failure.detail && <div className="block-error-detail">{failure.detail}</div>}
      </div>
      {failure.fix === 'settings' && <button type="button" className="block-error-action" onClick={() => openSettings(true, 'providers')}>Open Settings</button>}
    </div>
  );
}

// Shell output recorded in older conversations.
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

// The inspected step, or the row crossing the top after a scroll. A tall row can grow below
// the viewport while its top is offscreen: its height change isn't the distance the reader moved.
function readingAnchor(el, target) {
  const rect = el.getBoundingClientRect();
  const at = target ?? document.elementFromPoint(rect.left + rect.width / 2, rect.top + 1);
  const node = at?.closest('.step:not(.earlier), .history-virtual-row');
  if (!node || !el.contains(node)) return null;
  return { node, top: node.getBoundingClientRect().top - rect.top };
}

export function Transcript({ session, transcript, finished, baseBlocks, readOnly = false, onOpenFile }) {
  const scroller = useRef(null);
  const findRow = useRef(null);
  const stick = useRef(true);
  const previousTop = useRef(0);
  const anchor = useRef(null);
  const [following, setFollowing] = useState(true);
  const [expanded, setExpanded] = useState({});
  const keyOf = useReadingKeys(transcript);
  const [fileMenu, setFileMenu] = useState(null);
  // "Latest" appears only when there is unseen content below — not merely because you opened a step.
  const updateLatest = useCallback(() => {
    const el = scroller.current;
    if (el) setFollowing(stick.current || el.scrollHeight - el.scrollTop - el.clientHeight <= 1);
  }, []);
  const setScrollTop = useCallback(top => {
    const el = scroller.current;
    if (!el) return;
    const clamped = Math.max(0, Math.min(top, Math.max(0, el.scrollHeight - el.clientHeight)));
    if (Math.abs(el.scrollTop - clamped) >= 0.5) el.scrollTop = clamped;
    previousTop.current = el.scrollTop;
  }, []);
  const pauseFollowing = useCallback(() => {
    if (stick.current && scroller.current) anchor.current = readingAnchor(scroller.current);
    stick.current = false;
    updateLatest();
  }, [updateLatest]);
  const holdInPlace = e => {
    const el = scroller.current;
    if (!el?.contains(e.target) || !e.target.closest('.history-virtual-row')) return;
    stick.current = false;
    anchor.current = readingAnchor(el, e.target);
    updateLatest();
  };
  const followLatest = useCallback(() => {
    anchor.current = null;
    stick.current = true;
    setFollowing(true);
    const el = scroller.current;
    if (el) setScrollTop(el.scrollHeight);
  }, [setScrollTop]);
  const committed = useRef(null);
  const tools = useMemo(() => toolStates(transcript, finished), [finished, transcript.tools]);
  const timeline = useMemo(() => streamBlocks(baseBlocks, transcript, tools,
    committed.current?.sessionId === session?.id ? committed.current?.timeline : null),
  [baseBlocks, transcript.reply, transcript.tools, transcript.running, tools, session?.id]);
  const { blocks, plan: currentList } = timeline;
  useLayoutEffect(() => { committed.current = { sessionId: session?.id, timeline }; }, [timeline, session?.id]);

  useLayoutEffect(() => {
    if (readOnly || !session?.id) return;
    const entry = { blocks, tools, findRow };
    transcriptBlocks.set(session.id, entry);
    return () => { if (transcriptBlocks.get(session.id) === entry) transcriptBlocks.delete(session.id); };
  }, [blocks, tools, session?.id, readOnly]);
  // Groups of steps that the agent wrote on after: a step of theirs still running is not what is
  // happening now (see WorkGroup's `behind`).
  const behind = useMemo(() => {
    if (!Object.keys(transcript.tools).length) return NO_BACKGROUND_STEPS;
    const keys = new Set();
    let later = false;
    for (let i = blocks.length - 1; i >= 0; i--) {
      const b = blocks[i];
      if (b.kind === 'user' && !b.steer) break;
      if (b.kind === 'user') later = false;
      else if ((b.kind === 'work' || b.kind === 'tools') && later) keys.add(b.key);
      else if (['text', 'session_spawn', 'session_send', 'ask'].includes(b.kind)) later = true;
    }
    return keys;
  }, [blocks, transcript.tools]);
  // Virtual rows can briefly shrink and clamp scrollTop during a commit, before Markdown
  // finishes mounting. Don't interpret that intermediate position as a scroll away from Latest.
  const retainPosition = useCallback((scrolled = false) => {
    const el = scroller.current;
    if (!el || !el.clientHeight) return;
    const top = el.scrollTop;
    const prev = previousTop.current;
    const bottom = el.scrollHeight - el.clientHeight;
    if (top !== prev && (scrolled || !stick.current || el.querySelector('.find-active-block'))) {
      previousTop.current = top;
      // Shrinking content can clamp scrollTop. It isn't a request to change following mode.
      if (top > prev || top < bottom - 1) stick.current = top > prev && top >= bottom - 1;
      anchor.current = stick.current ? null : readingAnchor(el);
    }
    const hold = anchor.current;
    if (stick.current) setScrollTop(bottom);
    else if (!hold?.node.isConnected) anchor.current = readingAnchor(el);
    else {
      const delta = hold.node.getBoundingClientRect().top - el.getBoundingClientRect().top - hold.top;
      if (Math.abs(delta) >= 0.5) {
        setScrollTop(top + delta);
        // Closing a disclosure may leave too little room. Don't spring back on the next append.
        if (Math.abs(el.scrollTop - top - delta) > 1) anchor.current = readingAnchor(el);
      }
    }
    updateLatest();
  }, [setScrollTop, updateLatest]);
  useEffect(() => {
    const el = scroller.current;
    if (!el) return;
    const observer = new ResizeObserver(() => retainPosition());
    observer.observe(el);
    observer.observe(el.querySelector('.transcript-inner'));
    return () => observer.disconnect();
  }, [retainPosition]);
  useLayoutEffect(retainPosition, [blocks, transcript.queue, transcript.asks, expanded, retainPosition]);
  useLayoutEffect(() => { setExpanded({}); followLatest(); }, [session?.id, followLatest]);
  // Your own message is always shown: sending follows the conversation again even after you scrolled up.
  useEffect(() => onFollowRequest(id => { if (id === session?.id) followLatest(); }), [session?.id, followLatest]);
  const onFileContextMenu = useCallback((e, path) => {
    if (!path) return;
    e.preventDefault();
    e.stopPropagation();
    setFileMenu({ path, dir: String(path).endsWith('/'), anchor: pointAnchor(e.clientX, e.clientY) });
  }, []);
  const disclosure = useMemo(() => ({ expanded, setExpanded, keyOf, pauseFollowing, onOpenFile, onFileContextMenu, sessionId: session?.id }), [expanded, keyOf, pauseFollowing, onOpenFile, onFileContextMenu, session?.id]);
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
  const renderItem = useCallback(block => {
    switch (block.kind) {
      case 'user': return <UserMessage block={block} sessionId={session?.id} editable={!readOnly && !!session && !transcript.running && !block.steer && !block.text.startsWith('/')} />;
      case 'cron_fire': return <CronFireRow block={block} />;
      case 'update_restart': return <UpdateRestartRow block={block} />;
      case 'shell': return <ShellBlock block={block} />;
      case 'text': return <Markdown text={block.text} streaming={block.streaming} sessionId={session?.id} documentPath="" />;
      case 'changes': return !readOnly && <TurnChanges changes={block.changes} sessionId={session.id} turnKey={block.key} />;
      case 'compaction': return <CompactionMarker {...block} key={block.key} blockKey={block.key} />;
      case 'thinking': return <Thinking {...block} key={keyOf(block.key)} blockKey={keyOf(block.key)} />;
      case 'tools':
      case 'work': return <WorkGroup items={block.kind === 'tools' ? [block] : block.items} tools={tools} live={live} behind={behind.has(block.key)} />;
      case 'todos': return <TodoCard call={block.call} live={working && block.key === currentList?.key} />;
      case 'ask': return tools[block.call.id] && tools[block.call.id].status !== 'running' ? <AskBlock call={block.call} tool={tools[block.call.id]} /> : null;
      case 'session_spawn':
      case 'session_send': return <ActivityRow session={session} block={block} tool={tools[block.call.id]} />;
      case 'news': {
        if (block.news.kind === 'session_message') return <ActivityRow session={session} block={block} />;
        const Row = block.news.kind === 'session_event' ? SessionEventRow : NewsRow;
        return <Row blockKey={block.key} news={block.news} />;
      }
      case 'error': return <ErrorBlock block={block} />;
      case 'notice': return <div className="block-notice" title={block.text}><FadeText>{block.text}</FadeText></div>;
      default: return null;
    }
  }, [session, readOnly, transcript.running, keyOf, tools, live, behind, working, currentList]);
  return (
    <DisclosureContext.Provider value={disclosure}>
    <div className="transcript-shell">
    <div className="transcript" ref={scroller} onScroll={e => { if (e.target === scroller.current) retainPosition(true); }}
      onPointerDownCapture={holdInPlace}
      onClickCapture={holdInPlace}
      onKeyDownCapture={e => { if (e.key === 'Enter' || e.key === ' ') holdInPlace(e); }}
      onWheelCapture={e => {
        if (e.target.closest('.tool-output, .tool-command, .diff')) { pauseFollowing(); return; }
        if (e.deltaY < 0) pauseFollowing();
        else if (e.deltaY > 0 && e.currentTarget.scrollTop + e.currentTarget.clientHeight >= e.currentTarget.scrollHeight - 1) followLatest();
      }}>
      <div className="transcript-inner">
        {transcript.error && <div className="block-error"><Icon name="alert" size={15} /> {transcript.error}</div>}
        <VirtualHistory ref={findRow} items={blocks} prefix={timeline.prefix} keyOf={keyOf} scroller={scroller}
          onRowResize={retainPosition} renderItem={renderItem} />
        {!readOnly && transcript.asks.length > 0 && <AskCard key={transcript.asks[0].id} sessionId={session?.id} ask={transcript.asks[0]} waiting={transcript.asks.length} />}
        <Pending queue={transcript.queue} />
        {working && !loading && !transcript.asks.length && <WorkingRow session={session} transcript={transcript} sending={sending} readOnly={readOnly} step={stepUnderWay(blocks, tools, live)} />}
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
