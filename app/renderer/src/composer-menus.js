// What the @ and / menus offer.
import { compactSession } from './store.js';

/** The @ word the caret is in, if any. */
export function activeMentionAt(text, caret) {
  const before = text.slice(0, caret);
  const at = before.lastIndexOf('@');
  if (at < 0 || (at > 0 && !/\s/.test(before[at - 1]))) return null;
  const query = before.slice(at + 1);
  return /\s/.test(query) ? null : { start: at, query };
}

// The only built-in slash commands the app answers itself. New conversation,
// model settings, the context panel and key help all have buttons or pages;
// user and project commands (including skills) are listed separately.
export function builtinCommands(inSession) {
  return [
    ...(inSession ? [
      { name: 'compact', description: 'Replace the history with a summary', run: id => compactSession(id) },
    ] : []),
    { name: 'goal', description: 'Keep working until a goal is reached', argumentHint: '<goal>' },
  ];
}

export function matchingCommands(commands, query) {
  const q = query.toLowerCase();
  const starts = commands.filter(c => c.name.toLowerCase().startsWith(q));
  const contains = commands.filter(c => !c.name.toLowerCase().startsWith(q) && c.name.toLowerCase().includes(q));
  return [...starts, ...contains].slice(0, 20);
}
