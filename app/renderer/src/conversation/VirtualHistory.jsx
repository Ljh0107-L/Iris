import { useCallback, useEffect, useImperativeHandle, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { flushSync } from 'react-dom';

const VIRTUALIZE_OVER = 30;
const INITIAL_WINDOW = 12;
const PAGE_SIZE = 24;
const GROUP_OVER = PAGE_SIZE * 8;
const estimateHeight = kind => kind === 'text' ? 160 : 70;
const bottomWindow = (items, keyOf) => new Set(items.slice(-INITIAL_WINDOW).map(item => keyOf(item.key)));

// Keep lightweight height placeholders, mounting Markdown, diffs and tool cards only near the
// viewport. One persistent IntersectionObserver and one persistent ResizeObserver serve the whole
// history; measured heights survive scrolling away without forcing re-renders on every frame.
export function VirtualHistory({ ref, items, prefix, keyOf, scroller, renderItem, onRowResize }) {
  const ioRef = useRef(null);
  const roRef = useRef(null);
  const nodes = useRef(new Map());
  const observedRo = useRef(new Set());
  const heights = useRef(new Map());
  const refs = useRef(new Map());
  const rowResizeRef = useRef(onRowResize);
  rowResizeRef.current = onRowResize;

  const [visible, setVisible] = useState(() => bottomWindow(items, keyOf));

  // Cold open: once items arrive for an initially empty list, seed the bottom window immediately
  // so frame 1 paints real rows instead of estimated-height placeholders.
  const effectiveVisible = visible.size ? visible : bottomWindow(items, keyOf);
  const virtual = items.length > VIRTUALIZE_OVER;

  // Measured heights outlive a page, but not a compacted/rewound history.
  useEffect(() => {
    if (heights.current.size <= items.length + PAGE_SIZE) return;
    const keep = new Set(items.map(item => keyOf(item.key)));
    for (const key of heights.current.keys()) if (!keep.has(key)) heights.current.delete(key);
  }, [items.length, keyOf]);

  // Find knows the logical block, which might share a spacer with 23 others.
  // Reveal it before the caller scrolls and applies the highlight.
  useImperativeHandle(ref, () => id => {
    const key = keyOf(id);
    if (!nodes.current.has(key)) flushSync(() => setVisible(old => new Set(old).add(key)));
    return nodes.current.get(key);
  }, [keyOf]);

  useEffect(() => {
    const io = new IntersectionObserver(entries => {
      setVisible(previous => {
        const next = new Set([...previous].filter(key => nodes.current.has(key)));
        for (const entry of entries) {
          const key = entry.target.dataset.rowKey;
          if (nodes.current.get(key) !== entry.target) continue;
          if (entry.isIntersecting) next.add(key); else next.delete(key);
        }
        return next.size === previous.size && [...next].every(key => previous.has(key)) ? previous : next;
      });
    }, { root: scroller.current, rootMargin: '900px 0px' });
    ioRef.current = io;
    for (const node of nodes.current.values()) io.observe(node);
    return () => { ioRef.current = null; io.disconnect(); };
  }, [scroller]);

  const measure = useCallback((node, height = node.getBoundingClientRect().height) => {
    const key = node.dataset.rowKey;
    if (!(height >= 0) || nodes.current.get(key) !== node || heights.current.get(key) === height) return false;
    heights.current.set(key, height);
    return true;
  }, []);

  // One persistent ResizeObserver (never torn down when `items` updates during streaming).
  useLayoutEffect(() => {
    const ro = new ResizeObserver(entries => {
      let changed = false;
      for (const entry of entries) {
        const node = entry.target;
        if (node.dataset.mounted === 'true' && measure(node, entry.borderBoxSize?.[0]?.blockSize)) changed = true;
      }
      // All rows have already moved. Restore the reading anchor once, not once per delta.
      if (changed) rowResizeRef.current?.();
    });
    roRef.current = ro;
    return () => { roRef.current = null; observedRo.current.clear(); ro.disconnect(); };
  }, [measure]);

  // Measure only newly mounted rows before paint and keep ResizeObserver subscriptions in sync.
  useLayoutEffect(() => {
    const ro = roRef.current;
    let changed = false;
    for (const node of observedRo.current) {
      if (node.dataset.mounted !== 'true') {
        ro.unobserve(node);
        observedRo.current.delete(node);
        changed = true;
      }
    }
    for (const key of virtual ? effectiveVisible : nodes.current.keys()) {
      const node = nodes.current.get(key);
      if (!node || observedRo.current.has(node)) continue;
      // Even an exact cached height can briefly collapse before a child layout effect runs.
      measure(node);
      changed = true;
      ro.observe(node);
      observedRo.current.add(node);
    }
    if (changed) rowResizeRef.current?.();
  }, [items, effectiveVisible, virtual, measure]);

  const bind = key => {
    if (!refs.current.has(key)) refs.current.set(key, function attach(node) {
      const previous = nodes.current.get(key);
      if (previous) {
        ioRef.current?.unobserve(previous);
        if (observedRo.current.delete(previous)) roRef.current?.unobserve(previous);
      }
      if (node) {
        // React may reattach the same callback after a Strict Mode cleanup.
        refs.current.set(key, attach);
        nodes.current.set(key, node);
        ioRef.current?.observe(node);
      } else {
        nodes.current.delete(key);
        // A measured row can fold back into a shared spacer and return.
        refs.current.delete(key);
      }
    });
    return refs.current.get(key);
  };

  const row = (item, key = keyOf(item.key)) => {
    const active = effectiveVisible.has(key);
    const mounted = !virtual || active;
    return <div key={key} className="history-virtual-row" data-row-key={key} data-history-key={item.key} data-block-kind={item.kind} data-mounted={mounted}
      ref={bind(key)}
      style={mounted ? undefined : { height: heights.current.get(key) ?? estimateHeight(item.kind) }}>
      {mounted ? renderItem(item, active) : null}
    </div>;
  };
  // A command can emit new output every frame, changing renderItem even
  // though the thousands of off-screen placeholders have not moved.
  const slots = useMemo(() => {
    if (!virtual) return null;
    const mounted = [];
    const placeholders = [];
    for (let start = 0; start < prefix.length; start += PAGE_SIZE) {
      const end = Math.min(start + PAGE_SIZE, prefix.length);
      const page = `page:${start}`;
      // Expand an approaching page into individual placeholders. Only rows
      // actually in the observer's margin will then mount expensive content.
      if (prefix.length > GROUP_OVER && end < prefix.length && !effectiveVisible.has(page)) {
        let height = 0, near = false;
        for (let i = start; i < end; i++) {
          const key = keyOf(prefix[i].key);
          if (effectiveVisible.has(key)) { near = true; break; }
          height += heights.current.get(key) ?? estimateHeight(prefix[i].kind);
        }
        if (!near) {
          placeholders.push(<div key={page} ref={bind(page)} className="history-virtual-row" data-row-key={page}
            data-mounted="false" style={{ height }} />);
          continue;
        }
      }
      for (let i = start; i < end; i++) {
        const key = keyOf(prefix[i].key);
        if (effectiveVisible.has(key)) {
          mounted.push([placeholders.length, i]);
          placeholders.push(null);
        } else placeholders.push(row(prefix[i], key));
      }
    }
    return { mounted, placeholders };
  }, [prefix, effectiveVisible, virtual, keyOf]);
  const history = useMemo(() => {
    if (!slots) return prefix.map(item => row(item));
    const rows = slots.placeholders.slice();
    for (const [slot, index] of slots.mounted) rows[slot] = row(prefix[index]);
    return rows;
  }, [prefix, slots, renderItem, effectiveVisible, keyOf]);
  // Keep the arrays flat so a row crossing the commit boundary retains its DOM node.
  return history.concat(items.slice(prefix.length).map(item => row(item)));
}
