// A reply that is still being written is kept current a block at a time (Markdown in ui.jsx). Markdown's
// top-level blocks (paragraphs, lists, code fences, tables) are rendered separately, and a block whose source
// did not change keeps its nodes. Open fences grow as plain text until they can be highlighted once.
// Replacing the whole reply on every frame cost more the longer the reply got, dropped any
// selection in it within a frame, and left a few hundred megabytes of discarded nodes behind a long reply.

const ENTITIES = { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' };
export const escapeHtml = text => text.replace(/[&<>"']/g, c => ENTITIES[c]);

const definitions = (token, found = []) => {
  if (token.type === 'def') found.push([token.tag, { href: token.href, title: token.title }]);
  for (const child of token.tokens ?? []) definitions(child, found);
  for (const item of token.items ?? []) definitions(item, found);
  return found;
};

function lex(marked, source, start, links) {
  const lexer = new marked.Lexer(marked.defaults);
  Object.assign(lexer.tokens.links, links);
  const tokens = lexer.lex(source.slice(start)), blocks = [];
  let at = start;
  for (const token of tokens) {
    if (token.type !== 'space') blocks.push({ raw: token.raw, start: at, tokens: Object.assign([token], { links: tokens.links }), definitions: definitions(token) });
    at += token.raw.length;
  }
  return { tokens, blocks };
}

// These rows render independently. Raw HTML can cross row boundaries, images have
// block-scoped loaders, and compound list items may own heading ids or syntax jobs.
// Leave all of those to the ordinary block renderer.
export function streamRows(token) {
  if (token?.type !== 'table' && token?.type !== 'list') return null;
  if (token.raw.includes('<') || token.raw.includes('![')) return null;
  if (token.type === 'table') return token.rows;
  return token.items.every(item => item.tokens.every(t => t.type === 'text')) ? token.items : null;
}

const sameCells = (a, b) => a.length === b.length && a.every((cell, i) => cell.text === b[i].text && cell.align === b[i].align);
const sameItem = (a, b) => a.text === b.text && a.task === b.task && a.checked === b.checked;

// Even when the lexer had to start over, a completed row can keep its DOM.
export function unchangedRows(before, after) {
  const old = streamRows(before), rows = streamRows(after);
  if (!old || !rows || before.type !== after.type) return null;
  const table = after.type === 'table';
  if (table ? !sameCells(before.header, after.header)
    : before.start !== after.start || before.ordered !== after.ordered || before.loose !== after.loose) return null;
  const same = table ? sameCells : sameItem;
  let kept = 0;
  while (kept < old.length && kept < rows.length && (old[kept] === rows[kept] || same(old[kept], rows[kept]))) kept++;
  return kept;
}

// Re-lex only the open line and the delta, with the original table header for GFM
// splitting, padding, alignment and inline parsing. A list's final item can change
// even on a newline (marked trims it); only restart at a definite item boundary.
// Any ambiguity, e.g. a loose list, new block or link definition, takes the normal path.
function growRows(marked, source, previous) {
  const last = previous.blocks.at(-1), token = last?.tokens[0];
  const rows = streamRows(token);
  if (!rows || rows.length < 2 || token.loose || previous.context !== '{}' || source.includes('<')) return;
  const raw = last.raw;
  if (previous.source.slice(last.start) !== raw) return;
  // An earlier opening display formula or reference label might only close now.
  if (last.start && /^ {0,3}(?:\$\$|\\?\[)/m.test(source.slice(0, last.start))) return;
  const line = raw.lastIndexOf('\n', raw.length - 2) + 1;
  const open = raw.slice(line).trimEnd();
  if (!open) return;
  const table = token.type === 'table';
  if (!table && (open !== rows.at(-1).raw || !/^ {0,3}(?:[*+-]|\d{1,9}[.)])[ \t]/.test(open))) return;
  const header = table ? raw.slice(0, raw.indexOf('\n', raw.indexOf('\n') + 1) + 1) : '';
  const tail = header + source.slice(last.start + line);
  const { tokens } = lex(marked, tail, 0, null);
  const fresh = tokens[0];
  if (tokens.length !== 1 || fresh.type !== token.type || fresh.raw !== tail || fresh.loose || Object.keys(tokens.links).length) return;
  const key = table ? 'rows' : 'items';
  const next = { ...token, raw: source.slice(last.start), [key]: rows.slice(0, -1).concat(fresh[key]) };
  const block = { ...last, raw: next.raw, tokens: Object.assign([next], { links: tokens.links }) };
  return { source, context: previous.context, blocks: [...previous.blocks.slice(0, -1), block] };
}

// The reply as blocks: `raw` is a block's source and `tokens` what to render it from. `context` is whatever
// else the rendering depends on; when it changes, nothing rendered before can be kept.
//
// `previous` is what this returned for the reply a moment ago. When the reply only grew, the blocks before
// its last two are taken from there as they are and only the end is read again, so the work per frame does
// not grow with the reply. The last two, because new text can still change them: it continues the last
// block, or joins it to the one before (a second item after a blank line belongs to the list above it).
function parseBlocks(marked, text, previous) {
  const source = (text ?? '').replace(/\r\n?/g, '\n');
  const growing = previous?.source != null && previous.context !== 'whole' && source.startsWith(previous.source);
  if (growing) {
    const extended = growRows(marked, source, previous);
    if (extended) return extended;
  }
  if (growing && previous.blocks.length > 2) {
    const kept = previous.blocks.slice(0, -2), links = Object.create(null);
    for (const block of kept) for (const [tag, link] of block.definitions) links[tag] ??= link;
    const { tokens, blocks } = lex(marked, source, previous.blocks.at(-2).start, links);
    // A link reference ([text][1]) is resolved by a definition anywhere in the reply, and raw HTML can open
    // in one block and close in a later one: either arriving now means reading the reply from the start.
    if (JSON.stringify(tokens.links) === previous.context && !tokens.some(token => token.type === 'html')) return { source, context: previous.context, blocks: [...kept, ...blocks] };
  }
  const { tokens, blocks } = lex(marked, source, 0, null);
  if (tokens.some(token => token.type === 'html')) return { source, context: 'whole', blocks: [{ raw: source, start: 0, tokens, definitions: [] }] };
  return { source, context: JSON.stringify(tokens.links), blocks };
}

// Marked supplies the exact code text (including de-indentation), but not whether the fence closed.
// Only a standalone trailing fence can grow in place. Match marked's closing line, including the
// optional newline the lexer attaches to the previous token, and require the full opening marker.
export function markdownBlocks(marked, text, previous, streaming = false) {
  const next = parseBlocks(marked, text, previous);
  const last = next.blocks.at(-1)?.tokens[0];
  if (streaming && next.context !== 'whole' && last?.type === 'code') {
    const marker = /^ {0,3}(`{3,}|~{3,})/.exec(last.raw)?.[1];
    const closing = /\n {0,3}([`~]{3,}) *\n?$/.exec(last.raw)?.[1];
    if (marker && !closing?.startsWith(marker)) last.streaming = true;
  }
  return next;
}

// marked's GFM inlineText regex begins with `^([`~]+|[^`~])`, mixing backticks and tildes in one
// character class. An unmatched `~` immediately before an inline code span (`~`42 ms``) then
// greedily swallows the opening backtick and flips every subsequent codespan in the paragraph.
// Splitting the leading alternation into `^(`+|~+|[^`~])` fixes both static and streaming lexing.
const patchedInlineTextRules = new WeakMap();
export const tildeCodeFixExtension = {
  tokenizer: {
    inlineText(src) {
      const original = this.rules.inline.text;
      let rule = patchedInlineTextRules.get(original);
      if (!rule) {
        const source = original.source.replace('^([`~]+|[^`~])', '^(`+|~+|[^`~])');
        rule = source === original.source ? original : new RegExp(source, original.flags);
        patchedInlineTextRules.set(original, rule);
      }
      const cap = rule.exec(src);
      if (cap) {
        return { type: 'text', raw: cap[0], text: cap[0], escaped: this.lexer.state.inRawBlock };
      }
    },
  },
};

/** Heuristic for whether a GFM table benefits from breaking out wider than the prose column. */
export function isWideTable(token) {
  const cols = token?.header?.length ?? 0;
  if (cols >= 6) return true;
  if (cols < 3) return false;
  const cellWidth = cell => {
    const plain = String(cell?.text ?? '').replace(/\[([^\]]+)\]\([^)]*\)/g, '$1').replace(/[`*_~]/g, '').trim();
    let width = 0;
    for (const ch of plain) width += /[\u3000-\u9fff\uf900-\uffef]/.test(ch) ? 1.7 : 1;
    return width;
  };
  const sample = [token.header, ...(token.rows ?? []).slice(0, 20)];
  const threshold = cols === 3 ? 75 : cols === 4 ? 70 : 55;
  return sample.some(row => row.reduce((sum, cell) => sum + cellWidth(cell), 0) >= threshold);
}

// A newline after a closing fence may change raw without changing the rendered code. Conversely,
// ending the stream with an unclosed fence changes the highlighting without changing raw.
function sameBlock(a, b) {
  if (a === b) return true;
  const left = a.tokens[0], right = b.tokens[0];
  if (a.tokens.length === 1 && b.tokens.length === 1 && left.type === 'code' && right.type === 'code') {
    return left.streaming === right.streaming && left.lang === right.lang && left.text === right.text;
  }
  // A space after "[x]" creates a task even if marked trims it out of raw.
  if (left.type === 'list' && right.type === 'list' && !sameItem(left.items.at(-1), right.items.at(-1))) return false;
  return a.raw === b.raw;
}

// How many leading blocks of `previous` are still what the reply says.
export function unchangedBlocks(previous, next) {
  if (previous.context !== next.context) return 0;
  let kept = 0;
  while (kept < previous.blocks.length && kept < next.blocks.length && sameBlock(previous.blocks[kept], next.blocks[kept])) kept++;
  return kept;
}
