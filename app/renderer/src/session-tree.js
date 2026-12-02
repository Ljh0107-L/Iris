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

  const rootOf = id => {
    let cur = byId.get(id);
    const seen = new Set();
    while (cur && cur.parent_id && byId.has(cur.parent_id) && !seen.has(cur.id)) {
      seen.add(cur.id);
      cur = byId.get(cur.parent_id);
    }
    return cur ?? null;
  };

  const pathTo = id => {
    const chain = [];
    let cur = byId.get(id);
    const seen = new Set();
    while (cur && !seen.has(cur.id)) {
      seen.add(cur.id);
      chain.unshift(cur);
      cur = cur.parent_id && byId.has(cur.parent_id) ? byId.get(cur.parent_id) : null;
    }
    return chain;
  };

  const subtreeIds = rootId => {
    const out = [];
    const seen = new Set();
    const walk = id => {
      if (seen.has(id) || !byId.has(id)) return;
      seen.add(id);
      out.push(id);
      for (const kid of childrenOf(id)) walk(kid.id);
    };
    walk(rootId);
    return out;
  };

  const subtreeStats = rootId => {
    const ids = subtreeIds(rootId);
    let running = 0;
    let waiting = 0;
    let failed = 0;
    let latestUpdated = 0;
    for (const id of ids) {
      const s = byId.get(id);
      if (!s) continue;
      if (s.running) running += 1;
      if (s.waiting) waiting += 1;
      if (s.failed) failed += 1;
      if ((s.updated ?? 0) > latestUpdated) latestUpdated = s.updated ?? 0;
    }
    return { count: ids.length, running, waiting, failed, latestUpdated };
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
  let cursorY = 0;

  for (const root of shownRoots) {
    const treeNodes = [];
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
      treeNodes.push({
        session,
        x: depth * (NODE_W + X_GAP),
        y,
        w: NODE_W,
        h: NODE_H,
        depth,
        rootId: root.id,
      });
      return y;
    };

    place(root.id, 0);
    if (!treeNodes.length) continue;

    const minX = Math.min(...treeNodes.map(n => n.x));
    const minY = Math.min(...treeNodes.map(n => n.y));
    const maxX = Math.max(...treeNodes.map(n => n.x + n.w));
    const maxY = Math.max(...treeNodes.map(n => n.y + n.h));
    nodes.push(...treeNodes);
    clusters.push({
      rootId: root.id,
      x: minX - 22,
      y: minY - 22,
      w: maxX - minX + 44,
      h: maxY - minY + 44,
    });
    cursorY = maxY + CLUSTER_GAP;
  }

  const posById = new Map(nodes.map(n => [n.session.id, n]));
  const edges = [];
  for (const n of nodes) {
    const pid = n.session.parent_id;
    if (!pid || !posById.has(pid)) continue;
    const p = posById.get(pid);
    const x1 = p.x + p.w;
    const y1 = p.y + p.h / 2;
    const x2 = n.x;
    const y2 = n.y + n.h / 2;
    const dx = Math.max(40, (x2 - x1) * 0.52);
    const d = `M ${x1} ${y1} C ${x1 + dx} ${y1}, ${x2 - dx} ${y2}, ${x2} ${y2}`;
    const state = n.session.running ? 'running'
      : n.session.waiting ? 'waiting'
      : n.session.failed ? 'failed'
      : 'idle';
    edges.push({ id: `${pid}->${n.session.id}`, d, state, fromId: pid, toId: n.session.id });
  }

  return { nodes, edges, clusters, currentRootId: currentRoot?.id ?? null };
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
