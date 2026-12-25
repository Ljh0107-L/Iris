// Interface state: one immutable snapshot, updated from irisd's events.
import { useCallback, useRef, useSyncExternalStore } from 'react';
import { applyAppearance, chosenAppearance, readAppearance } from './appearance.js';
import { applyBatch, emptyTranscript, fromSnapshot } from './conversation/live.js';
import { relativeSessionPath } from './files/file-paths.js';
import { buildTreeIndex, sameSessions } from './sessions/session-tree.js';
import { CLOSED, paneOwner, prunePanes, switchPanes } from './panes.js';

const listeners = new Set();
let state = {
  appearance: readAppearance(),
  ready: false,
  connection: { connected: true, message: '' },
  daemon: null,                 // what irisd said hello with
  userHome: '',
  sessions: [],
  activeId: null,
  view: 'new',                  // 'new' | 'session' | 'map'
  mapScope: 'all',              // 'current' | 'all'
  mapFocusCurrent: false,
  panes: {},                    // conversation id ('' for the views without one) -> the panels it had open (panes.js)
  renaming: null,               // id of the conversation whose Rename sheet is open
  transcripts: {},              // session id -> transcript
  sending: {},                  // session id -> true while a message is on its way
  providers: { providers: [], default: null },
  configError: '',               // why config.toml could not be read
  draft: { cwd: null, provider: null, model: null, thinking: '', speed: '' },
  drafts: {},                   // session id (or 'new') -> unsent text
  notices: [],
  sidebar: true,
  rightPanel: false,
  sidebarAuto: false,
  sidebarPeek: false,
  settingsOpen: false,
  settingsTab: 'providers',
  ...CLOSED,
  /** Agent-created cron schedules, keyed by session id. */
  crons: {},
  confirm: null,
  files: {},                    // session id -> { tabs, active, changes, reveal }
  attachments: {},              // draft key -> pictures and files waiting to be sent
  findRequest: null,
  /** The updater's status pushed from the main process: state/version/progress. */
  update: null,
};

export const set = patch => { state = { ...state, ...(typeof patch === 'function' ? patch(state) : patch) }; for (const listener of listeners) listener(); };
export const getState = () => state;
const subscribe = callback => { listeners.add(callback); return () => listeners.delete(callback); };

function shallowEqual(a, b) {
  if (Object.is(a, b)) return true;
  if (!a || !b || typeof a !== 'object' || typeof b !== 'object' || Array.isArray(a) !== Array.isArray(b)) return false;
  const keys = Object.keys(a);
  return keys.length === Object.keys(b).length && keys.every(key => Object.hasOwn(b, key) && Object.is(a[key], b[key]));
}
// Selectors may derive fresh arrays or objects; the previous value is returned when shallow-equal.
function useSelection(listen, selector) {
  const cache = useRef();
  const get = () => {
    const next = selector(state);
    if (!shallowEqual(cache.current, next)) cache.current = next;
    return cache.current;
  };
  return useSyncExternalStore(listen, get);
}
export function useStore(selector) {
  return useSelection(subscribe, selector);
}

function useKeySubscription(registry, key) {
  return useCallback(callback => {
    if (!key) return () => {};
    let subs = registry.get(key);
    if (!subs) { subs = new Set(); registry.set(key, subs); }
    subs.add(callback);
    return () => { subs.delete(callback); if (!subs.size) registry.delete(key); };
  }, [registry, key]);
}

// Electron prefixes rejected calls with where they failed; people should read only the reason.
export const api = (method, params) => Promise.resolve(window.iris.invoke(method, params)).catch(error => {
  throw new Error(String(error?.message ?? error).replace(/^Error invoking remote method '[^']+': (?:[A-Za-z]*Error: )?/, ''));
});

export function setAppearance(value, { persist = true } = {}) {
  const appearance = applyAppearance(value, { persist });
  set({ appearance });
  api('shell.appearance', { theme: chosenAppearance() ? appearance : 'system' }).catch(() => {});
}

// ---------------------------------------------------------------- notices
export function notify(message, level = 'info', action = null) {
  (window.__irisNoticeLog ??= []).push(`${level}: ${message}`);
  if (state.notices.some(n => n.message === message)) return;
  const notice = { id: Math.random().toString(36).slice(2), message, level, action };
  set(s => ({ notices: [...s.notices, notice].slice(-3) }));
  setTimeout(() => dismissNotice(notice.id), action ? 10000 : 6000);
}
export const dismissNotice = id => set(s => ({ notices: s.notices.filter(n => n.id !== id) }));
const report = error => notify(error.message, 'error');

export const askConfirm = confirm => set({ confirm });
export const closeConfirm = () => set({ confirm: null });

// ---------------------------------------------------------------- following
const followRequests = new Set();
export function onFollowRequest(listener) { followRequests.add(listener); return () => followRequests.delete(listener); }
export function requestFollow(id) { for (const listener of followRequests) listener(id); }

// ---------------------------------------------------------------- transcripts
const MAX_CACHED_TRANSCRIPTS = 6;
const transcriptListeners = new Map(); // session id -> Set<listener>
const subscribed = new Set();          // session ids currently watched at irisd
const recentTranscripts = new Set();   // LRU order of cached session ids

const transcriptOf = id => state.transcripts[id] ?? emptyTranscript();
const notifyTranscript = id => {
  const subs = transcriptListeners.get(id);
  if (subs) for (const listener of subs) listener();
};
function trimCache(keepId) {
  if (recentTranscripts.size <= MAX_CACHED_TRANSCRIPTS) return;
  const inactive = [...recentTranscripts].filter(id => id !== keepId);
  if (inactive.length <= MAX_CACHED_TRANSCRIPTS) return;
  const transcripts = { ...state.transcripts };
  for (const id of inactive.slice(0, -MAX_CACHED_TRANSCRIPTS)) {
    recentTranscripts.delete(id);
    delete transcripts[id];
  }
  state = { ...state, transcripts };
}
function setTranscripts(updates) {
  const ids = Object.keys(updates);
  if (!ids.length) return;
  state = { ...state, transcripts: { ...state.transcripts, ...updates } };
  for (const id of ids) notifyTranscript(id);
}
function setTranscript(id, transcript) {
  recentTranscripts.delete(id);
  recentTranscripts.add(id);
  setTranscripts({ [id]: transcript });
  // A cold open can finish after navigation, when it is already inactive.
  trimCache(paneOwner(state));
}

// Only overwrites and repeated edits need the rewind copy. Fetch it outside
// the event stream: ordinary deltas and tool calls never wait for disk reads.
const requestedOriginals = new WeakSet();
export async function loadChangeOriginals(id, entries) {
  const requests = new Map();
  let anchor;
  for (const { id: entryId, entry } of entries) {
    if (entry.role === 'assistant') anchor = entryId;
    if (entry.role !== 'tool_result' || entry.is_error || requestedOriginals.has(entry) || !anchor) continue;
    if (!(entry.name === 'write_file' && entry.output.startsWith('Overwrote ')) &&
        !(entry.name === 'edit_file' && /\(\d+ replacements\)\./.test(entry.output))) continue;
    requestedOriginals.add(entry);
    requests.set(entry, `${anchor}:${entry.call_id}`);
  }
  if (!requests.size) return;
  const calls = [...requests.values()].slice(-16);
  const originals = await api('session.changeOriginals', { id, calls }).catch(() => null);
  const current = state.transcripts[id];
  if (!current || !originals || !Object.keys(originals).length) return;
  // A late response must not modify a different snapshot after a rewind.
  const next = current.entries.map(row => {
    const original = originals[requests.get(row.entry)];
    if (typeof original !== 'string') return row;
    const entry = { ...row.entry, original };
    requestedOriginals.add(entry);
    return { ...row, entry };
  });
  setTranscripts({ [id]: { ...current, entries: next } });
}

/** Subscribes only to one session's transcript so streaming never wakes unrelated components. */
export function useTranscript(id, selector = t => t) {
  const listen = useKeySubscription(transcriptListeners, id);
  return useSelection(listen, s => selector(id ? s.transcripts[id] : undefined));
}

function closeSession(id) {
  subscribed.delete(id);
  pendingEvents.delete(id);
  opening.delete(id);
  api('session.close', { id }).catch(() => {});
}

// Events come many to a frame; they are applied together, once per frame.
const pendingEvents = new Map(); // session id -> [message]
const opening = new Map();       // session id -> [message] received while its snapshot is on the way
let frameTimer = null;

export function flushEvents() {
  clearTimeout(frameTimer);
  frameTimer = null;
  const updates = {};
  for (const [id, messages] of pendingEvents) {
    pendingEvents.delete(id);
    const current = state.transcripts[id];
    if (!current?.loaded || !subscribed.has(id)) continue;
    const next = applyBatch(current, messages);
    if (!next) { void loadSession(id, { forceFull: true }); continue; }
    if (next !== current) updates[id] = next;
  }
  setTranscripts(updates);
}

function queueEvent(message) {
  const id = message.session;
  if (opening.has(id)) { opening.get(id).push(message); return; }
  if (!subscribed.has(id)) return;
  if (!pendingEvents.has(id)) pendingEvents.set(id, []);
  pendingEvents.get(id).push(message);
  if (frameTimer !== null) return;
  const timer = setTimeout(flushEvents, 100); // a hidden window gets no frames
  frameTimer = timer;
  globalThis.requestAnimationFrame?.(() => { if (frameTimer === timer) flushEvents(); });
}

/** Reads a conversation's whole state (or confirms an unchanged cached seq); its events continue from there. */
export async function loadSession(id, { forceFull = false } = {}) {
  if (opening.has(id)) return;
  // The reply and the events travel separately: events that arrive first wait.
  // This queue also identifies the request: a close or reconnect invalidates its reply.
  const waiting = pendingEvents.get(id) ?? [];
  opening.set(id, waiting);
  pendingEvents.delete(id);
  const existing = state.transcripts[id];
  const sinceSeq = !forceFull && existing?.loaded && !existing.error && existing.seq > 0 ? existing.seq : null;
  let snapshot;
  try {
    snapshot = await api('session.open', sinceSeq ? { id, since_seq: sinceSeq } : { id });
  } catch (error) {
    if (opening.get(id) !== waiting) return;
    opening.delete(id);
    setTranscript(id, { ...transcriptOf(id), loaded: true, error: error.message });
    return;
  }
  if (opening.get(id) !== waiting) return;
  if (paneOwner(state) !== id) {
    // User already switched away while `session.open` was in flight: close immediately.
    closeSession(id);
    if (!snapshot.unchanged && snapshot.live) setTranscript(id, fromSnapshot(snapshot));
    return;
  }
  opening.delete(id);
  subscribed.add(id);
  const transcript = snapshot.unchanged && existing?.loaded
    ? { ...existing, seq: snapshot.seq ?? existing.seq, error: null }
    : fromSnapshot(snapshot);
  setTranscript(id, transcript);
  for (const message of waiting) if (message.seq > transcript.seq) queueEvent(message);
}

// ---------------------------------------------------------------- navigation
function go(entry) {
  const keepId = paneOwner(entry);
  for (const id of subscribed) if (id !== keepId) closeSession(id);
  trimCache(keepId);
  set(s => ({ ...switchPanes(s, entry), ...entry, settingsOpen: false, sidebarPeek: false }));
}
function enterSession(id, created) {
  const sessions = created ? [created, ...state.sessions.filter(s => s.id !== id)] : state.sessions;
  go({ view: 'session', activeId: id, sessions });
  const cached = state.transcripts[id];
  if (!subscribed.has(id) || !cached?.loaded || cached.error) return loadSession(id);
}
export function openSession(id) { void enterSession(id); }
export function newSession() { go({ view: 'new', activeId: null }); }
function leaveSession(fallback = null) {
  if (state.view === 'map') set({ activeId: fallback });
  else if (fallback) openSession(fallback);
  else newSession();
}
export function toggleMap({ focusCurrent = false } = {}) {
  if (state.view === 'map') {
    if (state.activeId && state.sessions.some(s => s.id === state.activeId)) openSession(state.activeId);
    else newSession();
  } else {
    // The shortcut centres the conversation's tree. The sidebar opens the overview.
    go({ view: 'map', mapFocusCurrent: focusCurrent });
  }
}
export const setMapScope = mapScope => set({ mapScope, mapFocusCurrent: false });

export const openRenameSheet = id => set({ renaming: id });
export const closeRenameSheet = () => set({ renaming: null });

export const sidebarShown = s => s.sidebarAuto ? s.sidebarPeek : s.sidebar;
export const toggleSidebar = () => set(s => s.sidebarAuto ? { sidebarPeek: !s.sidebarPeek } : { sidebar: !s.sidebar });
export const setSidebarAuto = narrow => { if (narrow !== state.sidebarAuto) set({ sidebarAuto: narrow, sidebarPeek: false }); };
export const openSettings = (open = true, tab) => set({ settingsOpen: open, ...(tab ? { settingsTab: tab } : {}) });

// ---------------------------------------------------------------- drafts
const DRAFTS_KEY = 'iris.drafts.v2';
try { state.drafts = JSON.parse(localStorage.getItem(DRAFTS_KEY)) ?? {}; } catch { /* start empty */ }
const draftListeners = new Map(); // draftKey -> Set<listener>
let draftTimer = null;
export function setDraftText(key, text) {
  if ((state.drafts[key] ?? '') === text) return;
  const drafts = { ...state.drafts };
  if (text) drafts[key] = text; else delete drafts[key];
  state = { ...state, drafts };
  const subs = draftListeners.get(key);
  if (subs) for (const listener of subs) listener();
  clearTimeout(draftTimer);
  draftTimer = setTimeout(saveDrafts, 300);
}
/** Subscribes only to one draft key so typing never notifies the whole app store. */
export function useDraftText(key) {
  const subscribeKey = useKeySubscription(draftListeners, key);
  const get = useCallback(() => (key ? state.drafts[key] ?? '' : ''), [key]);
  return useSyncExternalStore(subscribeKey, get);
}
function saveDrafts() { try { localStorage.setItem(DRAFTS_KEY, JSON.stringify(state.drafts)); } catch { /* full */ } }
globalThis.addEventListener?.('beforeunload', saveDrafts);

export const setDraft = patch => set(s => ({ draft: { ...s.draft, ...patch } }));

// ---------------------------------------------------------------- talking
async function whileSending(id, deliver) {
  set(s => ({ sending: { ...s.sending, [id]: true } }));
  try { return await deliver(); }
  finally { set(s => { const { [id]: _, ...rest } = s.sending; return { sending: rest }; }); }
}

/** Attached files go as a list of paths after the message; pictures go as pictures. */
export function composed(text, attachments = []) {
  const images = attachments.filter(a => a.kind === 'image').map(({ media_type, data }) => ({ media_type, data }));
  const files = attachments.filter(a => a.kind === 'file').map(a => a.path);
  const body = files.length ? `${text}${text ? '\n\n' : ''}Attached files:\n${files.map(path => `- ${path}`).join('\n')}` : text;
  return { text: body, images };
}

export const replyAsk = (id, ask, reply) => api('session.reply', { id, ask, reply });

// The one command of the message box; any other text goes to the agent as it was typed.
const isCompact = (text, attachments = []) => text === '/compact' && !attachments.length;

/** Enter steers a running turn; Tab waits for the turn to end. */
export async function sendMessage(id, text, { queue = false, attachments = [] } = {}) {
  requestFollow(id);
  if (isCompact(text, attachments)) return whileSending(id, () => api('session.compact', { id }));
  const send = () => api('session.send', { id, ...composed(text, attachments), mode: queue ? 'queue' : 'send' });
  return state.transcripts[id]?.running ? send() : whileSending(id, send);
}

export async function startSession(text, options) {
  if (isCompact(text, options?.attachments)) throw new Error('There is nothing to compact yet.');
  const { cwd, provider, model, thinking, speed } = state.draft;
  const { warnings = [], ...info } = await api('sessions.create', { cwd, ...(provider ? { provider } : {}), ...(model ? { model } : {}), thinking, ...(speed ? { speed } : {}) });
  if (cwd && state.draft.cwd === cwd) setDraft({ cwd: null });
  for (const warning of warnings) notify(warning, 'error');
  await enterSession(info.id, info);
  await sendMessage(info.id, text, options);
}

export const stopSession = id => api('session.stop', { id }).catch(report);

// ---------------------------------------------------------------- cron schedules
export async function loadCrons(id) {
  try {
    const data = await api('cron.list', { id });
    set(s => ({ crons: { ...s.crons, [id]: data } }));
    return data;
  } catch (error) { report(error); return []; }
}
export async function toggleCron(sessionId, cronId, enabled) {
  const job = await api('cron.toggle', { id: sessionId, cron_id: cronId, enabled });
  set(s => ({ crons: { ...s.crons, [sessionId]: (s.crons[sessionId] ?? []).map(j => j.id === cronId ? { ...j, ...job } : j) } }));
}
export async function deleteCron(sessionId, cronId) {
  await api('cron.delete', { id: sessionId, cron_id: cronId });
  set(s => ({ crons: { ...s.crons, [sessionId]: (s.crons[sessionId] ?? []).filter(j => j.id !== cronId) } }));
}
export async function runCronNow(sessionId, cronId) {
  await api('cron.run', { id: sessionId, cron_id: cronId });
  notify('Scheduled task triggered');
}

/** Takes back the newest message the model has not received, for editing. */
export async function takeBack(id) {
  const { text, images } = await api('session.takeBack', { id });
  if (text != null && images?.length) {
    setAttachments(id, list => [...list, ...images.map((image, i) => ({ key: `back-${Date.now()}-${i}`, kind: 'image', name: 'image', ...image, preview: `data:${image.media_type};base64,${image.data}` }))]);
  }
  return text;
}

// ---------------------------------------------------------------- commands
let lastCommand = { name: null, at: 0 };
export function runCommand(name, { menu = false } = {}) {
  // One key press can arrive from the menu and from the page.
  const now = Date.now();
  if (lastCommand.name === name && now - lastCommand.at < 50) return;
  lastCommand = { name, at: now };
  if (name === 'new') newSession();
  else if (name === 'sidebar') toggleSidebar();
  else if (name === 'settings') openSettings(menu ? true : !state.settingsOpen);
  else if (name === 'find' && state.view === 'session' && state.activeId) set({ findRequest: { id: state.activeId } });
}

// ---------------------------------------------------------------- start-up
export async function loadProviders() {
  try { set({ providers: await api('settings.get'), configError: '' }); }
  catch (error) { set({ configError: error.message }); }
}
// config.toml may be edited by hand while the app is open.
globalThis.window?.addEventListener('focus', () => { if (state.ready) void loadProviders(); });

function updateSessions(next, metadata) {
  const sessions = sameSessions(state.sessions, next);
  // With many conversations at work the list arrives often and mostly unchanged: nothing is drawn again for it.
  if (sessions === state.sessions && !metadata) return;
  if (state.activeId && !sessions.some(s => s.id === state.activeId)) leaveSession();
  set({ ...metadata, sessions, panes: prunePanes(state.panes, sessions), files: prunePanes(state.files, sessions) });
}

async function readEverything() {
  const daemon = await api('hello', { protocol: 1 });
  const sessions = await api('sessions.list');
  updateSessions(sessions, { daemon, userHome: daemon.user_home, connection: { connected: true, message: '' } });
  await loadProviders();
}

export async function bootstrap() {
  const shell = await api('shell.info');
  showFullscreen(shell.fullscreen);
  await readEverything();
  // After an update swap, the new daemon resumes the sessions that were running.
  try {
    const resume = await api('update.resumeStatus', {});
    if (resume?.sessions?.length) {
      const count = resume.sessions.length;
      notify(
        `Iris ${resume.version || 'updated'} restarted and resumed ${count} ${count === 1 ? 'session' : 'sessions'}.`,
        'info',
        { label: 'Open', run: () => openSession(resume.sessions[0]) },
      );
    }
  } catch { /* no resume marker */ }
  set({ ready: true });
}

function showFullscreen(on) { if (on) document.documentElement.dataset.fullscreen = 'true'; else delete document.documentElement.dataset.fullscreen; }

/** The connection came back: refresh metadata and re-open the active conversation. */
async function reconnected() {
  try {
    subscribed.clear();
    opening.clear();
    pendingEvents.clear();
    const reset = {};
    for (const [id, t] of Object.entries(state.transcripts)) {
      if (t.seq > 0) reset[id] = { ...t, seq: 0 };
    }
    setTranscripts(reset);
    await readEverything();
    const id = paneOwner(state);
    if (id && !subscribed.has(id)) await loadSession(id, { forceFull: true });
  } catch (error) { report(error); }
}

function receive({ channel, payload }) {
  if (channel === 'daemon-batch') {
    for (const message of payload) queueEvent(message);
    return;
  }
  if (channel === 'daemon') {
    if (payload.event === 'session') queueEvent(payload);
    else if (payload.event === 'sessions') updateSessions(payload.data);
    else if (payload.event === 'crons') {
      set(s => ({ crons: { ...s.crons, [payload.session]: payload.data } }));
    } else if (payload.event === 'settings') set({ providers: payload.data });
  } else if (channel === 'connection') {
    if (payload.connected) void reconnected();
    else set({ connection: { connected: false, message: payload.message ?? '' } });
  } else if (channel === 'menu') runCommand(payload.command, { menu: true });
  else if (channel === 'fullscreen') showFullscreen(payload);
  else if (channel === 'open-session') openSession(payload.id);
  else if (channel === 'update') set({ update: payload });
  else if (channel === 'update-ready') notify(`Iris ${payload.version} is ready to install.`, 'info', {
    label: 'Restart to Update', run: () => api('shell.installUpdate').catch(report),
  });
}
globalThis.window?.iris?.subscribe(receive);

// ---------------------------------------------------------------- conversations
export const renameSession = (id, title) => api('session.rename', { id, title });
/** Archives a conversation with the sessions under it, or brings them back. */
export async function archiveSession(id, archived) {
  const gone = archived ? new Set(buildTreeIndex(state.sessions).subtreeIds(id)) : null;
  await api('session.archive', { id, archived });
  // An archived conversation leaves the screen with its row.
  if (gone?.has(state.activeId)) leaveSession();
}
/** The Archive button. Archiving stops a conversation, so one that is still working is asked about first. */
export function requestArchive(id) {
  const index = buildTreeIndex(state.sessions.filter(s => !s.archived));
  const session = index.byId.get(id);
  if (!session) return;
  const stats = index.subtreeStats(id);
  const run = () => archiveSession(id, true).catch(report);
  if (!stats.running && !stats.waiting) { run(); return; }
  const name = session.title || 'New conversation';
  askConfirm({
    title: 'Archive and stop?',
    message: stats.count > 1 ? `"${name}" or a session under it is still working. Archiving stops them.` : `"${name}" is still working. Archiving stops it.`,
    action: 'Archive',
    tone: 'neutral',
    run,
  });
}
/** Remove, which asks first: the conversation goes with every session under it. */
export function requestRemove(id) {
  const index = buildTreeIndex(state.sessions);
  const session = index.byId.get(id);
  if (!session) return;
  const under = index.subtreeIds(id).length - 1;
  const name = session.title || 'New conversation';
  askConfirm({
    title: 'Remove conversation?',
    message: under > 0 ? `"${name}" and the ${under === 1 ? 'session' : `${under} sessions`} under it will be removed.` : name,
    action: 'Remove',
    run: () => deleteSession(id).catch(report),
  });
}
export async function deleteSession(id) {
  const index = buildTreeIndex(state.sessions);
  const removed = new Set(index.subtreeIds(id));
  removed.add(id);
  const fallbackParent = index.byId.get(id)?.parent_id ?? null;
  await api('session.delete', { id });
  const transcripts = { ...state.transcripts };
  for (const rid of removed) {
    if (subscribed.has(rid) || opening.has(rid)) closeSession(rid);
    recentTranscripts.delete(rid);
    delete transcripts[rid];
  }
  state = { ...state, transcripts };
  for (const rid of removed) notifyTranscript(rid);
  if (removed.has(state.activeId)) leaveSession(removed.has(fallbackParent) ? null : fallbackParent);
}
export async function forkSession(id, before = null) {
  const info = await api('session.fork', { id, ...(before ? { before } : {}) });
  void enterSession(info.id, info);
  return info;
}
/** Replaces an earlier message of yours: the conversation goes on from there. */
export async function editMessage(id, block, text) {
  requestFollow(id);
  const attached = block.files?.length ? `\n\nAttached files:\n${block.files.map(path => `- ${path}`).join('\n')}` : '';
  await whileSending(id, () => api('session.edit', { id, entry: block.entryId, text: text + attached }));
}

/** Goes back to before one of your messages. Its text returns to the box. */
export async function rewindTo(id, block, { conversation, files }) {
  const result = await api('session.rewind', { id, entry: block.entryId, conversation, files });
  if (conversation && !state.drafts[id]) setDraftText(id, block.text);
  const restored = result.files.length;
  if (files) notify(`Restored ${restored} ${restored === 1 ? 'file' : 'files'}`);
}

// ---------------------------------------------------------------- panels and files
const filesOf = id => state.files[id] ?? { tabs: [], active: null };
export const setFiles = (id, patch) => set(s => ({ files: { ...s.files, [id]: { ...filesOf(id), ...patch } } }));

/** Shows a file of a conversation in the file pane. `line` marks a line. */
export function openFile(id, path, line = null) {
  if (!id || !path) return;
  const cwd = state.sessions.find(s => s.id === id)?.cwd;
  const shown = relativeSessionPath(cwd, path) || path;
  const files = filesOf(id);
  setFiles(id, {
    tabs: files.tabs.includes(shown) ? files.tabs : [...files.tabs, shown].slice(-8),
    active: shown,
    reveal: line ? { path: shown, line, at: Date.now() } : null,
  });
  setFilePaneOpen(true);
}
export function closeFile(id, path) {
  const files = filesOf(id);
  const tabs = files.tabs.filter(t => t !== path);
  setFiles(id, { tabs, active: files.active === path ? tabs.at(-1) ?? null : files.active });
}
export const setFilePaneOpen = open => set({
  filePaneOpen: open,
  ...(open ? { activityKey: null } : { filePaneMax: false }),
});
export const setDetailsOpen = rightPanel => set({ rightPanel, activityKey: null, filePaneOpen: false, filePaneMax: false });
export const showActivity = activityKey => set({ activityKey, filePaneOpen: false, filePaneMax: false });
/** Pin a turn, not its current hunks: a streamed preview can still change or fail. */
export function openChanges(id, turnKey) {
  setFiles(id, { changes: turnKey, active: null });
  setFilePaneOpen(true);
}

/** Saves a copy of a conversation's file where the person chooses. */
export async function downloadFile(id, path) {
  const name = path.split('/').filter(Boolean).pop() ?? path;
  try {
    const file = await api('files.bytes', { id, path });
    const saved = await api('shell.saveFile', { name: file.name ?? name, data: file.data });
    if (saved) {
      notify(`Downloaded ${saved.split('/').pop()}`, 'info', { label: 'Show in Finder', run: () => api('shell.showInFolder', { path: saved }) });
    }
    return saved;
  } catch (error) {
    notify(`Couldn't download ${name}: ${error.message}`, 'error');
    return null;
  }
}


// Attachments wait with their draft while the app runs (pictures are too large to keep across restarts).
export const setAttachments = (key, update) => set(s => {
  const next = typeof update === 'function' ? update(s.attachments[key] ?? []) : update;
  return { attachments: { ...s.attachments, [key]: next } };
});
