// Session Map: clean Perfetto-style damped pan/zoom canvas of first-class session trees.
import { useCallback, useEffect, useMemo, useRef } from 'react';
import { Icon } from './Icons.jsx';
import { chosenModel, modelName } from './model-settings.js';
import { computeMapLayout, relativeAge, sessionStateOf } from './session-tree.js';
import {
  askConfirm,
  deleteSession,
  newSession,
  notify,
  openEditSheet,
  openSession,
  openSpawnSheet,
  setMapScope,
  stopSession,
  toggleMap,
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

export function SessionMap() {
  const sessions = useStore(s => s.sessions.filter(x => !x.archived));
  const activeId = useStore(s => s.activeId);
  const scope = useStore(s => s.mapScope);
  const mapFocus = useStore(s => s.mapFocus);
  const providers = useStore(s => s.providers);

  const layout = useMemo(
    () => computeMapLayout(sessions, scope, activeId),
    [sessions, scope, activeId],
  );

  const viewportRef = useRef(null);
  const stageRef = useRef(null);
  const viewRef = useRef({ x: 80, y: 100, k: 0.92 });
  const goalRef = useRef({ x: 80, y: 100, k: 0.92 });
  const dragRef = useRef(null);
  const navTimerRef = useRef(null);
  const layoutRef = useRef(layout);
  layoutRef.current = layout;

  const applyView = useCallback(() => {
    const stage = stageRef.current;
    if (!stage) return;
    const { x, y, k } = viewRef.current;
    stage.style.transform = `translate3d(${x}px, ${y}px, 0) scale(${k})`;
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
    }
  }, [applyView, markNavigating]);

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
  }, [markNavigating]);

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

  // Perfetto-style exponential damping loop (dt-independent).
  useEffect(() => {
    let raf = 0;
    let last = performance.now();
    const tick = now => {
      const dt = Math.min(50, now - last) / 1000;
      last = now;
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
      if (moving) applyView();
      raf = requestAnimationFrame(tick);
    };
    raf = requestAnimationFrame(tick);
    return () => {
      cancelAnimationFrame(raf);
      clearTimeout(navTimerRef.current);
    };
  }, [applyView]);

  // Fit on initial mount and whenever mapFocus / scope explicitly requests a focus.
  const didInitRef = useRef(false);
  useEffect(() => {
    const immediate = !didInitRef.current;
    didInitRef.current = true;
    if (mapFocus?.rootId && scope === 'all') focusRoot(mapFocus.rootId, immediate);
    else fitBounds(immediate);
  }, [mapFocus?.nonce, mapFocus?.rootId, scope, fitBounds, focusRoot]);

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
    if (e.target.closest('.map-node, .map-topbar, .map-zoom, .map-empty')) return;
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
        if (!e.target.closest('.map-node, .map-topbar, .map-zoom')) fitBounds(false);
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

      {layout.nodes.length === 0 ? (
        <div className="map-empty">
          <Icon name="map" size={28} stroke={1.5} />
          <div className="map-empty-title">No sessions yet</div>
          <button type="button" className="button primary" onClick={newSession}>New session</button>
        </div>
      ) : (
        <div ref={stageRef} className="map-stage">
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
                    title="Edit title and description"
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

                {s.description && (
                  <div className="map-node-desc" title={s.description}>{s.description}</div>
                )}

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
}
