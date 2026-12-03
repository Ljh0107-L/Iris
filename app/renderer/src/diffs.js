// Line diffs for the change review.
import { diffLines } from 'diff';

const splitLines = text => { const lines = text.split('\n'); if (lines.at(-1) === '') lines.pop(); return lines; };
// A diff is worked out once per pair of texts: the same edit is drawn again on every render of its turn (and
// while a reply streams, that is every frame). The newest few hundred are kept.
const diffs = new Map(), DIFFS_KEPT = 400;
function lineDiff(oldText, newText) {
  const key = `${oldText.length}:${newText.length}:${oldText}\u0000${newText}`;
  let parts = diffs.get(key);
  if (parts) { diffs.delete(key); diffs.set(key, parts); return parts; }
  parts = diffLines(oldText, newText);
  diffs.set(key, parts);
  if (diffs.size > DIFFS_KEPT) diffs.delete(diffs.keys().next().value);
  return parts;
}

// One hunk → display lines, with unchanged lines trimmed to `context` around changes.
export function hunkLines({ oldText, newText }, context = 3) {
  if (oldText === null) return splitLines(newText).map(text => ({ type: 'add', text }));
  const lines = [];
  for (const part of lineDiff(oldText, newText)) {
    const type = part.added ? 'add' : part.removed ? 'del' : 'ctx';
    for (const text of splitLines(part.value)) lines.push({ type, text });
  }
  const keep = lines.map((l, i) => l.type !== 'ctx' || lines.slice(Math.max(0, i - context), i + context + 1).some(x => x.type !== 'ctx'));
  const out = [];
  lines.forEach((l, i) => { if (keep[i]) out.push(l); else if (out.at(-1)?.type !== 'gap') out.push({ type: 'gap', text: '' }); });
  return out;
}

export function changeStats(change) {
  let added = 0, removed = 0;
  for (const h of change.hunks) for (const l of hunkLines(h, 0)) { if (l.type === 'add') added++; if (l.type === 'del') removed++; }
  return { added, removed };
}

// Extract the partial or complete string value of a JSON key while arguments stream in.
function extractJsonString(raw, key) {
  if (!raw || typeof raw !== 'string') return null;
  const re = new RegExp(`"${key}"\\s*:\\s*"((?:[^"\\\\]|\\\\.)*)`);
  const m = re.exec(raw);
  if (!m) return null;
  // Drop a trailing lone backslash cut mid-escape so JSON.parse succeeds.
  let body = m[1];
  let slashes = 0;
  for (let i = body.length - 1; i >= 0 && body[i] === '\\'; i--) slashes++;
  if (slashes % 2 === 1) body = body.slice(0, -1);
  try { return JSON.parse(`"${body}"`); } catch { return body.replace(/\\n/g, '\n').replace(/\\r/g, '\r').replace(/\\t/g, '\t'); }
}

const countLines = text => (text ? splitLines(text).length : 0);

/** Counts added/removed lines in an `apply_patch` payload (streaming or complete). */
export function patchStats(text) {
  let added = 0, removed = 0;
  if (!text || typeof text !== 'string') return { added, removed };
  for (const line of text.split('\n')) {
    if (line.startsWith('***') || line.startsWith('+++') || line.startsWith('---') || line.startsWith('@@')) continue;
    if (line.startsWith('+')) added++;
    else if (line.startsWith('-')) removed++;
  }
  return { added, removed };
}

/**
 * Line-change counts (`{ added, removed }`) for a write/edit/apply_patch call,
 * updating dynamically while arguments stream in (`call.writing`) and settling
 * to exact diff counts once complete.
 */
export function liveCallStats(call) {
  if (!call) return null;
  const name = call.name;
  const a = call.arguments ?? {};
  const raw = call.rawArgs ?? '';
  if (name === 'write' || name === 'write_file') {
    const content = typeof a.content === 'string' ? a.content : extractJsonString(raw, 'content');
    const added = countLines(content);
    return added > 0 ? { added, removed: 0 } : null;
  }
  if (name === 'edit' || name === 'edit_file') {
    if (!call.writing) {
      const hunks = a.edits ?? (a.oldText !== undefined || a.old_string !== undefined
        ? [{ oldText: String(a.oldText ?? a.old_string ?? ''), newText: String(a.newText ?? a.new_string ?? '') }]
        : []);
      if (!hunks.length) return null;
      const stats = changeStats({ hunks });
      return (stats.added > 0 || stats.removed > 0) ? stats : null;
    }
    const oldText = typeof a.old_string === 'string' ? a.old_string : (typeof a.oldText === 'string' ? a.oldText : extractJsonString(raw, 'old_string'));
    const newText = typeof a.new_string === 'string' ? a.new_string : (typeof a.newText === 'string' ? a.newText : extractJsonString(raw, 'new_string'));
    if (oldText !== null && newText !== null) {
      const stats = changeStats({ hunks: [{ oldText, newText }] });
      return (stats.added > 0 || stats.removed > 0) ? stats : null;
    }
    const added = countLines(newText);
    const removed = countLines(oldText);
    return (added > 0 || removed > 0) ? { added, removed } : null;
  }
  if (name === 'apply_patch') {
    const input = typeof a.input === 'string' ? a.input : (typeof a.patch === 'string' ? a.patch : extractJsonString(raw, 'input'));
    const stats = patchStats(input);
    return (stats.added > 0 || stats.removed > 0) ? stats : null;
  }
  return null;
}
