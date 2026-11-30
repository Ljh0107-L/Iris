// A terminal docked under the conversation, in its folder. The shell runs in irisd: hiding the panel or
// reconnecting keeps it, and its recent output is drawn again.
import { useEffect, useRef, useState } from 'react';
import { Terminal } from '@xterm/xterm';
import { FitAddon } from '@xterm/addon-fit';
import '@xterm/xterm/css/xterm.css';
import { Icon } from './Icons.jsx';
import { api, notify, set as setStore, useStore } from './store.js';

// Shell prompts (Powerlevel10k, Starship, oh-my-posh) draw icons from Nerd Fonts: after the usual monospace
// fonts come the Nerd Font families people install, so those icons show instead of empty boxes.
const TERMINAL_FONTS = ["'SF Mono'", 'ui-monospace', 'Menlo',
  "'Symbols Nerd Font Mono'", "'Symbols Nerd Font'", "'MesloLGS NF'", "'MesloLGS Nerd Font'", "'FiraCode Nerd Font'", "'FiraCode Nerd Font Mono'",
  "'JetBrainsMono Nerd Font'", "'JetBrainsMono Nerd Font Mono'", "'Hack Nerd Font'", "'CaskaydiaCove Nerd Font'", "'SauceCodePro Nerd Font'", 'monospace'].join(', ');

const terms = new Map(); // session id -> { term, fit, el, termId, exited }
const byTerm = new Map();  // terminal id -> entry
const early = new Map();   // output that arrived before its terminal was known here
// After a line to a host drops, its terminals are taken up again with what they printed meanwhile.
globalThis.addEventListener?.('iris:host-connected', event => {
  for (const id of [...terms.keys()]) if (id.startsWith(`${event.detail}~`)) forget(id);
});

const bytes = data => Uint8Array.from(atob(data), c => c.charCodeAt(0));

window.iris.subscribe(({ channel, payload }) => {
  if (channel !== 'daemon') return;
  if (payload.event === 'terminal') {
    const entry = byTerm.get(payload.term);
    if (entry) entry.term.write(bytes(payload.data));
    else { const waiting = early.get(payload.term) ?? []; early.set(payload.term, [...waiting, payload.data].slice(-200)); }
  } else if (payload.event === 'terminal_exit') {
    const entry = byTerm.get(payload.term);
    if (entry) { entry.exited = true; entry.term.write('\r\n\x1b[2m[process exited — press Enter to restart]\x1b[0m\r\n'); }
  } else if (payload.event === 'sessions') {
    const open = new Set(payload.data.map(s => s.id));
    for (const id of [...terms.keys()]) if (!open.has(id)) forget(id);
  }
});

function forget(sessionId) {
  const entry = terms.get(sessionId);
  if (!entry) return;
  if (entry.termId) byTerm.delete(entry.termId);
  entry.el.remove();
  entry.term.dispose();
  terms.delete(sessionId);
}

async function start(sessionId, entry) {
  if (entry.starting) return;
  entry.exited = false;
  entry.starting = true;
  try {
    // A shell this conversation already has (the interface was reloaded) is taken up again.
    const existing = (await api('terminal.list', { id: sessionId })).findLast(t => !t.exited);
    if (existing) {
      early.delete(existing.term);
      entry.term.reset();
      entry.term.write(bytes(existing.data));
      entry.termId = existing.term;
    } else {
      if (entry.termId) { byTerm.delete(entry.termId); api('terminal.close', { term: entry.termId }).catch(() => {}); }
      entry.termId = (await api('terminal.open', { id: sessionId, cols: entry.term.cols, rows: entry.term.rows })).term;
    }
    byTerm.set(entry.termId, entry);
    for (const data of early.get(entry.termId) ?? []) entry.term.write(bytes(data));
    early.delete(entry.termId);
    api('terminal.resize', { term: entry.termId, cols: entry.term.cols, rows: entry.term.rows }).catch(() => {});
  } catch (error) {
    entry.exited = true;
    entry.term.write(`\x1b[2m[could not open a shell: ${String(error.message).replace(/\s+/g, ' ')} — press Enter to try again]\x1b[0m\r\n`);
  } finally { entry.starting = false; }
}

// The terminal follows the app's appearance. A light terminal needs colours of its own: the sixteen that
// read on a dark screen (yellow, white, bright green) wash out on a light one.
const TERMINAL_THEMES = {
  dark: { background: '#0d0d0f', foreground: '#f2f2f4', cursor: '#f2f2f4', selectionBackground: 'rgba(142,162,255,.32)', black: '#1f1f23', brightBlack: '#8a8a92' },
  light: { background: '#f6f6f8', foreground: '#16161a', cursor: '#16161a', cursorAccent: '#f6f6f8', selectionBackground: 'rgba(59,91,219,.22)',
    black: '#16161a', red: '#b3362b', green: '#2f7a3d', yellow: '#8a6100', blue: '#2f5fd0', magenta: '#8b3fb5', cyan: '#0f7f8c', white: '#62626b',
    brightBlack: '#70707a', brightRed: '#c9433a', brightGreen: '#3b8f4b', brightYellow: '#9a6f00', brightBlue: '#3b5bdb', brightMagenta: '#9d4fc7', brightCyan: '#1a8f9c', brightWhite: '#111114' },
};
const terminalTheme = () => TERMINAL_THEMES[document.documentElement.dataset.theme === 'dark' ? 'dark' : 'light'];
const openTerminals = new Set();
new MutationObserver(() => { for (const term of openTerminals) term.options.theme = terminalTheme(); })
  .observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme'] });
function makeTerminal() {
  const term = new Terminal({
    fontFamily: TERMINAL_FONTS, fontSize: 14, lineHeight: 1.25, cursorBlink: true, allowProposedApi: true,
    theme: terminalTheme(),
  });
  openTerminals.add(term);
  const dispose = term.dispose.bind(term);
  term.dispose = () => { openTerminals.delete(term); dispose(); };
  const fit = new FitAddon();
  term.loadAddon(fit);
  return { term, fit };
}

function terminalFor(sessionId) {
  let entry = terms.get(sessionId);
  if (entry) return entry;
  const { term, fit } = makeTerminal();
  const el = document.createElement('div');
  el.className = 'terminal-host';
  entry = { term, fit, el, termId: null, exited: false, opened: false, starting: false };
  terms.set(sessionId, entry);
  term.onData(data => {
    if (entry.exited) { if (data === '\r') { term.reset(); start(sessionId, entry); } return; }
    if (entry.termId) api('terminal.write', { term: entry.termId, data }).catch(error => notify(error.message, 'error'));
  });
  term.onResize(({ cols, rows }) => { if (entry.termId) api('terminal.resize', { term: entry.termId, cols, rows }).catch(() => {}); });
  // For tests: the text the terminal shows.
  el.irisText = () => Array.from({ length: term.buffer.active.length }, (_, i) => term.buffer.active.getLine(i)?.translateToString(true) ?? '').join('\n');
  return entry;
}

export function TerminalPanel({ session }) {
  const host = useRef(null);
  const height = useStore(s => s.terminalHeight ?? 280);
  const connected = useStore(s => s.connection.connected);
  const [dragging, setDragging] = useState(false);
  useEffect(() => {
    const entry = terminalFor(session.id);
    host.current.appendChild(entry.el);
    if (!entry.opened) { entry.term.open(entry.el); entry.opened = true; }
    const refit = () => { try { entry.fit.fit(); } catch { /* hidden */ } };
    refit();
    if (!entry.termId) start(session.id, entry);
    entry.term.focus();
    const observer = new ResizeObserver(refit);
    observer.observe(host.current);
    return () => { observer.disconnect(); entry.el.remove(); };
  }, [session.id]);
  // After a reconnection the shell is found again, or a new one started.
  const was = useRef(connected);
  useEffect(() => {
    if (connected && !was.current) { const entry = terms.get(session.id); if (entry) start(session.id, entry); }
    was.current = connected;
  }, [connected, session.id]);
  const onDrag = e => {
    e.preventDefault();
    setDragging(true);
    const startY = e.clientY, startH = height;
    const move = ev => setStore({ terminalHeight: Math.max(120, Math.min(window.innerHeight - 220, startH + startY - ev.clientY)) });
    const up = () => { setDragging(false); window.removeEventListener('mousemove', move); window.removeEventListener('mouseup', up); };
    window.addEventListener('mousemove', move);
    window.addEventListener('mouseup', up);
  };
  return (
    <div className={`terminal-panel ${dragging ? 'dragging' : ''}`} style={{ height }}>
      <div className="terminal-grip" onMouseDown={onDrag} />
      <div className="terminal-bar">
        <Icon name="terminalPanel" size={14} /><span>{session.host_label || 'This computer'}</span>
        <span className="spacer" />
        <button className="tool-button" aria-label="Close terminal" title="Close terminal" onClick={() => setStore({ terminalOpen: false })}><Icon name="x" size={14} /></button>
      </div>
      <div className="terminal-body" ref={host} />
    </div>
  );
}
