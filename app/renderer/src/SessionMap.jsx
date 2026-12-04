// Session Map: clean Perfetto-style damped pan/zoom canvas of first-class session trees.
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Icon } from './Icons.jsx';
import { chosenModel, modelName } from './model-settings.js';
import { buildTreeIndex, computeMapLayout, relativeAge, sessionStateOf } from './session-tree.js';
import {
  allPresenceEntries,
  askConfirm,
  deleteSession,
  isSelfPresence,
  newSession,
  notify,
  openEditSheet,
  openSession,
  openSpawnSheet,
  setMapScope,
  setSideChatOpen,
  stopSession,
  toggleMap,
  totalTeamUnread,
  usePresence,
  useStore,
} from './store.js';

const clamp = (v, min, max) => Math.max(min, Math.min(max, v));

const MODEL_TONES = ['tone-a', 'tone-b', 'tone-c'];
function modelTone(provider, model) {
  const key = `${provider ?? ''}/${model ?? ''}`;
  let h = 0;
  for (let i = 0; i < key.length; i++) h = (h * 31 + key.charCodeAt(i)) >>> 0;
  return MODEL_TONES[h % MODEL_TONES.length];
}

function viewerLabel(viewers, sessionId) {
  if (!viewers?.length) return '';
  const typing = viewers.find(v => v.typing_session === sessionId);
  if (typing) {
    return viewers.length > 1 ? `${typing.name} +${viewers.length - 1} · typing…` : `${typing.name} · typing…`;
  }
  return viewers.length > 1 ? `${viewers[0].name} +${viewers.length - 1}` : viewers[0].name;
}

export function SessionMap() {
  const sessions = useStore(s => s.sessions.filter(x => !x.archived));
  const activeId = useStore(s => s.activeId);
  const scope = useStore(s => s.mapScope);
  const mapFocus = useStore(s => s.mapFocus);
  const providers = useStore(s => s.providers);
  const presence = usePresence();
  const webMode = useStore(s => s.webMode);
  const webVisitor = useStore(s => s.webVisitor);
  const sideChatOpen = useStore(s => s.sideChatOpen);
  const teamUnread = useStore(totalTeamUnread);
  const hasRemoteHost = useStore(s => s.ssh.hosts.some(h => h.status === 'connected'));
  const showTeamBtn = webMode || hasRemoteHost || teamUnread > 0 || sideChatOpen;

  const [mobile, setMobile] = useState(() => window.innerWidth < 768);
  useEffect(() => {
    const update = () => setMobile(window.innerWidth < 768);
    window.addEventListener('resize', update);
    return () => window.removeEventListener('resize', update);
  }, []);

  const viewersBySession = useMemo(() => {
    const map = new Map();
    const selfCtx = { webMode, webVisitor };
    for (const entry of allPresenceEntries({ presence })) {
      if (!entry.session_id || isSelfPresence(entry, selfCtx)) continue;
      if (!map.has(entry.session_id)) map.set(entry.session_id, []);
      map.get(entry.session_id).push(entry);
    }
    return map;
  }, [presence, webMode, webVisitor]);

  const layout = useMemo(
    () => computeMapLayout(sessions, scope, activeId),
    [sessions, scope, activeId],
  );

  const mobileRows = useMemo(() => {
    if (!mobile) return [];
    const index = buildTreeIndex(sessions);
    const currentRoot = activeId ? index.rootOf(activeId) : index.roots[0] ?? null;
    const roots = scope === 'current' && currentRoot ? [currentRoot] : index.roots;
    const rows = [];
    const walk = (s, depth) => {
      rows.push({ session: s, depth });
      for (const child of index.childrenOf.get(s.id) ?? []) walk(child, depth + 1);
    };
    for (const root of roots) walk(root, 0);
    return rows;
  }, [mobile, sessions, scope, activeId]);

  const viewportRef = useRef(null);
  const stageRef = useRef(null);
  const viewRef = useRef({ x: 80, y: 100, k: 0.92 });
  const goalRef = useRef({ x: 80, y: 100, k: 0.92 });
  const dragRef = useRef(null);
  const navTimerRef = useRef(null);
  const rafRef = useRef(0);
  const lastFrameRef = useRef(0);
  const layoutRef = useRef(layout);
  layoutRef.current = layout;

  const applyView = useCallback(() => {
    const stage = stageRef.current;
    if (!stage) return;
    const { x, y, k } = viewRef.current;
    stage.style.transform = `translate3d(${x}px, ${y}px, 0) scale(${k})`;
  }, []);

  // Perfetto-style exponential damping loop that sleeps completely once settled.
  const ensureLoop = useCallback(() => {
    if (rafRef.current) return;
    lastFrameRef.current = performance.now();
    const tick = now => {
      const dt = Math.min(50, now - lastFrameRef.current) / 1000;
      lastFrameRef.current = now;
      const a = 1 - Math.exp(-dt * 18);
      const view = viewRef.current;
      const goal = goalRef.current;
      let moving = false;
      for (const key of ['k', 'x', 'y']) {
        const d = goal[key] - view[key];
        if (Math.abs(d) > (key === 'k' ? 0.0004 : 0.05)) {
          view[key] += d * a;
          moving = true;
        } else {
          view[key] = goal[key];
        }
      }
      applyView();
      if (moving) rafRef.current = requestAnimationFrame(tick);
      else rafRef.current = 0;
    };
    rafRef.current = requestAnimationFrame(tick);
  }, [applyView]);

  useEffect(() => () => {
    if (rafRef.current) cancelAnimationFrame(rafRef.current);
    rafRef.current = 0;
    clearTimeout(navTimerRef.current);
  }, []);

  const setStageRef = useCallback(node => {
    stageRef.current = node;
    if (node) {
      const { x, y, k } = viewRef.current;
      node.style.transform = `translate3d(${x}px, ${y}px, 0) scale(${k})`;
    }
  }, []);

  const markNavigating = useCallback(() => {
    const el = viewportRef.current;
    if (!el) return;
    el.classList.add('navigating');
    clearTimeout(navTimerRef.current);
    navTimerRef.current = setTimeout(() => el.classList.remove('navigating'), 180);
  }, []);

  const fitBox = useCallback((minX, minY, maxX, maxY, immediate = false) => {
    const el = viewportRef.current;
    const vw = el?.clientWidth || 1000;
    const vh = el?.clientHeight || 680;
    const bw = Math.max(280, maxX - minX);
    const bh = Math.max(120, maxY - minY);
    const k = clamp(Math.min((vw - 120) / bw, (vh - 150) / bh), 0.32, 1.05);
    const goal = goalRef.current;
    goal.k = k;
    goal.x = (vw - bw * k) / 2 - minX * k;
    goal.y = (vh - bh * k) / 2 - minY * k + 14;
    if (immediate) {
      Object.assign(viewRef.current, goal);
      applyView();
    } else {
      markNavigating();
      ensureLoop();
    }
  }, [applyView, ensureLoop, markNavigating]);

  const fitBounds = useCallback((immediate = false) => {
    const nodes = layoutRef.current.nodes;
    if (!nodes.length) return;
    fitBox(
      Math.min(...nodes.map(n => n.x)),
      Math.min(...nodes.map(n => n.y)),
      Math.max(...nodes.map(n => n.x + n.w)),
      Math.max(...nodes.map(n => n.y + n.h)),
      immediate,
    );
  }, [fitBox]);

  const focusRoot = useCallback((rootId, immediate = false) => {
    const cluster = layoutRef.current.clusters.find(c => c.rootId === rootId);
    if (!cluster) { fitBounds(immediate); return; }
    fitBox(cluster.x, cluster.y, cluster.x + cluster.w, cluster.y + cluster.h, immediate);
  }, [fitBox, fitBounds]);

  const zoomGoalAt = useCallback((mx, my, factor) => {
    const goal = goalRef.current;
    const k2 = clamp(goal.k * factor, 0.25, 2.8);
    const wx = (mx - goal.x) / goal.k;
    const wy = (my - goal.y) / goal.k;
    goal.k = k2;
    goal.x = mx - wx * k2;
    goal.y = my - wy * k2;
    markNavigating();
    ensureLoop();
  }, [ensureLoop, markNavigating]);

  const zoomDirectAt = useCallback((mx, my, factor) => {
    const view = viewRef.current;
    const k2 = clamp(view.k * factor, 0.25, 2.8);
    const wx = (mx - view.x) / view.k;
    const wy = (my - view.y) / view.k;
    view.k = k2;
    view.x = mx - wx * k2;
    view.y = my - wy * k2;
    Object.assign(goalRef.current, view);
    applyView();
    markNavigating();
  }, [applyView, markNavigating]);

  // Fit on initial mount, when `.map-stage` remounts (empty/mobile -> canvas),
  // and whenever mapFocus / scope explicitly requests a focus.
  const prevHasStageRef = useRef(false);
  const hasStage = layout.nodes.length > 0 && !mobile;
  useEffect(() => {
    const justMounted = hasStage && !prevHasStageRef.current;
    prevHasStageRef.current = hasStage;
    if (!hasStage) return;
    if (mapFocus?.rootId && scope === 'all') focusRoot(mapFocus.rootId, justMounted);
    else fitBounds(justMounted);
  }, [mapFocus?.nonce, mapFocus?.rootId, scope, hasStage, fitBounds, focusRoot]);

  // Non-passive wheel handler for crisp cursor-centred zoom.
  useEffect(() => {
    const el = viewportRef.current;
    if (!el) return;
    const onWheel = e => {
      e.preventDefault();
      let dy = e.deltaY;
      if (e.deltaMode === 1) dy *= 16;
      else if (e.deltaMode === 2) dy *= el.clientHeight;
      const r = el.getBoundingClientRect();
      const factor = Math.exp(-dy * 0.0011);
      if (dragRef.current) zoomDirectAt(e.clientX - r.left, e.clientY - r.top, factor);
      else zoomGoalAt(e.clientX - r.left, e.clientY - r.top, factor);
    };
    el.addEventListener('wheel', onWheel, { passive: false });
    return () => el.removeEventListener('wheel', onWheel);
  }, [zoomDirectAt, zoomGoalAt]);

  // Esc leaves Map back to conversation when no modal/sheet is open.
  useEffect(() => {
    const onKey = e => {
      if (e.key !== 'Escape' || e.defaultPrevented) return;
      if (document.querySelector('.modal, .sheet-backdrop, .popover, .settings-page')) return;
      e.preventDefault();
      toggleMap();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, []);

  const onPointerDown = e => {
    if (e.button !== 0) return;
    if (e.target.closest('.map-node, .map-topbar, .map-team-btn, .map-zoom, .map-empty')) return;
    dragRef.current = { lastX: e.clientX, lastY: e.clientY };
    Object.assign(goalRef.current, viewRef.current);
    viewportRef.current?.classList.add('panning');
    viewportRef.current?.setPointerCapture(e.pointerId);
    markNavigating();
  };

  const onPointerMove = e => {
    const drag = dragRef.current;
    if (!drag) return;
    const view = viewRef.current;
    const goal = goalRef.current;
    view.x = goal.x = view.x + (e.clientX - drag.lastX);
    view.y = goal.y = view.y + (e.clientY - drag.lastY);
    drag.lastX = e.clientX;
    drag.lastY = e.clientY;
    applyView();
    markNavigating();
  };

  const endDrag = () => {
    dragRef.current = null;
    viewportRef.current?.classList.remove('panning');
  };

  const handleRemove = (e, s) => {
    e.stopPropagation();
    const label = s.title || 'New conversation';
    askConfirm({
      title: s.parent_id ? 'Remove child session?' : 'Remove session tree?',
      message: s.parent_id
        ? `Remove "${label}" and any nested child sessions? Its parent session will be notified.`
        : `Remove "${label}" and all of its child sessions?`,
      action: 'Remove',
      run: () => deleteSession(s.id).catch(err => notify(err.message, 'error')),
    });
  };

  const zoomStep = factor => {
    const el = viewportRef.current;
    if (!el) return;
    zoomGoalAt(el.clientWidth / 2, el.clientHeight / 2, factor);
  };

  return (
    <section
      ref={viewportRef}
      className="map-view"
      aria-label="Session Map"
      onPointerDown={onPointerDown}
      onPointerMove={onPointerMove}
      onPointerUp={endDrag}
      onPointerCancel={endDrag}
      onDoubleClick={e => {
        if (!e.target.closest('.map-node, .map-topbar, .map-team-btn, .map-zoom')) fitBounds(false);
      }}
    >
      <div className="map-topbar" role="tablist" aria-label="Map scope">
        <button
          type="button"
          role="tab"
          aria-selected={scope === 'current'}
          className={scope === 'current' ? 'on' : ''}
          onClick={() => setMapScope('current')}
        >
          Current
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={scope === 'all'}
          className={scope === 'all' ? 'on' : ''}
          onClick={() => setMapScope('all')}
        >
          All
        </button>
      </div>
      {showTeamBtn && (
        <button
          type="button"
          className={`map-team-btn ${sideChatOpen ? 'on' : teamUnread > 0 ? 'unread' : ''}`}
          onClick={() => setSideChatOpen(!sideChatOpen, 'team')}
          aria-label="Team Chat"
          aria-pressed={sideChatOpen}
        >
          <Icon name="sideChat" size={14} />
          <span>Team</span>
          {!sideChatOpen && teamUnread > 0 && <span className="side-chat-badge">{teamUnread}</span>}
        </button>
      )}

      {layout.nodes.length === 0 ? (
        <div className="map-empty">
          <Icon name="map" size={28} stroke={1.5} />
          <div className="map-empty-title">No sessions yet</div>
          <button type="button" className="button primary" onClick={newSession}>New session</button>
        </div>
      ) : mobile ? (
        <div className="map-mobile-list" role="list" aria-label="Sessions">
          {mobileRows.map(({ session: s, depth }) => {
            const state = sessionStateOf(s);
            const { model } = chosenModel(providers, s.provider, s.model);
            const mLabel = s.model ? modelName(model, s.model) : (s.provider || 'Default');
            const title = s.title || 'New conversation';
            const viewers = viewersBySession.get(s.id);
            return (
              <button
                key={s.id}
                type="button"
                role="listitem"
                data-session-id={s.id}
                className={`map-mobile-card ${depth === 0 ? 'is-root' : ''} ${s.id === activeId ? 'active-session' : ''} state-${state}`}
                style={{ '--depth': Math.min(depth, 4) }}
                onClick={() => openSession(s.id)}
              >
                <div className="map-node-head">
                  <span className={`tree-dot ${state}`} />
                  <span className="map-node-title">{title}</span>
                  {viewers?.length > 0 && (
                    <span className="map-viewer-inline">
                      <span className="presence-dot" />
                      <span>{viewerLabel(viewers, s.id)}</span>
                    </span>
                  )}
                </div>
                <div className="map-node-foot">
                  <span className={`map-model-chip ${modelTone(s.provider, s.model)}`}>{mLabel}</span>
                  <span className="spacer" />
                  <span className="map-node-age">{relativeAge(s.updated)}</span>
                </div>
              </button>
            );
          })}
        </div>
      ) : (
        <div ref={setStageRef} className="map-stage">
          {scope === 'all' && layout.clusters.map(c => (
            <div
              key={c.rootId}
              className={`map-cluster ${c.rootId === layout.currentRootId ? 'current' : ''}`}
              style={{ left: c.x, top: c.y, width: c.w, height: c.h }}
            />
          ))}

          <svg className="map-edges" aria-hidden="true">
            {layout.edges.map(edge => (
              <g key={edge.id}>
                <path d={edge.d} className={`map-edge-base ${edge.state}`} />
                {edge.state === 'running' && <path d={edge.d} className="map-edge-flow" />}
              </g>
            ))}
          </svg>

          {layout.nodes.map(n => {
            const s = n.session;
            const state = sessionStateOf(s);
            const isRoot = !s.parent_id;
            const { model } = chosenModel(providers, s.provider, s.model);
            const mLabel = s.model ? modelName(model, s.model) : (s.provider || 'Default');
            const title = s.title || 'New conversation';
            const viewers = viewersBySession.get(s.id);
            return (
              <div
                key={s.id}
                role="button"
                tabIndex={0}
                data-session-id={s.id}
                className={`map-node ${isRoot ? 'is-root' : ''} ${s.id === activeId ? 'active-session' : ''} state-${state}`}
                style={{ left: n.x, top: n.y, width: n.w, minHeight: n.h }}
                onClick={() => openSession(s.id)}
                onKeyDown={e => {
                  if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); openSession(s.id); }
                }}
              >
                {viewers?.length > 0 && (
                  <div className="map-viewer-pill" title={viewers.map(v => v.name).join(', ')}>
                    <span className="presence-dot" />
                    <span>{viewerLabel(viewers, s.id)}</span>
                  </div>
                )}
                <div className="map-node-actions">
                  <button
                    type="button"
                    className="map-act-btn"
                    title="Spawn child session"
                    onClick={e => { e.stopPropagation(); openSpawnSheet(s.id, false); }}
                  >
                    + Spawn
                  </button>
                  <button
                    type="button"
                    className="map-act-btn"
                    title="Fork child session"
                    onClick={e => { e.stopPropagation(); openSpawnSheet(s.id, true); }}
                  >
                    Fork
                  </button>
                  <button
                    type="button"
                    className="map-act-btn"
                    title="Edit title"
                    onClick={e => { e.stopPropagation(); openEditSheet(s.id); }}
                  >
                    Edit
                  </button>
                  {s.running ? (
                    <button
                      type="button"
                      className="map-act-btn danger"
                      title="Stop session"
                      onClick={e => { e.stopPropagation(); stopSession(s.id); }}
                    >
                      Stop
                    </button>
                  ) : (
                    <button
                      type="button"
                      className="map-act-btn danger"
                      title="Remove session"
                      onClick={e => handleRemove(e, s)}
                    >
                      Remove
                    </button>
                  )}
                </div>

                <div className="map-node-head">
                  <span className={`tree-dot ${state}`} />
                  <span className="map-node-title" title={title}>{title}</span>
                </div>

                <div className="map-node-foot">
                  <span className={`map-model-chip ${modelTone(s.provider, s.model)}`} title={`${s.provider}/${s.model}`}>
                    {mLabel}
                  </span>
                  <span className="spacer" />
                  <span className="map-node-age">{relativeAge(s.updated)}</span>
                </div>
              </div>
            );
          })}
        </div>
      )}

      {!mobile && (
        <div className="map-zoom" aria-label="Zoom controls">
          <button type="button" aria-label="Zoom out" onClick={() => zoomStep(1 / 1.3)}>−</button>
          <button type="button" onClick={() => fitBounds(false)}>Fit</button>
          <button type="button" aria-label="Zoom in" onClick={() => zoomStep(1.3)}>+</button>
        </div>
      )}
    </section>
  );
}
