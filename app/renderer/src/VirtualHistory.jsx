import { useEffect, useLayoutEffect, useRef, useState } from 'react';

const VIRTUALIZE_OVER = 30;
const INITIAL_WINDOW = 12;
const estimateHeight = item => (item.kind === 'text' ? 160 : 70);

// Keep lightweight height placeholders, mounting Markdown, diffs and tool cards only near the
// viewport. One persistent IntersectionObserver and one persistent ResizeObserver serve the whole
// history; measured heights survive scrolling away without forcing re-renders on every frame.
export function VirtualHistory({ items, scroller, renderItem, onRowResize }) {
  const ioRef = useRef(null);
  const roRef = useRef(null);
  const nodes = useRef(new Map());
  const observedRo = useRef(new Set());
  const heights = useRef(new Map());
  const kinds = useRef(new Map());
  const refs = useRef(new Map());
  const rowResizeRef = useRef(onRowResize);
  rowResizeRef.current = onRowResize;

  const [visible, setVisible] = useState(() => new Set(items.slice(-INITIAL_WINDOW).map(item => item.key)));

  // Cold open: once items arrive for an initially empty list, seed the bottom window immediately
  // so frame 1 paints real rows instead of estimated-height placeholders.
  const prevLen = useRef(items.length);
  const effectiveVisible = visible.size === 0 && items.length > 0
    ? new Set(items.slice(-INITIAL_WINDOW).map(item => item.key))
    : visible;
  useEffect(() => {
    if (prevLen.current === 0 && items.length > 0 && visible.size === 0) {
      setVisible(new Set(items.slice(-INITIAL_WINDOW).map(item => item.key)));
    }
    prevLen.current = items.length;
  }, [items, visible.size]);

  useEffect(() => {
    const io = new IntersectionObserver(entries => {
      setVisible(previous => {
        const next = new Set(previous);
        for (const entry of entries) {
          const key = entry.target.dataset.historyKey;
          if (entry.isIntersecting) next.add(key); else next.delete(key);
        }
        return next.size === previous.size && [...next].every(key => previous.has(key)) ? previous : next;
      });
    }, { root: scroller.current, rootMargin: '900px 0px' });
    ioRef.current = io;
    for (const node of nodes.current.values()) io.observe(node);
    return () => { ioRef.current = null; io.disconnect(); };
  }, [scroller]);

  // One persistent ResizeObserver (never torn down when `items` updates during streaming).
  useEffect(() => {
    const ro = new ResizeObserver(entries => {
      for (const entry of entries) {
        const node = entry.target;
        if (node.dataset.mounted !== 'true') continue;
        const key = node.dataset.historyKey;
        const next = entry.borderBoxSize?.[0]?.blockSize ?? node.getBoundingClientRect().height;
        if (!(next >= 0)) continue;
        const prev = heights.current.get(key) ?? (kinds.current.get(key) === 'text' ? 160 : 70);
        if (Math.abs(next - prev) > 0.5) {
          heights.current.set(key, next);
          rowResizeRef.current?.(next - prev, node.offsetTop, key);
        }
      }
    });
    roRef.current = ro;
    for (const [key, node] of nodes.current) {
      if (node.dataset.mounted === 'true') { ro.observe(node); observedRo.current.add(key); }
    }
    return () => { roRef.current = null; observedRo.current.clear(); ro.disconnect(); };
  }, []);

  // Measure only newly mounted rows before paint and keep ResizeObserver subscriptions in sync.
  useLayoutEffect(() => {
    const ro = roRef.current;
    for (const [key, node] of nodes.current) {
      const mounted = node.dataset.mounted === 'true';
      if (mounted) {
        if (!heights.current.has(key)) {
          const est = kinds.current.get(key) === 'text' ? 160 : 70;
          const real = node.getBoundingClientRect().height;
          heights.current.set(key, real);
          if (Math.abs(real - est) > 0.5) rowResizeRef.current?.(real - est, node.offsetTop, key);
        }
        if (ro && !observedRo.current.has(key)) { ro.observe(node); observedRo.current.add(key); }
      } else if (ro && observedRo.current.has(key)) {
        ro.unobserve(node);
        observedRo.current.delete(key);
      }
    }
  }, [items.length, visible]);

  useEffect(() => {
    const keys = new Set(items.map(item => item.key));
    for (const key of heights.current.keys()) {
      if (!keys.has(key)) {
        heights.current.delete(key);
        kinds.current.delete(key);
        refs.current.delete(key);
      }
    }
  }, [items]);

  const bind = key => {
    if (!refs.current.has(key)) refs.current.set(key, node => {
      const previous = nodes.current.get(key);
      if (previous) {
        ioRef.current?.unobserve(previous);
        if (observedRo.current.delete(key)) roRef.current?.unobserve(previous);
      }
      if (node) {
        nodes.current.set(key, node);
        ioRef.current?.observe(node);
      } else {
        nodes.current.delete(key);
      }
    });
    return refs.current.get(key);
  };

  return items.map(item => {
    kinds.current.set(item.key, item.kind);
    const active = effectiveVisible.has(item.key);
    const mounted = items.length <= VIRTUALIZE_OVER || active;
    return <div key={item.key} className="history-virtual-row" data-history-key={item.key} data-block-kind={item.kind} data-mounted={mounted}
      ref={bind(item.key)}
      style={mounted ? undefined : { height: heights.current.get(item.key) ?? estimateHeight(item) }}>
      {mounted ? renderItem(item, active) : null}
    </div>;
  });
}
