// Tokenize the whole source, then page the result. A string or comment can
// cross a page boundary; reopen its colour spans without re-lexing the page.
export const PAGE_LINES = 40;

export function codePages(html) {
  const lines = html.split('\n');
  if (lines.length <= PAGE_LINES) return [html];
  const spans = [], pages = [];
  for (let i = 0; i < lines.length; i += PAGE_LINES) {
    const body = lines.slice(i, i + PAGE_LINES).join('\n');
    const prefix = spans.join('');
    for (const [tag] of body.matchAll(/<span class="[^"]*">|<\/span>/g)) {
      if (tag === '</span>') spans.pop();
      else spans.push(tag);
    }
    pages.push(prefix + body + '</span>'.repeat(spans.length));
  }
  return pages;
}

// Bound both many short answers and a handful of unusually large reports.
export function renderCache(limit, entries = 128) {
  const items = new Map();
  let size = 0;
  return {
    get(key) {
      const item = items.get(key);
      if (!item) return;
      items.delete(key);
      items.set(key, item);
      return item.value;
    },
    put(key, value, length = value.length) {
      const cost = length + key.length;
      if (cost > limit || items.has(key)) return;
      items.set(key, { value, cost });
      size += cost;
      while (size > limit || items.size > entries) {
        const oldest = items.keys().next().value;
        size -= items.get(oldest).cost;
        items.delete(oldest);
      }
    },
  };
}
