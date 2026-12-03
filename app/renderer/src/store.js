// Interface state: one immutable snapshot, updated from irisd's events.
import { useCallback, useRef, useSyncExternalStore } from 'react';
import { applyAppearance, chosenAppearance, readAppearance } from './appearance.js';
import { applyEvent, emptyTranscript, fromSnapshot } from './live.js';
import { relativeSessionPath } from './file-paths.js';
import { buildTreeIndex } from './session-tree.js';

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
  mapFocus: null,               // { rootId, nonce } to centre a tree on demand
  sessionSheet: null,           // { kind: 'spawn', parentId, fork } | { kind: 'edit', id } | null
  transcripts: {},              // session id -> transcript
  sending: {},                  // session id -> true while a message is on its way
  providers: { providers: [], default: null },
  configError: '',               // why config.toml could not be read
  ssh: { hosts: [], available: [] }, // SSH hosts added, and names in the SSH configuration
  draft: { cwd: null, host: null, provider: null, model: null, thinking: '', speed: '' },
  drafts: {},                   // session id (or 'new') -> unsent text
  notices: [],
  sidebar: true,
  sidebarAuto: false,
  sidebarPeek: false,
  settingsOpen: false,
  settingsTab: 'providers',
  rightPanel: false,
  /** Agent-created cron schedules, keyed by session id. */
  crons: {},
  filePaneOpen: false,
  terminalOpen: false,
  terminalHeight: 280,
  confirm: null,
  files: {},                    // session id -> { tabs, active, changes, reveal }
  filePaneMax: false,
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
  return keys.length === Object.keys(b).length && keys.every(key => Object.is(a[key], b[key]));
}
// Selectors may derive fresh arrays or objects; the previous value is returned when shallow-equal.
export function useStore(selector) {
  const cache = useRef({ has: false, value: undefined });
  const get = () => {
    const next = selector(state);
    if (cache.current.has && shallowEqual(cache.current.value, next)) return cache.current.value;
    cache.current = { has: true, value: next };
    return next;
  };
  return useSyncExternalStore(subscribe, get);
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
const transcriptOf = id => state.transcripts[id] ?? emptyTranscript();
const setTranscript = (id, transcript) => set(s => ({ transcripts: { ...s.transcripts, [id]: transcript } }));

// Events come many to a frame; they are applied together, once per frame.
const pendingEvents = new Map(); // session id -> [message]
const opening = new Map();       // session id -> [message] received while its snapshot is on the way
const resyncing = new Set();
let frameQueued = false;
const lastActivity = new Map();
export const lastActivityAt = id => lastActivity.get(id) ?? null;

export function flushEvents() {
  frameQueued = false;
  for (const [id, messages] of [...pendingEvents]) {
    pendingEvents.delete(id);
    if (!state.transcripts[id]?.loaded) continue;
    let next = transcriptOf(id);
    for (const message of messages) {
      if (message.seq <= next.seq) continue;
      if (message.seq !== next.seq + 1) { void loadSession(id); break; } // something was missed: read it all again
      next = { ...applyEvent(next, message.data), seq: message.seq };
    }
    setTranscript(id, next);
  }
}

function queueEvent(message) {
  const id = message.session;
  lastActivity.set(id, Date.now());
  if (opening.has(id)) { opening.get(id).push(message); return; }
  if (!pendingEvents.has(id)) pendingEvents.set(id, []);
  pendingEvents.get(id).push(message);
  if (frameQueued) return;
  frameQueued = true;
  const run = () => { if (frameQueued) flushEvents(); };
  globalThis.requestAnimationFrame?.(run);
  setTimeout(run, 100); // a hidden window gets no frames
}

/** Reads a conversation's whole state; its events continue from there. */
export async function loadSession(id) {
  if (resyncing.has(id)) return;
  resyncing.add(id);
  // The reply and the events travel separately: events that arrive first wait.
  opening.set(id, [...(pendingEvents.get(id) ?? [])]);
  pendingEvents.delete(id);
  try {
    const snapshot = await api('session.open', { id });
    const waiting = opening.get(id) ?? [];
    opening.delete(id);
    let transcript = fromSnapshot(snapshot);
    setTranscript(id, transcript);
    for (const message of waiting) if (message.seq > transcript.seq) queueEvent(message);
  } catch (error) {
    opening.delete(id);
    setTranscript(id, { ...transcriptOf(id), loaded: true, error: error.message });
  } finally {
    resyncing.delete(id);
  }
}

// ---------------------------------------------------------------- navigation
function go(entry) {
  set({ view: entry.view, activeId: entry.activeId, settingsOpen: false, sidebarPeek: false });
}
export function openSession(id) {
  go({ view: 'session', activeId: id });
  if (!state.transcripts[id]?.loaded || state.transcripts[id]?.error) void loadSession(id);
}
export function newSession() { go({ view: 'new', activeId: null }); }
export function openMap({ scope, focusId } = {}) {
  const nextScope = scope ?? state.mapScope;
  const focus = focusId ? { rootId: focusId, nonce: Date.now() } : { rootId: null, nonce: Date.now() };
  set({ view: 'map', mapScope: nextScope, mapFocus: focus, settingsOpen: false, sidebarPeek: false });
}
export function toggleMap() {
  if (state.view === 'map') {
    if (state.activeId && state.sessions.some(s => s.id === state.activeId)) openSession(state.activeId);
    else newSession();
  } else {
    openMap();
  }
}
export const setMapScope = mapScope => set({ mapScope, mapFocus: { rootId: null, nonce: Date.now() } });
export const openSpawnSheet = (parentId, fork = false) => set({ sessionSheet: { kind: 'spawn', parentId, fork } });
export const openEditSheet = id => set({ sessionSheet: { kind: 'edit', id } });
export const closeSessionSheet = () => set({ sessionSheet: null });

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
  const subscribeKey = useCallback(callback => {
    if (!key) return () => {};
    let subs = draftListeners.get(key);
    if (!subs) { subs = new Set(); draftListeners.set(key, subs); }
    subs.add(callback);
    return () => { subs.delete(callback); if (!subs.size) draftListeners.delete(key); };
  }, [key]);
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

export const goalAction = (id, action, text) => api('session.goal', { id, action, text }).catch(report);

/** `/goal`, which the app answers with irisd's own method. */
async function sessionCommand(id, text) {
  const found = /^\/goal(?:\s+([\s\S]*))?$/.exec(text);
  if (!found) return false;
  const [, rest = ''] = found;
  const argument = rest.trim();
  if (!argument) {
    const goal = state.transcripts[id]?.goal;
    notify(goal ? `Goal (${goal.status}): ${goal.text}${goal.note ? ` — ${goal.note}` : ''}` : 'No goal yet. Type /goal and what to reach.');
  } else if (['pause', 'resume', 'clear'].includes(argument)) await api('session.goal', { id, action: argument });
  else await api('session.goal', { id, action: 'set', text: argument });
  return true;
}

/** Files attached in a conversation on a host are copied there first. */
async function carried(id, attachments) {
  if (!state.sessions.find(s => s.id === id)?.host) return attachments;
  return Promise.all(attachments.map(async a => a.kind === 'file' ? { ...a, path: (await api('files.upload', { id, path: a.path })).path } : a));
}

// ---------------------------------------------------------------- SSH hosts
export async function loadHosts() {
  try { set({ ssh: await api('hosts.list') }); }
  catch (error) { report(error); }
}
export async function hostAction(method, params) {
  hostsChanged(await api(method, params));
  void loadHosts();
}
function hostsChanged(hosts) {
  const before = new Map(state.ssh.hosts.map(h => [h.name, h.status]));
  set(s => ({ ssh: { ...s.ssh, hosts } }));
  // A line that is back starts afresh there: read its open conversations again.
  for (const host of hosts) {
    if (host.status !== 'connected' || before.get(host.name) === 'connected') continue;
    for (const id of Object.keys(state.transcripts)) {
      if (id.startsWith(`${host.name}~`)) void loadSession(id);
    }
    globalThis.dispatchEvent?.(new CustomEvent('iris:host-connected', { detail: host.name }));
  }
}

/** Enter sends (steering a running turn); `queue` waits for the turn to end. `!` runs a command. */
export async function sendMessage(id, text, { queue = false, attachments = [] } = {}) {
  requestFollow(id);
  if (!attachments.length && await sessionCommand(id, text)) return;
  const shell = text.startsWith('!') && !attachments.length;
  const message = shell ? { text: text.slice(1).trim(), images: [] } : composed(text, await carried(id, attachments));
  const send = () => api('session.send', { id, ...message, shell, mode: queue ? 'queue' : 'send' });
  return state.transcripts[id]?.running ? send() : whileSending(id, send);
}

export async function startSession(text, options) {
  const { cwd, host, provider, model, thinking, speed } = state.draft;
  const { warnings = [], ...info } = await api('sessions.create', { cwd, ...(host ? { host } : {}), ...(provider ? { provider } : {}), ...(model ? { model } : {}), thinking, ...(speed ? { speed } : {}) });
  for (const warning of warnings) notify(warning, 'error');
  set(s => ({ sessions: [info, ...s.sessions.filter(x => x.id !== info.id)] }));
  await loadSession(info.id);
  openSession(info.id);
  await sendMessage(info.id, text, options);
}

export async function spawnSession(params) {
  const info = await api('sessions.spawn', params);
  set(s => ({ sessions: [info, ...s.sessions.filter(x => x.id !== info.id)] }));
  return info;
}

export async function updateSessionMeta(id, patch) {
  const info = await api('session.updateMeta', { id, ...patch });
  set(s => ({ sessions: s.sessions.map(x => x.id === id ? { ...x, ...info } : x) }));
  return info;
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

export const compactSession = id => api('session.compact', { id }).catch(report);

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

async function readEverything() {
  const daemon = await api('hello', { protocol: 1 });
  const sessions = await api('sessions.list');
  set({ daemon, userHome: daemon.user_home, sessions, connection: { connected: true, message: '' } });
  await loadProviders();
  await loadHosts();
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
  } catch { /* older daemon or no resume marker */ }
  set({ ready: true });
}

function showFullscreen(on) { if (on) document.documentElement.dataset.fullscreen = 'true'; else delete document.documentElement.dataset.fullscreen; }

/** The connection came back: every open conversation is read again. */
async function reconnected() {
  try {
    await readEverything();
    const open = Object.keys(state.transcripts);
    await Promise.all(open.map(id => loadSession(id)));
  } catch (error) { report(error); }
}

function receive({ channel, payload }) {
  if (channel === 'daemon') {
    if (payload.event === 'session') queueEvent(payload);
    else if (payload.event === 'sessions') {
      set({ sessions: payload.data });
      if (state.activeId && !payload.data.some(s => s.id === state.activeId)) {
        if (state.view === 'map') set({ activeId: null });
        else newSession();
      }
    } else if (payload.event === 'crons') {
      set(s => ({ crons: { ...s.crons, [payload.session]: payload.data } }));
    } else if (payload.event === 'update-resume' && payload.data?.host && payload.data?.sessions?.length) {
      const { host, version, sessions } = payload.data;
      const count = sessions.length;
      notify(
        `${host} updated to ${version || 'new version'} and resumed ${count} ${count === 1 ? 'session' : 'sessions'}.`,
        'info',
        { label: 'Open', run: () => openSession(sessions[0]) },
      );
    } else if (payload.event === 'settings') set({ providers: payload.data });
    else if (payload.event === 'hosts') hostsChanged(payload.data);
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
export async function archiveSession(id, archived) {
  await api('session.archive', { id, archived });
  // An archived conversation leaves the screen with its row.
  if (archived && state.activeId === id) newSession();
}
export async function deleteSession(id) {
  const index = buildTreeIndex(state.sessions);
  const removed = new Set(index.subtreeIds(id));
  removed.add(id);
  const fallbackParent = index.byId.get(id)?.parent_id ?? null;
  await api('session.delete', { id });
  set(s => {
    const transcripts = { ...s.transcripts };
    for (const rid of removed) delete transcripts[rid];
    return { transcripts };
  });
  if (state.activeId && removed.has(state.activeId)) {
    if (state.view === 'map') set({ activeId: fallbackParent && !removed.has(fallbackParent) ? fallbackParent : null });
    else if (fallbackParent && !removed.has(fallbackParent)) openSession(fallbackParent);
    else newSession();
  }
}
export async function forkSession(id, before = null) {
  const info = await api('session.fork', { id, ...(before ? { before } : {}) });
  set(s => ({ sessions: [info, ...s.sessions.filter(x => x.id !== info.id)] }));
  openSession(info.id);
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
const setFiles = (id, patch) => set(s => ({ files: { ...s.files, [id]: { ...(s.files[id] ?? { tabs: [], active: null }), ...patch } } }));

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
  set({ filePaneOpen: true });
}
export function closeFile(id, path) {
  const files = filesOf(id);
  const tabs = files.tabs.filter(t => t !== path);
  setFiles(id, { tabs, active: files.active === path ? tabs.at(-1) ?? null : files.active });
}
export const setFilePaneOpen = open => set({ filePaneOpen: open, ...(open ? {} : { filePaneMax: false }) });
/** What one turn changed, as diffs in the file pane. */
export function openChanges(id, changes) {
  setFiles(id, { changes, active: null });
  set({ filePaneOpen: true });
}

/** Saves a copy of a conversation's file where the person chooses. */
export async function downloadFile(id, path) {
  const name = path.split('/').filter(Boolean).pop() ?? path;
  try {
    const file = await api('files.bytes', { id, path });
    const saved = await api('shell.saveFile', { name: file.name ?? name, data: file.data });
    if (saved) notify(`Downloaded ${saved.split('/').pop()}`, 'info', { label: 'Show in Finder', run: () => api('shell.showInFolder', { path: saved }) });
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
