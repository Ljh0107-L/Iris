// Line diffs for the change review.
import { diffLines } from 'diff';

export const LIVE_ARGS_LIMIT = 64 * 1024;
function countLines(text) {
  let count = text && !text.endsWith('\n') ? 1 : 0;
  for (let i = text.indexOf('\n'); i >= 0; i = text.indexOf('\n', i + 1)) count++;
  return count;
}

// While the strings are growing, trim matching whole lines at both ends in linear time.
// Never run Myers or keep previous prefixes in a string-keyed cache on each delta.
function replacement(oldText, newText) {
  let start = 0, end = 0;
  const length = Math.min(oldText.length, newText.length);
  for (let i = 0; i < length && oldText[i] === newText[i]; i++) if (oldText[i] === '\n') start = i + 1;
  for (let i = 1; i <= length - start && oldText.at(-i) === newText.at(-i); i++) {
    if ((i === oldText.length || oldText.at(-i - 1) === '\n') &&
        (i === newText.length || newText.at(-i - 1) === '\n')) end = i;
  }
  return [
    { value: oldText.slice(0, start) },
    { value: oldText.slice(start, oldText.length - end), removed: true },
    { value: newText.slice(start, newText.length - end), added: true },
    { value: oldText.slice(oldText.length - end) },
  ].filter(p => p.value).map(p => ({ ...p, count: countLines(p.value) }));
}

const EDIT_LIMIT = 512;

// A batch of overwrites can otherwise run the whole Myers edit budget for
// every file, just to discard its result. Even if order didn't matter, every
// unmatched line would still need an insertion or a deletion.
function withinEditBudget(oldText, newText) {
  if (oldText.length + newText.length <= EDIT_LIMIT) return true;
  const oldLines = countLines(oldText), newLines = countLines(newText);
  if (oldLines + newLines <= EDIT_LIMIT) return true;
  if (Math.abs(oldLines - newLines) > EDIT_LIMIT) return false;
  const lines = new Map();
  let start = 0;
  while (start < oldText.length) {
    const end = oldText.indexOf('\n', start) + 1 || oldText.length;
    const line = oldText.slice(start, end);
    lines.set(line, (lines.get(line) ?? 0) + 1);
    start = end;
  }
  let remaining = oldLines + newLines;
  start = 0;
  while (start < newText.length) {
    const end = newText.indexOf('\n', start) + 1 || newText.length;
    const line = newText.slice(start, end);
    const count = lines.get(line);
    if (count) {
      lines.set(line, count - 1);
      remaining -= 2;
      if (remaining <= EDIT_LIMIT) return true;
    }
    start = end;
  }
  return false;
}

const diffs = new WeakMap();
function lineDiff(hunk) {
  if (diffs.has(hunk)) return diffs.get(hunk);
  const { oldText, newText, streaming } = hunk;
  let parts;
  if (oldText === null) parts = [{ value: newText, added: !hunk.overwrite, count: countLines(newText) }];
  else if (oldText === newText) parts = [];
  else if (!streaming && oldText.length + newText.length <= 256_000 && withinEditBudget(oldText, newText)) {
    parts = diffLines(oldText, newText, { maxEditLength: EDIT_LIMIT });
  }
  parts ??= replacement(oldText, newText);
  diffs.set(hunk, parts);
  return parts;
}

// One hunk → display lines, with unchanged lines trimmed to `context` around changes.
export function hunkLines(hunk, context = 3, limit = hunk.streaming ? 160 : 1000) {
  const out = [];
  const parts = lineDiff(hunk);
  for (const [index, part] of parts.entries()) {
    const type = part.added ? 'add' : part.removed ? 'del' : 'ctx';
    const trim = type === 'ctx' && !hunk.overwrite;
    const before = trim && index > 0 ? context : 0;
    const after = trim && index < parts.length - 1 ? context : 0;
    let start = 0;
    for (let i = 0; i < part.count; i++) {
      if (out.length >= limit) return [...out, { type: 'gap', text: 'Preview truncated' }];
      if (trim && i === before && i < part.count - after) {
        out.push({ type: 'gap', text: '' });
        if (!after) break;
        i = part.count - after;
        start = part.value.length - (part.value.endsWith('\n') ? 1 : 0);
        for (let j = 0; j < after; j++) start = part.value.lastIndexOf('\n', start - 1);
        start++;
      }
      const newline = part.value.indexOf('\n', start);
      const end = newline < 0 ? part.value.length : newline;
      const text = end - start > 4096 ? `${part.value.slice(start, start + 4096)}…` : part.value.slice(start, end);
      out.push({ type, text });
      start = end + 1;
    }
  }
  if (hunk.truncated) out.push({ type: 'gap', text: 'Preview truncated' });
  return out;
}

export function changeStats(change) {
  let added = 0, removed = 0, written = 0;
  // Folded rows need counts only, not a display object for every unchanged line.
  for (const hunk of change.hunks) {
    for (const part of lineDiff(hunk)) {
      if (hunk.overwrite) written += part.count;
      if (part.added) added += part.count;
      if (part.removed) removed += part.count;
    }
  }
  return { added, removed, ...(written ? { written } : {}) };
}

export function editHunks(args) {
  return (Array.isArray(args.edits) ? args.edits : [args]).flatMap(edit => {
    const oldText = edit?.oldText ?? edit?.old_string, newText = edit?.newText ?? edit?.new_string;
    return typeof oldText === 'string' && typeof newText === 'string' ? [{ oldText, newText }] : [];
  });
}

// Extract the partial or complete string value of a JSON key while arguments stream in.
function extractJsonString(raw, key) {
  if (!raw || typeof raw !== 'string') return null;
  const re = new RegExp(`"${key}"\\s*:\\s*"((?:[^"\\\\]|\\\\.)*)`);
  const m = re.exec(raw);
  if (!m) return null;
  // The regex stops before a lone backslash. Don't emit unfinished unicode escapes.
  const body = m[1].replace(/(?<!\\)((?:\\\\)*)\\u[\da-f]{0,3}$/i, '$1');
  try { return JSON.parse(`"${body}"`); } catch { return null; }
}

const previews = new WeakMap();
export function callHunks(call, tool) {
  if (!['edit', 'edit_file', 'write', 'write_file'].includes(call.name) ||
      ['error', 'cancelled'].includes(tool?.status)) return [];
  const a = call.arguments ?? {};
  const done = tool?.status === 'done';
  const output = done ? tool.result?.content?.[0]?.text ?? '' : '';
  const original = tool?.original;
  const previous = previews.get(call);
  if (previous?.output === output && previous.done === done && previous.original === original) return previous.hunks;
  const raw = call.writing ? (call.rawArgs ?? '').slice(0, LIVE_ARGS_LIMIT) : '';
  const partial = call.writing ? { streaming: true, truncated: raw.length < (call.rawArgs?.length ?? 0) }
    : done ? {} : { preview: true };
  let hunks = [];
  if (call.name === 'write' || call.name === 'write_file') {
    const newText = typeof a.content === 'string' ? a.content : extractJsonString(raw, 'content');
    const overwrite = a.mode === 'replace' || output.startsWith('Overwrote ');
    if (newText !== null) hunks = [{ oldText: original ?? null, newText, ...partial, ...(overwrite && original == null ? { overwrite } : {}) }];
  } else {
    hunks = editHunks(a);
    if (call.writing && !hunks.length) {
      const oldText = a.old_string ?? a.oldText ?? extractJsonString(raw, 'old_string') ?? extractJsonString(raw, 'oldText');
      const newText = a.new_string ?? a.newText ?? extractJsonString(raw, 'new_string') ?? extractJsonString(raw, 'newText');
      if (oldText != null || newText != null) hunks = [{ oldText: String(oldText ?? ''), newText: String(newText ?? '') }];
    }
    const matches = Number(/\((\d+) replacements?\)\./.exec(output)?.[1]);
    const repeated = matches > 1 ? `${matches} replacements` : a.replace_all && !matches ? 'Replace all' : '';
    if (original != null && matches > 1 && a.old_string && typeof a.new_string === 'string' &&
        original.length + matches * (a.new_string.length - a.old_string.length) <= 256_000) {
      // Rust replaces literal strings; JS replacement patterns like $& are file contents here.
      hunks = [{ oldText: original, newText: original.replaceAll(a.old_string, () => a.new_string) }];
    } else if (!done || repeated) {
      hunks = hunks.map(h => ({ ...h, ...partial, ...(repeated ? { repeated } : {}) }));
    }
  }
  previews.set(call, { hunks, output, done, original });
  return hunks;
}

export function hunkLabel(hunk) {
  return [hunk.preview || hunk.streaming ? 'Preview' : '', hunk.repeated && `${hunk.repeated} · showing one match`,
    hunk.overwrite && 'Overwrite · original contents unavailable'].filter(Boolean).join(' · ');
}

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
 * to the displayed hunk counts once complete.
 */
export function liveCallStats(call, tool) {
  if (!call || ['error', 'cancelled'].includes(tool?.status)) return null;
  const name = call.name;
  const a = call.arguments ?? {};
  const raw = call.rawArgs ?? '';
  if (name === 'apply_patch') {
    const input = typeof a.input === 'string' ? a.input : (typeof a.patch === 'string' ? a.patch : extractJsonString(raw, 'input'));
    const stats = patchStats(input);
    return (stats.added > 0 || stats.removed > 0) ? stats : null;
  }
  const hunks = callHunks(call, tool);
  if (!hunks.length) return null;
  const stats = changeStats({ hunks });
  return stats.added || stats.removed || stats.written ? stats : null;
}
