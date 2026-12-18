// Interface state: one immutable snapshot, updated from irisd's events.
import { useCallback, useRef, useSyncExternalStore } from 'react';
import { applyAppearance, chosenAppearance, readAppearance } from './appearance.js';
import { applyEvent, emptyTranscript, fromSnapshot } from './live.js';
import { relativeSessionPath } from './file-paths.js';
import { chosenModel, chosenOn } from './model-settings.js';
import { buildTreeIndex } from './session-tree.js';
import { isWebMode } from './web-bridge.js';
import { prunePanes, switchPanes } from './panes.js';

const listeners = new Set();
let state = {
  appearance: readAppearance(),
  ready: false,
  webMode: isWebMode(),
  webHost: '',
  webVisitor: null,             // { id, name } in Web Share browser mode
  shareOpen: false,
  shares: {},                   // host name -> ShareStatus
  presence: {},                 // host name (or '__local__' in Web mode) -> { active, host_label, online }
  connection: { connected: true, message: '' },
  daemon: null,                 // what irisd said hello with
  userHome: '',
  sessions: [],
  activeId: null,
  view: 'new',                  // 'new' | 'session' | 'map'
  mapScope: 'all',              // 'current' | 'all'
  mapFocus: null,               // { rootId, nonce } to centre a tree on demand
  panes: {},                    // conversation id ('' for the views without one) -> the panels it had open (panes.js)
  sideChatOpen: false,          // mutually exclusive with filePaneOpen and rightPanel
  sideChatTab: 'ask',           // 'ask' | 'team'
  sideQuote: null,              // { sessionId, sender, text }
  sideAsks: {},                 // `${sessionId}::${user}` -> [{ id, role, text, quote?, streaming?, error? }]
  teamHost: null,               // desktop non-session room selection: null ('__local__') or SSH host name
  teamMessages: {},             // hostKey ('__local__' or host name) -> [{ id, sender, text, at, session_id?, session_title? }]
  teamUnread: {},               // hostKey -> number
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
const MAX_CACHED_TRANSCRIPTS = 6;
const transcriptListeners = new Map(); // session id -> Set<listener>
const presenceListeners = new Set();
const subscribed = new Set();          // session ids currently watched at irisd
const recentTranscripts = [];          // LRU order of opened session ids

const transcriptOf = id => state.transcripts[id] ?? emptyTranscript();
const notifyTranscript = id => {
  const subs = transcriptListeners.get(id);
  if (subs) for (const listener of subs) listener();
};
function touchRecent(id) {
  const at = recentTranscripts.indexOf(id);
  if (at >= 0) recentTranscripts.splice(at, 1);
  recentTranscripts.push(id);
}
function setTranscripts(updates) {
  const ids = Object.keys(updates);
  if (!ids.length) return;
  state = { ...state, transcripts: { ...state.transcripts, ...updates } };
  for (const id of ids) notifyTranscript(id);
}
const setTranscript = (id, transcript) => setTranscripts({ [id]: transcript });

/** Subscribes only to one session's transcript so streaming never wakes unrelated components. */
export function useTranscript(id, selector = t => t) {
  const cache = useRef({ has: false, value: undefined });
  const subscribeKey = useCallback(callback => {
    if (!id) return () => {};
    let subs = transcriptListeners.get(id);
    if (!subs) { subs = new Set(); transcriptListeners.set(id, subs); }
    subs.add(callback);
    return () => { subs.delete(callback); if (!subs.size) transcriptListeners.delete(id); };
  }, [id]);
  const get = () => {
    const next = selector(id ? state.transcripts[id] : undefined);
    if (cache.current.has && shallowEqual(cache.current.value, next)) return cache.current.value;
    cache.current = { has: true, value: next };
    return next;
  };
  return useSyncExternalStore(subscribeKey, get);
}

function setPresenceHost(hostKey, data) {
  state = { ...state, presence: { ...state.presence, [hostKey]: data } };
  for (const listener of presenceListeners) listener();
}
const subscribePresence = callback => { presenceListeners.add(callback); return () => presenceListeners.delete(callback); };
/** Subscribes only to presence updates so typing/presence pings never scan the whole app store. */
export function usePresence(selector = p => p) {
  const cache = useRef({ has: false, value: undefined });
  const get = () => {
    const next = selector(state.presence);
    if (cache.current.has && shallowEqual(cache.current.value, next)) return cache.current.value;
    cache.current = { has: true, value: next };
    return next;
  };
  return useSyncExternalStore(subscribePresence, get);
}

function unsubscribeInactive(keepId = null) {
  for (const sid of [...subscribed]) {
    if (sid === keepId) continue;
    subscribed.delete(sid);
    pendingEvents.delete(sid);
    opening.delete(sid);
    api('session.close', { id: sid }).catch(() => {});
  }
  const stale = Object.keys(state.transcripts).filter(id => id !== keepId && !subscribed.has(id));
  if (stale.length > MAX_CACHED_TRANSCRIPTS) {
    const keep = new Set(recentTranscripts.slice(-MAX_CACHED_TRANSCRIPTS));
    const transcripts = { ...state.transcripts };
    for (const id of stale) if (!keep.has(id)) delete transcripts[id];
    state = { ...state, transcripts };
  }
}

// Events come many to a frame; they are applied together, once per frame.
const pendingEvents = new Map(); // session id -> [message]
const opening = new Map();       // session id -> [message] received while its snapshot is on the way
const resyncing = new Set();
let frameQueued = false;
const lastActivity = new Map();
export const lastActivityAt = id => lastActivity.get(id) ?? null;

export function flushEvents() {
  frameQueued = false;
  const updates = {};
  for (const [id, messages] of [...pendingEvents]) {
    pendingEvents.delete(id);
    if (!state.transcripts[id]?.loaded || !subscribed.has(id)) continue;
    let next = transcriptOf(id);
    for (const message of messages) {
      if (message.seq <= next.seq) continue;
      if (message.seq !== next.seq + 1) { void loadSession(id, { forceFull: true }); break; } // something was missed: read it all again
      next = { ...applyEvent(next, message.data), seq: message.seq };
    }
    updates[id] = next;
  }
  setTranscripts(updates);
}

function queueEvent(message) {
  const id = message.session;
  lastActivity.set(id, Date.now());
  if (opening.has(id)) { opening.get(id).push(message); return; }
  if (!subscribed.has(id)) return;
  if (!pendingEvents.has(id)) pendingEvents.set(id, []);
  pendingEvents.get(id).push(message);
  if (frameQueued) return;
  frameQueued = true;
  const run = () => { if (frameQueued) flushEvents(); };
  globalThis.requestAnimationFrame?.(run);
  setTimeout(run, 100); // a hidden window gets no frames
}

/** Reads a conversation's whole state (or confirms an unchanged cached seq); its events continue from there. */
export async function loadSession(id, { forceFull = false } = {}) {
  if (resyncing.has(id)) return;
  resyncing.add(id);
  // The reply and the events travel separately: events that arrive first wait.
  opening.set(id, [...(pendingEvents.get(id) ?? [])]);
  pendingEvents.delete(id);
  const existing = state.transcripts[id];
  const sinceSeq = !forceFull && existing?.loaded && !existing.error && existing.seq > 0 ? existing.seq : null;
  try {
    const snapshot = await api('session.open', sinceSeq ? { id, since_seq: sinceSeq } : { id });
    const waiting = opening.get(id) ?? [];
    opening.delete(id);
    const stillActive = state.view === 'session' && state.activeId === id;
    if (!stillActive) {
      // User already switched away while `session.open` was in flight: close immediately.
      subscribed.delete(id);
      api('session.close', { id }).catch(() => {});
      if (!snapshot.unchanged && snapshot.live) {
        touchRecent(id);
        setTranscript(id, fromSnapshot(snapshot));
      }
      return;
    }
    subscribed.add(id);
    touchRecent(id);
    let transcript = snapshot.unchanged && existing?.loaded
      ? { ...existing, seq: snapshot.seq ?? existing.seq, error: null }
      : fromSnapshot(snapshot);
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
  set(s => ({ ...switchPanes(s, entry), view: entry.view, activeId: entry.activeId, settingsOpen: false, sidebarPeek: false }));
}
export function openSession(id) {
  unsubscribeInactive(id);
  go({ view: 'session', activeId: id });
  if (!subscribed.has(id) || !state.transcripts[id]?.loaded || state.transcripts[id]?.error) void loadSession(id);
  if (state.sideChatOpen && state.sideChatTab === 'team') {
    const sess = state.sessions.find(s => s.id === id);
    const hostKey = teamHostKeyOf(state, sess);
    set(s => ({ teamUnread: { ...s.teamUnread, [hostKey]: 0 } }));
    void loadTeamChat(hostKey);
  }
}
export function newSession() { unsubscribeInactive(null); go({ view: 'new', activeId: null }); }
export function openMap({ scope, focusId } = {}) {
  unsubscribeInactive(null);
  const nextScope = scope ?? state.mapScope;
  const focus = focusId ? { rootId: focusId, nonce: Date.now() } : { rootId: null, nonce: Date.now() };
  set(s => ({ ...switchPanes(s, { view: 'map' }), view: 'map', mapScope: nextScope, mapFocus: focus, settingsOpen: false, sidebarPeek: false }));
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

export const currentUserName = (s = state) => (s.webMode ? (s.webVisitor?.name || 'Guest') : 'Owner');
export const sideAskKey = (sessionId, user = currentUserName()) => `${sessionId}::${user}`;

// ---------------------------------------------------------------- Side Chat (Per-Session Ask + Host-Wide Team)
export function teamHostKeyOf(s = state, session = null) {
  if (s.webMode) return '__local__';
  if (session) return session.host || '__local__';
  if (s.view === 'session' && s.activeId) {
    const active = s.sessions.find(x => x.id === s.activeId);
    if (active) return active.host || '__local__';
  }
  const connected = s.ssh.hosts.filter(h => h.status === 'connected');
  if (s.teamHost && (s.teamHost === '__local__' || connected.some(h => h.name === s.teamHost))) {
    return s.teamHost;
  }
  return connected[0]?.name ?? '__local__';
}

export function totalTeamUnread(s = state) {
  if (s.webMode) return s.teamUnread.__local__ ?? 0;
  return Object.values(s.teamUnread).reduce((sum, n) => sum + (n || 0), 0);
}

export function setTeamHost(hostKey) {
  const key = hostKey || '__local__';
  set(s => ({
    teamHost: key,
    teamUnread: { ...s.teamUnread, [key]: 0 },
  }));
  void loadTeamChat(key);
}

export function setSideChatOpen(open, tab) {
  const inSession = state.view === 'session' && Boolean(state.activeId);
  const nextTab = tab ?? (inSession ? state.sideChatTab : 'team');
  const hostKey = teamHostKeyOf(state);
  const viewingTeam = Boolean(open) && (!inSession || nextTab === 'team');
  set(s => ({
    sideChatOpen: Boolean(open),
    ...(open ? { filePaneOpen: false, filePaneMax: false, rightPanel: false, sideChatTab: nextTab } : {}),
    ...(viewingTeam ? { teamUnread: { ...s.teamUnread, [hostKey]: 0 } } : {}),
  }));
  if (viewingTeam) void loadTeamChat(hostKey);
}
export function setSideChatTab(tab) {
  const hostKey = teamHostKeyOf(state);
  set(s => ({
    sideChatTab: tab,
    ...(tab === 'team' ? { teamUnread: { ...s.teamUnread, [hostKey]: 0 } } : {}),
  }));
  if (tab === 'team') void loadTeamChat(hostKey);
}
export function openSideChatAsk(sessionId, quote = null) {
  set({
    sideChatOpen: true,
    sideChatTab: 'ask',
    filePaneOpen: false,
    filePaneMax: false,
    rightPanel: false,
    sideQuote: quote ? { sessionId, sender: quote.sender || '', text: String(quote.text || '').trim() } : null,
  });
}
export const clearSideQuote = () => set({ sideQuote: null });
export function clearSideAsk(sessionId) {
  const key = sideAskKey(sessionId);
  set(s => {
    const next = { ...s.sideAsks };
    delete next[key];
    return { sideAsks: next, sideQuote: s.sideQuote?.sessionId === sessionId ? null : s.sideQuote };
  });
}
export async function loadTeamChat(hostKey = teamHostKeyOf()) {
  const key = hostKey || '__local__';
  try {
    const params = !state.webMode && key !== '__local__' ? { host: key } : {};
    const list = await api('team.list', params);
    set(s => ({ teamMessages: { ...s.teamMessages, [key]: list } }));
    return list;
  } catch { return []; }
}
export async function sendTeamMessage(hostKey, text, sessionId = null) {
  const key = hostKey || '__local__';
  const params = {
    ...(!state.webMode && key !== '__local__' ? { host: key } : {}),
    text,
    ...(sessionId ? { session_id: sessionId } : {}),
  };
  const msg = await api('team.send', params);
  set(s => {
    const existing = s.teamMessages[key] ?? [];
    if (existing.some(m => m.id === msg.id)) return {};
    return { teamMessages: { ...s.teamMessages, [key]: [...existing, msg] } };
  });
  return msg;
}
export async function sendSideAsk(sessionId, question) {
  const user = currentUserName();
  const key = sideAskKey(sessionId, user);
  const existing = state.sideAsks[key] ?? [];
  const quote = state.sideQuote?.sessionId === sessionId ? state.sideQuote.text : '';
  const history = existing
    .filter(m => !m.error && m.text)
    .map(m => ({ role: m.role === 'user' ? 'user' : 'assistant', text: m.text }));
  const askId = `ask-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`;
  const userMsg = { id: `u-${askId}`, role: 'user', text: question, ...(quote ? { quote } : {}) };
  const agentMsg = { id: askId, role: 'agent', text: '', streaming: true };
  set(s => ({
    sideQuote: s.sideQuote?.sessionId === sessionId ? null : s.sideQuote,
    sideAsks: { ...s.sideAsks, [key]: [...(s.sideAsks[key] ?? []), userMsg, agentMsg] },
  }));
  try {
    await api('side.ask', {
      id: sessionId,
      ask_id: askId,
      question,
      ...(quote ? { quote } : {}),
      history,
    });
  } catch (error) {
    set(s => ({
      sideAsks: {
        ...s.sideAsks,
        [key]: (s.sideAsks[key] ?? []).map(m => m.id === askId ? { ...m, streaming: false, error: error.message } : m),
      },
    }));
    throw error;
  }
}
export const openSpawnSheet = (parentId, fork = false) => set({ sessionSheet: { kind: 'spawn', parentId, fork } });
export const openEditSheet = id => set({ sessionSheet: { kind: 'edit', id } });
export const closeSessionSheet = () => set({ sessionSheet: null });

export const sidebarShown = s => s.sidebarAuto ? s.sidebarPeek : s.sidebar;
export const toggleSidebar = () => set(s => s.sidebarAuto ? { sidebarPeek: !s.sidebarPeek } : { sidebar: !s.sidebar });
export const setSidebarAuto = narrow => { if (narrow !== state.sidebarAuto) set({ sidebarAuto: narrow, sidebarPeek: false }); };
export const openSettings = (open = true, tab) => { if (state.webMode && open) return; set({ settingsOpen: open, ...(tab ? { settingsTab: tab } : {}) }); };
export const openShare = (open = true) => { if (state.webMode && open) return; set({ shareOpen: open }); };
export const logoutWeb = () => api('shell.logout').catch(report);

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

/** Files attached in Web mode or on an SSH host are uploaded to the session first. */
async function carried(id, attachments) {
  if (state.webMode) {
    return Promise.all(attachments.map(async a => {
      if (a.kind !== 'file' || !a.file) return a;
      const url = `/api/files/upload?session=${encodeURIComponent(id)}&name=${encodeURIComponent(a.name || 'file')}`;
      const res = await fetch(url, {
        method: 'POST',
        headers: { 'x-iris-web': '1' },
        body: a.file,
      });
      const data = await res.json().catch(() => ({}));
      if (!res.ok || !data.path) {
        throw new Error(data.error || `Could not upload ${a.name || 'file'} (HTTP ${res.status})`);
      }
      return { ...a, path: data.path };
    }));
  }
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
  // A line that is back starts afresh there: drop remote subscriptions and
  // re-open only the active conversation (others re-fetch lazily when opened).
  for (const host of hosts) {
    if (host.status !== 'connected' || before.get(host.name) === 'connected') continue;
    const prefix = `${host.name}~`;
    for (const sid of [...subscribed]) if (sid.startsWith(prefix)) subscribed.delete(sid);
    const reset = {};
    for (const [id, t] of Object.entries(state.transcripts)) {
      if (id.startsWith(prefix) && t.seq > 0) reset[id] = { ...t, seq: 0 };
    }
    setTranscripts(reset);
    if (state.view === 'session' && state.activeId?.startsWith(prefix)) {
      void loadSession(state.activeId, { forceFull: true });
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
  const { cwd, host, thinking, speed } = state.draft;
  let { provider, model } = state.draft;
  // A model chosen for this Mac only does not go to a host.
  if (host && chosenModel(state.providers, provider, model).model?.local_only) {
    const instead = chosenOn(state.providers, host, provider, model);
    provider = instead.service?.name;
    model = instead.id;
  }
  const { warnings = [], ...info } = await api('sessions.create', { cwd, ...(host ? { host } : {}), ...(provider ? { provider } : {}), ...(model ? { model } : {}), thinking, ...(speed ? { speed } : {}) });
  for (const warning of warnings) notify(warning, 'error');
  set(s => ({ sessions: [info, ...s.sessions.filter(x => x.id !== info.id)] }));
  unsubscribeInactive(info.id);
  go({ view: 'session', activeId: info.id });
  await loadSession(info.id);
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

// ---------------------------------------------------------------- Web Share & Presence
export async function loadShare(host) {
  if (!host || state.webMode) return null;
  const data = await api('share.status', { host });
  set(s => ({ shares: { ...s.shares, [host]: data } }));
  return data;
}
export async function startShare(host, config = {}) {
  const data = await api('share.start', { host, ...config });
  set(s => ({ shares: { ...s.shares, [host]: data } }));
  return data;
}
export async function stopShare(host) {
  const data = await api('share.stop', { host });
  set(s => ({ shares: { ...s.shares, [host]: data } }));
  return data;
}
export async function saveShareConfig(host, config) {
  const data = await api('share.config', { host, ...config });
  set(s => ({ shares: { ...s.shares, [host]: data } }));
  return data;
}
export async function lockShare(host, locked) {
  const data = await api('share.lock', { host, locked });
  set(s => ({ shares: { ...s.shares, [host]: data } }));
  return data;
}
export async function rotateShare(host) {
  const data = await api('share.rotate', { host });
  set(s => ({ shares: { ...s.shares, [host]: data } }));
  return data;
}
export async function revokeVisitor(host, visitorId) {
  const data = await api('share.revoke', { host, visitor_id: visitorId });
  set(s => ({ shares: { ...s.shares, [host]: data } }));
  return data;
}

export function isSelfPresence(entry, s = state) {
  if (!entry) return false;
  return s.webMode ? Boolean(entry.visitor_id && entry.visitor_id === s.webVisitor?.id) : entry.role === 'owner';
}
export function presenceHostKey(s, session) {
  if (s.webMode) return '__local__';
  return session?.host ?? null;
}
export function presenceEntriesForHost(s, hostKey) {
  if (!hostKey) return [];
  const data = s.presence[hostKey];
  if (!data?.active) return [];
  return (data.online ?? []).filter(e => e.view !== 'away');
}
export function allPresenceEntries(s) {
  const out = [];
  for (const data of Object.values(s.presence)) {
    if (!data?.active) continue;
    for (const e of data.online ?? []) {
      if (e.view !== 'away') out.push(e);
    }
  }
  return out;
}

const lastPresenceSent = new Map(); // hostKey -> JSON signature
const typingTimers = new Map();     // hostKey -> timeout id
const lastTypingAt = new Map();     // hostKey -> ms timestamp

function sharingRemoteHosts(s = state) {
  if (s.webMode) return [];
  return s.ssh.hosts
    .filter(h => h.status === 'connected' && (h.share_active || s.shares[h.name]?.active || s.presence[h.name]?.active))
    .map(h => h.name);
}

function sendPresence(hostKey, payload, force = false) {
  const sig = JSON.stringify(payload);
  if (!force && lastPresenceSent.get(hostKey) === sig) return;
  lastPresenceSent.set(hostKey, sig);
  const params = hostKey === '__local__' ? payload : { host: hostKey, ...payload };
  api('presence.update', params).catch(() => {});
}

/** Reports the current view / active session to any active Web Share host(s). */
export function syncPresence(force = false) {
  if (!state.ready) return;
  if (state.webMode) {
    const session_id = state.view === 'session' ? state.activeId : null;
    sendPresence('__local__', { session_id, view: state.view }, force);
    return;
  }
  const activeHosts = sharingRemoteHosts(state);
  const desired = new Map();
  if (state.view === 'session' && state.activeId?.includes('~')) {
    const host = state.activeId.slice(0, state.activeId.indexOf('~'));
    if (activeHosts.includes(host)) desired.set(host, { session_id: state.activeId, view: 'session' });
  } else if (state.view === 'map') {
    for (const host of activeHosts) desired.set(host, { session_id: null, view: 'map' });
  }
  for (const [host, payload] of desired) sendPresence(host, payload, force);
  for (const host of [...lastPresenceSent.keys()]) {
    if (host === '__local__' || desired.has(host)) continue;
    if (activeHosts.includes(host)) sendPresence(host, { session_id: null, view: 'away', typing: false }, force);
    else lastPresenceSent.delete(host);
  }
}

/** Throttled typing indicator for collaborative awareness on shared hosts. */
export function reportTyping(sessionId, typing) {
  if (!state.ready || !sessionId) return;
  const hostKey = state.webMode
    ? '__local__'
    : (sessionId.includes('~') ? sessionId.slice(0, sessionId.indexOf('~')) : null);
  if (!hostKey) return;
  if (hostKey !== '__local__' && !sharingRemoteHosts(state).includes(hostKey)) return;
  clearTimeout(typingTimers.get(hostKey));
  if (!typing) {
    lastTypingAt.delete(hostKey);
    sendPresence(hostKey, { session_id: sessionId, view: 'session', typing: false }, true);
    return;
  }
  const now = Date.now();
  const prev = lastTypingAt.get(hostKey) ?? 0;
  if (now - prev >= 2500) {
    lastTypingAt.set(hostKey, now);
    sendPresence(hostKey, { session_id: sessionId, view: 'session', typing: true }, true);
  }
  typingTimers.set(hostKey, setTimeout(() => {
    lastTypingAt.delete(hostKey);
    sendPresence(hostKey, { session_id: sessionId, view: 'session', typing: false }, true);
  }, 3500));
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
  else if (name === 'settings') { if (!state.webMode) openSettings(menu ? true : !state.settingsOpen); }
  else if (name === 'find' && state.view === 'session' && state.activeId) set({ findRequest: { id: state.activeId } });
}

// ---------------------------------------------------------------- start-up
export async function loadProviders() {
  try { set({ providers: await api('settings.get'), configError: '' }); }
  catch (error) { set({ configError: error.message }); }
}
// config.toml may be edited by hand while the app is open.
globalThis.window?.addEventListener('focus', () => { if (state.ready && !state.webMode) void loadProviders(); });

async function hydrateRemoteShares() {
  const hosts = state.ssh.hosts.filter(h => h.status === 'connected' && h.share_active);
  await Promise.all(hosts.map(async h => {
    try {
      const [share, presence] = await Promise.all([
        api('share.status', { host: h.name }).catch(() => null),
        api('presence.get', { host: h.name }).catch(() => null),
      ]);
      if (share) set(s => ({ shares: { ...s.shares, [h.name]: share } }));
      if (presence) setPresenceHost(h.name, presence);
    } catch { /* ignore transient disconnect */ }
  }));
}

async function readEverything() {
  const daemon = await api('hello', { protocol: 1 });
  const sessions = await api('sessions.list');
  set({ daemon, userHome: daemon.user_home, sessions, connection: { connected: true, message: '' } });
  await loadProviders();
  if (state.webMode) {
    try {
      const presence = await api('presence.get', {});
      setPresenceHost('__local__', presence);
    } catch { /* ignore */ }
  } else {
    await loadHosts();
    void hydrateRemoteShares();
  }
}

export async function bootstrap() {
  const shell = await api('shell.info');
  showFullscreen(shell.fullscreen);
  if (shell.web) {
    set({ webMode: true, webHost: shell.hostLabel || '', webVisitor: shell.visitor || null });
  }
  await readEverything();
  // After an update swap, the new daemon resumes the sessions that were running.
  if (!shell.web) {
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
  }
  set({ ready: true });
  syncPresence(true);
}

function showFullscreen(on) { if (on) document.documentElement.dataset.fullscreen = 'true'; else delete document.documentElement.dataset.fullscreen; }

/** The connection came back: refresh metadata and re-open the active conversation. */
async function reconnected() {
  try {
    subscribed.clear();
    const reset = {};
    for (const [id, t] of Object.entries(state.transcripts)) {
      if (t.seq > 0) reset[id] = { ...t, seq: 0 };
    }
    setTranscripts(reset);
    await readEverything();
    if (state.view === 'session' && state.activeId) {
      await loadSession(state.activeId, { forceFull: true });
    }
    syncPresence(true);
  } catch (error) { report(error); }
}

function receive({ channel, payload }) {
  if (channel === 'daemon-batch') {
    for (const message of payload) queueEvent(message);
    return;
  }
  if (channel === 'daemon') {
    if (payload.event === 'session') queueEvent(payload);
    else if (payload.event === 'sessions') {
      set({ sessions: payload.data });
      if (state.activeId && !payload.data.some(s => s.id === state.activeId)) {
        if (state.view === 'map') set({ activeId: null });
        else newSession();
      }
      set(s => ({ panes: prunePanes(s.panes, payload.data) }));
    } else if (payload.event === 'crons') {
      set(s => ({ crons: { ...s.crons, [payload.session]: payload.data } }));
    } else if (payload.event === 'share' && payload.data) {
      const key = payload.data.host || '__local__';
      set(s => ({ shares: { ...s.shares, [key]: payload.data } }));
      if (!payload.data.active) lastPresenceSent.delete(key);
    } else if (payload.event === 'presence' && payload.data) {
      const key = payload.data.host || '__local__';
      setPresenceHost(key, payload.data);
    } else if (payload.event === 'update-resume' && payload.data?.host && payload.data?.sessions?.length) {
      const { host, version, sessions } = payload.data;
      const count = sessions.length;
      notify(
        `${host} updated to ${version || 'new version'} and resumed ${count} ${count === 1 ? 'session' : 'sessions'}.`,
        'info',
        { label: 'Open', run: () => openSession(sessions[0]) },
      );
    } else if (payload.event === 'team_chat' && payload.message) {
      const hostKey = state.webMode ? '__local__' : (payload.host || '__local__');
      const msg = payload.message;
      const me = currentUserName();
      const activeTeamHost = teamHostKeyOf(state);
      const viewingTeam = state.sideChatOpen
        && (state.view !== 'session' || state.sideChatTab === 'team')
        && activeTeamHost === hostKey;
      set(s => {
        const prev = s.teamMessages[hostKey] ?? [];
        if (prev.some(m => m.id === msg.id)) return {};
        const unread = msg.sender !== me && !viewingTeam
          ? { ...s.teamUnread, [hostKey]: (s.teamUnread[hostKey] ?? 0) + 1 }
          : s.teamUnread;
        return { teamMessages: { ...s.teamMessages, [hostKey]: [...prev, msg] }, teamUnread: unread };
      });
      if (msg.sender !== me && !viewingTeam && new RegExp(`@${me.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}\\b`, 'i').test(msg.text || '')) {
        const label = hostKey === '__local__' ? (state.webHost || 'Team chat') : `${hostKey} team chat`;
        notify(`${msg.sender} in ${label}`, 'info', {
          label: 'Open',
          run: () => {
            if (!state.webMode && state.view !== 'session') setTeamHost(hostKey);
            setSideChatOpen(true, 'team');
          },
        });
      }
    } else if (payload.event === 'side_ask' && payload.session && payload.ask_id) {
      const key = sideAskKey(payload.session);
      set(s => ({
        sideAsks: {
          ...s.sideAsks,
          [key]: (s.sideAsks[key] ?? []).map(m => m.id === payload.ask_id ? { ...m, text: (m.text || '') + (payload.delta || '') } : m),
        },
      }));
    } else if (payload.event === 'side_ask_done' && payload.session && payload.ask_id) {
      const key = sideAskKey(payload.session);
      set(s => ({
        sideAsks: {
          ...s.sideAsks,
          [key]: (s.sideAsks[key] ?? []).map(m => m.id === payload.ask_id
            ? { ...m, streaming: false, ...(payload.error ? { error: payload.error } : { text: payload.text ?? m.text }) }
            : m),
        },
      }));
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
  const transcripts = { ...state.transcripts };
  for (const rid of removed) {
    subscribed.delete(rid);
    pendingEvents.delete(rid);
    opening.delete(rid);
    delete transcripts[rid];
  }
  state = { ...state, transcripts };
  for (const rid of removed) notifyTranscript(rid);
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
  set({ filePaneOpen: true, rightPanel: false, sideChatOpen: false });
}
export function closeFile(id, path) {
  const files = filesOf(id);
  const tabs = files.tabs.filter(t => t !== path);
  setFiles(id, { tabs, active: files.active === path ? tabs.at(-1) ?? null : files.active });
}
export const setFilePaneOpen = open => set({
  filePaneOpen: open,
  ...(open ? { rightPanel: false, sideChatOpen: false } : { filePaneMax: false }),
});
/** What one turn changed, as diffs in the file pane. */
export function openChanges(id, changes) {
  setFiles(id, { changes, active: null });
  set({ filePaneOpen: true, rightPanel: false, sideChatOpen: false });
}

/** Saves a copy of a conversation's file where the person chooses (native HTTP stream in Web mode). */
export async function downloadFile(id, path) {
  const name = path.split('/').filter(Boolean).pop() ?? path;
  try {
    if (state.webMode) {
      const url = `/api/files/download?session=${encodeURIComponent(id)}&path=${encodeURIComponent(path)}`;
      const link = document.createElement('a');
      link.href = url;
      link.download = name || 'download';
      document.body.appendChild(link);
      link.click();
      document.body.removeChild(link);
      notify(`Downloading ${name}`);
      return name;
    }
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
