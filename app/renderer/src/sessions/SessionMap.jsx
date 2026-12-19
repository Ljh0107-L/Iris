// Session Map: clean Perfetto-style damped pan/zoom canvas of first-class session trees.
import { memo, useCallback, useEffect, useMemo, useRef } from 'react';
import { Icon } from '../Icons.jsx';
import { chosenModel, modelName } from '../settings/model-settings.js';
import { RunningRim } from './RunningRim.jsx';
import { computeMapLayout, relativeAge, sessionStateOf } from './session-tree.js';
import {
  newSession,
  openRenameSheet,
  openSession,
  requestArchive,
  requestRemove,
  setMapScope,
  toggleMap,
  useStore,
} from '../store.js';

const clamp = (v, min, max) => Math.max(min, Math.min(max, v));

const MODEL_TONES = ['tone-a', 'tone-b', 'tone-c'];
function modelTone(provider, model) {
  const key = `${provider ?? ''}/${model ?? ''}`;
  let h = 0;
  for (let i = 0; i < key.length; i++) h = (h * 31 + key.charCodeAt(i)) >>> 0;
  return MODEL_TONES[h % MODEL_TONES.length];
}

export const SessionMap = memo(function SessionMap() {
  const sessions = useStore(s => s.sessions);
  const activeId = useStore(s => s.activeId);
  const scope = useStore(s => s.mapScope);
  const focusCurrent = useStore(s => s.mapFocusCurrent);
  const providers = useStore(s => s.providers);

  const layout = useMemo(
    () => computeMapLayout(sessions.filter(x => !x.archived), scope, activeId),
    [sessions, scope, activeId],
  );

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
      const dt = clamp(now - lastFrameRef.current, 0, 50) / 1000;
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
    applyView();
  }, [applyView]);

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
    let width = 0;
    let height = 0;
    for (const node of nodes) {
      width = Math.max(width, node.x + node.w);
      height = Math.max(height, node.y + node.h);
    }
    fitBox(0, 0, width, height, immediate);
  }, [fitBox]);

  const focusRoot = useCallback((rootId, immediate = false) => {
    const cluster = layoutRef.current.clusters.find(c => c.rootId === rootId);
    if (!cluster) { fitBounds(immediate); return; }
    fitBox(cluster.x, cluster.y, cluster.x + cluster.w, cluster.y + cluster.h, immediate);
  }, [fitBox, fitBounds]);

  const zoomAt = useCallback((mx, my, factor, direct = false) => {
    const goal = goalRef.current;
    const { x, y, k } = direct ? viewRef.current : goal;
    goal.k = clamp(k * factor, 0.25, 2.8);
    goal.x = mx - (mx - x) / k * goal.k;
    goal.y = my - (my - y) / k * goal.k;
    markNavigating();
    if (direct) {
      Object.assign(viewRef.current, goal);
      applyView();
    } else ensureLoop();
  }, [applyView, ensureLoop, markNavigating]);

  // Fit on mount or a scope change, never on live updates while panning.
  const prevHasStageRef = useRef(false);
  const hasStage = layout.nodes.length > 0;
  useEffect(() => {
    const justMounted = hasStage && !prevHasStageRef.current;
    prevHasStageRef.current = hasStage;
    if (!hasStage) return;
    if (focusCurrent && scope === 'all') focusRoot(layoutRef.current.currentRootId, justMounted);
    else fitBounds(justMounted);
  }, [focusCurrent, scope, hasStage, fitBounds, focusRoot]);
  const selectScope = next => next === scope && !focusCurrent ? fitBounds() : setMapScope(next);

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
      zoomAt(e.clientX - r.left, e.clientY - r.top, factor, !!dragRef.current);
    };
    el.addEventListener('wheel', onWheel, { passive: false });
    return () => el.removeEventListener('wheel', onWheel);
  }, [zoomAt]);

  // Esc leaves Map back to conversation when no modal/sheet is open.
  useEffect(() => {
    const onKey = e => {
      if (e.key !== 'Escape' || e.defaultPrevented || e.isComposing) return;
      if (document.querySelector('[aria-modal="true"], .popover, .sidebar-scrim') || e.target.closest?.('input')) return;
      e.preventDefault();
      toggleMap();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, []);

  const onPointerDown = e => {
    if (e.button !== 0) return;
    if (e.target.closest('.map-node, .map-topbar, .map-zoom, .map-empty')) return;
    if (dragRef.current) return;
    dragRef.current = { id: e.pointerId, lastX: e.clientX, lastY: e.clientY };
    Object.assign(goalRef.current, viewRef.current);
    const el = e.currentTarget;
    el.classList.add('panning');
    el.setPointerCapture(e.pointerId);
    // No React pointermove dispatch or debounce timers when just passing over cards.
    el.addEventListener('pointermove', onPointerMove);
    el.addEventListener('lostpointercapture', () => {
      el.removeEventListener('pointermove', onPointerMove);
      el.classList.remove('panning');
      dragRef.current = null;
    }, { once: true });
  };

  const onPointerMove = e => {
    const drag = dragRef.current;
    if (drag?.id !== e.pointerId) return;
    const view = viewRef.current;
    const goal = goalRef.current;
    view.x = goal.x = view.x + (e.clientX - drag.lastX);
    view.y = goal.y = view.y + (e.clientY - drag.lastY);
    drag.lastX = e.clientX;
    drag.lastY = e.clientY;
    applyView();
  };

  const zoomStep = factor => {
    const el = viewportRef.current;
    if (!el) return;
    zoomAt(el.clientWidth / 2, el.clientHeight / 2, factor);
  };

  return (
    <section
      ref={viewportRef}
      className="map-view"
      aria-label="Session Map"
      onPointerDown={onPointerDown}
      onDoubleClick={e => {
        if (!e.target.closest('.map-node, .map-topbar, .map-zoom')) fitBounds(false);
      }}
    >
      <div className="map-topbar" role="tablist" aria-label="Map scope">
        <button
          type="button"
          role="tab"
          aria-selected={scope === 'current'}
          className={scope === 'current' ? 'on' : ''}
          onClick={() => selectScope('current')}
        >
          Current
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={scope === 'all'}
          className={scope === 'all' ? 'on' : ''}
          onClick={() => selectScope('all')}
        >
          All
        </button>
      </div>
      {layout.nodes.length === 0 ? (
        <div className="map-empty">
          <Icon name="map" size={28} stroke={1.5} />
          <div className="map-empty-title">No sessions yet</div>
          <button type="button" className="button primary" onClick={newSession}>New session</button>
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
            {layout.edges.map(edge => <path key={edge.id} d={edge.d} className="map-edge-base" />)}
          </svg>

          {layout.nodes.map(n => {
            const s = n.session;
            const state = sessionStateOf(s);
            const isRoot = !s.parent_id;
            const { model } = chosenModel(providers, s.provider, s.model);
            const mLabel = s.model ? modelName(model, s.model) : (s.provider || 'Default');
            const title = s.title || 'New conversation';
            return (
              <div
                key={s.id}
                role="button"
                tabIndex={0}
                data-session-id={s.id}
                aria-busy={state === 'running'}
                className={`map-node ${isRoot ? 'is-root' : ''} ${s.id === activeId ? 'active-session' : ''} state-${state}`}
                style={{ left: n.x, top: n.y, width: n.w, minHeight: n.h }}
                onClick={() => openSession(s.id)}
                onKeyDown={e => {
                  // A key pressed on one of the node's own buttons is that button's.
                  if (e.target !== e.currentTarget) return;
                  if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); openSession(s.id); }
                }}
              >
                {state === 'running' && <RunningRim />}
                <div className="map-node-actions">
                  <button type="button" className="map-act-btn" onClick={e => { e.stopPropagation(); openRenameSheet(s.id); }}>Rename</button>
                  <button type="button" className="map-act-btn" onClick={e => { e.stopPropagation(); requestArchive(s.id); }}>Archive</button>
                  <button type="button" className="map-act-btn danger" onClick={e => { e.stopPropagation(); requestRemove(s.id); }}>Remove</button>
                </div>

                <div className="map-node-head">
                  {(state === 'waiting' || state === 'failed') && <span className={`tree-dot ${state}`} />}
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

      <div className="map-zoom" aria-label="Zoom controls">
        <button type="button" aria-label="Zoom out" onClick={() => zoomStep(1 / 1.3)}>−</button>
        <button type="button" onClick={() => fitBounds(false)}>Fit</button>
        <button type="button" aria-label="Zoom in" onClick={() => zoomStep(1.3)}>+</button>
      </div>
    </section>
  );
});
