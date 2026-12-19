// Session tree indexing and deterministic horizontal tree layout for Session Map.

export const NODE_W = 276;
export const NODE_H = 108;
export const X_GAP = 86;
export const Y_GAP = 24;
export const CLUSTER_GAP = 72;

/** Builds lookup tables for the first-class session tree. */
export function buildTreeIndex(sessions) {
  const byId = new Map();
  for (const s of sessions) byId.set(s.id, s);

  const childrenMap = new Map();
  const roots = [];
  for (const s of sessions) {
    const pid = s.parent_id;
    if (pid && byId.has(pid) && pid !== s.id) {
      let kids = childrenMap.get(pid);
      if (!kids) { kids = []; childrenMap.set(pid, kids); }
      kids.push(s);
    } else {
      roots.push(s);
    }
  }
  // Keep children in creation order (oldest at top, newest at bottom) so the tree does not jump while streaming.
  for (const kids of childrenMap.values()) {
    kids.sort((a, b) => (a.created ?? 0) - (b.created ?? 0) || a.id.localeCompare(b.id));
  }

  const childrenOf = id => childrenMap.get(id) ?? [];

  const rootOf = id => traceParents(id);
  const pathTo = id => {
    const chain = [];
    traceParents(id, chain);
    return chain.reverse();
  };

  function traceParents(id, chain) {
    let cur = byId.get(id);
    const seen = new Set();
    while (cur && !seen.has(cur.id)) {
      chain?.push(cur);
      const parent = cur.parent_id && byId.get(cur.parent_id);
      if (!parent) break;
      seen.add(cur.id);
      cur = parent;
    }
    return cur ?? null;
  }

  const subtree = rootId => {
    const seen = new Set();
    const stack = [rootId];
    while (stack.length) {
      const session = byId.get(stack.pop());
      if (!session || seen.has(session)) continue;
      seen.add(session);
      const kids = childrenOf(session.id);
      for (let i = kids.length - 1; i >= 0; i--) stack.push(kids[i].id);
    }
    return seen;
  };

  const subtreeIds = rootId => Array.from(subtree(rootId), s => s.id);
  const subtreeStats = rootId => {
    const tree = subtree(rootId);
    let running = 0;
    let waiting = 0;
    let failed = 0;
    let latestUpdated = 0;
    for (const s of tree) {
      if (s.running) running += 1;
      if (s.waiting) waiting += 1;
      if (s.failed) failed += 1;
      latestUpdated = Math.max(latestUpdated, s.updated ?? 0);
    }
    return { count: tree.size, running, waiting, failed, latestUpdated };
  };

  return { byId, childrenOf, roots, rootOf, pathTo, subtreeIds, subtreeStats };
}

/** Computes node positions, edges, and cluster boxes for the Map canvas. */
export function computeMapLayout(sessions, scope, activeId) {
  const index = buildTreeIndex(sessions);
  const currentRoot = (activeId && index.rootOf(activeId)) || index.roots[0] || null;
  const shownRoots = scope === 'current'
    ? (currentRoot ? [currentRoot] : [])
    : index.roots;

  const nodes = [];
  const clusters = [];
  const posById = new Map();
  let cursorY = 0;

  for (const root of shownRoots) {
    let maxX = 0;
    let maxY = cursorY;
    let leafY = cursorY;
    const seen = new Set();

    const place = (id, depth) => {
      if (seen.has(id)) return leafY;
      seen.add(id);
      const session = index.byId.get(id);
      if (!session) return leafY;
      const kids = index.childrenOf(id);
      let y;
      if (!kids.length) {
        y = leafY;
        leafY += NODE_H + Y_GAP;
      } else {
        const ys = kids.map(k => place(k.id, depth + 1));
        y = (ys[0] + ys[ys.length - 1]) / 2;
      }
      const node = {
        session,
        x: depth * (NODE_W + X_GAP),
        y,
        w: NODE_W,
        h: NODE_H,
        depth,
        rootId: root.id,
      };
      nodes.push(node);
      posById.set(id, node);
      maxX = Math.max(maxX, node.x + node.w);
      maxY = Math.max(maxY, node.y + node.h);
      return y;
    };

    place(root.id, 0);
    // Each tree starts at x=0 and its first leaf sits at cursorY.
    clusters.push({
      rootId: root.id,
      x: -22,
      y: cursorY - 22,
      w: maxX + 44,
      h: maxY - cursorY + 44,
    });
    cursorY = maxY + CLUSTER_GAP;
  }

  const edges = [];
  for (const n of nodes) {
    const pid = n.session.parent_id;
    const p = pid && posById.get(pid);
    if (!p) continue;
    const x1 = p.x + p.w;
    const y1 = p.y + p.h / 2;
    const x2 = n.x;
    const y2 = n.y + n.h / 2;
    const dx = Math.max(40, (x2 - x1) * 0.52);
    const d = `M ${x1} ${y1} C ${x1 + dx} ${y1}, ${x2 - dx} ${y2}, ${x2} ${y2}`;
    edges.push({ id: `${pid}->${n.session.id}`, d, fromId: pid, toId: n.session.id });
  }

  return { nodes, edges, clusters, currentRootId: currentRoot?.id ?? null };
}

/** What the Archived chats page lists: every archived tree once, under its topmost archived session, the
    most recently used first. `count` is how many sessions the row stands for. */
export function archivedRoots(sessions) {
  const index = buildTreeIndex(sessions.filter(s => s.archived));
  return index.roots
    .map(session => {
      const stats = index.subtreeStats(session.id);
      return { session, count: stats.count, updated: stats.latestUpdated };
    })
    .sort((a, b) => b.updated - a.updated || a.session.id.localeCompare(b.session.id));
}

export function sessionStateOf(s) {
  if (!s) return 'idle';
  if (s.waiting) return 'waiting';
  if (s.running) return 'running';
  if (s.failed) return 'failed';
  return 'idle';
}

export function relativeAge(ts) {
  if (!ts) return '';
  const sec = Math.max(0, Math.floor((Date.now() - ts) / 1000));
  if (sec < 60) return 'just now';
  if (sec < 3600) return `${Math.floor(sec / 60)}m`;
  if (sec < 86400) return `${Math.floor(sec / 3600)}h`;
  return `${Math.floor(sec / 86400)}d`;
}

/** The day something last happened, as a list says it: Today, Yesterday, or the date. */
export function dayLabel(ts, now = Date.now()) {
  if (!ts) return '';
  const day = value => { const d = new Date(value); return new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime(); };
  const days = Math.round((day(now) - day(ts)) / 86400000);
  if (days <= 0) return 'Today';
  if (days === 1) return 'Yesterday';
  const then = new Date(ts);
  return then.toLocaleDateString('en-US', { month: 'short', day: 'numeric', ...(then.getFullYear() === new Date(now).getFullYear() ? {} : { year: 'numeric' }) });
}

/** `next` with every conversation that has not changed kept as the object it was, and `previous` itself if
    none has: what draws a conversation then knows it need not draw it again. */
export function sameSessions(previous, next) {
  let before;
  let same = previous.length === next.length;
  const list = next.map((session, at) => {
    let old = previous[at];
    if (old?.id !== session.id) {
      // Only a change of order or membership needs an index.
      before ??= new Map(previous.map(s => [s.id, s]));
      old = before.get(session.id);
    }
    const kept = old === session || (old && JSON.stringify(old) === JSON.stringify(session)) ? old : session;
    if (kept !== previous[at]) same = false;
    return kept;
  });
  return same ? previous : list;
}
