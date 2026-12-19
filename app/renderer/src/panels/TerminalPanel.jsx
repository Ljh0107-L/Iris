// A terminal docked under the conversation, in its folder. The shell runs in irisd: hiding the panel or
// reconnecting keeps it, and its recent output is drawn again.
import { useEffect, useRef, useState } from 'react';
import { Terminal } from '@xterm/xterm';
import { FitAddon } from '@xterm/addon-fit';
import '@xterm/xterm/css/xterm.css';
import { Icon } from '../Icons.jsx';
import { api, notify, set as setStore, useStore } from '../store.js';

// Shell prompts (Powerlevel10k, Starship, oh-my-posh) draw icons from Nerd Fonts: after the usual monospace
// fonts come the Nerd Font families people install, so those icons show instead of empty boxes.
const TERMINAL_FONTS = ["'SF Mono'", 'ui-monospace', 'Menlo',
  "'Symbols Nerd Font Mono'", "'Symbols Nerd Font'", "'MesloLGS NF'", "'MesloLGS Nerd Font'", "'FiraCode Nerd Font'", "'FiraCode Nerd Font Mono'",
  "'JetBrainsMono Nerd Font'", "'JetBrainsMono Nerd Font Mono'", "'Hack Nerd Font'", "'CaskaydiaCove Nerd Font'", "'SauceCodePro Nerd Font'", 'monospace'].join(', ');

const terms = new Map(); // session id -> { term, fit, el, termId, exited }
const byTerm = new Map();  // terminal id -> entry
const early = new Map();   // output that arrived before its terminal was known here

const bytes = data => Uint8Array.from(atob(data), c => c.charCodeAt(0));

window.iris.subscribe(({ channel, payload }) => {
  if (channel !== 'daemon') return;
  const { event, term, data } = payload;
  if (event === 'sessions') {
    const open = new Set(data.filter(s => !s.archived).map(s => s.id));
    for (const [id, entry] of terms) {
      if (open.has(id)) continue;
      if (entry.termId) byTerm.delete(entry.termId);
      entry.el.remove();
      entry.term.dispose();
      terms.delete(id);
    }
    return;
  }
  if (event !== 'terminal' && event !== 'terminal_exit') return;
  const entry = byTerm.get(term);
  if (event === 'terminal_exit') {
    if (!entry) return;
    entry.exited = true;
    entry.term.write('\r\n\x1b[2m[process exited — press Enter to restart]\x1b[0m\r\n');
  } else if (entry) entry.term.write(bytes(data));
  else {
    const waiting = early.get(term) ?? [];
    waiting.push(data);
    if (waiting.length > 200) waiting.shift();
    early.set(term, waiting);
  }
});

function resize({ termId, term }, { cols, rows } = term) {
  if (termId) api('terminal.resize', { term: termId, cols, rows }).catch(() => {});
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
    resize(entry);
  } catch (error) {
    entry.exited = true;
    entry.term.write(`\x1b[2m[could not open a shell: ${String(error.message).replace(/\s+/g, ' ')} — press Enter to try again]\x1b[0m\r\n`);
  } finally { entry.starting = false; }
}

// The terminal follows the app's appearance. A light terminal needs colours of its own: the sixteen that
// read on a dark screen (yellow, white, bright green) wash out on a light one.
const TERMINAL_THEMES = {
  dark: { selectionBackground: 'rgba(51,156,255,.32)', black: '#1f1f1f', brightBlack: '#8f8f8f' },
  light: { selectionBackground: 'rgba(51,156,255,.22)',
    black: '#16161a', red: '#b3362b', green: '#2f7a3d', yellow: '#8a6100', blue: '#2f5fd0', magenta: '#8b3fb5', cyan: '#0f7f8c', white: '#62626b',
    brightBlack: '#70707a', brightRed: '#c9433a', brightGreen: '#3b8f4b', brightYellow: '#9a6f00', brightBlue: '#3b5bdb', brightMagenta: '#9d4fc7', brightCyan: '#1a8f9c', brightWhite: '#111114' },
};
function terminalTheme() {
  const root = document.documentElement;
  const style = getComputedStyle(root);
  const background = style.getPropertyValue('--terminal-bg').trim();
  const foreground = style.getPropertyValue('--text').trim();
  return { ...TERMINAL_THEMES[root.dataset.theme], background, foreground, cursor: foreground, cursorAccent: background };
}
new MutationObserver(() => { for (const { term } of terms.values()) term.options.theme = terminalTheme(); })
  .observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme'] });

function terminalFor(sessionId) {
  const existing = terms.get(sessionId);
  if (existing) return existing;
  const term = new Terminal({
    fontFamily: TERMINAL_FONTS, fontSize: 14, lineHeight: 1.25, cursorBlink: true, allowProposedApi: true,
    theme: terminalTheme(),
  });
  const fit = new FitAddon();
  term.loadAddon(fit);
  const el = document.createElement('div');
  el.className = 'terminal-host';
  const entry = { term, fit, el, termId: null, exited: false, opened: false, starting: false };
  terms.set(sessionId, entry);
  term.onData(data => {
    if (entry.exited) { if (data === '\r') { term.reset(); start(sessionId, entry); } return; }
    if (entry.termId) api('terminal.write', { term: entry.termId, data }).catch(error => notify(error.message, 'error'));
  });
  term.onResize(size => resize(entry, size));
  // For tests: the text the terminal shows.
  el.irisText = () => Array.from({ length: term.buffer.active.length }, (_, i) => term.buffer.active.getLine(i)?.translateToString(true) ?? '').join('\n');
  return entry;
}

export default function TerminalPanel({ session }) {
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
        <Icon name="terminalPanel" size={14} /><span>This computer</span>
        <span className="spacer" />
        <button className="tool-button" aria-label="Close terminal" title="Close terminal" onClick={() => setStore({ terminalOpen: false })}><Icon name="x" size={14} /></button>
      </div>
      <div className="terminal-body" ref={host} />
    </div>
  );
}
