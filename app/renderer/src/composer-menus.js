// What the @ and / menus offer.
import { compactSession, newSession, notify, openSettings, set } from './store.js';

/** The @ word the caret is in, if any. */
export function activeMentionAt(text, caret) {
  const before = text.slice(0, caret);
  const at = before.lastIndexOf('@');
  if (at < 0 || (at > 0 && !/\s/.test(before[at - 1]))) return null;
  const query = before.slice(at + 1);
  return /\s/.test(query) ? null : { start: at, query };
}

// Commands the app answers itself.
export function builtinCommands(inSession) {
  return [
    ...(inSession ? [
      { name: 'compact', description: 'Replace the history with a summary', run: id => compactSession(id) },
      { name: 'status', description: 'Show context use and speed', run: () => set({ rightPanel: true, filePaneOpen: false }) },
    ] : []),
    { name: 'new', description: 'Start a new conversation', run: () => newSession() },
    { name: 'goal', description: 'Keep working until a goal is reached', argumentHint: '<goal>' },
    { name: 'model', description: 'Add or change model services', run: () => openSettings(true, 'providers') },
    { name: 'help', description: 'Show the keys', run: () => notify('Enter sends (steers a running turn) · Tab queues · Esc stops · ↑ edits an unsent message · !command runs it · @ mentions a file') },
  ];
}

export function matchingCommands(commands, query) {
  const q = query.toLowerCase();
  const starts = commands.filter(c => c.name.toLowerCase().startsWith(q));
  const contains = commands.filter(c => !c.name.toLowerCase().startsWith(q) && c.name.toLowerCase().includes(q));
  return [...starts, ...contains].slice(0, 20);
}
