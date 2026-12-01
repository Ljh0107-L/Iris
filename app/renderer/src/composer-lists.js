// Typing aids: lists continue on Shift+Enter and nest with Tab.
// One indentation level for list nesting in the composer's plain textarea.
const INDENT = '  ';
const ITEM = /^(\s*)(?:(\d+)([.)])|([-*\u2022]))(\s+)/;
const lineBounds = (text, caret) => {
  const start = text.lastIndexOf('\n', caret - 1) + 1;
  const nl = text.indexOf('\n', caret);
  return { start, end: nl === -1 ? text.length : nl };
};
export function continueList(text, caret) {
  const { start, end } = lineBounds(text, caret);
  const m = ITEM.exec(text.slice(start, end));
  if (!m || caret < start + m[0].length) return null;
  const [marker, indent, num, delim, bullet, gap] = m;
  if (!text.slice(start + marker.length, end).trim()) {
    // Empty item: step out one level, or leave the list from the top level.
    if (indent.length > INDENT.length) return nestItem(text, caret, -1);
    return { text: text.slice(0, start) + text.slice(end), caret: start };
  }
  const insert = `\n${indent}${num ? `${Number(num) + 1}${delim}` : bullet}${gap}`;
  let after = text.slice(caret);
  if (num) {
    const lines = after.split('\n');
    let n = Number(num) + 2;
    for (let i = 1; i < lines.length; i++) {
      const item = /^(\s*)(\d+)([.)])(\s.*)$/.exec(lines[i]);
      if (!item || item[1].length < indent.length) break;
      if (item[1] !== indent || item[3] !== delim) continue; // deeper items keep their own numbering
      lines[i] = `${indent}${n++}${delim}${item[4]}`;
    }
    after = lines.join('\n');
  }
  return { text: text.slice(0, caret) + insert + after, caret: caret + insert.length };
}
// Tab (dir 1) / Shift+Tab (dir -1) on a list item; a nested numbered item restarts at 1.
export function nestItem(text, caret, dir) {
  const { start, end } = lineBounds(text, caret);
  const line = text.slice(start, end);
  const m = ITEM.exec(line);
  if (!m) return null;
  const [marker, indent, num, delim, bullet, gap] = m;
  if (dir < 0 && !indent) return null;
  const nextIndent = dir > 0 ? indent + INDENT : indent.slice(0, Math.max(0, indent.length - INDENT.length));
  let nextNum = num;
  if (num) {
    // Number it after the previous item at the new level, or 1.
    let n = 1;
    for (const prev of (start ? text.slice(0, start - 1).split('\n') : []).reverse()) {
      const p = ITEM.exec(prev);
      if (!p || p[1].length < nextIndent.length) break; // left the list, or reached the parent item
      if (p[1].length === nextIndent.length) { if (p[2]) n = Number(p[2]) + 1; break; }
    }
    nextNum = String(n);
  }
  const nextMarker = `${nextIndent}${num ? nextNum + delim : bullet}${gap}`;
  const nextLine = nextMarker + line.slice(marker.length);
  return { text: text.slice(0, start) + nextLine + text.slice(end), caret: Math.max(start + nextMarker.length, caret + nextMarker.length - marker.length) };
}
// Typing the space after "1." or "-" at the very start of a line: indent the new item.
export function autoIndent(prev, next, caret) {
  if (next.length !== prev.length + 1 || next[caret - 1] !== ' ') return null;
  const { start } = lineBounds(next, caret);
  if (!/^(?:\d+[.)]|[-*]) $/.test(next.slice(start, caret))) return null;
  return { text: next.slice(0, start) + INDENT + next.slice(start), caret: caret + INDENT.length };
}
