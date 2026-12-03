// Multi-user async Requests canvas: unified Map-style pan/zoom board for both
// Mine and Everyone, with Bézier flow edges, truthful Paused indicators, and a
// clean slide-over detail drawer.
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Icon } from './Icons.jsx';
import { relativeAge } from './session-tree.js';
import {
  currentUserName,
  dismissRequest,
  jumpToRequestMessage,
  loadRequests,
  markRequestDone,
  markRequestRead,
  notify,
  resumeRequest,
  setRequestsFilter,
  setRequestsHost,
  setRequestsScope,
  setSideChatOpen,
  sidebarShown,
  toggleRequests,
  totalTeamUnread,
  useStore,
} from './store.js';

const clamp = (v, min, max) => Math.max(min, Math.min(max, v));

const RANK = { running: 0, paused: 1, done: 2, cancelled: 3 };

function dotClass(status) {
  if (status === 'done') return 'req-dot done';
  if (status === 'paused') return 'req-dot paused';
  if (status === 'cancelled') return 'req-dot cancelled';
  return 'req-dot running';
}

function hostLabelOf(req) {
  return req.host || 'This Mac';
}

/** Deterministic two-column cluster graph: person node -> Bézier edges -> request cards. */
function computeRequestsGraph(items, currentUser, scope) {
  const clusters = [];
  const personNodes = [];
  const reqNodes = [];
  const edges = [];

  const PX = 0, PW = 224, PH = 90;
  const RX = 312, RW = 380, RH = 148;
  const ROW_GAP = 18, CLUSTER_GAP = 32, PAD = 20;

  const peopleSet = new Set();
  for (const r of items) peopleSet.add(r.requester || 'Owner');
  const people = scope === 'mine'
    ? [currentUser]
    : [currentUser, ...[...peopleSet].filter(p => p !== currentUser).sort((a, b) => a.localeCompare(b))];

  let yCursor = 0;
  for (const name of people) {
    const list = items
      .filter(r => (r.requester || 'Owner') === name)
      .sort((a, b) => (RANK[a.status] ?? 9) - (RANK[b.status] ?? 9) || (b.updated_at ?? 0) - (a.updated_at ?? 0));
    if (!list.length) continue;

    const totalH = list.length * RH + (list.length - 1) * ROW_GAP;
    const py = yCursor + Math.max(0, (totalH - PH) / 2);
    const isMe = name === currentUser;
    clusters.push({
      id: name,
      isMe,
      x: PX - PAD,
      y: yCursor - PAD,
      w: RX + RW - PX + PAD * 2,
      h: Math.max(totalH, PH) + PAD * 2,
    });

    const runC = list.filter(r => r.status === 'running').length;
    const pauseC = list.filter(r => r.status === 'paused').length;
    const doneC = list.filter(r => r.status === 'done').length;
    const sub = [
      runC ? `${runC} running` : '',
      pauseC ? `${pauseC} paused` : '',
      doneC ? `${doneC} done` : '',
    ].filter(Boolean).join(' · ') || `${list.length} requests`;

    personNodes.push({ name, isMe, x: PX, y: py, w: PW, h: PH, sub });

    list.forEach((req, idx) => {
      const ry = yCursor + idx * (RH + ROW_GAP);
      reqNodes.push({ req, x: RX, y: ry, w: RW, h: RH });
      const x1 = PX + PW;
      const y1 = py + PH / 2;
      const x2 = RX;
      const y2 = ry + RH / 2;
      const mx = (x1 + x2) / 2;
      edges.push({
        id: `${name}-${req.id}`,
        status: req.status,
        d: `M ${x1} ${y1} C ${mx} ${y1}, ${mx} ${y2}, ${x2} ${y2}`,
      });
    });

    yCursor += Math.max(totalH, PH) + PAD * 2 + CLUSTER_GAP;
  }

  return { clusters, personNodes, reqNodes, edges };
}

export function RequestsView() {
  const requests = useStore(s => s.requests);
  const scope = useStore(s => s.requestsScope);
  const filter = useStore(s => s.requestsFilter);
  const hostFilter = useStore(s => s.requestsHost);
  const webMode = useStore(s => s.webMode);
  const webVisitor = useStore(s => s.webVisitor);
  const sshHosts = useStore(s => s.ssh.hosts);
  const sidebar = useStore(sidebarShown);
  const sideChatOpen = useStore(s => s.sideChatOpen);
  const teamUnread = useStore(totalTeamUnread);
  const showTeamBtn = webMode || sshHosts.some(h => h.status === 'connected') || teamUnread > 0 || sideChatOpen;
  const currentUser = currentUserName({ webMode, webVisitor });

  const [drawerId, setDrawerId] = useState(null);
  const [busyId, setBusyId] = useState(null);
  const [mobile, setMobile] = useState(() => window.innerWidth < 768);

  useEffect(() => { void loadRequests(); }, []);
  useEffect(() => {
    const update = () => setMobile(window.innerWidth < 768);
    window.addEventListener('resize', update);
    return () => window.removeEventListener('resize', update);
  }, []);

  const hostTabs = useMemo(() => {
    if (webMode) return [];
    const names = new Set();
    for (const h of sshHosts) if (h.name) names.add(h.name);
    for (const r of requests) if (r.host) names.add(r.host);
    const remotes = [...names].sort((a, b) => a.localeCompare(b));
    return ['All', ...remotes, 'This Mac'];
  }, [webMode, sshHosts, requests]);

  const effectiveHost = webMode || !hostTabs.includes(hostFilter) ? 'All' : hostFilter;

  const hostScoped = useMemo(() => {
    if (webMode || effectiveHost === 'All') return requests;
    if (effectiveHost === 'This Mac') return requests.filter(r => !r.host);
    return requests.filter(r => r.host === effectiveHost);
  }, [requests, webMode, effectiveHost]);

  const applyFilter = useCallback(
    list => (filter === 'running' ? list.filter(r => r.status === 'running' || r.status === 'paused') : list),
    [filter],
  );

  const visible = useMemo(() => applyFilter(hostScoped), [hostScoped, applyFilter]);
  const myVisible = useMemo(
    () => applyFilter(hostScoped.filter(r => (r.requester || 'Owner') === currentUser)),
    [hostScoped, currentUser, applyFilter],
  );
  const myUnread = useMemo(
    () => hostScoped.filter(r => (r.requester || 'Owner') === currentUser && r.status === 'done' && r.unread).length,
    [hostScoped, currentUser],
  );
  const openCount = useMemo(
    () => hostScoped.filter(r => r.status === 'running' || r.status === 'paused').length,
    [hostScoped],
  );

  const graph = useMemo(
    () => computeRequestsGraph(visible, currentUser, scope),
    [visible, currentUser, scope],
  );

  const selectedReq = drawerId ? requests.find(r => r.id === drawerId) ?? null : null;
  const showHost = !webMode && effectiveHost === 'All';

  // Smooth pan/zoom viewport (matching SessionMap)
  const viewportRef = useRef(null);
  const stageRef = useRef(null);
  const viewRef = useRef({ x: 64, y: 96, k: 0.96 });
  const goalRef = useRef({ x: 64, y: 96, k: 0.96 });
  const dragRef = useRef(null);
  const graphRef = useRef(graph);
  graphRef.current = graph;

  const applyView = useCallback(() => {
    const stage = stageRef.current;
    if (!stage) return;
    const { x, y, k } = viewRef.current;
    stage.style.transform = `translate3d(${x}px, ${y}px, 0) scale(${k})`;
  }, []);

  // Apply the current viewport transform immediately whenever `.map-stage` mounts or remounts
  // (e.g. switching from an empty host/filter back to a populated graph).
  const setStageRef = useCallback(node => {
    stageRef.current = node;
    if (node) {
      const { x, y, k } = viewRef.current;
      node.style.transform = `translate3d(${x}px, ${y}px, 0) scale(${k})`;
    }
  }, []);

  const fitBounds = useCallback((immediate = false) => {
    const el = viewportRef.current;
    const clusters = graphRef.current.clusters;
    if (!el || !clusters.length) return;
    const vw = el.clientWidth || 1000;
    const vh = el.clientHeight || 680;
    const minX = Math.min(...clusters.map(c => c.x));
    const minY = Math.min(...clusters.map(c => c.y));
    const maxX = Math.max(...clusters.map(c => c.x + c.w));
    const maxY = Math.max(...clusters.map(c => c.y + c.h));
    const bw = Math.max(300, maxX - minX);
    const bh = Math.max(180, maxY - minY);
    const k = clamp(Math.min((vw - 120) / bw, (vh - 160) / bh), 0.42, 1.02);
    const goal = goalRef.current;
    goal.k = k;
    goal.x = (vw - bw * k) / 2 - minX * k;
    goal.y = Math.max(88, (vh - bh * k) / 2 - minY * k + 18);
    if (immediate) {
      Object.assign(viewRef.current, goal);
      applyView();
    } else if (stageRef.current && !stageRef.current.style.transform) {
      applyView();
    }
  }, [applyView]);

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
    return () => cancelAnimationFrame(raf);
  }, [applyView]);

  const prevHasStageRef = useRef(false);
  const hasStage = graph.reqNodes.length > 0 && !mobile;
  useEffect(() => {
    const justMounted = hasStage && !prevHasStageRef.current;
    prevHasStageRef.current = hasStage;
    if (hasStage) fitBounds(justMounted);
  }, [scope, filter, effectiveHost, hasStage, graph.clusters.length, fitBounds]);

  useEffect(() => {
    const el = viewportRef.current;
    if (!el) return;
    const onWheel = e => {
      if (e.target.closest('.req-drawer')) return;
      e.preventDefault();
      let dy = e.deltaY;
      if (e.deltaMode === 1) dy *= 16;
      else if (e.deltaMode === 2) dy *= el.clientHeight;
      const r = el.getBoundingClientRect();
      const mx = e.clientX - r.left;
      const my = e.clientY - r.top;
      const factor = Math.exp(-dy * 0.0011);
      const goal = goalRef.current;
      const k2 = clamp(goal.k * factor, 0.35, 2.2);
      goal.x = mx - ((mx - goal.x) / goal.k) * k2;
      goal.y = my - ((my - goal.y) / goal.k) * k2;
      goal.k = k2;
    };
    el.addEventListener('wheel', onWheel, { passive: false });
    return () => el.removeEventListener('wheel', onWheel);
  }, []);

  useEffect(() => {
    const onKey = e => {
      if (e.key !== 'Escape' || e.defaultPrevented) return;
      if (document.querySelector('.modal, .sheet-backdrop, .popover, .settings-page')) return;
      if (drawerId) { e.preventDefault(); setDrawerId(null); return; }
      e.preventDefault();
      toggleRequests();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [drawerId]);

  const onPointerDown = e => {
    if (e.button !== 0) return;
    if (e.target.closest('.req-node, .person-node, .req-float-bar, .map-zoom, .req-drawer')) return;
    dragRef.current = { lastX: e.clientX, lastY: e.clientY };
    Object.assign(goalRef.current, viewRef.current);
    viewportRef.current?.classList.add('panning');
    viewportRef.current?.setPointerCapture(e.pointerId);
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
  };
  const endDrag = () => {
    dragRef.current = null;
    viewportRef.current?.classList.remove('panning');
  };

  const zoomStep = factor => {
    const el = viewportRef.current;
    if (!el) return;
    const mx = el.clientWidth / 2;
    const my = el.clientHeight / 2;
    const goal = goalRef.current;
    const k2 = clamp(goal.k * factor, 0.35, 2.2);
    goal.x = mx - ((mx - goal.x) / goal.k) * k2;
    goal.y = my - ((my - goal.y) / goal.k) * k2;
    goal.k = k2;
  };

  const runAction = async (id, fn) => {
    setBusyId(id);
    try { await fn(); }
    catch (err) { notify(err.message, 'error'); }
    finally { setBusyId(null); }
  };

  return (
    <section
      ref={viewportRef}
      className={`req-canvas ${sidebar ? '' : 'no-sidebar'}`}
      aria-label="Requests"
      onPointerDown={onPointerDown}
      onPointerMove={onPointerMove}
      onPointerUp={endDrag}
      onPointerCancel={endDrag}
      onDoubleClick={e => {
        if (!e.target.closest('.req-node, .person-node, .req-float-bar, .map-zoom, .req-drawer')) fitBounds(false);
      }}
    >
      <div className="req-float-bar">
        <div className="req-float-group">
          <div className="req-seg" role="tablist" aria-label="Request scope">
            <button
              type="button"
              role="tab"
              aria-selected={scope === 'mine'}
              className={scope === 'mine' ? 'on' : ''}
              onClick={() => { setRequestsScope('mine'); setDrawerId(null); }}
            >
              <span>Mine</span>
              {myUnread > 0 ? <span className="req-seg-badge">{myUnread}</span> : <span className="req-seg-num">{myVisible.length}</span>}
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={scope === 'everyone'}
              className={scope === 'everyone' ? 'on' : ''}
              onClick={() => { setRequestsScope('everyone'); setDrawerId(null); }}
            >
              <span>Everyone</span>
              <span className="req-seg-num">{visible.length}</span>
            </button>
          </div>
          {!webMode && hostTabs.length > 2 && (
            <div className="req-seg" role="tablist" aria-label="Host filter">
              {hostTabs.map(h => (
                <button
                  key={h}
                  type="button"
                  role="tab"
                  aria-selected={effectiveHost === h}
                  className={effectiveHost === h ? 'on' : ''}
                  onClick={() => { setRequestsHost(h); setDrawerId(null); }}
                >
                  {h === 'All' ? 'All hosts' : h}
                </button>
              ))}
            </div>
          )}
        </div>
        <div className="req-float-group">
          <div className="req-seg" role="tablist" aria-label="Status filter">
            <button
              type="button"
              role="tab"
              aria-selected={filter === 'running'}
              className={filter === 'running' ? 'on' : ''}
              onClick={() => { setRequestsFilter('running'); setDrawerId(null); }}
            >
              <span>Running</span>
              <span className="req-seg-num">{openCount}</span>
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={filter === 'all'}
              className={filter === 'all' ? 'on' : ''}
              onClick={() => { setRequestsFilter('all'); setDrawerId(null); }}
            >
              <span>All</span>
              <span className="req-seg-num">{hostScoped.length}</span>
            </button>
          </div>
          {showTeamBtn && (
            <button
              type="button"
              className={`req-team-btn ${sideChatOpen ? 'on' : teamUnread > 0 ? 'unread' : ''}`}
              onClick={() => setSideChatOpen(!sideChatOpen, 'team')}
              aria-label="Team Chat"
              aria-pressed={sideChatOpen}
            >
              <Icon name="sideChat" size={14} />
              <span>Team</span>
              {!sideChatOpen && teamUnread > 0 && <span className="side-chat-badge">{teamUnread}</span>}
            </button>
          )}
        </div>
      </div>

      {graph.reqNodes.length === 0 ? (
        <div className="req-empty">
          <Icon name="requests" size={26} stroke={1.5} />
          <span>No {filter === 'running' ? 'running ' : ''}requests</span>
        </div>
      ) : mobile ? (
        <div className="map-mobile-list" role="list" aria-label="Requests">
          {graph.reqNodes.map(({ req }) => {
            const where = showHost ? `${hostLabelOf(req)} · ${req.session_label || 'Session'}` : (req.session_label || 'Session');
            const isUnread = req.status === 'done' && req.unread && (req.requester || 'Owner') === currentUser;
            return (
              <button
                key={req.id}
                type="button"
                role="listitem"
                className={`map-mobile-card req-mobile-card state-${req.status} ${isUnread ? 'unread' : ''}`}
                onClick={() => setDrawerId(req.id)}
              >
                <div className="req-node-head">
                  <span className={dotClass(req.status)} />
                  <span className="req-node-title">{req.title}</span>
                  {req.status === 'paused' && <span className="req-state-word paused">Paused</span>}
                  {req.status === 'done' && <span className="req-state-word done">Done</span>}
                </div>
                <div className="req-node-desc">{req.status === 'done' ? req.summary : (req.pause_reason || req.summary || req.prompt_excerpt)}</div>
                <div className="req-node-foot">
                  <span>{req.requester || 'Owner'} · {where}</span>
                  <span className="spacer" />
                  <span>{relativeAge(req.updated_at)}</span>
                </div>
              </button>
            );
          })}
        </div>
      ) : (
        <>
          <div ref={setStageRef} className="map-stage">
            {graph.clusters.map(c => (
              <div
                key={c.id}
                className={`req-cluster ${c.isMe ? 'is-me' : ''}`}
                style={{ left: c.x, top: c.y, width: c.w, height: c.h }}
              />
            ))}
            <svg className="map-edges" aria-hidden="true">
              {graph.edges.map(edge => (
                <g key={edge.id}>
                  <path d={edge.d} className={`req-edge-base ${edge.status}`} />
                  {edge.status === 'running' && <path d={edge.d} className="map-edge-flow" />}
                </g>
              ))}
            </svg>
            {graph.personNodes.map(p => (
              <div
                key={p.name}
                className={`person-node ${p.isMe ? 'is-me' : ''}`}
                style={{ left: p.x, top: p.y, width: p.w, minHeight: p.h }}
              >
                <div className="person-row">
                  <span className="person-avatar">{p.name[0]?.toUpperCase() || 'U'}</span>
                  <span className="person-name">{p.name}</span>
                </div>
                <div className="person-sub">{p.sub}</div>
              </div>
            ))}
            {graph.reqNodes.map(({ req, x, y, w, h }) => {
              const where = showHost ? `${hostLabelOf(req)} · ${req.session_label || 'Session'}` : (req.session_label || 'Session');
              const isUnread = req.status === 'done' && req.unread && (req.requester || 'Owner') === currentUser;
              return (
                <div
                  key={req.id}
                  role="button"
                  tabIndex={0}
                  data-request-id={req.id}
                  className={`req-node state-${req.status} ${isUnread ? 'unread' : ''} ${drawerId === req.id ? 'selected' : ''}`}
                  style={{ left: x, top: y, width: w, minHeight: h }}
                  onClick={() => setDrawerId(req.id)}
                  onKeyDown={e => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); setDrawerId(req.id); } }}
                >
                  <div className="req-node-actions">
                    {req.status === 'paused' && (
                      <button
                        type="button"
                        className="map-act-btn resume"
                        disabled={busyId === req.id}
                        onClick={e => { e.stopPropagation(); void runAction(req.id, () => resumeRequest(req.id)); }}
                      >
                        Resume
                      </button>
                    )}
                    <button
                      type="button"
                      className="map-act-btn"
                      onClick={e => { e.stopPropagation(); jumpToRequestMessage(req); }}
                    >
                      Open ↗
                    </button>
                  </div>
                  <div className="req-node-head">
                    <span className={dotClass(req.status)} />
                    <span className="req-node-title" title={req.title}>{req.title}</span>
                    {req.status === 'paused' && <span className="req-state-word paused">Paused</span>}
                    {req.status === 'done' && <span className="req-state-word done">Done</span>}
                    {req.status === 'cancelled' && <span className="req-state-word cancelled">Cancelled</span>}
                  </div>
                  <div className="req-node-desc">
                    {req.status === 'done' ? req.summary : (req.pause_reason || req.summary || req.prompt_excerpt)}
                  </div>
                  <div className="req-node-foot">
                    <span className="req-node-where" title={where}>{where}</span>
                    <span className="spacer" />
                    <span>{relativeAge(req.updated_at)}</span>
                  </div>
                </div>
              );
            })}
          </div>
          <div className="map-zoom" aria-label="Zoom controls">
            <button type="button" aria-label="Zoom out" onClick={() => zoomStep(1 / 1.25)}>−</button>
            <button type="button" onClick={() => fitBounds(false)}>Fit</button>
            <button type="button" aria-label="Zoom in" onClick={() => zoomStep(1.25)}>+</button>
          </div>
        </>
      )}

      {selectedReq && (
        <div
          className="req-drawer-backdrop"
          onMouseDown={e => { if (e.target === e.currentTarget) setDrawerId(null); }}
        >
          <div className="req-drawer" role="dialog" aria-label="Request details">
            <div className="req-drawer-head">
              <span className={dotClass(selectedReq.status)} />
              <h2>{selectedReq.title}</h2>
              <button type="button" className="tool-button" onClick={() => setDrawerId(null)} aria-label="Close request details">
                <Icon name="x" size={16} />
              </button>
            </div>
            <div className="req-drawer-body">
              <div className="req-drawer-meta">
                {selectedReq.requester || 'Owner'} · {hostLabelOf(selectedReq)} · {selectedReq.session_label || 'Session'} · {relativeAge(selectedReq.updated_at)}
              </div>
              {selectedReq.prompt_excerpt && (
                <div className="req-drawer-prompt">{selectedReq.prompt_excerpt}</div>
              )}
              {selectedReq.status === 'paused' && selectedReq.pause_reason && (
                <div className="req-drawer-pause">{selectedReq.pause_reason}</div>
              )}
              <div className="req-drawer-answer">
                {selectedReq.summary || (selectedReq.status === 'done' ? 'Completed.' : 'Working in background…')}
              </div>
            </div>
            <div className="req-drawer-foot">
              <button
                type="button"
                className="button ghost"
                disabled={busyId === selectedReq.id}
                onClick={() => void runAction(selectedReq.id, async () => { await dismissRequest(selectedReq.id); setDrawerId(null); })}
              >
                Dismiss
              </button>
              <span className="spacer" />
              {selectedReq.status === 'paused' && (
                <button
                  type="button"
                  className="button"
                  disabled={busyId === selectedReq.id}
                  onClick={() => void runAction(selectedReq.id, () => resumeRequest(selectedReq.id))}
                >
                  Resume
                </button>
              )}
              {(selectedReq.status === 'running' || selectedReq.status === 'paused') && (
                <button
                  type="button"
                  className="button"
                  disabled={busyId === selectedReq.id}
                  onClick={() => void runAction(selectedReq.id, () => markRequestDone(selectedReq.id))}
                >
                  Mark done
                </button>
              )}
              {selectedReq.status === 'done' && selectedReq.unread && (
                <button
                  type="button"
                  className="button ghost"
                  disabled={busyId === selectedReq.id}
                  onClick={() => void runAction(selectedReq.id, () => markRequestRead(selectedReq.id))}
                >
                  Mark read
                </button>
              )}
              <button
                type="button"
                className="button primary"
                onClick={() => { setDrawerId(null); jumpToRequestMessage(selectedReq); }}
              >
                Open in chat ↗
              </button>
            </div>
          </div>
        </div>
      )}
    </section>
  );
}
